//! Search cache - trigram-based similarity matching and LRU eviction.
//!
//! Provides intelligent caching for skill search results with:
//! - Trigram extraction for query fingerprinting
//! - Jaccard similarity for approximate matching
//! - LRU eviction when cache is full
//! - TTL-based expiration

use std::collections::HashMap;
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

use crate::types::RegistrySearchResult;

/// A single cache entry.
#[derive(Debug, Clone)]
struct CacheEntry {
    /// Grouped search results.
    results: Vec<RegistrySearchResult>,
    /// Trigram signature for similarity matching.
    trigrams: Vec<u32>,
    /// When this entry was created.
    created_at: Instant,
    /// 入册时的上游搜索 limit——条目内结果至多 limit/registry 条
    /// （上游 search(query, limit) 截断）。命中校验用：请求 limit 超过
    /// 条目 limit = 条目无法满足请求，按 miss 处理（BUG-20261203-038）。
    limit: usize,
}

/// Cache statistics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheStats {
    /// Current number of entries.
    pub size: usize,
    /// Maximum number of entries.
    pub max_size: usize,
    /// Number of cache hits.
    pub hit_count: usize,
    /// Number of cache misses.
    pub miss_count: usize,
    /// Cache hit rate (0.0 - 1.0).
    pub hit_rate: f64,
}

/// Search cache configuration.
#[derive(Debug, Clone)]
pub struct SearchCacheConfig {
    /// Maximum number of entries (default: 50).
    pub max_size: usize,
    /// Time-to-live (default: 5 minutes).
    pub ttl: Duration,
}

impl Default for SearchCacheConfig {
    fn default() -> Self {
        Self {
            max_size: 50,
            ttl: Duration::from_secs(300),
        }
    }
}

/// Intelligent search cache with trigram-based similarity matching.
pub struct SearchCache {
    inner: RwLock<SearchCacheInner>,
}

struct SearchCacheInner {
    cache: HashMap<String, CacheEntry>,
    lru_list: Vec<String>,
    max_size: usize,
    ttl: Duration,
    hit_count: usize,
    miss_count: usize,
}

impl SearchCache {
    /// Create a new search cache with the given configuration.
    pub fn new(config: SearchCacheConfig) -> Self {
        Self {
            inner: RwLock::new(SearchCacheInner {
                cache: HashMap::new(),
                lru_list: Vec::with_capacity(config.max_size),
                max_size: config.max_size,
                ttl: config.ttl,
                hit_count: 0,
                miss_count: 0,
            }),
        }
    }

    /// Retrieve search results from cache.
    ///
    /// First tries an exact match, then falls back to similarity matching
    /// (trigram Jaccard coefficient > 0.7 threshold).
    ///
    /// 命中校验含 limit 维度（BUG-20261203-038）：条目只承载入册那次搜索
    /// 的结果量（至多 limit/registry），请求 limit > 条目 limit 时条目
    /// 无法满足请求——exact 与 similarity 两路都按 miss 处理，让上游
    /// 重新搜索补齐；`limit == 0` = 不限量，恒可命中。
    ///
    /// Returns `Some(results)` on hit (exact or similar), `None` on miss.
    /// Results are clamped per-registry to the given limit.
    pub fn get(&self, query: &str, limit: usize) -> Option<Vec<RegistrySearchResult>> {
        let mut inner = self.inner.write();

        // 1. Try exact match first.
        let exact_match = inner.cache.get(query).map(|entry| {
            (
                entry.created_at.elapsed() > inner.ttl,
                entry.limit,
                entry.results.clone(),
            )
        });

        if let Some((expired, entry_limit, results)) = exact_match {
            if expired {
                // 过期删除必须同步清 lru_list——只删 cache 会留幽灵键在队头，
                // 后续 evict_lru 弹到它时 cache.remove 返回 None = 白淘汰一次，
                // 真实条目永不被逐出、缓存越过 max_size 无界增长（2026-11-30 修）。
                inner.remove_entry(query);
                // Fall through to try similarity match with remaining entries.
            } else if limit == 0 || entry_limit >= limit {
                // Exact match found, not expired, and the entry can satisfy
                // the requested limit（条目 limit ≥ 请求 limit 才可服务）。
                inner.hit_count += 1;
                inner.update_lru(query);
                return Some(clamp_registry_results(&results, limit));
            }
            // entry_limit < limit：条目结果量不足，按 miss 落到相似匹配/
            // 未命中（条目保留——更小 limit 的后续查询仍可用）。
        }

        // 2. Try similarity match.
        let query_trigrams = build_trigrams(query);

        // Skip similarity matching if the query is too short to have trigrams.
        if !query_trigrams.is_empty() {
            let mut best_match: Option<String> = None;
            let mut best_score = 0.0f64;

            for (key, entry) in &inner.cache {
                if key == query {
                    continue; // Skip self (exact match already tried).
                }
                if entry.created_at.elapsed() > inner.ttl {
                    continue;
                }
                // 条目结果量不足同样不可服务（BUG-20261203-038）。
                if limit != 0 && entry.limit < limit {
                    continue;
                }

                let similarity = jaccard_similarity(&query_trigrams, &entry.trigrams);
                if similarity <= 0.7 {
                    continue;
                }
                // BUG-20261208-065：平分由 HashMap 迭代序（RandomState）决定
                // 选中条目——同查询同缓存态跨重启/缓存增长重排返回不同结果
                // （task_result_store LOW-6 同类先例）。平局钉字典序更小键；
                // `==` 是纯函数输出的精确平局检测（相同 inter/union 计数
                // 位等），非意外浮点比较。
                let wins = match &best_match {
                    None => true,
                    Some(current) => {
                        similarity > best_score
                            || (similarity == best_score && key.as_str() < current.as_str())
                    }
                };
                if wins {
                    best_match = Some(key.clone());
                    best_score = similarity;
                }
            }

            if let Some(match_key) = best_match {
                let entry = inner.cache.get(&match_key).unwrap().clone();
                inner.update_lru(&match_key);
                inner.hit_count += 1;
                return Some(clamp_registry_results(&entry.results, limit));
            }
        }

        inner.miss_count += 1;
        None
    }

    /// Store search results in the cache.
    ///
    /// `limit` = 本次上游搜索使用的 per-registry limit（条目可服务上限）。
    pub fn put(&self, query: &str, results: Vec<RegistrySearchResult>, limit: usize) {
        let mut inner = self.inner.write();
        let trigrams = build_trigrams(query);
        let now = Instant::now();

        let entry = CacheEntry {
            results,
            trigrams,
            created_at: now,
            limit,
        };

        if inner.cache.contains_key(query) {
            inner.cache.insert(query.to_string(), entry);
            inner.update_lru(query);
            return;
        }

        // Evict if full.
        if inner.cache.len() >= inner.max_size {
            inner.evict_lru();
        }

        inner.cache.insert(query.to_string(), entry);
        inner.lru_list.push(query.to_string());
    }

    /// Clear all entries.
    pub fn clear(&self) {
        let mut inner = self.inner.write();
        inner.cache.clear();
        inner.lru_list.clear();
        inner.hit_count = 0;
        inner.miss_count = 0;
    }

    /// Get cache statistics.
    pub fn stats(&self) -> CacheStats {
        let inner = self.inner.read();
        let total = inner.hit_count + inner.miss_count;
        let hit_rate = if total > 0 {
            inner.hit_count as f64 / total as f64
        } else {
            0.0
        };

        CacheStats {
            size: inner.cache.len(),
            max_size: inner.max_size,
            hit_count: inner.hit_count,
            miss_count: inner.miss_count,
            hit_rate,
        }
    }

    /// Update the LRU list by moving the key to the end.
    ///
    /// Mirrors Go `updateLRU`. Public for testing and external use.
    pub fn update_lru(&self, key: &str) {
        let mut inner = self.inner.write();
        inner.update_lru(key);
    }

    /// Evict the least recently used entry.
    ///
    /// Mirrors Go `evictLRU`. Public for testing and external use.
    pub fn evict_lru(&self) {
        let mut inner = self.inner.write();
        inner.evict_lru();
    }
}

impl SearchCacheInner {
    fn update_lru(&mut self, key: &str) {
        self.lru_list.retain(|k| k != key);
        self.lru_list.push(key.to_string());
    }

    /// cache + lru_list 双结构同步删除（单一出口，防幽灵键）。
    fn remove_entry(&mut self, key: &str) {
        self.cache.remove(key);
        self.lru_list.retain(|k| k != key);
    }

    fn evict_lru(&mut self) {
        // 弹头直到命中真实条目——幽灵键（历史：过期路径只删 cache 的时代
        // 滞留物）跳过不占淘汰名额；防御性兜底，正常路径 remove_entry
        // 已保证 lru_list 与 cache 同步。
        while !self.lru_list.is_empty() {
            let lru_key = self.lru_list.remove(0);
            if self.cache.remove(&lru_key).is_some() {
                return;
            }
        }
    }
}

/// Clamp each registry's results to the given limit.
///
/// Public function matching Go's `clampRegistryResults`.
pub fn clamp_registry_results(
    grouped: &[RegistrySearchResult],
    limit: usize,
) -> Vec<RegistrySearchResult> {
    if limit == 0 {
        return grouped.to_vec();
    }

    grouped
        .iter()
        .map(|g| {
            if g.results.len() > limit {
                RegistrySearchResult {
                    registry_name: g.registry_name.clone(),
                    results: g.results[..limit].to_vec(),
                    truncated: true,
                }
            } else {
                g.clone()
            }
        })
        .collect()
}

/// Build sorted, deduplicated trigrams from a string.
///
/// A trigram is a 3-byte sliding window hash: `s[i] << 16 | s[i+1] << 8 | s[i+2]`.
/// The input is lowercased for case-insensitive matching.
/// For multi-word inputs, also includes character bigrams, word unigrams, and
/// word bigrams for improved similarity matching on short queries.
pub fn build_trigrams(s: &str) -> Vec<u32> {
    let lower = s.to_lowercase();
    let bytes = lower.as_bytes();

    if bytes.len() < 3 {
        return Vec::new();
    }

    let mut features: Vec<u32> = (0..=bytes.len() - 3)
        .map(|i| (bytes[i] as u32) << 16 | (bytes[i + 1] as u32) << 8 | (bytes[i + 2] as u32))
        .collect();

    features.sort();
    features.dedup();

    // For multi-word inputs, add extra features for better similarity matching.
    let words: Vec<&str> = lower.split_whitespace().collect();
    if words.len() >= 2 {
        // Character bigrams (prefixed to avoid collision with trigrams).
        for i in 0..=bytes.len() - 2 {
            features.push(0x01000000u32 | ((bytes[i] as u32) << 8) | (bytes[i + 1] as u32));
        }

        // Word unigrams.
        for word in &words {
            let word_hash = word.chars().fold(0x02000000u32, |acc, c| {
                acc.wrapping_mul(31).wrapping_add(c as u32)
            });
            features.push(word_hash);
        }

        // Word bigrams.
        for i in 0..words.len().saturating_sub(1) {
            let h1 = words[i]
                .chars()
                .fold(0u32, |acc, c| acc.wrapping_mul(31).wrapping_add(c as u32));
            let h2 = words[i + 1]
                .chars()
                .fold(0u32, |acc, c| acc.wrapping_mul(31).wrapping_add(c as u32));
            features.push(0x03000000u32 | (h1.wrapping_mul(31).wrapping_add(h2) & 0x00FFFFFF));
        }

        features.sort();
        features.dedup();
    }

    features
}

/// Calculate similarity between two sorted feature sets using the Dice coefficient.
///
/// Dice(A, B) = 2 * |A intersection B| / (|A| + |B|)
///
/// Returns 0.0 - 1.0. Returns 1.0 if both sets are empty.
pub fn jaccard_similarity(a: &[u32], b: &[u32]) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }

    let mut intersection = 0usize;
    let mut i = 0usize;
    let mut j = 0usize;

    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            intersection += 1;
            i += 1;
            j += 1;
        } else if a[i] < b[j] {
            i += 1;
        } else {
            j += 1;
        }
    }

    let total = a.len() + b.len();
    if total == 0 {
        return 0.0;
    }

    (2.0 * intersection as f64) / total as f64
}

#[cfg(test)]
mod tests;

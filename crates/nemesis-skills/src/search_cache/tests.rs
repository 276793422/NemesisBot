use super::*;
use crate::types::SkillSearchResult;

fn make_search_result(registry: &str, count: usize) -> Vec<RegistrySearchResult> {
    let results: Vec<SkillSearchResult> = (0..count)
        .map(|i| SkillSearchResult {
            score: 1.0,
            slug: format!("skill-{}", i),
            display_name: format!("Skill {}", i),
            summary: "Test skill".to_string(),
            version: "1.0".to_string(),
            registry_name: registry.to_string(),
            source_repo: String::new(),
            download_path: String::new(),
            downloads: 0,
            truncated: false,
        })
        .collect();

    vec![RegistrySearchResult {
        registry_name: registry.to_string(),
        results,
        truncated: false,
    }]
}

#[test]
fn test_build_trigrams_empty() {
    assert!(build_trigrams("").is_empty());
    assert!(build_trigrams("ab").is_empty());
}

#[test]
fn test_build_trigrams_basic() {
    let trigrams = build_trigrams("abc");
    assert_eq!(trigrams.len(), 1);
}

#[test]
fn test_build_trigrams_longer() {
    let trigrams = build_trigrams("abcdef");
    assert_eq!(trigrams.len(), 4); // abc, bcd, cde, def
}

#[test]
fn test_build_trigrams_case_insensitive() {
    let upper = build_trigrams("ABC");
    let lower = build_trigrams("abc");
    assert_eq!(upper, lower);
}

#[test]
fn test_build_trigrams_sorted_deduped() {
    let trigrams = build_trigrams("aaaa");
    // "aaa" and "aaa" -> deduplicated to 1
    assert_eq!(trigrams.len(), 1);
}

#[test]
fn test_jaccard_identical() {
    let a = build_trigrams("hello");
    let b = build_trigrams("hello");
    let sim = jaccard_similarity(&a, &b);
    assert!((sim - 1.0).abs() < 0.001);
}

#[test]
fn test_jaccard_both_empty() {
    let sim = jaccard_similarity(&[], &[]);
    assert!((sim - 1.0).abs() < 0.001);
}

#[test]
fn test_jaccard_one_empty() {
    let a = build_trigrams("hello");
    let sim = jaccard_similarity(&a, &[]);
    assert!((sim - 0.0).abs() < 0.001);
}

#[test]
fn test_jaccard_similar() {
    let a = build_trigrams("pdf converter");
    let b = build_trigrams("pdf viewer");
    let sim = jaccard_similarity(&a, &b);
    assert!(
        sim > 0.3,
        "Similar strings should have > 0.3 similarity, got {}",
        sim
    );
    assert!(sim < 1.0);
}

#[test]
fn test_jaccard_completely_different() {
    let a = build_trigrams("xyz");
    let b = build_trigrams("abc");
    let sim = jaccard_similarity(&a, &b);
    assert!((sim - 0.0).abs() < 0.001);
}

#[test]
fn test_cache_put_and_get_exact() {
    let cache = SearchCache::new(SearchCacheConfig::default());
    let results = make_search_result("test", 3);

    cache.put("pdf", results.clone(), 10);
    let hit = cache.get("pdf", 10);
    assert!(hit.is_some());

    let stats = cache.stats();
    assert_eq!(stats.hit_count, 1);
    assert_eq!(stats.miss_count, 0);
}

#[test]
fn test_cache_miss() {
    let cache = SearchCache::new(SearchCacheConfig::default());
    let hit = cache.get("nonexistent", 10);
    assert!(hit.is_none());

    let stats = cache.stats();
    assert_eq!(stats.miss_count, 1);
}

#[test]
fn test_cache_similar_match() {
    let cache = SearchCache::new(SearchCacheConfig::default());
    let results = make_search_result("test", 3);

    cache.put("pdf converter tool", results, 10);
    let hit = cache.get("pdf converter", 10);
    // Should find a similar match via trigrams.
    assert!(hit.is_some());
}

#[test]
fn test_cache_lru_eviction() {
    let config = SearchCacheConfig {
        max_size: 2,
        ttl: Duration::from_secs(300),
    };
    let cache = SearchCache::new(config);

    cache.put("a", make_search_result("r1", 1), 10);
    cache.put("b", make_search_result("r2", 1), 10);
    cache.put("c", make_search_result("r3", 1), 10); // Should evict "a"

    assert!(cache.get("a", 10).is_none()); // evicted
    assert!(cache.get("b", 10).is_some());
    assert!(cache.get("c", 10).is_some());

    let stats = cache.stats();
    assert!(stats.size <= 2);
}

#[test]
fn test_cache_clear() {
    let cache = SearchCache::new(SearchCacheConfig::default());
    cache.put("test", make_search_result("r", 1), 10);
    cache.clear();

    let stats = cache.stats();
    assert_eq!(stats.size, 0);
    assert_eq!(stats.hit_count, 0);
    assert_eq!(stats.miss_count, 0);
}

#[test]
fn test_clamp_results() {
    let results = make_search_result("test", 10);
    let clamped = clamp_registry_results(&results, 3);
    assert_eq!(clamped[0].results.len(), 3);
    assert!(clamped[0].truncated);
}

#[test]
fn test_clamp_results_zero_limit() {
    let results = make_search_result("test", 5);
    let clamped = clamp_registry_results(&results, 0);
    assert_eq!(clamped[0].results.len(), 5);
    assert!(!clamped[0].truncated);
}

// ============================================================
// Additional tests for missing coverage
// ============================================================

#[test]
fn test_cache_ttl_expiration() {
    let config = SearchCacheConfig {
        max_size: 10,
        ttl: Duration::from_millis(1), // Very short TTL
    };
    let cache = SearchCache::new(config);
    cache.put("test", make_search_result("r", 1), 10);

    // Wait for TTL to expire
    std::thread::sleep(Duration::from_millis(10));

    let hit = cache.get("test", 10);
    assert!(hit.is_none(), "Should miss after TTL expiration");
}

#[test]
fn test_cache_overwrite_existing_key() {
    let cache = SearchCache::new(SearchCacheConfig::default());
    cache.put("key", make_search_result("r1", 1), 10);
    cache.put("key", make_search_result("r2", 5), 10);

    let hit = cache.get("key", 10).unwrap();
    assert_eq!(hit[0].results.len(), 5);
    assert_eq!(hit[0].registry_name, "r2");
}

#[test]
fn test_cache_stats_hit_rate() {
    let cache = SearchCache::new(SearchCacheConfig::default());
    cache.put("test", make_search_result("r", 1), 10);

    // 1 hit
    let _ = cache.get("test", 10);
    // 1 miss
    let _ = cache.get("nonexistent", 10);

    let stats = cache.stats();
    assert_eq!(stats.hit_count, 1);
    assert_eq!(stats.miss_count, 1);
    assert!((stats.hit_rate - 0.5).abs() < 0.001);
}

#[test]
fn test_cache_stats_zero_queries() {
    let cache = SearchCache::new(SearchCacheConfig::default());
    let stats = cache.stats();
    assert_eq!(stats.hit_rate, 0.0);
    assert_eq!(stats.size, 0);
}

#[test]
fn test_build_trigrams_multi_word() {
    let trigrams = build_trigrams("pdf converter tool");
    assert!(!trigrams.is_empty());
    // Should have character trigrams, bigrams, word unigrams, and word bigrams
}

#[test]
fn test_jaccard_similarity_different_sizes() {
    let a = build_trigrams("pdf");
    let b = build_trigrams("pdf converter");
    let sim = jaccard_similarity(&a, &b);
    assert!(sim > 0.0);
    assert!(sim < 1.0);
}

#[test]
fn test_cache_update_lru() {
    let config = SearchCacheConfig {
        max_size: 2,
        ttl: Duration::from_secs(300),
    };
    let cache = SearchCache::new(config);

    cache.put("a", make_search_result("r1", 1), 10);
    cache.put("b", make_search_result("r2", 1), 10);

    // Access "a" to move it to end of LRU
    cache.update_lru("a");

    // Now add "c" which should evict "b" (least recently used)
    cache.put("c", make_search_result("r3", 1), 10);

    assert!(cache.get("a", 10).is_some(), "a should still exist");
    assert!(cache.get("b", 10).is_none(), "b should be evicted");
    assert!(cache.get("c", 10).is_some(), "c should exist");
}

#[test]
fn test_cache_evict_lru_direct() {
    let config = SearchCacheConfig {
        max_size: 10,
        ttl: Duration::from_secs(300),
    };
    let cache = SearchCache::new(config);
    cache.put("a", make_search_result("r", 1), 10);
    cache.put("b", make_search_result("r", 1), 10);

    cache.evict_lru();
    assert!(cache.get("a", 10).is_none(), "a should be evicted");
    assert!(cache.get("b", 10).is_some(), "b should remain");
}

#[test]
fn test_clamp_results_no_truncation_needed() {
    let results = make_search_result("test", 3);
    let clamped = clamp_registry_results(&results, 10);
    assert_eq!(clamped[0].results.len(), 3);
    assert!(!clamped[0].truncated);
}

#[test]
fn test_cache_config_default() {
    let config = SearchCacheConfig::default();
    assert_eq!(config.max_size, 50);
    assert_eq!(config.ttl, Duration::from_secs(300));
}

#[test]
fn test_cache_stats_serialization() {
    let stats = CacheStats {
        size: 10,
        max_size: 50,
        hit_count: 5,
        miss_count: 3,
        hit_rate: 0.625,
    };
    let json = serde_json::to_string(&stats).unwrap();
    let deserialized: CacheStats = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.size, 10);
    assert_eq!(deserialized.hit_rate, 0.625);
}

#[test]
fn test_cache_short_query_no_similarity() {
    let cache = SearchCache::new(SearchCacheConfig::default());
    cache.put("ab", make_search_result("r", 1), 10); // Too short for trigrams

    // "ab" is too short, should still do exact match
    let hit = cache.get("ab", 10);
    assert!(hit.is_some());
}

// ============================================================
// Additional search_cache tests for missing coverage
// ============================================================

#[test]
fn test_build_trigrams_normal_word() {
    let trigrams = build_trigrams("hello world");
    assert!(!trigrams.is_empty());
}

#[test]
fn test_build_trigrams_short_string() {
    let trigrams = build_trigrams("ab");
    assert!(trigrams.is_empty()); // Too short for trigrams
}

#[test]
fn test_build_trigrams_exact_three_chars() {
    let trigrams = build_trigrams("abc");
    assert_eq!(trigrams.len(), 1);
}

#[test]
fn test_jaccard_similarity_identical() {
    let a = vec![1, 2, 3, 4, 5];
    let b = vec![1, 2, 3, 4, 5];
    let sim = jaccard_similarity(&a, &b);
    assert!((sim - 1.0).abs() < 0.001);
}

#[test]
fn test_jaccard_similarity_disjoint() {
    let a = vec![1, 2, 3];
    let b = vec![4, 5, 6];
    let sim = jaccard_similarity(&a, &b);
    assert!((sim - 0.0).abs() < 0.001);
}

#[test]
fn test_jaccard_similarity_partial() {
    let a = vec![1, 2, 3, 4];
    let b = vec![3, 4, 5, 6];
    let sim = jaccard_similarity(&a, &b);
    // intersection = 2, total = 4+4 = 8, formula: 2*2/8 = 0.5
    assert!((sim - 0.5).abs() < 0.05);
}

#[test]
fn test_jaccard_similarity_both_empty() {
    let a: Vec<u32> = vec![];
    let b: Vec<u32> = vec![];
    let sim = jaccard_similarity(&a, &b);
    assert!((sim - 1.0).abs() < 0.001); // Both empty returns 1.0
}

#[test]
fn test_jaccard_similarity_one_empty() {
    let a = vec![1, 2, 3];
    let b: Vec<u32> = vec![];
    let sim = jaccard_similarity(&a, &b);
    assert!((sim - 0.0).abs() < 0.001);
}

#[test]
fn test_clamp_registry_results_under_limit() {
    let results = vec![RegistrySearchResult {
        registry_name: "r".to_string(),
        results: vec![],
        truncated: false,
    }];
    let clamped = clamp_registry_results(&results, 10);
    assert_eq!(clamped.len(), 1);
}

#[test]
fn test_clamp_registry_results_truncates() {
    use crate::types::SkillSearchResult;
    let results = vec![RegistrySearchResult {
        registry_name: "r".to_string(),
        results: vec![
            SkillSearchResult {
                score: 1.0,
                slug: "a".to_string(),
                display_name: "A".to_string(),
                summary: "A".to_string(),
                version: "1.0".to_string(),
                registry_name: "r".to_string(),
                source_repo: String::new(),
                download_path: String::new(),
                downloads: 0,
                truncated: false,
            },
            SkillSearchResult {
                score: 0.9,
                slug: "b".to_string(),
                display_name: "B".to_string(),
                summary: "B".to_string(),
                version: "1.0".to_string(),
                registry_name: "r".to_string(),
                source_repo: String::new(),
                download_path: String::new(),
                downloads: 0,
                truncated: false,
            },
            SkillSearchResult {
                score: 0.8,
                slug: "c".to_string(),
                display_name: "C".to_string(),
                summary: "C".to_string(),
                version: "1.0".to_string(),
                registry_name: "r".to_string(),
                source_repo: String::new(),
                download_path: String::new(),
                downloads: 0,
                truncated: false,
            },
        ],
        truncated: false,
    }];
    let clamped = clamp_registry_results(&results, 2);
    assert_eq!(clamped[0].results.len(), 2);
    assert!(clamped[0].truncated);
}

#[test]
fn test_clamp_registry_results_zero_returns_all() {
    use crate::types::SkillSearchResult;
    let results = vec![RegistrySearchResult {
        registry_name: "r".to_string(),
        results: vec![
            SkillSearchResult {
                score: 1.0,
                slug: "a".to_string(),
                display_name: "A".to_string(),
                summary: "A".to_string(),
                version: "1.0".to_string(),
                registry_name: "r".to_string(),
                source_repo: String::new(),
                download_path: String::new(),
                downloads: 0,
                truncated: false,
            },
            SkillSearchResult {
                score: 0.9,
                slug: "b".to_string(),
                display_name: "B".to_string(),
                summary: "B".to_string(),
                version: "1.0".to_string(),
                registry_name: "r".to_string(),
                source_repo: String::new(),
                download_path: String::new(),
                downloads: 0,
                truncated: false,
            },
        ],
        truncated: false,
    }];
    let clamped = clamp_registry_results(&results, 0);
    assert_eq!(clamped[0].results.len(), 2); // limit=0 returns all
    assert!(!clamped[0].truncated);
}

#[test]
fn test_cache_evict_lru_nothing_to_evict() {
    let cache = SearchCache::new(SearchCacheConfig::default());
    cache.evict_lru();
    // Should not panic
}

#[test]
fn test_cache_clear_empty() {
    let cache = SearchCache::new(SearchCacheConfig::default());
    cache.clear();
    assert_eq!(cache.stats().size, 0);
}

#[test]
fn test_cache_update_lru_nonexistent() {
    let cache = SearchCache::new(SearchCacheConfig::default());
    cache.update_lru("nonexistent");
    // Should not panic
}

#[test]
fn test_cache_config_zero_size() {
    let config = SearchCacheConfig {
        max_size: 0,
        ttl: Duration::from_secs(300),
    };
    let cache = SearchCache::new(config);
    // Put should still work (auto-evicts)
    cache.put("test", make_search_result("r", 1), 10);
    let stats = cache.stats();
    assert!(stats.size == 0 || stats.size == 1); // Depends on eviction logic
}

#[test]
fn test_cache_stats_default() {
    let cache = SearchCache::new(SearchCacheConfig::default());
    let stats = cache.stats();
    assert_eq!(stats.size, 0);
    assert_eq!(stats.hit_count, 0);
    assert_eq!(stats.miss_count, 0);
}

// ============================================================
// coverage: expired similar entry skipped during similarity
// match, jaccard on empty inputs
// ============================================================

#[test]
fn test_get_skips_expired_similar_entry() {
    let cache = SearchCache::new(SearchCacheConfig {
        max_size: 10,
        ttl: Duration::from_millis(1),
    });
    cache.put("alpha query", make_search_result("r", 1), 10);
    std::thread::sleep(Duration::from_millis(10));

    // Different key: exact miss; the similar-but-expired "alpha query" entry
    // must be skipped by the similarity loop, yielding an overall miss.
    let hit = cache.get("alpha queryx", 10);
    assert!(hit.is_none(), "expired similar entry must not match");
}

#[test]
fn test_jaccard_similarity_empty_inputs() {
    // Both empty -> 1.0 (documented: identical empty sets).
    assert_eq!(jaccard_similarity(&[], &[]), 1.0);
    // Exactly one empty -> 0.0 (no overlap possible).
    assert_eq!(jaccard_similarity(&[1, 2], &[]), 0.0);
    assert_eq!(jaccard_similarity(&[], &[3, 4]), 0.0);
}

// ============================================================
// 回归锁（BUG-20261130-067）：TTL 过期精确命中路径曾只删 cache 不删
// lru_list——幽灵键滞留队头，evict_lru 弹到它时 cache.remove 返回
// None = 白淘汰，缓存越过 max_size 无界增长。修复后：过期路径
// remove_entry 双结构同步删 + evict_lru 幽灵头跳过兜底。
// ============================================================

#[test]
fn test_cache_size_cap_survives_ttl_expiry_ghosts() {
    // 裕度（BUG-20261202-023）：ttl=1ms/sleep=10ms 时 put(d)→get(d) 间隙被
    // CI 负载抢线程 >1ms 即 d 自身过期，"newest entry must survive" 假红
    // （Windows shard2 实录）。100ms/500ms：过期侧 5x 裕度，新鲜侧 100ms。
    let cache = SearchCache::new(SearchCacheConfig {
        max_size: 2,
        ttl: Duration::from_millis(100),
    });
    cache.put("a", make_search_result("r", 1), 10);
    cache.put("b", make_search_result("r", 1), 10);
    std::thread::sleep(Duration::from_millis(500));

    // 精确命中但已过期 → 条目删除（含 lru_list 同步）→ 整体 miss。
    assert!(cache.get("a", 10).is_none(), "expired entry must miss");

    // 重灌两条新键：b 未过期仍在，c 顺位插入，d 触发淘汰——
    // 修复前：a 的幽灵键占 lru 队头，d 的淘汰弹到幽灵白干，size 超至 3。
    cache.put("c", make_search_result("r", 1), 10);
    cache.put("d", make_search_result("r", 1), 10);

    let stats = cache.stats();
    assert!(
        stats.size <= 2,
        "cache must never exceed max_size; got {} (ghost-key eviction leak)",
        stats.size
    );
    assert!(cache.get("d", 10).is_some(), "newest entry must survive");
    assert!(
        cache.get("c", 10).is_some(),
        "c was inserted after expiry, must survive"
    );
    assert!(
        cache.get("b", 10).is_none(),
        "b (LRU head at evict time) must be evicted"
    );
}

#[test]
fn test_evict_lru_skips_ghost_heads() {
    let cache = SearchCache::new(SearchCacheConfig {
        max_size: 10,
        ttl: Duration::from_secs(300),
    });
    cache.put("real-a", make_search_result("r", 1), 10);
    cache.put("real-b", make_search_result("r", 1), 10);

    // 人工制造幽灵头（防御性兜底路径的直测——正常路径已不可能产生）。
    {
        let mut inner = cache.inner.write();
        inner.lru_list.insert(0, "ghost".to_string());
    }

    cache.evict_lru();

    // 修复后：幽灵头被跳过（不占名额也不 no-op），真实 LRU 头 real-a
    // 照常被逐出——淘汰动作真实发生而非被幽灵吃掉。（用 size 断言而非
    // get——"real-a"/"real-b" trigram 相似，精确 miss 会被相似匹配救回。）
    assert_eq!(
        cache.stats().size,
        1,
        "eviction must skip the ghost head and still evict exactly one real entry"
    );
    assert!(cache.get("real-b", 10).is_some());
}

#[test]
fn test_expired_entry_removal_keeps_lru_consistent() {
    // 裕度（BUG-20261202-023）：同 ghosts 锁——y/z/w 的 put→get 间隙被 CI
    // 负载抢线程 >1ms 即自过期假红。100ms/500ms：过期侧 5x，新鲜侧 100ms。
    let cache = SearchCache::new(SearchCacheConfig {
        max_size: 3,
        ttl: Duration::from_millis(100),
    });
    cache.put("x", make_search_result("r", 1), 10);
    std::thread::sleep(Duration::from_millis(500));

    // 过期精确命中 → 双结构同步删 → 再 put 同键不产生 lru 重复条目。
    assert!(cache.get("x", 10).is_none());
    cache.put("x", make_search_result("r", 1), 10);
    cache.put("y", make_search_result("r", 1), 10);
    cache.put("z", make_search_result("r", 1), 10);
    cache.put("w", make_search_result("r", 1), 10); // evicts x (LRU)

    assert!(cache.get("x", 10).is_none(), "x must be evicted normally");
    assert!(cache.get("y", 10).is_some());
    assert!(cache.get("z", 10).is_some());
    assert!(cache.get("w", 10).is_some());
    assert!(cache.stats().size <= 3);
}

// Structural (dead-defensive; do NOT exempt):
// - search_cache.rs ~136 (`key == query` continue in the similarity loop):
//   when the loop is reached with a key equal to the query, the exact-match
//   branch above has already REMOVED the entry (expired) or returned, so the
//   loop can never observe the query key itself.

// ============================================================
// BUG-20261203-038 回归锁：缓存条目 limit 维度命中校验
// ============================================================

#[test]
fn test_cache_small_entry_not_served_for_bigger_limit() {
    let cache = SearchCache::new(SearchCacheConfig::default());
    cache.put("pdf", make_search_result("test", 3), 5);
    // 请求 limit 超过条目承载 limit = miss（不得静默少给结果）。
    assert!(cache.get("pdf", 50).is_none());
    // 相同/更小 limit 正常命中。
    assert!(cache.get("pdf", 5).is_some());
    let stats = cache.stats();
    assert_eq!(stats.miss_count, 1);
    assert_eq!(stats.hit_count, 1);
}

#[test]
fn test_cache_down_clamps_and_marks_truncated() {
    let cache = SearchCache::new(SearchCacheConfig::default());
    cache.put("pdf", make_search_result("test", 10), 50);
    let hit = cache.get("pdf", 5).unwrap();
    let g = hit.first().unwrap();
    assert_eq!(g.results.len(), 5);
    assert!(g.truncated, "down-clamp must mark truncated");
}

#[test]
fn test_cache_similar_match_respects_limit_dimension() {
    let cache = SearchCache::new(SearchCacheConfig::default());
    cache.put("pdf converter tool", make_search_result("test", 3), 3);
    // 相似查询请求更大 limit：条目不满足 → miss。
    assert!(cache.get("pdf converter", 10).is_none());
    // 请求 ≤ 条目 limit：相似命中。
    assert!(cache.get("pdf converter", 3).is_some());
}

#[test]
fn test_cache_zero_limit_always_hit_eligible() {
    let cache = SearchCache::new(SearchCacheConfig::default());
    cache.put("pdf", make_search_result("test", 3), 5);
    // limit=0 = 不限量，小条目也可命中。
    assert!(cache.get("pdf", 0).is_some());
}

#[test]
fn similarity_tie_breaks_deterministically() {
    // BUG-20261208-065 回归锁：best_match 平分原由 HashMap 迭代序
    // （RandomState）决定选中条目——同查询同缓存态跨重启/缓存增长重排
    // 返回不同结果。修复后平局恒取字典序更小键；更高分恒胜平局规则。
    // Dice 构造（查询 "abcdef" 的 T = abc/bcd/cde/def，|T|=4）：
    //   abcdefg  → |S|=5, ∩=4, Dice=8/9≈0.889（更高分，恒胜）
    //   abcdefgh → |S|=6, ∩=4, Dice=8/10=0.8（平分层，字典序小者）
    //   abcdefij → |S|=6, ∩=4, Dice=8/10=0.8（平分层，字典序大者）
    let cache = SearchCache::new(SearchCacheConfig::default());
    cache.put("abcdefgh", make_search_result("reg-h", 1), 10);
    cache.put("abcdefij", make_search_result("reg-ij", 1), 10);
    cache.put("abcdefg", make_search_result("reg-g", 1), 10);
    let hit = cache.get("abcdef", 10).expect("相似匹配应命中");
    assert_eq!(
        hit[0].registry_name, "reg-g",
        "更高分条目应恒胜（与迭代序无关）"
    );

    // 纯平局对（无更高分条目）：恒取字典序更小键，非 RandomState 抽签。
    let cache = SearchCache::new(SearchCacheConfig::default());
    cache.put("abcdefgh", make_search_result("reg-h", 1), 10);
    cache.put("abcdefij", make_search_result("reg-ij", 1), 10);
    let hit = cache.get("abcdef", 10).expect("平局相似匹配应命中");
    assert_eq!(hit[0].registry_name, "reg-h", "平分应恒取字典序更小键");
}

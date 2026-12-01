//! 用户配置 pattern 的 regex 编译缓存（单一真相源）。
//!
//! 消费者（都是「用户配置的正则 × 每次调用重编译」热路径）：
//! - `nemesis-security::matcher`：ABAC Layer 3 三入口（path/command/domain），
//!   每次工具调用 × 每条规则评估；
//! - `nemesis-agent::cc_hooks`：hook group matcher，每次工具调用 × 每组。
//!
//! key = 调用方变换后的**最终 regex 串**（wildcard_to_regex / escape 等变换
//! 是廉价字符串操作，贵的只是 `Regex::new` 编译，几十微秒级）。模式串来自
//! 用户规则配置（有界集合），cap 超限整体清空兜底。编译失败（Err）不缓存
//! ——调用方各自保持既定的「非法 pattern 诚实退化」语义（ABAC → false /
//! cc_hooks → 字面量子串匹配），坏配置不毒化缓存、每次诚实重试编译。

use parking_lot::Mutex;
use regex::Regex;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

/// 全局编译缓存。锁内只做查表/插入/清空（无 panic 路径），parking_lot 无毒化。
static CACHE: LazyLock<Mutex<HashMap<String, Arc<Regex>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 缓存上限：规则集规模的有界安全网（正常部署远到不了）。
const CACHE_CAP: usize = 1024;

/// 按最终 regex 串取编译产物（命中缓存 / 编译后入缓存 / 非法返回 None）。
pub fn compiled(regex_pattern: &str) -> Option<Arc<Regex>> {
    let mut cache = CACHE.lock();
    if let Some(re) = cache.get(regex_pattern) {
        return Some(Arc::clone(re));
    }
    let re = Arc::new(Regex::new(regex_pattern).ok()?);
    if cache.len() >= CACHE_CAP {
        cache.clear();
    }
    cache.insert(regex_pattern.to_string(), Arc::clone(&re));
    Some(re)
}

/// 当前缓存条目数（可观测/测试面；并发下只是近似值）。
pub fn cache_len() -> usize {
    CACHE.lock().len()
}

#[cfg(test)]
mod tests;

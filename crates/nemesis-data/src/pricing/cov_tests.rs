//! PricingTable 匹配语义补充测试（trim / 空串 / bare-suffix 情况说明）。
//!
//! 情况说明：`by_alias.get(bare)` 第 4 级匹配分支要求「某条目的 alias
//! 不等于任何条目的 model_id」——当前内嵌快照（build.rs 精简 + extras
//! 合并）里所有 alias 都与某个 model_id 重合，该分支在快照数据下
//! 不可达（第 3 级 by_id(bare) 先命中）。这里固化为文档测试：对快照里
//! 真实存在的 alias 走 `vendor/<alias>` 形态能命中（无论经第 3 还是
//! 第 4 级），下载层（PricingStore::lookup）的四级匹配由其自有测试覆盖。

use crate::pricing::PricingTable;

/// `vendor/<alias>` 形态命中：bare-suffix 匹配语义对配置里的
/// `provider/model` 名生效。
// 内嵌表依赖（从 embedded entries 取真实 alias）→ 随 pricing-embed。
#[cfg(feature = "pricing-embed")]
#[test]
fn lookup_bare_suffix_resolves_alias() {
    let table = PricingTable::embedded();
    let alias = table
        .entries()
        .iter()
        .flat_map(|e| e.aliases.iter())
        .find(|a| !a.is_empty() && !a.contains('/'))
        .expect("embedded table has an entry with an alias")
        .clone();

    let qualified = format!("some-vendor/{alias}");
    let hit = table.lookup(&qualified).expect("bare-suffix must resolve");
    assert!(
        hit.aliases.iter().any(|a| a == &alias) || hit.model_id == alias,
        "resolved entry should correspond to alias {alias} (got {})",
        hit.model_id
    );
}

/// 带首尾空白的输入 trim 后仍命中；纯空白 → None。
#[cfg(feature = "pricing-embed")]
#[test]
fn lookup_trims_whitespace() {
    let table = PricingTable::embedded();
    let id = table.entries()[0].model_id.clone();
    let padded = format!("  {id}  ");
    assert!(table.lookup(&padded).is_some());
    assert!(table.lookup("   ").is_none());
}

// —— 条目侧裸尾段（BUG-20261215-016）——

/// 性质扫（快照刷新免疫）：全部内嵌条目的复合 id 裸尾段必须裸名可达。
/// 缺条目侧 bare 索引时该性质对任何复合条目红（快照 84% 复合、1876 条
/// 复合-only——`azure/gpt-35-turbo` 这类裸名查询恒 miss → 兜底层静默
/// 0.0）。断言动态取自表自身，官方构建 NEMESIS_PRICES_REFRESH 换表不破。
#[cfg(feature = "pricing-embed")]
#[test]
fn lookup_entries_side_bare_tail_full_table_sweep() {
    let table = PricingTable::embedded();
    assert!(!table.entries().is_empty(), "embedded table present");
    for e in table.entries() {
        assert!(
            table.lookup(&e.model_id).is_some(),
            "exact id must hit: {}",
            e.model_id
        );
        let bare = e.model_id.rsplit('/').next().unwrap_or(e.model_id.as_str());
        assert!(
            table.lookup(bare).is_some(),
            "entries-side bare tail must hit: {} (id={})",
            bare,
            e.model_id
        );
        if e.model_id.contains('/') {
            let qualified = format!("our-vendor/{bare}");
            assert!(
                table.lookup(&qualified).is_some(),
                "qualified query bare-suffix must hit: {} (id={})",
                qualified,
                e.model_id
            );
        }
    }
}

/// 分层集成：空自定义 + 无下载层（默认态）→ PricingStore 兜底臂必须能
/// 用裸名命中内嵌复合条目（`PricingStore::lookup:280` 兜底点；001 修复
/// 只覆盖 custom/downloaded 两层）。
#[cfg(feature = "pricing-embed")]
#[test]
fn pricing_store_layered_fallback_hits_composite_bare() {
    use crate::pricing_store::PricingStore;
    let dir = std::env::temp_dir().join(format!(
        "nb-pricing-cov16-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let store = PricingStore::open(&dir).unwrap();
    let composite = crate::pricing::PricingTable::embedded()
        .entries()
        .iter()
        .find(|e| e.model_id.contains('/'))
        .expect("embedded table has composite ids")
        .model_id
        .clone();
    let bare = composite.rsplit('/').next().unwrap().to_string();
    assert!(
        store.lookup(&bare).is_some(),
        "layered fallback must hit bare tail of composite entry: {bare} (id={composite})"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

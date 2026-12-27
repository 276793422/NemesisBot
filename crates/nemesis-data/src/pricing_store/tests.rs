//! [`super::PricingStore`] 分层价目表测试：临时目录落盘真实文件——
//! 原子写 / 损坏降级 / 三层优先级都按真实磁盘行为验证。

use super::*;
use crate::models::{ModelPricing, PriceTier};

fn tmp_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("nb-pricing-store-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn entry(id: &str, input: f64, output: f64) -> ModelPricing {
    ModelPricing {
        model_id: id.to_string(),
        display_name: "test".to_string(),
        input_cost_per_million: input,
        output_cost_per_million: output,
        cache_read_cost_per_million: 0.0,
        cache_creation_cost_per_million: 0.0,
        max_input_tokens: None,
        max_output_tokens: None,
        aliases: Vec::new(),
        price_tiers: None,
    }
}

fn fresh_store(name: &str) -> (PathBuf, PricingStore) {
    let dir = tmp_dir(name);
    let store = PricingStore::open(&dir).unwrap();
    (dir, store)
}

#[cfg(feature = "pricing-embed")]
#[test]
fn empty_store_falls_through_to_embedded() {
    let (_dir, store) = fresh_store("empty");
    // 内置表含 gpt-4o（离线兜底）；自定义/下载层为空。
    let p = store.lookup("gpt-4o").expect("embedded fallback");
    assert_eq!(p.model_id, "gpt-4o");
    assert!(store.list_downloaded().is_none());
    assert!(store.list_custom().is_empty());
}

#[cfg(feature = "pricing-embed")]
#[test]
fn custom_overrides_downloaded_and_embedded() {
    let (_dir, store) = fresh_store("priority");
    // 下载层有 gpt-4o（来自"下载"）；自定义层覆盖它。
    store
        .replace_downloaded(
            vec![entry("gpt-4o", 99.0, 99.0), entry("glm-4.7", 8.0, 8.0)],
            PricingMeta {
                entry_count: 2,
                ..Default::default()
            },
        )
        .unwrap();
    let got = store.lookup("gpt-4o").unwrap();
    assert_eq!(got.input_cost_per_million, 99.0, "downloaded layer visible");

    let mut custom = entry("gpt-4o", 1.5, 7.5);
    custom.aliases = vec!["my-gpt4o".to_string()];
    store.upsert_custom(custom).unwrap();

    let got = store.lookup("gpt-4o").unwrap();
    assert_eq!(got.input_cost_per_million, 1.5, "custom > downloaded");
    // 自定义别名也命中。
    assert_eq!(store.lookup("my-gpt4o").unwrap().model_id, "gpt-4o");
    // 下载层条目仍可达。
    assert_eq!(store.lookup("glm-4.7").unwrap().input_cost_per_million, 8.0);
    // 内置兜底仍可达（claude-sonnet-4-5 在内置 36 表内）。
    assert_eq!(
        store.lookup("claude-sonnet-4-5").unwrap().model_id,
        "claude-sonnet-4-5"
    );
}

#[test]
fn provider_qualified_name_hits_bare_suffix() {
    let (_dir, store) = fresh_store("suffix");
    store
        .replace_downloaded(
            vec![entry("deepseek-chat", 0.27, 1.1)],
            PricingMeta::default(),
        )
        .unwrap();
    // 我们的配置名是 provider/model 形状。
    let p = store.lookup("deepseek/deepseek-chat").unwrap();
    assert_eq!(p.model_id, "deepseek-chat");
}

#[test]
fn cost_math_matches_cost_from_pricing() {
    let (_dir, store) = fresh_store("cost");
    store
        .replace_downloaded(vec![entry("m1", 2.5, 10.0)], PricingMeta::default())
        .unwrap();
    // (1e6 - 2e5 - 3e5) * 2.5 + 2e5 * 10 / 1e6 … 全部 per-million /1e6。
    let cost = store.compute_cost_usd("m1", 1_000_000, 200_000, 200_000, 300_000);
    let expect = crate::cost_from_pricing(
        &entry("m1", 2.5, 10.0),
        1_000_000,
        200_000,
        200_000,
        300_000,
    );
    assert!((cost - expect).abs() < 1e-12);
    assert_eq!(store.compute_cost_usd("unknown-model", 100, 100, 0, 0), 0.0);
}

#[cfg(feature = "pricing-embed")]
#[test]
fn corrupt_custom_file_degrades_and_survives() {
    let (dir, store) = fresh_store("corrupt");
    store.upsert_custom(entry("keep", 3.0, 3.0)).unwrap();
    // 写坏自定义文件后重开 → 自定义层丢弃（降级），下载/内置层继续。
    std::fs::write(dir.join(CUSTOM_FILE), "{not json").unwrap();
    let reopened = PricingStore::open(&dir).unwrap();
    assert!(
        reopened.lookup("keep").is_none(),
        "corrupt custom layer dropped"
    );
    assert!(reopened.lookup("gpt-4o").is_some(), "embedded still works");
}

#[test]
fn upsert_is_idempotent_and_remove_reports_missing() {
    let (_dir, store) = fresh_store("upsert");
    store.upsert_custom(entry("x", 1.0, 1.0)).unwrap();
    store.upsert_custom(entry("x", 2.0, 2.0)).unwrap();
    assert_eq!(store.list_custom().len(), 1);
    assert_eq!(store.list_custom()[0].input_cost_per_million, 2.0);
    assert!(store.remove_custom("x").unwrap());
    assert!(
        !store.remove_custom("x").unwrap(),
        "second remove = not found"
    );
}

#[test]
fn persistence_across_reopen() {
    let (dir, store) = fresh_store("persist");
    store
        .replace_downloaded(
            vec![entry("dl-model", 5.0, 5.0)],
            PricingMeta {
                etag: Some("\"abc\"".to_string()),
                fetched_at: Some(1_700_000_000),
                source_url: Some("https://example.test/table.json".to_string()),
                entry_count: 1,
                last_attempt_ok: Some(true),
            },
        )
        .unwrap();
    store.upsert_custom(entry("cust-model", 7.0, 7.0)).unwrap();

    let reopened = PricingStore::open(&dir).unwrap();
    assert_eq!(
        reopened.lookup("dl-model").unwrap().input_cost_per_million,
        5.0
    );
    assert_eq!(
        reopened
            .lookup("cust-model")
            .unwrap()
            .input_cost_per_million,
        7.0
    );
    let meta = reopened.meta();
    assert_eq!(meta.etag.as_deref(), Some("\"abc\""));
    assert_eq!(meta.entry_count, 1);
    assert_eq!(reopened.list_downloaded().unwrap().len(), 1);
}

#[test]
fn failed_fetch_updates_meta_but_keeps_table() {
    let (_dir, store) = fresh_store("failfetch");
    store
        .replace_downloaded(vec![entry("dl-model", 5.0, 5.0)], PricingMeta::default())
        .unwrap();
    store
        .record_failed_fetch("https://mirror.test/table.json")
        .unwrap();
    // 表保留 + meta 刷新。
    assert_eq!(
        store.lookup("dl-model").unwrap().input_cost_per_million,
        5.0
    );
    assert_eq!(
        store.meta().source_url.as_deref(),
        Some("https://mirror.test/table.json")
    );
    assert!(store.meta().fetched_at.is_some());
}

// BUG-20261227-070：失败留痕旗标。record_failed_fetch 打 Some(false)
// （source_url/fetched_at 届时是「尝试目标/时间」语义，CLI list 按旗标
// 换诚实标签），成功替换/import 打 Some(true)——旗标随 meta 落盘、
// 跨进程重开存活。source_url/fetched_at 本体写入行为不变（既有钉
// failed_fetch_updates_meta_but_keeps_table 不受影响）。
#[test]
fn failed_fetch_marks_attempt_failure_then_success_resets_flag() {
    let (_dir, store) = fresh_store("attempt-flag");
    store
        .replace_downloaded(
            vec![entry("dl-model", 5.0, 5.0)],
            PricingMeta {
                entry_count: 1,
                last_attempt_ok: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .record_failed_fetch("https://mirror.test/table.json")
        .unwrap();
    assert_eq!(
        store.meta().last_attempt_ok,
        Some(false),
        "failure must mark the attempt flag"
    );
    store
        .replace_downloaded(
            vec![entry("dl-model", 6.0, 6.0)],
            PricingMeta {
                entry_count: 1,
                last_attempt_ok: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        store.meta().last_attempt_ok,
        Some(true),
        "success must reset the attempt flag"
    );
}

// ---------------------------------------------------------------------------
// 写入门禁（BUG-20261115-020 横向收口）：upsert_custom 拒绝有限性/非负
// 违规条目且不落盘——CLI 与 WSAPI 两个写入口的单一共享闸，存储层不变量
// 「自定义条目价目列必须有限非负」。
// ---------------------------------------------------------------------------

#[test]
fn upsert_custom_rejects_negative_prices_and_does_not_persist() {
    let (_dir, store) = fresh_store("neg-gate");
    for (label, input, output) in [
        ("negative input", -1.0, 2.0),
        ("negative output", 1.0, -2.0),
        ("negative cache_read", 1.0, 2.0),
    ] {
        let mut e = entry("neg-model", input, output);
        if label == "negative cache_read" {
            e.cache_read_cost_per_million = -0.1;
        }
        let err = store.upsert_custom(e).unwrap_err();
        assert!(err.contains("不能为负"), "{label} 必须 loud 拒绝：{err}");
    }
    assert!(store.list_custom().is_empty(), "失败路径不得落任何条目");
}

#[test]
fn upsert_custom_rejects_non_finite_and_blank_id() {
    let (_dir, store) = fresh_store("finite-gate");
    let mut e = entry("nan-model", f64::NAN, 2.0);
    assert!(
        store
            .upsert_custom(e.clone())
            .unwrap_err()
            .contains("有限数值")
    );
    e = entry("inf-model", 1.0, f64::INFINITY);
    assert!(store.upsert_custom(e).unwrap_err().contains("有限数值"));
    e = entry("   ", 1.0, 2.0);
    assert!(
        store
            .upsert_custom(e)
            .unwrap_err()
            .contains("modelId 不能为空")
    );
    assert!(store.list_custom().is_empty(), "失败路径不得落任何条目");
}

#[test]
fn upsert_custom_rejects_bad_tiers() {
    let (_dir, store) = fresh_store("tier-gate");
    let mut e = entry("tier-model", 1.0, 2.0);
    e.price_tiers = Some(vec![PriceTier {
        min_prompt_tokens: 200_000,
        input_cost_per_million: Some(-3.0),
        output_cost_per_million: Some(9.0),
        cache_read_cost_per_million: None,
        cache_creation_cost_per_million: None,
    }]);
    let err = store.upsert_custom(e).unwrap_err();
    assert!(err.contains("阶梯 input 价不能为负"), "{err}");

    let mut e = entry("tier-model2", 1.0, 2.0);
    e.price_tiers = Some(vec![PriceTier {
        min_prompt_tokens: -1,
        input_cost_per_million: Some(3.0),
        output_cost_per_million: Some(9.0),
        cache_read_cost_per_million: None,
        cache_creation_cost_per_million: None,
    }]);
    let err = store.upsert_custom(e).unwrap_err();
    assert!(err.contains("阈值不能为负"), "{err}");

    // 合法阶梯照常入库（闸不误伤）。
    let mut ok = entry("tier-model3", 1.0, 2.0);
    ok.price_tiers = Some(vec![PriceTier {
        min_prompt_tokens: 0,
        input_cost_per_million: Some(3.0),
        output_cost_per_million: Some(9.0),
        cache_read_cost_per_million: None,
        cache_creation_cost_per_million: None,
    }]);
    store.upsert_custom(ok).unwrap();
    assert_eq!(store.list_custom().len(), 1, "合法条目必须入库");
}

// BUG-20261118-157：下载层条目数闸（MIN_FILTERED_ENTRIES 单一真相源）。
// 阈值以下诚实报错（不落下载层），阈值上照常放行——网络拉取 / CLI import
// / Dashboard import 三个入口共用本函数（e2e 行为由 nemesis-web
// pricing_sync 测试覆盖）。
#[test]
fn downloaded_entry_count_gate_rejects_small_tables() {
    let small: Vec<ModelPricing> = (0..2).map(|i| entry(&format!("s{i}"), 1.0, 2.0)).collect();
    let err = validate_downloaded_entries(&small).unwrap_err();
    assert!(err.contains("条目数过少"), "{err}");
    assert!(err.contains(&format!("< {MIN_FILTERED_ENTRIES}")), "{err}");

    // 门槛值（== MIN_FILTERED_ENTRIES）放行；超阈值同样放行。
    let at_threshold: Vec<ModelPricing> = (0..MIN_FILTERED_ENTRIES)
        .map(|i| entry(&format!("t{i}"), 1.0, 2.0))
        .collect();
    assert_eq!(
        validate_downloaded_entries(&at_threshold).unwrap(),
        MIN_FILTERED_ENTRIES
    );
    let above: Vec<ModelPricing> = (0..MIN_FILTERED_ENTRIES + 5)
        .map(|i| entry(&format!("a{i}"), 1.0, 2.0))
        .collect();
    assert_eq!(
        validate_downloaded_entries(&above).unwrap(),
        MIN_FILTERED_ENTRIES + 5
    );
}

// ---------------------------------------------------------------------------
// BUG-20261214-001：外部写者（CLI 独立进程 / 手编文件）改盘后，运行中
// 实例的内存快照看不见——lookup/list 读路径必须按文件指纹热载。
// ---------------------------------------------------------------------------

#[test]
fn external_custom_write_is_visible_without_reopen() {
    let (dir, store) = fresh_store("hotreload-custom");
    // 下载层先有 testai-2.0（模拟此前 import/update）。
    store
        .replace_downloaded(vec![entry("testai-2.0", 2.0, 8.0)], Default::default())
        .unwrap();
    assert_eq!(
        store.lookup("testai-2.0").unwrap().input_cost_per_million,
        2.0
    );
    // 模拟 CLI 独立进程直写 pricing_custom.json（store 不经任何内存变更 API）。
    let custom = vec![entry("testai-2.0", 1.0, 4.0)];
    std::fs::write(
        dir.join(super::CUSTOM_FILE),
        serde_json::to_string(&custom).unwrap(),
    )
    .unwrap();
    // 同一 store 实例必须看到外部写入（热载），自定义层赢优先级。
    let p = store
        .lookup("testai-2.0")
        .expect("custom after external write");
    assert_eq!(p.input_cost_per_million, 1.0);
    assert_eq!(p.output_cost_per_million, 4.0);
}

#[test]
fn external_custom_removal_falls_back_to_downloaded() {
    let (dir, store) = fresh_store("hotreload-remove");
    store.upsert_custom(entry("m1", 1.0, 1.0)).unwrap();
    store
        .replace_downloaded(vec![entry("m1", 2.0, 2.0)], Default::default())
        .unwrap();
    assert_eq!(store.lookup("m1").unwrap().input_cost_per_million, 1.0);
    // 外部删掉 custom 文件 → 查表回落下载层。
    std::fs::remove_file(dir.join(super::CUSTOM_FILE)).unwrap();
    let p = store.lookup("m1").expect("download fallback");
    assert_eq!(p.input_cost_per_million, 2.0);
}

#[test]
fn external_corrupt_custom_degrades_to_downloaded() {
    let (dir, store) = fresh_store("hotreload-corrupt");
    store
        .replace_downloaded(vec![entry("m1", 2.0, 2.0)], Default::default())
        .unwrap();
    // 外部写坏 custom 文件 → 该层按损坏降级忽略，查表回落下载层，不 panic。
    std::fs::write(dir.join(super::CUSTOM_FILE), "not-json{{").unwrap();
    let p = store
        .lookup("m1")
        .expect("download fallback on corrupt custom");
    assert_eq!(p.input_cost_per_million, 2.0);
    assert!(store.list_custom().is_empty());
}

// ---------------------------------------------------------------------------
// BUG-20261221-040：写路径（upsert_custom/remove_custom）跨进程热载——
// 读路径有指纹热载（20261214-001），写路径漏接：陈旧内存层合并整体覆盖
// 落盘，把外部写者（CLI 独立进程）刚写的条目静默抹掉 / 刚删的条目复活。
// ---------------------------------------------------------------------------

#[test]
fn upsert_custom_reloads_external_writes_before_merge() {
    let (dir, store) = fresh_store("writereload-upsert");
    // 实例 1 写入 A（内存层 = [A]）。
    store.upsert_custom(entry("m-a", 1.0, 1.0)).unwrap();
    // 确定性 mtime（BUG-20261215-008 同款收编，BUG-20261222-021）：热载闸
    // 是 mtime 指纹比对，Windows 相邻双写可同系统时间粒度 → 外部直写
    // mtime 与 priming 写相等 = 指纹「未变」= 热载不触发（CI 实证 shards
    // 6/8/9 同红）。回拨基线文件 mtime 拉开差值，外部写 mtime 必异于缓存。
    {
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(dir.join(super::CUSTOM_FILE))
            .expect("open baseline for mtime backdate");
        f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))
            .expect("backdate baseline mtime");
    }
    // 后半步（BUG-20261222-022）：回拨值必须经读路径播进缓存指纹——只回拨
    // 不重载时缓存仍是 priming 写的真实 mtime，外部写重新戳的「现在」与之
    // 同 tick 照样漏闸（首修漏此半步，CI 51106760463 复红实证）。
    assert_eq!(store.list_custom().len(), 1, "回拨重载不改内存内容");
    // 模拟 CLI 独立进程直写盘（实例 1 不经内存 API）：文件 = [A, B]。
    let external = vec![entry("m-a", 1.0, 1.0), entry("m-b", 2.0, 2.0)];
    std::fs::write(
        dir.join(super::CUSTOM_FILE),
        serde_json::to_string(&external).unwrap(),
    )
    .unwrap();
    // 实例 1 upsert C：无修复时以陈旧内存 [A] 合并 → 落盘 [A, C]，B 静默
    // 消失；修复后写前热载看到 [A, B] → 落盘 [A, B, C]。
    store.upsert_custom(entry("m-c", 3.0, 3.0)).unwrap();
    let listed = store.list_custom();
    let ids: Vec<&str> = listed.iter().map(|p| p.model_id.as_str()).collect();
    assert!(ids.contains(&"m-a"), "A 必须存活: {ids:?}");
    assert!(
        ids.contains(&"m-b"),
        "外部写入的 B 不得被陈旧合并抹掉: {ids:?}"
    );
    assert!(ids.contains(&"m-c"), "C 必须落盘: {ids:?}");
}

#[test]
fn remove_custom_reloads_external_writes_no_resurrection() {
    let (dir, store) = fresh_store("writereload-remove");
    store.upsert_custom(entry("m-a", 1.0, 1.0)).unwrap();
    store.upsert_custom(entry("m-b", 2.0, 2.0)).unwrap();
    // 确定性 mtime（BUG-20261215-008 同款收编，BUG-20261222-021）：回拨
    // 基线 mtime，外部直写必异于热载闸缓存指纹（Windows 同 tick 详见
    // upsert 用例注释）。
    {
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(dir.join(super::CUSTOM_FILE))
            .expect("open baseline for mtime backdate");
        f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))
            .expect("backdate baseline mtime");
    }
    // 后半步（BUG-20261222-022）：回拨值经读路径播进缓存指纹（详见 upsert
    // 用例注释）。
    assert_eq!(store.list_custom().len(), 2, "回拨重载不改内存内容");
    // 外部（CLI）删掉 m-a：文件 = [m-b]。
    let external = vec![entry("m-b", 2.0, 2.0)];
    std::fs::write(
        dir.join(super::CUSTOM_FILE),
        serde_json::to_string(&external).unwrap(),
    )
    .unwrap();
    // 实例 1 remove m-b：无修复时以陈旧内存 [A, B] 过滤 → 落盘 [A]，
    // 外部删除被复活；修复后写前热载看到 [B] → 落盘空。
    assert!(store.remove_custom("m-b").unwrap());
    assert!(
        store.list_custom().is_empty(),
        "外部已删的 m-a 不得被陈旧合并复活: {:?}",
        store.list_custom()
    );
}

// ---------------------------------------------------------------------------
// BUG-20261221-055：replace_downloaded 写前跨进程热载（BUG-20261221-040
// 同族收编）——rebuild 保留内存 custom 层；外部写者（CLI 独立进程）直写
// pricing_custom.json 后，陈旧 custom 随 rebuild 进内存，且紧随的
// refresh_fingerprint 把外部写后的盘面指纹钉成「已同步」，读路径指纹恒等
// 永不热载 → 外部条目对常驻实例隐身（盘上数据完好但查表/列表看不到），
// 直到下次外部写才自愈。写前与读路径/同族写路径同源重载。
// ---------------------------------------------------------------------------

#[test]
fn replace_downloaded_reloads_external_custom_writes() {
    let (dir, store) = fresh_store("writereload-replace");
    store.upsert_custom(entry("m-a", 1.0, 1.0)).unwrap();
    // 确定性 mtime（BUG-20261215-008 同款收编，BUG-20261222-021）：回拨
    // 基线 mtime，外部直写必异于热载闸缓存指纹（Windows 同 tick 详见
    // upsert 用例注释）。
    {
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(dir.join(super::CUSTOM_FILE))
            .expect("open baseline for mtime backdate");
        f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))
            .expect("backdate baseline mtime");
    }
    // 后半步（BUG-20261222-022）：回拨值经读路径播进缓存指纹（详见 upsert
    // 用例注释）。
    assert_eq!(store.list_custom().len(), 1, "回拨重载不改内存内容");
    // 模拟 CLI 独立进程直写盘（store 不经内存 API）：文件 = [A, B]。
    let external = vec![entry("m-a", 1.0, 1.0), entry("m-b", 2.0, 2.0)];
    std::fs::write(
        dir.join(super::CUSTOM_FILE),
        serde_json::to_string(&external).unwrap(),
    )
    .unwrap();
    // 实例 1 replace_downloaded：无修复时 rebuild 保留陈旧内存 [A] 且
    // refresh_fingerprint 毒化指纹（读路径永不自愈）→ B 隐身；修复后写前
    // 热载看到 [A, B] → rebuild 保留 [A, B]。
    store
        .replace_downloaded(vec![entry("dl-1", 5.0, 5.0)], Default::default())
        .unwrap();
    let listed = store.list_custom();
    let ids: Vec<&str> = listed.iter().map(|p| p.model_id.as_str()).collect();
    assert!(ids.contains(&"m-a"), "A 必须存活: {ids:?}");
    assert!(
        ids.contains(&"m-b"),
        "外部写入的 B 不得因指纹毒化隐身: {ids:?}"
    );
    // 下载层照常落位（本调用主语义不回归）。
    assert_eq!(store.lookup("dl-1").unwrap().input_cost_per_million, 5.0);
}

// BUG-20261214-001 第二张脸：条目侧裸尾段匹配——CLI/WSAPI 用户按配置名
// （provider/model）加的自定义条目，要能被裸名运行时模型命中；反向
// （条目裸名、查询带前缀）同样命中（对齐内嵌表查询侧语义）。
#[test]
fn custom_qualified_entry_matches_bare_runtime_name() {
    let (_dir, store) = fresh_store("bare-custom");
    // 下载层有裸名条目（低价）——自定义带前缀条目（高价）必须压过它。
    store
        .replace_downloaded(vec![entry("testai-2.0", 2.0, 8.0)], Default::default())
        .unwrap();
    store
        .upsert_custom(entry("test/testai-2.0", 1.0, 4.0))
        .unwrap();
    let p = store
        .lookup("testai-2.0")
        .expect("bare query hits qualified custom");
    assert_eq!(p.input_cost_per_million, 1.0);
    // 带前缀查询同样命中。
    let p = store
        .lookup("test/testai-2.0")
        .expect("qualified query hits");
    assert_eq!(p.input_cost_per_million, 1.0);
}

#[test]
fn downloaded_bare_entry_matches_qualified_query() {
    let (_dir, store) = fresh_store("bare-download");
    // 下载层条目裸名（LiteLLM 原名），查询带配置前缀。
    store
        .replace_downloaded(vec![entry("deepseek-chat", 3.0, 3.0)], Default::default())
        .unwrap();
    let p = store
        .lookup("deepseek/deepseek-chat")
        .expect("qualified query hits bare download entry");
    assert_eq!(p.input_cost_per_million, 3.0);
}

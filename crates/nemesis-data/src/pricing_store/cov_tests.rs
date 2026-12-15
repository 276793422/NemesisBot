//! PricingStore 分层价目表覆盖率补充测试（自定义层 alias 索引 / 下载层
//! 损坏降级 / lookup 四级匹配）。

use std::path::PathBuf;

use crate::models::ModelPricing;

fn temp_dir(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut path = std::env::temp_dir();
    path.push(format!(
        "nemesis_pricing_cov_{}_{}_{}",
        tag,
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    ));
    let _ = std::fs::remove_dir_all(&path);
    path
}

fn entry(id: &str, aliases: &[&str]) -> ModelPricing {
    ModelPricing {
        model_id: id.to_string(),
        display_name: id.to_string(),
        input_cost_per_million: 1.0,
        output_cost_per_million: 2.0,
        cache_read_cost_per_million: 0.0,
        cache_creation_cost_per_million: 0.0,
        max_input_tokens: None,
        max_output_tokens: None,
        aliases: aliases.iter().map(|s| s.to_string()).collect(),
        price_tiers: None,
    }
}

/// 自定义层带 alias 的条目：alias 索引（custom_alias_idx）建立后，
/// alias 直接命中（含 `vendor/alias` 前缀形态的 bare-suffix 命中）。
#[test]
fn custom_alias_lookup_hits_custom_layer() {
    let dir = temp_dir("custom_alias");
    {
        let store = crate::PricingStore::open(&dir).expect("open");
        store
            .upsert_custom(entry("my-model", &["my-alias", "legacy-name"]))
            .expect("upsert custom");
    }
    let reopened = crate::PricingStore::open(&dir).expect("reopen");
    let list = reopened.list_custom();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].aliases.len(), 2);

    // alias 直接命中
    let hit = reopened.lookup("my-alias").expect("alias hit");
    assert_eq!(hit.model_id, "my-model");
    // provider/alias 形态：bare-suffix 落 alias 命中
    let hit2 = reopened.lookup("vendor/my-alias").expect("bare alias hit");
    assert_eq!(hit2.model_id, "my-model");
    // 自定义优先于内嵌层：同名遮蔽内嵌条目
    let mine = reopened.lookup("my-model").expect("id hit");
    assert_eq!(mine.input_cost_per_million, 1.0);
}

/// 下载层文件损坏（非法 JSON）→ 打开成功、下载层静默降级为空。
#[cfg(feature = "pricing-embed")]
#[test]
fn corrupted_downloaded_file_degrades_to_none() {
    let dir = temp_dir("corrupt_downloaded");
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(dir.join("model_prices_downloaded.json"), "{not json").expect("write corrupt");

    let store = crate::PricingStore::open(&dir).expect("open with corrupt downloaded layer");
    assert!(store.list_downloaded().is_none(), "corrupt layer ignored");
    // 内嵌层仍可查（既有测试锚定的国内模型条目）。
    assert!(
        store.lookup("glm-4.7").is_some(),
        "embedded layer reachable"
    );
}

/// 下载层合法但为空数组（`Ok(_) => None` 分支）→ 同样视为无下载层。
#[test]
fn empty_downloaded_array_treated_as_absent() {
    let dir = temp_dir("empty_downloaded");
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(dir.join("model_prices_downloaded.json"), "[]").expect("write empty array");

    let store = crate::PricingStore::open(&dir).expect("open with empty downloaded layer");
    assert!(store.list_downloaded().is_none());
}

/// 下载层正常装载：lookup 命中下载层条目（自定义 > 下载 > 内嵌）。
#[test]
fn downloaded_layer_loads_and_lookups() {
    let dir = temp_dir("downloaded_ok");
    std::fs::create_dir_all(&dir).expect("mkdir");
    let entries = vec![entry("dl-model", &["dl-alias"])];
    std::fs::write(
        dir.join("model_prices_downloaded.json"),
        serde_json::to_string(&entries).expect("serialize"),
    )
    .expect("write");

    let store = crate::PricingStore::open(&dir).expect("open");
    let dl = store.list_downloaded().expect("downloaded layer present");
    assert_eq!(dl.len(), 1);
    assert_eq!(store.lookup("dl-model").expect("hit").model_id, "dl-model");
}

/// upsert_custom / remove_custom 写盘失败（磁盘满 / 权限 /
/// AV 锁）不得清空内存自定义层。原实现 `mem::take` 后
/// `write_json_atomic(...)?` 提前返回——磁盘旧文件完好，内存层却被清空，
/// pricing 查表静默丢失全部自定义覆盖直到进程重启（remove 的 no-op 分支
/// 注释「没删东西也要把 take 走的还回去」证明还回义务已知，唯独漏了写盘
/// 失败路径）。阻断写盘的手法（后写路径委托唯一临时名
/// 权威 helper，固定 `.tmp` 路径预置注入失效）：目标文件
/// `pricing_custom.json` 本体预置为目录，helper 的 rename 落盘必失败
///（目录不可被文件 rename 替换）。
///
/// BUG-20261214-001 契约演化：读路径热载后「写盘失败冻结内存层」的旧
/// 不变量升级为「内存 = 盘上真相」——目标路径被目录占位时，盘上该层
/// 不可读（与重启后 open() 所见一致），读路径降级为空层 + warn；两次
/// 被阻断的写操作本身仍响亮返回 Err（用户可见性不变）。
#[test]
fn custom_write_failure_reports_err_and_reads_follow_disk() {
    let dir = temp_dir("custom_wr_fail");
    std::fs::create_dir_all(&dir).expect("mkdir");
    let store = crate::PricingStore::open(&dir).expect("open");
    store
        .upsert_custom(entry("keep-me", &[]))
        .expect("基线 upsert 应成功");
    // BUG-20261215-008：确定性 mtime。热载闸是指纹（custom 文件 mtime）比对；
    // 原子写 rename 保留写盘时刻 mtime，紧随的 remove+create_dir 在快机上可
    // 落同一系统时间粒度窗 → 目录 mtime 与旧文件 mtime 相等 = 指纹「未变」
    // = 热载不触发（CI 复红签名 list=1）。回拨基线文件 mtime 拉开差值，下
    // 方 list_custom 触发热载把指纹刷成回拨值——随后目录占位的 mtime 必不
    // 等于它。
    {
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(dir.join("pricing_custom.json"))
            .expect("open baseline for mtime backdate");
        f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))
            .expect("backdate baseline mtime");
    }
    assert_eq!(store.list_custom().len(), 1);

    // 阻断写盘：目标文件本体换成目录 → rename 必失败。
    std::fs::remove_file(dir.join("pricing_custom.json")).expect("remove baseline file");
    std::fs::create_dir(dir.join("pricing_custom.json")).expect("block target path");

    let err = store
        .upsert_custom(entry("new-one", &[]))
        .expect_err("写盘被阻断应报错");
    assert!(!err.is_empty(), "错误信息不应为空");
    // 热载契约：盘上该层不可读（目录占位）→ 读路径降级为空层，
    // 与重启后 open() 所见一致；被阻断的 upsert 仍未落盘。
    assert_eq!(
        store.list_custom().len(),
        0,
        "盘上层不可读时读路径降级为空（got err={err}）"
    );

    // 热载已把内存层降级为空 → remove 找不到目标走「没删东西」诚实臂
    // （Ok(false)，不触盘）；目录占位仍保证该路径不可写。
    let removed = store
        .remove_custom("keep-me")
        .expect("空层 remove 诚实返回");
    assert!(!removed, "空层 remove 应返回 false（无目标可删）");
    assert_eq!(
        store.list_custom().len(),
        0,
        "盘上层不可读时读路径保持降级空层"
    );
}

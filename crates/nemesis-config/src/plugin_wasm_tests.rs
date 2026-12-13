//! plugin_wasm 开关文件单测（临时目录隔离，无全局状态）。

use crate::plugin_wasm::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

// set_enabled/set_config/remove 走 config_write_lock（进程级串行锁）；
// 读路径迁移写（load_switches/switch）同样全程罩锁
// （迁移是 RMW+删旧文件，零锁时与开关写互相以旧底覆盖、迁移数据不可恢复）；
// 写侧走 write_file_atomic 唯一临时名（同毫秒撞名已消除）。
static SERIAL: Mutex<()> = Mutex::new(());

fn temp_config_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nb_plugin_wasm_{}_{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn legacy_instance(config_dir: &Path, slug: &str, entries: &str) {
    let dir = config_dir.join("plugins");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{slug}.json")),
        format!(r#"{{"enabled":true,"entries":{entries}}}"#),
    )
    .unwrap();
}

#[test]
fn missing_file_and_slug_default_to_disabled() {
    let dir = temp_config_dir("missing");
    let _g = SERIAL.lock().unwrap();
    // 文件/键缺席 = 未启用（与 native 的缺省启用相反）；纯读不得落盘
    let sw = switch(&dir, "my-plugin");
    assert!(!sw.enabled);
    assert!(sw.config.is_empty());
    assert!(!plugin_wasm_config_path(&dir).exists(), "纯读不得落盘");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn set_enabled_roundtrip_preserves_other_entries_and_config() {
    let dir = temp_config_dir("roundtrip");
    let _g = SERIAL.lock().unwrap();
    set_enabled(&dir, "alpha", true).unwrap();
    set_enabled(&dir, "beta", false).unwrap();
    let mut cfg = BTreeMap::new();
    cfg.insert("include_spaces".to_string(), serde_json::json!("true"));
    set_config(&dir, "alpha", cfg).unwrap();

    assert!(switch(&dir, "alpha").enabled);
    assert_eq!(
        switch(&dir, "alpha").config.get("include_spaces"),
        Some(&serde_json::json!("true"))
    );
    assert!(!switch(&dir, "beta").enabled);
    assert!(!switch(&dir, "gamma").enabled, "未记录 slug 缺省 false");
    // 翻回不改 config
    set_enabled(&dir, "alpha", false).unwrap();
    let sw = switch(&dir, "alpha");
    assert!(!sw.enabled);
    assert_eq!(
        sw.config.get("include_spaces"),
        Some(&serde_json::json!("true")),
        "开关翻转不得抹掉实例配置"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn remove_is_idempotent_and_only_touches_target() {
    let dir = temp_config_dir("remove");
    let _g = SERIAL.lock().unwrap();
    set_enabled(&dir, "alpha", true).unwrap();
    set_enabled(&dir, "beta", true).unwrap();
    assert!(switch(&dir, "alpha").enabled); // 落盘就绪
    remove(&dir, "alpha").unwrap();
    remove(&dir, "alpha").unwrap(); // 幂等
    assert!(!switch(&dir, "alpha").enabled);
    assert!(switch(&dir, "beta").enabled, "只摘目标条目");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn corrupt_file_is_fail_closed() {
    let dir = temp_config_dir("corrupt");
    std::fs::write(plugin_wasm_config_path(&dir), "{ not valid json !!!").unwrap();
    // 损坏 = 全部未启用（与 native 的 fail-open 相反——没明确开就不加载）
    let all = load_switches(&dir);
    assert!(all.is_empty(), "损坏文件须 fail-closed 空 map");
    assert!(!switch(&dir, "alpha").enabled);
    // 损坏文件上写 = 以空底重建（无法解析无从保留）
    set_enabled(&dir, "alpha", true).unwrap();
    assert!(switch(&dir, "alpha").enabled);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn legacy_instance_migrates_with_enabled_forced_false() {
    let dir = temp_config_dir("legacy_migrate");
    let _g = SERIAL.lock().unwrap();
    legacy_instance(&dir, "old-plugin", r#"{"k1":"v1","k2":"v2"}"#);
    // 首次读触发迁移：条目并入（enabled 强制 false）、config 保留、旧文件删除
    let sw = switch(&dir, "old-plugin");
    assert!(
        !sw.enabled,
        "迁移后 enabled 必须强制 false（新纪律全量接管）"
    );
    assert_eq!(sw.config.get("k1"), Some(&serde_json::json!("v1")));
    assert_eq!(sw.config.get("k2"), Some(&serde_json::json!("v2")));
    assert!(
        !dir.join("plugins/old-plugin.json").exists(),
        "旧实例文件应已删除"
    );
    assert!(!dir.join("plugins").exists(), "空旧目录应顺手清掉");
    // 迁移结果落盘——重读稳定
    let again = switch(&dir, "old-plugin");
    assert_eq!(again.enabled, sw.enabled);
    assert_eq!(again.config, sw.config);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn legacy_migration_via_load_switches_and_discard_conflict() {
    let dir = temp_config_dir("legacy_load");
    let _g = SERIAL.lock().unwrap();
    legacy_instance(&dir, "gone", r#"{"a":"1"}"#);
    legacy_instance(&dir, "kept", r#"{"b":"2"}"#);
    // 用户已用新纪律给 kept 表过态 → 主文件权威，旧副本只清理不复活 enabled
    set_enabled(&dir, "kept", true).unwrap();
    let all = load_switches(&dir);
    assert!(!all["gone"].enabled, "并入条目强制 false");
    assert_eq!(all["gone"].config.get("a"), Some(&serde_json::json!("1")));
    assert!(all["kept"].enabled, "用户已表态的条目不被旧文件覆盖");
    assert!(!dir.join("plugins/gone.json").exists());
    assert!(!dir.join("plugins/kept.json").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// BUG-20261115-007 回归锁：迁移写失败时旧实例文件必须原样保留。
/// 旧序列「内存合并 → 删旧 → 调用方吞写结果」在写失败窗口内旧文件已删、
/// 数据不可恢复（「下次读再试」注释失真——下次读已无旧文件可迁）。
/// 修复 = 删旧移到写盘成功之后。故障注入：主文件路径被目录占用 →
/// write_file_atomic rename 必败。
#[test]
fn migration_write_failure_preserves_legacy_files() {
    let dir = temp_config_dir("legacy_write_fail");
    let _g = SERIAL.lock().unwrap();
    legacy_instance(&dir, "victim", r#"{"secret":"payload"}"#);
    // 故障注入：主文件路径成目录 → write_switch_file 的原子 rename 必败
    std::fs::create_dir_all(plugin_wasm_config_path(&dir)).unwrap();

    // 读路径仍返回内存态合并结果（本调用语义正确）
    let all = load_switches(&dir);
    assert!(
        all.contains_key("victim"),
        "写失败不影响本调用的内存态合并结果"
    );
    // 关键断言：旧实例文件必须还在——数据未丢，下次读可再迁移
    assert!(
        dir.join("plugins/victim.json").exists(),
        "BUG-20261115-007：迁移写失败时旧实例文件不得被删除"
    );

    // 收敛：撤除障碍后下次读迁移成功，旧文件才删除
    std::fs::remove_dir(plugin_wasm_config_path(&dir)).unwrap();
    let converged = load_switches(&dir);
    assert!(converged.contains_key("victim"), "撤障后迁移必须收敛");
    assert!(
        !dir.join("plugins/victim.json").exists(),
        "迁移成功后旧实例文件应删除"
    );
    let persisted_secret = read_persisted_victim_secret(&dir);
    assert_eq!(
        persisted_secret,
        Some(serde_json::json!("payload")),
        "迁移数据最终必须持久化落盘"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 直接读盘上的主开关文件（绕过迁移逻辑，验证持久化终态）。
fn read_persisted_victim_secret(config_dir: &Path) -> Option<serde_json::Value> {
    let content =
        std::fs::read_to_string(plugin_wasm_config_path(config_dir)).expect("主开关文件应存在");
    let v: serde_json::Value = serde_json::from_str(&content).expect("主开关文件应为合法 JSON");
    v["plugins"]["victim"]["config"]["secret"]
        .as_str()
        .map(|s| serde_json::Value::String(s.to_string()))
}

#[test]
fn legacy_dir_noise_handled() {
    let dir = temp_config_dir("legacy_noise");
    let _g = SERIAL.lock().unwrap();
    std::fs::create_dir_all(dir.join("plugins")).unwrap();
    std::fs::write(dir.join("plugins/readme.txt"), "不是实例文件").unwrap();
    // BUG-20261115-035：损坏 JSON（截断/手改出错）= 数据未消解，不得按
    // 空壳迁移后删除原文件（读失败臂 continue 保文件重试，解析失败处置
    // 必须对称）。诚实跳过：原文件保留、不入册。
    std::fs::write(dir.join("plugins/broken.json"), "{{{").unwrap();
    // 只有 *.json 进迁移（readme.txt 忽略）；broken.json 解析失败诚实跳过。
    let all = load_switches(&dir);
    assert!(
        all.is_empty(),
        "readme.txt 忽略；broken.json 损坏不入册（BUG-20261115-035）"
    );
    assert!(dir.join("plugins/readme.txt").exists(), "非 json 文件不动");
    assert!(
        dir.join("plugins/broken.json").exists(),
        "损坏旧文件保留（下次读重试，BUG-20261115-035）"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// BUG-20261122-007 回归锁：`[]` 数组文档对全 default LegacyInstanceFile
/// 是「typed 解析成功但语义全空」（serde visit_seq 零元素臂）——修复前
/// 空壳迁移 + 删除原文件 = 用户旧实例配置静默永久丢失（035「解析失败 ≠
/// 空配置」的姊妹形态「解析成功 = 空配置」）。修复 = object 形状闸前置：
/// 非 object 与损坏 JSON 同待遇——诚实跳过 WARN、原文件保留、不入册。
#[test]
fn legacy_instance_array_document_not_migrated() {
    let dir = temp_config_dir("legacy_array_doc");
    let _g = SERIAL.lock().unwrap();
    std::fs::create_dir_all(dir.join("plugins")).unwrap();
    std::fs::write(dir.join("plugins/arr.json"), "[]").unwrap();
    // 标量文档同闸。
    std::fs::write(dir.join("plugins/num.json"), "42").unwrap();

    let all = load_switches(&dir);
    assert!(
        all.is_empty(),
        "`[]`/标量文档不入册（防空壳迁移，BUG-20261122-007）"
    );
    assert!(
        dir.join("plugins/arr.json").exists(),
        "`[]` 旧文件保留（不得空壳迁移后删除原文件）"
    );
    assert!(dir.join("plugins/num.json").exists(), "标量文档旧文件保留");
    let _ = std::fs::remove_dir_all(&dir);
}

// ==================== 回归锁 ====================
//
// write_switch_file 曾是手搓 tmp+rename：tmp 名只到毫秒精度（读路径迁移写
// 不罩锁，同毫秒并发可撞名），且无 sync_all（崩溃/断电撕裂目标文件——读侧
// fail-closed 全禁 + 下次写以空底重建）。修复 = 走 write_file_atomic（唯一
// 临时名 + fsync 先于 rename + 失败清理）。进程内无法真实注入写中崩溃
// （BUG-43/44 同族诚实边界），本批锁可观察不变量：兄弟条目跨写保留、
// 文件字节形态（尾随换行）不变、写路径与迁移路径盘上零.tmp 残留。

#[test]
fn r45_writes_preserve_siblings_trailing_newline_and_no_tmp_residue() {
    let dir = temp_config_dir("r45_atomic");
    let _g = SERIAL.lock().unwrap();
    set_enabled(&dir, "alpha", true).unwrap();
    set_enabled(&dir, "beta", false).unwrap();
    let mut cfg = BTreeMap::new();
    cfg.insert("include_spaces".to_string(), serde_json::json!("true"));
    set_config(&dir, "alpha", cfg).unwrap();
    set_enabled(&dir, "beta", true).unwrap();
    // 多轮 RMW 后兄弟条目 + config 全保留
    assert!(switch(&dir, "alpha").enabled);
    assert!(switch(&dir, "beta").enabled);
    assert_eq!(
        switch(&dir, "alpha").config.get("include_spaces"),
        Some(&serde_json::json!("true"))
    );
    // 字节形态：尾随换行保留（与修复前 json + "\n" 一致，文件消费者无感）
    let raw = std::fs::read(plugin_wasm_config_path(&dir)).unwrap();
    assert!(raw.ends_with(b"\n"), "尾随换行必须保留");
    assert_no_tmp_residue(&dir);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn r45_migration_write_via_read_path_leaves_no_residue() {
    let dir = temp_config_dir("r45_migrate");
    let _g = SERIAL.lock().unwrap();
    legacy_instance(&dir, "old-plugin", r#"{"k":"v"}"#);
    // 首读触发迁移写（不罩锁的路径）——迁移条目落盘 + 零.tmp 残留
    let sw = switch(&dir, "old-plugin");
    assert!(!sw.enabled);
    assert_eq!(sw.config.get("k"), Some(&serde_json::json!("v")));
    assert_no_tmp_residue(&dir);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 盘上零临时文件残留（新旧两种 tmp 命名形态都含 `.tmp` 子串）。
fn assert_no_tmp_residue(dir: &Path) {
    let residue: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .filter(|n| n.contains(".tmp"))
        .collect();
    assert!(residue.is_empty(), "写侧不得留下 .tmp 残留：{residue:?}");
}

// ==================== 运行期总闸 runtime_enabled（BUG 修复） ====================
//
// 真相源两件：① `<home>/config.json` plugins.wasm.enabled（缺省 true）；
// ② `<workspace>/config/config.plugin.native.json` plugin_wasm.enabled
// （宿主壳闸，缺省 true）。任一关 = false；开关改回即时恢复（无缓存）。

/// 造 `<home>/config.json` + `<home>/workspace/config/config.plugin.native.json` 布局。
fn runtime_gate_home(tag: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!(
        "nb_plugin_wasm_gate_{}_{}",
        tag,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("workspace/config")).unwrap();
    home
}

fn write_native_switch(home: &Path, enabled: bool) {
    let path = home.join("workspace/config/config.plugin.native.json");
    std::fs::write(
        &path,
        format!(r#"{{"plugins":{{"plugin_wasm":{{"enabled":{enabled}}}}}}}"#),
    )
    .unwrap();
}

#[test]
fn runtime_gate_defaults_true_when_both_sources_absent() {
    let home = runtime_gate_home("defaults");
    let _g = SERIAL.lock().unwrap();
    assert!(
        runtime_enabled(&home.join("workspace")),
        "两真相源缺席 = 双缺省 true"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn runtime_gate_master_switch_off_blocks() {
    let home = runtime_gate_home("master_off");
    let _g = SERIAL.lock().unwrap();
    std::fs::write(
        home.join("config.json"),
        r#"{"plugins":{"wasm":{"enabled":false}}}"#,
    )
    .unwrap();
    assert!(!runtime_enabled(&home.join("workspace")), "总闸关 = 拒绝");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn runtime_gate_shell_switch_off_blocks() {
    let home = runtime_gate_home("shell_off");
    let _g = SERIAL.lock().unwrap();
    write_native_switch(&home, false);
    assert!(
        !runtime_enabled(&home.join("workspace")),
        "宿主壳开关关 = 拒绝（用户现场踩的正是这扇门）"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn runtime_gate_both_off_and_recovery() {
    let home = runtime_gate_home("both_off");
    let _g = SERIAL.lock().unwrap();
    std::fs::write(
        home.join("config.json"),
        r#"{"plugins":{"wasm":{"enabled":false}}}"#,
    )
    .unwrap();
    write_native_switch(&home, false);
    assert!(!runtime_enabled(&home.join("workspace")));
    // 开关改回 = 即时恢复（无缓存；热语义核心不变量）
    write_native_switch(&home, true);
    assert!(
        !runtime_enabled(&home.join("workspace")),
        "总闸仍关 = 仍拒绝"
    );
    std::fs::write(home.join("config.json"), r#"{"plugins":{}}"#).unwrap();
    assert!(
        runtime_enabled(&home.join("workspace")),
        "双源回开 = 即时恢复"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn runtime_gate_malformed_master_falls_to_shell_switch() {
    let home = runtime_gate_home("malformed");
    let _g = SERIAL.lock().unwrap();
    std::fs::write(home.join("config.json"), "{ not valid !!!").unwrap();
    // 主配置损坏 = 该源跳过（按缺省 true），宿主壳闸独立裁决
    assert!(runtime_enabled(&home.join("workspace")));
    write_native_switch(&home, false);
    assert!(
        !runtime_enabled(&home.join("workspace")),
        "损坏主配置不影响壳闸裁决"
    );
    let _ = std::fs::remove_dir_all(&home);
}

/// 记事本（带 BOM UTF-8）保存的 config.json——主装载器
/// 剥 BOM 照常解析，总闸读必须同口径（旧形态裸 read_to_string：BOM →
/// parse 失败 → 该源按缺省 true 跳过 → 用户 `plugins.wasm.enabled=false`
/// 被静默忽略、WASM 子系统照常运行）。
#[test]
fn runtime_gate_bom_config_json_still_honors_master_switch() {
    let home = runtime_gate_home("bom_master");
    let _g = SERIAL.lock().unwrap();
    std::fs::write(
        home.join("config.json"),
        "\u{feff}{\"plugins\":{\"wasm\":{\"enabled\":false}}}",
    )
    .unwrap();
    assert!(
        !runtime_enabled(&home.join("workspace")),
        "BUG-20261103-334: BOM config.json 的总闸值必须被读取（不得按缺省 true 放行）"
    );
    let _ = std::fs::remove_dir_all(&home);
}

// ==================== 面板 LLM 总闸 panel_llm（决策 C） ====================
//
// 权威 = `<workspace>/config/config.plugin.wasm.json` 顶层 `panel_llm.enabled`
// （缺省 false）。与 per-slug 开关同文件同锁；false 时键整体省略（既有文件
// 消费者零感知）；热语义 = 每次 build_frame 现读（无缓存）。

#[test]
fn panel_llm_defaults_false_and_set_roundtrips_hot() {
    let dir = temp_config_dir("panel_llm");
    let _g = SERIAL.lock().unwrap();
    assert!(
        !panel_llm_enabled(&dir),
        "文件缺席 = 缺省 false（LLM 花销能力不默认开）"
    );
    assert!(!plugin_wasm_config_path(&dir).exists(), "纯读不得落盘");
    set_panel_llm(&dir, true).unwrap();
    assert!(panel_llm_enabled(&dir), "写开 = 读开");
    set_panel_llm(&dir, false).unwrap();
    assert!(!panel_llm_enabled(&dir), "写关 = 读关（热语义：无缓存）");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn panel_llm_set_preserves_per_slug_siblings() {
    let dir = temp_config_dir("panel_llm_sib");
    let _g = SERIAL.lock().unwrap();
    set_enabled(&dir, "alpha", true).unwrap();
    set_panel_llm(&dir, true).unwrap();
    set_panel_llm(&dir, false).unwrap();
    assert!(
        switch(&dir, "alpha").enabled,
        "翻面板总闸不得抹掉 per-slug 开关"
    );
    set_enabled(&dir, "beta", true).unwrap();
    assert!(!panel_llm_enabled(&dir), "翻 per-slug 开关不得惊动面板总闸");
    assert!(switch(&dir, "alpha").enabled);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn panel_llm_key_shape_stable_for_existing_files() {
    let dir = temp_config_dir("panel_llm_shape");
    let _g = SERIAL.lock().unwrap();
    // 既有文件（升级前形态）：只有 per-slug 开关，无 panel_llm 键。
    std::fs::write(
        plugin_wasm_config_path(&dir),
        "{\n  \"plugins\": {\n    \"alpha\": {\n      \"enabled\": true\n    }\n  }\n}\n",
    )
    .unwrap();
    // 开闸：panel_llm 键出现、per-slug 原样保留。
    set_panel_llm(&dir, true).unwrap();
    let raw = std::fs::read_to_string(plugin_wasm_config_path(&dir)).unwrap();
    assert!(raw.contains("\"panel_llm\""), "开闸后键必须落盘");
    assert!(raw.contains("\"alpha\""), "既有条目保留");
    // 关闸：panel_llm 键整体省略（skip_serializing_if）——文件回到升级前形态，
    // 既有消费者（旧版本二进制解析该文件）零感知。
    set_panel_llm(&dir, false).unwrap();
    let raw = std::fs::read_to_string(plugin_wasm_config_path(&dir)).unwrap();
    assert!(!raw.contains("panel_llm"), "关闸后键整体省略");
    assert!(raw.contains("\"alpha\""), "既有条目仍保留");
    assert!(raw.ends_with('\n'), "尾随换行形态稳定");
    let _ = std::fs::remove_dir_all(&dir);
}

// ==================== 回归锁 ====================
//
// load_switches/switch 读路径的迁移写（读旧实例文件→并入→整体写主文件→删旧
// 文件）不罩 config_write_lock——与 set_enabled/set_config/remove（全程罩锁
// 的 RMW）并发时互相以旧底覆盖：开关写丢 = 用户切换静默回退；迁移写丢更重
// 旧实例文件已删，迁移数据不可恢复。对照组 plugins_native 的迁移是
// rename 原子形态天然免疫。修复 = 迁移写路径全程罩锁。并发触发迁移与开关
// 写，断言两边效果并存（多轮重建现场提高交错命中率）。

#[test]
fn concurrent_migration_and_set_enabled_do_not_lose_each_other() {
    let dir = temp_config_dir("concurrent_migrate");
    let rounds = 30u32;
    for r in 0..rounds {
        // 每轮重建现场：主文件含 resident，旧实例文件含 migrated
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        set_enabled(&dir, "resident", true).unwrap();
        legacy_instance(&dir, "migrated", r#"{"k":"v"}"#);
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let h_migrate = {
            let dir = dir.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                let all = load_switches(&dir);
                assert!(
                    all.contains_key("migrated"),
                    "迁移读返回值必须含并入条目（内存态完整性前置检查）"
                );
            })
        };
        let h_toggle = {
            let dir = dir.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                set_enabled(&dir, "toggled", true).unwrap();
            })
        };
        h_migrate.join().unwrap();
        h_toggle.join().unwrap();
        // 盘上终态重读（此时迁移已收敛，纯读）：两边效果必须并存
        let final_all = load_switches(&dir);
        assert!(
            final_all.contains_key("migrated"),
            "BUG-20261103-333(第{r}轮): 迁移条目不得被并发开关写的旧底覆盖（旧文件已删、丢失不可恢复）"
        );
        assert!(
            final_all.get("toggled").is_some_and(|s| s.enabled),
            "BUG-20261103-333(第{r}轮): 开关写不得被并发迁移写的旧底覆盖"
        );
        assert!(
            final_all.get("resident").is_some_and(|s| s.enabled),
            "现场既有条目必须保留"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn legacy_instance_corrupt_file_is_kept_not_migrated() {
    // BUG-20261115-035：解析失败 ≠ 空配置。损坏旧文件（截断/手改出错）
    // 不得按空壳迁移后删除原文件——读失败臂 continue 保文件重试，解析
    // 失败处置必须对称：诚实跳过保留，WARN 注明，下次读再试。
    let dir = temp_config_dir("legacy_corrupt");
    let _g = SERIAL.lock().unwrap();
    let legacy_dir = dir.join("plugins");
    std::fs::create_dir_all(&legacy_dir).unwrap();
    // 真实损坏形态：截断 JSON（写盘中断/手改漏尾）。
    std::fs::write(legacy_dir.join("broken.json"), r#"{"entries":{"a":"1""#).unwrap();
    // 同目录正常旧文件照常迁移，互不拖累。
    legacy_instance(&dir, "good", r#"{"k":"v"}"#);

    let sw = switch(&dir, "good");
    assert_eq!(sw.config.get("k"), Some(&serde_json::json!("v")));
    assert!(
        !legacy_dir.join("good.json").exists(),
        "正常旧文件迁移后应删除"
    );
    assert!(
        legacy_dir.join("broken.json").exists(),
        "损坏旧文件必须原样保留（BUG-20261115-035：不得按空配置迁移后删除）"
    );
    // 损坏 slug 不得以空壳入册主文件（读面不得把数据丢失固化到盘）。
    let _ = switch(&dir, "broken");
    let raw = std::fs::read_to_string(plugin_wasm_config_path(&dir)).unwrap();
    assert!(
        !raw.contains("\"broken\""),
        "损坏 slug 不得以空配置入册 config.plugin.wasm.json"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn legacy_migration_is_non_recursive_subdirs_are_plugin_config_areas() {
    // 裁决 c 守卫（2026-12-03）：迁移吞噬区只吃顶层 `plugins/*.json`——
    // `plugins/<子目录>/` 是各插件的专属配置区（`workspace/config/plugins/
    // <name>/` 形态，契约保证插件自持自读），迁移不得递归触碰。
    let dir = temp_config_dir("legacy_nonrecursive");
    let _g = SERIAL.lock().unwrap();
    let legacy_dir = dir.join("plugins");
    std::fs::create_dir_all(&legacy_dir).unwrap();
    // 顶层旧实例文件：照常迁移。
    legacy_instance(&dir, "toplevel", r#"{"k":"v"}"#);
    // 子目录 = 插件专属配置区：内含同名 .json 也不得被动。
    let sub = legacy_dir.join("translate");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(
        sub.join("translate.json"),
        r#"{"enabled":true,"entries":{"inside":"1"}}"#,
    )
    .unwrap();
    // 更狠的形态：目录名本身带 .json（不得被当文件吞）。
    let tricky = legacy_dir.join("nested.json");
    std::fs::create_dir_all(&tricky).unwrap();
    std::fs::write(
        tricky.join("inner.json"),
        r#"{"enabled":true,"entries":{"deep":"1"}}"#,
    )
    .unwrap();

    // 迁移触发（读路径惰性迁移）：顶层照常并入。
    let sw = switch(&dir, "toplevel");
    assert_eq!(sw.config.get("k"), Some(&serde_json::json!("v")));
    assert!(
        !legacy_dir.join("toplevel.json").exists(),
        "顶层旧文件照常迁移删除"
    );

    // 子目录整体原样：插件配置区勿动。
    assert!(sub.is_dir(), "插件配置子目录必须原样保留");
    assert!(
        sub.join("translate.json").exists(),
        "子目录内 .json 不得被迁移触碰"
    );
    assert!(tricky.is_dir(), "带 .json 后缀的目录不得被当文件吞");
    assert!(tricky.join("inner.json").exists());
    // 子目录形态不得以 slug 入册主文件（没迁移就没有条目）。
    let raw = std::fs::read_to_string(plugin_wasm_config_path(&dir)).unwrap();
    assert!(!raw.contains("\"translate\""), "子目录 slug 不得入册");
    assert!(!raw.contains("\"nested\""), "带 .json 后缀的目录不得入册");
    let _ = std::fs::remove_dir_all(&dir);
}

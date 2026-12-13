//! 纯轨装载循环 e2e（P0.7 基建通用化）——真实 DLL 目录扫描 → 纯轨闸三态
//! → `load_core` 身份派生 → 注册表落槽。负向面（计划钦定清单）：
//! 文件名不一致拒载 / 前缀互踩拒载 / 键缺席缺省不装 / 键 false 不装 /
//! 陌生 DLL 只列不装。
//!
//! 真件来源：`plugins/fixture-pure-plugin/target/release/` 下的平台产物
//! （Windows `plugin_purefixture.dll` / Unix `libplugin_purefixture.so`；env
//! `NEMESIS_FIXTURE_PURE_DLL` 可覆盖——复制进临时 exe_dir/plugins 扫描位，
//! `load_pure_track` 的 exe_dir 是参数，测试可注入任意目录）。产物缺席
//! （夹具未构建）= 诚实 SKIP，不拖垮无关套件（fixture_native_e2e_tests
//! 同款纪律）。
//!
//! 注册表/开关文件是进程级/全局态——全部用例共用串行闸 + 逐用例清场。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{NativeLoadOutcome, load_pure_track, loaded, registry};
use nemesis_config::plugins_native::set_enabled_key;

/// 用例串行闸（注册表 + config_write_lock 全局态——并行互踩防线）。
static PURE_SERIAL: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// 用例计数（临时目录唯一化）。
static SEQ: AtomicUsize = AtomicUsize::new(0);

/// 平台库文件名（与宿主查找链同一命名源）。Unix 产物带 `lib` 前缀——纯轨
/// 候选扫描与身份闸按平台归一词干认它，夹具文件名写死 `.dll` 等于在
/// Unix 上测不到真实部署形态。
fn lib_file(stem: &str) -> String {
    nemesis_utils::plugin_library_filename(stem)
}

/// 纯轨夹具真件路径（env 权威覆盖 → 仓库现场构建位；缺席 = None → SKIP）。
fn pure_dll_source() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("NEMESIS_FIXTURE_PURE_DLL") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../plugins/fixture-pure-plugin/target/release")
        .join(lib_file("plugin_purefixture"));
    p.is_file().then_some(p)
}

/// 唯一临时现场（exe_dir + config_dir + workspace 三目录齐备；DLL 已复制）。
struct PureFixture {
    base: PathBuf,
    exe_dir: PathBuf,
    config_dir: PathBuf,
    workspace: PathBuf,
}

impl Drop for PureFixture {
    fn drop(&mut self) {
        // 失败用例的现场兜底清理（注册表条目显式清；目录让 OS 临时区兜底）。
        registry().write().remove("plugin_purefixture");
        registry().write().remove("plugin_pure_phantom");
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn setup(dll_name: &str) -> Option<PureFixture> {
    let dll = pure_dll_source()?;
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let base = std::env::temp_dir().join(format!("np_pure_e2e_{}_{n}", std::process::id()));
    let exe_dir = base.join("exe");
    let config_dir = base.join("config");
    let workspace = base.join("ws");
    std::fs::create_dir_all(exe_dir.join("plugins")).unwrap();
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::copy(&dll, exe_dir.join("plugins").join(dll_name)).unwrap();
    Some(PureFixture {
        base,
        exe_dir,
        config_dir,
        workspace,
    })
}

#[test]
fn pure_track_loads_with_explicit_switch_and_derives_identity() {
    let _serial = PURE_SERIAL.lock();
    let Some(fx) = setup(&lib_file("plugin_purefixture")) else {
        eprintln!("SKIP: 纯轨夹具 DLL 未构建（plugins/fixture-pure-plugin）");
        return;
    };
    // 显式开 = 混合轨同款签名矩阵（测试态休眠/warn 均 Allow）。
    set_enabled_key(&fx.config_dir, "plugin_purefixture", true).unwrap();
    let outcomes = load_pure_track(&fx.config_dir, &fx.workspace, "{}", &fx.exe_dir);
    assert_eq!(outcomes.len(), 1, "单候选单结果: {outcomes:?}");
    match &outcomes[0].1 {
        NativeLoadOutcome::Loaded(name) => {
            assert_eq!(name, "plugin_purefixture", "注册名 = 文件词干");
        }
        other => panic!("显式开必须装载成功: {other:?}"),
    }
    let entry = loaded("plugin_purefixture").expect("注册表在册");
    // 身份派生链：前缀 = np_plugin_name 自报（= 裸名）；工具全名 = 前缀_裸名。
    assert_eq!(entry.prefix, "purefixture", "前缀 = 插件自报身份");
    assert_eq!(entry.tools.len(), 1, "纯轨夹具单工具");
    assert_eq!(entry.tools[0].name, "ping");
    assert_eq!(entry.tools[0].operation_type, "read");
    let full = format!("{}_{}", entry.prefix, entry.tools[0].name);
    assert_eq!(full, "purefixture_ping", "工具全名拼接纪律");
}

#[test]
fn pure_track_filename_mismatch_is_rejected() {
    let _serial = PURE_SERIAL.lock();
    let Some(fx) = setup(&lib_file("plugin_mismatch")) else {
        eprintln!("SKIP: 纯轨夹具 DLL 未构建（plugins/fixture-pure-plugin）");
        return;
    };
    // 文件名 plugin_mismatch ≠ plugin_<np_plugin_name=purefixture> → 拒载
    // （改名冒充/错装防线；开关开 + 签名放行也过不了身份一致性闸）。
    set_enabled_key(&fx.config_dir, "plugin_mismatch", true).unwrap();
    let outcomes = load_pure_track(&fx.config_dir, &fx.workspace, "{}", &fx.exe_dir);
    match &outcomes[0].1 {
        NativeLoadOutcome::Rejected(msg) => {
            assert!(
                msg.contains("不一致") && msg.contains("purefixture"),
                "拒因点名文件名与自报身份: {msg}"
            );
        }
        other => panic!("文件名不一致必须拒载: {other:?}"),
    }
    assert!(loaded("plugin_mismatch").is_none(), "被拒插件不得在册");
}

#[test]
fn pure_track_absent_key_defaults_off_and_false_is_disabled() {
    let _serial = PURE_SERIAL.lock();
    let Some(fx) = setup(&lib_file("plugin_purefixture")) else {
        eprintln!("SKIP: 纯轨夹具 DLL 未构建（plugins/fixture-pure-plugin）");
        return;
    };
    // 键缺席 = 无用户意志 → 签名锚定缺省（测试态无编译期根锚/未签产物
    // → DefaultOff；「缺省不装」纪律——与混合轨 fail-open 缺省启用是两个
    // 语义面）。
    let outcomes = load_pure_track(&fx.config_dir, &fx.workspace, "{}", &fx.exe_dir);
    assert!(
        matches!(outcomes[0].1, NativeLoadOutcome::DefaultOff),
        "键缺席 = 缺省不装: {:?}",
        outcomes[0]
    );
    assert!(loaded("plugin_purefixture").is_none());
    // 键 false = 用户显式停用 → DisabledBySwitch。
    set_enabled_key(&fx.config_dir, "plugin_purefixture", false).unwrap();
    let outcomes = load_pure_track(&fx.config_dir, &fx.workspace, "{}", &fx.exe_dir);
    assert!(
        matches!(outcomes[0].1, NativeLoadOutcome::DisabledBySwitch),
        "键 false = 停用: {:?}",
        outcomes[0]
    );
    assert!(loaded("plugin_purefixture").is_none());
}

#[test]
fn pure_track_stranger_dll_is_listed_not_loaded() {
    let _serial = PURE_SERIAL.lock();
    let Some(fx) = setup(&lib_file("notaplugin")) else {
        eprintln!("SKIP: 纯轨夹具 DLL 未构建（plugins/fixture-pure-plugin）");
        return;
    };
    // 非 `plugin_<name>` 词干 = 纯轨扫描不认（scan_unrecognized 的「只列
    // 不装」面）——纯轨循环零候选零装载。
    let outcomes = load_pure_track(&fx.config_dir, &fx.workspace, "{}", &fx.exe_dir);
    assert!(outcomes.is_empty(), "非纯轨命名不进候选: {outcomes:?}");
    let unrecognized = crate::plugins::native_plugins::scan_unrecognized(&fx.exe_dir);
    assert!(
        unrecognized
            .iter()
            .any(|u| u.name == lib_file("notaplugin")),
        "陌生 DLL 进「未识别」清单: {unrecognized:?}"
    );
}

#[test]
fn pure_track_prefix_conflict_is_rejected() {
    let _serial = PURE_SERIAL.lock();
    let Some(fx) = setup(&lib_file("plugin_purefixture")) else {
        eprintln!("SKIP: 纯轨夹具 DLL 未构建（plugins/fixture-pure-plugin）");
        return;
    };
    // 前缀互踩闸：注册表已有同前缀占用者（模拟先装载插件/恶意抢注）→
    // 纯轨装载核派生出同前缀 → 拒载回滚（shutdown 已被夹具 stub 化——
    // 合成条目 shutdown 静默 rc0）。
    set_enabled_key(&fx.config_dir, "plugin_purefixture", true).unwrap();
    let mut phantom = super::tests::registry_entry("plugin_pure_phantom");
    phantom.prefix = "purefixture".to_string(); // 独立前缀，不蹭 registry_entry 默认值
    registry()
        .write()
        .insert("plugin_pure_phantom".to_string(), phantom);
    let outcomes = load_pure_track(&fx.config_dir, &fx.workspace, "{}", &fx.exe_dir);
    match &outcomes[0].1 {
        NativeLoadOutcome::Rejected(msg) => {
            assert!(
                msg.contains("purefixture") && msg.contains("占用"),
                "拒因点名前缀互踩: {msg}"
            );
        }
        other => panic!("前缀互踩必须拒载: {other:?}"),
    }
    assert!(loaded("plugin_purefixture").is_none(), "互踩败者不得在册");
}

#[test]
fn pure_track_same_name_registry_entry_is_idempotent_loaded() {
    let _serial = PURE_SERIAL.lock();
    let Some(fx) = setup(&lib_file("plugin_purefixture")) else {
        eprintln!("SKIP: 纯轨夹具 DLL 未构建（plugins/fixture-pure-plugin）");
        return;
    };
    // 同名在册 = 幂等跳过（不重复 dlopen；防显式臂 + 纯轨循环双装）。
    set_enabled_key(&fx.config_dir, "plugin_purefixture", true).unwrap();
    let pre = super::tests::registry_entry("plugin_purefixture");
    registry()
        .write()
        .insert("plugin_purefixture".to_string(), pre);
    let outcomes = load_pure_track(&fx.config_dir, &fx.workspace, "{}", &fx.exe_dir);
    assert!(
        matches!(&outcomes[0].1, NativeLoadOutcome::Loaded(n) if n == "plugin_purefixture"),
        "同名在册 = 幂等 Loaded: {:?}",
        outcomes[0]
    );
}

#[test]
fn pure_track_scan_candidates_require_valid_bare_name() {
    // 纯函数面：词干形态闸（无需真 DLL——扫描只看文件名）。
    let _serial = PURE_SERIAL.lock();
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let base = std::env::temp_dir().join(format!("np_pure_scan_{}_{n}", std::process::id()));
    let exe_dir = base.join("exe");
    std::fs::create_dir_all(exe_dir.join("plugins")).unwrap();
    for name in [
        "plugin_ok-name_1.dll",
        "plugin_带有大写.dll", // 非法裸名（大写）→ 不进候选
        "plugin_.dll",         // 空裸名 → 不进候选
        "Purefixture.dll",     // 无 plugin_ 前缀 → 不进候选
        "plugin_ok.txt",       // 非库扩展名 → 不进候选
    ] {
        std::fs::write(exe_dir.join("plugins").join(name), b"").unwrap();
    }
    let cands = crate::plugins::native_plugins::scan_pure_candidates(&exe_dir);
    let names: Vec<_> = cands.iter().map(|(_, b)| b.as_str()).collect();
    assert_eq!(names, vec!["ok-name_1"], "形态闸过滤: {cands:?}");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn pure_payload_json_derives_loaded_and_unloaded_faces() {
    // Dashboard probe 载荷纯轨面三态：装载态（缓存信息条目 + 未识别清单
    // 扣除）/ 停用态（文件名条目 + off）/ 缺席态（absent）。名册条目
    // （from_id 命中）不进纯轨面（混合轨有自己的 status 面）。
    let _serial = PURE_SERIAL.lock();
    let Some(fx) = setup(&lib_file("plugin_purefixture")) else {
        eprintln!("SKIP: 纯轨夹具 DLL 未构建（plugins/fixture-pure-plugin）");
        return;
    };
    // 装载态。
    set_enabled_key(&fx.config_dir, "plugin_purefixture", true).unwrap();
    let outcomes = load_pure_track(&fx.config_dir, &fx.workspace, "{}", &fx.exe_dir);
    assert!(
        matches!(&outcomes[0].1, NativeLoadOutcome::Loaded(_)),
        "前置装载: {:?}",
        outcomes[0]
    );
    let payload = crate::plugins::native_plugins::native_payload_json(&fx.config_dir, &fx.exe_dir);
    let loaded = payload["pure"]["loaded"].as_array().unwrap();
    assert_eq!(loaded.len(), 1, "纯轨装载条目唯一: {loaded:?}");
    assert_eq!(loaded[0]["id"], "plugin_purefixture");
    assert_eq!(loaded[0]["prefix"], "purefixture");
    assert_eq!(loaded[0]["tools"][0], "ping");
    assert_eq!(loaded[0]["enabled"], true);
    assert_eq!(loaded[0]["immediate_effect"], false);
    assert!(
        loaded[0]["signature"].is_object() && loaded[0]["signature"]["valid"].is_boolean(),
        "签名裁定对象（mode/state/detail/valid）: {:?}",
        loaded[0]["signature"]
    );
    // 纯轨候选不再双重列进「未识别」清单。
    let unrecognized = payload["unrecognized"].as_array().unwrap();
    assert!(
        !unrecognized
            .iter()
            .any(|u| u["name"] == lib_file("plugin_purefixture")),
        "识别但未启用 ≠ 未识别: {unrecognized:?}"
    );

    // 停用态：卸注册表 + 键 false → unloaded 面（文件名条目，无前缀无工具）。
    registry().write().remove("plugin_purefixture");
    set_enabled_key(&fx.config_dir, "plugin_purefixture", false).unwrap();
    let payload = crate::plugins::native_plugins::native_payload_json(&fx.config_dir, &fx.exe_dir);
    assert!(
        payload["pure"]["loaded"].as_array().unwrap().is_empty(),
        "已卸不进 loaded 面"
    );
    let unloaded = payload["pure"]["unloaded"].as_array().unwrap();
    assert_eq!(unloaded.len(), 1, "{unloaded:?}");
    assert_eq!(unloaded[0]["id"], "plugin_purefixture");
    assert_eq!(unloaded[0]["filename"], lib_file("plugin_purefixture"));
    assert_eq!(unloaded[0]["switch_state"], "off");
    assert!(
        unloaded[0].get("prefix").is_none() && unloaded[0].get("tools").is_none(),
        "未装载 = 文件名条目，不猜名: {unloaded:?}"
    );

    // 缺席态：干净开关文件 → absent（无用户意志 = 缺省不装载）。
    let Some(fx2) = setup(&lib_file("plugin_purefixture")) else {
        eprintln!("SKIP: 纯轨夹具 DLL 未构建（plugins/fixture-pure-plugin）");
        return;
    };
    let payload =
        crate::plugins::native_plugins::native_payload_json(&fx2.config_dir, &fx2.exe_dir);
    let unloaded = payload["pure"]["unloaded"].as_array().unwrap();
    assert_eq!(unloaded.len(), 1, "{unloaded:?}");
    assert_eq!(unloaded[0]["switch_state"], "absent");

    // 名册条目排除：混合轨合成条目（from_id 命中）不进纯轨面。
    registry().write().insert(
        "plugin_fixture".to_string(),
        super::tests::registry_entry("plugin_fixture"),
    );
    let payload =
        crate::plugins::native_plugins::native_payload_json(&fx2.config_dir, &fx2.exe_dir);
    let loaded = payload["pure"]["loaded"].as_array().unwrap();
    assert!(
        loaded.iter().all(|e| e["id"] != "plugin_fixture"),
        "名册条目走 status 面，不进纯轨: {loaded:?}"
    );
    registry().write().remove("plugin_fixture");
}

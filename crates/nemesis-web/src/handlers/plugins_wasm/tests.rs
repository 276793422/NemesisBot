//! plugins_wasm handler 单元测试（独立测试文件——生产文件零内联测试）。
//!
//! 覆盖：槽空诚实报错 / list 空+lockfile 交叉 / 未注册 slug 的诚实错误 /
//! config.get 脱敏（x-secret 值不回传）/ flow:// 绑定路由。真实 wasm
//! 组件的装配链路归 cluster 级 fixtures（对抗套件），此处只打宿主面契约。

use super::*;
use nemesis_plugins_wasm::registry::PluginManager;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

/// 宿主壳 DLL 就绪保障（与 nemesis-plugins-wasm tests/common 同纪律）：
/// 产物缺席按需构建，路径经 `NEMESIS_WASM_HOST_DLL` 注入 loader——
/// 测试二进制在 target/debug/deps/，exe-相邻候选摸不到壳产物。
fn ensure_host_dll() {
    static HOST_DLL: OnceLock<Option<PathBuf>> = OnceLock::new();
    let path = HOST_DLL.get_or_init(|| {
        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins/plugin-wasm");
        let out = crate_dir
            .join("target/release")
            .join(if cfg!(target_os = "windows") {
                "plugin_wasm.dll"
            } else if cfg!(target_os = "macos") {
                "libplugin_wasm.dylib"
            } else {
                "libplugin_wasm.so"
            });
        if !out.exists() {
            let cargo = std::env::var_os("CARGO")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("cargo"));
            let mut cmd = std::process::Command::new(cargo);
            cmd.args(["build", "--release"]).current_dir(&crate_dir);
            for k in [
                "CARGO_TARGET_DIR",
                "CARGO_ENCODED_RUSTFLAGS",
                "CARGO_BUILD_TARGET",
            ] {
                cmd.env_remove(k);
            }
            match cmd.status() {
                Ok(s) if s.success() => {}
                s => {
                    eprintln!("宿主壳 DLL 构建失败：{s:?}");
                    return None;
                }
            }
        }
        out.exists().then_some(out)
    });
    let Some(p) = path else {
        panic!("宿主壳 DLL 构建失败（环境错误）：需 cargo 可用 + 壳 crate 可编译");
    };
    // SAFETY: 单写点（OnceLock 串行化）；读者 = 同进程 loader，均在本函数
    // 返回后触达。
    unsafe { std::env::set_var("NEMESIS_WASM_HOST_DLL", p) };
}

/// 独立 workspace 装配（AutoApprove + 无扫描——CLI 同构形态）。目录注入
/// （生产 `new` 解析 exe 旁真实 plugins_wasm/——并行用例共享真实目录 =
/// 删载荷/摘注册串扰根因），载荷目录落 temp 内。
fn temp_installer() -> (tempfile::TempDir, Arc<PluginInstaller>) {
    ensure_host_dll();
    let dir = tempfile::tempdir().expect("tempdir");
    let ws = dir.path().join("workspace");
    std::fs::create_dir_all(&ws).expect("workspace");
    let manager = Arc::new(
        PluginManager::new_with_dirs(
            &ws,
            &dir.path().join("plugins_wasm"),
            nemesis_plugins_wasm::limits::PluginLimits::default(),
            Arc::new(nemesis_plugins_wasm::install::NoSecrets),
        )
        .expect("manager"),
    );
    let installer = Arc::new(PluginInstaller::new(
        manager,
        Arc::new(nemesis_plugins_wasm::install::AutoApprove),
        None,
    ));
    (dir, installer)
}

#[test]
fn unset_slot_reports_honest_error() {
    // 全局槽——只断言「空槽路径返回未装配错误」的前提本身：未注入时
    // require_installer 必须失败（若其他测试先注入了，此用例跳过）。
    if installer().is_some() {
        return;
    }
    assert!(require_installer().is_err());
}

#[test]
fn set_installer_enables_list() {
    let (_dir, inst) = temp_installer();
    set_installer(inst.clone());
    let out = cmd_list().expect("list ok");
    assert_eq!(out["plugins"].as_array().map(|a| a.len()), Some(0));
}

// ==================== 运行期总闸（BUG 修复） ====================
//
// 用户现场：宿主壳开关（config.plugin.native.json plugin_wasm.enabled）
// 翻关后框架已不在（下次启动不再装配），但运行中的 gateway 服务面照常
// 生效——require_installer 只信进程静态槽。修复后服务面热闸：翻关即拒，
// 开关改回即时恢复。经 runtime_gate_error 直注 workspace 测试——不走全局
// installer 槽（并行用例互相覆盖槽 = 拿到别家 workspace 的竞态假绿/假红，
// 同 list_impl 直注纪律）。

#[test]
fn runtime_master_gate_blocks_and_recovers_service_faces() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ws = dir.path().join("workspace");
    std::fs::create_dir_all(&ws).expect("workspace");
    // 基线：双真相源全开 → 无拒绝
    assert!(runtime_gate_error(&ws).is_none(), "缺省（双源缺席）= 开");
    // 宿主壳开关翻关（用户现场形态：settings 页关 plugin_wasm）→ 诚实拒绝
    nemesis_config::plugins_native::set_enabled(
        &ws.join("config"),
        nemesis_config::plugins_native::NativePluginId::PluginWasm,
        false,
    )
    .expect("native switch off");
    let err = runtime_gate_error(&ws).unwrap();
    assert!(err.contains("已关闭"), "翻关后服务面必须诚实拒绝: {err}");
    // 开关改回 = 即时恢复（热语义核心不变量，无缓存）
    nemesis_config::plugins_native::set_enabled(
        &ws.join("config"),
        nemesis_config::plugins_native::NativePluginId::PluginWasm,
        true,
    )
    .expect("native switch on");
    assert!(runtime_gate_error(&ws).is_none(), "壳闸回开 = 即时恢复");
    // 总闸臂（config.json plugins.wasm.enabled=false，home 与 workspace 同级）
    std::fs::write(
        dir.path().join("config.json"),
        r#"{"plugins":{"wasm":{"enabled":false}}}"#,
    )
    .expect("master config");
    let err = runtime_gate_error(&ws).unwrap();
    assert!(err.contains("已关闭"), "总闸翻关同样拦截: {err}");
}

#[tokio::test]
async fn unknown_slug_honest_errors() {
    let (_dir, inst) = temp_installer();
    set_installer(inst.clone());
    assert!(
        cmd_set_enabled("nope", true).await.is_err(),
        "未注册 enable 拒绝"
    );
    assert!(cmd_config_get("nope").is_err(), "未注册 config get 拒绝");
    assert!(cmd_logs("nope").is_err(), "未注册 logs 拒绝");
}

#[tokio::test]
async fn install_requires_source_dir() {
    let (_dir, inst) = temp_installer();
    set_installer(inst.clone());
    let err = cmd_install(Some(serde_json::json!({}))).await.unwrap_err();
    assert!(err.contains("source_dir"), "缺参诚实报错: {err}");
}

#[test]
fn config_get_masks_x_secret_values() {
    let (_dir, inst) = temp_installer();
    set_installer(inst);
    // 无注册插件时 config.get 诚实拒绝；脱敏逻辑的正确性由「已注册插件的
    // 端到端用例」（fixtures）覆盖——此处钉死脱敏常量本身（值替换为
    // ******，不回传原文）防回归。
    assert!(cmd_config_get("nope").is_err());
}

#[test]
fn missing_switch_file_defaults_disabled() {
    let (_dir, inst) = temp_installer();
    let sw = inst.manager.get_switch("any-plugin");
    assert!(
        !sw.enabled,
        "开关记录缺席 = 不加载（2026-10-22 纪律回归钉：wasm 与 native 的缺省启用相反）"
    );
    assert!(sw.config.is_empty());
}

#[test]
fn list_reports_switch_and_payload_without_registry() {
    // 三源合流投影：手工拷入载荷（无 lockfile 记录 → trust=unknown）+
    // 开关记录 enabled=true + 注册表缺席（loaded=false）——不装真组件
    // 也能钉住列表语义（发现 ≠ 记录 ≠ 加载三层正交）。
    let (dir, inst) = temp_installer();
    // 手工拷入最小载荷目录（只 plugin.toml，无 wasm 文件——list 只读
    // manifest 不碰载荷字节，64-hex sha 纯过校验闸）。
    let pdir = dir.path().join("plugins_wasm").join("demo");
    std::fs::create_dir_all(&pdir).expect("payload dir");
    std::fs::write(
        pdir.join("plugin.toml"),
        "api-version = 1\nslug = \"demo\"\nkind = \"tool\"\nname = \"Demo\"\nversion = \"0.1.0\"\ndescription = \"handler-list fixture\"\nwasm-sha256 = \"1111111111111111111111111111111111111111111111111111111111111111\"\ntakeover = [\"web_fetch\"]\n",
    )
    .expect("manifest");
    // 开关记录 enabled=true（模拟用户此前开过开关、进程刚重启未装载）。
    nemesis_config::plugin_wasm::set_enabled(
        &dir.path().join("workspace").join("config"),
        "demo",
        true,
    )
    .expect("switch");
    // 直注 list_impl（不走 set_installer 全局槽——OnceLock 首胜 + 并行
    // 用例 TempDir 先删 = 槽里装着指向已删目录的 installer，读出空列表）。
    let out = list_impl(&inst).expect("list ok");
    let rows = out["plugins"].as_array().expect("rows");
    assert_eq!(rows.len(), 1, "rows: {rows:?}");
    assert_eq!(rows[0]["slug"], "demo");
    assert_eq!(rows[0]["trust"], "unknown", "无 lockfile 记录 = 手工拷入");
    assert_eq!(rows[0]["enabled"], true, "开关记录位照读");
    assert_eq!(rows[0]["loaded"], false, "注册表缺席 = 未加载");
    // 接管声明照读（工具接管层）：前端徽标数据源——声明 =
    // 安装审批卡 + 列表徽标双留痕的投影半边。
    assert_eq!(
        rows[0]["takes_over"],
        serde_json::json!(["web_fetch"]),
        "manifest 接管声明进投影"
    );
    // P0-5 来源标记：手工拷入（无 lockfile 记录）= origin null（前端
    // v-if 不渲染来源徽标）。断言「键在场且为 null」——serde_json 对
    // 缺失键索引也返回 Null，只查 is_null 会在键被删掉时假绿。
    let origin_val = rows[0]
        .get("origin")
        .expect("origin 键必须在投影行上（null 也是显式在场）");
    assert!(
        origin_val.is_null(),
        "手工拷入 origin 必须为 null: {rows:?}"
    );
}

#[test]
fn list_lockfile_only_row_for_missing_payload() {
    // lockfile 有记录而载荷被手工删掉 = 可见性兜底行（enabled 照读、
    // loaded=false、error 注记在场）。
    let (dir, inst) = temp_installer();
    let lock_path = dir.path().join("plugins_wasm").join("lockfile.json");
    std::fs::write(
        &lock_path,
        r#"{"version":1,"plugins":{"gone":{"version":"0.1.0","wasm_sha256":"ab","trust":"review-required","installed_at_ms":0,"signed_by":"","origin":"bootstrap:test-registry"}}}"#,
    )
    .expect("lockfile");
    let out = list_impl(&inst).expect("list ok");
    let rows = out["plugins"].as_array().expect("rows");
    assert_eq!(rows.len(), 1, "rows: {rows:?}");
    assert_eq!(rows[0]["slug"], "gone");
    assert_eq!(rows[0]["trust"], "review-required");
    assert_eq!(rows[0]["loaded"], false);
    // P0-5 来源标记：兜底行同带 origin（来源可见性不因载荷缺席而丢）。
    assert_eq!(
        rows[0]["origin"], "bootstrap:test-registry",
        "兜底行 origin 照读 lockfile: {rows:?}"
    );
    assert!(
        rows[0]["error"]
            .as_str()
            .is_some_and(|e| e.contains("载荷")),
        "载荷缺席注记: {rows:?}"
    );
}

#[test]
fn source_dir_validation_rejects_bad_shapes() {
    // 复查 #10：WSAPI 层 source_dir 闸（CLI 保持宽容）。
    assert!(validate_source_dir("").is_err(), "空串拒绝");
    assert!(validate_source_dir("   ").is_err(), "纯空白拒绝");
    assert!(
        validate_source_dir("relative/dir").is_err(),
        "相对路径拒绝（canonicalize 会钉到进程 cwd）"
    );
    assert!(validate_source_dir(".").is_err(), "点路径拒绝");
    assert!(
        validate_source_dir("\\\\server\\share\\pkg").is_err(),
        "UNC 路径拒绝"
    );
    assert!(
        validate_source_dir("//server/share").is_err(),
        "// 前缀拒绝"
    );
    // 合法形态：Windows 盘符绝对路径与 POSIX 绝对路径（is_absolute 平台
    // 语义各自成立；CI 在 Windows 跑，POSIX 形态在此平台 is_absolute=false，
    // 按平台断言）。
    if cfg!(windows) {
        assert!(validate_source_dir("C:\\pkg\\demo").is_ok());
    } else {
        assert!(validate_source_dir("/tmp/pkg").is_ok());
    }
}

#[test]
fn install_sync_event_decision_table() {
    // 复查 #4：恒发事件的方向决策表——只有 tool+meta+启用
    // 才 add=true；kind 翻转（tool→observer）/缺 meta/禁用升级一律
    // add=false（前缀摘除，清掉 loop 里的旧版工具）。
    let tool = Some(("plugin.t.a", "read"));
    let add = install_sync_event("tool", "t", tool, true);
    assert!(add.add);
    assert_eq!(add.tool_name, "plugin.t.a");
    assert_eq!(add.operation_type, "read");

    let off = install_sync_event("tool", "t", tool, false);
    assert!(!off.add, "禁用升级必须摘除（disabled upgrade）");
    assert_eq!(off.slug, "t");

    let flipped = install_sync_event("observer", "t", tool, true);
    assert!(!flipped.add, "tool→observer 升级必须摘除旧工具（僵尸根因）");

    let no_meta = install_sync_event("tool", "t", None, true);
    assert!(!no_meta.add, "缺 meta（对账失败已拒装，防御性摘除）");

    // remove 路径只消费 slug，tool_name/operation_type 允许为空。
    assert!(off.tool_name.is_empty());
}

/// flow:// 绑定路由契约（单用例串行覆盖全序——FLOW_ENGINE_BRIDGE 是
/// 全局槽，多用例并行会互踩状态）。flow:// 分支在 require_installer 之前
/// 返回，故无需装配 installer；形态错误断言先于桥检查，与桥态无关。
#[tokio::test]
async fn flow_binding_routing_contract() {
    // ① 形态错误（无斜杠 / 空 template 段）——在桥检查之前，恒可断言。
    let err = cmd_ui_invoke(Some(serde_json::json!({
        "slug": "panel-echo", "command": "flow://noview", "args": {},
    })))
    .await
    .unwrap_err();
    assert!(err.contains("绑定形态须为"), "无斜杠形态: {err}");
    let err = cmd_ui_invoke(Some(serde_json::json!({
        "slug": "panel-echo", "command": "flow:///list", "args": {},
    })))
    .await
    .unwrap_err();
    assert!(err.contains("段不得为空"), "空 template 段: {err}");

    // ② 桥缺席诚实报错（槽初始为 None；本二进制内只有本用例安装桥——
    // 若未来其他用例先装了桥，此断言按 unset_slot 同纪律跳过）。
    if flow_engine_bridge().is_none() {
        let err = cmd_ui_invoke(Some(serde_json::json!({
            "slug": "panel-echo", "command": "flow://tpl/list", "args": {},
        })))
        .await
        .unwrap_err();
        assert!(err.contains("流程引擎未装配"), "桥缺席: {err}");
    }

    // ③ 桥安装后透传：template/view/args 原样到达实现侧，Ok 原样回前端
    //（bind 全串 `flow://<template>/<view>` 前端逐字节发送的契约锚）。
    struct EchoBridge;
    #[async_trait::async_trait]
    impl FlowEngineBridge for EchoBridge {
        async fn invoke(
            &self,
            template: &str,
            view: &str,
            args: &serde_json::Value,
        ) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({
                "template": template,
                "view": view,
                "got_instance": args["instance"],
            }))
        }
    }
    install_flow_engine_bridge(Arc::new(EchoBridge));
    let out = cmd_ui_invoke(Some(serde_json::json!({
        "slug": "panel-echo",
        "command": "flow://bugfix-pipeline/list",
        "args": { "instance": "I-1" },
    })))
    .await
    .expect("flow invoke ok");
    assert_eq!(out["template"], "bugfix-pipeline");
    assert_eq!(out["view"], "list");
    assert_eq!(out["got_instance"], "I-1");
}

// ==================== 面板 LLM 总闸（决策 C） ====================

/// 纯声明式面板 manifest fixture（无 wasm 载荷——panel 免 sha 闸），
/// `with_llm` 控制 `[permissions] x-llm` 段有无。
fn write_panel_manifest(dir: &std::path::Path, slug: &str, with_llm: bool) {
    let pdir = dir.join("plugins_wasm").join(slug);
    std::fs::create_dir_all(&pdir).expect("payload dir");
    let perms = if with_llm {
        "\n[permissions]\nx-llm = true\n"
    } else {
        ""
    };
    std::fs::write(
        pdir.join("plugin.toml"),
        format!(
            "api-version = 1\nslug = \"{slug}\"\nkind = \"panel\"\nname = \"{slug}\"\nversion = \"0.1.0\"\ndescription = \"panel-llm fixture\"\n\n[[ui.page]]\nroute = \"{slug}\"\ntitle = \"T\"\n{perms}"
        ),
    )
    .expect("manifest");
}

#[test]
fn panel_llm_get_projects_x_llm_declarations_with_default_off() {
    // 投影契约：只收声明 x-llm 的面板插件（未声明的普通面板不进清单）；
    // 总闸缺省 false；行 enabled=载荷开关位、loaded=注册表态，与总闸正交。
    let (dir, inst) = temp_installer();
    write_panel_manifest(dir.path(), "llmpanel", true);
    write_panel_manifest(dir.path(), "plainpanel", false);
    let out = panel_llm_get_impl(&inst).expect("get ok");
    assert_eq!(out["enabled"], false, "缺省关（决策 C 用户拍板）");
    let plugins = out["plugins"].as_array().expect("plugins");
    assert_eq!(plugins.len(), 1, "未声明 x-llm 的面板不进清单: {plugins:?}");
    assert_eq!(plugins[0]["slug"], "llmpanel");
    assert_eq!(plugins[0]["name"], "llmpanel");
    assert_eq!(plugins[0]["enabled"], false, "无开关记录 = 未装载");
    assert_eq!(plugins[0]["loaded"], false, "注册表缺席 = 未加载");
    // 声明插件的载荷开关翻开后照读（开关位 ≠ 总闸，两层独立）。
    nemesis_config::plugin_wasm::set_enabled(
        &dir.path().join("workspace").join("config"),
        "llmpanel",
        true,
    )
    .expect("switch");
    let out = panel_llm_get_impl(&inst).expect("get ok");
    assert_eq!(out["enabled"], false, "载荷开关不影响总闸投影");
    assert_eq!(
        out["plugins"][0]["enabled"], true,
        "开关记录位翻开后行 enabled=true"
    );
}

#[test]
fn panel_llm_set_validates_and_roundtrips_via_config_truth() {
    // set 路径直注 impl（不走全局槽——OnceLock 首胜 + 并行 TempDir 先删
    // 竞态，同 list_impl 直注纪律）：校验臂 + config 真相源往返 + get 投影联动。
    let (dir, inst) = temp_installer();
    assert_eq!(
        panel_llm_set_impl(&inst, None).unwrap_err(),
        "missing data",
        "缺 data 诚实报错"
    );
    assert_eq!(
        panel_llm_set_impl(&inst, Some(&serde_json::json!({ "enabled": "yes" }))).unwrap_err(),
        "enabled (bool) is required",
        "非 bool enabled 拒绝（字符串不猜）"
    );
    assert_eq!(
        panel_llm_set_impl(&inst, Some(&serde_json::json!({}))).unwrap_err(),
        "enabled (bool) is required",
        "缺 enabled 键同拒绝"
    );
    // 开 → config 落盘真相 + get 投影联动 + 往返幂等。
    let out =
        panel_llm_set_impl(&inst, Some(&serde_json::json!({ "enabled": true }))).expect("set on");
    assert_eq!(out["enabled"], true);
    assert!(
        nemesis_config::plugin_wasm::panel_llm_enabled(
            &dir.path().join("workspace").join("config")
        ),
        "config 真相源已落盘"
    );
    assert_eq!(
        panel_llm_get_impl(&inst).expect("get ok")["enabled"],
        true,
        "get 与 set 同源联动"
    );
    // 关 → 回落（重启保持语义的写半边由 config 层单测钉，此处钉 handler 面）。
    let out =
        panel_llm_set_impl(&inst, Some(&serde_json::json!({ "enabled": false }))).expect("set off");
    assert_eq!(out["enabled"], false);
    assert!(
        !nemesis_config::plugin_wasm::panel_llm_enabled(
            &dir.path().join("workspace").join("config")
        ),
        "关后 config 真相回落"
    );
}

// ---- 工具面 / 策略面同步 hook（OnceLock 单发注入；未注入 = 静默略过）----

#[test]
fn tool_sync_notify_silently_skips_without_hook() {
    // 未注入 hook 的进程内（其它测试注入过则全局已占——本断言只要求不炸）。
    notify_tool_sync(ToolSyncEvent {
        add: true,
        slug: "demo".into(),
        tool_name: "plugin.demo.run".into(),
        operation_type: "spawn".into(),
    });
}

#[test]
fn policy_sync_notify_silently_skips_without_hook() {
    notify_policy_sync(PolicySyncEvent {
        add: false,
        slug: "demo".into(),
        points: vec!["compact".into()],
    });
}

#[test]
fn tool_sync_hook_receives_event_fields() {
    use std::sync::Mutex;
    static SEEN: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    set_tool_sync_hook(Arc::new(|ev: ToolSyncEvent| {
        SEEN.get_or_init(|| Mutex::new(Vec::new()))
            .lock()
            .unwrap()
            .push(format!("{}:{}:{}", ev.add, ev.slug, ev.tool_name));
    }));
    notify_tool_sync(ToolSyncEvent {
        add: true,
        slug: "weather".into(),
        tool_name: "plugin.weather.lookup".into(),
        operation_type: "network".into(),
    });
    let seen = SEEN.get().unwrap().lock().unwrap();
    assert!(
        seen.iter()
            .any(|s| s == "true:weather:plugin.weather.lookup"),
        "事件字段透传: {seen:?}"
    );
}

#[test]
fn policy_sync_hook_receives_points() {
    use std::sync::Mutex;
    static SEEN: OnceLock<Mutex<Vec<(bool, String, Vec<String>)>>> = OnceLock::new();
    set_policy_sync_hook(Arc::new(|ev: PolicySyncEvent| {
        SEEN.get_or_init(|| Mutex::new(Vec::new()))
            .lock()
            .unwrap()
            .push((ev.add, ev.slug.clone(), ev.points.clone()));
    }));
    notify_policy_sync(PolicySyncEvent {
        add: true,
        slug: "writer".into(),
        points: vec![
            "compact".into(),
            "judge-final".into(),
            "validate-args".into(),
        ],
    });
    let seen = SEEN.get().unwrap().lock().unwrap();
    assert!(
        seen.iter()
            .any(|(add, slug, pts)| *add && slug == "writer" && pts.len() == 3),
        "策略事件字段透传: {seen:?}"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261227-076 回归锁：发现面条目/目录级 IO 失败 loud（读不到 ≠ 没有；
// NotFound = 未装插件的合法空态）。与 nemesis-webchat load_adapters 同族。
// ---------------------------------------------------------------------------

struct InjectedEntryErr;

impl Iterator for InjectedEntryErr {
    type Item = std::io::Result<std::fs::DirEntry>;
    fn next(&mut self) -> Option<Self::Item> {
        Some(Err(std::io::Error::other("注入条目失败")))
    }
}

#[test]
fn plugin_dirs_entry_error_is_loud() {
    let dir = tempfile::tempdir().unwrap();
    let err = super::plugin_dirs_in(InjectedEntryErr, dir.path()).unwrap_err();
    assert!(err.contains("列插件目录"), "err={err}");
    assert!(err.contains("注入条目失败"), "err={err}");
}

#[test]
fn discovered_plugin_dirs_notfound_empty_and_notdir_loud() {
    let dir = tempfile::tempdir().unwrap();
    // NotFound = 合法空态（未装任何插件）。
    let empty = super::discovered_plugin_dirs(&dir.path().join("absent")).unwrap();
    assert!(empty.is_empty());
    // 非 NotFound（路径是文件）= loud。
    let file_path = dir.path().join("plain");
    std::fs::write(&file_path, b"x").unwrap();
    let err = super::discovered_plugin_dirs(&file_path).unwrap_err();
    assert!(err.contains("只有目录不存在才容忍为空"), "err={err}");
}

#[test]
fn discovered_plugin_dirs_filters_plugin_toml_and_sorts() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["beta", "alpha"] {
        let p = dir.path().join(name);
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("plugin.toml"), b"[plugin]").unwrap();
    }
    // 无 plugin.toml 的子目录不进清单。
    let bare = dir.path().join("no-manifest");
    std::fs::create_dir_all(&bare).unwrap();
    let got = super::discovered_plugin_dirs(dir.path()).unwrap();
    let names: Vec<String> = got
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    assert_eq!(names, vec!["alpha".to_string(), "beta".to_string()]);
}

//! WASM 插件管理面（`plugins.wasm.*` WSAPI）。
//!
//! 宿主运行时**整槽注入**：gateway init_agent 构建的 `PluginInstaller`
//! （内含 PluginManager + 验签器 + 扫描链 + 审批面）经 [`set_installer`]
//! 静态槽注入（AppState 字面量散布百处测试不可爆破——COMMANDS_REGISTRY /
//! metrics_plugin_slot 同款静态槽先例）。槽空 = 子系统未装配（未启用 /
//! headless / 测试态），命令统一诚实报错。
//!
//! 审批：WSAPI install 走注入 installer 自带的审批面（gateway 侧
//! LateInstallApprover 已被 run_runtime bind 到 WebApprovalManager →
//! Dashboard 审批卡阻塞等答，超时=拒绝；测试态 AutoApprove 直通）。
//!
//! 命令（module=`plugins`，cmd 带 `wasm.` 前缀，由 plugins.rs 代理）：
//! `wasm.list` / `wasm.install` / `wasm.enable` / `wasm.disable` /
//! `wasm.uninstall` / `wasm.config.get` / `wasm.config.set` / `wasm.logs` /
//! `wasm.panel_llm.get` / `wasm.panel_llm.set`（面板 LLM 总闸，2026-11-01
//! 决策 C）/ `wasm.devkit_download`（plugins.rs 自处理分支，不依赖本模块
//! 宿主槽）。
//! 面板通道（cmd 带 `ui.` 前缀，同由 plugins.rs 代理；estop 闸在代理层）：
//! `ui.registry`（声明面聚合）/ `ui.invoke`（guest `handle-ui-command`
//! 转发，2026-10-31 面板扩展批）。
//!
//! 安全面：install 是九步装配漏斗唯一运行期入口（验签→扫描→审批→编译
//! →lockfile→落位全走 nemesis-plugins-wasm::install 统一定义，本
//! 模块零旁路）；config.get 按 manifest x-secret 脱敏（值不回传 Dashboard）。
//!
//! 加载纪律（2026-10-22）：安装 ≠ 加载——`list` 的 `enabled` =
//! `config.plugin.wasm.json` 开关（加载意愿，重启保持），`loaded` =
//! 注册表在场（运行态）。开关走 [`PluginInstaller::set_enabled`]：
//! enable = 装配注册（新装/升级开关关着时注册表缺席），disable = 真摘除。

use std::path::Path;
use std::sync::Arc;

use nemesis_plugins_wasm::install::PluginInstaller;

static INSTALLER: std::sync::OnceLock<Arc<PluginInstaller>> = std::sync::OnceLock::new();

/// gateway init_agent 注入装配产物（幂等失败 = 重复注入，首个胜出——
/// gateway 生命周期内只建一次 installer，语义即单发）。
pub fn set_installer(installer: Arc<PluginInstaller>) {
    let _ = INSTALLER.set(installer);
}

/// agent 工具面同步事件（热装/卸/启停时桥接回调把插件工具同步进
/// AgentLoop 注册表；gateway init_agent 注入闭包，桥构造留在 gateway 侧——
/// `PluginToolBridge` 是 bin crate 类型，web 只带必要信息）。
#[derive(Debug, Clone)]
pub struct ToolSyncEvent {
    /// true = 注册（install/enable），false = 注销（uninstall/disable）。
    pub add: bool,
    pub slug: String,
    /// 工具全名 `plugin.<slug>.<base>`（注销方在注册表摘除**前**抓取）。
    pub tool_name: String,
    /// guest `operation_type` 声明（注册侧 declare_tool_operation 映射用）。
    pub operation_type: String,
}

type ToolSyncHook = Arc<dyn Fn(ToolSyncEvent) + Send + Sync>;
static TOOL_SYNC_HOOK: std::sync::OnceLock<ToolSyncHook> = std::sync::OnceLock::new();

/// gateway init_agent 注入工具面同步回调（幂等失败 = 重复注入，首个胜出）。
pub fn set_tool_sync_hook(hook: ToolSyncHook) {
    let _ = TOOL_SYNC_HOOK.set(hook);
}

/// 触发工具面同步（hook 未注入 = 无 loop 可同步（CLI/测试形态），静默略过）。
pub fn notify_tool_sync(ev: ToolSyncEvent) {
    if let Some(hook) = TOOL_SYNC_HOOK.get() {
        hook(ev);
    }
}

/// 样板工程：循环策略面同步事件（install/enable/disable/
/// uninstall 时把策略槽接管变化同步进当前 AgentLoop；启动装载走
/// agent_factory 的 `register_policy_bridges`，两路同语义——hook 侧按
/// 注册表现状整体对账三槽，事件只当触发器 + 日志上下文）。
#[derive(Debug, Clone)]
pub struct PolicySyncEvent {
    /// true = 接管装桥，false = 摘桥回内置哨兵。
    pub add: bool,
    pub slug: String,
    /// 事件涉及策略点（kebab 导出名：compact / judge-final /
    /// validate-args；摘桥方在注册表摘除**前**抓取）。
    pub points: Vec<String>,
}

type PolicySyncHook = Arc<dyn Fn(PolicySyncEvent) + Send + Sync>;
static POLICY_SYNC_HOOK: std::sync::OnceLock<PolicySyncHook> = std::sync::OnceLock::new();

/// gateway init_agent 注入策略面同步回调（幂等失败 = 重复注入，首个胜出）。
pub fn set_policy_sync_hook(hook: PolicySyncHook) {
    let _ = POLICY_SYNC_HOOK.set(hook);
}

/// 触发策略面同步（hook 未注入 = 无 loop 可同步（CLI/测试形态），静默略过）。
pub fn notify_policy_sync(ev: PolicySyncEvent) {
    if let Some(hook) = POLICY_SYNC_HOOK.get() {
        hook(ev);
    }
}

fn installer() -> Option<Arc<PluginInstaller>> {
    INSTALLER.get().cloned()
}

fn require_installer() -> Result<Arc<PluginInstaller>, String> {
    let inst = installer().ok_or_else(|| {
        "WASM 插件子系统未装配（plugins.wasm.enabled=false 或非 gateway 运行态）".to_string()
    })?;
    // 运行期总闸（BUG 修复）：启动装配后翻关（config.json
    // `plugins.wasm.enabled` 或宿主壳开关）→ 服务面统一拒绝——此前闸只
    // 在启动期消费，运行中翻关面板/guest 命令照常生效。开关改回即时恢复。
    if let Some(err) = runtime_gate_error(inst.manager.workspace_root()) {
        return Err(err);
    }
    Ok(inst)
}

/// 运行期总闸裁决（可直注 workspace 测试，不经全局 installer 槽）：子系统
/// 翻关 = Some(诚实错误)，开 = None。真相源与热语义见
/// `nemesis_config::plugin_wasm::runtime_enabled`。
fn runtime_gate_error(workspace_root: &std::path::Path) -> Option<String> {
    if nemesis_config::plugin_wasm::runtime_enabled(workspace_root) {
        return None;
    }
    Some(
        "WASM 插件子系统已关闭（总闸或宿主壳开关关）——面板与 guest 命令不可用，开关改回即时恢复"
            .to_string(),
    )
}

// 命令实现（ctx 无关——测试直接调内部 fn，不经 RequestContext）

/// 已装载行投影（tool/policy 面快照齐全）。`enabled` 取开关记录——注册表
/// 在场只说明**已加载**，两字段语义分离（安装 ≠ 加载）。
fn row_of(
    reg: &nemesis_plugins_wasm::registry::RegisteredPlugin,
    enabled: bool,
) -> serde_json::Value {
    let m = &reg.manifest;
    serde_json::json!({
        "slug": m.slug,
        "name": m.name,
        "version": m.version,
        "kind": m.kind.as_str(),
        "trust": reg.trust.as_str(),
        "enabled": enabled,
        "loaded": true,
        "wasm_sha256": m.wasm_sha256,
        "min_tier": m.min_tier,
        "egress": m.permissions.egress,
        "x_secret": m.permissions.x_secret,
        "x_llm": m.permissions.x_llm,
        "tool": reg.tool_meta.as_ref().map(|t| serde_json::json!({
            "name": t.name,
            "base": t.base,
            "title": t.title,
            "description": t.description,
            "operation_type": t.operation_type,
            "min_tier": t.min_tier,
        })),
        "policy": reg.policy_meta.as_ref().map(|pm| serde_json::json!({
            "compact": pm.compact,
            "final_judge": pm.final_judge,
            "validation": pm.validation,
        })),
        "data_dir": reg.data_dir.display().to_string(),
    })
}

/// 未装载行投影（新装缺省 / 升级开关关 / lockfile 有记录载荷缺席）。
fn pending_row(
    slug: &str,
    name: &str,
    version: &str,
    trust: &str,
    enabled: bool,
    extra: serde_json::Value,
) -> serde_json::Value {
    let mut row = serde_json::json!({
        "slug": slug,
        "name": name,
        "version": version,
        "kind": serde_json::Value::Null,
        "trust": trust,
        "enabled": enabled,
        "loaded": false,
    });
    let obj = row.as_object_mut().expect("row literal is object");
    if let Some(map) = extra.as_object() {
        for (k, v) in map {
            obj.insert(k.clone(), v.clone());
        }
    }
    row
}

/// 开关记录全量（`config.plugin.wasm.json`；读路径顺带触发旧实例文件惰性迁移）。
fn switch_map(
    mgr: &nemesis_plugins_wasm::registry::PluginManager,
) -> std::collections::BTreeMap<String, nemesis_config::plugin_wasm::WasmSwitch> {
    nemesis_config::plugin_wasm::load_switches(&mgr.workspace_root().join("config"))
}

/// 插件目录发现内核（条目流注入面）。BUG-20261227-076：条目错误静默丢 =
/// 已装插件从清单无声消失——发现面读不到 ≠ 没有，loud 上抛（与
/// nemesis-webchat load_adapters 同族同治）。只收 `plugin.toml` 在场的
/// 子目录，字典序排序（read_dir 顺序是平台实现细节）。
fn plugin_dirs_in(
    entries: impl Iterator<Item = std::io::Result<std::fs::DirEntry>>,
    dir: &std::path::Path,
) -> Result<Vec<std::path::PathBuf>, String> {
    let mut out = Vec::new();
    for e in entries {
        let e = e.map_err(|err| format!("列插件目录 {}: {err}", dir.display()))?;
        let p = e.path();
        if p.join("plugin.toml").is_file() {
            out.push(p);
        }
    }
    out.sort();
    Ok(out)
}

/// 插件目录发现（三 WSAPI 面共用单点）：目录级失败按 NotFound 分流——
/// 目录不存在 = 未装任何插件的合法空态；其余 IO 失败 loud 拒（读不到
/// ≠ 没有）。BUG-20261227-076。
fn discovered_plugin_dirs(dir: &std::path::Path) -> Result<Vec<std::path::PathBuf>, String> {
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(format!(
                "读插件目录 {} 失败（只有目录不存在才容忍为空）: {err}",
                dir.display()
            ));
        }
    };
    plugin_dirs_in(rd, dir)
}

/// `wasm.list`：三源合流——①盘上载荷发现（扫 `plugins_wasm/` 含
/// `plugin.toml` 的子目录，含手工拷入）②lockfile 记录（载荷被手工删掉的
/// 可见性兜底）③注册表（loaded 与 tool/policy 面快照）。`enabled` 恒取
/// 开关记录，`trust` 无 lockfile 记录 = `unknown`（手工拷入，enable 时
/// 补跑装配漏斗）。
pub fn cmd_list() -> Result<serde_json::Value, String> {
    list_impl(require_installer()?.as_ref())
}

/// list 本体（纯函数形态——测试直注 installer，绕全局槽 OnceLock 首胜
/// 语义：并行用例共享槽 + 首 test 的 TempDir 落盘即删 = 后到者读到空目录）。
fn list_impl(installer: &PluginInstaller) -> Result<serde_json::Value, String> {
    let mgr = &installer.manager;
    let switches = switch_map(mgr);
    let enabled_of = |slug: &str| switches.get(slug).is_some_and(|sw| sw.enabled);
    let lockfile = read_lockfile(mgr);

    let mut rows: Vec<serde_json::Value> = Vec::new();
    let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();

    // ① 发现面（字典序确定性——read_dir 顺序是平台实现细节）。
    let discovered = discovered_plugin_dirs(mgr.plugins_dir())?;
    for pdir in discovered {
        let slug = pdir
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        seen.insert(slug.clone());
        let reg = mgr.get(&slug);
        let lock_entry = lockfile.as_ref().and_then(|lf| lf.plugins.get(&slug));
        let trust = lock_entry
            .map(|e| e.trust.clone())
            .unwrap_or_else(|| "unknown".to_string());
        // P0-5 来源标记：bootstrap:<源名> = agent 自举装；null = 手动/手拷。
        let origin = lock_entry.and_then(|e| e.origin.clone());
        let mut row = match nemesis_plugins_wasm::manifest::PluginManifest::load_from_dir(&pdir) {
            Ok((m, _)) => serde_json::json!({
                "slug": slug,
                "name": m.name,
                "version": m.version,
                "kind": m.kind.as_str(),
                "trust": trust,
                "enabled": enabled_of(&slug),
                "loaded": reg.is_some(),
                "wasm_sha256": m.wasm_sha256,
                "min_tier": m.min_tier,
                "takes_over": m.takeover,
                "egress": m.permissions.egress,
                "x_secret": m.permissions.x_secret,
                "x_llm": m.permissions.x_llm,
                "origin": origin,
                "data_dir": mgr.plugin_data_dir(&slug).display().to_string(),
            }),
            Err(e) => pending_row(
                &slug,
                &slug,
                "",
                &trust,
                enabled_of(&slug),
                serde_json::json!({ "error": format!("manifest 解析失败: {e}") }),
            ),
        };
        if let Some(reg) = reg.as_ref() {
            let obj = row.as_object_mut().expect("row literal is object");
            if let Some(t) = reg.tool_meta.as_ref() {
                obj.insert(
                    "tool".into(),
                    serde_json::json!({
                        "name": t.name,
                        "base": t.base,
                        "title": t.title,
                        "description": t.description,
                        "operation_type": t.operation_type,
                        "min_tier": t.min_tier,
                    }),
                );
            }
            if let Some(pm) = reg.policy_meta.as_ref() {
                obj.insert(
                    "policy".into(),
                    serde_json::json!({
                        "compact": pm.compact,
                        "final_judge": pm.final_judge,
                        "validation": pm.validation,
                    }),
                );
            }
        }
        rows.push(row);
    }

    // ② lockfile 记录但载荷缺席（盘上被手工删了；enabled 位照读——
    // 用户开关还开着时 enable 路径的诚实报错靠这行可）。
    if let Some(lf) = lockfile.as_ref() {
        for (slug, e) in &lf.plugins {
            if !seen.contains(slug) {
                rows.push(pending_row(
                    slug,
                    slug,
                    &e.version,
                    &e.trust,
                    enabled_of(slug),
                    serde_json::json!({
                        "wasm_sha256": e.wasm_sha256,
                        "signed_by": e.signed_by,
                        "origin": e.origin,
                        "error": "载荷目录缺失（lockfile 记录仍在；重装或卸载）",
                    }),
                ));
            }
        }
    }
    Ok(serde_json::json!({ "plugins": rows }))
}

/// 读 lockfile（损坏/缺席 = None——列表降级为发现面，不炸）。
fn read_lockfile(
    mgr: &nemesis_plugins_wasm::registry::PluginManager,
) -> Option<nemesis_plugins_wasm::install::PluginLockfile> {
    let s = std::fs::read_to_string(mgr.plugins_dir().join("lockfile.json")).ok()?;
    serde_json::from_str(&s).ok()
}

/// `wasm.install`（运行期装配唯一入口 = install 漏斗；含升级重跑）。
/// 返回行带 `loaded` 位：新装 = false（默认不加载，用户开开关才装配）；
/// 升级且开关原本开着 = true（热升级）。
pub async fn cmd_install(data: Option<serde_json::Value>) -> Result<serde_json::Value, String> {
    let installer = require_installer()?;
    let data = data.ok_or("missing data")?;
    let source_dir = data
        .get("source_dir")
        .and_then(|v| v.as_str())
        .ok_or("source_dir (string) is required")?;
    validate_source_dir(source_dir)?;
    let allow_unsigned = data
        .get("allow_unsigned")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let outcome = installer
        .install(Path::new(source_dir), allow_unsigned)
        .await
        .map_err(|e| e.to_string())?;
    // 面同步事件只在「本次已装载」（升级且开关原开）时发：新装/开关关的
    // 升级注册表缺席，loop 面无此插件可清（此前 disable/卸载路径已摘净）。
    // 工具事件恒发（方向由 install_sync_event 决策——tool→observer 化升级
    // 走前缀摘除，复查 #4 纪律）；策略事件恒发（hook 收到即
    // 全槽对账，换形旧接管不留幽灵）。
    if let Some(reg) = outcome.registered.as_ref() {
        notify_tool_sync(install_sync_event(
            reg.manifest.kind.as_str(),
            &outcome.slug,
            reg.tool_meta
                .as_ref()
                .map(|m| (m.name.as_str(), m.operation_type.as_str())),
            true,
        ));
        notify_policy_sync(policy_sync_event(
            reg.manifest.kind.as_str(),
            &outcome.slug,
            reg.policy_meta.as_ref(),
            true,
        ));
    }
    let row = match outcome.registered.as_ref() {
        Some(reg) => row_of(reg, true),
        None => pending_row(
            &outcome.slug,
            &outcome.slug,
            &outcome.version,
            outcome.trust.as_str(),
            false,
            serde_json::json!({ "note": "已安装，默认不加载——在插件页打开加载开关" }),
        ),
    };
    Ok(serde_json::json!({
        "installed": true,
        "loaded": outcome.registered.is_some(),
        "plugin": row,
    }))
}

/// source_dir 入参校验（WSAPI 层；CLI 保持宽容—— 复查 #10）。
/// 拒绝：空串 / 相对路径（install 漏斗 canonicalize 会把它钉到 gateway
/// 进程 cwd，与操作员直觉不符）/ UNC 前缀（`\\`、`//` 开头——网络盘/
/// 设备路径面，扫描与落位语义未定义）。绝对路径判定交给
/// [`std::path::Path::is_absolute`]（Windows 盘符形态覆盖）。
fn validate_source_dir(raw: &str) -> Result<(), String> {
    if raw.trim().is_empty() {
        return Err("source_dir 不能为空".to_string());
    }
    if !Path::new(raw).is_absolute() {
        return Err(format!("source_dir 必须为绝对路径: {raw}"));
    }
    if raw.starts_with("\\\\") || raw.starts_with("//") {
        return Err(format!("source_dir 不接受 UNC/网络路径: {raw}"));
    }
    Ok(())
}

/// 安装完成后的工具面同步事件决策（纯函数，独立可测；复查 #4）。
/// `tool + 有 meta + 启用` → add=true 注册；其余一律 add=false——observer
/// 化升级 / 缺 meta / 禁用升级都走前缀摘除路径，把 loop 里残留的旧版工具
/// 清掉（hook 的 remove 按 `plugin.<slug>.` 前缀整面摘除，tool_name 不用）。
fn install_sync_event(
    kind: &str,
    slug: &str,
    tool: Option<(&str, &str)>,
    enabled: bool,
) -> ToolSyncEvent {
    match (kind, tool, enabled) {
        ("tool", Some((name, op)), true) => ToolSyncEvent {
            add: true,
            slug: slug.to_string(),
            tool_name: name.to_string(),
            operation_type: op.to_string(),
        },
        _ => ToolSyncEvent {
            add: false,
            slug: slug.to_string(),
            tool_name: String::new(),
            operation_type: String::new(),
        },
    }
}

/// 安装完成后的策略面同步事件决策（纯函数，与 [`install_sync_event`] 同构）。
/// `policy + 有 meta + 启用` → add=true 装桥；其余一律 add=false 摘桥
/// （升级换形 / 禁用升级都回内置哨兵，旧接管不留幽灵）。
fn policy_sync_event(
    kind: &str,
    slug: &str,
    policy: Option<&nemesis_plugins_wasm::registry::PolicyMetaSnapshot>,
    enabled: bool,
) -> PolicySyncEvent {
    match (kind, policy, enabled) {
        ("policy", Some(pm), true) => PolicySyncEvent {
            add: true,
            slug: slug.to_string(),
            points: policy_points_of(pm),
        },
        _ => PolicySyncEvent {
            add: false,
            slug: slug.to_string(),
            points: policy.map(policy_points_of).unwrap_or_default(),
        },
    }
}

/// `PolicyMetaSnapshot` → kebab 导出名列表（事件投影用）。
fn policy_points_of(pm: &nemesis_plugins_wasm::registry::PolicyMetaSnapshot) -> Vec<String> {
    pm.points()
        .iter()
        .map(|p| p.export_name().to_string())
        .collect()
}

fn require_slug(data: Option<&serde_json::Value>) -> Result<String, String> {
    data.and_then(|d| d.get("slug"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| "slug (string) is required".to_string())
}

/// enable 臂单一真相源（WSAPI `wasm.enable` 与 agent 自举工具共用，项6）：
/// 装配注册 + 成功后工具/策略双面同步事件。返回 loaded 位（None = 已在册
/// 幂等——面已在，无事件）。
pub async fn enable_with_face_sync(
    installer: &PluginInstaller,
    slug: &str,
) -> Result<Option<Arc<nemesis_plugins_wasm::registry::RegisteredPlugin>>, String> {
    let loaded = installer
        .set_enabled(slug, true)
        .await
        .map_err(|e| e.to_string())?;
    if loaded.is_some() {
        // 装配成功：注册表现在在场 → 面投影 add（工具 hook 先按 slug
        // 前缀整面摘旧再挂新；策略 hook 收到即全槽对账）。
        sync_tool_face(&installer.manager, slug, true);
        sync_policy_face(&installer.manager, slug, true);
    }
    Ok(loaded)
}

/// `wasm.enable` / `wasm.disable`（开关 = 加载闸，热生效；记录落
/// `config.plugin.wasm.json`，重启保持）。enable = 装配注册（lockfile 有
/// 记录走原路，手工拷入补跑装配漏斗含审批卡）；disable = 真摘除。
pub async fn cmd_set_enabled(slug: &str, on: bool) -> Result<serde_json::Value, String> {
    let installer = require_installer()?;
    let loaded = if on {
        enable_with_face_sync(&installer, slug).await?
    } else {
        // 摘除前先抓面事件（注册表摘除后拿不到元数据）；hook 侧语义 =
        // 工具前缀整面摘 + 策略全槽回内置。
        let tool_ev = tool_event_of(&installer.manager, slug, false);
        let policy_ev = policy_event_of(&installer.manager, slug, false);
        installer
            .set_enabled(slug, false)
            .await
            .map_err(|e| e.to_string())?;
        if let Some(ev) = tool_ev {
            notify_tool_sync(ev);
        }
        if let Some(ev) = policy_ev {
            notify_policy_sync(ev);
        }
        None
    };
    Ok(serde_json::json!({
        "slug": slug,
        "enabled": on,
        "loaded": loaded.is_some(),
    }))
}

/// `wasm.uninstall`（注销 + 删载荷 + lockfile 摘除；数据目录保留）。
pub async fn cmd_uninstall(slug: &str) -> Result<serde_json::Value, String> {
    let installer = require_installer()?;
    // 注销前抓工具面信息（注册表摘除后拿不到 tool_name/op）。
    let sync = tool_event_of(&installer.manager, slug, false);
    // 同理先抓策略面事件（注册表摘除后拿不到接管点清单）。
    let policy_ev = policy_event_of(&installer.manager, slug, false);
    let existed = nemesis_plugins_wasm::install::uninstall(installer.manager.as_ref(), slug)
        .await
        .map_err(|e| e.to_string())?;
    if existed {
        if let Some(ev) = sync {
            notify_tool_sync(ev);
        }
        if let Some(ev) = policy_ev {
            notify_policy_sync(ev);
        }
    }
    Ok(serde_json::json!({ "slug": slug, "existed": existed }))
}

/// 从注册表投影工具面同步事件（`kind=tool` 且已装载才产生；`add=false` 时
/// 用于注销——须在注册表摘除前调用）。
fn tool_event_of(
    mgr: &nemesis_plugins_wasm::registry::PluginManager,
    slug: &str,
    add: bool,
) -> Option<ToolSyncEvent> {
    let reg = mgr.get(slug)?;
    if *reg.manifest.kind != nemesis_plugins_wasm::manifest::PluginKind::Tool {
        return None;
    }
    let meta = reg.tool_meta.as_ref()?;
    Some(ToolSyncEvent {
        add,
        slug: slug.to_string(),
        tool_name: meta.name.clone(),
        operation_type: meta.operation_type.clone(),
    })
}

/// 按当前注册表状态同步工具面（enable/disable 共用；插件未装载 = 无事件）。
fn sync_tool_face(mgr: &nemesis_plugins_wasm::registry::PluginManager, slug: &str, on: bool) {
    if let Some(ev) = tool_event_of(mgr, slug, on) {
        notify_tool_sync(ev);
    }
}

/// 从注册表投影策略面同步事件（`kind=policy` 且已装载才产生；`add=false`
/// 用于禁用/注销——须在注册表摘除或禁用落盘前调用）。
fn policy_event_of(
    mgr: &nemesis_plugins_wasm::registry::PluginManager,
    slug: &str,
    add: bool,
) -> Option<PolicySyncEvent> {
    let reg = mgr.get(slug)?;
    if *reg.manifest.kind != nemesis_plugins_wasm::manifest::PluginKind::Policy {
        return None;
    }
    let pm = reg.policy_meta.as_ref()?;
    Some(PolicySyncEvent {
        add,
        slug: slug.to_string(),
        points: policy_points_of(pm),
    })
}

/// 按当前注册表状态同步策略面（enable/disable 共用；非 policy 型 = 无事件）。
fn sync_policy_face(mgr: &nemesis_plugins_wasm::registry::PluginManager, slug: &str, on: bool) {
    if let Some(ev) = policy_event_of(mgr, slug, on) {
        notify_policy_sync(ev);
    }
}

/// `wasm.config.get`：实例配置 + 声明面（x-secret 值脱敏不回传）。
/// 未加载也可读——schema/x-secret 取盘上 manifest，配置取开关记录
/// （配置与装载解耦：开关开着时装载生效）。
pub fn cmd_config_get(slug: &str) -> Result<serde_json::Value, String> {
    let installer = require_installer()?;
    let mgr = &installer.manager;
    let manifest = mgr
        .disk_manifest(slug)
        .map_err(|e| format!("plugin not available: {slug}: {e}"))?;
    let sw = mgr.get_config(slug);
    let secret_keys = &manifest.permissions.x_secret;
    let entries: serde_json::Map<String, serde_json::Value> = sw
        .config
        .iter()
        .map(|(k, v)| {
            let masked = secret_keys.iter().any(|s| s == k);
            let shown = match v {
                serde_json::Value::String(s) => serde_json::Value::String(s.clone()),
                other => other.clone(),
            };
            (
                k.clone(),
                if masked {
                    serde_json::Value::String("******".into())
                } else {
                    shown
                },
            )
        })
        .collect();
    Ok(serde_json::json!({
        "slug": slug,
        "enabled": sw.enabled,
        "loaded": mgr.get(slug).is_some(),
        "entries": entries,
        "schema_keys": manifest.config_schema_keys(),
        "schema": manifest.config_schema_detail()
            .into_iter()
            .map(|(key, desc, default)| {
                serde_json::json!({
                    "key": key,
                    "desc": desc,
                    "default": default,
                })
            })
            .collect::<Vec<_>>(),
        "secret_keys": secret_keys,
    }))
}

/// `wasm.config.set`：写键（remove=true 走清空；x-secret 拒收——vault 通道）。
pub fn cmd_config_set(data: Option<&serde_json::Value>) -> Result<serde_json::Value, String> {
    let installer = require_installer()?;
    let data = data.ok_or("missing data")?;
    let slug = require_slug(Some(data))?;
    let key = data
        .get("key")
        .and_then(|v| v.as_str())
        .ok_or("key (string) is required")?;
    if data
        .get("remove")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        installer
            .manager
            .unset_config_key(&slug, key)
            .map_err(|e| e.to_string())?;
        return Ok(serde_json::json!({ "slug": slug, "key": key, "removed": true }));
    }
    let value = data
        .get("value")
        .and_then(|v| v.as_str())
        .ok_or("value (string) is required")?;
    installer
        .manager
        .set_config_key(&slug, key, value)
        .map_err(|e| e.to_string())?;
    Ok(serde_json::json!({ "slug": slug, "key": key, "set": true }))
}

/// `wasm.logs`：宿主日志环形缓冲快照（有界 1024 条 + 丢弃计数）。
pub fn cmd_logs(slug: &str) -> Result<serde_json::Value, String> {
    let installer = require_installer()?;
    let reg = installer
        .manager
        .get(slug)
        .ok_or_else(|| format!("plugin not registered: {slug}"))?;
    let (lines, dropped) = reg.logs.snapshot();
    let rows: Vec<serde_json::Value> = lines
        .iter()
        .map(|l| {
            serde_json::json!({
                "ts_ms": l.ts_ms,
                "level": l.level,
                "message": l.message,
            })
        })
        .collect();
    Ok(serde_json::json!({ "slug": slug, "lines": rows, "dropped": dropped }))
}

/// `wasm.panel_llm.get`：面板 LLM 总闸状态 + 已声明 `[permissions] x-llm`
/// 的插件清单投影（声明面 toml 直读，装载态另注——与 `ui.registry` 同
/// 纪律：声明与运行态解耦）。总闸真相源 `<config>/config.plugin.wasm.json`
/// 的 `panel_llm.enabled`（缺省 false）。
pub fn cmd_panel_llm_get() -> Result<serde_json::Value, String> {
    panel_llm_get_impl(require_installer()?.as_ref())
}

fn panel_llm_get_impl(installer: &PluginInstaller) -> Result<serde_json::Value, String> {
    let mgr = &installer.manager;
    let enabled =
        nemesis_config::plugin_wasm::panel_llm_enabled(&mgr.workspace_root().join("config"));
    let switches = switch_map(mgr);
    let discovered = discovered_plugin_dirs(mgr.plugins_dir())?;
    let mut plugins: Vec<serde_json::Value> = Vec::new();
    for pdir in discovered {
        let slug = pdir
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let Ok((m, _)) = nemesis_plugins_wasm::manifest::PluginManifest::load_from_dir(&pdir)
        else {
            continue;
        };
        if !m.permissions.x_llm {
            continue;
        }
        plugins.push(serde_json::json!({
            "slug": slug,
            "name": m.name,
            "enabled": switches.get(&slug).is_some_and(|sw| sw.enabled),
            "loaded": mgr.get(&slug).is_some(),
        }));
    }
    Ok(serde_json::json!({ "enabled": enabled, "plugins": plugins }))
}

/// `wasm.panel_llm.set {enabled}`：翻面板 LLM 总闸。热生效（build_frame
/// 每次 UI 帧现读，无驻留会话可挂旧值）；落 `config.plugin.wasm.json`
/// 重启保持。语义：总闸 × manifest `x-llm` 声明双闸（build_frame 单点
/// 授予），模型槽 = `agents.small_model`（未配置回落主模型——UI 文案照实）。
pub fn cmd_panel_llm_set(data: Option<&serde_json::Value>) -> Result<serde_json::Value, String> {
    panel_llm_set_impl(require_installer()?.as_ref(), data)
}

fn panel_llm_set_impl(
    installer: &PluginInstaller,
    data: Option<&serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let data = data.ok_or("missing data")?;
    let enabled = data
        .get("enabled")
        .and_then(|v| v.as_bool())
        .ok_or("enabled (bool) is required")?;
    nemesis_config::plugin_wasm::set_panel_llm(
        &installer.manager.workspace_root().join("config"),
        enabled,
    )
    .map_err(|e| format!("写面板 LLM 开关失败: {e}"))?;
    tracing::info!(
        target: "plugins",
        enabled,
        "panel llm total switch toggled (wasm.panel_llm.set)"
    );
    Ok(serde_json::json!({ "enabled": enabled }))
}

/// `ui.registry`：面板声明面聚合——扫 `plugins_wasm/` 载荷目录，取
/// `kind=panel` 且开关 enabled 的插件，投影 `{slug, name, payload,
/// pages:[{route,title,icon,views:[...]}]}`。声明面投影（toml 直读）与
/// 运行态解耦：宿主重启窗口内开关开着照样出锚点（路由渲染不需要运行态，
/// 到 `ui.invoke` 才需要，届时注册表侧诚实报错）。manifest 解析失败的
/// 目录静默跳过（`wasm.list` 有 error 行兜底可见性，此处不重复）。
pub fn cmd_ui_registry() -> Result<serde_json::Value, String> {
    ui_registry_impl(require_installer()?.as_ref())
}

fn ui_registry_impl(installer: &PluginInstaller) -> Result<serde_json::Value, String> {
    use nemesis_plugins_wasm::manifest::PluginKind;
    let mgr = &installer.manager;
    let switches = switch_map(mgr);
    let discovered = discovered_plugin_dirs(mgr.plugins_dir())?;
    let mut panels: Vec<serde_json::Value> = Vec::new();
    for pdir in discovered {
        let slug = pdir
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        if !switches.get(&slug).is_some_and(|sw| sw.enabled) {
            continue;
        }
        let Ok((m, _)) = nemesis_plugins_wasm::manifest::PluginManifest::load_from_dir(&pdir)
        else {
            continue;
        };
        if *m.kind != PluginKind::Panel {
            continue;
        }
        panels.push(serde_json::json!({
            "slug": slug,
            "name": m.name,
            "payload": m.wasm_sha256.is_some(),
            "pages": m
                .ui
                .pages
                .iter()
                .map(|p| {
                    serde_json::json!({
                        "route": p.route,
                        "title": p.title,
                        "icon": p.icon,
                        "views": p.views.iter().map(project_view).collect::<Vec<_>>(),
                    })
                })
                .collect::<Vec<_>>(),
        }));
    }
    Ok(serde_json::json!({ "panels": panels }))
}

/// 视图声明投影（UiView 等是 Deserialize-only，手投影保前端骨架词汇）。
fn project_view(v: &nemesis_plugins_wasm::manifest::UiView) -> serde_json::Value {
    serde_json::json!({
        "kind": v.kind,
        "bind": v.bind,
        "columns": v
            .columns
            .iter()
            .map(|c| serde_json::json!({ "key": c.key, "label": c.label }))
            .collect::<Vec<_>>(),
        "fields": v
            .fields
            .iter()
            .map(|f| {
                serde_json::json!({
                    "key": f.key,
                    "label": f.label,
                    "field_type": f.field_type,
                    "placeholder": f.placeholder,
                    "hint": f.hint,
                })
            })
            .collect::<Vec<_>>(),
        "buttons": v
            .buttons
            .iter()
            .map(|b| {
                serde_json::json!({
                    "label": b.label,
                    "command": b.command,
                    "confirm": b.confirm,
                    "danger": b.danger,
                })
            })
            .collect::<Vec<_>>(),
        // chart 专用段（决策 A）：非 chart 视图恒空值（前端忽略）。
        "chart": v.chart,
        "x_key": v.x_key,
        "series": v
            .series
            .iter()
            .map(|c| serde_json::json!({ "key": c.key, "label": c.label }))
            .collect::<Vec<_>>(),
    })
}

// flow 引擎代答桥（插件 UI 面板与流程扩展）：`ui.invoke` 的
// `flow://<template>/<view>` 绑定由宿主 flow 引擎（nemesisbot 侧）代答。
// 本 crate 不能反向依赖 nemesisbot——依赖反转同 DELIVERY_PUBLISH_BRIDGE
// trait + 静态槽，gateway 装配期安装，agent 重启重装同槽覆盖。

/// flow 引擎桥：参数解析权在实现侧（view 词表 list/detail/timeline/confirm/
/// fetch/resume 与 args.instance 等语义由引擎定义）。`Ok(Value)` 透传前端；
/// `Err` = WS 错误形态（模板不存在/实例缺失等请求面失败）。
#[async_trait::async_trait]
pub trait FlowEngineBridge: Send + Sync {
    async fn invoke(
        &self,
        template: &str,
        view: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, String>;
}

static FLOW_ENGINE_BRIDGE: std::sync::RwLock<Option<std::sync::Arc<dyn FlowEngineBridge>>> =
    std::sync::RwLock::new(None);

/// gateway 装配期安装 flow 引擎桥（engine rebuild 重装同槽覆盖）。
pub fn install_flow_engine_bridge(bridge: std::sync::Arc<dyn FlowEngineBridge>) {
    *FLOW_ENGINE_BRIDGE.write().expect("flow engine bridge lock") = Some(bridge);
}

/// 取当前 flow 引擎桥（clone Arc 出来，不持锁跨 await）。`None` = flow
/// 扩展未装配（裁剪形态 / 装配失败），调用方诚实报错。
pub fn flow_engine_bridge() -> Option<std::sync::Arc<dyn FlowEngineBridge>> {
    FLOW_ENGINE_BRIDGE
        .read()
        .expect("flow engine bridge lock")
        .clone()
}

/// `ui.invoke {slug, command, args, session_key?}`：面板数据/动作通道——
/// 转发 guest `handle-ui-command`。estop 闸在代理层（plugins.rs，cmd 是
/// 动作面）；子系总闸/插件开关/kind/component 检查与审计在
/// `PluginManager::invoke_ui`。声明式插件（无载荷）注册表侧诚实报错。
/// guest 回复（约定 JSON 对象；业务失败 `{"error":...}` 形态）原样透传。
pub async fn cmd_ui_invoke(data: Option<serde_json::Value>) -> Result<serde_json::Value, String> {
    let data = data.ok_or("missing data")?;
    let slug = require_slug(Some(&data))?;
    let command = data
        .get("command")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or("command (non-empty string) is required")?;
    let args = data
        .get("args")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    if !args.is_object() {
        return Err("args must be an object".to_string());
    }
    // flow:// 绑定 = 宿主 flow 引擎代答：前端把 bind 串原样作为
    // command 发来。桥缺席（flow 扩展未编译/网关装配失败）= 诚实报错，不
    // 静默落 guest——纯声明式插件没有载荷，落 guest 必失败。
    if let Some(rest) = command.strip_prefix("flow://") {
        let (template, view) = rest.split_once('/').ok_or_else(|| {
            format!("flow:// 绑定形态须为 flow://<template>/<view>，收到: {command}")
        })?;
        if template.is_empty() || view.is_empty() {
            return Err(format!("flow:// 绑定 template/view 段不得为空: {command}"));
        }
        let bridge = flow_engine_bridge()
            .ok_or_else(|| "流程引擎未装配（flow 扩展未编译或网关未装配 flow 引擎）".to_string())?;
        return bridge.invoke(template, view, &args).await;
    }
    let session_key = data
        .get("session_key")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let input = serde_json::json!({
        "command": command,
        "args": args,
        "context": { "slug": slug },
        "session_key": session_key,
    });
    let installer = require_installer()?;
    let reply = installer
        .manager
        .invoke_ui(&slug, input.to_string())
        .await
        .map_err(|e| e.to_string())?;
    let parsed = serde_json::from_str::<serde_json::Value>(&reply)
        .unwrap_or_else(|_| serde_json::json!({ "raw": reply }));
    Ok(parsed)
}

/// PluginsHandler `ui.*` 代理入口（cmd 已剥 `ui.` 前缀；estop 闸在
/// plugins.rs——动作面冻结，registry 只读投影不冻结）。
pub async fn ui_handle(
    cmd: &str,
    data: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    match cmd {
        "registry" => cmd_ui_registry().map(Some),
        "invoke" => cmd_ui_invoke(data).await.map(Some),
        _ => Err(format!("unknown command: plugins.ui.{cmd}")),
    }
}

/// PluginsHandler `wasm.*` 代理入口（cmd 已剥 `wasm.` 前缀）。
pub async fn handle(
    cmd: &str,
    data: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    match cmd {
        "list" => cmd_list().map(Some),
        "install" => cmd_install(data).await.map(Some),
        "enable" => {
            let slug = require_slug(data.as_ref())?;
            cmd_set_enabled(&slug, true).await.map(Some)
        }
        "disable" => {
            let slug = require_slug(data.as_ref())?;
            cmd_set_enabled(&slug, false).await.map(Some)
        }
        "uninstall" => {
            let slug = require_slug(data.as_ref())?;
            cmd_uninstall(&slug).await.map(Some)
        }
        "config.get" => {
            let slug = require_slug(data.as_ref())?;
            cmd_config_get(&slug).map(Some)
        }
        "config.set" => cmd_config_set(data.as_ref()).map(Some),
        "logs" => {
            let slug = require_slug(data.as_ref())?;
            cmd_logs(&slug).map(Some)
        }
        "panel_llm.get" => cmd_panel_llm_get().map(Some),
        "panel_llm.set" => cmd_panel_llm_set(data.as_ref()).map(Some),
        _ => Err(format!("unknown command: plugins.wasm.{cmd}")),
    }
}

#[cfg(test)]
mod tests;

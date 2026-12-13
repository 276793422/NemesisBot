//! 原生插件库开关（本地 C-ABI 插件 DLL 的启用/停用持久化）。
//!
//! 八个原生插件（plugin_ui / plugin_onnx / eval_monitor_dll / plugin_wasm /
//! plugin_vm / plugin_roaming / plugin_resources / plugin_mail；名册 =
//! 宿主器官清单，2026-12-05 P0.7 基建通用化起冻结——新 C-ABI 插件一律走
//! 纯轨扫描自动发现，无宿主码改动）与通用契约
//! 夹具 plugin_fixture（Native Plugin ABI 验证件，**不在 Dashboard 名册**）
//! 共用一份开关文件
//! `<workspace>/config/config.plugin.native.json`（独立
//! 配置文件作为长期记忆；2026-10-22 前身文件名 `plugins_native.json`，
//! 首次读取时惰性迁移改名，见 [`migrate_legacy_file`]）。schema：
//!
//! ```json
//! { "plugins": { "plugin_ui": { "enabled": false } } }
//! ```
//!
//! **缺省语义 = enabled**（文件/键缺席按启用处理——向后兼容既有安装，
//! 首次使用无需迁移）。装载点消费 [`load_enabled`]；Dashboard 开关切
//! 走 [`set_enabled`]（读-改-写，保留其他插件条目）。装载闸与签名策略
//! 在 nemesisbot 侧（`native_plugins` 模块）——本 crate 只管文件真相。
//!
//! **P0.7 纯轨字符串键变体**（[`load_enabled_opt`] / [`set_enabled_key`]）：
//! 任意 `plugin_<name>` 键同一份文件同一语义；`_opt` 三态读供纯轨签名
//! 锚定缺省裁决（None = 无用户意志）。enum 形态是字符串形态的薄委托
//!（单一真相源），键空间不隔离——同键互写合法。
//!
//! 注意与 wasm 插件开关（`plugin_wasm` 模块，`config.plugin.wasm.json`）
//! 的纪律差异：native 有签名验签体系、缺省启用；wasm 组件一律默认
//! 不加载（用户显式开开关才装配）。两份文件互不兼容，勿混用。

use std::collections::BTreeMap;
use std::path::Path;

/// 原生插件目录身份（与 `nemesis_utils::find_plugin_library` 的 base_name
/// 同源——id 即库探测名，Windows 自带连字符变体回退）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativePluginId {
    /// WebView UI / 系统托盘（desktop 子系统）。
    PluginUi,
    /// ONNX 嵌入推理（强化记忆）。
    PluginOnnx,
    /// eval 沙盒监控 DLL。
    EvalMonitor,
    /// WASM 插件宿主壳。
    PluginWasm,
    /// VM 显示通道（sandbox VM 画面中继到 Dashboard；C-ABI 解冻首例）。
    PluginVm,
    /// QUIC 中继/名册传输面（iroh 组网；C-ABI 解冻第二例，新式交互插件）。
    PluginRoaming,
    /// 附加资源载体（人格超市上游快照编译期内嵌；C-ABI 解冻第三例，
    /// 纯数据资源查询面——无 init/vtable/停机语义）。
    PluginResources,
    /// 邮件基础设施（SMTP/POP3 服务端 + 客户端发信；C-ABI 解冻第四例，
    /// 新式交互插件——maildir 分库存储按地址注册制）。
    PluginMail,
    /// 通用原生插件契约（Native Plugin ABI，`np_` 符号族）夹具——开发/测试
    /// 态全链验证件。**刻意不在 [`ALL`] 名册**：生产部署目录不该有它，
    /// Dashboard 清单不列、未知库扫描照常按「不在册」标记；开关/签名
    /// policy 与正式插件同源（同一份开关文件的 `plugin_fixture` 键），
    /// 供通用装载器全链验证消费。
    NativeFixture,
}

impl NativePluginId {
    /// 全量目录（页面清单顺序 = 此处顺序）。
    pub const ALL: &'static [NativePluginId] = &[
        NativePluginId::PluginOnnx,
        NativePluginId::PluginUi,
        NativePluginId::EvalMonitor,
        NativePluginId::PluginWasm,
        NativePluginId::PluginVm,
        NativePluginId::PluginRoaming,
        NativePluginId::PluginResources,
        NativePluginId::PluginMail,
    ];

    /// 库探测名（find_plugin_library base_name）。
    pub fn id(self) -> &'static str {
        match self {
            NativePluginId::PluginUi => "plugin_ui",
            NativePluginId::PluginOnnx => "plugin_onnx",
            NativePluginId::EvalMonitor => "eval_monitor_dll",
            NativePluginId::PluginWasm => "plugin_wasm",
            NativePluginId::PluginVm => "plugin_vm",
            NativePluginId::PluginRoaming => "plugin_roaming",
            NativePluginId::PluginResources => "plugin_resources",
            NativePluginId::PluginMail => "plugin_mail",
            NativePluginId::NativeFixture => "plugin_fixture",
        }
    }

    /// WSAPI/CLI 字符串解析（未知 id = None）。
    pub fn from_id(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|p| p.id() == s)
    }

    /// 开关是否即时生效（false = 重启后生效）。目前只有 eval 监控是
    /// 事件驱动装载（每次 eval 会话开始查闸）——其余七个都在 gateway
    /// 装配期一次性消费。
    pub fn immediate_effect(self) -> bool {
        matches!(self, NativePluginId::EvalMonitor)
    }
}

/// 开关文件路径（`<config_dir>/config.plugin.native.json`）。
pub fn plugins_native_config_path(config_dir: &Path) -> std::path::PathBuf {
    config_dir.join("config.plugin.native.json")
}

/// 旧版开关文件路径（前的 `plugins_native.json`，仅迁移用）。
const LEGACY_FILE_NAME: &str = "plugins_native.json";

/// 惰性迁移：新版文件缺席且旧版在场 → 旧内容原样落到新版文件名，删除旧
/// 文件。失败不阻塞读路径（WARN + 留守旧位，下次再试）。
///
/// **调用方必须已持 `config_write_lock`**（读路径
/// `load_enabled` 的迁移调用曾零锁——rename 会把并发 `set_enabled` 刚落盘
/// 的开关文件整个替换成旧内容（Windows/Unix rename 皆覆盖已存在目标），
/// 用户切换静默回退；同族先例在 plugin_wasm
/// load_switches 修过同构位点）。写侧（`set_enabled`）自带罩锁；重复调用
/// 靠「新版在场即短路」幂等。
fn migrate_legacy_file(path: &Path) {
    let Some(parent) = path.parent() else { return };
    let legacy = parent.join(LEGACY_FILE_NAME);
    if !legacy.exists() {
        return; // 旧文件不在场 = 无可迁移
    }
    if path.exists() {
        // 新版已在场（并发或先前迁移过写了一半）——旧文件作废弃副本清理。
        let _ = nemesis_utils::fsutil::remove_file_resilient(&legacy);
        return;
    }
    // 同目录 rename = 原子迁移（旧「读+写+删」中段崩溃
    // 新旧两份全丢；rename 失败源文件原位留守，下次读重试）。
    match std::fs::rename(&legacy, path) {
        Ok(()) => tracing::info!(
            from = %legacy.display(),
            to = %path.display(),
            "[NativePlugin] 开关文件已迁移为规范命名"
        ),
        Err(e) => tracing::warn!(
            from = %legacy.display(),
            to = %path.display(),
            error = %e,
            "[NativePlugin] 开关文件迁移未完成（留守旧位，下次重试）"
        ),
    }
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct SwitchFile {
    #[serde(default)]
    plugins: BTreeMap<String, SwitchEntry>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SwitchEntry {
    #[serde(default = "default_true")]
    enabled: bool,
}

fn default_true() -> bool {
    true
}

/// 三态开关读（P0.7 纯轨签名锚定缺省消费）：`Some(bool)` = 用户显式键；
/// `None` = 键缺席（文件缺席 / 解析失败同归 None——纯轨缺省裁决按
/// 「无用户意志」走签名锚定缺省，与 enum 轨的 fail-open 缺省启用是两个
/// 语义面，刻意分开）。解析失败 WARN 可见性与 [`load_enabled`] 同款。
///
/// 本函数**非纯读**（首读可能触发迁移 rename 落盘），全程罩
/// `config_write_lock`（同 [`load_enabled`] 纪律）。
pub fn load_enabled_opt(config_dir: &Path, key: &str) -> Option<bool> {
    let _serial = crate::config_write_lock();
    let path = plugins_native_config_path(config_dir);
    migrate_legacy_file(&path);
    read_switch_state_locked(&path, key)
}

/// 锁内共享读核（enum / 字符串键两轨单一真相源）：文件缺席 / 解析失败 /
/// 键缺席 → None；显式键 → Some。解析失败 WARN（损坏可见性家族纪律）。
fn read_switch_state_locked(path: &Path, key: &str) -> Option<bool> {
    let Ok(content) = nemesis_utils::fsutil::read_config_string(path) else {
        return None;
    };
    // 形状闸前置（`ensure_object`，BUG-20261125-008）：SwitchFile 全字段
    // default 无 flatten，`[]` 曾走 serde visit_seq 零元素臂 = 静默「全空」
    // 零诊断——fail-open 方向下即**已停用插件静默复活**，可见性必须有。
    let parsed = serde_json::from_str::<serde_json::Value>(&content)
        .map_err(|e| e.to_string())
        .and_then(|v| {
            nemesis_utils::json_shape::ensure_object(&v, "config.plugin.native.json")
                .map(|_| v)
                .map_err(|e| e.to_string())
        })
        .and_then(|v| serde_json::from_value::<SwitchFile>(v).map_err(|e| e.to_string()));
    let file = match parsed {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "[NativePlugin] 开关文件解析失败/形状非法，按全启用处理"
            );
            return None;
        }
    };
    file.plugins.get(key).map(|e| e.enabled)
}

/// 读开关。文件/键缺席 = 启用（向后兼容缺省）；非法 JSON = 启用 + 保守
/// 放行（开关文件损坏不应肢解产品功能——损坏本身由写入方负责，读侧诚实
/// 放行并让日志可见性留给调用方）。首次调用完成旧文件名惰性迁移。
///
/// 本函数**非纯读**（首读可能触发迁移 rename 落盘），
/// 全程罩 `config_write_lock`——不入「读路径不入锁」豁免（与 plugin_wasm
/// `load_switches` 同款纪律；本函数在 gateway 是热路径：wasm 运行期总闸
/// 每 guest 命令/面板帧经 `runtime_enabled` 到此，迁移窗口内与 Dashboard
/// `set_enabled` 并发时零锁 rename 会覆盖刚落盘的开关文件）。
pub fn load_enabled(config_dir: &Path, id: NativePluginId) -> bool {
    load_enabled_opt(config_dir, id.id()).unwrap_or(true)
}

/// 写开关（读-改-写整文件；文件不存在 = 只写目标键。保留其他插件条目）。
/// 原子落盘（`write_file_atomic`，直写撕裂会让下次 RMW
/// 以空底重建、静默抹掉全部兄弟插件条目）；罩 config 家族写串行锁
/// （与 config 写臂族互斥，同 approval_rules 惯例）。
pub fn set_enabled(config_dir: &Path, id: NativePluginId, enabled: bool) -> Result<(), String> {
    set_enabled_key(config_dir, id.id(), enabled)
}

/// 字符串键写开关（P0.7 纯轨：任意 `plugin_<name>` 键；enum 轨经
/// [`set_enabled`] 委托同一实现——单一真相源）。锁/形状闸/原子落盘纪律
/// 与 enum 形态全同。
pub fn set_enabled_key(config_dir: &Path, key: &str, enabled: bool) -> Result<(), String> {
    let _serial = crate::config_write_lock();
    let path = plugins_native_config_path(config_dir);
    migrate_legacy_file(&path);
    // 形状闸（BUG-20261125-008）：`[]` 文档曾从 serde visit_seq 零元素臂
    // 溜过 = from_str 成功 → 静默空底重建**零诊断**（其余插件开关被抹掉）。
    // `filter(|v| v.is_object())` 把违形 Value 打回 None——落入下方既有
    // 「在场但不可读/解析失败」WARN 重建臂，与坏 JSON 同一出口。
    let mut file = match nemesis_utils::fsutil::read_config_string(&path)
        .ok()
        .and_then(|c| serde_json::from_str::<serde_json::Value>(&c).ok())
        .filter(|v| v.is_object())
        .and_then(|v| serde_json::from_value::<SwitchFile>(v).ok())
    {
        Some(f) => f,
        None => {
            // 文件缺席 = 首次保存，空底是正常路径不 WARN；**在场但不可读/
            // 解析失败** = 空底重建必须 WARN 留痕——「损坏 = WARN + 空底
            // 重建」家族纪律（proxy_file / proxy_keys_file 的 read_for_write、
            // plugin_wasm 的 read_switch_file 同款）：静默重建会把其余插件的
            // 持久开关永久抹掉（本文件缺省=启用，此前刻意停用的插件静默
            // 复活），读侧 fail-open 是瞬态（用户可手工修复），这里的重建
            // 是终态——至少让日志可见。
            if path.exists() {
                tracing::warn!(
                    path = %path.display(),
                    "[NativePlugin] 开关文件在场但不可读/解析失败，保存时以空底重建（其余插件条目无法保留，将回落缺省启用）"
                );
            }
            SwitchFile::default()
        }
    };
    file.plugins
        .insert(key.to_string(), SwitchEntry { enabled });
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败：{e}"))?;
    }
    let json = serde_json::to_string_pretty(&file).map_err(|e| format!("序列化失败：{e}"))?;
    nemesis_utils::write_file_atomic(&path.to_string_lossy(), (json + "\n").as_bytes(), 0o600)
}

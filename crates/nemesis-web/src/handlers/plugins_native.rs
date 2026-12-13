//! 原生插件 UI 直调数据面 WSAPI（P0.7 基建通用化；恒注册，无 feature 闸
//! ——通用面）——`plugins.native.{call,status,trust}` 三命令。
//!
//! **零业务逻辑**（plugins_ui providers 同款注入反转）：信任阶梯/作用域
//! 预筛/审计/审批卡全部住在 nemesisbot 侧桥（本 crate 依赖方向够不到），
//! 经静态槽 [`NATIVE_CALL`] / [`NATIVE_TRUST`] / [`NATIVE_STATUS`] 注入。
//! 本模块只做两件事：
//!
//! - **会话作用域闸**（ws_router 已整体拒 WorkflowChat，这里只分
//!   Dashboard / PluginUi 两态）：
//!   - `call`/`status`：Dashboard 会话可调任意插件；PluginUi 作用域会话
//!     只可**绑定插件自身**（跨插件 = permission_denied）；
//!   - `trust`：**Dashboard 专用**——PluginUi 作用域会话给自己插件点信任
//!     是越权方向（自信任），模块内直接拒（与 plugins.ui list/ticket 同款
//!     边界）。
//! - **槽空诚实报错**：非 gateway 装配形态 / 桥未注入，Err 文本透传。
//!
//! 信任位 [`ui_trusted`] 是**内存态**（跨启动不持久）：信任决策每次启动
//! 重新做（签名 Valid 的插件无需信任位——静默信自声明）。

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::ws_router::{ModuleHandler, RequestContext};

// ---------------------------------------------------------------------------
// 注入槽（gateway 装配点注入；nemesisbot 侧桥消费）
// ---------------------------------------------------------------------------

/// 直调请求载荷（桥接层消费；caller 进审计 attrib）。
#[derive(Debug, Clone)]
pub struct NativeUiCall {
    /// 插件身份（装载器名册键）。
    pub plugin: String,
    /// 工具**裸名**（`np_tools_list` 声明形态；全名 `{prefix}_{tool}` 由
    /// 桥按插件前缀解析——web 层不感知前缀）。
    pub tool: String,
    /// 工具入参（原样透传给 dispatch）。
    pub args: Option<serde_json::Value>,
    /// 调用来源：`dashboard` | `plugin-ui`（审计链 attrib 消费）。
    pub caller: &'static str,
}

/// 直调闭包：Ok = 工具结果 JSON（桥解析 dispatch 返回的信封）；Err =
/// 诚实失败原因（插件未装载 / 工具不存在 / ladder 拒绝 / 工具报错）。
pub type NativeCallFn = Arc<
    dyn Fn(NativeUiCall) -> Pin<Box<dyn Future<Output = Result<serde_json::Value, String>> + Send>>
        + Send
        + Sync,
>;

/// 信任闭包：Ok = 信任决策结果 payload（`{plugin, trusted, reason}` 形态，
/// 含审批被拒——定义内结局不 Err）；Err = 基建失败（审批面缺席等）。
pub type NativeTrustFn = Arc<
    dyn Fn(String, bool) -> Pin<Box<dyn Future<Output = Result<serde_json::Value, String>> + Send>>
        + Send
        + Sync,
>;

/// 状态闭包（P0.7 Batch 3 通用化）：Ok = 装载态 payload（name/prefix/
/// abi_version/path/tools + np_status 透传投影——handler 补 `loaded:true`）；
/// Err = 未装载精确原因（页面空态横幅 hint，gateway 侧产原因）。
/// 取代 P0.5 时代的插件专属状态探针（同款注入反转，参数化了插件名）。
pub type NativeStatusFn = Arc<
    dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<serde_json::Value, String>> + Send>>
        + Send
        + Sync,
>;

static NATIVE_CALL: parking_lot::RwLock<Option<NativeCallFn>> = parking_lot::RwLock::new(None);
static NATIVE_TRUST: parking_lot::RwLock<Option<NativeTrustFn>> = parking_lot::RwLock::new(None);
static NATIVE_STATUS: parking_lot::RwLock<Option<NativeStatusFn>> = parking_lot::RwLock::new(None);

/// 注入直调数据面（gateway 装配点，恒注入——与 feature 无关）。
pub fn set_native_call(f: NativeCallFn) {
    *NATIVE_CALL.write() = Some(f);
}

/// 注入信任管理面（gateway 装配点；security feature 构建内注入——
/// 审批卡/审计链依赖 security 装配）。
pub fn set_native_trust(f: NativeTrustFn) {
    *NATIVE_TRUST.write() = Some(f);
}

/// 注入状态面（gateway 装配点，恒注入——与 feature 无关；读注册表 +
/// np_status，FFI 纪律在闭包侧）。
pub fn set_native_status(f: NativeStatusFn) {
    *NATIVE_STATUS.write() = Some(f);
}

// ---------------------------------------------------------------------------
// 运行期信任位（内存态）
// ---------------------------------------------------------------------------

static UI_TRUSTED: parking_lot::RwLock<BTreeSet<String>> =
    parking_lot::RwLock::new(BTreeSet::new());

/// 插件当前是否被用户本启动内显式信任（签名异常/Dormant 插件的自声明
/// 静默采信开关；签名 Valid 的插件不消费此位——恒静默信）。
pub fn ui_trusted(plugin: &str) -> bool {
    UI_TRUSTED.read().contains(plugin)
}

/// 写信任位（桥的信任闭包在审批通过/撤销后调用；测试复位同用）。
pub fn set_ui_trusted(plugin: &str, trusted: bool) {
    let mut set = UI_TRUSTED.write();
    if trusted {
        set.insert(plugin.to_string());
    } else {
        set.remove(plugin);
    }
}

#[cfg(test)]
pub(crate) fn reset_ui_trusted_for_test() {
    UI_TRUSTED.write().clear();
}

/// 槽复位（测试卫生：槽是进程级单例，触槽用例先清再注入）。
#[cfg(test)]
pub(crate) fn reset_slots_for_test() {
    *NATIVE_CALL.write() = None;
    *NATIVE_TRUST.write() = None;
    *NATIVE_STATUS.write() = None;
}

/// 槽空兜底文案（非 gateway 装配形态）。
const UNINJECTED_CALL_HINT: &str = "直调数据面未注入（非 gateway 装配形态或桥未装配）";
const UNINJECTED_TRUST_HINT: &str = "信任管理未注入（非 gateway 装配形态或 security 未编译）";
const UNINJECTED_STATUS_HINT: &str = "状态面未注入（非 gateway 装配形态）";

// ---------------------------------------------------------------------------
// WSAPI 模块
// ---------------------------------------------------------------------------

/// `plugins.native.*` WSAPI 模块。
pub struct PluginsNativeHandler;

#[async_trait::async_trait]
impl ModuleHandler for PluginsNativeHandler {
    fn module_name(&self) -> &str {
        "plugins.native"
    }

    fn commands(&self) -> &'static [&'static str] {
        &["call", "status", "trust"]
    }

    async fn handle_cmd(
        &self,
        cmd: &str,
        data: Option<serde_json::Value>,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        match cmd {
            "call" => {
                let plugin =
                    string_field(&data, "plugin").ok_or_else(|| "missing plugin".to_string())?;
                let tool = string_field(&data, "tool").ok_or_else(|| "missing tool".to_string())?;
                // 作用域会话只可调绑定插件自身（跨插件越权 fail-closed）。
                if let crate::session::AuthMethod::PluginUi { plugin: bound } = &ctx.auth_method
                    && plugin != *bound
                {
                    return Err(format!(
                        "permission_denied: plugin-ui scoped session can only call its own plugin's tools (bound: {bound})"
                    ));
                }
                let dispatch = { NATIVE_CALL.read().clone() };
                let Some(dispatch) = dispatch else {
                    return Err(UNINJECTED_CALL_HINT.to_string());
                };
                let caller = match ctx.auth_method {
                    crate::session::AuthMethod::PluginUi { .. } => "plugin-ui",
                    _ => "dashboard",
                };
                let args = data.as_ref().and_then(|d| d.get("args")).cloned();
                let result = dispatch(NativeUiCall {
                    plugin,
                    tool,
                    args,
                    caller,
                })
                .await?;
                Ok(Some(result))
            }
            "status" => {
                let plugin =
                    string_field(&data, "plugin").ok_or_else(|| "missing plugin".to_string())?;
                // 作用域会话只可查绑定插件自身（与 call 同边界——跨插件
                // 快照也是越权出站面；在槽检查之前拒，不给出站面）。
                if let crate::session::AuthMethod::PluginUi { plugin: bound } = &ctx.auth_method
                    && plugin != *bound
                {
                    return Err(format!(
                        "permission_denied: plugin-ui scoped session can only query its own plugin's status (bound: {bound})"
                    ));
                }
                // 块作用域内克隆 Arc 即丢 guard——guard 跨 await = future 非
                // Send（plugins_ui providers 同款纪律）。
                let probe = { NATIVE_STATUS.read().clone() };
                // 三态语义（通用插件页空态横幅数据源；P0.5 时代插件专属
                // 探针同形）：槽空 = loaded:false + 未注入 hint；Err =
                // 未装载精确原因透传为 hint；Ok = 快照透传 + loaded:true
                // （不覆盖插件自报）。
                return match probe {
                    None => Ok(Some(serde_json::json!({
                        "loaded": false,
                        "hint": UNINJECTED_STATUS_HINT,
                    }))),
                    Some(probe) => match probe(plugin).await {
                        Ok(mut v) => {
                            v["loaded"] = serde_json::json!(true);
                            Ok(Some(v))
                        }
                        Err(reason) => Ok(Some(serde_json::json!({
                            "loaded": false,
                            "hint": reason,
                        }))),
                    },
                };
            }
            "trust" => {
                // Dashboard 专用：作用域会话给自身点信任 = 自信任越权。
                if !matches!(ctx.auth_method, crate::session::AuthMethod::Dashboard) {
                    return Err(
                        "permission_denied: plugin-ui scoped sessions cannot change plugin trust (self-trust is forbidden)"
                            .to_string(),
                    );
                }
                let plugin =
                    string_field(&data, "plugin").ok_or_else(|| "missing plugin".to_string())?;
                let trusted = data
                    .as_ref()
                    .and_then(|d| d.get("trusted"))
                    .and_then(|v| v.as_bool())
                    .ok_or_else(|| "missing trusted (bool)".to_string())?;
                let trust = { NATIVE_TRUST.read().clone() };
                let Some(trust) = trust else {
                    return Err(UNINJECTED_TRUST_HINT.to_string());
                };
                let result = trust(plugin, trusted).await?;
                Ok(Some(result))
            }
            other => Err(format!("unknown command: plugins.native.{other}")),
        }
    }
}

/// data 内字符串字段提取（缺/非串 = None）。
fn string_field(data: &Option<serde_json::Value>, key: &str) -> Option<String> {
    data.as_ref()
        .and_then(|d| d.get(key))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests;

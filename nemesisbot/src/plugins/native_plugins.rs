//! 原生插件装载闸 + 签名策略（本地 C-ABI 插件 DLL 的统一裁决点）。
//!
//! 四个原生插件（plugin_ui / plugin_onnx / eval_monitor_dll / plugin_wasm）
//! 的装载点分散在 gateway 装配与 eval 会话各处；本模块给它们三个统一件：
//!
//! - **开关闸**：`<workspace>/config/config.plugin.native.json`（用户要求的
//!   独立长期记忆配置；读写真相源在 nemesis-config `plugins_native`，旧名
//!   `plugins_native.json` 首读惰性迁移）。关 =
//!   对应子系统诚实跳过 + 日志注记（eval 即时生效，其余重启生效）。
//! - **签名策略**：与 exe 启动自验**同一三态矩阵**（`verify_policy:
//!   resolve_mode` 单一权威定义；`security.signature_verify` off/warn/enforce
//!   + `verify-enforce-lock` 锁定版）——enforce（锁定版构建 / 显式配置）=
//!   库文件必须过 `verify_bytes` 九态管线 Valid 才许装载（fail-closed：读取
//!   失败同拒）；warn（缺省）= 放行 + 状态如实上报（开发构建四个自产 DLL
//!   均未签名，缺省强制会把开发态肢解）；off / 锚缺席 / verify 未编译 =
//!   休眠（放行不验）。锚缺席恒休眠——无锚即无验签能力，与 exe 自验的
//!   「无锚降级」同语义。
//! - **验签/装载同源**（整改 2026-10-22）：[`resolve_load_path`] 是
//!   路径解析统一定义，`GateOutcome::Allow` 携带获准装载的具体文件。
//!   消费义务两档：装载点另有查找规则的（wasm 宿主壳 loader 的 env 覆盖/
//!   开发路径候选、eval 监控 DLL 的开发形态仓库路径）**必须**按
//!   `Allow.path` 定点装载——enforce 态「验了 A 装 B」的解耦在此封死；
//!   与闸共用 [`find_plugin_library`] 单一查找的（plugin_ui 子窗/tray、
//!   plugin_onnx MemoryManager），闸验的对象与其自带查找恒同文件，
//!   gateway 三个装配点丢弃 `path` 与消费等价。
//! - **清单**：`status_list` / `scan_unrecognized` 供 Dashboard「本地插件
//!   库」页消费（目录全量列出 + 开关状态 + 签名状态 + 未知库列出不装载；
//!   P0.7 起 `pure_payload` 追加纯轨面——已装载条目从注册表缓存出 + 未装载
//!   纯文件文件名条目，纯轨候选从「未识别」清单扣除）。
//!   清单语义 = **exe 旁 plugins/ 目录身份**（部署目录视图），与闸的统一
//!   解析序列是两回事——env 覆盖/开发路径命中的装载对象不进清单。

use nemesis_config::plugins_native::{NativePluginId, load_enabled, load_enabled_opt};
use nemesis_plugin::validate_bare_name;
use nemesis_utils::{find_plugin_library, find_plugin_library_in};
use std::path::{Path, PathBuf};

/// 装载闸签名裁定（P0.7 UI 信任阶梯的装载期锚点；`Allow` 携带——
/// 拒绝态无需，没装载就没有信任问题）。UI 直调数据面按它 + 运行期
/// 用户信任位裁决「自声明可否静默采信」：只有 `Valid` 静默信。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateSignature {
    /// 编译期根锚下验签 Valid——第一方产物，自声明可静默信任。
    Valid,
    /// warn 态验签异常仍放行（人读明细）——声明不默认信任。
    Abnormal(String),
    /// 无密码学背书（verify off / 锚缺席 / verify feature 未编译）。
    Dormant,
}

/// 装载闸裁决。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateOutcome {
    /// 装载（开关开 + 签名策略放行、warn 或休眠）。携带获准装载的**具体
    /// 文件**（enforce 态验签的就是它；查找规则与此处不同的
    /// 装载点——wasm 宿主壳/eval 监控 DLL——必须按它定点装载，与
    /// [`find_plugin_library`] 同源的装载点丢弃与消费等价，见模块文档）
    /// 与签名裁定（[`GateSignature`]——P0.7 UI 直调信任阶梯消费）；
    /// `None` = 库文件缺席（缺席不在此定性——装载点自己的「未找到」
    /// 日志/降级路径负责）。
    Allow {
        path: Option<PathBuf>,
        signature: GateSignature,
    },
    /// 用户开关关（诚实跳过，日志注记）。
    DisabledBySwitch,
    /// 签名策略拦截（enforce 态下非 Valid / 读取失败 fail-closed）。
    BlockedBySignature(String),
    /// 纯轨缺省不装载（键缺席 = 无用户意志，签名锚定缺省裁决为不启用）。
    /// 「缺省不装」是纪律不是故障——诚实 info 留痕，不 warn 不 error。
    DefaultOff,
}

/// 签名闸三态（exe 自验矩阵的原生插件投影）。
#[cfg(feature = "verify")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignatureGateMode {
    /// 放行 + 状态可见（缺省；非 Valid 不拦）。
    Warn,
    /// 非 Valid / 读取失败一律拒载（锁定版 / 显式 enforce）。
    Enforce,
    /// 放行不验（off / 锚缺席）。
    Dormant,
}

/// 三态裁决（锚缺席恒休眠；其余按 security.signature_verify 配置走
/// `verify_policy::resolve_mode`——锁定版在 resolve_mode 内强制 Enforce）。
#[cfg(feature = "verify")]
fn signature_gate_mode(config_dir: &Path) -> SignatureGateMode {
    use crate::security::verify_policy::VerifyMode;
    if crate::security::verify_policy::ROOT_ANCHOR.is_none() {
        return SignatureGateMode::Dormant;
    }
    let value = nemesis_utils::fsutil::read_config_string(config_dir.join("config.security.json"))
        .ok()
        .and_then(|raw| {
            crate::security::verify_policy::parse_signature_verify_value(&raw)
                .ok()
                .flatten()
        });
    let mode = match crate::security::verify_policy::resolve_mode(value.as_deref()) {
        Ok(r) => r.mode,
        // 非法字符串值在启动自验处 loud 拒绝（exit 86）；能走到这里的其他
        // 装配点保守按缺省 warn，不因重复读盘放大失败面。
        Err(_) => VerifyMode::Warn,
    };
    match mode {
        VerifyMode::Enforce => SignatureGateMode::Enforce,
        VerifyMode::Warn => SignatureGateMode::Warn,
        VerifyMode::Off => SignatureGateMode::Dormant,
    }
}

/// 统一路径解析：闸的验签对象与装载点的实际装载对象都
/// 消费这里——旧闸只查 exe 旁 `plugins/`，而 wasm 宿主壳装载器
/// 另有 env 覆盖/exe 同目录/开发路径候选，enforce 态「验了 A 装 B」。
///
/// - `PluginWasm` → 宿主壳装载器候选扫描（`resolve_host_dll_path`，env
///   权威覆盖语义同源；plugins-wasm 未编译时回落 `plugins/`——该形态下
///   子系统根本不装配，解析只服务清单显示）。
/// - `PluginRoaming` → [`PluginLibSpec::ROAMING`] 查找链（`plugins/` 优先
///   → exe 同目录回落）——roaming 装载器（`roaming_plugin_loader`）的
///   dlopen 就走这条链，无连字符变体层；与 `find_plugin_library` 语义
///   不同，必须特判保持「清单/验签对象 = 实际装载对象」同文件。
/// - `PluginResources` → [`PluginLibSpec::RESOURCES`] 查找链——同 roaming
///   理由：resources 装载器（`resources_plugin_loader`）的 dlopen 走这条
///   链，特判保同文件。
/// - 其余（plugin_ui / plugin_onnx / eval_monitor_dll 部署形态）→ exe 旁
///   `plugins/`。eval_monitor 的开发形态仓库路径由 eval.rs 自行解析后走
///   [`gate_load_path`]（查找规则留在消费点，闸不掺业务搜索）。
pub fn resolve_load_path(id: NativePluginId) -> Option<PathBuf> {
    match id {
        NativePluginId::PluginWasm => {
            #[cfg(feature = "plugins-wasm")]
            if let Some(p) = nemesis_plugins_wasm::resolve_host_dll_path() {
                return Some(p);
            }
            find_plugin_library(id.id())
        }
        NativePluginId::PluginRoaming => {
            crate::plugins::plugin_lib::PluginLibSpec::ROAMING.find_path()
        }
        NativePluginId::PluginResources => {
            crate::plugins::plugin_lib::PluginLibSpec::RESOURCES.find_path()
        }
        _ => find_plugin_library(id.id()),
    }
}

/// 装载闸（四个装载点的唯一裁决入口）——解析与裁决同源：enforce 验的
/// 就是 [`resolve_load_path`] 给出的文件，`Allow` 原样带回该路径。
///
/// DLL 缺席不在此定性——装载点自己的「未找到」日志/降级路径负责（闸只管
/// 「找到了装不装」）；开关关的日志由调用点出（它知道自己在关哪个子系统）。
pub fn gate_load(config_dir: &Path, id: NativePluginId) -> GateOutcome {
    gate_load_path(config_dir, id, resolve_load_path(id).as_deref())
}

/// 路径感知装载闸（自带查找规则的装载点 / 测试夹具形态——先解析出具体
/// 文件再入闸，enforce 验的就是这个文件）。
pub fn gate_load_path(config_dir: &Path, id: NativePluginId, path: Option<&Path>) -> GateOutcome {
    if !load_enabled(config_dir, id) {
        return GateOutcome::DisabledBySwitch;
    }
    signature_matrix(config_dir, id.id(), path)
}

/// 三态签名矩阵（混合轨开关后段 / 纯轨显式启用臂共用——单一真相源）：
/// enforce 态验签对象 = `path` 本身（「验了 A 装 B」在此封死）；`None`
/// = 库文件缺席，缺席定性归装载点。
fn signature_matrix(config_dir: &Path, label: &str, path: Option<&Path>) -> GateOutcome {
    // 两参数只在 verify 门内消费（gate mode 读表 + 裁定文案）——verify-off
    // 裁剪态按门豁免，保持签名统一。
    #[cfg(not(feature = "verify"))]
    let _ = (config_dir, label);
    #[cfg(feature = "verify")]
    {
        use nemesis_verify::verify::VerifyOutcome as O;
        match signature_gate_mode(config_dir) {
            SignatureGateMode::Enforce => {
                if let Some(path) = path {
                    return match verify_file(
                        path,
                        crate::security::verify_policy::ROOT_ANCHOR.unwrap_or_default(),
                    ) {
                        Ok(O::Valid { .. }) => GateOutcome::Allow {
                            path: Some(path.to_path_buf()),
                            signature: GateSignature::Valid,
                        },
                        Ok(other) => {
                            let (state, detail) = outcome_label(&other);
                            tracing::warn!(
                                "[NativePlugin] {label} 签名策略拦截（{state}：{detail}；enforce 态 = 只装自方根签名库）"
                            );
                            GateOutcome::BlockedBySignature(format!("{state}: {detail}"))
                        }
                        Err(e) => {
                            tracing::warn!(
                                "[NativePlugin] {label} 签名验证读取失败，fail-closed 拒载（{e}）"
                            );
                            GateOutcome::BlockedBySignature(e)
                        }
                    };
                }
                // 缺席：无文件可验，缺席定性归装载点。
                return GateOutcome::Allow {
                    path: None,
                    signature: GateSignature::Dormant,
                };
            }
            SignatureGateMode::Warn => {
                // warn 态也验（裁定进装载快照——P0.7 UI 直调信任阶梯消费）；
                // 异常**放行**（warn 语义不变），裁定记 Abnormal。
                if let Some(path) = path {
                    let signature = match verify_file(
                        path,
                        crate::security::verify_policy::ROOT_ANCHOR.unwrap_or_default(),
                    ) {
                        Ok(O::Valid { .. }) => GateSignature::Valid,
                        Ok(other) => {
                            let (state, detail) = outcome_label(&other);
                            GateSignature::Abnormal(format!("{state}: {detail}"))
                        }
                        Err(e) => GateSignature::Abnormal(format!("验证读取失败: {e}")),
                    };
                    return GateOutcome::Allow {
                        path: Some(path.to_path_buf()),
                        signature,
                    };
                }
                return GateOutcome::Allow {
                    path: None,
                    signature: GateSignature::Dormant,
                };
            }
            SignatureGateMode::Dormant => {}
        }
    }
    GateOutcome::Allow {
        path: path.map(Path::to_path_buf),
        signature: GateSignature::Dormant,
    }
}

/// 纯轨装载闸（P0.7 基建通用化）：字符串键三态读 + **签名锚定缺省**。
///
/// - `Some(false)` → 用户停用（[`GateOutcome::DisabledBySwitch`]，同混合轨）；
/// - `Some(true)` → 用户显式启用——混合轨同款三态签名矩阵裁决；
/// - `None`（键缺席 / 文件缺席 / 开关文件解析失败 = 无用户意志）→
///   **签名锚定缺省**：只认编译期根锚下 `Valid`（自声明面静默信的前提
///   就是密码学背书）；其余九态 / 锚缺席 / verify 未编译（休眠态无结果）
///   → [`GateOutcome::DefaultOff`]——「缺省不装」是纪律不是故障，
///   不 warn 不 error。
pub fn gate_load_pure(config_dir: &Path, key: &str, path: Option<&Path>) -> GateOutcome {
    match load_enabled_opt(config_dir, key) {
        Some(false) => GateOutcome::DisabledBySwitch,
        Some(true) => signature_matrix(config_dir, key, path),
        None => {
            #[cfg(feature = "verify")]
            {
                use nemesis_verify::verify::VerifyOutcome as O;
                match (path, crate::security::verify_policy::ROOT_ANCHOR) {
                    (Some(path), Some(anchor)) => match verify_file(path, anchor) {
                        Ok(O::Valid { .. }) => GateOutcome::Allow {
                            path: Some(path.to_path_buf()),
                            signature: GateSignature::Valid,
                        },
                        _ => GateOutcome::DefaultOff,
                    },
                    _ => GateOutcome::DefaultOff,
                }
            }
            #[cfg(not(feature = "verify"))]
            GateOutcome::DefaultOff
        }
    }
}

/// 三态的字符串标签（Dashboard 签名状态 mode 字段同词表；纯轨面与测试
/// 观察窗共用——单一映射点）。
#[cfg(feature = "verify")]
pub(crate) fn signature_mode_label(config_dir: &Path) -> &'static str {
    match signature_gate_mode(config_dir) {
        SignatureGateMode::Enforce => "enforced",
        SignatureGateMode::Warn => "warn",
        SignatureGateMode::Dormant => "dormant",
    }
}

/// verify 未编译：验签执行体缺席，恒休眠标签。
#[cfg(not(feature = "verify"))]
pub(crate) fn signature_mode_label(_config_dir: &Path) -> &'static str {
    "dormant"
}

/// 三态的字符串观察窗（测试消费；委托生产映射——不再另立一份）。
#[cfg(feature = "verify")]
#[cfg(test)]
pub fn signature_gate_mode_for_test(config_dir: &Path) -> &'static str {
    signature_mode_label(config_dir)
}

/// 九态 → （短态名，人读明细）——对齐 verify_policy 的 OutcomeSummary 映射。
#[cfg(feature = "verify")]
fn outcome_label(outcome: &nemesis_verify::verify::VerifyOutcome) -> (&'static str, String) {
    use nemesis_verify::verify::VerifyOutcome as O;
    match outcome {
        O::Valid { signed_at, .. } => ("Valid", format!("signed_at={signed_at}")),
        O::NoSignature => ("NoSignature", "无主签名（开发构建 / 未签产物）".to_string()),
        O::Tampered(s) => ("Tampered", s.clone()),
        O::SignatureInvalid => ("SignatureInvalid", "签名自洽验签失败".to_string()),
        O::Untrusted => (
            "Untrusted",
            "信任链不在编译期锚下（外来构建 / 换根）".to_string(),
        ),
        O::Revoked { dim, reason, .. } => ("Revoked", format!("{dim:?} reason={reason}")),
        O::Expired(s) => ("Expired", s.clone()),
        O::UnsupportedVersion(s) => ("UnsupportedVersion", s.clone()),
        O::Malformed(s) => ("Malformed", s.clone()),
    }
}

/// 对单个库文件跑 v4 验签（编译期锚单锚集，同 verify_policy::verify_current_exe 口径）。
#[cfg(feature = "verify")]
fn verify_file(
    path: &Path,
    anchor_hex: &str,
) -> Result<nemesis_verify::verify::VerifyOutcome, String> {
    let anchor = nemesis_verify::hex_util::hex_decode_32(anchor_hex)
        .map_err(|e| format!("锚指纹解码失败: {e}"))?;
    let bytes = std::fs::read(path).map_err(|e| format!("读取 {} 失败: {e}", path.display()))?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Ok(nemesis_verify::verify::verify_bytes(&bytes, &[anchor], now))
}

/// Dashboard 清单条目（serde 直出）。
#[derive(serde::Serialize)]
pub struct NativePluginStatus {
    pub id: &'static str,
    /// 库文件是否在 exe 旁 plugins/ 找到。
    pub found: bool,
    pub path: Option<String>,
    /// 开关文件当前值（缺省 = true）。
    pub enabled: bool,
    /// 关→开是否即时生效（false = 需重启 gateway）。
    pub immediate_effect: bool,
    pub signature: SignatureStatus,
}

#[derive(serde::Serialize)]
pub struct SignatureStatus {
    /// `enforced`（enforce 态，非 Valid 装载被拦）/ `warn`（放行但状态可见，
    /// 缺省）/ `dormant`（off / 锚缺席 / verify 未编译）。
    pub mode: &'static str,
    /// 九态短态名；dormant / 文件缺席 / 读取失败时可能为 None。
    pub state: Option<String>,
    pub detail: String,
}

/// 本地插件库全量清单（目录身份 + 文件探测 + 开关 + 签名）。
pub fn status_list(config_dir: &Path, exe_dir: &Path) -> Vec<NativePluginStatus> {
    NativePluginId::ALL
        .iter()
        .map(|id| {
            let found = find_plugin_library_in(exe_dir, id.id());
            let signature = signature_status(config_dir, found.as_deref());
            NativePluginStatus {
                id: id.id(),
                found: found.is_some(),
                path: found.map(|p| p.display().to_string()),
                enabled: load_enabled(config_dir, *id),
                immediate_effect: id.immediate_effect(),
                signature,
            }
        })
        .collect()
}

/// 条目签名状态（verify 编译：三态全谱——dormant/warn/enforce）。
#[cfg(feature = "verify")]
fn signature_status(config_dir: &Path, path: Option<&Path>) -> SignatureStatus {
    match signature_gate_mode(config_dir) {
        SignatureGateMode::Dormant => SignatureStatus {
            mode: "dormant",
            state: None,
            detail: "签名策略关闭（security.signature_verify=off 或无信任锚）——所有库放行"
                .to_string(),
        },
        SignatureGateMode::Warn => {
            let Some(path) = path else {
                return SignatureStatus {
                    mode: "warn",
                    state: None,
                    detail: "库文件未找到".to_string(),
                };
            };
            verify_or_state(path, "warn")
        }
        SignatureGateMode::Enforce => {
            let Some(path) = path else {
                return SignatureStatus {
                    mode: "enforced",
                    state: None,
                    detail: "plugins/ 目录未找到该库文件（enforce 态下闸按统一解析 \
                             序列裁决；缺席的降级/报错由装载点负责）"
                        .to_string(),
                };
            };
            verify_or_state(path, "enforced")
        }
    }
}

/// 条目签名状态（verify 未编译：验签执行体缺席，恒休眠——诚实文案）。
#[cfg(not(feature = "verify"))]
fn signature_status(_config_dir: &Path, _path: Option<&Path>) -> SignatureStatus {
    SignatureStatus {
        mode: "dormant",
        state: None,
        detail: "verify 未编译，签名策略休眠（所有库放行）".to_string(),
    }
}

/// warn/enforce 共用的验签状态产出（mode 不同：warn 只报告不拦）。
#[cfg(feature = "verify")]
fn verify_or_state(path: &Path, mode: &'static str) -> SignatureStatus {
    let anchor_hex = crate::security::verify_policy::ROOT_ANCHOR.unwrap_or_default();
    match verify_file(path, anchor_hex) {
        Ok(outcome) => {
            let (state, detail) = outcome_label(&outcome);
            SignatureStatus {
                mode,
                state: Some(state.to_string()),
                detail,
            }
        }
        Err(e) => SignatureStatus {
            mode,
            state: None,
            detail: e,
        },
    }
}

#[derive(Debug, serde::Serialize)]
pub struct UnrecognizedLibrary {
    pub name: String,
    pub path: String,
}

/// 未知库扫描：exe 旁 plugins/ 下平台库扩展名、不在混合名册已知名（含
/// 连字符变体）内的文件——「只列出，不装载」。read_dir 结果显式排序
/// （NTFS/ext4 目录序是平台实现细节）。P0.7 起本扫描同时是纯轨候选源
/// （见 [`scan_pure_candidates`]）。
pub fn scan_unrecognized(exe_dir: &Path) -> Vec<UnrecognizedLibrary> {
    scan_unrecognized_in(exe_dir, cfg!(unix))
}

/// [`scan_unrecognized`] 的平台参数化形态（`unix` = 目标平台产物带 `lib`
/// 前缀；任意平台的单测据此钉两个分支）。
///
/// 名册比对走平台归一词干（[`nemesis_utils::plugin_library_stem`]）：Unix
/// 产物 `libplugin_onnx.so` 的已知名是 `plugin_onnx`——按原始词干比对则
/// Unix 上整个混合名册都被列为「未知库」。
pub(crate) fn scan_unrecognized_in(exe_dir: &Path, unix: bool) -> Vec<UnrecognizedLibrary> {
    let dir = exe_dir.join("plugins");
    let mut names: Vec<String> = Vec::new();
    for id in NativePluginId::ALL {
        names.push(id.id().to_ascii_lowercase());
        names.push(id.id().replace('_', "-").to_ascii_lowercase());
    }
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out: Vec<UnrecognizedLibrary> = entries
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_file())
        .filter(|e| {
            matches!(
                e.path().extension().and_then(|x| x.to_str()),
                Some("dll") | Some("so") | Some("dylib")
            )
        })
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let stem = nemesis_utils::plugin_library_stem_on(&name, unix).to_ascii_lowercase();
            !names.contains(&stem)
        })
        .map(|e| UnrecognizedLibrary {
            name: e.file_name().to_string_lossy().into_owned(),
            path: e.path().display().to_string(),
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// 纯轨候选扫描（P0.7 基建通用化）：exe 旁 `plugins/` 下、不在混合名册
/// （含连字符变体）内的库文件，文件名词干呈 `plugin_<name>` 形态且
/// `<name>` 过裸名词表（[a-z0-9_-]+ ≤64）——返回 `(路径, 裸名)`，排序
/// 稳定（复用 [`scan_unrecognized`] 的显式排序）。其余形态（eval_monitor
/// 前缀、全未知文件名）不进纯轨——留在 [`scan_unrecognized`] 的
/// 「只列不装」面。复用同一扫描 = 陌生 DLL 两面一致：`plugin_<name>`
/// 形态是纯轨候选（有装载通路），其余只列出。
///
/// 词干按平台归一（Windows `plugin_<name>.dll` / Unix
/// `libplugin_<name>.so`·`.dylib` 同认——与装载器的文件名一致性闸同一
/// 映射，见 `native_plugin_loader::pure_identity_stem`）。
pub fn scan_pure_candidates(exe_dir: &Path) -> Vec<(PathBuf, String)> {
    scan_pure_candidates_in(exe_dir, cfg!(unix))
}

/// [`scan_pure_candidates`] 的平台参数化形态（同
/// [`scan_unrecognized_in`]）。
pub(crate) fn scan_pure_candidates_in(exe_dir: &Path, unix: bool) -> Vec<(PathBuf, String)> {
    scan_unrecognized_in(exe_dir, unix)
        .into_iter()
        .filter_map(|u| {
            let stem = nemesis_utils::plugin_library_stem_on(&u.name, unix);
            let bare = stem.strip_prefix("plugin_")?;
            if validate_bare_name(bare).is_err() {
                return None;
            }
            Some((PathBuf::from(&u.path), bare.to_string()))
        })
        .collect()
}

/// 装载闸签名裁定 → Dashboard JSON（mode = 全局签名策略态投影，与混合轨
/// `SignatureStatus` 同词表；`valid` = 信任阶梯消费的裁定位——只有 Valid
/// 静默信自声明）。裁定是装载期缓存值（`GateSignature`），不重复验签。
fn gate_signature_json(config_dir: &Path, sig: &GateSignature) -> serde_json::Value {
    let mode = signature_mode_label(config_dir);
    match sig {
        GateSignature::Valid => serde_json::json!({
            "mode": mode,
            "state": "Valid",
            "detail": "编译期根锚下验签 Valid（自声明静默信任）",
            "valid": true,
        }),
        GateSignature::Abnormal(detail) => serde_json::json!({
            "mode": mode,
            "state": "Abnormal",
            "detail": detail,
            "valid": false,
        }),
        GateSignature::Dormant => serde_json::json!({
            "mode": mode,
            "state": null,
            "detail": "无密码学背书（verify 休眠）——自声明不默认信任",
            "valid": false,
        }),
    }
}

/// 纯轨面载荷（P0.7 基建通用化，Dashboard「本地插件库」纯轨节）：
///
/// - **loaded**：注册表中 `track == Pure` 的条目——条目从装载期缓存信息出
///   （前缀/工具裸名/路径/签名裁定 + 开关当前值），不重打任何插件 FFI；
/// - **unloaded**：`plugin_<name>` 形态候选中不在注册表者——**文件名
///   条目**（不执行代码不猜名：无前缀无工具面），开关三态直读开关文件
///   （`absent` = 无用户意志/缺省不装载，`off` = 显式停用，`on` = 待
///   重启装载或曾被拒载）。
pub fn pure_payload(config_dir: &Path, exe_dir: &Path) -> serde_json::Value {
    use crate::native_plugin_loader::{LoadTrack, list_loaded, loaded};
    let loaded_entries: Vec<serde_json::Value> = list_loaded()
        .iter()
        .filter(|e| e.track == LoadTrack::Pure)
        .map(|e| {
            serde_json::json!({
                "id": e.name,
                "prefix": e.prefix,
                "tools": e.tools.iter().map(|t| t.name.clone()).collect::<Vec<_>>(),
                "path": e.path.display().to_string(),
                "enabled": load_enabled_opt(config_dir, &e.name).unwrap_or(true),
                // 纯轨开关无热生效（原生插件无热卸载）——恒 false。
                "immediate_effect": false,
                "signature": gate_signature_json(config_dir, &e.signature),
            })
        })
        .collect();
    let unloaded: Vec<serde_json::Value> = scan_pure_candidates(exe_dir)
        .into_iter()
        .filter_map(|(path, bare)| {
            let key = format!("plugin_{bare}");
            if loaded(&key).is_some() {
                return None; // 已装载 → loaded 面（不重复列）
            }
            let switch_state = match load_enabled_opt(config_dir, &key) {
                Some(true) => "on",
                Some(false) => "off",
                None => "absent",
            };
            let filename = path.file_name()?.to_str()?.to_string();
            Some(serde_json::json!({
                "id": key,
                "filename": filename,
                "switch_state": switch_state,
            }))
        })
        .collect();
    serde_json::json!({ "loaded": loaded_entries, "unloaded": unloaded })
}

/// Dashboard「本地插件库」probe 注入槽的全量载荷（状态清单 + 未知库 +
/// 纯轨面）。gateway 装配期把本函数的闭包（捕获 config_dir / exe_dir）注入
/// nemesis-web plugins handler；handler 侧槽空 = 诚实降级（签名 dormant +
/// 未探测注记，见 handler）。
///
/// 纯轨候选从「未识别」清单中扣除：识别形态 ≠ 未识别——纯轨候选无论
/// 装载与否都有专属展示面（loaded/unloaded），双重列出会误导（「未识别」
/// 是陌生形态的只列不装面）。
pub fn native_payload_json(config_dir: &Path, exe_dir: &Path) -> serde_json::Value {
    let pure = pure_payload(config_dir, exe_dir);
    let pure_filenames: std::collections::BTreeSet<String> = scan_pure_candidates(exe_dir)
        .iter()
        .filter_map(|(p, _)| p.file_name().and_then(|f| f.to_str()).map(str::to_string))
        .collect();
    let unrecognized: Vec<UnrecognizedLibrary> = scan_unrecognized(exe_dir)
        .into_iter()
        .filter(|u| !pure_filenames.contains(&u.name))
        .collect();
    serde_json::json!({
        "status": status_list(config_dir, exe_dir),
        "unrecognized": unrecognized,
        "pure": pure,
    })
}

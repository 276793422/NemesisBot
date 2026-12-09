//! （2026-10-19 独占接管）：connector 运行态 sidecar——per-tool 例外表。
//!
//! 存放 `<workspace>/config/connector_state/<connector_id>.json`：
//! `{"blocked": [...], "exempt": [...], "enabled": true|null}`（工具名 =
//! 完整 mcp 工具名；`enabled` 是 -a（治理补全）扩进来的启停覆盖位：
//! Some = 用户意志（Dashboard/CLI 翻位恒写这里），None = 清单
//! `[connector] enabled` 键（作者安装缺省）生效——签名清单字节从此恒稳定）。
//!
//! **为什么外置而不进 connector.toml**：带分离签名的清单，其字节被签名
//! 覆盖——例外调整若写清单 = 每次微调都要重签，治理动作的摩擦大到没人
//! 用，等于没有例外。sidecar 与清单分离（wasm 插件实例配置），
//! 签名清单恒不可变，例外状态是活的运行态。-a（治理补全）落地后，
//! `set_enabled` 对签名条目的「翻位破坏验签」矛盾同样经 sidecar 松绑——
//! 启停不再触碰 connector.toml。
//!
//! 两档语义（方向相反，UI 必须分开呈现）：
//! - `exempt` **豁免** = 该工具恢复原生直调（供给闸放行）——用户显式放弃
//!   对这一个接口的监管，其余照管；
//! - `blocked` **封禁** = 连接器路也不提供镜像 op——该能力对 agent 完全
//!   消失（原生侧独占闸照隐）。
//! - `default`（两表皆无）= 镜像接管基线（receipt 恒写；档位按 server 自述
//!   annotations hints 四档定，——未声明 = medium/read 保守基线）。
//!
//! 删 connector 不清 sidecar（重装同名 id 自动恢复策略；孤儿文件无害，
//! 不做隐式清理——「删数据」是显式动作）。每调用现读磁盘：无缓存、无
//! 失效通知问题，与 `scan_connectors` 同哲学。

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// 单 connector 的运行态 sidecar（per-tool 例外表 + 启停覆盖位）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolPolicyState {
    #[serde(default)]
    pub blocked: Vec<String>,
    #[serde(default)]
    pub exempt: Vec<String>,
    /// 启停覆盖（a）：Some = 用户意志（覆盖清单 `[connector] enabled`），
    /// None = 清单缺省生效。存量 sidecar 无此键 = None，零迁移。
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// per-tool 策略三态（判定产物，消费方拿到的语义形态）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolPolicy {
    /// 镜像接管基线（无例外记录）。
    Default,
    /// 豁免：恢复原生直调（独占闸放行、镜像不提供）。
    Exempt,
    /// 封禁：原生照隐、镜像不提供——能力对 agent 消失。
    Blocked,
}

/// sidecar 目录：`<workspace>/config/connector_state/`。
pub fn state_dir(workspace: &Path) -> PathBuf {
    workspace.join("config").join("connector_state")
}

/// 单 connector 的 sidecar 路径。id 字符集由 [`super::manifest::validate_id`]
/// 钉死（`[a-z0-9_-]`）——路径安全（无分隔符/`..`/大小写歧义）。
pub fn state_path(workspace: &Path, connector_id: &str) -> Result<PathBuf, String> {
    super::manifest::validate_id(connector_id, "connector id")
        .map_err(|e| format!("sidecar 拒绝非法 id: {e}"))?;
    Ok(state_dir(workspace).join(format!("{connector_id}.json")))
}

/// 读 sidecar（缺文件/坏 JSON/坏条目 = 空表——**读路径永不报错**：例外
/// 状态缺失按 default 基线走，治理不因状态文件损坏而放宽或崩溃；坏文件
/// 在 set 路径写入时被整体覆盖）。坏 JSON 时 WARN 一声（文件存在但
/// parse 失败 = 意志丢失风险：`enabled=false` 的停用位会静默回落清单
/// 缺省，观测面必须可见——缺文件是常态不走这分支）。
pub fn load_tool_state(workspace: &Path, connector_id: &str) -> ToolPolicyState {
    let Ok(path) = state_path(workspace, connector_id) else {
        return ToolPolicyState::default();
    };
    // BUG-20261120-025 横向同族收口：走 read_config_string 剥前导 UTF-8 BOM
    // （记事本保存形态）——sidecar 是停用位/例外意志的持久化面，裸读的
    // BOM 前缀会让 parse 失败走下方空表降级臂 = 意志静默丢失（本函数注释
    // 点名的「意志丢失风险」被 BOM 直接触发，且降级臂只 WARN 一声）。
    match nemesis_utils::fsutil::read_config_string(&path) {
        Ok(text) => {
            // 形状闸前置（`ensure_object`，BUG-20261125-008）：
            // ToolPolicyState 全字段 default 无 flatten，`[]` 曾走 serde
            // visit_seq 零元素臂 = 静默 Default 零诊断（文件在场却无声丢失
            // 停用位/例外意志）；object 闸后违形进既有 WARN 降级臂。
            let parsed = serde_json::from_str::<serde_json::Value>(&text)
                .map_err(|e| e.to_string())
                .and_then(|v| {
                    nemesis_utils::json_shape::ensure_object(&v, "connector sidecar")
                        .map(|_| v)
                        .map_err(|e| e.to_string())
                })
                .and_then(|v| {
                    serde_json::from_value::<ToolPolicyState>(v).map_err(|e| e.to_string())
                });
            match parsed {
                Ok(state) => state,
                Err(e) => {
                    tracing::warn!(
                        "[Connector] sidecar `{}` 存在但解析失败/形状非法（按空表降级，停用位/例外状态回落基线）: {e}",
                        path.display()
                    );
                    ToolPolicyState::default()
                }
            }
        }
        Err(_) => ToolPolicyState::default(),
    }
}

/// 单工具的当下策略（exempt 优先于 blocked——同名双录是配置矛盾，豁免
/// 是更强的显式意志：用户亲手把这一个工具放回原生直调，封禁残留视为
/// 历史遗迹）。
pub fn tool_policy(state: &ToolPolicyState, tool: &str) -> ToolPolicy {
    if state.exempt.iter().any(|t| t == tool) {
        ToolPolicy::Exempt
    } else if state.blocked.iter().any(|t| t == tool) {
        ToolPolicy::Blocked
    } else {
        ToolPolicy::Default
    }
}

// BUG-20261130-079：sidecar 写点是函数内自组装的 load→mutate→write RMW，
// 此前零锁——gateway 进程内 WSAPI 请求经 `tokio::spawn(router.dispatch)`
// 全并发派发（websocket_handler.rs），`connectors.tool_policy` 与
// `connectors.set_enabled` 并发时后写者按陈旧快照整文件写回 = 前者的
// 封禁/启停意志静默丢失（治理面工具复活，零报错）。家族先例
// BUG-20261120-035（ledger）同根因同修法：文件是进程级单例真相源，锁
// 必须进程级单例——per-connector/per-instance 锁罩不住跨调用交错。
// 取锁纪律（与 ledger_write_lock 同款）：写臂首行取一次，guard 存活覆盖
// 整段 RMW（从 load 到 remove/write 落盘）；Mutex 非重入，勿嵌套；
// 读路径（load_tool_state）不入锁——rename 原子性保证读到完整旧值或
// 完整新值。跨进程（CLI connector 独立进程）仍是既有边界（R2364 全仓
// 统一定性），不在本锁射程。
static SIDECAR_WRITE_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// 取 sidecar 写串行锁。用法：写臂 RMW 体首行
/// `let _serial = sidecar_write_lock();`，guard 存活到落盘为止。见上方
/// 锁注释的取锁纪律（只在写臂取、勿嵌套）。
pub fn sidecar_write_lock() -> parking_lot::MutexGuard<'static, ()> {
    SIDECAR_WRITE_LOCK.lock()
}

/// 写单工具策略（`default` = 从两表移除；两表皆空时删除整个 sidecar 文件
/// ——不留空壳）。原子写（tmp+rename，与注册表/预算同纪律）。坏 JSON 的
/// 旧文件被整体覆盖（读路径已按空表降级，这里覆盖 = 修复）。
pub fn set_tool_policy(
    workspace: &Path,
    connector_id: &str,
    tool: &str,
    policy: ToolPolicy,
) -> Result<(), String> {
    let tool = tool.trim();
    if tool.is_empty() {
        return Err("工具名不能为空".to_string());
    }
    let path = state_path(workspace, connector_id)?;
    // BUG-20261130-079：锁罩 load→mutate→remove/write 全段（两个写臂共
    // 用一把进程级单例锁，跨函数交错被串行化）。
    let _serial = sidecar_write_lock();
    let mut state = load_tool_state(workspace, connector_id);
    state.blocked.retain(|t| t != tool);
    state.exempt.retain(|t| t != tool);
    match policy {
        ToolPolicy::Default => {}
        ToolPolicy::Exempt => state.exempt.push(tool.to_string()),
        ToolPolicy::Blocked => state.blocked.push(tool.to_string()),
    }
    if state.blocked.is_empty() && state.exempt.is_empty() && state.enabled.is_none() {
        // 全空（三字段）= 回到基线：删文件（存在才删；不存在幂等成功）。
        // enabled 有值时文件必须保留——启停位是活状态，不能被策略清理顺手抹掉。
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("sidecar 清理失败: {e}")),
        }
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("sidecar 目录创建失败: {e}"))?;
    }
    let text =
        serde_json::to_string_pretty(&state).map_err(|e| format!("sidecar 序列化失败: {e}"))?;
    nemesis_utils::write_file_atomic(&path.to_string_lossy(), text.as_bytes(), 0o600)
        .map_err(|e| format!("sidecar 写入失败: {e}"))
}

/// 撤销防重标记目录：`config/connector_state/_undone/`（与 `<id>.json`
/// sidecar 同层——目录 vs 文件不撞；连接器 id 字符集含 `_`，`_undone` 形态
/// 上可作 id 但 state_path 恒带 `.json` 后缀，永不指到这里）。
fn undone_dir(workspace: &Path) -> PathBuf {
    state_dir(workspace).join("_undone")
}

/// 凭条 id 进文件名前的防御式校验（凭条 id 形态 = `RCPT-{ms}-{seq}`，
/// 系统生成恒安全；测试/手工构造形态防御深度——拒路径分隔符与 `..`，
/// 不合法 = 标记不落/读为未标记，由调用方 WARN 观测）。
fn undone_marker_path(workspace: &Path, receipt_id: &str) -> Option<PathBuf> {
    if receipt_id.is_empty()
        || receipt_id.len() > 128
        || receipt_id == "."
        || receipt_id == ".."
        || !receipt_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return None;
    }
    Some(undone_dir(workspace).join(format!("{receipt_id}.json")))
}

/// 撤销防重标记（边界补强）：域 C 反向 op **发起执行后**落
/// 标记（无论 verdict 成败——反向 op 可能已在对端生效，与 unknown 凭条
/// 同保守语义），后续对同凭条的 undo 一律拒绝——重复执行反向 op 会叠加
/// 外部副作用（双退款形态）。写失败 WARN + 继续（与凭条同纪律：观测
/// 可见、不阻塞主流程）。诚实边界：标记非事务——反向 op 执行后、标记
/// 落盘前进程崩溃 = 漏标记（窗口注记级，接受）。
pub fn mark_undone(workspace: &Path, receipt_id: &str, undo_receipt_id: Option<&str>) {
    let Some(path) = undone_marker_path(workspace, receipt_id) else {
        tracing::warn!("[Connector] 撤销防重标记落盘跳过（凭条 id 形态异常）: {receipt_id}");
        return;
    };
    let body = serde_json::json!({
        "receipt_id": receipt_id,
        "undo_receipt_id": undo_receipt_id,
        "marked_at_ms": chrono::Utc::now().timestamp_millis(),
    });
    if let Some(parent) = path.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        tracing::warn!("[Connector] 撤销防重标记目录创建失败: {e}");
        return;
    }
    if let Err(e) = nemesis_utils::write_file_atomic(
        &path.to_string_lossy(),
        body.to_string().as_bytes(),
        0o600,
    ) {
        tracing::warn!("[Connector] 撤销防重标记写入失败: {e}");
    }
}

/// 撤销防重查询：标记在场 = 该凭条已发起过撤销。读失败/形态异常按
/// 未标记（与 sidecar 读路径永不报错同纪律——放行的代价由 is_undone
/// 的调用方文案提示「读不到标记 ≠ 未撤销」的保守边界）。
pub fn is_undone(workspace: &Path, receipt_id: &str) -> bool {
    undone_marker_path(workspace, receipt_id).is_some_and(|p| p.is_file())
}

// BUG-20261207-019：撤销在飞互斥（进程级）——is_undone 标记在反向 op
// 派发后才落，check-then-act 间隙横跨完整外部派发时长（秒级 HTTP），
// 并发双 undo（WSAPI 经 tokio::spawn 全并发派发，Dashboard 双击即可触发）
// 双双过闸 = 双反向 op（双退款）。家族先例 BUG-20261120-035 /
// BUG-20261130-079 同根因同修法：进程级单例互斥；跨进程不在射程
// （R2364 全仓定性）。
static UNDO_INFLIGHT: parking_lot::Mutex<Vec<String>> = parking_lot::Mutex::new(Vec::new());

/// 撤销在飞 guard：Drop 自动释放占坑（提前返回 / panic 路径均覆盖）。
/// 只持 id 字符串，Send + Sync，可跨 await。
pub struct UndoInFlight {
    receipt_id: String,
}

impl Drop for UndoInFlight {
    fn drop(&mut self) {
        UNDO_INFLIGHT.lock().retain(|s| s != &self.receipt_id);
    }
}

/// 撤销在飞占坑：同凭条已在飞返回 None（调用方诚实拒绝），否则占坑并
/// 返回 guard（存活覆盖整个撤销执行段：派发 + verdict + mark_undone）。
/// 在飞集容量极小（= 并发 undo 数），Vec 线性扫描足够且 const 初始化。
pub fn try_begin_undo(receipt_id: &str) -> Option<UndoInFlight> {
    let mut set = UNDO_INFLIGHT.lock();
    if set.iter().any(|s| s == receipt_id) {
        return None;
    }
    set.push(receipt_id.to_string());
    Some(UndoInFlight {
        receipt_id: receipt_id.to_string(),
    })
}

/// effective enabled 单点合并（a）：sidecar 有值 = 用户意志胜；缺省
/// （None）= 清单 `[connector] enabled` 键（作者安装缺省）。合并落点在
/// [`crate::registry::scan_connectors`] / [`crate::registry::find_connector`]
/// 两处出口，全部消费面（list / find / invoke 闸 / 独占隐藏表）自动同源。
pub fn effective_enabled(state: &ToolPolicyState, manifest_enabled: bool) -> bool {
    state.enabled.unwrap_or(manifest_enabled)
}

/// 翻启停位（a）：恒写 sidecar，清单字节不动——签名条目可正常启停。
/// 没有「清除回清单缺省」的入口（两态开关；真要恢复作者缺省 = 删 sidecar
/// 文件或改清单，都是显式动作）。
pub fn set_enabled(workspace: &Path, connector_id: &str, enabled: bool) -> Result<(), String> {
    let path = state_path(workspace, connector_id)?;
    // BUG-20261130-079：与 set_tool_policy 共用进程级单例写锁（跨函数
    // RMW 交错串行化——并发 tool_policy + set_enabled 不再互相覆盖）。
    let _serial = sidecar_write_lock();
    let mut state = load_tool_state(workspace, connector_id);
    state.enabled = Some(enabled);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("sidecar 目录创建失败: {e}"))?;
    }
    let text =
        serde_json::to_string_pretty(&state).map_err(|e| format!("sidecar 序列化失败: {e}"))?;
    nemesis_utils::write_file_atomic(&path.to_string_lossy(), text.as_bytes(), 0o600)
        .map_err(|e| format!("sidecar 写入失败: {e}"))
}

#[cfg(test)]
mod tests;

//! Cluster handler — runtime status, nodes, tasks, topology, snapshots, config.
//!
//! 8 new backend commands + pagination + config validation.
//! Placeholder data filled from cluster log reader.
//! SSE bridge is wired in gateway.rs via `set_cluster_log_hook`.

use super::cluster_persona_gen;
use crate::handlers::{require_home, require_workspace};
use crate::ws_router::{ModuleHandler, RequestContext};
use nemesis_cluster::cluster::Cluster;
use nemesis_cluster::cluster_log_reader;
use nemesis_cluster::roaming::roaming_key_path;
use nemesis_cluster::roaming::trust::TrustBook;
use nemesis_types::cluster::{NodeRole, TaskStatus};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub struct ClusterHandler {
    _priv: (),
}

impl Default for ClusterHandler {
    fn default() -> Self {
        Self::new()
    }
}

impl ClusterHandler {
    pub fn new() -> Self {
        Self { _priv: () }
    }

    async fn diagnostics_run(
        &self,
        data: &serde_json::Value,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let cluster = require_cluster(ctx)?;
        let node_id = data["node_id"].as_str().ok_or("missing node_id")?;
        let action = data["action"].as_str().ok_or("missing action")?;

        // RPC client 可用性检查**先于**预热（配置面错误优先报——client 都
        // 没有时预热探针必然双双空转，报「预热失败」会误导排障方向）。
        let rpc_client = cluster.rpc_client_arc().ok_or("RPC client not available")?;

        // 预热探针（诊断可用性，QUIC 隧道拓扑）：诊断与探针共用同一条
        // RpcClient 拨号路径（iroh 地址 → 漫游池过洞），但 call_with_timeout
        // 挂 require_online 门禁——registry 标 Offline 时直接拒绝、根本不拨号。
        // 诊断恰是「不确定对端状态」时用的工具，被「对端必须在线」挡住是
        // 循环依赖。probe_peer 走免门禁帧探针，成功即 mark_peer_healthy——
        // 门禁自然放行，顺带把 UI 离线态拉回真实。
        // 失败重试一次：冷漫游会话首拨常超预算（「冷会话首 ping 必超时
        // 二次绿」——首拨超时后连接已落池，二次秒绿），重试把二次绿变成
        // 对用户透明。两次仍败 = 诚实报错，且不翻 Online/Offline 状态
        // （预热是工具性探测；与 nodes.ping「用户主动探针失败即翻 Offline」
        // 的 UX 语义刻意区分）。
        if !cluster.probe_peer(node_id).await && !cluster.probe_peer(node_id).await {
            return Err(format!(
                "预热探针两次失败（对端不可达）：无法建立到 {node_id} 的诊断通道，请检查对端 gateway 与中继/网络状态"
            ));
        }

        let request = nemesis_cluster::rpc_types::RPCRequest {
            id: uuid::Uuid::new_v4().to_string(),
            action: nemesis_cluster::rpc_types::ActionType::Custom(action.to_string()),
            payload: serde_json::json!({}),
            source: cluster.node_id().to_string(),
            target: Some(node_id.to_string()),
        };

        let response = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            rpc_client.call_with_timeout(node_id, request, std::time::Duration::from_secs(10)),
        )
        .await
        .map_err(|_| "diagnostics timeout (10s)".to_string())?
        .map_err(|e| format!("RPC call failed: {}", e))?;

        if let Some(err) = response.error {
            return Err(err);
        }

        Ok(response.result)
    }
}

#[async_trait::async_trait]
impl ModuleHandler for ClusterHandler {
    fn module_name(&self) -> &str {
        "cluster"
    }

    fn commands(&self) -> &'static [&'static str] {
        &[
            "runtime.status",
            "runtime.start",
            "runtime.stop",
            "nodes.list",
            "nodes.ping",
            "nodes.remove",
            "nodes.cleanup_offline",
            "nodes.add",
            "pair",
            "nodes.refresh",
            "nodes.detail",
            // #56 处置联动恢复入口（W3 批二）：暂停注册表摘除 + 对称广播。
            "nodes.resume",
            "tasks.list",
            "tasks.cancel",
            "tasks.detail",
            "tasks.submit",
            "topology",
            "traces",
            "events.recent",
            "snapshots.list",
            "snapshots.cleanup",
            "status",
            "config.get",
            "config.save",
            "config.set_master_enabled",
            "node.update_identity",
            "identity.get_files",
            "identity.save_file",
            "persona_generate",
            "persona_apply",
            "peers",
            "firewall.check",
            "firewall.add_rules",
            "diagnostics.run",
            // iroh 跨网漫游（起 cluster-roaming feature 已删，恒编译——命令面
            // 恒注册，清单稳定，voice-capture 先例）
            "roaming.status",
            "roaming.enable",
            "roaming.disable",
            // 互信 allowlist 管理面（宿主 TrustBook 文件直操作，零插件依赖）
            "roaming.trust.list",
            "roaming.trust.add",
            "roaming.trust.revoke",
            "roaming.trust.unrevoke",
            // a mandate 公钥钉存管理面（同簿异段；验签消费在 -b）
            "roaming.mandate.list",
            "roaming.mandate.pin",
            "roaming.mandate.revoke",
            "roaming.mandate.unrevoke",
            // QUIC 自建中继管理面已迁 handlers/quic.rs（与集群
            // 解耦：quic.relay.* / quic.registry.members）
        ]
    }

    async fn handle_cmd(
        &self,
        cmd: &str,
        data: Option<serde_json::Value>,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        match cmd {
            // Runtime data commands — need Cluster instance
            "runtime.status" => self.runtime_status(ctx),
            "runtime.start" => self.runtime_start(ctx),
            "runtime.stop" => self.runtime_stop(ctx),
            "nodes.list" => self.nodes_list(ctx).await,
            "nodes.ping" => {
                let data = data.ok_or("missing data")?;
                let node_id = data["node_id"].as_str().ok_or("missing node_id")?;
                self.nodes_ping(node_id, ctx).await
            }
            "nodes.remove" => {
                let data = data.ok_or("missing data")?;
                let node_id = data["node_id"].as_str().ok_or("missing node_id")?;
                self.nodes_remove(node_id, ctx)
            }
            // BUG-20261118 批次 C：批量清理 Offline 节点记录（无 data 入参）。
            "nodes.cleanup_offline" => self.nodes_cleanup_offline(ctx),
            "nodes.add" => {
                let data = data.ok_or("missing data")?;
                self.nodes_add(&data, ctx)
            }
            // cluster.pair（发现②）：与 CLI `cluster pair` 同一后端
            // （nemesis_cluster::pair:pair_with_peer）——系统代写 + 回读断言。
            "pair" => {
                let data = data.ok_or("missing data")?;
                self.pair(&data, ctx).await
            }
            "nodes.refresh" => {
                let data = data.ok_or("missing data")?;
                self.nodes_refresh(&data, ctx).await
            }
            "nodes.detail" => {
                let data = data.ok_or("missing data")?;
                let node_id = data["node_id"].as_str().ok_or("missing node_id")?;
                self.nodes_detail(node_id, ctx)
            }
            // #56 处置联动恢复入口：node 收 peer 名或节点 id（canonical 归一）。
            "nodes.resume" => {
                let data = data.ok_or("missing data")?;
                let node = data["node"].as_str().ok_or("missing node")?;
                self.nodes_resume(node, ctx)
            }
            "tasks.list" => {
                let status_filter = data
                    .as_ref()
                    .and_then(|d| d["status_filter"].as_str().map(String::from));
                let offset = data
                    .as_ref()
                    .and_then(|d| d["offset"].as_u64())
                    .map(|v| v as usize);
                let limit = data
                    .as_ref()
                    .and_then(|d| d["limit"].as_u64())
                    .map(|v| v as usize);
                self.tasks_list(status_filter.as_deref(), offset, limit, ctx)
            }
            "tasks.cancel" => {
                let data = data.ok_or("missing data")?;
                let task_id = data["task_id"].as_str().ok_or("missing task_id")?;
                self.tasks_cancel(task_id, ctx)
            }
            "tasks.detail" => {
                let data = data.ok_or("missing data")?;
                let task_id = data["task_id"].as_str().ok_or("missing task_id")?;
                self.tasks_detail(task_id, ctx)
            }
            "tasks.submit" => {
                let data = data.ok_or("missing data")?;
                self.tasks_submit(&data, ctx).await
            }
            "topology" => self.topology(ctx),
            "traces" => self.traces(ctx),
            "events.recent" => self.events_recent(data.as_ref(), ctx),
            "snapshots.list" => self.snapshots_list(ctx).await,
            "snapshots.cleanup" => self.snapshots_cleanup(ctx).await,

            // Config file operations — workspace-based, no Cluster needed
            "status" => self.legacy_status(ctx),
            "config.get" => self.config_get(ctx),
            "config.save" => {
                let data = data.ok_or("missing data")?;
                self.config_save(ctx, &data)
            }
            "config.set_master_enabled" => {
                let data = data.ok_or("missing data")?;
                self.config_set_master_enabled(ctx, &data)
            }
            "node.update_identity" => {
                let data = data.ok_or("missing data")?;
                self.node_update_identity(&data, ctx)
            }
            "identity.get_files" => self.identity_get_files(ctx),
            "identity.save_file" => {
                let data = data.ok_or("missing data")?;
                self.identity_save_file(&data, ctx)
            }
            "persona_generate" => {
                // BUG-20261128-016：persona 生成 = 双次 LLM 调用（带工具环），
                // 急停期间冻结（EST-04 tasks.submit 同款纪律——gateway 内烧
                // token 的 lane 都要 estop 闸）。
                if ctx.state.estop.as_ref().is_some_and(|e| e.is_engaged()) {
                    return Err(
                        "⛔ 急停（estop）生效中，persona 生成已冻结：`estop --release` 释放后恢复"
                            .to_string(),
                    );
                }
                let data = data.ok_or("missing data")?;
                self.persona_generate(&data, ctx).await
            }
            "persona_apply" => {
                let data = data.ok_or("missing data")?;
                self.persona_apply(&data, ctx)
            }
            "peers" => self.peers(ctx),
            "firewall.check" => self.firewall_check(ctx).await,
            "firewall.add_rules" => {
                let data = data.ok_or("missing data")?;
                self.firewall_add_rules(&data, ctx).await
            }
            "diagnostics.run" => {
                let data = data.ok_or("missing data")?;
                self.diagnostics_run(&data, ctx).await
            }
            // iroh 跨网漫游开关面
            "roaming.status" => self.roaming_status(ctx).await,
            "roaming.enable" => self.roaming_enable(ctx).await,
            "roaming.disable" => self.roaming_disable(ctx).await,
            // 互信 allowlist 管理面（与 CLI roaming trust-add/revoke 同源）
            "roaming.trust.list" => self.roaming_trust_list(ctx).await,
            "roaming.trust.add" => {
                let data = data.ok_or("missing data")?;
                self.roaming_trust_mutate(&data, ctx, TrustOp::Add).await
            }
            "roaming.trust.revoke" => {
                let data = data.ok_or("missing data")?;
                self.roaming_trust_mutate(&data, ctx, TrustOp::Revoke).await
            }
            "roaming.trust.unrevoke" => {
                let data = data.ok_or("missing data")?;
                self.roaming_trust_mutate(&data, ctx, TrustOp::Unrevoke)
                    .await
            }
            // a mandate 公钥钉存管理面（与 CLI roaming mandate-* 同源）
            "roaming.mandate.list" => self.roaming_mandate_list(ctx).await,
            "roaming.mandate.pin" => {
                let data = data.ok_or("missing data")?;
                self.roaming_mandate_pin(&data, ctx).await
            }
            "roaming.mandate.revoke" => {
                let data = data.ok_or("missing data")?;
                self.roaming_mandate_revoke(&data, ctx).await
            }
            "roaming.mandate.unrevoke" => {
                let data = data.ok_or("missing data")?;
                self.roaming_mandate_unrevoke(&data, ctx).await
            }
            // QUIC 自建中继管理面已迁 handlers/quic.rs（与集群
            // 解耦：quic.relay.* / quic.registry.members；零 Cluster 类型依赖）
            _ => Err(format!("unknown command: cluster.{}", cmd)),
        }
    }
}

// Helpers

/// Get the Cluster instance from AppState, or return error if not injected.
fn require_cluster(ctx: &RequestContext) -> Result<Arc<Cluster>, String> {
    ctx.state
        .cluster
        .clone()
        .ok_or_else(|| "cluster not available".to_string())
}

/// Get the cluster log directory, or return error if not configured.
fn require_log_dir(ctx: &RequestContext) -> Result<String, String> {
    ctx.state
        .cluster_log_dir
        .clone()
        .ok_or_else(|| "cluster log directory not configured".to_string())
}

/// Format a duration as human-readable string (e.g. "2d 3h", "45m", "12s").
/// 前端展示词表（ClusterNodes/NodeCard 按 `role === 'manager'` 着色）——
/// 与配置词表（`NodeRole::as_role_str`，"coordinator"）有意不同。
fn role_display(role: NodeRole) -> &'static str {
    match role {
        NodeRole::Coordinator => "manager",
        NodeRole::Worker => "worker",
    }
}

/// 集群概览页 avg_duration 的均值计算（秒）。
///
/// 负时长样本 skip：`completed_at` 与 `created_at` 同源本机时钟记，但系统
/// 时钟回拨（NTP 阶跃校正 / 虚拟机挂起恢复 / w32time 大偏移修正）会让
/// done < created——负均值进 `Duration::from_secs_f64` 是 std 明确 panic
/// 行为，panic 在概览页渲染 handler 里 = 页面请求断连。样本级跳过与
/// `cluster/tasks.rs record_peer_task_stats` 的 `u64::try_from(ms).ok()`
/// 同语义（负样本不进统计）；无样本 / 全负 → None（调用方显示 "--"）。
fn avg_completed_duration_secs(tasks: &[&nemesis_types::cluster::Task]) -> Option<f64> {
    let durations: Vec<f64> = tasks
        .iter()
        .filter_map(|t| {
            let created = chrono::DateTime::parse_from_rfc3339(&t.created_at).ok()?;
            let completed_str = t.completed_at.as_ref()?;
            let done = chrono::DateTime::parse_from_rfc3339(completed_str).ok()?;
            let ms = (done - created).num_milliseconds();
            u64::try_from(ms).ok().map(|ms| ms as f64 / 1000.0)
        })
        .collect();
    if durations.is_empty() {
        None
    } else {
        Some(durations.iter().sum::<f64>() / durations.len() as f64)
    }
}

fn format_duration(d: std::time::Duration) -> String {
    let secs = d.as_secs();
    if secs == 0 {
        return "0s".to_string();
    }
    let days = secs / 86400;
    let hours = (secs % 86400) / 3600;
    let mins = (secs % 3600) / 60;
    let s = secs % 60;

    if days > 0 {
        format!("{}d {}h", days, hours)
    } else if hours > 0 {
        format!("{}h {}m", hours, mins)
    } else if mins > 0 {
        format!("{}m {}s", mins, s)
    } else {
        format!("{}s", s)
    }
}

fn cluster_config_path(workspace: &str) -> PathBuf {
    // 路径唯一依据 = nemesis-path（peers.toml 跨 crate 读写三方共用）。
    nemesis_path::resolve_cluster_config_path_in_workspace(Path::new(workspace))
}

// iroh 跨网漫游开关面（自由函数，cfg 双形态） ---

/// 漫游 config 键 RMW 单一入口：`roaming.enabled` 写 bool（咽喉锁 + 原子写，
/// 形态与 [`update_cluster_config_enabled`] 同源）。**段内 RMW 保留兄弟键**
///（解耦后段内兄弟键只剩无害遗留——QUIC 键真相源已迁
/// config.quic.json，首读迁移只拷贝不删除）。
fn update_cluster_config_roaming(workspace: &str, enabled: bool) -> Result<(), String> {
    let _cfg_serial = nemesis_config::config_write_lock();
    let path = cluster_config_path(workspace);
    let mut cfg: serde_json::Value = if path.exists() {
        let content = nemesis_utils::fsutil::read_config_string(&path)
            .map_err(|e| format!("failed to read cluster config: {}", e))?;
        // 横扫族 C 六轮（2026-11-06）：损坏静默当 `{}` 再回写 = 系统参数层
        // （port/rpc_port/token 等）整段覆盖丢失——诚实拒绝。
        serde_json::from_str(&content).map_err(|e| {
            format!(
                "cluster config parse failed (write refused, file intact): {}",
                e
            )
        })?
    } else {
        serde_json::json!({})
    };
    // BUG-20261201-126：顶层/段非对象（手改坏形状，JSON 解析合法所以绕过
    // 上方「损坏拒绝」闸）此前静默跳过 insert 后无条件原样写回并返回 Ok
    // ——写操作假成功：roaming.enable 报 enabled:true + requires_restart，
    // 用户重启后闸还是旧值，漫游静默失联且零线索（正是抹段事故注释要防的
    // 失效形态）。对象性 loud 拒（写拒绝、文件不动），镜像 BUG-20261123-038
    // 的「先验对象性 loud Err」范本；roaming 段非对象（`"roaming": "x"`）
    // 同臂——or_insert_with 只补缺失，不替换已存在的非对象值，同样会假成功。
    let obj = cfg.as_object_mut().ok_or_else(|| {
        "config.cluster.json 顶层不是对象（写拒绝，文件未动）：请修复手改坏形状后再操作".to_string()
    })?;
    let roaming = obj
        .entry("roaming".to_string())
        .or_insert_with(|| serde_json::json!({}));
    let ro = roaming.as_object_mut().ok_or_else(|| {
        "config.cluster.json 的 roaming 段不是对象（写拒绝，文件未动）".to_string()
    })?;
    ro.insert("enabled".to_string(), serde_json::json!(enabled));
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let json =
        serde_json::to_string_pretty(&cfg).map_err(|e| format!("failed to serialize: {}", e))?;
    nemesis_utils::write_file_atomic(&path.to_string_lossy(), json.as_bytes(), 0o600)
        .map_err(|e| format!("failed to write cluster config: {}", e))?;
    Ok(())
}

/// 集群本体闸链快照（roaming status 用，加法字段）。跨网叠加层的
/// 装配在 gateway 启动路径被三道闸前置（`gateway/cluster_init.rs`）：
/// config.json `cluster.enabled` × config.cluster.json 顶层 `enabled`（合成
/// `cluster_should_start`）+ RPC token 认证不可用（引用解析失败**或**为空，
/// 统一裁决；fail-closed 分支整个跳过 RPC/discovery
/// 装配）。只开叠加层开关（roaming.enabled）而集群
/// 本体闸未开时，**重启永远不生效**——payload 带闸链原值，前端据此区分
/// 「待重启」与「集群未启用」，否则徽标恒说「重启网关」误导用户无限重启
/// （用户）。QUIC 中继面（quic.relay.*）不消费此闸——
/// 与集群解耦后中继装配独立于集群闸链。
fn cluster_gate_payload(
    home: Option<&str>,
    workspace: &str,
    token_broken: bool,
) -> serde_json::Value {
    // 闸1：主配置 config.json 的 cluster.enabled（缺文件/缺键/坏 JSON =
    // false，与 config_set_master_enabled 的写面同位）。
    let main_enabled = home
        .map(|h| {
            let path = Path::new(h).join("config.json");
            nemesis_utils::fsutil::read_config_string(path)
                .ok()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                .and_then(|v| {
                    v.get("cluster")
                        .and_then(|c| c.get("enabled"))
                        .and_then(|b| b.as_bool())
                })
                .unwrap_or(false)
        })
        .unwrap_or(false);
    // 闸2：config.cluster.json 顶层 enabled——与 gateway 装配闸同源读取
    // （load_app_config：缺文件/坏 JSON 落默认 false，语义字节一致）。
    let cluster_enabled =
        nemesis_cluster::config_loader::load_app_config(Path::new(workspace)).enabled;
    serde_json::json!({
        "main_enabled": main_enabled,
        "cluster_enabled": cluster_enabled,
        "open": main_enabled && cluster_enabled,
        "token_broken": token_broken,
    })
}

/// 把集群闸链快照注入 status 载荷（handler 层——payload 纯函数不带 home/ctx）。
fn inject_cluster_gate(
    payload: &mut Option<serde_json::Value>,
    ctx: &RequestContext,
    workspace: &str,
) {
    // 闸链快照读统一裁决（引用解析失败**或**token 为空
    // 都算 token 异常）——RPC fail-closed 时前端徽标必须按 token 定性，
    // 不能误报「待重启生效」。
    let token_broken = ctx
        .state
        .cluster
        .as_ref()
        .map(|c| c.rpc_auth_unavailable())
        .unwrap_or(false);
    if let Some(obj) = payload.as_mut().and_then(|p| p.as_object_mut()) {
        obj.insert(
            "cluster_gate".to_string(),
            cluster_gate_payload(ctx.state.home.as_deref(), workspace, token_broken),
        );
    }
}

/// cluster.roaming.status 载荷。enabled=config 闸（统一定义
/// `Cluster::roaming_enabled_in_config`）；active=运行态（roaming 层在跑）；
/// requires_restart = 两者不一致（用户改了开关还没重启网关）。
/// `rendezvous` = 名册同步状态（已序列化；Null = 循环未挂—— 形态/未启用）。
/// QUIC 插件化：node_id 走桥（派生在插件内；桥缺席/失败 = null——
/// 观测面偏差见 PLAN 注记）。
async fn roaming_status_payload(
    workspace: &str,
    cluster_active: Option<bool>,
    rendezvous: serde_json::Value,
) -> Result<Option<serde_json::Value>, String> {
    use nemesis_cluster::roaming::plugin_bridge::{self, BridgeOutcome};
    let wspath = Path::new(workspace);
    let cfg_path = cluster_config_path(workspace);
    let enabled = Cluster::roaming_enabled_in_config(&cfg_path);
    let key_present = roaming_key_path(wspath).exists();
    let node_id = match plugin_bridge::get_iroh_id().await {
        BridgeOutcome::Ok(hex) => Some(hex),
        BridgeOutcome::Failed(e) => {
            tracing::debug!("[roaming] node_id 读取失败（状态面降级 null）: {e}");
            None
        }
        BridgeOutcome::Absent => None,
    };
    let trust = TrustBook::load(wspath).unwrap_or(None);
    let (trust_enabled, trusted_n, revoked_n) = match &trust {
        Some(book) => {
            let d = book.data();
            (book.enabled(), d.trusted.len(), d.revoked.len())
        }
        None => (false, 0, 0),
    };
    let active = cluster_active.unwrap_or(false);
    // 本端 QAD 观测（2026-11-26 打洞通路激活计划 §4.4 补盲）：端点
    // net_report 快照投影——qad_v4=false / observed_v4=null = QAD 未到账
    // （钥匙 B 关 / 服务端 QUIC 臂缺 / 报告未产出）；桥缺席 = null。
    // 复查⑧：序列化单一真相源 = NetObservation 的 Serialize（插件侧同构
    // 投影），宿主经 plugin_bridge::net_projection 出口，不再手拼 json!。
    let roaming_net_owned = match plugin_bridge::status_snapshot().await {
        BridgeOutcome::Ok(s) => s.net,
        // 复查二轮④：桥失败不再静默吞（同函数 get_iroh_id 兄弟同款 debug
        // 日志——故障形态与「无观测」可区分）；Absent = 插件缺席（结构缺
        // 席非故障，静默降级 null）。
        BridgeOutcome::Failed(e) => {
            tracing::debug!("[roaming] net 快照读取失败（状态面降级 null）: {e}");
            None
        }
        BridgeOutcome::Absent => None,
    };
    let net = plugin_bridge::net_projection(roaming_net_owned.as_ref());
    Ok(Some(serde_json::json!({
        "available": true,
        "enabled": enabled,
        "active": active,
        "requires_restart": enabled != active,
        "key_present": key_present,
        "node_id": node_id,
        "trust": {
            "enabled": trust_enabled,
            "trusted": trusted_n,
            "revoked": revoked_n,
        },
        "rendezvous": rendezvous,
        "net": net,
    })))
}

/// cluster.roaming.enable/disable 实现。enable 时缺 key 顺手生成（备料，
/// QUIC 插件化：走桥 identity_ensure——身份面在插件内；桥缺席 =
/// 闸照写 + 诚实注记（gateway 启动时同款 warn 降级），Failed = Err），
/// 返回身份 hex 供 UI 展示；disable 只写闸。
async fn roaming_set_enabled_impl(
    workspace: &str,
    enabled: bool,
) -> Result<Option<serde_json::Value>, String> {
    use nemesis_cluster::roaming::plugin_bridge::{self, BridgeOutcome};
    update_cluster_config_roaming(workspace, enabled)?;
    if !enabled {
        return Ok(Some(
            serde_json::json!({ "enabled": false, "requires_restart": true }),
        ));
    }
    let (key_created, node_id, identity_note) = match plugin_bridge::identity_ensure().await {
        BridgeOutcome::Ok(info) => (info.created, Some(info.iroh_id), serde_json::Value::Null),
        BridgeOutcome::Absent => (
            false,
            None,
            serde_json::json!(
                "plugin_roaming 未装载——身份未备料（gateway 启动时叠加层将诚实降级；\
                 请随发行包安装 plugins/plugin_roaming/plugin_roaming.dll）"
            ),
        ),
        BridgeOutcome::Failed(e) => return Err(e),
    };
    Ok(Some(serde_json::json!({
        "enabled": true,
        "key_created": key_created,
        "node_id": node_id,
        "identity_note": identity_note,
        "requires_restart": true,
    })))
}

fn peers_path(workspace: &str) -> PathBuf {
    nemesis_path::resolve_cluster_peers_path_in_workspace(Path::new(workspace))
}

// （三期）：iroh 互信 allowlist 管理面（roaming.trust.*）

/// 管理面三操作（TrustOp → TrustBook 方法 + 响应键）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrustOp {
    Add,
    Revoke,
    Unrevoke,
}

/// 信任簿快照载荷（regime 状态 + trusted/revoked 全量 hex——管理面/列表
/// 命令共用）。
fn roaming_trust_payload(workspace: &Path) -> Result<serde_json::Value, String> {
    match TrustBook::load(workspace) {
        Ok(Some(book)) => {
            let d = book.data();
            Ok(serde_json::json!({
                "enabled": true,
                "trusted": d.trusted,
                "revoked": d.revoked,
            }))
        }
        Ok(None) => Ok(serde_json::json!({
            "enabled": false,
            "trusted": [],
            "revoked": [],
        })),
        Err(e) => Err(e),
    }
}

/// 管理面共享变更臂：hex 校验归一（64 hex + on-curve loud 拒——管理面
/// 入簿条目影响插件 accept 闸，垃圾条目 = 无声死区）→ admin_trust_* 锁内
/// 变更（TOFU_PIN_LOCK——绕锁直改可被锁内 TOFU 钉存的陈旧快照整簿覆盖丢
/// 吊销，与 mandate 管理面走 mandate_* 锁内包装同纪律）→ 返回变更后快照。
/// 首次写入即建文件 = regime 激活唯一路径（与 CLI trust-add/revoke 同源
/// 锁内包装，零插件依赖——CLI 进程/网关进程都可管）。
fn roaming_trust_mutate_impl(
    workspace: &str,
    node_id: &str,
    op: TrustOp,
) -> Result<Option<serde_json::Value>, String> {
    // 剥 `iroh:` 前缀再校验（node_id_from_hex 只吃裸 hex；管理面接受前缀形态）。
    let bare = node_id.trim().trim_start_matches("iroh:").trim();
    let arr = nemesis_cluster::roaming::node_id_from_hex(bare)
        .map_err(|e| format!("node_id 非法: {e}"))?;
    let hex: String = arr.iter().map(|b| format!("{b:02x}")).collect();
    let wspath = Path::new(workspace);
    match op {
        TrustOp::Add => {
            nemesis_cluster::roaming::trust::admin_trust_add(wspath, &hex)?;
        }
        TrustOp::Revoke => {
            nemesis_cluster::roaming::trust::admin_trust_revoke(wspath, &hex)?;
        }
        TrustOp::Unrevoke => {
            nemesis_cluster::roaming::trust::admin_trust_unrevoke(wspath, &hex)?;
        }
    }
    let trust = roaming_trust_payload(wspath)?;
    let changed_key = match op {
        TrustOp::Add => "added",
        TrustOp::Revoke => "revoked",
        TrustOp::Unrevoke => "unrevoked",
    };
    let mut out = serde_json::Map::new();
    out.insert(
        changed_key.to_string(),
        serde_json::Value::String(hex.clone()),
    );
    out.insert("trust".to_string(), trust);
    tracing::info!("[roaming] 信任簿管理操作 {changed_key}: iroh:{hex}");
    Ok(Some(serde_json::Value::Object(out)))
}

// a（三期）：mandate 公钥钉存管理面（roaming.mandate.*）

/// mandate 公钥簿快照载荷（enabled + mandate_keys/mandate_revoked 全量 +
/// 每节点验签态）。
fn roaming_mandate_payload(workspace: &Path) -> Result<serde_json::Value, String> {
    match TrustBook::load(workspace) {
        Ok(Some(book)) => {
            let d = book.data();
            let mut states = serde_json::Map::new();
            for node_id in d.mandate_keys.keys() {
                let state =
                    match nemesis_cluster::roaming::trust::mandate_key_state(workspace, node_id) {
                        nemesis_cluster::roaming::trust::MandateKeyVerdict::Pinned(_) => "pinned",
                        nemesis_cluster::roaming::trust::MandateKeyVerdict::Revoked => "revoked",
                        nemesis_cluster::roaming::trust::MandateKeyVerdict::Absent => "absent",
                        nemesis_cluster::roaming::trust::MandateKeyVerdict::BookUnreadable => {
                            "unreadable"
                        }
                    };
                states.insert(
                    node_id.clone(),
                    serde_json::Value::String(state.to_string()),
                );
            }
            Ok(serde_json::json!({
                "enabled": true,
                "mandate_keys": d.mandate_keys,
                "mandate_revoked": d.mandate_revoked,
                "states": states,
            }))
        }
        Ok(None) => Ok(serde_json::json!({
            "enabled": false,
            "mandate_keys": {},
            "mandate_revoked": [],
            "states": {},
        })),
        Err(e) => Err(e),
    }
}

/// mandate 管理面共享变更臂：pin=mandate_pin_forced（管理面显式写簿激活，
/// 覆盖/轮换唯一通道；hex 形态校验在 trust.rs 内 loud 拒绝）；revoke/
/// unrevoke=对应 API（簿缺席 = Err——对不存在的信任域吊销是操作错误）。
/// 返回变更后快照。与 CLI `roaming mandate-*` 同源宿主直操作，零插件依赖。
fn roaming_mandate_mutate_impl(
    workspace: &str,
    node_id: &str,
    pubkey: Option<&str>,
    op: MandateOp,
) -> Result<Option<serde_json::Value>, String> {
    let wspath = Path::new(workspace);
    let changed_key = match op {
        MandateOp::Pin => {
            let pubkey = pubkey.ok_or("missing pubkey")?;
            let outcome =
                nemesis_cluster::roaming::trust::mandate_pin_forced(wspath, node_id, pubkey)?;
            if !outcome.persisted() {
                // Unchanged/Conflict：pin 未落盘变化也回快照（前端可对比），
                // 但语义上标记冲突让调用方感知轮换被拒。
                let mut out = serde_json::Map::new();
                out.insert(
                    "outcome".to_string(),
                    serde_json::Value::String(
                        match &outcome {
                            nemesis_cluster::roaming::trust::MandatePinOutcome::Unchanged => {
                                "unchanged"
                            }
                            nemesis_cluster::roaming::trust::MandatePinOutcome::Conflict {
                                ..
                            } => "conflict_kept_first",
                            _ => "ok",
                        }
                        .to_string(),
                    ),
                );
                out.insert("mandate".to_string(), roaming_mandate_payload(wspath)?);
                tracing::warn!(
                    "[roaming] mandate pin 未变更（保留首见，轮换需先 revoke 或确认同值）: {node_id}"
                );
                return Ok(Some(serde_json::Value::Object(out)));
            }
            "pinned"
        }
        MandateOp::Revoke => {
            nemesis_cluster::roaming::trust::mandate_revoke(wspath, node_id)?;
            "revoked"
        }
        MandateOp::Unrevoke => {
            nemesis_cluster::roaming::trust::mandate_unrevoke(wspath, node_id)?;
            "unrevoked"
        }
    };
    let mandate = roaming_mandate_payload(wspath)?;
    let mut out = serde_json::Map::new();
    out.insert(
        changed_key.to_string(),
        serde_json::Value::String(node_id.to_string()),
    );
    out.insert("mandate".to_string(), mandate);
    tracing::info!("[roaming] mandate 管理操作 {changed_key}: {node_id}");
    Ok(Some(serde_json::Value::Object(out)))
}

/// mandate 管理面三操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MandateOp {
    Pin,
    Revoke,
    Unrevoke,
}

/// peers.toml [node] 段 RMW 事务唯一入口——写串行锁在函数内取得，罩
/// 「load（缺失从默认节点起）→ 闭包改 → 写回」全程；闭包返回 Err 不落盘
///（abort 语义）。调用方结构上不可能忘锁（闭包事务收口）。
/// 纪律：闭包内不得再调任何 update_* / [`nemesis_config::config_write_lock`]
///（Mutex 非重入，嵌套即死锁）。
/// pub(crate)：persona.rs 的 shop.hire（集群聘用）复用同一事务入口。
pub(crate) fn update_peers_node<T>(
    workspace: &str,
    f: impl FnOnce(&mut nemesis_cluster::cluster_config::NodeInfo) -> Result<T, String>,
) -> Result<T, String> {
    let _cfg_serial = nemesis_config::config_write_lock();
    let ppath = peers_path(workspace);
    let mut config = if ppath.exists() {
        nemesis_cluster::cluster_config::load_static_config(&ppath)
            .map_err(|e| format!("加载 peers.toml 失败: {}", e))?
    } else {
        nemesis_cluster::cluster_config::StaticConfig {
            node: nemesis_cluster::cluster_config::NodeInfo::default(),
        }
    };
    let out = f(&mut config.node)?;
    if let Some(parent) = ppath.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to save peers.toml: create cluster dir: {e}"))?;
    }
    nemesis_cluster::cluster_config::save_static_config(&ppath, &config)
        .map_err(|e| format!("failed to save peers.toml: {}", e))?;
    Ok(out)
}

// Runtime data commands

impl ClusterHandler {
    fn runtime_status(&self, ctx: &RequestContext) -> Result<Option<serde_json::Value>, String> {
        let workspace = require_workspace(ctx)?;

        // Use adapter's running state (reflects actual start/stop from Dashboard),
        // not cluster.is_running() which is true once cluster.start() is called at init.
        let running = ctx
            .state
            .cluster_service
            .as_ref()
            .map(|s| nemesis_services::bot_service::LifecycleService::is_running(s.as_ref()))
            .unwrap_or(false);

        // Try Cluster runtime first
        if let Ok(cluster) = require_cluster(ctx) {
            let nodes = cluster.list_nodes();
            let tasks = cluster.list_tasks();

            let online_nodes = nodes.iter().filter(|n| n.is_online()).count();
            let total_nodes = nodes.len();
            let active_tasks = tasks
                .iter()
                .filter(|t| matches!(t.status, TaskStatus::Pending | TaskStatus::Running))
                .count();

            let completed: Vec<_> = tasks
                .iter()
                .filter(|t| t.status == TaskStatus::Completed)
                .collect();
            let failed_count = tasks
                .iter()
                .filter(|t| t.status == TaskStatus::Failed)
                .count();
            let total_tasks = tasks.len();

            // Today completed
            let today = chrono::Local::now().format("%Y-%m-%d").to_string();
            let today_completed = completed
                .iter()
                .filter(|t| {
                    t.completed_at
                        .as_ref()
                        .map(|d| d.starts_with(&today))
                        .unwrap_or(false)
                })
                .count();

            // Success rate
            let success_rate = if completed.is_empty() && failed_count == 0 {
                1.0
            } else {
                let denom = completed.len() + failed_count;
                if denom == 0 {
                    1.0
                } else {
                    completed.len() as f64 / denom as f64
                }
            };

            // Average duration（负时长样本 skip，见 avg_completed_duration_secs）
            let avg_duration = avg_completed_duration_secs(&completed)
                .map(|avg| format_duration(std::time::Duration::from_secs_f64(avg)))
                .unwrap_or_else(|| "--".to_string());

            // Health score: online_rate*40 + success_rate*40 + activity*20
            let online_rate = if total_nodes > 0 {
                online_nodes as f64 / total_nodes as f64
            } else {
                0.0
            };
            let activity = if active_tasks > 0 { 1.0 } else { 0.5 };
            let health_score =
                ((online_rate * 40.0 + success_rate * 40.0 + activity * 20.0) as i32).clamp(0, 100);

            // Fill recent_events from log reader
            let recent_events = match require_log_dir(ctx) {
                Ok(log_dir) => {
                    let events = cluster_log_reader::read_recent_events(Path::new(&log_dir), 20);
                    serde_json::to_value(events).unwrap_or(serde_json::json!([]))
                }
                Err(_) => serde_json::json!([]),
            };

            // b（三期）：mandate 签名授权状态（A 端签名器 +
            // B 端 posture）。signer = null 表示未装配（密钥不可用或
            // sign_enabled=false——出站不签名，对端 verify 对缺失放行）。
            let mandate_state = {
                let mcfg =
                    nemesis_cluster::config_loader::load_app_config(Path::new(workspace)).mandate;
                let signer = cluster
                    .rpc_client_arc()
                    .and_then(|c| c.mandate_signer_state());
                serde_json::json!({
                    "mode": mcfg.mode,
                    "sign_enabled": mcfg.sign_enabled,
                    "signer": signer.map(|(public_key, key_fp)| serde_json::json!({
                        "key_fp": key_fp,
                        "public_key": public_key,
                    })),
                })
            };

            return Ok(Some(serde_json::json!({
                "running": running,
                "health_score": health_score,
                "online_nodes": online_nodes,
                "total_nodes": total_nodes,
                "active_tasks": active_tasks,
                "today_completed": today_completed,
                "total_tasks": total_tasks,
                "success_rate": success_rate,
                "avg_duration": avg_duration,
                "recent_events": recent_events,
                // token 失配丢弃账本（异 token 来源互不发现是
                // 预期安全行为，诊断按需查询；null = discovery 未启动）。
                "discovery_drops": cluster.discovery_decrypt_drops(),
                // b：mandate 授权状态。
                "mandate": mandate_state,
            })));
        }

        // Fallback: read from config files (no Cluster runtime)
        let config_path = cluster_config_path(workspace);
        let config = if config_path.exists() {
            let content = nemesis_utils::fsutil::read_config_string(&config_path)
                .map_err(|e| format!("failed to read cluster config: {}", e))?;
            serde_json::from_str::<serde_json::Value>(&content).ok()
        } else {
            None
        };

        let peers_path = peers_path(workspace);
        let mut peers_count: usize = 0;
        let mut node_role: Option<String> = None;
        let mut node_name: Option<String> = None;
        if peers_path.exists() {
            let content =
                nemesis_utils::fsutil::read_config_string(&peers_path).unwrap_or_default();
            peers_count = content
                .lines()
                .filter(|l| l.starts_with("[peers.") && l.ends_with(']'))
                .count();
            let mut in_node = false;
            for line in content.lines() {
                if line.trim() == "[node]" {
                    in_node = true;
                    continue;
                }
                if in_node {
                    if line.starts_with('[') {
                        break;
                    }
                    if let Some(val) = line.strip_prefix("role") {
                        let val = val.trim().trim_start_matches('=').trim().trim_matches('"');
                        if !val.is_empty() {
                            node_role = Some(val.to_string());
                        }
                    }
                    if let Some(val) = line.strip_prefix("name") {
                        let val = val.trim().trim_start_matches('=').trim().trim_matches('"');
                        if !val.is_empty() {
                            node_name = Some(val.to_string());
                        }
                    }
                }
            }
        }

        Ok(Some(serde_json::json!({
            "running": false,
            "health_score": 0,
            "online_nodes": 0,
            "total_nodes": peers_count,
            "active_tasks": 0,
            "today_completed": 0,
            "total_tasks": 0,
            "success_rate": 0.0,
            "avg_duration": "--",
            "recent_events": [],
            // Legacy fields for backward compat
            "config": config,
            "peers_count": peers_count,
            "config_exists": config_path.exists(),
            "role": node_role,
            "node_name": node_name,
        })))
    }

    // runtime.start / runtime.stop --------------------------------

    fn runtime_start(&self, ctx: &RequestContext) -> Result<Option<serde_json::Value>, String> {
        // Persist enabled=true to config.cluster.json before starting runtime
        // （best-effort 语义：写盘失败不阻断启动，但必须留痕——否则重启后
        //   集群状态回跳且零线索）。
        if let Ok(workspace) = require_workspace(ctx)
            && let Err(e) = Self::update_cluster_config_enabled(workspace, true)
        {
            tracing::warn!(
                "[Cluster] runtime 启动后 config.cluster.json enabled=true 持久化失败（重启后集群不自启）：{e}"
            );
        }
        let svc = ctx
            .state
            .cluster_service
            .as_ref()
            .ok_or("cluster service not available")?;
        svc.start().map_err(|e| format!("start failed: {}", e))?;
        Ok(Some(serde_json::json!({ "started": true })))
    }

    fn runtime_stop(&self, ctx: &RequestContext) -> Result<Option<serde_json::Value>, String> {
        let svc = ctx
            .state
            .cluster_service
            .as_ref()
            .ok_or("cluster service not available")?;
        svc.stop().map_err(|e| format!("stop failed: {}", e))?;
        // Persist enabled=false to config.cluster.json after stopping
        // （同 runtime_start：best-effort 不阻断，但失败留痕）。
        if let Ok(workspace) = require_workspace(ctx)
            && let Err(e) = Self::update_cluster_config_enabled(workspace, false)
        {
            tracing::warn!(
                "[Cluster] runtime 停止后 config.cluster.json enabled=false 持久化失败（重启后集群自启）：{e}"
            );
        }
        Ok(Some(serde_json::json!({ "stopped": true })))
    }

    // Node commands --------------------------------------------------------

    async fn nodes_list(&self, ctx: &RequestContext) -> Result<Option<serde_json::Value>, String> {
        let cluster = require_cluster(ctx)?;
        let nodes = cluster.list_nodes();
        let local_node_id = cluster.node_id();

        // Get per-node stats from log reader
        let node_stats_map = match require_log_dir(ctx) {
            Ok(log_dir) => cluster_log_reader::aggregate_node_stats(Path::new(&log_dir)),
            Err(_) => std::collections::HashMap::new(),
        };

        // 漫游本端快照批量预查（QUIC 插件化：观测槽在插件，一次 FFI
        // 往返取全量快照；逐节点经 roaming_hex_of 映射，非漫游节点 = null）。
        // 复查⑨：拨号路径 + 本端 QAD 观测合并单次往返（此前两方法各过一遍桥）。
        let (dial_paths, roaming_net) = cluster.roaming_local_snapshot().await;

        let result: Vec<serde_json::Value> = nodes
            .iter()
            .map(|n| {
                let role = role_display(n.base.role);
                let uptime = format_duration(n.get_uptime());

                // Fill taskCount and successRate from log reader
                let stats = node_stats_map.get(&n.base.id);
                let task_count = stats.map(|s| s.task_count);
                let success_rate = stats.map(|s| s.success_rate);

                // 漫游拨号路径观测（打洞直连/经中继转发；非漫游节点 = null）
                let roaming_path = cluster
                    .roaming_hex_of(&n.base.id)
                    .and_then(|hex| dial_paths.get(&hex).cloned());

                // 本端 QAD 观测（2026-11-26 §4.4 补盲；只挂 isLocal 行——
                // 观测是本端 socket 的反射地址，不是对端属性）。复查⑧：
                // 序列化单一真相源 = NetObservation Serialize，经
                // plugin_bridge::net_projection 出口，不再手拼 json!。
                let net_json = if n.base.id == local_node_id {
                    nemesis_cluster::roaming::plugin_bridge::net_projection(roaming_net.as_ref())
                } else {
                    serde_json::Value::Null
                };

                serde_json::json!({
                    "id": n.base.id,
                    "name": n.base.name,
                    "role": role,
                    "address": n.base.address,
                    "category": n.base.category,
                    "tags": n.tags,
                    "capabilities": n.capabilities,
                    "professions": n.professions,
                    "tier": n.tier,
                    "agents": n.agents,
                    "build": n.build,
                    // #2 档位基线：拓扑安全画像（null = 未宣告）。
                    "securityLevel": n.security_level,
                    "online": n.is_online(),
                    // 严格三态（online/offline/connecting）：「清理无效」弹窗
                    // 按它过滤——online:false 涵盖 offline+connecting 两态，
                    // 而后端 cleanup 只删严格 Offline，前端必须同口径。
                    "status": n.get_status_string(),
                    "lastSeen": n.base.last_seen,
                    "taskCount": task_count,
                    "successRate": success_rate,
                    "uptime": uptime,
                    "isLocal": n.base.id == local_node_id,
                    "roamingPath": roaming_path,
                    "net": net_json,
                })
            })
            .collect();

        Ok(Some(serde_json::json!({ "nodes": result })))
    }

    async fn nodes_ping(
        &self,
        node_id: &str,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let cluster = require_cluster(ctx)?;
        cluster
            .get_node_info(node_id)
            .ok_or_else(|| format!("node not found: {}", node_id))?;

        // 帧级连通性探针（同款 `Custom("ping")`）：走集群传输层，对
        // 漫游地址（iroh:<id>@<relay>）与普通 tcp: 地址同等有效。此前这里
        // 是裸 `TcpStream::connect(node.base.address)`——漫游节点把整个
        // iroh URI 当主机名喂 getaddrinfo，恒报 DNS 查找失败（QUIC UAT
        // Windows os error 11003 / Linux EAI_NONAME），
        // 且 user-initiated 失败还会把实际在线的对端打成 Offline。
        let start = std::time::Instant::now();
        if cluster.probe_peer(node_id).await {
            // Probe succeeded → peer is reachable. Refresh health state so
            // the dashboard reflects reality even when UDP discovery is
            // silent (different subnet, asymmetric routes, etc.) —
            // probe_peer 内部已 mark_peer_healthy。
            let latency = start.elapsed().as_millis() as u64;
            Ok(Some(serde_json::json!({ "latency": latency })))
        } else {
            // User-initiated probe observing failure → flip to Offline
            // immediately rather than waiting for check_timeouts（单次用户
            // 主动探针失败即翻状态的 UX 语义保留；瞬态抖动由名册/announce
            // 下一轮拉回）。
            let reason = "ping failed (frame probe, 5s timeout)".to_string();
            cluster.mark_peer_offline(node_id, &reason);
            Err(reason)
        }
    }

    fn nodes_remove(
        &self,
        node_id: &str,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let cluster = require_cluster(ctx)?;
        let ok = cluster.remove_node(node_id);
        Ok(Some(serde_json::json!({ "removed": ok })))
    }

    /// #56 处置联动恢复入口（W3 批二）：`nodes.resume {node}`。
    ///
    /// 双面对称恢复：① 本地暂停注册表摘除（`canonical_peer_id` 归一 name→
    /// 运行时 id + 原样串兜底都摘——双身份坑位：派发行存 peer 名、运行时
    /// 是节点 id）；② `broadcast_worker_resume` RPC 广播对称清 worker 侧
    /// 自暂停（fire-and-forget，对端缺席诚实容忍——重启回读兜底）。
    /// `node` 收人读/机读两种形态（peer 名或节点 id，canonical 归一同款）。
    fn nodes_resume(
        &self,
        node: &str,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let cluster = require_cluster(ctx)?;
        if node.trim().is_empty() {
            return Err("missing node".to_string());
        }
        let canonical = cluster.canonical_peer_id(node);
        let node_id = canonical.unwrap_or_else(|| node.to_string());
        let node_name = cluster
            .get_peer(&node_id)
            .map(|p| p.base.name.clone())
            .unwrap_or_default();

        let mut resumed = cluster.resume_worker(&node_id);
        if node != node_id {
            resumed |= cluster.resume_worker(node);
        }
        if !node_name.is_empty() && node_name != node_id {
            resumed |= cluster.resume_worker(&node_name);
        }
        // 对称广播（内部自守卫：无 rpc client / 无 runtime / 无 peer 静默
        // 跳过——单机部署 zero-cost no-op）。
        cluster.broadcast_worker_resume(&node_id, &node_name);
        tracing::info!(
            node = %node,
            node_id = %node_id,
            resumed = %resumed,
            "[cluster] nodes.resume：暂停注册表恢复入口（#56 处置联动）"
        );
        Ok(Some(serde_json::json!({
            "resumed": resumed,
            "node": node,
            "node_id": node_id,
            "node_name": node_name,
            "paused": cluster.paused_workers(),
        })))
    }

    /// 批量清理 Offline 节点记录（BUG-20261118 批次 C）。
    ///
    /// 与 [`Self::nodes_remove`] 的语义分叉：清理只删注册表记录 +
    /// state.toml 落盘，**不进 removed_peers 黑名单、不动 peers.toml**——
    /// 对象是「已失效的历史发现残留」，节点若真还活着下一个 announce
    /// 即重新入册。跳过本节点与静态 peers。
    fn nodes_cleanup_offline(
        &self,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let cluster = require_cluster(ctx)?;
        let removed = cluster.cleanup_offline_nodes();
        Ok(Some(
            serde_json::json!({ "removed": removed, "count": removed.len() }),
        ))
    }

    /// Add a peer node by writing to peers.toml.
    fn nodes_add(
        &self,
        data: &serde_json::Value,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let workspace = require_workspace(ctx)?;
        let address = data["address"]
            .as_str()
            .ok_or("missing address")?
            .to_string();
        let name = data["name"].as_str().unwrap_or("").to_string();
        let role = data["role"].as_str().unwrap_or("worker").to_string();
        let category = data["category"].as_str().unwrap_or("general").to_string();
        // Optional explicit ID. If provided, use it as peer_id; otherwise fall
        // back to name (human-readable placeholder). The placeholder will be
        // upgraded to the remote's real ID when the remote comes online and
        // either RPC `get_info` or UDP AnnounceMessage delivers it.
        let explicit_id = data["id"].as_str().unwrap_or("").trim().to_string();
        let peer_id = if !explicit_id.is_empty() {
            explicit_id
        } else if !name.is_empty() {
            name.clone()
        } else {
            address.clone()
        };

        let ppath = peers_path(workspace);
        // Dashboard 手工加节点：不知道对端真实 RPC 端口，rpc_port=0（不落盘，
        // 装载端按 udp+10000 约定推导；pair/占位升级路径写实测值）。
        nemesis_cluster::cluster_config::append_peer_to_file(
            &ppath, &peer_id, &address, &role, &category, 0,
        )
        .map_err(|e| format!("failed to append peer to peers.toml: {}", e))?;

        // If cluster is running, try to register the node
        if let Ok(cluster) = require_cluster(ctx) {
            let info = nemesis_cluster::types::ExtendedNodeInfo {
                base: nemesis_types::cluster::NodeInfo {
                    id: peer_id.clone(),
                    name: name.clone(),
                    role: NodeRole::from_role_str(&role),
                    address: address.clone(),
                    category: category.clone(),
                    last_seen: String::new(),
                },
                status: nemesis_cluster::types::NodeStatus::Offline,
                capabilities: Vec::new(),
                tags: Vec::new(),
                addresses: Vec::new(),
                professions: Vec::new(),
                tier: None,
                agents: Vec::new(),
                // 手工加节点/配对时对端能力未探明 → None = 未宣告
                // （announce/get_info 到达时自会学习，同 professions 先例）。
                runtime_backend: None,
                security_level: None,
                node_type: String::new(),
                build: String::new(),
            };
            cluster.register_node(info);
        }

        Ok(Some(serde_json::json!({ "added": true })))
    }

    /// cluster.pair（发现②）：地址配对——系统代写 peers.toml。
    ///
    /// 与 CLI `nemesisbot cluster pair` 共用同一后端
    /// [`nemesis_cluster::pair::pair_with_peer`]（四步：双形态探测 → 拉真实
    /// ID → 写盘（字面键）→ 写后回读断言）。成功后若集群运行中，顺手把
    /// 节点以 Online 注册进 registry（探测刚往返成功，在线状态是实测值），
    /// Dashboard 节点列表即时可见。
    async fn pair(
        &self,
        data: &serde_json::Value,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let workspace = require_workspace(ctx)?;
        let address = data["address"]
            .as_str()
            .ok_or("missing address")?
            .trim()
            .to_string();
        // RPC 鉴权 token 与集群运行时同源（config.cluster.json `token` 字段，
        // 见 Cluster::load_rpc_auth_token）。
        let token = nemesis_utils::fsutil::read_config_string(cluster_config_path(workspace))
            .ok()
            .and_then(|d| serde_json::from_str::<serde_json::Value>(&d).ok())
            .and_then(|cfg| cfg.get("token").and_then(|t| t.as_str()).map(String::from))
            .filter(|t| !t.is_empty());

        let ppath = peers_path(workspace);
        let outcome = nemesis_cluster::pair::pair_with_peer(&ppath, token.as_deref(), &address)
            .await
            .map_err(|e| e.to_string())?;

        // 集群运行中 → registry 即时注册（探测刚成功，Online 是实测值；
        // 全量自报地址随 merge 语义保全）。
        if let Ok(cluster) = require_cluster(ctx) {
            let info = nemesis_cluster::types::ExtendedNodeInfo {
                base: nemesis_types::cluster::NodeInfo {
                    id: outcome.peer_id.clone(),
                    name: if outcome.name.is_empty() {
                        outcome.peer_id.clone()
                    } else {
                        outcome.name.clone()
                    },
                    role: NodeRole::Worker,
                    address: outcome.rpc_address.clone(),
                    category: "general".into(),
                    last_seen: chrono::Local::now().to_rfc3339(),
                },
                status: nemesis_cluster::types::NodeStatus::Online,
                capabilities: Vec::new(),
                tags: Vec::new(),
                addresses: outcome.addresses.clone(),
                professions: Vec::new(),
                tier: None,
                agents: Vec::new(),
                // 配对探测不采集运行时后端形态 → None = 未宣告（announce
                // 到达时自会学习）。
                runtime_backend: None,
                security_level: None,
                node_type: String::new(),
                build: String::new(),
            };
            cluster.register_node(info);
        }

        Ok(Some(serde_json::json!({
            "paired": true,
            "peer_id": outcome.peer_id,
            "name": outcome.name,
            "rpc_address": outcome.rpc_address,
            "udp_address": outcome.udp_address,
            "addresses": outcome.addresses,
            "rpc_port": outcome.rpc_port,
            "literal_port_was_rpc": outcome.literal_port_was_rpc,
        })))
    }

    /// Actively fetch real node info from a peer via RPC `get_info`,
    /// then merge it into the registry and peers.toml. Used to upgrade a
    /// placeholder peer_id (e.g. user-supplied name or address) to the remote's
    /// real node ID.
    /// Workflow:
    ///   1. Look up the peer in the registry (by node_id placeholder).
    ///   2. If currently Offline, flip to Online so the resolver doesn't block
    ///      the call. The status is restored to Offline if the call fails.
    ///   3. Call `get_info` via the cluster's RPC client (15s timeout).
    ///   4. Parse the response and call `cluster.merge_real_node_info`.
    ///   5. Return the merged node info.
    async fn nodes_refresh(
        &self,
        data: &serde_json::Value,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let cluster = require_cluster(ctx)?;
        let peer_id = data["node_id"]
            .as_str()
            .ok_or("missing node_id")?
            .to_string();

        // Snapshot the original status so we can restore on failure.
        let original_status = cluster.get_peer(&peer_id).map(|p| p.status);

        // Mark online to bypass the resolver's online-check.
        cluster.mark_peer_online_for_refresh(&peer_id);

        // Call get_info via RPC. Use a 15s timeout to fail fast for unreachable
        // peers (default RPC timeout is 60min which is far too long for a UI
        // refresh button).
        let timeout_secs = data["timeout_secs"].as_u64().unwrap_or(15).clamp(1, 60);
        let call_result = tokio::time::timeout(
            std::time::Duration::from_secs(timeout_secs),
            cluster.call_with_context_async(
                &peer_id,
                "get_info",
                serde_json::json!({}),
                std::time::Duration::from_secs(timeout_secs),
            ),
        )
        .await;

        let bytes = match call_result {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(e)) => {
                // Restore status before returning error.
                if let Some(s) = original_status {
                    cluster.set_peer_status(&peer_id, s);
                }
                return Err(format!("RPC get_info failed: {}", e));
            }
            Err(_) => {
                if let Some(s) = original_status {
                    cluster.set_peer_status(&peer_id, s);
                }
                return Err(format!("RPC get_info timed out ({}s)", timeout_secs));
            }
        };

        let resp: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|e| format!("parse get_info response: {}", e))?;

        // Extract fields. `address` is reconstructed from addresses[0]:rpc_port.
        let real_id = resp["node_id"]
            .as_str()
            .ok_or("get_info missing node_id")?
            .to_string();
        let name = resp["name"].as_str().unwrap_or("").to_string();
        let addresses: Vec<String> = resp["addresses"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        // 远端自报端口先在 u64 域验域再 cast（firewall_add_rules
        // 同款习语）——裸 `as u16` 会把 65537 回绕成 1、70000 回绕成 4464，恰好
        // 穿过下方 `rpc_port > 0` 闸，错端口随 merge 落盘 peers.toml。非法值
        // 归 0 = 未上报哨兵，回落裸地址。
        let rpc_port = resp["rpc_port"]
            .as_u64()
            .filter(|p| *p > 0 && *p <= u16::MAX as u64)
            .unwrap_or(0) as u16;
        let role_str = resp["role"].as_str().unwrap_or("worker");
        let role = NodeRole::from_role_str(role_str);
        let category = resp["category"].as_str().unwrap_or("general").to_string();
        let capabilities: Vec<String> = resp["capabilities"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        // 自报 tags 进注册表（看板派发匹配器的标签数据源）。
        let tags: Vec<String> = resp["tags"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let node_type = resp["node_type"].as_str().unwrap_or("").to_string();
        // 职能框架：自报 professions/tier 进注册表（旧节点 get_info 无
        // 这两个键 → 空列表/None = 未宣告，与 announce 缺字段同语义）。
        let professions: Vec<String> = resp["professions"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let tier = resp["tier"].as_str().map(String::from);
        // 自报 agent 清单（旧节点 get_info 无此键 → 空 = 未宣告）。
        let agents: Vec<nemesis_cluster::types::AgentAnnouncement> = resp["agents"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| serde_json::from_value(v.clone()).ok())
                    .collect()
            })
            .unwrap_or_default();
        // 自报运行时后端形态（旧节点 get_info 无此键 →
        // None = 未宣告）。
        let runtime_backend = resp["runtime_backend"].as_str().map(String::from);
        // #2 档位基线：自报安全基线档位（旧节点 get_info 无此键 →
        // None = 未宣告）。
        let security_level = resp["security_level"].as_str().map(String::from);

        let primary_address = if !addresses.is_empty() && rpc_port > 0 {
            format!("{}:{}", addresses[0], rpc_port)
        } else if !addresses.is_empty() {
            addresses[0].clone()
        } else {
            String::new()
        };

        let info = nemesis_cluster::cluster::RealNodeInfo {
            id: real_id.clone(),
            name: name.clone(),
            address: primary_address,
            // get_info 实测 RPC 端口，随 merge 落盘 peers.toml（显式字段）。
            rpc_port,
            // 发现①/：nodes_refresh 重建 RealNodeInfo 同样保全全量地址，
            // 否则 RPC merge 后 get_peer_info 又回落单地址、select_best_address
            // 被短路——多网卡选址链在 refresh 路径再次断裂。
            addresses,
            role,
            category,
            capabilities,
            tags,
            professions,
            tier,
            agents,
            runtime_backend,
            security_level,
            node_type,
            build: String::new(),
        };
        let canonical_id = cluster.merge_real_node_info(&info);

        // Pull the freshly merged entry to return to the caller.
        let merged = cluster.get_peer(&canonical_id);
        Ok(Some(serde_json::json!({
            "refreshed": true,
            "canonical_id": canonical_id,
            "upgraded_from_placeholder": canonical_id != peer_id,
            "node": merged.map(|p| serde_json::json!({
                "id": p.base.id,
                "name": p.base.name,
                "address": p.base.address,
                "role": role_display(p.base.role),
                "category": p.base.category,
                "capabilities": p.capabilities,
                "addresses": p.addresses,
                "online": p.is_online(),
                "isLocal": p.base.id == cluster.node_id(),
            })),
        })))
    }

    /// Get node detail enriched with log stats.
    fn nodes_detail(
        &self,
        node_id: &str,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let cluster = require_cluster(ctx)?;
        let node = cluster
            .get_node_info(node_id)
            .ok_or_else(|| format!("node not found: {}", node_id))?;

        let role = role_display(node.base.role);
        let uptime = format_duration(node.get_uptime());

        // Enrich with log stats
        let stats = match require_log_dir(ctx) {
            Ok(log_dir) => {
                let map = cluster_log_reader::aggregate_node_stats(Path::new(&log_dir));
                map.get(node_id).cloned()
            }
            Err(_) => None,
        };

        Ok(Some(serde_json::json!({
            "id": node.base.id,
            "name": node.base.name,
            "role": role,
            "address": node.base.address,
            "category": node.base.category,
            "capabilities": node.capabilities,
            "online": node.is_online(),
            "lastSeen": node.base.last_seen,
            "uptime": uptime,
            "taskCount": stats.as_ref().map(|s| s.task_count),
            "successCount": stats.as_ref().map(|s| s.success_count),
            "failCount": stats.as_ref().map(|s| s.fail_count),
            "successRate": stats.as_ref().map(|s| s.success_rate),
        })))
    }

    /// Update runtime identity (name, role, category, tags) and persist to peers.toml.
    fn node_update_identity(
        &self,
        data: &serde_json::Value,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let cluster = require_cluster(ctx)?;
        let mut updated = serde_json::json!({});

        if let Some(name) = data.get("name").and_then(|v| v.as_str()) {
            let name = name.trim().to_string();
            if name.is_empty() {
                return Err("name cannot be empty".to_string());
            }
            cluster.set_node_name(&name);
            updated["name"] = serde_json::json!(name);
        }
        if let Some(role) = data.get("role").and_then(|v| v.as_str()) {
            // 小写归一（BUG-20261120-042 横向同族）：此前词表判断与
            // from_role_str（trim+lowercase）大小写口径劈叉——"Worker" 被拒
            // 而 "Coordinator" 被收；同函数 professions/tier/backend 三字段
            // 全部小写归一，role 是唯一异类。归一后词表显式枚举
            // （coordinator/manager/master 收进 Coordinator 槽，worker 为
            // worker），运行时槽与 peers.toml 持久化都落规范小写形态。
            let role = role.trim().to_ascii_lowercase();
            if !matches!(
                role.as_str(),
                "coordinator" | "manager" | "master" | "worker"
            ) {
                return Err("role must be 'coordinator'/'manager'/'master' or 'worker'".to_string());
            }
            cluster.set_role(&role);
            updated["role"] = serde_json::json!(role);
        }
        if let Some(category) = data.get("category").and_then(|v| v.as_str()) {
            let category = category.trim().to_string();
            if category.is_empty() {
                return Err("category cannot be empty".to_string());
            }
            cluster.set_category(&category);
            updated["category"] = serde_json::json!(category);
        }
        if let Some(tags_arr) = data.get("tags").and_then(|v| v.as_array()) {
            let tag_list: Vec<String> = tags_arr
                .iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect();
            cluster.set_tags(tag_list.clone());
            updated["tags"] = serde_json::json!(tag_list);
        }
        // 职能框架：professions（slug 数组，规范化 + loud 校验——写进去
        // = 派发匹配数据源，非法 slug 永不命中）+ tier（mini/normal/big，
        // null = 清除回落 auto 推断）。运行时热改写（下一 announce 拍生效）
        // + peers.toml [node] 段持久化（重启保真）。
        let prof_opt = data
            .get("professions")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str())
                    .map(nemesis_prompts::professions::meta::normalize_slug)
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
            });
        if let Some(profs) = &prof_opt {
            for slug in profs {
                if let Err(e) = nemesis_prompts::professions::meta::validate_slug(slug) {
                    return Err(format!("invalid profession slug '{slug}': {e}"));
                }
            }
            cluster.set_professions(profs.clone());
            updated["professions"] = serde_json::json!(profs);
        }
        let mut tier_parsed: Option<Option<String>> = None;
        if let Some(v) = data.get("tier") {
            let t = v.as_str().map(str::trim).unwrap_or("").to_ascii_lowercase();
            let parsed = if t.is_empty() {
                None
            } else if matches!(t.as_str(), "mini" | "normal" | "big") {
                Some(t)
            } else {
                return Err("tier must be 'mini'/'normal'/'big' or null (auto)".to_string());
            };
            cluster.set_tier(parsed.clone());
            updated["tier"] = serde_json::json!(parsed);
            tier_parsed = Some(parsed);
        }
        // runtime_backend 宣告编辑（process|vm；null/空 = 清除未宣告
        // 状态）。与 tier 同款：运行时热改写（下一 announce 拍生效）+
        // peers.toml [node] 段持久化。值域单一真相源与 matcher 硬条件 6
        // 对齐（非空需求要求节点精确宣告同值，未宣告 fail-closed 排除）。
        let mut backend_parsed: Option<Option<String>> = None;
        if let Some(v) = data.get("runtime_backend") {
            let b = v.as_str().map(str::trim).unwrap_or("").to_ascii_lowercase();
            let parsed = if b.is_empty() {
                None
            } else if matches!(b.as_str(), "process" | "vm") {
                Some(b)
            } else {
                return Err(
                    "runtime_backend must be 'process'/'vm' or null (undeclared)".to_string(),
                );
            };
            cluster.set_runtime_backend(parsed.clone());
            updated["runtime_backend"] = serde_json::json!(parsed);
            backend_parsed = Some(parsed);
        }
        // #2 档位基线：security_level 宣告编辑（basic|standard|strict|off；
        // null/空 = 清除未宣告状态）。与 tier/runtime_backend 同款：运行时
        // 热改写（下一 announce 拍生效）+ peers.toml [node] 段持久化。
        // 值域单一真相源 = `nemesis_config::SecurityLevel::parse`。
        let mut level_parsed: Option<Option<String>> = None;
        if let Some(v) = data.get("security_level") {
            let s = v.as_str().map(str::trim).unwrap_or("").to_ascii_lowercase();
            let parsed = if s.is_empty() {
                None
            } else if nemesis_config::SecurityLevel::parse(&s).is_some() {
                Some(s)
            } else {
                return Err(
                    "security_level must be 'basic'/'standard'/'strict' or null (undeclared)"
                        .to_string(),
                );
            };
            cluster.set_security_level(parsed.clone());
            updated["security_level"] = serde_json::json!(parsed);
            level_parsed = Some(parsed);
        }

        // Persist to peers.toml [node] section
        if let Ok(workspace) = require_workspace(ctx) {
            // 锁在 update_peers_node 内：读→改 [node] 段→写回与 persona_apply
            // 落盘（persist_peers_identity 同一事务入口）互斥（收口）。
            update_peers_node(workspace, |node| {
                if let Some(name) = data.get("name").and_then(|v| v.as_str()) {
                    node.name = name.trim().to_string();
                }
                if let Some(role) = data.get("role").and_then(|v| v.as_str()) {
                    // 与上方校验臂同款小写归一（BUG-20261120-042 横向同族）：
                    // 校验臂早退保证到此必为合法词，这里只做形态归一。
                    node.role = role.trim().to_ascii_lowercase();
                }
                if let Some(category) = data.get("category").and_then(|v| v.as_str()) {
                    node.category = category.trim().to_string();
                }
                if let Some(tags_arr) = data.get("tags").and_then(|v| v.as_array()) {
                    node.tags = tags_arr
                        .iter()
                        .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                        .filter(|s| !s.is_empty())
                        .collect();
                }
                if let Some(profs) = &prof_opt {
                    node.professions = profs.clone();
                }
                if let Some(t) = &tier_parsed {
                    node.tier = t.clone();
                }
                if let Some(b) = &backend_parsed {
                    node.runtime_backend = b.clone();
                }
                if let Some(l) = &level_parsed {
                    node.security_level = l.clone();
                }
                Ok(())
            })?;
        }

        // Return current values
        updated["current_name"] = serde_json::json!(cluster.node_name());
        updated["current_role"] = serde_json::json!(cluster.role());
        updated["current_category"] = serde_json::json!(cluster.category());
        updated["current_tags"] = serde_json::json!(cluster.tags());
        updated["current_node_type"] = serde_json::json!(cluster.node_type());
        let caps = cluster.get_capabilities();
        updated["current_capabilities"] = serde_json::json!(caps);
        updated["current_professions"] = serde_json::json!(cluster.professions());
        updated["current_tier"] = serde_json::json!(cluster.tier());
        updated["current_runtime_backend"] = serde_json::json!(cluster.runtime_backend());
        updated["current_security_level"] = serde_json::json!(cluster.security_level());

        Ok(Some(updated))
    }

    // Task commands --------------------------------------------------------

    fn tasks_list(
        &self,
        status_filter: Option<&str>,
        offset: Option<usize>,
        limit: Option<usize>,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let cluster = require_cluster(ctx)?;
        let tasks = cluster.list_tasks();

        // Map backend status to frontend status
        let map_status = |s: TaskStatus| -> &'static str {
            match s {
                TaskStatus::Pending => "queued",
                TaskStatus::Running => "running",
                TaskStatus::Completed => "completed",
                TaskStatus::Failed => "failed",
                TaskStatus::Cancelled => "failed", // cancelled treated as failed
            }
        };

        // Filter
        let filtered: Vec<_> = tasks
            .iter()
            .filter(|t| {
                if let Some(filter) = status_filter {
                    map_status(t.status) == filter
                } else {
                    true
                }
            })
            .collect();

        // Build stats
        let mut queued = 0u32;
        let mut running = 0u32;
        let mut completed = 0u32;
        let mut failed = 0u32;
        for t in &tasks {
            match t.status {
                TaskStatus::Pending => queued += 1,
                TaskStatus::Running => running += 1,
                TaskStatus::Completed => completed += 1,
                TaskStatus::Failed | TaskStatus::Cancelled => failed += 1,
            }
        }

        // Batch-enrich all tasks with log reader data
        let task_summaries = match require_log_dir(ctx) {
            Ok(log_dir) => {
                let all_task_ids: Vec<String> = filtered.iter().map(|t| t.id.clone()).collect();
                if all_task_ids.is_empty() {
                    std::collections::HashMap::new()
                } else {
                    cluster_log_reader::aggregate_task_summaries(Path::new(&log_dir), &all_task_ids)
                }
            }
            Err(_) => std::collections::HashMap::new(),
        };

        let total = filtered.len();
        let result: Vec<serde_json::Value> = filtered
            .iter()
            .map(|t| {
                let duration = match (&t.created_at, &t.completed_at) {
                    (created, Some(completed_str)) => {
                        let c = chrono::DateTime::parse_from_rfc3339(created).ok();
                        let d = chrono::DateTime::parse_from_rfc3339(completed_str).ok();
                        match (c, d) {
                            (Some(c), Some(d)) => {
                                let secs = (d - c).num_seconds();
                                serde_json::json!(format!("{}s", secs))
                            }
                            _ => serde_json::Value::Null,
                        }
                    }
                    _ => serde_json::Value::Null,
                };

                let input = if t.payload.is_string() {
                    t.payload.as_str().unwrap_or("").to_string()
                } else {
                    t.payload.to_string()
                };

                // Fill rounds, toolCalls, toolChain from log reader
                let summary = task_summaries.get(&t.id);
                let rounds = summary.map(|s| s.rounds);
                let tool_calls = summary.map(|s| s.tool_calls);
                let tool_chain = summary.map(|s| {
                    s.tool_chain
                        .iter()
                        .map(|t| serde_json::Value::String(t.clone()))
                        .collect::<Vec<_>>()
                });

                serde_json::json!({
                    "id": t.id,
                    "status": map_status(t.status),
                    "source": t.original_channel,
                    "target": t.peer_id,
                    "input": truncate_str(&input, 200),
                    "duration": duration,
                    "rounds": rounds,
                    "toolCalls": tool_calls,
                    "toolChain": tool_chain,
                })
            })
            .collect();

        // Apply pagination
        let offset_val = offset.unwrap_or(0);
        let limit_val = limit.unwrap_or(result.len());
        let paginated: Vec<&serde_json::Value> =
            result.iter().skip(offset_val).take(limit_val).collect();

        Ok(Some(serde_json::json!({
            "tasks": paginated,
            "total": total,
            "offset": offset_val,
            "limit": limit_val,
            "stats": {
                "queued": queued,
                "running": running,
                "completed": completed,
                "failed": failed,
            }
        })))
    }

    fn tasks_cancel(
        &self,
        task_id: &str,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let cluster = require_cluster(ctx)?;
        let ok = cluster.task_manager().delete_task(task_id);
        Ok(Some(serde_json::json!({ "cancelled": ok })))
    }

    /// Get task detail enriched with execution summary.
    fn tasks_detail(
        &self,
        task_id: &str,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let cluster = require_cluster(ctx)?;
        let task = cluster
            .get_task(task_id)
            .ok_or_else(|| format!("task not found: {}", task_id))?;

        let map_status = |s: TaskStatus| -> &'static str {
            match s {
                TaskStatus::Pending => "queued",
                TaskStatus::Running => "running",
                TaskStatus::Completed => "completed",
                TaskStatus::Failed => "failed",
                TaskStatus::Cancelled => "failed",
            }
        };

        // Enrich with log reader data
        let summary = match require_log_dir(ctx) {
            Ok(log_dir) => {
                let ids = vec![task_id.to_string()];
                let map = cluster_log_reader::aggregate_task_summaries(Path::new(&log_dir), &ids);
                map.get(task_id).cloned()
            }
            Err(_) => None,
        };

        Ok(Some(serde_json::json!({
            "id": task.id,
            "status": map_status(task.status),
            "action": task.action,
            "source": task.original_channel,
            "target": task.peer_id,
            "payload": task.payload,
            "result": task.result,
            "createdAt": task.created_at,
            "completedAt": task.completed_at,
            "rounds": summary.as_ref().map(|s| s.rounds),
            "toolCalls": summary.as_ref().map(|s| s.tool_calls),
            "toolChain": summary.as_ref().map(|s| s.tool_chain.clone()),
        })))
    }

    /// Submit a new task or peer_chat.
    async fn tasks_submit(
        &self,
        data: &serde_json::Value,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        // EST-04（横扫加固）：estop 生效中诚实拒绝新任务提交
        // Dashboard 任务面板不是急停旁路。
        if ctx.state.estop.as_ref().is_some_and(|e| e.is_engaged()) {
            return Err(
                "⛔ 急停（estop）生效中，任务提交已冻结：`estop --release` 释放后恢复".to_string(),
            );
        }
        let cluster = require_cluster(ctx)?;
        let content = data["content"]
            .as_str()
            .ok_or("missing content")?
            .to_string();
        let target_node_id = data["target_node_id"].as_str();

        let task_id = if let Some(target) = target_node_id {
            // Submit peer_chat to a specific node
            let source_node_id = cluster.node_id().to_string();
            let chat_id = ctx.chat_id.clone();
            let payload_for_task = serde_json::json!({
                "content": content,
                "_source": {
                    "node_id": source_node_id,
                    "channel": "dashboard",
                    "chat_id": chat_id,
                },
            });

            // 1. Create local task record
            let task_id = cluster.submit_peer_chat(
                target,
                "peer_chat",
                payload_for_task,
                "dashboard",
                "dashboard_session",
            )?;

            // 2. Build RPC payload with task_id so B-side uses the same ID
            let rpc_payload = serde_json::json!({
                "content": content,
                "task_id": task_id,
                "_source": {
                    "node_id": source_node_id,
                    "channel": "dashboard",
                    "chat_id": chat_id,
                },
                // B 端首次收到本节点 peer_chat 时按此端口注册回调地址
                // （缺省回落 DEFAULT_RPC_PORT=21949，回调打死端口；
                // 与 ClusterRpcTool 的 wire 契约对齐）。
                "_source_rpc_port": cluster.rpc_port(),
            });

            // 3. Send peer_chat RPC to target node (fire-and-forget style)
            //    The target will ACK immediately, then process async via agent.
            //    Results come back via peer_chat_callback.
            let rpc_client = cluster.rpc_client_arc().ok_or("RPC client not available")?;

            let request = nemesis_cluster::rpc_types::RPCRequest {
                id: task_id.clone(),
                action: nemesis_cluster::rpc_types::ActionType::Known(
                    nemesis_cluster::rpc_types::KnownAction::PeerChat,
                ),
                payload: rpc_payload,
                source: cluster.node_id().to_string(),
                target: Some(target.to_string()),
            };
            let target_owned = target.to_string();

            // Send in background — don't block the WS response.
            // The task status will be updated when the callback arrives.
            let timeout = std::time::Duration::from_secs(30);
            let cluster_for_ack = cluster.clone();
            let task_id_for_ack = task_id.clone();
            tokio::spawn(async move {
                match rpc_client
                    .call_with_timeout(&target_owned, request, timeout)
                    .await
                {
                    Ok(resp) => {
                        // BUG-1：B 端拒单（工作队列满）=
                        // 任务从未开始——A 端任务立即置失败，任务列表
                        // 即时可见，不等 stale 安全网（24h+）。
                        if nemesis_cluster::rpc::peer_chat_handler::peer_chat_ack_rejected(
                            resp.result.as_ref(),
                        ) {
                            tracing::warn!(
                                task_id = %task_id_for_ack,
                                "[Cluster] peer_chat rejected by worker (work queue full)"
                            );
                            // b：ACK error 字段（mandate 拒绝原因等）优先透传。
                            let reason = resp
                                .result
                                .as_ref()
                                .and_then(|r| r.get("error"))
                                .and_then(|v| v.as_str())
                                .map(|s| format!("worker 拒单：{s}"))
                                .unwrap_or_else(|| {
                                    "worker 拒单：B 端工作队列满，任务未被接受".into()
                                });
                            cluster_for_ack.fail_task(&task_id_for_ack, &reason);
                        } else {
                            tracing::info!("[Cluster] peer_chat RPC ACK received");
                        }
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "[Cluster] peer_chat RPC send failed");
                    }
                }
            });

            task_id
        } else {
            // Submit a regular task
            let payload = serde_json::json!({
                "content": content,
            });
            cluster.submit_task("dashboard_test", payload, "dashboard", "dashboard_session")
        };

        Ok(Some(serde_json::json!({
            "task_id": task_id,
            "submitted": true,
        })))
    }

    // Topology -------------------------------------------------------------

    fn topology(&self, ctx: &RequestContext) -> Result<Option<serde_json::Value>, String> {
        let cluster = require_cluster(ctx)?;
        let nodes = cluster.list_nodes();

        let node_list: Vec<serde_json::Value> = nodes
            .iter()
            .map(|n| {
                let role = role_display(n.base.role);
                serde_json::json!({
                    "id": n.base.id,
                    "name": n.base.name,
                    "role": role,
                    "online": n.is_online(),
                })
            })
            .collect();

        // Replace full-mesh with real RPC connections from log reader
        let connections: Vec<serde_json::Value> = match require_log_dir(ctx) {
            Ok(log_dir) => {
                let rpc_conns = cluster_log_reader::read_rpc_connections(Path::new(&log_dir));
                rpc_conns
                    .iter()
                    .map(|c| {
                        serde_json::json!({
                            "from": c.from,
                            "to": c.to,
                            "active": true,
                            "lastSeen": c.last_seen,
                        })
                    })
                    .collect()
            }
            Err(_) => {
                // Fallback: full mesh for online nodes
                let online_ids: Vec<&str> = nodes
                    .iter()
                    .filter(|n| n.is_online())
                    .map(|n| n.base.id.as_str())
                    .collect();
                let mut conns = Vec::new();
                for i in 0..online_ids.len() {
                    for j in (i + 1)..online_ids.len() {
                        conns.push(serde_json::json!({
                            "from": online_ids[i],
                            "to": online_ids[j],
                            "active": true,
                        }));
                    }
                }
                conns
            }
        };

        // Fill traces from log reader
        let traces = match require_log_dir(ctx) {
            Ok(log_dir) => {
                let t = cluster_log_reader::reconstruct_traces(Path::new(&log_dir));
                serde_json::to_value(t).unwrap_or(serde_json::json!([]))
            }
            Err(_) => serde_json::json!([]),
        };

        Ok(Some(serde_json::json!({
            "nodes": node_list,
            "connections": connections,
            "traces": traces,
        })))
    }

    /// Get RPC traces.
    fn traces(&self, ctx: &RequestContext) -> Result<Option<serde_json::Value>, String> {
        let log_dir = require_log_dir(ctx)?;
        let traces = cluster_log_reader::reconstruct_traces(Path::new(&log_dir));
        Ok(Some(serde_json::json!({ "traces": traces })))
    }

    /// Get recent events for the ActivityFeed.
    fn events_recent(
        &self,
        data: Option<&serde_json::Value>,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let log_dir = require_log_dir(ctx)?;
        let limit = data
            .and_then(|d| d["limit"].as_u64())
            .map(|v| v as usize)
            .unwrap_or(50);
        let events = cluster_log_reader::read_recent_events(Path::new(&log_dir), limit);
        Ok(Some(serde_json::json!({ "events": events })))
    }

    async fn snapshots_list(
        &self,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let cluster = require_cluster(ctx)?;
        let cont_store = cluster.continuation_store();

        let _task_ids = cont_store.list_pending().await;
        let cache_dir = cont_store.cache_dir();

        let mut snapshots = Vec::new();
        if cache_dir.exists() {
            let entries = std::fs::read_dir(cache_dir)
                .map_err(|e| format!("failed to read cache dir: {}", e))?;
            for entry in entries {
                let entry = entry.map_err(|e| format!("failed to read entry: {}", e))?;
                let path = entry.path();
                if path.extension().map(|e| e == "json").unwrap_or(false) {
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("")
                        .to_string();
                    let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    let created = entry
                        .metadata()
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .map(|t| {
                            let elapsed = t.elapsed().unwrap_or_default();
                            format_ago(elapsed)
                        })
                        .unwrap_or_else(|| "unknown".to_string());

                    snapshots.push(serde_json::json!({
                        "name": name,
                        "size": format_bytes(size),
                        "created": created,
                    }));
                }
            }
        }

        // read_dir 顺序是平台实现细节（NTFS 字典序 vs ext4
        // 哈希序），快照列表直回前端 → 顺序跨平台不稳定。按名称显式排序钉死。
        snapshots.sort_by(|a, b| {
            a["name"]
                .as_str()
                .unwrap_or("")
                .cmp(b["name"].as_str().unwrap_or(""))
        });

        Ok(Some(serde_json::json!({ "snapshots": snapshots })))
    }

    async fn snapshots_cleanup(
        &self,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let cluster = require_cluster(ctx)?;
        let cont_store = cluster.continuation_store();

        // Cleanup all snapshots (max_age = 0 means remove everything)
        let removed = cont_store
            .cleanup_old(std::time::Duration::ZERO)
            .await
            .map_err(|e| format!("cleanup failed: {}", e))?;

        Ok(Some(serde_json::json!({ "removed": removed })))
    }
}

// Config file operations (no Cluster needed)

impl ClusterHandler {
    fn legacy_status(&self, ctx: &RequestContext) -> Result<Option<serde_json::Value>, String> {
        // Redirect to runtime.status which handles both cases
        self.runtime_status(ctx)
    }

    fn config_get(&self, ctx: &RequestContext) -> Result<Option<serde_json::Value>, String> {
        let workspace = require_workspace(ctx)?;
        let path = cluster_config_path(workspace);
        // token（UDP 发现层凭据）不回显明文——读入即脱敏（凭据回显脱敏批次，
        // vault 方案 0.4.7 遗留），计算字段随后叠加不受影响。
        let masked: serde_json::Value = if path.exists() {
            let content = nemesis_utils::fsutil::read_config_string(&path)
                .map_err(|e| format!("failed to read cluster config: {}", e))?;
            let parsed: serde_json::Value = serde_json::from_str(&content)
                .map_err(|e| format!("invalid cluster config: {}", e))?;
            crate::handlers::mask_sensitive_fields(parsed)
        } else {
            serde_json::json!({})
        };
        let mut config = masked;
        // Also return the master switch status from config.json
        if let Ok(home) = require_home(ctx) {
            let main_cfg_path = PathBuf::from(home).join("config.json");
            let master_enabled = if main_cfg_path.exists() {
                nemesis_utils::fsutil::read_config_string(&main_cfg_path)
                    .ok()
                    .and_then(|c| serde_json::from_str::<serde_json::Value>(&c).ok())
                    .and_then(|v| {
                        v.get("cluster")
                            .and_then(|c| c.get("enabled"))
                            .and_then(|e| e.as_bool())
                    })
                    .unwrap_or(false)
            } else {
                false
            };
            if let Some(obj) = config.as_object_mut() {
                obj.insert(
                    "master_enabled".to_string(),
                    serde_json::json!(master_enabled),
                );
            }
        }
        // Return node identity from Cluster runtime or peers.toml
        if let Ok(cluster) = require_cluster(ctx) {
            if let Some(obj) = config.as_object_mut() {
                obj.insert("node_id".to_string(), serde_json::json!(cluster.node_id()));
                obj.insert("name".to_string(), serde_json::json!(cluster.node_name()));
                obj.insert("role".to_string(), serde_json::json!(cluster.role()));
                obj.insert(
                    "category".to_string(),
                    serde_json::json!(cluster.category()),
                );
                obj.insert(
                    "node_type".to_string(),
                    serde_json::json!(cluster.node_type()),
                );
                obj.insert("tags".to_string(), serde_json::json!(cluster.tags()));
                let caps = cluster.get_capabilities();
                obj.insert("capabilities".to_string(), serde_json::json!(caps));
            }
        } else if let Ok(workspace) = require_workspace(ctx) {
            let ppath = peers_path(workspace);
            if ppath.exists()
                && let Ok(static_cfg) = nemesis_cluster::cluster_config::load_static_config(&ppath)
                && let Some(obj) = config.as_object_mut()
            {
                obj.insert("node_id".to_string(), serde_json::json!(static_cfg.node.id));
                obj.insert("name".to_string(), serde_json::json!(static_cfg.node.name));
                obj.insert("role".to_string(), serde_json::json!(static_cfg.node.role));
                obj.insert(
                    "category".to_string(),
                    serde_json::json!(static_cfg.node.category),
                );
                obj.insert("tags".to_string(), serde_json::json!(static_cfg.node.tags));
            }
        }
        Ok(Some(config))
    }

    fn config_save(
        &self,
        ctx: &RequestContext,
        data: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, String> {
        let workspace = require_workspace(ctx)?;

        // BUG-20261228-095（027 族）：非对象 payload loud 拒——此前 else 臂
        // `*existing = data` 对非对象载荷整体替换存量文件（数组/标量写进
        // config.cluster.json = 下次启动解析失败）。
        crate::handlers::require_object(data, "cluster config")?;

        // 端口校验：真流量形状 = 顶层扁平 `port`/`rpc_port`（ClusterSettings
        // saveConfig 同款，AppConfig 同名 u16 字段解析）。此前这里校验的
        // 是嵌套 `{"cluster":{"discovery_port"}}`——无任何生产调用方发送
        // 该形状，校验对真流量恒不生效：非法端口带
        // 成功 toast 落盘 → AppConfig 解析失败 → lenient 回落 default
        // （enabled=false）→ 集群整体静默禁用。present-but-invalid（负数/
        // 非整数/0/超 u16）loud 拒绝；缺席跳过（部分保存兼容）。
        for key in ["port", "rpc_port"] {
            let ok = match data.get(key) {
                None => true, // 缺席跳过（部分保存兼容）
                Some(v) => match v.as_u64() {
                    // 在场必须合法：负数/非整数 as_u64=None 一并拒绝。
                    Some(p) => (1..=65535).contains(&p),
                    None => false,
                },
            };
            if !ok {
                return Err(format!("{key} must be an integer between 1 and 65535"));
            }
        }
        if let (Some(dp), Some(rp)) = (
            data.get("port").and_then(|v| v.as_u64()),
            data.get("rpc_port").and_then(|v| v.as_u64()),
        ) && dp == rp
        {
            return Err("port and rpc_port must be different".to_string());
        }

        let path = cluster_config_path(workspace);
        // get 响应是脱敏形态：UI 回存时掩码值还原为存量原值（无原值 loud
        // 拒绝），绝不把掩码当真值写进 config.cluster.json。
        // 锁在 update_json_file 内：掩码还原要读存量文件（读→合并→整写 =
        // RMW），与 update_cluster_config_enabled 等写臂互斥（收口）。
        let mut data = data.clone();
        super::config::update_json_file(&path, |existing| {
            crate::handlers::restore_masked_named_fields(&mut data, existing)?;
            // 顶层浅合并（2026-11-18 抹段事故修复）：表单键覆盖存量，
            // 存量独有的键（roaming 等 UI 表单之外的后加段）原样保留。
            // 此前 `*existing = data` 整体替换，而 ClusterSettings
            // saveConfig 只回传 6 个表单字段——集群设置页每保存一次，
            // roaming.enabled 就被抹掉一次（实录：Dispatcher 凌晨保存一次
            // → 集群重启后漫游叠加层静默失联 → 全网互见瘫痪）。
            // data 非对象已在入口 require_object loud 拒（BUG-20261228-095）。
            if let (Some(obj), Some(new)) = (existing.as_object_mut(), data.as_object()) {
                for (k, v) in new {
                    obj.insert(k.clone(), v.clone());
                }
            } else {
                // 存量文件非对象（existing 形状臂）：此时 data 已验对象，
                // 走整体替换升格（null/标量存量被合法对象覆写自愈）。
                *existing = data;
            }
            Ok(())
        })?;

        Ok(Some(serde_json::json!({ "saved": true })))
    }

    /// Update only the master switch in config.json (cluster.enabled).
    /// Does NOT touch config.cluster.json or the runtime.
    fn config_set_master_enabled(
        &self,
        ctx: &RequestContext,
        data: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, String> {
        let enabled = data
            .get("enabled")
            .and_then(|v| v.as_bool())
            .ok_or("missing or invalid 'enabled' field")?;
        let home = require_home(ctx)?;
        let main_cfg_path = PathBuf::from(home).join("config.json");
        if !main_cfg_path.exists() {
            return Err("config.json not found".to_string());
        }
        // 锁在 update_raw_config 内：读→改 cluster.enabled→原子写回 = RMW
        //（收口；落盘后 store.reload 对账由写半边承担）。
        super::config::update_raw_config(home, |main_cfg| {
            // BUG-20261123-038 同族：顶层非对象的手改坏 config.json 会让
            // `get("cluster").is_none()` 守卫恒真 → `main_cfg["cluster"] = `
            // IndexMut panic（"cannot access key in JSON scalar/array"）。
            // 先验对象性 loud Err（connectors set_master 同款形态）。
            // BUG-20261228-089：顶层 null 同为空占位（044 口径），先升格再过闸。
            if main_cfg.is_null() {
                *main_cfg = serde_json::json!({});
            }
            let cfg_obj = main_cfg.as_object_mut().ok_or("config.json 顶层不是对象")?;
            // Ensure cluster object exists；段存在但为标量/数组（手改坏形状，
            // BUG-20261201-126 同族——038 只修了顶层标量 panic 臂，子段非
            // 对象走的是下方 if-let 静默跳过 → updated:true 假成功、开关
            // 前端立即变而 config 未变、重启回跳）→ loud 拒绝（闭包 Err =
            // update_raw_config 不落盘）。
            match cfg_obj.get_mut("cluster") {
                // BUG-20261228-089：null 是空占位须升格（044 口径）——typed save
                // 对缺段工作区落盘即 `"cluster": null`，126 闸误伤。
                Some(v) if v.is_null() => {
                    *v = serde_json::json!({});
                }
                Some(v) if !v.is_object() => {
                    return Err("config.json 的 cluster 段不是对象（写拒绝，文件未动）".to_string());
                }
                Some(_) => {}
                None => {
                    cfg_obj.insert("cluster".to_string(), serde_json::json!({}));
                }
            }
            if let Some(obj) = cfg_obj.get_mut("cluster").and_then(|v| v.as_object_mut()) {
                obj.insert("enabled".to_string(), serde_json::json!(enabled));
            }
            Ok(())
        })?;
        Ok(Some(
            serde_json::json!({ "updated": true, "enabled": enabled }),
        ))
    }

    /// Update the `enabled` field in config.cluster.json.
    fn update_cluster_config_enabled(workspace: &str, enabled: bool) -> Result<(), String> {
        // 咽喉点取锁：enable/disable 两臂都以 best-effort 调本函数，均未持锁，
        // 在此罩住「读→插 enabled→写回」整段（同类横扫）。
        let _cfg_serial = nemesis_config::config_write_lock();
        let path = cluster_config_path(workspace);
        let mut cfg: serde_json::Value = if path.exists() {
            let content = nemesis_utils::fsutil::read_config_string(&path)
                .map_err(|e| format!("failed to read cluster config: {}", e))?;
            // 同 update_cluster_config_roaming：损坏不许静默 `{}` 回写毁参数层。
            serde_json::from_str(&content).map_err(|e| {
                format!(
                    "cluster config parse failed (write refused, file intact): {}",
                    e
                )
            })?
        } else {
            serde_json::json!({})
        };
        // BUG-20261201-126 同族：顶层非对象（手改坏形状，解析合法绕过上方
        // 损坏拒绝闸）此前静默跳过 insert 后原样写回 + Ok——runtime_start/
        // runtime_stop 的 enabled 持久化假成功（best-effort 臂只在 Err 时
        // warn，Ok 零留痕），重启后集群不自启/自启且零线索。loud 拒（写
        // 拒绝、文件不动），best-effort 调用方会把 warn 留痕。
        let obj = cfg.as_object_mut().ok_or_else(|| {
            "config.cluster.json 顶层不是对象（写拒绝，文件未动）：请修复手改坏形状后再操作"
                .to_string()
        })?;
        obj.insert("enabled".to_string(), serde_json::json!(enabled));
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let json = serde_json::to_string_pretty(&cfg)
            .map_err(|e| format!("failed to serialize: {}", e))?;
        // 统一原子写入（config.cluster.json 含 token）。
        nemesis_utils::write_file_atomic(&path.to_string_lossy(), json.as_bytes(), 0o600)
            .map_err(|e| format!("failed to write cluster config: {}", e))?;
        Ok(())
    }

    // iroh 跨网漫游开关面（起恒编译：cluster-roaming feature 已删）

    /// cluster.roaming.status：config 闸 + key 在场 + 身份 + 信任簿 + 运行态
    /// + rendezvous 名册同步状态（Null = 循环未挂）。
    ///
    /// 管理面恒编译（起 feature 已删）——available 恒 true；插件缺席
    /// 表现为 node_id:null + identity_note（前端按未装配渲染诚实注记）。
    /// QUIC 插件化：身份派生走桥（插件内）——异步化。
    /// 观测性：rendezvous 段 = 宿主成功快照 × 插件运行态 merge
    /// （[`plugin_bridge::effective_rendezvous_state`]）——失败态（连败
    /// streak/last_error/失败时刻）从插件出（此前只进日志，前端失败徽标
    /// 是死分支）；桥缺席/失败/旧插件无段 = 宿主快照原样（旧行为）。
    async fn roaming_status(
        &self,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        use nemesis_cluster::roaming::plugin_bridge::{self, BridgeOutcome};
        let workspace = require_workspace(ctx)?.to_string();
        let host_snap = ctx
            .state
            .cluster
            .as_ref()
            .and_then(|c| c.rendezvous_status_snapshot());
        let plugin_sync = match plugin_bridge::registry_sync_snapshot().await {
            BridgeOutcome::Ok(v) => v,
            BridgeOutcome::Failed(e) => {
                tracing::debug!("[roaming] 插件 registry_sync 读取失败（宿主快照兜底）: {e}");
                None
            }
            BridgeOutcome::Absent => None,
        };
        let rendezvous = plugin_bridge::effective_rendezvous_state(host_snap, plugin_sync)
            .map(|s| serde_json::to_value(&s).unwrap_or(serde_json::Value::Null))
            .unwrap_or(serde_json::Value::Null);
        let mut payload = roaming_status_payload(
            &workspace,
            ctx.state.cluster.as_ref().map(|c| c.roaming_active()),
            rendezvous,
        )
        .await?;
        // 闸链快照注入（QUIC 插件化：恒编译——插件缺席时 inject 本身
        // 诚实降级，取代旧 cluster-roaming cfg 裁剪形态）。
        inject_cluster_gate(&mut payload, ctx, &workspace);
        Ok(payload)
    }

    /// cluster.roaming.enable / roaming.disable：写 config `roaming.enabled`，
    /// enable 时缺 key 顺手生成（备料语义与 setup_roaming 同源）。重启网关生效。
    /// QUIC 插件化：身份面走桥——异步化。
    async fn roaming_set_enabled(
        &self,
        ctx: &RequestContext,
        enabled: bool,
    ) -> Result<Option<serde_json::Value>, String> {
        let workspace = require_workspace(ctx)?.to_string();
        roaming_set_enabled_impl(&workspace, enabled).await
    }

    async fn roaming_enable(
        &self,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        self.roaming_set_enabled(ctx, true).await
    }

    async fn roaming_disable(
        &self,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        self.roaming_set_enabled(ctx, false).await
    }

    // （三期）：iroh 互信 allowlist 管理面（roaming.trust.*）

    /// `roaming.trust.list`：信任簿快照（regime 状态 + 全量 hex）。
    async fn roaming_trust_list(
        &self,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let workspace = require_workspace(ctx)?.to_string();
        Ok(Some(roaming_trust_payload(Path::new(&workspace))?))
    }

    /// `roaming.trust.add / revoke / unrevoke`：共享变更臂（data.node_id）。
    async fn roaming_trust_mutate(
        &self,
        data: &serde_json::Value,
        ctx: &RequestContext,
        op: TrustOp,
    ) -> Result<Option<serde_json::Value>, String> {
        let workspace = require_workspace(ctx)?.to_string();
        let node_id = data
            .get("node_id")
            .and_then(|v| v.as_str())
            .ok_or("missing node_id")?;
        roaming_trust_mutate_impl(&workspace, node_id, op)
    }

    // a（三期）：mandate 公钥钉存管理面（roaming.mandate.*）

    /// `roaming.mandate.list`：mandate 公钥簿快照。
    async fn roaming_mandate_list(
        &self,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let workspace = require_workspace(ctx)?.to_string();
        Ok(Some(roaming_mandate_payload(Path::new(&workspace))?))
    }

    /// `roaming.mandate.pin`：强制钉存/轮换（data.node_id + data.pubkey）。
    async fn roaming_mandate_pin(
        &self,
        data: &serde_json::Value,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let workspace = require_workspace(ctx)?.to_string();
        let node_id = data
            .get("node_id")
            .and_then(|v| v.as_str())
            .ok_or("missing node_id")?;
        let pubkey = data
            .get("pubkey")
            .and_then(|v| v.as_str())
            .ok_or("missing pubkey")?;
        roaming_mandate_mutate_impl(&workspace, node_id, Some(pubkey), MandateOp::Pin)
    }

    /// `roaming.mandate.revoke / unrevoke`：吊销臂（data.node_id）。
    async fn roaming_mandate_revoke(
        &self,
        data: &serde_json::Value,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let workspace = require_workspace(ctx)?.to_string();
        let node_id = data
            .get("node_id")
            .and_then(|v| v.as_str())
            .ok_or("missing node_id")?;
        roaming_mandate_mutate_impl(&workspace, node_id, None, MandateOp::Revoke)
    }

    async fn roaming_mandate_unrevoke(
        &self,
        data: &serde_json::Value,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let workspace = require_workspace(ctx)?.to_string();
        let node_id = data
            .get("node_id")
            .and_then(|v| v.as_str())
            .ok_or("missing node_id")?;
        roaming_mandate_mutate_impl(&workspace, node_id, None, MandateOp::Unrevoke)
    }

    // QUIC 自建中继管理面已迁 handlers/quic.rs（与集群解耦：
    // quic.relay.* / quic.registry.members；零 Cluster 类型依赖）

    fn peers(&self, ctx: &RequestContext) -> Result<Option<serde_json::Value>, String> {
        let workspace = require_workspace(ctx)?;
        let path = peers_path(workspace);
        if !path.exists() {
            return Ok(Some(serde_json::json!({ "peers": [] })));
        }
        let content = nemesis_utils::fsutil::read_config_string(&path)
            .map_err(|e| format!("failed to read peers.toml: {}", e))?;

        Ok(Some(serde_json::json!({
            "peers": content,
            "format": "toml",
        })))
    }

    /// BUG-20261218-006：身份文件读取——缺席（路径不存在）回落空串（首装态），
    /// 其余读取错误上抛。
    fn read_identity_file(workspace: &str, file: &str) -> Result<String, String> {
        let path = crate::handlers::resolve_path(workspace, &format!("cluster/{file}"))?;
        if !path.exists() {
            return Ok(String::new());
        }
        crate::handlers::read_workspace_file(workspace, &format!("cluster/{file}"))
    }

    /// Read cluster persona files from workspace.
    fn identity_get_files(
        &self,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let workspace = require_workspace(ctx)?;
        // BUG-20261218-006：读失败 ≠ 文件缺席；identity_save_file 是整文件
        // 替换，以空串为底保存会抹掉真实身份文件（读不到现状就不许改）。
        let identity = Self::read_identity_file(workspace, "IDENTITY.md")?;
        let soul = Self::read_identity_file(workspace, "SOUL.md")?;
        Ok(Some(serde_json::json!({
            "identity": identity,
            "soul": soul,
        })))
    }

    /// Save a cluster persona file.
    fn identity_save_file(
        &self,
        data: &serde_json::Value,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let workspace = require_workspace(ctx)?;
        let file = data
            .get("file")
            .and_then(|v| v.as_str())
            .ok_or("missing 'file' field")?;
        let allowed = ["IDENTITY.md", "SOUL.md"];
        if !allowed.contains(&file) {
            return Err(format!(
                "file '{}' not allowed, must be one of: {}",
                file,
                allowed.join(", ")
            ));
        }
        let content = data
            .get("content")
            .and_then(|v| v.as_str())
            .ok_or("missing 'content' field")?;
        let path = crate::handlers::resolve_path(workspace, &format!("cluster/{}", file))?;
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        // 统一原子写入（节点身份关键文件）
        nemesis_utils::write_file_atomic(&path.to_string_lossy(), content.as_bytes(), 0o600)
            .map_err(|e| format!("failed to write {}: {e}", file))?;
        tracing::info!(file = %file, "[Cluster] Persona file saved");
        Ok(Some(serde_json::json!({"saved": true, "file": file})))
    }

    // Persona generation (JD / resume -> cluster node persona) -----------

    /// Generate a persona package from pasted JD/resume text via the LLM.
    /// Side-effect free; returns the package for dashboard preview/edit.
    async fn persona_generate(
        &self,
        data: &serde_json::Value,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let kind = data
            .get("kind")
            .and_then(|v| v.as_str())
            .ok_or("missing 'kind' (expected 'jd' or 'resume')")?;
        if kind != "jd" && kind != "resume" {
            return Err("kind must be 'jd' or 'resume'".into());
        }
        let text = data
            .get("text")
            .and_then(|v| v.as_str())
            .ok_or("missing 'text'")?;

        let provider = ctx
            .state
            .streaming_provider
            .as_ref()
            .ok_or("未配置 LLM 模型，请先在「模型」页添加一个模型")?;
        let model = ctx.state.model_name.lock().clone();

        // Tier gate: generation is a complex extraction+writing task; reject mini.
        let tier = Self::resolve_active_tier_for(ctx)?;
        if matches!(tier, nemesis_types::capability::ModelTier::Mini) {
            return Err(
                "当前模型能力档为 mini，人格生成需要 normal/big 档模型，请切换或升级模型后再试"
                    .into(),
            );
        }

        // `&Arc<dyn>` → `&dyn` 的强制转换 rustc 不接受（unsize 短路在 Arc 上），
        // 显式双重解引用拿到 `&dyn LLMProvider`。
        let pkg = cluster_persona_gen::generate_persona(&**provider, &model, kind, text, 2).await?;
        serde_json::to_value(&pkg)
            .map(Some)
            .map_err(|e| format!("serialize persona failed: {}", e))
    }

    /// Apply a (possibly user-edited) persona package: write the cluster persona
    /// files, update node identity (runtime + peers.toml), and best-effort
    /// reload the cluster so the new prompt takes effect now.
    fn persona_apply(
        &self,
        data: &serde_json::Value,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let mut pkg: cluster_persona_gen::PersonaPackage =
            serde_json::from_value(data.clone()).map_err(|e| format!("无效的人格包: {}", e))?;
        cluster_persona_gen::validate(&mut pkg)?;

        let workspace = require_workspace(ctx)?;

        // 1) Write the cluster persona files (IDENTITY + SOUL standard; EXPERTISE optional).
        Self::write_cluster_file(workspace, "IDENTITY.md", &pkg.identity_md)?;
        Self::write_cluster_file(workspace, "SOUL.md", &pkg.soul_md)?;
        if !pkg.expertise_md.trim().is_empty() {
            Self::write_cluster_file(workspace, "EXPERTISE.md", &pkg.expertise_md)?;
        } else {
            // BUG-20261106-031：生成人格 apply 是三件套整体替换语义——本次无
            // 知识库时清掉上一份人格的 EXPERTISE 残留，否则 B 端装配链路
            // （agent_factory D4「有则注入」无条件）会把旧知识库混进新身份的
            // prompt（前端无 EXPERTISE 编辑/删除入口，残留无从发现）。hire
            // 链路的「EXPERTISE 保守不动（决策 2）」是商店聘用语义（商店人格
            // 无 EXPERTISE 概念），与本入口不同族。
            let stale = crate::handlers::resolve_path(workspace, "cluster/EXPERTISE.md")?;
            if stale.exists() {
                // BUG-20261207-001：守卫 offload——韧性删除睡眠退避不堵 worker。
                nemesis_utils::blocking::run_off_worker(|| {
                    nemesis_utils::fsutil::remove_file_resilient(&stale)
                });
            }
        }

        // 2) Update node identity — runtime (immediate) + peers.toml [node] (persist).
        let cluster = require_cluster(ctx)?;
        cluster.set_node_name(&pkg.display_name);
        cluster.set_role(&pkg.role);
        cluster.set_category(&pkg.category);
        cluster.set_tags(pkg.tags.clone());
        Self::persist_peers_identity(workspace, &pkg)?;

        // 3) Best-effort reload so the new system prompt takes effect now.
        //    Only restart when the cluster is actually running — never start a
        //    stopped cluster just to apply a persona.
        let mut reloaded = false;
        let mut note = String::new();
        if let Some(svc) = ctx.state.cluster_service.as_ref() {
            let running = nemesis_services::bot_service::LifecycleService::is_running(svc.as_ref());
            if running {
                match svc.stop().and_then(|_| svc.start()) {
                    Ok(()) => reloaded = true,
                    Err(e) => {
                        tracing::warn!("[Cluster] persona-apply reload failed: {}", e);
                        note = format!("（重启集群以加载新人格失败：{e}，将在下次启动集群时生效）");
                    }
                }
            } else {
                note = "（集群当前未运行，新人格将在下次启动集群时生效）".to_string();
            }
        } else {
            note = "（集群服务不可用，新人格将在下次启动集群时生效）".to_string();
        }

        tracing::info!(name = %pkg.display_name, reloaded, "[Cluster] persona applied");
        Ok(Some(serde_json::json!({
            "applied": true,
            "reloaded": reloaded,
            "note": note,
            "node_name": pkg.node_name,
            "display_name": pkg.display_name,
        })))
    }

    fn resolve_active_tier_for(
        ctx: &RequestContext,
    ) -> Result<nemesis_types::capability::ModelTier, String> {
        let home = require_home(ctx)?;
        let cfg_path = Path::new(home).join("config.json");
        let cfg_text = nemesis_utils::fsutil::read_config_string(&cfg_path)
            .map_err(|e| format!("读取 config.json 失败: {}", e))?;
        let cfg: serde_json::Value =
            serde_json::from_str(&cfg_text).map_err(|e| format!("解析 config.json 失败: {}", e))?;
        let alias = ctx.state.model_name.lock().clone();
        Ok(nemesis_types::capability::resolve_active_tier(&cfg, &alias))
    }

    /// pub(crate)：persona.rs 的 shop.hire（集群聘用）复用同一原子写入入口。
    pub(crate) fn write_cluster_file(
        workspace: &str,
        file: &str,
        content: &str,
    ) -> Result<(), String> {
        let path = crate::handlers::resolve_path(workspace, &format!("cluster/{}", file))?;
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        // 统一原子写入（节点身份关键文件）
        nemesis_utils::write_file_atomic(&path.to_string_lossy(), content.as_bytes(), 0o600)
            .map_err(|e| format!("写入 cluster/{file} 失败: {e}"))?;
        Ok(())
    }

    fn persist_peers_identity(
        workspace: &str,
        pkg: &cluster_persona_gen::PersonaPackage,
    ) -> Result<(), String> {
        // 锁在 update_peers_node 事务入口内（与 node_update_identity 同一
        // 咽喉点，互不嵌套——persona_apply 未持锁直接进事务）。
        update_peers_node(workspace, |node| {
            node.name = pkg.display_name.clone();
            node.role = pkg.role.clone();
            node.category = pkg.category.clone();
            node.tags = pkg.tags.clone();
            Ok(())
        })
    }
}

// Formatting helpers

fn truncate_str(s: &str, max_len: usize) -> String {
    if s.len() <= max_len {
        return s.to_string();
    }
    // Find the largest byte position <= max_len that lands on a char boundary.
    let boundary = s
        .char_indices()
        .take_while(|(i, _)| *i <= max_len)
        .last()
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(0);
    if boundary == 0 || boundary > max_len {
        // Fallback: take only chars that fully fit
        let end = s
            .char_indices()
            .take_while(|(i, c)| *i + c.len_utf8() <= max_len)
            .last()
            .map(|(i, c)| i + c.len_utf8())
            .unwrap_or(0);
        format!("{}...", &s[..end])
    } else {
        format!("{}...", &s[..boundary])
    }
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{}B", bytes)
    } else if bytes < 1024 * 1024 {
        format!("{:.0}KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn format_ago(d: std::time::Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 {
        format!("{}s ago", secs)
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86400)
    }
}

// BUG-20261201-127：防火墙诊断文本判定抽纯函数。唯一生产消费点在
// cfg(windows) 的 check_platform_firewall Windows 臂内——非 Windows 平台
// 该臂被 cfg 掉，零调用方即 dead_code（BUG-20261201-137：CI Linux clippy
// exit 101）。解析逻辑纯文本、测试全平台可测，故不 cfg(windows) 门函数
// 本体（会杀掉 Linux 上的单测），而是镜像 parse_ufw_ports_allowed 的
// 精确豁免模式：非 Windows lib 构建允许 dead_code，测试消费不计入。

/// Windows 防火墙状态三态（[`parse_fw_state_output`] 输出）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
enum FwState {
    Enabled,
    Disabled,
    Unknown,
}

/// 解析 `netsh advfirewall show currentprofile state` 输出为防火墙状态。
///
/// 修复前缺陷（BUG-20261201-127）：`contains("ON")` 肯定词表——zh-CN
/// netsh 输出「状态 启用」不含 "ON"，恒判 false → 提前返回「防火墙未启用，
/// 不阻止流量」假 pass（本仓库主力环境就是中文 Windows：诊断页全绿而实际
/// 防火墙开着、规则缺失，集群互见失败且诊断说无问题）；netsh 命令本身失败
/// （被删/被 AV 拦）也 `unwrap_or(false)` 落同一假 pass。
///
/// 新语义（fail-safe 向「已启用」）：
/// - 输出缺席（命令失败）/ 空白 → [`FwState::Unknown`]；
/// - 含否定词（en `OFF` / zh-CN `禁用` / zh-TW `停用`）→ [`FwState::Disabled`]；
/// - 其余非空输出 → [`FwState::Enabled`]。
///
/// 漏语言词表时落 Enabled = 继续检查规则存在性，最坏多提示一次「规则缺失」
/// （假 fail 方向，安全侧）；绝不会像旧逻辑那样把未知语言/命令失败误报成
/// 「未启用」假 pass。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn parse_fw_state_output(output: Option<&str>) -> FwState {
    let Some(s) = output else {
        return FwState::Unknown;
    };
    let s = s.trim();
    if s.is_empty() {
        return FwState::Unknown;
    }
    const NEGATIVE: [&str; 3] = ["OFF", "禁用", "停用"];
    if NEGATIVE.iter().any(|w| s.contains(w)) {
        FwState::Disabled
    } else {
        FwState::Enabled
    }
}

/// 解析 `ufw status` 输出为 (udp 放行, tcp 放行)。
///
/// 修复前缺陷（BUG-20261201-127 横扫）：`|| stdout.contains("Anywhere")`
/// 兜底——任意一条全放行规则（如 `allow 22/tcp` 的规则行含 Anywhere 目标列）
/// 会让无关端口的 udp/tcp 双真假 pass（「已放行」而实际防火墙拦着）。移除
/// 兜底后只按 `<port>/<proto>` 精确匹配；范围规则（`8000:9000/udp`）不命中
/// = 假 fail 方向（多提示一次手动加规则），安全侧可接受。
// 消费点在 Linux ufw 臂（cfg(target_os = "linux")）；其余平台编译时只有
// 测试消费——精确豁免而非裸 allow（Linux 下真实消费，不许死代码别名）。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_ufw_ports_allowed(stdout: &str, udp_port: u16, tcp_port: u16) -> (bool, bool) {
    let udp_ok = stdout.contains(&format!("{udp_port}/udp"));
    let tcp_ok = stdout.contains(&format!("{tcp_port}/tcp"));
    (udp_ok, tcp_ok)
}

// Firewall diagnostics

impl ClusterHandler {
    /// Check network readiness for cluster discovery and RPC.
    async fn firewall_check(
        &self,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let (udp_port, tcp_port) = Self::read_cluster_ports(ctx);
        let mut tests = Vec::new();

        // Test 1: UDP bind
        let udp_bind_result = test_udp_bind(udp_port);
        tests.push(udp_bind_result.clone());

        // Test 2: SO_BROADCAST flag
        let broadcast_result = if udp_bind_result["pass"].as_bool().unwrap_or(false) {
            test_broadcast_flag()
        } else {
            serde_json::json!({ "name": "broadcast_flag", "pass": false, "detail": "跳过（UDP 绑定失败）" })
        };
        tests.push(broadcast_result.clone());

        // Test 3: Broadcast loopback (send to 255.255.255.255, receive back)
        let loopback_result = if broadcast_result["pass"].as_bool().unwrap_or(false) {
            test_broadcast_loopback()
        } else {
            serde_json::json!({ "name": "broadcast_loopback", "pass": false, "detail": "跳过（广播标志不可用）" })
        };
        tests.push(loopback_result);

        // Test 4: TCP bind
        let tcp_result = test_tcp_bind(tcp_port);
        tests.push(tcp_result);

        // Test 5: Platform firewall status
        // BUG-20261125-063：netsh/ufw/iptables/pfctl 是百毫秒~秒级外部命令，
        // async 上下文直调会卡死 tokio worker（BUG-20261118-172 同族纪律：
        // 外呼不占 worker），移 spawn_blocking。JoinError（下游 panic）按
        // 该项失败落账，不让整个探测面消失。
        let fw_result =
            tokio::task::spawn_blocking(move || check_platform_firewall(udp_port, tcp_port))
                .await
                .unwrap_or_else(|e| {
                    serde_json::json!({
                        "name": "platform_firewall",
                        "pass": false,
                        "detail": format!("防火墙探测任务失败: {e}"),
                    })
                });
        tests.push(fw_result);

        let all_pass = tests.iter().all(|t| t["pass"].as_bool().unwrap_or(false));

        let platform = if cfg!(target_os = "windows") {
            "windows"
        } else if cfg!(target_os = "linux") {
            "linux"
        } else if cfg!(target_os = "macos") {
            "macos"
        } else {
            "other"
        };

        Ok(Some(serde_json::json!({
            "udp_port": udp_port,
            "tcp_port": tcp_port,
            "platform": platform,
            "tests": tests,
            "all_pass": all_pass,
        })))
    }

    /// Add firewall rules for cluster ports.
    async fn firewall_add_rules(
        &self,
        data: &serde_json::Value,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let (default_udp, default_tcp) = Self::read_cluster_ports(ctx);
        // 端口校验在 u64 域先做再 cast（config_save 同款习语）：先 `as u16`
        // 会把 65537 回绕成 1、70000 回绕成 4464，恰好绕过 `== 0` 闸——
        // 文案承诺 1-65535 但实现只拦 wrap-to-zero。
        // 在场但非 u64（负数/小数/字符串）= 拒绝而非静默回落默认端口。
        let parse_port = |key: &str, default: u16| -> Result<u64, String> {
            match data.get(key) {
                None => Ok(default as u64),
                Some(v) => v
                    .as_u64()
                    .filter(|p| (1..=65535).contains(p))
                    .ok_or_else(|| "端口范围无效 (1-65535)".to_string()),
            }
        };
        let udp_port = parse_port("udp_port", default_udp)?;
        let tcp_port = parse_port("tcp_port", default_tcp)?;

        // BUG-20261125-063：netsh add / ufw / iptables 是秒级外部命令（UAC
        // 臂 ShellExecuteW 本就不等待），async 上下文直调卡死 tokio worker，
        // 移 spawn_blocking（BUG-20261118-172 同族纪律）。
        tokio::task::spawn_blocking(move || {
            add_platform_firewall_rules(udp_port as u16, tcp_port as u16)
        })
        .await
        .map_err(|e| format!("防火墙规则任务失败: {e}"))?
    }

    /// Read cluster ports from config file, fallback to defaults.
    fn read_cluster_ports(ctx: &RequestContext) -> (u16, u16) {
        let default_udp = 11949u16;
        let default_tcp = 21949u16;

        let Ok(workspace) = require_workspace(ctx) else {
            return (default_udp, default_tcp);
        };
        let path = cluster_config_path(workspace);
        let Ok(content) = nemesis_utils::fsutil::read_config_string(&path) else {
            return (default_udp, default_tcp);
        };
        let cfg: serde_json::Value = match serde_json::from_str(&content) {
            Ok(v) => v,
            Err(_) => return (default_udp, default_tcp),
        };

        // 防御闸：手改 config 超 u16 域时回默认端口而非回绕成小端口
        // （类型化装载对超界值本就解析失败，此处兜底净态；0 保持透传，
        // 由 add_rules 的范围闸如实报错）。
        let udp = cfg
            .get("port")
            .and_then(|v| v.as_u64())
            .filter(|p| *p <= u16::MAX as u64)
            .map(|p| p as u16)
            .unwrap_or(default_udp);
        let tcp = cfg
            .get("rpc_port")
            .and_then(|v| v.as_u64())
            .filter(|p| *p <= u16::MAX as u64)
            .map(|p| p as u16)
            .unwrap_or(default_tcp);
        (udp, tcp)
    }
}

// Individual test functions

fn test_udp_bind(port: u16) -> serde_json::Value {
    match std::net::UdpSocket::bind(format!("0.0.0.0:{}", port)) {
        Ok(_) => serde_json::json!({
            "name": "udp_bind",
            "pass": true,
            "detail": format!("UDP {} 端口绑定成功", port)
        }),
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            serde_json::json!({
                "name": "udp_bind",
                "pass": true,
                "detail": format!("UDP {} 端口已被集群占用", port)
            })
        }
        Err(e) => serde_json::json!({
            "name": "udp_bind",
            "pass": false,
            "detail": format!("UDP {} 绑定失败: {}", port, e)
        }),
    }
}

fn test_broadcast_flag() -> serde_json::Value {
    match std::net::UdpSocket::bind("0.0.0.0:0") {
        Ok(socket) => match socket.set_broadcast(true) {
            Ok(_) => serde_json::json!({
                "name": "broadcast_flag",
                "pass": true,
                "detail": "SO_BROADCAST 设置成功"
            }),
            Err(e) => serde_json::json!({
                "name": "broadcast_flag",
                "pass": false,
                "detail": format!("设置广播标志失败: {}", e)
            }),
        },
        Err(e) => serde_json::json!({
            "name": "broadcast_flag",
            "pass": false,
            "detail": format!("创建测试套接字失败: {}", e)
        }),
    }
}

fn test_broadcast_loopback() -> serde_json::Value {
    use std::net::UdpSocket;
    use std::time::Duration;

    // Bind receiver on a random port
    let receiver = match UdpSocket::bind("0.0.0.0:0") {
        Ok(s) => s,
        Err(e) => {
            return serde_json::json!({
                "name": "broadcast_loopback",
                "pass": false,
                "detail": format!("绑定接收套接字失败: {}", e)
            });
        }
    };
    receiver.set_broadcast(true).ok();
    let recv_port = match receiver.local_addr() {
        Ok(a) => a.port(),
        Err(e) => {
            return serde_json::json!({
                "name": "broadcast_loopback",
                "pass": false,
                "detail": format!("获取接收端口失败: {}", e)
            });
        }
    };
    receiver.set_read_timeout(Some(Duration::from_secs(2))).ok();

    // Bind sender on a different random port
    let sender = match UdpSocket::bind("0.0.0.0:0") {
        Ok(s) => s,
        Err(e) => {
            return serde_json::json!({
                "name": "broadcast_loopback",
                "pass": false,
                "detail": format!("绑定发送套接字失败: {}", e)
            });
        }
    };
    sender.set_broadcast(true).ok();

    let test_payload = b"NEMESIS_FIREWALL_TEST";
    let broadcast_addr = format!("255.255.255.255:{}", recv_port);

    if let Err(e) = sender.send_to(test_payload, &broadcast_addr) {
        return serde_json::json!({
            "name": "broadcast_loopback",
            "pass": false,
            "detail": format!("广播发送失败: {}", e)
        });
    }

    let mut buf = [0u8; 64];
    match receiver.recv_from(&mut buf) {
        Ok((n, _)) if &buf[..n] == test_payload => serde_json::json!({
            "name": "broadcast_loopback",
            "pass": true,
            "detail": "广播回环成功"
        }),
        Ok(_) => serde_json::json!({
            "name": "broadcast_loopback",
            "pass": false,
            "detail": "收到数据但不匹配"
        }),
        Err(e)
            if e.kind() == std::io::ErrorKind::TimedOut
                || e.kind() == std::io::ErrorKind::WouldBlock =>
        {
            serde_json::json!({
                "name": "broadcast_loopback",
                "pass": false,
                "detail": "广播回环超时（可能被防火墙阻止）"
            })
        }
        Err(e) => serde_json::json!({
            "name": "broadcast_loopback",
            "pass": false,
            "detail": format!("接收失败: {}", e)
        }),
    }
}

fn test_tcp_bind(port: u16) -> serde_json::Value {
    match std::net::TcpListener::bind(format!("0.0.0.0:{}", port)) {
        Ok(_) => serde_json::json!({
            "name": "tcp_bind",
            "pass": true,
            "detail": format!("TCP {} 端口绑定成功", port)
        }),
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            serde_json::json!({
                "name": "tcp_bind",
                "pass": true,
                "detail": format!("TCP {} 端口已被集群占用", port)
            })
        }
        Err(e) => serde_json::json!({
            "name": "tcp_bind",
            "pass": false,
            "detail": format!("TCP {} 绑定失败: {}", port, e)
        }),
    }
}

// Platform-specific firewall check

/// 黑窗根修：netsh 是 console 程序，gateway（release windows
/// 子系统，无 console）下默认 flags 每次防火墙探测/加规则闪黑窗。本文件
/// 全部 netsh spawn 走此构造器，单点收口。
#[cfg(target_os = "windows")]
fn netsh_cmd() -> std::process::Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut c = std::process::Command::new("netsh");
    c.creation_flags(CREATE_NO_WINDOW);
    c
}

#[cfg(target_os = "windows")]
fn check_platform_firewall(udp_port: u16, tcp_port: u16) -> serde_json::Value {
    // BUG-20261201-127：状态判定走 parse_fw_state_output（语言词表
    // fail-safe + 命令失败 Unknown），不再 contains("ON") 假 pass。
    let fw_raw = netsh_cmd()
        .args(["advfirewall", "show", "currentprofile", "state"])
        .output()
        .ok()
        .map(|o| nemesis_utils::child_decode::decode_child_output(&o.stdout).to_string());
    let fw_state = parse_fw_state_output(fw_raw.as_deref());

    // Check if rules already exist
    let udp_rule_exists = netsh_cmd()
        .args([
            "advfirewall",
            "firewall",
            "show",
            "rule",
            "name=NemesisBot Discovery",
        ])
        .output()
        .ok()
        .map(|o| o.status.success())
        .unwrap_or(false);

    let tcp_rule_exists = netsh_cmd()
        .args([
            "advfirewall",
            "firewall",
            "show",
            "rule",
            "name=NemesisBot RPC",
        ])
        .output()
        .ok()
        .map(|o| o.status.success())
        .unwrap_or(false);

    if fw_state == FwState::Disabled {
        return serde_json::json!({
            "name": "firewall_status",
            "pass": true,
            "detail": "Windows 防火墙未启用，不阻止流量"
        });
    }
    // Enabled / Unknown 都继续查规则：Unknown（netsh 失败或未知语言）按
    // 「已启用」处理——最坏多提示一次规则缺失（安全侧），绝不假 pass。

    if udp_rule_exists && tcp_rule_exists {
        serde_json::json!({
            "name": "firewall_status",
            "pass": true,
            "detail": format!("Windows 防火墙已启用，NemesisBot 规则已存在 (UDP {} + TCP {})", udp_port, tcp_port)
        })
    } else {
        let missing = match (udp_rule_exists, tcp_rule_exists) {
            (false, false) => "UDP 和 TCP 规则均缺失",
            (false, true) => "UDP 规则缺失",
            (true, false) => "TCP 规则缺失",
            _ => unreachable!(),
        };
        serde_json::json!({
            "name": "firewall_status",
            "pass": false,
            "detail": format!("Windows 防火墙已启用，{}", missing)
        })
    }
}

#[cfg(target_os = "linux")]
fn check_platform_firewall(udp_port: u16, tcp_port: u16) -> serde_json::Value {
    // Try ufw first
    let ufw_output = std::process::Command::new("ufw")
        .arg("status")
        .output()
        .ok();

    if let Some(output) = ufw_output
        && output.status.success()
    {
        let stdout = nemesis_utils::child_decode::decode_child_output(&output.stdout);
        if stdout.contains("inactive") {
            return serde_json::json!({
                "name": "firewall_status",
                "pass": true,
                "detail": "UFW 防火墙未启用，不阻止流量"
            });
        }
        // UFW is active — check if ports are allowed.
        // BUG-20261201-127 横扫：`Anywhere` 兜底移除（任意一条全放行规则
        // 会让无关端口双真假 pass），判定收进纯函数全平台可测。
        let (udp_ok, tcp_ok) = parse_ufw_ports_allowed(&stdout, udp_port, tcp_port);
        if udp_ok && tcp_ok {
            return serde_json::json!({
                "name": "firewall_status",
                "pass": true,
                "detail": format!("UFW 已启用，端口 UDP {} 和 TCP {} 已放行", udp_port, tcp_port)
            });
        } else {
            return serde_json::json!({
                "name": "firewall_status",
                "pass": false,
                "detail": format!("UFW 已启用，但端口 UDP {} 或 TCP {} 未放行", udp_port, tcp_port)
            });
        }
    }

    // Fallback: check iptables
    let ipt_output = std::process::Command::new("iptables")
        .args(["-L", "INPUT", "-n"])
        .output()
        .ok();

    if let Some(output) = ipt_output
        && output.status.success()
    {
        let stdout = nemesis_utils::child_decode::decode_child_output(&output.stdout);
        let policy_accept = stdout.contains("Chain INPUT (policy ACCEPT)");
        let udp_ok = stdout.contains(&format!("dpt:{}", udp_port));
        let tcp_ok = stdout.contains(&format!("dpt:{}", tcp_port));
        if policy_accept && !stdout.contains("REJECT") && !stdout.contains("DROP") {
            return serde_json::json!({
                "name": "firewall_status",
                "pass": true,
                "detail": "iptables 默认策略 ACCEPT，不阻止流量"
            });
        }
        if udp_ok && tcp_ok {
            return serde_json::json!({
                "name": "firewall_status",
                "pass": true,
                "detail": format!("iptables 已放行端口 UDP {} 和 TCP {}", udp_port, tcp_port)
            });
        }
        return serde_json::json!({
            "name": "firewall_status",
            "pass": false,
            "detail": format!("iptables 可能阻止端口 UDP {} 或 TCP {}", udp_port, tcp_port)
        });
    }

    serde_json::json!({
        "name": "firewall_status",
        "pass": true,
        "detail": "未检测到防火墙（ufw/iptables 不可用）"
    })
}

#[cfg(target_os = "macos")]
fn check_platform_firewall(_udp_port: u16, _tcp_port: u16) -> serde_json::Value {
    let output = std::process::Command::new("pfctl")
        .args(&["-s", "info"])
        .output()
        .ok();

    match output {
        Some(o) if o.status.success() => {
            let stdout = nemesis_utils::child_decode::decode_child_output(&o.stdout);
            if stdout.contains("Enabled") {
                serde_json::json!({
                    "name": "firewall_status",
                    "pass": true,
                    "detail": "macOS pf 已启用，但通常不阻止局域网流量"
                })
            } else {
                serde_json::json!({
                    "name": "firewall_status",
                    "pass": true,
                    "detail": "macOS pf 未启用"
                })
            }
        }
        _ => serde_json::json!({
            "name": "firewall_status",
            "pass": true,
            "detail": "macOS pf 状态未知（可能需要 sudo）"
        }),
    }
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
fn check_platform_firewall(_udp_port: u16, _tcp_port: u16) -> serde_json::Value {
    serde_json::json!({
        "name": "firewall_status",
        "pass": true,
        "detail": "当前平台不支持防火墙检测"
    })
}

// Platform-specific firewall rule addition

/// Windows: UAC elevation via ShellExecuteW with "runas" verb.
/// Fire-and-forget — returns immediately after triggering the UAC prompt.
#[cfg(target_os = "windows")]
fn spawn_elevated(exe: &str, args: &str) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    let verb: Vec<u16> = OsStr::new("runas")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let file: Vec<u16> = OsStr::new(exe)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let params: Vec<u16> = OsStr::new(args)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: isize,
            lpverb: *const u16,
            lpfile: *const u16,
            lpparameters: *const u16,
            lpdirectory: *const u16,
            nshowcmd: i32,
        ) -> isize;
    }
    const SW_SHOWNORMAL: i32 = 1;

    unsafe {
        let ret = ShellExecuteW(
            0,
            verb.as_ptr(),
            file.as_ptr(),
            params.as_ptr(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        );
        // ShellExecuteW returns > 32 on success
        if ret <= 32 {
            return Err(format!("ShellExecuteW runas 失败 (code: {})", ret));
        }
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn add_platform_firewall_rules(
    udp_port: u16,
    tcp_port: u16,
) -> Result<Option<serde_json::Value>, String> {
    let manual_udp = format!(
        "netsh advfirewall firewall add rule name=\"NemesisBot Discovery\" dir=in action=allow protocol=UDP localport={} profile=any",
        udp_port
    );
    let manual_tcp = format!(
        "netsh advfirewall firewall add rule name=\"NemesisBot RPC\" dir=in action=allow protocol=TCP localport={} profile=any",
        tcp_port
    );

    // Step 1: Try direct execution (succeeds if already running as admin)
    let udp_ok = netsh_cmd()
        .args([
            "advfirewall",
            "firewall",
            "add",
            "rule",
            "name=NemesisBot Discovery",
            "dir=in",
            "action=allow",
            "protocol=UDP",
            &format!("localport={}", udp_port),
            "profile=any",
        ])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);

    let tcp_ok = netsh_cmd()
        .args([
            "advfirewall",
            "firewall",
            "add",
            "rule",
            "name=NemesisBot RPC",
            "dir=in",
            "action=allow",
            "protocol=TCP",
            &format!("localport={}", tcp_port),
            "profile=any",
        ])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);

    if udp_ok && tcp_ok {
        return Ok(Some(serde_json::json!({
            "success": true,
            "udp_rule_added": true,
            "tcp_rule_added": true,
            "message": format!("防火墙规则已添加：UDP {} + TCP {}", udp_port, tcp_port),
            "permission_denied": false,
        })));
    }

    // Step 2: Direct execution failed — elevate via ShellExecuteW "runas".
    // netsh outputs errors to stdout, not stderr, so keyword detection is unreliable.
    // Always try UAC elevation as fallback.
    let exe_path = std::env::current_exe().map_err(|e| format!("无法获取当前程序路径: {}", e))?;
    let exe_str = exe_path.to_str().ok_or("程序路径包含非法字符")?;
    let args = format!(
        "cluster firewall add --udp-port {} --tcp-port {}",
        udp_port, tcp_port
    );

    match spawn_elevated(exe_str, &args) {
        Ok(()) => Ok(Some(serde_json::json!({
            "success": false,
            "udp_rule_added": false,
            "tcp_rule_added": false,
            "message": "已弹出 UAC 提权请求，请在弹窗中确认。添加完成后请重新检测网络。".to_string(),
            "permission_denied": false,
            "uac_triggered": true,
            "manual_commands": [manual_udp, manual_tcp],
            "platform_hint": "如果未看到 UAC 弹窗，请手动执行以下命令",
        }))),
        Err(e) => Ok(Some(serde_json::json!({
            "success": false,
            "udp_rule_added": false,
            "tcp_rule_added": false,
            "message": format!("无法启动 UAC 提权: {}", e),
            "permission_denied": true,
            "manual_commands": [manual_udp, manual_tcp],
            "platform_hint": "以管理员身份手动执行以下命令",
        }))),
    }
}

#[cfg(target_os = "linux")]
fn add_platform_firewall_rules(
    udp_port: u16,
    tcp_port: u16,
) -> Result<Option<serde_json::Value>, String> {
    // Try ufw first
    let ufw_exists = std::process::Command::new("which")
        .arg("ufw")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);

    if ufw_exists {
        let udp_result = std::process::Command::new("ufw")
            .arg("allow")
            .arg(format!("{}/udp", udp_port))
            .output();
        let tcp_result = std::process::Command::new("ufw")
            .arg("allow")
            .arg(format!("{}/tcp", tcp_port))
            .output();

        let udp_ok = udp_result
            .as_ref()
            .map(|o| o.status.success())
            .unwrap_or(false);
        let tcp_ok = tcp_result
            .as_ref()
            .map(|o| o.status.success())
            .unwrap_or(false);

        if udp_ok && tcp_ok {
            return Ok(Some(serde_json::json!({
                "success": true,
                "udp_rule_added": true,
                "tcp_rule_added": true,
                "message": format!("UFW 规则已添加：UDP {} + TCP {}", udp_port, tcp_port),
                "permission_denied": false,
            })));
        }
    }

    // Fallback: iptables
    let udp_result = std::process::Command::new("iptables")
        .args([
            "-I",
            "INPUT",
            "-p",
            "udp",
            "--dport",
            &udp_port.to_string(),
            "-j",
            "ACCEPT",
        ])
        .output();
    let tcp_result = std::process::Command::new("iptables")
        .args([
            "-I",
            "INPUT",
            "-p",
            "tcp",
            "--dport",
            &tcp_port.to_string(),
            "-j",
            "ACCEPT",
        ])
        .output();

    let udp_ok = udp_result
        .as_ref()
        .map(|o| o.status.success())
        .unwrap_or(false);
    let tcp_ok = tcp_result
        .as_ref()
        .map(|o| o.status.success())
        .unwrap_or(false);

    if udp_ok && tcp_ok {
        return Ok(Some(serde_json::json!({
            "success": true,
            "udp_rule_added": true,
            "tcp_rule_added": true,
            "message": format!("iptables 规则已添加：UDP {} + TCP {}", udp_port, tcp_port),
            "permission_denied": false,
        })));
    }

    // Both failed — return manual commands
    let manual_udp = if ufw_exists {
        format!("sudo ufw allow {}/udp", udp_port)
    } else {
        format!(
            "sudo iptables -I INPUT -p udp --dport {} -j ACCEPT",
            udp_port
        )
    };
    let manual_tcp = if ufw_exists {
        format!("sudo ufw allow {}/tcp", tcp_port)
    } else {
        format!(
            "sudo iptables -I INPUT -p tcp --dport {} -j ACCEPT",
            tcp_port
        )
    };

    Ok(Some(serde_json::json!({
        "success": false,
        "udp_rule_added": false,
        "tcp_rule_added": false,
        "message": "权限不足，无法添加防火墙规则".to_string(),
        "permission_denied": true,
        "manual_commands": [manual_udp, manual_tcp],
        "platform_hint": "使用 sudo 运行 NemesisBot",
    })))
}

#[cfg(target_os = "macos")]
fn add_platform_firewall_rules(
    _udp_port: u16,
    _tcp_port: u16,
) -> Result<Option<serde_json::Value>, String> {
    Ok(Some(serde_json::json!({
        "success": false,
        "udp_rule_added": false,
        "tcp_rule_added": false,
        "message": "macOS pf 通常不阻止局域网流量，无需手动添加规则",
        "permission_denied": false,
        "manual_commands": [],
        "platform_hint": "如需配置，请编辑 /etc/pf.conf",
    })))
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
fn add_platform_firewall_rules(
    _udp_port: u16,
    _tcp_port: u16,
) -> Result<Option<serde_json::Value>, String> {
    Err("当前平台不支持防火墙规则管理".to_string())
}

#[cfg(test)]
mod tests;

// AGT 覆盖率批次：接口面 / persist_peers_identity 全新臂 /
// estop 冻结门 / firewall 结构与端口校验 / config.save 目录占位失败 /
// tasks.list 空聚合与 duration Null / tasks.detail 终态标签 / pair 拒连快败。
#[cfg(test)]
mod agt_tests;

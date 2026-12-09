//! 集群执行面 backend（混源计划 B1.3 套壳 → B1.4 五闸合一接真）。
//!
//! **cfg 纪律**：本文件整体挂 `#[cfg(feature = "cluster")]`——这是外围
//! 真实环境件（计划 §一外围层：ClusterBackend = 现集群 RPC 臂包装），
//! 引用 nemesis-cluster 类型必然随 feature 进出；核心编排层
//! （execution_backend.rs + dispatch_issue_*）零 cfg 的拍板不受影响
//! （backend 缺席 = 候选池少一族，不是编排层消失）。B2.3 真实 backend
//! 注册移到 bot 装配层时本文件随迁。
//!
//! **职责面（B1.4 ①②⑤ 收编后）**：
//! - `declares()` 投影在线节点（复用
//!   [`super::dispatch::project_dispatch_candidates`] 统一定义——matcher
//!   消费同一投影零漂移）；
//! - `begin()` = submit_peer_chat 任务注册（纯内存铸造 task_id +
//!   TaskManager 挂账，**零副作用面**——基线推送与 wire 发车都在
//!   [`ExecutionBackend::submit`]）；
//! - `submit()` = 档案基线前置推送（有项目单时，失败自行 fail_task 清理、
//!   返回 Err = 发车失败任务从未开始）→ peer_chat wire 载荷组装 →
//!   RPC 30s ACK 漏斗（tokio spawn fire-and-forget）。
//! - 送达失败统一收账：经核心漏斗②臂（`handle_send_failure`）。
//! - `status()` = RPC client 就绪问询（收编原 dispatch_issue_core 的
//!   启动窗口预检——无 client = 本轮不派，fail-fast）；
//! - `max_inflight()` = worker_max_inflight config 读数（B1.4 ④）。

use std::sync::{Arc, OnceLock};

use super::{
    BackendAdmission, BackendCandidate, DispatchRequest, ExecutionBackend,
    dispatch::{handle_send_failure, live_board_config, project_dispatch_candidates},
};

// ---------------------------------------------------------------------------
// ① 档案基线下发族（B1.5b 裁定：backend 能力化——随集群外围件住本文件；
// 原 dispatch.rs 槽族整迁，语义零变更。类型携带 nemesis-cluster 传输句柄，
// 与本文件的 cfg 纪律同界）
// ---------------------------------------------------------------------------

// BaselinePusher 走模块级 OnceLock 而非 AppState 字段（PARENT_REVIEW_HOOK
// 同款理由：AppState 全库字面构造测试点太多，加字段是断点级改动）。
// gateway 装配时注册；未注册（单测/极简装配）= 派发走既有无基线管线，
// 存量项目（无 directory）同样不参与——两条边界与 goal §/ 一致。

/// 派发基线推送器：既有分块传输通路（transfer.begin/chunk/end，AEAD 鉴权）
/// + 护栏现读 provider（gateway 30s 热刷新循环注入的 cell）。
pub struct BaselinePusher {
    pub transport: Arc<dyn nemesis_cluster::outbox::TransferTransport>,
    pub source_node_id: String,
    pub max_bytes: Box<dyn Fn() -> u64 + Send + Sync>,
}

static BASELINE_PUSHER: OnceLock<Arc<BaselinePusher>> = OnceLock::new();

/// 装配基线推送器（gateway 启动期调用一次；重复装配 = 保留首份并返回
/// false——推送器不可变，语义安全）。
pub fn install_baseline_pusher(pusher: Arc<BaselinePusher>) -> bool {
    BASELINE_PUSHER.set(pusher).is_ok()
}

/// 派发基线下发。项目档案仓库幂等 ensure → HEAD 树导出 staging →
/// 分块推给 worker（对端收件箱 `<workspace>/cluster/inbox/<task_id>/`）。
/// B1.4 ① 收编：调用方从 `issue` 对象改为直接传 `project_id`——本函数
/// 的全部生产消费点已迁入 `ClusterExecutionBackend::submit`（档案基线
/// 前置推送，backend 自管），核心编排不再直呼。保留 `pub(super)` 供
/// 单测直测管线分支。
/// 返回 `Ok(Some(commit))` = 档案管线派发（基线已落地并记账）；
/// `Ok(None)` = 非档案管线（推送器未装配 / 单未绑项目 / 存量项目无
/// directory），走既有无基线路径；`Err` = 诚实弃派（调用方清理）。
///
/// **版本混布停车**（goal 边界②）：旧 worker 无 transfer handler，begin
/// RPC 得 "no handler" error 帧 → 本函数 Err → 派发诚实停车，提示升级。
///
/// 同步桥：dispatch_issue_core 是 sync（fire_autopilot/auto_dispatch_* /
/// dispatch_subissue_auto 同步链直通 cron，async 化是断点级改动），推送
/// 用 block_in_place 桥（adapters 先例；仅推送器已装配的生产路径到达，
/// 单测不装配零波及）。
pub(super) fn push_dispatch_baseline(
    store: &Arc<nemesis_board::BoardStore>,
    project_id: Option<i64>,
    task_id: &str,
    target: &str,
) -> Result<Option<String>, String> {
    let Some(pusher) = BASELINE_PUSHER.get() else {
        return Ok(None);
    };
    let Some(project_id) = project_id else {
        return Ok(None);
    };
    let project = store.get_project(project_id)?;
    let Some(dir) = project.directory.as_ref() else {
        return Ok(None);
    };
    let root = std::path::PathBuf::from(dir);
    // 幂等 ensure（部署后首次派发补 init + 对现有内容首 commit）。
    nemesis_board::git_repo::ensure_repo(&root)?;
    // BUG 2026-12-05 基线空树：登记建仓（archive.rs ensure_git_baseline）
    // 先于工作集文件写入执行时首 commit 是空树（此刻在场件只有投影件，
    // 全被 .gitignore 排除）——直接读 HEAD 的话，登记后写入的文件（测试
    // 预置基线/用户建单后放的项目文件）永不进基线：导出空树 →
    // NothingToSend → worker 空工作副本开跑（edit_file File not found）。
    // 派发基线 = **当下工作集**：先落定再读（tree 无变化 = no-op 不产空
    // commit，合并后重复派发幂等零提交）。
    nemesis_board::git_repo::commit_worktree(
        &root,
        &format!("dispatch baseline: 派发前工作集落定（task {task_id}）"),
    )?;
    let commit = nemesis_board::git_repo::head_commit_hex(&root)?
        .ok_or_else(|| "项目仓库无 HEAD commit（空仓库且 init commit 失败？）".to_string())?;
    // HEAD 树导出临时 staging（推送完即删；task 级一次性目录）。
    let staging = std::env::temp_dir().join(format!(
        "nmb-baseline-{}",
        nemesis_cluster::transfer::sanitize_transfer_id(task_id)
    ));
    // BUG-20261207-001：导出+失败臂清理守卫 offload——git2 同步导出（内
    // 含 remove_dir_all_retry）与韧性删除睡眠退避不堵 async dispatch worker。
    let export = nemesis_utils::blocking::run_off_worker(|| {
        nemesis_board::git_repo::export_head_tree(&root, &staging)
    });
    if let Err(e) = export {
        nemesis_utils::blocking::run_off_worker(|| {
            nemesis_utils::fsutil::remove_dir_all_resilient(&staging)
        });
        return Err(format!("基线导出失败: {e}"));
    }
    tracing::info!(
        task_id = %task_id,
        target = %target,
        baseline = %commit,
        "[Board] 基线下发开始（E2 分块传输）"
    );
    let pushed = tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async {
            nemesis_cluster::outbox::push_transfer_dir(
                pusher.transport.as_ref(),
                target,
                task_id,
                nemesis_cluster::transfer::TRANSFER_KIND_PROJECT_BASELINE,
                &pusher.source_node_id,
                &staging,
                (pusher.max_bytes)(),
            )
            .await
        })
    });
    // BUG-20261207-001：staging 清理守卫 offload（韧性删除睡眠退避）。
    nemesis_utils::blocking::run_off_worker(|| {
        nemesis_utils::fsutil::remove_dir_all_resilient(&staging)
    });
    match pushed {
        // 空仓库/空树 = NothingToSend：worker 收 `_baseline_commit` 后按空
        // 基线开跑（goal 空集宽容），基线行照记（管线归属不变）。
        Ok(nemesis_cluster::outbox::PushDirOutcome::Delivered)
        | Ok(nemesis_cluster::outbox::PushDirOutcome::NothingToSend) => {
            store.set_dispatch_baseline(task_id, &commit)?;
            tracing::info!(
                task_id = %task_id,
                target = %target,
                baseline = %commit,
                "[Board] 基线下发完成"
            );
            Ok(Some(commit))
        }
        Ok(nemesis_cluster::outbox::PushDirOutcome::Overlimit { total_bytes, limit }) => {
            Err(format!(
                "基线快照 {total_bytes} 字节超护栏 {limit}（board.archive.max_transfer_bytes）——诚实弃派，不截断"
            ))
        }
        Err(e) => Err(if e.contains("no handler") || e.contains("未知") {
            format!("{e}（对端不支持档案基线传输——worker 版本过旧，请升级 worker 后重派）")
        } else {
            e
        }),
    }
}

/// 集群 RPC 臂的 backend 门面：持有 Cluster 句柄 + BoardStore 句柄
/// （submit Err 臂的漏斗②收账 / 基线推送的档案管线归属查询都要 store
/// ——backend 自持，核心只传请求不传环境）。
pub struct ClusterExecutionBackend {
    cluster: Arc<nemesis_cluster::cluster::Cluster>,
    board_store: Arc<nemesis_board::BoardStore>,
}

impl ClusterExecutionBackend {
    /// 生产构造（B1.4：store 随装配注入——post_agent 装配点持有
    /// board_store，两件套一起给 backend）。
    pub fn new_with_store(
        cluster: Arc<nemesis_cluster::cluster::Cluster>,
        board_store: Arc<nemesis_board::BoardStore>,
    ) -> Self {
        Self {
            cluster,
            board_store,
        }
    }
}

impl ExecutionBackend for ClusterExecutionBackend {
    fn id(&self) -> &str {
        "cluster"
    }

    /// 候选池投影 = 集群在线节点。数据源与现网自动派发
    /// （rank_dispatch_candidates / 兜底松弛排序）完全同一投影函数
    /// （tags ∪ category / professions / tier / runtime_backend 全链
    /// 落注册表后原样透传）——B2.2 选择器合并混源池时与现网零漂移。
    fn declares(&self) -> Vec<BackendCandidate> {
        project_dispatch_candidates(&self.cluster)
    }

    /// 逐请求承接闸：`self` 是 local backend 的域，集群不承接；其余
    /// 目标承接（显式指定目标可能不在 declares 池内——离线节点——但
    /// 承接语义仍成立，不可达性由 status/canonical 判定链诚实报错）。
    fn can_run(&self, req: &DispatchRequest) -> Result<bool, String> {
        Ok(!req.target.eq_ignore_ascii_case("self"))
    }

    /// 容量问询（B1.4 ④ 收编）：worker_max_inflight config 读数——
    /// config 缺席 = 1（旧 unwrap_or(1) 兜底）；0/负数 = 不限（投影
    /// None，与「0 = 不限」惯例一致）。
    fn max_inflight(&self, _node_id: &str) -> Option<u32> {
        let cap = live_board_config()
            .map(|c| c.worker_max_inflight)
            .unwrap_or(1);
        u32::try_from(cap).ok().filter(|&c| c > 0)
    }

    /// file: 锚点可达能力（B1.4 ③ 收编）：目标是**本节点**（id 或名称，
    /// 大小写不敏感）→ 同一 workspace 锚点合法；远端节点 = 拒绝（锚点
    /// 在派发端 workspace 解析实核，远端交付不在派发端盘面）。原
    /// dispatch.rs 拓扑闸的本节点谓词自此收编进 backend 能力面。
    fn supports_file_anchor(&self, node_id: &str) -> bool {
        let id = self.cluster.node_id();
        let name = self.cluster.node_name();
        node_id.eq_ignore_ascii_case(id) || node_id.eq_ignore_ascii_case(&name)
    }

    /// 受理第一段：submit_peer_chat 任务注册（与 dashboard peer_chat 同
    /// 契约）——纯内存铸造 task_id + TaskManager 挂账（tasks.rs 注册面
    /// sync 安全），**零副作用面**。worker 端会话键 =
    /// cluster_rpc:{source}/board:{number}：同 issue 多次派发收敛到同一
    /// worker 会话（上下文延续）。Err = 未受理（`?` 语义，与原
    /// submit_peer_chat Err 臂逐位对齐）。
    fn begin(&self, req: &DispatchRequest) -> Result<String, String> {
        let chat_id = format!("board:{}", req.issue_number);
        let source_payload = serde_json::json!({
            "node_id": self.cluster.node_id(),
            "channel": "board",
            "chat_id": chat_id,
        });
        // 职能 slug 随派发载荷下行（顶层键；旧 B 端忽略未知键 = 优雅
        // 降级）。A 端只传 slug，契约文本由 B 端本地渲染（跨 RPC 不传文本）。
        let mut chat_payload =
            serde_json::json!({ "content": req.prompt, "_source": source_payload });
        if let Some(p) = req.required_profession.as_deref().map(str::trim)
            && !p.is_empty()
        {
            chat_payload["required_profession"] = serde_json::json!(p);
        }
        // 无人值守自动放行旗标下行（顶层键；旧 B 端忽略未知键 = 优雅降级，
        // 与 required_profession 同款兼容语义）。B 端按它给 worker 会话挂
        // 会话级放行守卫（cluster_agent 执行窗 RAII）。
        if req.board_unattended {
            chat_payload["board_unattended"] = serde_json::json!(true);
        }
        self.cluster
            .submit_peer_chat(&req.target, "peer_chat", chat_payload, "board", &chat_id)
    }

    /// 受理第二段：档案基线前置推送（B1.4 ①）+ 真正发车。序：
    /// ① 基线推送（有项目单时；**Err = backend 自行 fail_task 清理 +
    /// 返回 Err**——begin 后核心簿记窗口内 claim 已动账，本侧无其他簿记
    /// 需要清理，核心统一走漏斗②臂回滚；`?` 上抛与原 push Err 臂语义
    /// 对齐——原臂在核心内联 fail_task + ⛔ 派发中止，收编后 fail_task
    /// 在 backend、⛔ 评论/收账统一归核心漏斗②臂，人工可见性不降级）；
    /// ② wire 载荷组装（_source/_source_rpc_port/_baseline_commit/
    /// dispatch_generation/required_profession 与原内联逐字节同构）；
    /// ③ RPC client 槽位问询（原核心内联防御检查同位迁移）；④ 30s ACK
    /// 漏斗 spawn（fire-and-forget）——ACK 拒单/传输失败 = 任务从未开始
    /// → 核心漏斗②臂（handle_send_failure）统一收账，Ok(ACK) = 已受理。
    /// canonical_worker 在 spawn 前取出（闭包 move req 后仍可返回）。
    fn submit(&self, task_id: &str, req: DispatchRequest) -> Result<BackendAdmission, String> {
        let target = req.target.clone();
        // ① 档案基线前置推送（推送器未装配 / 无项目单 = Ok(None) 走无
        // 基线路径；Err = 诚实弃派 + fail_task 自清理）。
        let baseline_commit =
            match push_dispatch_baseline(&self.board_store, req.project_id, task_id, &target) {
                Ok(v) => v,
                Err(e) => {
                    self.cluster.fail_task(task_id, &e);
                    return Err(e);
                }
            };

        // ② wire 载荷（与原 dispatch_issue_core 内联逐字节同构）。
        let source_payload = serde_json::json!({
            "node_id": self.cluster.node_id(),
            "channel": "board",
            "chat_id": format!("board:{}", req.issue_number),
        });
        let mut payload = serde_json::json!({
            "content": req.prompt,
            "task_id": task_id,
            "_source": source_payload,
            // B 端首次收到本节点 peer_chat 时按此端口注册回调地址
            // （gateway peer_chat handler；缺省回落 DEFAULT_RPC_PORT=21949，
            // 回调会打到死端口——与 ClusterRpcTool 的 wire 契约对齐）。
            "_source_rpc_port": self.cluster.rpc_port(),
        });
        if let Some(commit) = &baseline_commit {
            payload["_baseline_commit"] = serde_json::json!(commit);
        }
        // 派发代际号下行（worker 写回原样回声；旧 B 端不认识
        // 该键 = 回声缺席 = 写回闸放行，向后兼容）。
        if let Some(g) = req.generation {
            payload["dispatch_generation"] = serde_json::json!(g);
        }
        if let Some(p) = req
            .required_profession
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            payload["required_profession"] = serde_json::json!(p);
        }
        // 无人值守自动放行旗标下行（顶层键；旧 B 端忽略未知键 = 优雅降级，
        // 与 required_profession 同款兼容语义）。B 端按它给 worker 会话挂
        // 会话级放行守卫（cluster_agent 执行窗 RAII）。begin 与 submit 双
        // 面同键——begin 臂（讨论/交互通道）与 submit 臂（正式派发）都要
        // 能让 B 端识别无人值守会话。
        if req.board_unattended {
            payload["board_unattended"] = serde_json::json!(true);
        }
        let request = nemesis_cluster::rpc_types::RPCRequest {
            id: task_id.to_string(),
            action: nemesis_cluster::rpc_types::ActionType::Known(
                nemesis_cluster::rpc_types::KnownAction::PeerChat,
            ),
            payload,
            source: self.cluster.node_id().to_string(),
            target: Some(target.clone()),
        };

        // ③ RPC client 槽位问询（原核心内联防御检查同位迁移：漏斗②臂
        // 尚未开账，此处 Err 由核心漏斗②收账——语义与原 `?` 臂一致）。
        let rpc_client = self
            .cluster
            .rpc_client_arc()
            .ok_or("RPC client not available")?;

        // ④ 30s ACK 漏斗（fire-and-forget spawn）：ACK 后 worker 异步
        // 处理，回报走 peer_chat_callback。统一失败收尾：传输失败与 B 端
        // 拒单（ACK status=error = 工作队列满，任务从未开始）同走漏斗②臂
        // （finish FAILED + settle + 回退 + ⛔ 留痕，sweep 按 MARK 前缀
        // 识别重试候选）。submit Err 臂不落 fail_task——本地 task 由
        // stale 安全网兜底（原 spawn funnel 同语义，零行为变更）。
        // canonical 身份（B1.4 ②）：核心传入的 target 已是 canonical
        // 节点 id——账本 worker_id 记账键 `{canonical}/{task_id}` 用它。
        // 先于 spawn 取出（spawn move target）。
        let canonical_worker = target.clone();
        let store = self.board_store.clone();
        let task_id = task_id.to_string();
        tokio::spawn(async move {
            let timeout = std::time::Duration::from_secs(30);
            let failure: Option<(&'static str, String)> = match rpc_client
                .call_with_timeout(&target, request, timeout)
                .await
            {
                Ok(resp) => {
                    if nemesis_cluster::rpc::peer_chat_handler::peer_chat_ack_rejected(
                        resp.result.as_ref(),
                    ) {
                        // ACK error 字段（B 端 mandate 拒绝原因等）优先
                        // 透传——缺失回落队列满文案（旧 B 端 wire 无 error 键）。
                        let ack_reason = resp
                            .result
                            .as_ref()
                            .and_then(|r| r.get("error"))
                            .and_then(|v| v.as_str())
                            .map(String::from)
                            .unwrap_or_else(|| {
                                "B 端工作队列满，任务未被接受（ACK status=error）".into()
                            });
                        Some(("worker 拒单", ack_reason))
                    } else {
                        tracing::info!("[Board] dispatch RPC ACK received (task_id={task_id})");
                        None
                    }
                }
                Err(e) => Some((e.failure_category(), e.to_string())),
            };
            if let Some((category, detail)) = failure {
                handle_send_failure(
                    &store,
                    req.issue_id,
                    &task_id,
                    req.prev_status,
                    req.prev_assignee,
                    req.prev_assignee_id,
                    category,
                    &detail,
                );
            }
        });

        // canonical 身份（B1.4 ②）：核心传入的 target 已是 canonical
        // 节点 id——账本 worker_id 记账键 `{canonical}/{task_id}` 用它。
        Ok(BackendAdmission {
            canonical_worker,
            baseline_commit,
        })
    }

    /// 目标身份归一（B1.6 接缝化）：委托 `Cluster::canonical_peer_id`
    /// （展示名/别名/大小写回落 → 节点 id）；None = 不在注册表（调用方
    /// 诚实报「未知节点」）。
    fn canonical_target(&self, target: &str) -> Option<String> {
        self.cluster.canonical_peer_id(target)
    }

    /// 生命周期叫停（B1.6 接真：原 B1.3 占位 → fail_task 委托——核心
    /// claim 竞态 / 状态转移失败两臂的清理出口经 trait 到达远端效果面，
    /// 核心不再直持 cluster 调 fail_task）。bool 透传 fail_task（= 是否
    /// 真叫停了一个在途 task；未受理/已终态 = false 诚实报告）。零行为
    /// 变更：原核心两臂就是以同 reason 直调 fail_task。
    fn cancel(&self, task_id: &str, reason: &str) -> Result<bool, String> {
        Ok(self.cluster.fail_task(task_id, reason))
    }

    /// 可用性问询（B1.4 ⑥ 收编原启动窗口预检）：RPC client 槽位未填
    /// （启动窗口）= Err——「集群在册但 client 未就绪」窗口内派发会留下
    /// 幽灵 dispatched 行 + in_progress 卡死（该窗口内 sweep 尚未 armed，
    /// 需人工恢复）；前置问询 = 无副作用诚实拒绝。
    fn status(&self) -> Result<(), String> {
        if self.cluster.rpc_client_arc().is_none() {
            return Err("集群 RPC client 未就绪（启动窗口），请稍后重试派发".to_string());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

//! #56 处置联动执行器（W3 批一；计划真相源
//! `docs/REPORT/2026-11-20_安全图谱W3运行时运营批计划.md` §三）。
//!
//! 消费 #53 安全事件流：以 [`nemesis_security::alert::register_response_tap`]
//! pre-rule tap 形态挂在 emit 漏斗上（内置规则只放 critical 全量，HIGH 级
//! 事件——处置的触发面——默认无规则命中，走 actions 语义永远到不了；
//! tap 面只管投递，本模块自带 enabled/阈值/窗口闸）。
//!
//! ## 动作面（四件，config `security.response`，缺省全关——自动处置有误伤
//! 面，保守起步）
//!
//! | 动作 | 触发条件 | 生效面 |
//! |---|---|---|
//! | board_comment | 每归因组 episode 首个 HIGH+ 事件 | 本节点 board 名下 in_progress 派发单挂系统评论；集群模式 master 侧代挂（收到 pause RPC 时按 master 自己的旗标） |
//! | pause_worker | 窗口内 HIGH+ 事件总数 ≥ 阈值（episode 锁） | 本节点/对端注册表进 paused（board 派发 matcher 跳过 + claim 闸拒）；恢复 = 手动 `nodes.resume` |
//! | disable_plugin | 窗口内该插件 slug 的 CRITICAL ≥ 阈值（episode 锁） | `config.plugin.wasm.json` enabled=false（与 CLI disable 同路径） |
//! | disable_skill | 窗口内该技能的 CRITICAL ≥ 阈值（episode 锁） | loader 内存禁用（供给面即时过滤）+ `agents.skills_disabled[]` 落盘（重启保持） |
//!
//! ## 归因组与 episode 语义
//!
//! 事件按 [`attribution_group`] 归组：`plugin.<slug>.*` 工具 → `plugin:<slug>`；
//! `skill_manage`/`install_skill` → `skill:<target>`；其余（estop / turn_guard
//! / 记忆隔离等无工具语境事件）→ `worker`。窗口（VecDeque，按时间老化剪枝）
//! 内计数：pause 看全节点 HIGH+ 总数（风暴是节点级的），plugin/skill 禁用看
//! 本组 CRITICAL 数。episode 锁 = 触发过的组在窗口条目老化清空后自然重臂
//! （安静 ≥ window_secs 才可能再次触发）；board_comment 同样每 episode 每组
//! 只挂一条（风暴中的后续事件不再刷屏）。
//!
//! ## 审计与可观测
//!
//! 每次实际执行 append 审计链（operation=`security_response`，decision=
//! `executed`，reason 带证据锚点）；链未启用 = tracing 兜底。处置历史面 =
//! 审计链 + alert jsonl（态势页消费）。
//!
//! ## 已知边界（诚实声明）
//!
//! - `alerts.enabled=false` 时 emit 前置短路，tap 不跑（处置随告警器总闸
//!   整体停用——文档化依赖，非缺陷）。
//! - 集群模式 pause RPC 广播给全部在线 peer（fire-and-forget）；对端缺席
//!   （离线/未注册）收不到通知，其注册表不知情——master 重启后 paused.json
//!   回读兜底（持久层在 cluster 侧）。
//! - config 每事件现读（`security.response` 段热生效）；读失败 = 视为关闭
//!   （诚实降级不误处置）。

use nemesis_config::SecurityResponseConfig;
use nemesis_security::alert::{self, AlertLevel, SecurityAlertEvent};
use parking_lot::Mutex;
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// pause episode 的触发键（归因组词表外的保留组名——pause 是节点级判定，
/// 不属于任何工具归因组）。
const PAUSE_GROUP: &str = "__worker__";
/// 窗口条目软上限（防异常洪泛撑爆内存；上游 alert 层无 pre-cooldown 闸，
/// tap 看到的是全量事件）。
const WINDOW_CAP: usize = 10_000;

// ---------------------------------------------------------------------------
// 执行器
// ---------------------------------------------------------------------------

/// 处置联动执行器（gateway 装配期构造一次，tap 闭包持有 Arc）。
pub(crate) struct ResponseExecutor {
    /// home 下 config.json（每事件现读 `security.response` 段——热生效）。
    config_path: PathBuf,
    /// workspace 根（`config.plugin.wasm.json` 所在 `workspace/config/`）。
    workspace: PathBuf,
    /// 本节点 board store（单机评论面；None = 无 board feature 或装配缺席）。
    #[cfg(feature = "board")]
    board_store: Option<Arc<nemesis_board::store::BoardStore>>,
    /// 集群晚绑槽（cluster 动态 start/stop——事件时刻 `.get()` 现解析）。
    #[cfg(feature = "cluster")]
    cluster_slot: Arc<OnceLock<Arc<nemesis_cluster::cluster::Cluster>>>,
    /// 技能 loader（disable_skill 内存面）。
    skills_loader: Option<Arc<nemesis_skills::loader::SkillsLoader>>,
    /// SecurityPlugin 槽（审计链追加面；`Some(None)` = 安全插件在但链未启）。
    security_plugin_slot: Arc<OnceLock<Option<Arc<nemesis_security::pipeline::SecurityPlugin>>>>,
    state: Mutex<ResponseState>,
}

/// 窗口状态（episode 锁与归因组计数的数据面）。
#[derive(Default)]
struct ResponseState {
    /// 窗口条目：(时刻, 级别, 归因组)。
    window: VecDeque<(Instant, AlertLevel, String)>,
    /// 已触发 episode 的组（禁用/pause 动作锁）；窗口清空自然重臂。
    triggered: HashSet<String>,
    /// 本 episode 已挂过评论的组（board_comment 每 episode 每组一条）。
    commented: HashSet<String>,
}

/// 一次 episode 判定的动作清单（锁内决策、锁外执行）。
#[derive(Default)]
struct EpisodeDecision {
    group: String,
    target: String,
    comment: bool,
    pause: bool,
    disable_plugin: bool,
    disable_skill: bool,
    /// 触发时刻的窗口计数快照（审计 reason 用）。
    high_total: usize,
    group_critical: usize,
    threshold: u32,
    window_secs: u64,
}

/// 装配执行器并注册 pre-rule tap（gateway #53 security 块内调用一次）。
pub(crate) fn install(
    config_path: PathBuf,
    workspace: PathBuf,
    #[cfg(feature = "board")] board_store: Option<Arc<nemesis_board::store::BoardStore>>,
    #[cfg(feature = "cluster")] cluster_slot: Arc<OnceLock<Arc<nemesis_cluster::cluster::Cluster>>>,
    skills_loader: Option<Arc<nemesis_skills::loader::SkillsLoader>>,
    security_plugin_slot: Arc<OnceLock<Option<Arc<nemesis_security::pipeline::SecurityPlugin>>>>,
) {
    let executor = Arc::new(ResponseExecutor {
        config_path,
        workspace,
        #[cfg(feature = "board")]
        board_store,
        #[cfg(feature = "cluster")]
        cluster_slot,
        skills_loader,
        security_plugin_slot,
        state: Mutex::new(ResponseState::default()),
    });
    alert::register_response_tap({
        let ex = executor.clone();
        Arc::new(move |event| ex.on_event(event))
    });
    tracing::info!(
        "[security-response] 处置联动执行器已挂载（pre-rule tap；缺省全关——config security.response.enabled 开启）"
    );
}

impl ResponseExecutor {
    /// 事件入口（tap 闭包体）。emit 线程内联执行：config 读 + 判定锁 +
    /// 动作 IO（评论/开关写/广播 spawn）——都被拦截事件的低频面兜住
    /// （HIGH+ 才进门，emit 漏斗上游冷却闸不管 tap，本函数自身窗口/episode
    /// 闸兜重复触发）。
    fn on_event(&self, event: &SecurityAlertEvent) {
        // ① config 现读（缺段/读失败/总闸关 = 静默返回——缺省形态）。
        let Some(cfg) = read_response_config(&self.config_path) else {
            return;
        };
        if !cfg.enabled {
            return;
        }
        // ② 级别闸：HIGH+（tap 在规则路由之前，自带级别过滤）。
        let Some(level) = AlertLevel::parse(&event.level) else {
            return;
        };
        if level < AlertLevel::High {
            return;
        }
        let group = attribution_group(&event.tool_name, &event.target);
        let window = Duration::from_secs(cfg.effective_window_secs());

        // ③ 锁内判定（决策 + episode 标记原子化——防并发事件双触发）。
        let decision = {
            let mut st = self.state.lock();
            let now = Instant::now();
            // 老化剪枝 + 重臂：窗口清空的组释放 episode 锁。（owned 集合：
            // MutexGuard Deref 字段投影是整体借用——借 `st.window` 的
            // HashSet<&str> 活着再 mutable 借 `st.triggered` 会撞 E0502。）
            // PAUSE_GROUP 是合成组键（不在任何窗口条目里），只要窗口还有
            // 活动就保持 episode 锁——pause 重臂语义 = 窗口全静默，非
            // 「本组无活动」（首版把它交给 live_groups 裁决，retain 每轮
            // 都把它摘掉，resume 后下一事件立刻假重臂）。
            st.window
                .retain(|(at, _, _)| now.duration_since(*at) <= window);
            let window_live = !st.window.is_empty();
            let live_groups: HashSet<String> =
                st.window.iter().map(|(_, _, g)| g.clone()).collect();
            st.triggered
                .retain(|g| (g == PAUSE_GROUP && window_live) || live_groups.contains(g));
            st.commented.retain(|g| live_groups.contains(g));

            // 入窗（含当前事件）+ 软上限。
            st.window.push_back((now, level, group.clone()));
            while st.window.len() > WINDOW_CAP {
                st.window.pop_front();
            }

            let mut d = EpisodeDecision {
                group: group.clone(),
                target: event.target.clone(),
                threshold: cfg.effective_threshold(),
                window_secs: window.as_secs(),
                ..Default::default()
            };
            // 全窗 HIGH+ 总数（pause 判据：节点级风暴）。
            d.high_total = st
                .window
                .iter()
                .filter(|(_, l, _)| *l >= AlertLevel::High)
                .count();
            // 本组 CRITICAL 数（plugin/skill 禁用判据）。
            d.group_critical = st
                .window
                .iter()
                .filter(|(_, l, g)| *g == group && *l >= AlertLevel::Critical)
                .count();

            // 动作①评论：episode 每组一条。
            if cfg.board_comment && !st.commented.contains(&group) {
                d.comment = true;
                st.commented.insert(group.clone());
            }
            // 动作②pause：节点级阈值 + episode 锁。
            if cfg.pause_worker
                && !st.triggered.contains(PAUSE_GROUP)
                && d.high_total as u32 >= d.threshold
            {
                d.pause = true;
                st.triggered.insert(PAUSE_GROUP.to_string());
            }
            // 动作③禁插件：本组 CRITICAL 阈值 + episode 锁（组键=组）。
            if cfg.disable_plugin
                && level >= AlertLevel::Critical
                && group.starts_with("plugin:")
                && d.group_critical as u32 >= d.threshold
                && !st.triggered.contains(&group)
            {
                d.disable_plugin = true;
                st.triggered.insert(group.clone());
            }
            // 动作④禁技能：同③，组键=skill:<name>。
            if cfg.disable_skill
                && level >= AlertLevel::Critical
                && group.starts_with("skill:")
                && d.group_critical as u32 >= d.threshold
                && !st.triggered.contains(&group)
            {
                d.disable_skill = true;
                st.triggered.insert(group.clone());
            }
            d
        }; // 锁释放——动作 IO 在锁外。

        // ④ 锁外执行。
        if decision.comment {
            let content = format_event_comment(event);
            let did = self.comment_local_issues(&content);
            self.audit(
                "board_comment",
                &decision.target,
                &format!(
                    "episode 首事件：{}（{}）{} {} 会话={}",
                    event.kind, event.level, event.tool_name, event.target, event.session_key
                ),
            );
            if !did {
                tracing::debug!(
                    "[security-response] board_comment 本地面落空（无 board/无名下 in_progress 单）"
                );
            }
        }
        if decision.pause {
            let reason = format!(
                "窗口 {}s 内高危事件 {} 起（阈值 {}）",
                decision.window_secs, decision.high_total, decision.threshold
            );
            let (node_id, node_name) = self.self_identity();
            self.do_pause(event, &reason);
            self.audit(
                "pause_worker",
                &format!("{node_id}/{node_name}"),
                &format!(
                    "{reason}；证据 {}（{}）{} {} 会话={}",
                    event.kind, event.level, event.tool_name, event.target, event.session_key
                ),
            );
        }
        if decision.disable_plugin {
            let slug = decision
                .group
                .strip_prefix("plugin:")
                .unwrap_or(&decision.target)
                .to_string();
            match disable_plugin(&self.workspace, &slug) {
                Ok(()) => {
                    tracing::warn!(
                        slug = %slug,
                        events = decision.group_critical,
                        "[security-response] CRITICAL 风暴触发：插件 {slug} 已自动禁用（config.plugin.wasm.json enabled=false；恢复 = plugin enable）"
                    );
                    self.audit(
                        "disable_plugin",
                        &slug,
                        &format!(
                            "窗口 {}s 内该插件 CRITICAL {} 起（阈值 {}）；证据 {}（{}）会话={}",
                            decision.window_secs,
                            decision.group_critical,
                            decision.threshold,
                            event.kind,
                            event.level,
                            event.session_key
                        ),
                    );
                }
                Err(e) => {
                    tracing::warn!("[security-response] 插件 {slug} 自动禁用写开关失败: {e}");
                }
            }
        }
        if decision.disable_skill {
            let name = decision
                .group
                .strip_prefix("skill:")
                .unwrap_or(&decision.target)
                .to_string();
            match disable_skill(&self.config_path, self.skills_loader.as_deref(), &name) {
                Ok(()) => {
                    tracing::warn!(
                        skill = %name,
                        events = decision.group_critical,
                        "[security-response] CRITICAL 风暴触发：技能 {name} 已自动禁用（agents.skills_disabled 落盘；恢复 = security.response.status 查询 + config 编辑移除）"
                    );
                    self.audit(
                        "disable_skill",
                        &name,
                        &format!(
                            "窗口 {}s 内该技能 CRITICAL {} 起（阈值 {}）；证据 {}（{}）会话={}",
                            decision.window_secs,
                            decision.group_critical,
                            decision.threshold,
                            event.kind,
                            event.level,
                            event.session_key
                        ),
                    );
                }
                Err(e) => {
                    tracing::warn!("[security-response] 技能 {name} 自动禁用失败: {e}");
                }
            }
        }
    }

    /// 本节点 board 名下（worker:双身份 + manager_self:local）in_progress
    /// 单挂系统评论。返回是否至少落了一条（集群 worker 本地通常无派发单
    /// = 落空属常态，非错误）。
    #[cfg(feature = "board")]
    fn comment_local_issues(&self, content: &str) -> bool {
        let Some(store) = self.board_store.as_ref() else {
            return false;
        };
        let (node_id, node_name) = self.self_identity();
        comment_worker_issues(store, &node_id, &node_name, content) > 0
            || comment_manager_self_issues(store, content) > 0
    }

    #[cfg(not(feature = "board"))]
    fn comment_local_issues(&self, _content: &str) -> bool {
        false
    }

    /// 本节点身份（事件时刻从集群槽现解析——cluster 动态 start/stop，
    /// 装配期身份可能未定；缺席 = 双空串，worker 臂自然跳过、manager_self
    /// 臂照常）。双身份坑位（派发行存 peer 名 / 运行时是节点 id）：
    /// 消费侧一律双匹配。
    #[cfg(feature = "cluster")]
    fn self_identity(&self) -> (String, String) {
        self.cluster_slot
            .get()
            .map(|c| (c.node_id().to_string(), c.node_name()))
            .unwrap_or_default()
    }

    #[cfg(not(feature = "cluster"))]
    fn self_identity(&self) -> (String, String) {
        (String::new(), String::new())
    }

    /// 动作②执行体：本地注册表标记 + RPC 广播（fire-and-forget）。
    /// 集群缺席（单机部署）= plan 定稿的 no-op。
    fn do_pause(&self, event: &SecurityAlertEvent, reason: &str) {
        #[cfg(feature = "cluster")]
        {
            let Some(cluster) = self.cluster_slot.get().map(|s| s.as_ref()) else {
                tracing::debug!("[security-response] cluster 缺席（单机部署），pause 为 no-op");
                return;
            };
            let node_id = cluster.node_id().to_string();
            let node_name = cluster.node_name();
            cluster.pause_worker(&node_id);
            if !node_name.is_empty() && node_name != node_id {
                cluster.pause_worker(&node_name);
            }
            cluster.broadcast_worker_pause(serde_json::json!({
                "node_id": node_id,
                "node_name": node_name,
                "reason": reason,
                "kind": event.kind,
                "level": event.level,
                "session_key": event.session_key,
                "tool_name": event.tool_name,
                "target": event.target,
                "summary": event.summary,
                "ts_ms": event.ts_ms,
            }));
        }
        #[cfg(not(feature = "cluster"))]
        {
            let _ = (event, reason);
            tracing::debug!("[security-response] 无 cluster feature，pause 为 no-op");
        }
    }

    /// 审计链追加（控制面动作每次实际执行一条；链未启用 = tracing 兜底）。
    fn audit(&self, action: &str, target: &str, reason: &str) {
        let appended = self
            .security_plugin_slot
            .get()
            .and_then(|opt| opt.as_ref())
            .map(|plugin| {
                plugin
                    .append_direct_audit_event(
                        "security_response",
                        action,
                        "system",
                        "security_response_tap",
                        target,
                        "executed",
                        reason,
                    )
                    .is_some()
            })
            .unwrap_or(false);
        if !appended {
            tracing::debug!(
                action = %action,
                target = %target,
                "[security-response] 审计链未启用，处置动作仅 tracing 可见"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 判定与动作原语（纯函数优先——测试面）
// ---------------------------------------------------------------------------

/// 事件归因组（模块文档「归因组」表）；纯函数。
pub(crate) fn attribution_group(tool_name: &str, target: &str) -> String {
    if let Some(rest) = tool_name.strip_prefix("plugin.")
        && let Some(slug) = rest.split('.').next()
        && !slug.is_empty()
    {
        return format!("plugin:{slug}");
    }
    if matches!(tool_name, "skill_manage" | "install_skill") && !target.is_empty() {
        return format!("skill:{target}");
    }
    "worker".to_string()
}

/// 现读 config 的 `security.response` 段（真相源 = [`SecurityResponseConfig::
/// read_from`]，nemesis-web WSAPI 投影同源消费；缺段/坏形态 = None）。
pub(crate) fn read_response_config(config_path: &Path) -> Option<SecurityResponseConfig> {
    SecurityResponseConfig::read_from(config_path)
}

/// 现读 master 侧代挂评论旗标（RPC handler 用；读失败 = false 从严）。
pub(crate) fn board_comment_enabled(config_path: &Path) -> bool {
    read_response_config(config_path).is_some_and(|c| c.enabled && c.board_comment)
}

/// 事件评论文案（episode 首事件锚点全带：kind/level/工具/归因/会话）。
pub(crate) fn format_event_comment(event: &SecurityAlertEvent) -> String {
    format!(
        "🛡 处置联动：{}（{}）工具={} 目标={} — {}（会话 {}）",
        event.kind, event.level, event.tool_name, event.target, event.summary, event.session_key
    )
}

/// pause 通知的代挂评论文案（master 收 RPC 后挂；node 用对端自报双身份）。
pub(crate) fn format_pause_comment(
    node_id: &str,
    node_name: &str,
    payload: &serde_json::Value,
) -> String {
    let reason = payload
        .get("reason")
        .and_then(|v| v.as_str())
        .unwrap_or("高危事件达阈值");
    let kind = payload.get("kind").and_then(|v| v.as_str()).unwrap_or("");
    let level = payload.get("level").and_then(|v| v.as_str()).unwrap_or("");
    let session = payload
        .get("session_key")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    format!(
        "🛡 处置联动：worker {node_id}/{node_name} 已暂停派发（{reason}）；代表事件 {kind}（{level}）会话 {session}——恢复 = nodes.resume"
    )
}

/// 对 store 名下（worker:node_id / worker:node_name 双身份去重）in_progress
/// 单挂系统评论，返回落库条数。executor 本地臂与 master 代挂臂共用。
#[cfg(feature = "board")]
pub(crate) fn comment_worker_issues(
    store: &nemesis_board::store::BoardStore,
    node_id: &str,
    node_name: &str,
    content: &str,
) -> usize {
    use nemesis_board::models::{IssueFilter, IssueStatus, NewComment};
    use nemesis_board::{Actor, AssignmentType, CommentType};

    let mut seen: Vec<(AssignmentType, String)> = Vec::new();
    for key in [
        (AssignmentType::Worker, node_id.to_string()),
        (AssignmentType::Worker, node_name.to_string()),
    ] {
        let (at, id) = &key;
        if id.is_empty() || seen.contains(&(*at, id.clone())) {
            continue;
        }
        seen.push(key);
    }
    let mut count = 0usize;
    for (at, id) in &seen {
        let filter = IssueFilter {
            status: Some(IssueStatus::InProgress),
            assignee: Some((*at, id.clone())),
            ..Default::default()
        };
        let Ok(issues) = store.list_issues(&filter) else {
            continue;
        };
        for issue in issues {
            if store
                .add_comment(NewComment {
                    issue_id: issue.id,
                    author: Actor::system("security_response"),
                    content: content.to_string(),
                    parent_id: None,
                    ctype: CommentType::System,
                })
                .is_ok()
            {
                count += 1;
            }
        }
    }
    count
}

/// 单机 coordinator 自执行臂（manager_self:local 名下 in_progress 单）。
#[cfg(feature = "board")]
fn comment_manager_self_issues(store: &nemesis_board::store::BoardStore, content: &str) -> usize {
    use nemesis_board::models::{IssueFilter, IssueStatus, NewComment};
    use nemesis_board::{Actor, AssignmentType, CommentType};

    let filter = IssueFilter {
        status: Some(IssueStatus::InProgress),
        assignee: Some((AssignmentType::ManagerSelf, "local".to_string())),
        ..Default::default()
    };
    let Ok(issues) = store.list_issues(&filter) else {
        return 0;
    };
    let mut count = 0usize;
    for issue in issues {
        if store
            .add_comment(NewComment {
                issue_id: issue.id,
                author: Actor::system("security_response"),
                content: content.to_string(),
                parent_id: None,
                ctype: CommentType::System,
            })
            .is_ok()
        {
            count += 1;
        }
    }
    count
}

/// 禁用 wasm 插件（与 CLI `plugin disable` 同路径：写
/// `workspace/config/config.plugin.wasm.json` 开关位；config_write_lock
/// 在 set_enabled 内部自带）。返回 Err = 写失败原文。
fn disable_plugin(workspace: &Path, slug: &str) -> Result<(), String> {
    let config_dir = workspace.join("config");
    nemesis_config::plugin_wasm::set_enabled(&config_dir, slug, false)
}

/// 禁用技能：loader 内存面（供给面即时过滤）+ config.json
/// `agents.skills_disabled[]` 落盘（raw RMW，config_write_lock 罩写）。
/// loader 缺席（None）= 只落盘（重启后播种生效）。
fn disable_skill(
    config_path: &Path,
    loader: Option<&nemesis_skills::loader::SkillsLoader>,
    name: &str,
) -> Result<(), String> {
    if let Some(loader) = loader {
        loader.set_disabled(name, true);
    }
    persist_skill_disabled(config_path, name)
}

/// `agents.skills_disabled[]` 追加（去重幂等；raw 单键补丁不动其余键）。
pub(crate) fn persist_skill_disabled(config_path: &Path, name: &str) -> Result<(), String> {
    let _serial = nemesis_config::config_write_lock();
    let raw = nemesis_utils::fsutil::read_config_string(config_path)
        .map_err(|e| format!("config.json 读取失败: {e}"))?;
    let mut v: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| format!("config.json 解析失败: {e}"))?;
    if !v.is_object() {
        return Err("config.json 顶层非对象".to_string());
    }
    let agents = v
        .as_object_mut()
        .expect("checked is_object above")
        .entry("agents")
        .or_insert_with(|| serde_json::json!({}));
    if !agents.is_object() {
        return Err("config.json agents 段形态异常".to_string());
    }
    let list = agents
        .as_object_mut()
        .expect("checked is_object above")
        .entry("skills_disabled")
        .or_insert_with(|| serde_json::json!([]));
    let Some(arr) = list.as_array_mut() else {
        return Err("config.json agents.skills_disabled 形态异常（非数组）".to_string());
    };
    if arr.iter().any(|x| x.as_str() == Some(name)) {
        return Ok(()); // 幂等：已在清单
    }
    arr.push(serde_json::json!(name));
    let body = serde_json::to_string_pretty(&v).map_err(|e| e.to_string())?;
    // BUG-20261211-002：主配置覆写统一原子写家族（BUG-20261210-043
    // 横向同族，nemesis-web 射程外漏网）——裸 std::fs::write 截断窗口
    // × load 三级回落 default = 用户配置全量丢失链。0600 对齐
    // nemesis-config::save_config（config.json 含 token/api key）。
    nemesis_utils::write_file_atomic(&config_path.to_string_lossy(), body.as_bytes(), 0o600)
        .map_err(|e| format!("config.json 写入失败: {e}"))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// RPC handler 构造（cluster_init 装配：全员注册——任何节点都是通知接收方）
// ---------------------------------------------------------------------------

/// `security_worker_pause` handler：把通知节点标记进**本节点**暂停注册表
/// （master 侧派发闸/claim 闸的数据源）；本节点 `security.response.
/// board_comment` 旗标开 = 代挂看板评论（集群模式看板 DB 权威在 master）。
/// 仅 cluster 装配点（cluster_init）消费——{security 无 cluster} 裁剪组合
/// 下随 nemesis_cluster 依赖一起消失。
#[cfg(feature = "cluster")]
pub(crate) fn build_pause_handler(
    cluster: Arc<nemesis_cluster::cluster::Cluster>,
    #[cfg(feature = "board")] board_store: Option<Arc<nemesis_board::store::BoardStore>>,
    config_path: PathBuf,
) -> nemesis_cluster::rpc::server::RpcHandlerFn {
    use nemesis_cluster::cluster::ACTION_SECURITY_WORKER_PAUSE;
    Box::new(move |payload| {
        let node_id = payload
            .get("node_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let node_name = payload
            .get("node_name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if node_id.is_empty() && node_name.is_empty() {
            return Err(format!(
                "{ACTION_SECURITY_WORKER_PAUSE}: missing node identity"
            ));
        }
        if !node_id.is_empty() {
            cluster.pause_worker(&node_id);
        }
        if !node_name.is_empty() && node_name != node_id {
            cluster.pause_worker(&node_name);
        }
        if board_comment_enabled(&config_path) {
            #[cfg(feature = "board")]
            if let Some(store) = board_store.as_ref() {
                let content = format_pause_comment(&node_id, &node_name, &payload);
                let n = comment_worker_issues(store, &node_id, &node_name, &content);
                if n > 0 {
                    tracing::warn!(
                        node = %node_id,
                        issues = n,
                        "[security-response] master 侧代挂处置评论 {n} 条（{node_id}/{node_name} 暂停通知）"
                    );
                }
            }
            #[cfg(not(feature = "board"))]
            let _ = (&node_id, &node_name, &payload);
        }
        Ok(serde_json::json!({ "paused": true, "node_id": node_id }))
    })
}

/// `security_worker_resume` handler：对称恢复（双身份都摘）。
#[cfg(feature = "cluster")]
pub(crate) fn build_resume_handler(
    cluster: Arc<nemesis_cluster::cluster::Cluster>,
) -> nemesis_cluster::rpc::server::RpcHandlerFn {
    use nemesis_cluster::cluster::ACTION_SECURITY_WORKER_RESUME;
    Box::new(move |payload| {
        let node_id = payload
            .get("node_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let node_name = payload
            .get("node_name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if node_id.is_empty() && node_name.is_empty() {
            return Err(format!(
                "{ACTION_SECURITY_WORKER_RESUME}: missing node identity"
            ));
        }
        let mut resumed = false;
        if !node_id.is_empty() {
            resumed |= cluster.resume_worker(&node_id);
        }
        if !node_name.is_empty() && node_name != node_id {
            resumed |= cluster.resume_worker(&node_name);
        }
        Ok(serde_json::json!({ "resumed": resumed, "node_id": node_id }))
    })
}

#[cfg(test)]
mod tests;

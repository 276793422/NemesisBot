//! `BoardStore` — 看板 SQLite 存储（manager 单写者权威）。
//!
//! 线程安全：内部 `Mutex<Connection>`（镜像 `nemesis-data::DataStore`）。
//! 每个写操作维护审计痕迹：状态转移写 `status_change` 评论 + activity_log，
//! 指派/更新/评论写 activity_log 并自动维护订阅者（创建者/被指派者/评论者）。
//! issue 编号在事务内自增（`board_meta.issue_counter`），前缀存
//! `board_meta.number_prefix`（默认 `NB`）。

use std::path::Path;
use std::sync::Mutex;

use rusqlite::{Connection, OptionalExtension, params};

use crate::assignment::{Actor, AssignmentType};
use crate::db;
use crate::models::{
    ActivityLog, Attachment, Autopilot, AutopilotPatch, BoardAsset, ChallengeGate, ChallengeNudge,
    Channel, ChannelMember, ChannelMessage, Comment, CommentType, DispatchRecord, ExecutionTier,
    Issue, IssueFilter, IssuePatch, IssueStatus, LedgerEntry, NewAsset, NewAutopilot, NewChannel,
    NewChannelMessage, NewComment, NewIssue, NewNotification, NewRelayRound, NewTeamMemory,
    NewTouchpoint, Notification, PROJECT_TYPE_PROJECT_DEV, PROJECT_TYPES, PlaytestPendingRow,
    PostedMessage, Project, ProjectPatch, RelayForm, RelayRound, RelayRoundState,
    SelfcheckPendingRow, Subscriber, TeamMemoryEntry, Touchpoint, TouchpointStatus,
    channel_message_type, dispatch_state, initial_project_status, notification_kind, thread_kind,
    valid_project_type,
};

/// Thread-safe SQLite board store.
pub struct BoardStore {
    conn: Mutex<Connection>,
    /// Swarm：dispatch 签发上下文槽（gateway 装配时 set 一次；
    /// 所有 dispatch 函数已持有 store，资产段渲染零参数蔓延）。None =
    /// 本节点未配资产签发——派发 prompt 不带「## 任务资产」段。
    asset_signing: std::sync::OnceLock<crate::asset_token::AssetSignContext>,
    /// 评审回复等待注册表（等待事件化 2026-12-02）：评论写收口
    /// （[`BoardStore::add_comment`] / [`BoardStore::post_message`] ISSUE
    /// 臂）成功后 notify——worker 的 `board_wait` 阻塞等待在此秒级唤醒。
    /// 直建直持（免装配）：无 waiter 时 HashMap 空，notify 立即返回零开销。
    /// CLI 短命进程同构（各自实例，互不相干——跨进程可见性由工具侧轮询
    /// 兜底臂承担）。
    wait_registry: std::sync::Arc<crate::wait::ReplyWaitRegistry>,
}

/// 送达失败标记——评论即账本，以此为准：RPC 送达
/// 失败路径写 `⛔ 派发失败：[类别]...` 系统评论，sweep 候选查询按本
/// 前缀识别（`instr(content, ?) = 1` = 前缀匹配）。写入侧（nemesis-web
/// issue_dispatch）与查询侧共用本常量，字面量漂移 = 重试静默失效。
pub const SEND_FAILURE_MARK: &str = "⛔ 派发失败";

/// 自动派发暂缓标记（闭环-13 从 nemesis-web 上移）：停车判定
/// （`list_dispatch_park_candidates`）与 sweep 落评论去重共用同一定义，
/// 消灭跨 crate 字面量漂移面。SQL 侧经参数绑定消费（同文件 dispatch_state
/// 常量同款惯例）。
pub const PARK_NOTICE_MARK: &str = "自动派发暂缓";

/// 停摆哨兵标记（决策可见性-15 从 nemesisbot board_dispatch 上移）：
/// 哨兵对「交付已收、执行档案迟迟未落地」的 in_progress 单写
/// `{STALL_MARKER}：...` 系统评论；issue.list 的 attention 弱信号投影按本
/// 前缀识别（写入侧 nemesisbot 与读取侧 nemesis-web 同源消费，字面量漂移
/// = 停滞徽标静默失效）。
pub const STALL_MARKER: &str = "⚠ 执行档案迟迟未落地";

/// BUG-20261227-054：R-9 触路径互斥在 claim 内核拒绝的 Err 前缀（单一
/// 真相源）。[`BoardStore::try_claim_dispatch`] 对「同父兄弟单在途且
/// `[TOUCH]` 相交」返回带此前缀的 Err（刻意**不是** Ok(None)——Ok(None)
/// = 并发竞态让位「别人已接管」，本拒绝 = R-9 延后「别人挡路但没接管
/// 我」）；workflow-core 拒绝臂按前缀落延后账，bot 评审三分诊按前缀折入
/// RaceYield（静默让位，防转人工风暴）。字面量漂移 = 延后语义静默失效。
pub const TOUCH_MUTEX_REFUSAL_PREFIX: &str = "R-9 触路径互斥拒绝";

/// BUG-20261227-054：R-9 触路径延后标记——in_review 单被 claim 内核
/// 拒绝时落 `{TOUCH_DEFER_MARK}: ... → {目标}` 系统评论（评论即账本，
/// 同 ⛔ 族纪律）；[`BoardStore::list_touch_deferred_candidates`] 按本
/// 前缀识别延后类（sweep 并入送达失败重试循环：同目标 + 反馈恢复）。
/// 写入侧（workflow-core 拒绝臂）与查询侧共用本常量。
pub const TOUCH_DEFER_MARK: &str = "ℹ R-9 触路径延后";

/// msg_dedup 幂等缓存行 TTL（秒）。缓存行（含缓存的首响 JSON）随上行
/// 发言只增不减——created_at 列自 v7 建表就位但从未有消费方；家族对照
/// （chat_dedup LRU 128 + FIFO 256 / task_result_store 7d TTL /
/// transfer dedup 随 sweep 清）全都有逐出，本表是唯一漏网。重试风暴的
/// 时间尺度是秒级分钟级，7 天窗口对幂等语义绰绰有余（chat_dedup 同款
/// 「幂等窗口有限是可接受语义，防的是重试风暴而非永久唯一性约束」口径）。
const MSG_DEDUP_TTL_SECS: i64 = 7 * 24 * 3600;

/// 送达失败重试退避阶梯：第 n 次失败后等 `min(1800, 60 * 2^(n-1))`
/// 秒再重试——1m→2m→4m→8m→16m→30m 封顶。0 次失败 = 0（尚未失败立即可试）。
/// 纯函数单测钉死；调用方（sweep）拿 DB 派生的失败次数喂入。
pub fn send_failure_backoff_secs(attempts: u32) -> u64 {
    match attempts {
        0 => 0,
        1 => 60,
        2 => 120,
        3 => 240,
        4 => 480,
        5 => 960,
        _ => 1800,
    }
}

/// 后代可达的展开形态（SAN-08 统一定义，横扫加固）：一个
/// BFS 引擎（`BoardStore::descendants`）、两种命名边集。此前三处手搓遍历
/// 各用一种边集（级联 BFS = 依赖∪父子、`sync_parent_status`/收口缺口闸 =
/// 单层 children）——单层盲区让 done 子单之下的 cancelled 孙单对上层不可
/// 见（SAN-06：取消缺口被冻结，收口汇报声称完成而实际存在被取消的叶子）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DescendantEdges {
    /// 子树闭包：只走父子边——「我的全部子孙」。`sync_parent_status`
    /// 传递闭包与父单/项目收口缺口闸用此形态。刻意**不含**依赖边：
    /// 跨树的在途依赖不是本单完成度的组成部分，混入会让收口被无关
    /// 任务卡死。
    Subtree,
    /// 级联闭包：依赖边 ∪ 父子边——「我的全部下游」。级联取消用此
    /// 形态（依赖取消即死链、父子取消即僵尸，两边都要追）。
    CascadeUnion,
}

impl BoardStore {
    /// Open (or create) the board database at `db_path`.
    ///
    /// `prefix` 是 issue 编号前缀（如 `NB` → ``）；仅首次建库时生效
    /// （之后以 `board_meta.number_prefix` 为准，改前缀需显式迁移）。
    pub fn open(db_path: &Path, prefix: &str) -> Result<Self, String> {
        let conn = db::init_db(db_path)?;
        conn.execute(
            "INSERT OR IGNORE INTO board_meta(key, value) VALUES('number_prefix', ?1)",
            params![prefix],
        )
        .map_err(|e| format!("seed number_prefix: {e}"))?;
        conn.execute(
            "INSERT OR IGNORE INTO board_meta(key, value) VALUES('issue_counter', '0')",
            [],
        )
        .map_err(|e| format!("seed issue_counter: {e}"))?;
        // msg_dedup 幂等缓存 TTL 清扫（BUG-20261110-042，best-effort：清扫
        // 失败不阻断开库——缓存多活几天无害）。open 是全进程唯一开库咽喉
        // 点（gateway 常驻 + CLI 短命进程都过这里），放这里 = 单点覆盖。
        match conn.execute(
            "DELETE FROM msg_dedup WHERE created_at < ?1",
            params![Self::now() - MSG_DEDUP_TTL_SECS],
        ) {
            Ok(n) if n > 0 => tracing::info!(
                "board: swept {n} expired msg_dedup rows (TTL {MSG_DEDUP_TTL_SECS}s)"
            ),
            Ok(_) => {}
            Err(e) => tracing::warn!("board: msg_dedup TTL sweep failed (non-fatal): {e}"),
        }
        Ok(Self {
            conn: Mutex::new(conn),
            asset_signing: std::sync::OnceLock::new(),
            wait_registry: std::sync::Arc::new(crate::wait::ReplyWaitRegistry::new()),
        })
    }

    /// 注入 dispatch 签发上下文（gateway 装配时 set 一次；重复 set 忽略）。
    pub fn set_asset_signing(&self, ctx: crate::asset_token::AssetSignContext) {
        let _ = self.asset_signing.set(ctx);
    }

    /// dispatch 签发上下文（未注入 → None，派发 prompt 不带资产段）。
    pub fn asset_signing(&self) -> Option<crate::asset_token::AssetSignContext> {
        self.asset_signing.get().cloned()
    }

    /// 评审回复等待注册表（等待事件化 2026-12-02）：`board_wait` 工具持
    /// 同一 Arc 注册等待；评论写收口 notify。open 时直建，免装配决策。
    pub fn wait_registry(&self) -> std::sync::Arc<crate::wait::ReplyWaitRegistry> {
        self.wait_registry.clone()
    }

    /// 一致性快照到 `target`（dossier 过程材料包 `process/board.db` 用）。
    /// VACUUM INTO 与每日备份（`crate::backup::vacuum_into`）共用同一快照
    /// 公式——WAL 活库直接 copy 会撕裂；目标必须不存在（调用方场景是
    /// 新建导出目录，天然满足，重复导出走新时间戳目录）。
    pub fn snapshot_into(&self, target: &Path) -> Result<(), String> {
        if target.exists() {
            return Err(format!("快照目标已存在: {}", target.display()));
        }
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        crate::backup::vacuum_into(&conn, target)
    }

    fn now() -> i64 {
        chrono::Utc::now().timestamp()
    }

    /// 触点行专用时钟：epoch **毫秒**（`board_touchpoints` 的
    /// deadline_ms / created_at / updated_at 与 audit ts_ms 同族毫秒——
    /// 绝对 deadline 是 sweep 锚点，秒/毫秒混写会让提醒拍按千倍偏差
    /// 误判；issue/comment 等老表保持秒口径不动）。
    fn now_ms() -> i64 {
        chrono::Utc::now().timestamp_millis()
    }

    // -----------------------------------------------------------------------
    // Issue CRUD
    // -----------------------------------------------------------------------

    /// 建 issue：事务内分配编号 + 写 created 活动 + 订阅创建者（及被指派者）。
    pub fn create_issue(&self, mut new: NewIssue) -> Result<Issue, String> {
        if new.title.trim().is_empty() {
            return Err("issue title must not be empty".to_string());
        }
        if let Some(at) = &new.assignee
            && new.assignee_id.as_deref().unwrap_or("").trim().is_empty()
        {
            return Err(format!("assignee {} requires assignee_id", at));
        }
        // 验收标准自动生成（根修，用户裁决：验收标准本
        // 身就应该自动生成——「我说了有 BUG，验收标准就是 BUG 被解决」）。
        // 未填 AC → 按标题/背景推导判定基准（BUG 形态=问题被修复并验证）。
        // 权威定义在 store：WSAPI/CLI/autopilot 全创建路径生效；planner
        // 子单自带 AC 不触发。空字符串/全空白视同未填。
        let ac_blank = new
            .acceptance_criteria
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .is_empty();
        // 辅助单豁免（NB-31 假 FAIL 源头根修，2026-12-15）：流程辅助单
        // （步骤单/起草单/返工单等，`is_auxiliary_new_issue`）建单时**不做**
        // ac_gen 自动推导——辅助单是工序挂件不是执行任务，其「验收」是流程
        // 语义（人工触点/步骤闸），套执行任务尺子（「目标已达成并验证」）会
        // 把实现轮标准烧进数据库（NB-23 步骤单建单即带实现轮 AC，误发车评审
        // 按它连判假 FAIL 的源头）。返工单的差距闭合清单是显式 AC（非空白），
        // 不受此豁免影响。评审侧对存量缺 AC 辅助单的兜底豁免见
        // [`crate::review`] 渲染层（is_auxiliary 参数）。
        //
        // 伞单同豁免（origin_type=project 容器单，判定真相源
        // nemesis-web plan.rs `is_umbrella_issue`，nemesis-board 内字面量
        // 先例 project_steps.rs）：伞单无工作语义（工作在子单/孙单），它
        // 自己的「验收」= 项目收口聚合评审；带 autoAC 会被
        // `join_project_review_ac` 拼进收口标准污染评审（顶层单全集含
        // 伞单）。刻意**不混入** `is_auxiliary_new_issue`——伞单是父单/项目
        // 收口判定与 auto_decide 的合法载体（is_auxiliary_issue 消费面
        // 会排除它），两套豁免语义分治。
        let origin_type = new.origin.as_ref().map(|o| o.origin_type.as_str());
        if ac_blank
            && !crate::is_auxiliary_new_issue(new.title.trim(), new.origin.as_ref())
            && origin_type != Some("project")
        {
            new.acceptance_criteria = crate::ac_gen::generate_acceptance_criteria(
                new.title.trim(),
                new.description.trim(),
            );
        }
        // 交付证据契约：AC 含 file: 类锚点 →
        // requires_evidence 自动置位。file: 锚点核的是真实文件产物，验收
        // PASS 必须有交付记录背书（评审门在 board_review）。权威定义在
        // store（WSAPI/CLI/autopilot/planner 全创建路径生效）；谓词走
        // `has_file_anchor`（拓扑分类统一定义，勿内联解析）。自动生成
        // AC 无锚点 → 不置位（语义正确：自动判定基准无文件产物）。
        // （二轮复评）：checkpoint-git 关 = 执行体无交付管线
        // （回调 payload 恒无 delivery 结构，评审门对这类单恒 FAIL——诚实
        // 但过狠）→ 建单自动置位跳过。全局 `require_delivery_evidence`
        // 开关不受此影响（显式加码照常 FAIL，gap 注明执行体未编译交付管线）。
        #[cfg(feature = "checkpoint-git")]
        let requires_evidence = new
            .acceptance_criteria
            .as_deref()
            .map(crate::anchor::has_file_anchor)
            .unwrap_or(false);
        #[cfg(not(feature = "checkpoint-git"))]
        let requires_evidence = false;

        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;

        // 编号：counter 自增（事务内串行，防并发重号）。
        tx.execute(
            "UPDATE board_meta SET value = CAST(CAST(value AS INTEGER) + 1 AS TEXT)
             WHERE key = 'issue_counter'",
            [],
        )
        .map_err(|e| e.to_string())?;
        let counter: i64 = tx
            .query_row(
                "SELECT CAST(value AS INTEGER) FROM board_meta WHERE key = 'issue_counter'",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        let prefix: String = tx
            .query_row(
                "SELECT value FROM board_meta WHERE key = 'number_prefix'",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        let number = format!("{}-{}", prefix, counter);

        let now = Self::now();
        let status = IssueStatus::Backlog.as_str();
        // 引用完整性（系统性检查）：parent_issue_id / project_id
        // 两列无 REFERENCES 约束（schema 仅依赖表带 FK），建单时不校验 =
        // 悬空引用直接落库（下游父链遍历/项目归组/档案导出全会踩空）。
        validate_issue_refs_on(&tx, new.parent_issue_id, new.project_id, None)?;
        // Swarm：required_tags 落 JSON TEXT（空 = NULL，行上少一坨 "[]"）。
        let required_tags_json = if new.required_tags.is_empty() {
            None
        } else {
            Some(serde_json::to_string(&new.required_tags).map_err(|e| e.to_string())?)
        };
        // 环境能力硬条件（批）：同 required_tags 的 JSON TEXT 形态。
        let required_capabilities_json = if new.required_capabilities.is_empty() {
            None
        } else {
            Some(serde_json::to_string(&new.required_capabilities).map_err(|e| e.to_string())?)
        };
        // 来源坐标映射（外循环域剥离批 C-1，v21）：JSON TEXT 形态，空 map
        // 落 ''（列 DEFAULT 同形；board 只存取不解释）。origin 缺席同样落
        // ''——列 NOT NULL，绑 NULL 会让所有无 origin 建单撞约束。
        let origin_meta_json = new
            .origin
            .as_ref()
            .map(|o| serde_json::to_string(&o.origin_meta).map_err(|e| e.to_string()))
            .transpose()?
            .unwrap_or_default();
        tx.execute(
            "INSERT INTO issue (number, title, description, status, priority,
                assignee_type, assignee_id, creator_type, creator_id,
                parent_issue_id, project_id, due_date, position,
                acceptance_criteria, origin_type, origin_id, origin_meta,
                required_role, required_tags, required_profession, required_capabilities,
                required_backend, requires_evidence, quality, unattended, milestone, created_at, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27,?28)",
            params![
                number,
                new.title,
                new.description,
                status,
                new.priority,
                new.assignee.map(|a| a.as_str()),
                new.assignee_id,
                new.creator.kind,
                new.creator.id,
                new.parent_issue_id,
                new.project_id,
                new.due_date,
                counter, // position 默认 = counter：先建在前，稳定排序
                new.acceptance_criteria,
                new.origin.as_ref().map(|o| o.origin_type.as_str()),
                new.origin.as_ref().map(|o| o.origin_id.as_str()),
                origin_meta_json,
                new.required_role
                    .as_deref()
                    .filter(|s| !s.trim().is_empty()),
                required_tags_json,
                new.required_profession
                    .as_deref()
                    .filter(|s| !s.trim().is_empty()),
                required_capabilities_json,
                new.required_backend
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                requires_evidence,
                new.quality.trim(),
                new.unattended.map(|b| b as i64),
                new.milestone as i64,
                now,
                now, // updated_at（BUG-20261126-136：此前错引 ?27 复用 created_at 槽位）
            ],
        )
        .map_err(|e| e.to_string())?;
        let id = tx.last_insert_rowid();

        insert_activity(
            &tx,
            id,
            &new.creator,
            "created",
            Some(&format!("issue {number} created")),
            now,
        )?;
        insert_subscriber(&tx, id, &new.creator, "creator")?;
        if let (Some(at), Some(aid)) = (&new.assignee, &new.assignee_id) {
            insert_activity(
                &tx,
                id,
                &new.creator,
                "assigned",
                Some(&format!("{} → {at}/{aid}", new.creator.id)),
                now,
            )?;
            insert_subscriber(&tx, id, &Actor::new(at.as_str(), aid), "assignee")?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        // 先释放连接锁再走 get_issue（其内部会重新 lock 同一把 Mutex——
        // 持锁重入即死锁，见 nemesis-data 同类教训）。
        drop(conn);

        self.get_issue(id)
    }

    /// 按 id 取 issue；不存在报错。
    pub fn get_issue(&self, id: i64) -> Result<Issue, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT * FROM issue WHERE id = ?1",
            params![id],
            row_to_issue,
        )
        .optional()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("issue {id} not found"))
    }

    /// 按编号取（如 ``）；不存在报错。
    pub fn get_issue_by_number(&self, number: &str) -> Result<Issue, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT * FROM issue WHERE number = ?1",
            params![number],
            row_to_issue,
        )
        .optional()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("issue {number} not found"))
    }

    // -----------------------------------------------------------------------
    // 依赖表（Swarm：批内拆解依赖边；补派触发器的双向查询）
    // -----------------------------------------------------------------------

    /// 整体替换 issue 的依赖边（planner 落库路径；空切片 = 清空）。
    /// 引用不存在的 issue id 由 FK 约束诚实拒绝。
    pub fn set_issue_dependencies(&self, issue_id: i64, depends_on: &[i64]) -> Result<(), String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM issue_dependency WHERE issue_id = ?1",
            params![issue_id],
        )
        .map_err(|e| e.to_string())?;
        for &dep in depends_on {
            tx.execute(
                "INSERT OR IGNORE INTO issue_dependency (issue_id, depends_on) VALUES (?1, ?2)",
                params![issue_id, dep],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())
    }

    /// 本 issue 依赖哪些 issue（派发闸：依赖未 done 不派出）。
    pub fn dependencies_of(&self, issue_id: i64) -> Result<Vec<i64>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT depends_on FROM issue_dependency WHERE issue_id = ?1 ORDER BY depends_on",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![issue_id], |r| r.get::<_, i64>(0))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 哪些 issue 依赖本 issue（补派触发器：X done 后扫它的 dependents）。
    pub fn dependents_of(&self, issue_id: i64) -> Result<Vec<i64>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT issue_id FROM issue_dependency WHERE depends_on = ?1 ORDER BY issue_id",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![issue_id], |r| r.get::<_, i64>(0))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 全表依赖边 (issue_id, depends_on)——DAG 全景图/列表批量徽标的单查询
    /// 数据源（替代逐单 dependencies_of 的 N+1；两个索引都建在依赖表上）。
    pub fn all_dependency_edges(&self) -> Result<Vec<(i64, i64)>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT issue_id, depends_on FROM issue_dependency ORDER BY issue_id, depends_on",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 全表轻投影 id → (number, status)——依赖徽标要展示上游编号与状态，
    /// 但不需要整行；三列全表读，千行毫秒级（issue.list 单查询配套）。
    pub fn issue_briefs(&self) -> Result<std::collections::HashMap<i64, (String, String)>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("SELECT id, number, status FROM issue")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        let mut map = std::collections::HashMap::new();
        for row in rows {
            let (id, number, status) = row.map_err(|e| e.to_string())?;
            map.insert(id, (number, status));
        }
        Ok(map)
    }

    /// 全表 (id, parent_issue_id, status) 轻读——看板等人缺口徽标批量
    /// 投影（前端 `waiting_gap`；子树聚合在调用方内存做，不 N+1）。
    pub fn issue_parent_status_briefs(&self) -> Result<Vec<(i64, Option<i64>, String)>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("SELECT id, parent_issue_id, status FROM issue")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    /// 列出某父单的全部子单（创建顺序；无子单返回空 vec）。
    pub fn list_children(&self, parent_id: i64) -> Result<Vec<Issue>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("SELECT * FROM issue WHERE parent_issue_id = ?1 ORDER BY id ASC")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![parent_id], row_to_issue)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 后代集合 BFS（SAN-08/06，横扫加固）：`root_ids` 的全部
    /// 可达后代（**不含 root 自身**），BFS 序，visited 防环（依赖图理论
    /// 无环，手工建单可造环——防御性截断）。**所有可达节点都返回**（含
    /// 终态单）——「穿过终态单继续下探」正是 SAN-06 需要的能力（done 子单
    /// 之下的 cancelled 孙单）；终态过滤是调用方语义（级联取消只动非终态）。
    /// 边查询失败按空处理 + WARN（与级联取消既有容错一致），节点读取失败
    /// 跳过。
    pub fn descendants(&self, root_ids: &[i64], edges: DescendantEdges) -> Vec<Issue> {
        let mut visited: std::collections::HashSet<i64> = root_ids.iter().copied().collect();
        let mut queue: std::collections::VecDeque<i64> = root_ids.iter().copied().collect();
        let mut out = Vec::new();
        while let Some(cur) = queue.pop_front() {
            let mut next_ids: Vec<i64> = Vec::new();
            if edges == DescendantEdges::CascadeUnion {
                match self.dependents_of(cur) {
                    Ok(v) => next_ids = v,
                    Err(e) => {
                        tracing::warn!("[Board] descendants: dependents_of({cur}) 查询失败：{e}")
                    }
                }
            }
            match self.list_children(cur) {
                Ok(children) => next_ids.extend(children.iter().map(|c| c.id)),
                Err(e) => {
                    tracing::warn!("[Board] descendants: list_children({cur}) 查询失败：{e}")
                }
            }
            for id in next_ids {
                if visited.insert(id)
                    && let Ok(issue) = self.get_issue(id)
                {
                    out.push(issue);
                    queue.push_back(id);
                }
            }
        }
        out
    }

    /// 列表（动态 WHERE + 稳定排序：position ASC, id DESC）。
    pub fn list_issues(&self, filter: &IssueFilter) -> Result<Vec<Issue>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut sql = String::from("SELECT * FROM issue WHERE 1=1");
        let mut args: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();

        if let Some(st) = &filter.status {
            sql.push_str(&format!(" AND status = ?{}", args.len() + 1));
            args.push(Box::new(st.as_str().to_string()));
        }
        if let Some((at, aid)) = &filter.assignee {
            sql.push_str(&format!(
                " AND assignee_type = ?{} AND assignee_id = ?{}",
                args.len() + 1,
                args.len() + 2
            ));
            args.push(Box::new(at.as_str().to_string()));
            args.push(Box::new(aid.clone()));
        }
        if let Some(pid) = filter.project_id {
            sql.push_str(&format!(" AND project_id = ?{}", args.len() + 1));
            args.push(Box::new(pid));
        }
        if let Some(pri) = filter.priority {
            sql.push_str(&format!(" AND priority = ?{}", args.len() + 1));
            args.push(Box::new(pri));
        }
        let q = filter.query.as_deref().unwrap_or("").trim().to_string();
        if !q.is_empty() {
            // （BUG-163）：搜索词按字面匹配——`%`/`_` 是 SQL LIKE
            // 通配符，不转义会把 `parse_json` 搜成 `parseXjson`、`a%b`
            // 搜成 `ab`（用户面语义错配）。
            sql.push_str(&format!(
                " AND (number LIKE ?{n} ESCAPE '\\' OR title LIKE ?{n} ESCAPE '\\')",
                n = args.len() + 1
            ));
            args.push(Box::new(format!("%{}%", escape_like(&q))));
        }
        // / 用户面默认排除三旗标（Default false = 全量，既有内部
        // 调用行为不变；WSAPI issue.list 按入参映射，见 handlers/board.rs
        // build_filter）。
        if filter.exclude_cancelled {
            sql.push_str(" AND status != 'cancelled'");
        }
        if filter.exclude_hidden {
            sql.push_str(" AND hidden = 0");
        }
        if filter.exclude_archived_projects {
            // 无项目单（project_id IS NULL）不受归档排除影响。
            sql.push_str(
                " AND (project_id IS NULL OR project_id NOT IN \
                 (SELECT id FROM project WHERE status = 'archived'))",
            );
        }
        sql.push_str(" ORDER BY position ASC, id DESC");

        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let refs: Vec<&dyn rusqlite::types::ToSql> = args.iter().map(|b| b.as_ref()).collect();
        let rows = stmt
            .query_map(refs.as_slice(), row_to_issue)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 批量给已取消单打 hidden 标记（列表页「清理」出口）。
    /// hidden 语义只属于取消单清理：非 cancelled 单**报错**（不静默跳过
    /// ——批量调用的调用方需要知道哪个 id 不合法）；幂等（已 hidden 的
    /// 取消单原样计入）。每单写一条 `issue_bulk_archive` 活动审计。
    /// 返回打标后的 issue 列表（与入参同序）。
    pub fn bulk_archive_cancelled(&self, ids: &[i64], actor: &Actor) -> Result<Vec<Issue>, String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let now = Self::now();
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let old: Issue = tx
                .query_row(
                    "SELECT * FROM issue WHERE id = ?1",
                    params![id],
                    row_to_issue,
                )
                .optional()
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("issue {id} not found"))?;
            if old.status.as_str() != "cancelled" {
                return Err(format!(
                    "issue {} 不是已取消单（status={}），拒绝打 hidden 标记",
                    old.number,
                    old.status.as_str()
                ));
            }
            tx.execute(
                "UPDATE issue SET hidden = 1, updated_at = ?2 WHERE id = ?1",
                params![id, now],
            )
            .map_err(|e| e.to_string())?;
            insert_activity(
                &tx,
                *id,
                actor,
                "issue_bulk_archive",
                Some(&format!(
                    "取消单清理：{}「{}」永久收起（hidden）",
                    old.number, old.title
                )),
                now,
            )?;
            out.push(Issue {
                hidden: true,
                ..old
            });
        }
        tx.commit().map_err(|e| e.to_string())?;
        // 先释放连接锁再走查询（持锁重入即死锁，见 create_issue 同款注释）。
        drop(conn);
        Ok(out)
    }

    /// 字段级部分更新（status/assignee 不走这里——分别走 [`Self::transition_issue`]
    /// / [`Self::assign_issue`] 保证审计）。变更字段写 updated 活动。
    pub fn update_issue(
        &self,
        id: i64,
        patch: &IssuePatch,
        actor: &Actor,
    ) -> Result<Issue, String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let old: Issue = tx
            .query_row(
                "SELECT * FROM issue WHERE id = ?1",
                params![id],
                row_to_issue,
            )
            .optional()
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("issue {id} not found"))?;

        let mut changes: Vec<String> = Vec::new();
        let title = apply_patch(&mut changes, "title", &old.title, &patch.title);
        let description = apply_patch(
            &mut changes,
            "description",
            &old.description,
            &patch.description,
        );
        let priority = apply_patch(&mut changes, "priority", &old.priority, &patch.priority);
        let project_id = apply_set_opt(
            &mut changes,
            "project_id",
            &old.project_id,
            &patch.project_id,
        );
        let due_date = apply_set_opt(&mut changes, "due_date", &old.due_date, &patch.due_date);
        let position = apply_patch(&mut changes, "position", &old.position, &patch.position);
        let acceptance_criteria = apply_set_opt(
            &mut changes,
            "acceptance_criteria",
            &old.acceptance_criteria,
            &patch.acceptance_criteria,
        );
        let parent_issue_id = apply_set_opt(
            &mut changes,
            "parent_issue_id",
            &old.parent_issue_id,
            &patch.parent_issue_id,
        );

        let now = Self::now();
        // 引用完整性（同 create_issue）：只对本 patch 实际改动的引用列校验
        // （存量数据可能带历史悬空引用，不改就不拦——校验合并值会误伤
        // 「只改标题」的普通更新）。
        if changes
            .iter()
            .any(|c| c == "parent_issue_id" || c == "project_id")
        {
            validate_issue_refs_on(&tx, parent_issue_id, project_id, Some(id))?;
        }
        tx.execute(
            "UPDATE issue SET title=?1, description=?2, priority=?3, project_id=?4,
                due_date=?5, position=?6, acceptance_criteria=?7, parent_issue_id=?8,
                updated_at=?9
             WHERE id=?10",
            params![
                title,
                description,
                priority,
                project_id,
                due_date,
                position,
                acceptance_criteria,
                parent_issue_id,
                now,
                id,
            ],
        )
        .map_err(|e| e.to_string())?;

        if !changes.is_empty() {
            insert_activity(
                &tx,
                id,
                actor,
                "updated",
                Some(&serde_json::to_string(&changes).unwrap_or_default()),
                now,
            )?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        drop(conn); // 释放锁再 get_issue（防持锁重入死锁）
        self.get_issue(id)
    }

    /// 改单据执行团队档（看板执行团队双档；写入收口单点——WSAPI/CLI 全走
    /// 这里，`IssuePatch` 刻意不含该字段）。`None` = 清除显式覆盖回「继承
    /// 项目档」。
    ///
    /// **改档窗口闸**（2026-11-29 拍板 #2）：只有 backlog / todo（待办类）
    /// 可改——in_progress / in_review 拒绝（在途必拦：档位变更会改变补派/
    /// 重派语义，不许执行中途换队）；done / cancelled 终态不可改，reopen
    /// 回 backlog 自然解锁；blocked 同拒（从严，放开需专项裁定）。
    /// 幂等：档位无变化不写库不动 updated_at。
    pub fn set_issue_execution(
        &self,
        id: i64,
        tier: Option<ExecutionTier>,
        actor: &Actor,
    ) -> Result<Issue, String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let old: Issue = tx
            .query_row(
                "SELECT * FROM issue WHERE id = ?1",
                params![id],
                row_to_issue,
            )
            .optional()
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("issue {id} not found"))?;
        if !matches!(old.status, IssueStatus::Backlog | IssueStatus::Todo) {
            return Err(format!(
                "执行团队只能在待办类状态（backlog/todo）修改，当前 {}：在途必拦，终态请先 reopen",
                old.status
            ));
        }
        if old.execution == tier {
            return Ok(old);
        }
        let now = Self::now();
        tx.execute(
            "UPDATE issue SET execution = ?1, updated_at = ?2 WHERE id = ?3",
            params![tier.map(|t| t.as_str()), now, id],
        )
        .map_err(|e| e.to_string())?;
        // 活动留痕带旧→新值（审计可见性；None 显示为 inherit=继承项目档）。
        let old_s = old.execution.map(|t| t.as_str()).unwrap_or("inherit");
        let new_s = tier.map(|t| t.as_str()).unwrap_or("inherit");
        insert_activity(
            &tx,
            id,
            actor,
            "execution_changed",
            Some(&format!("{old_s} → {new_s}")),
            now,
        )?;
        tx.commit().map_err(|e| e.to_string())?;
        drop(conn); // 释放锁再 get_issue（防持锁重入死锁）
        self.get_issue(id)
    }

    /// 状态机转移：非法转移拒绝；合法转移写 `status_change` 评论 +
    /// activity_log。终态不可转出。
    pub fn transition_issue(
        &self,
        id: i64,
        to: IssueStatus,
        actor: &Actor,
    ) -> Result<Issue, String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let old: Issue = tx
            .query_row(
                "SELECT * FROM issue WHERE id = ?1",
                params![id],
                row_to_issue,
            )
            .optional()
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("issue {id} not found"))?;
        let now = Self::now();
        Self::transition_issue_in_tx(&tx, &old, id, to, actor, now)?;
        tx.commit().map_err(|e| e.to_string())?;
        drop(conn); // 释放锁再 get_issue（防持锁重入死锁）
        let issue = self.get_issue(id)?;
        Ok(issue)
    }

    /// 状态机转移的事务内核（[`Self::transition_issue`] 与 `reopen_issue`
    /// 共用）：校验 + UPDATE + status_change 评论 + NB-CODE-012 审计 +
    /// activity + 指派对象通知，全部在调用方事务内执行、**不 commit**——
    /// 提交时机归调用方，让「状态转移 + 附加动作」可以放进同一事务原子
    /// 生效（根修：此前 reopen 的转移先独立 commit，后续
    /// hidden 解除失败会留下 hidden=1 的 backlog 单且无任何 API 可恢复）。
    fn transition_issue_in_tx(
        tx: &Connection,
        old: &Issue,
        id: i64,
        to: IssueStatus,
        actor: &Actor,
        now: i64,
    ) -> Result<(), String> {
        crate::state_machine::validate_transition(old.status, to)?;

        tx.execute(
            "UPDATE issue SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![to.as_str(), now, id],
        )
        .map_err(|e| e.to_string())?;

        let note = format!("{} → {}", old.status, to);
        insert_comment(tx, id, actor, &note, None, CommentType::StatusChange, now)?;

        // NB-CODE-012：人工操作者跳过评审直达 done（Backlog/Todo/InProgress →
        // Done）追加系统审计评论留痕——绕过验收链的收货必须可回查。agent 自动
        // 链（auto_accept_and_settle 等）已有「agent 验收通过」评论，不重复。
        // 审计评论失败不回滚转移（对齐 reopen_issue 的附加动作口径）。
        if to == IssueStatus::Done
            && old.status != IssueStatus::InReview
            && actor.kind != "agent"
            && let Err(e) = insert_comment(
                tx,
                id,
                &Actor::system("audit"),
                &format!(
                    "⚠ 跳过评审直达完成：{} → done（操作者 {}/{}）。本单未经验收链，如需正式验收请走 in_review。",
                    old.status, actor.kind, actor.id
                ),
                None,
                CommentType::System,
                now,
            )
        {
            tracing::warn!("issue {id}: failed to insert skip-review audit comment: {e}");
        }

        insert_activity(
            tx,
            id,
            actor,
            "status_changed",
            Some(
                &serde_json::json!({ "from": old.status.as_str(), "to": to.as_str() }).to_string(),
            ),
            now,
        )?;
        // 站内通知：指派对象（非操作者本人）收到状态变化——状态在
        // 看板列可见，订阅者不推（避免 worker 回报写回时对创建者双份轰炸：
        // 评论通知已覆盖）。
        if let (Some(at), Some(aid)) = (&old.assignee, &old.assignee_id) {
            let assignee_actor = Actor::new(at.as_str(), aid);
            if assignee_actor != *actor {
                insert_notification(
                    tx,
                    &NewNotification {
                        recipient: assignee_actor,
                        kind: notification_kind::STATUS_CHANGED.to_string(),
                        title: format!("{} {}", old.number, old.title),
                        content: note.clone(),
                        issue_id: Some(id),
                    },
                    now,
                )?;
            }
        }
        Ok(())
    }

    /// 派发送达失败回退：任务从未开始（RPC 送达失败），
    /// 把派发推进出的 in_progress 回退到派发前状态，并把派发回填的指派
    /// 恢复为派发前的值——字段与事实重新对齐（⛔ 派发失败评论已由调用方
    /// 落，本方法补状态/指派/审计三件）。
    ///
    /// 专用系统路径，不走 [`crate::state_machine`]：InProgress→Backlog/Todo
    /// 的通用放行会稀释状态机语义（人工 issue.status 不应能把在跑任务拉
    /// 回待办）；此处守卫「当前必须仍是 in_progress 且派发前不是」——
    /// 人工同刻挪过状态就让位（返回 Ok(false) 不报错，竞态让位语义）。
    /// **在途派发守卫**（多角度审计-13）：本单已有新派发在途
    /// （dispatched/running——并发触发源在 finish_dispatch(failed) 与本
    /// 回退之间抢到 claim）同样让位——把状态回退会谎报在跑任务的状态位，
    /// 停车场 sweep 还可能把回退出的单再派一遍。
    pub fn rollback_dispatch_failure(
        &self,
        id: i64,
        prev_status: IssueStatus,
        prev_assignee: Option<AssignmentType>,
        prev_assignee_id: Option<String>,
        actor: &Actor,
    ) -> Result<bool, String> {
        let old = self.get_issue(id)?;
        if old.status != IssueStatus::InProgress || prev_status == IssueStatus::InProgress {
            return Ok(false);
        }
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let now = Self::now();
        let n = tx
            .execute(
                "UPDATE issue SET status = ?1, assignee_type = ?2, assignee_id = ?3, updated_at = ?4
                 WHERE id = ?5 AND status = ?6
                   AND NOT EXISTS (SELECT 1 FROM issue_dispatch
                                   WHERE issue_id = ?5 AND state IN (?7, ?8))",
                params![
                    prev_status.as_str(),
                    prev_assignee.map(|a| a.as_str()),
                    prev_assignee_id,
                    now,
                    id,
                    IssueStatus::InProgress.as_str(),
                    dispatch_state::DISPATCHED,
                    dispatch_state::RUNNING,
                ],
            )
            .map_err(|e| e.to_string())?;
        if n == 0 {
            // 竞态让位：状态已被挪走，或有新派发在途——不回退不留审计
            // （tx 随返回丢弃，半截写入自动回滚）。
            return Ok(false);
        }
        insert_activity(
            &tx,
            id,
            actor,
            "dispatch_rolled_back",
            Some(&format!(
                "送达失败回退：in_progress → {}（指派恢复为 {}）",
                prev_status,
                prev_assignee_id.as_deref().unwrap_or("（无）"),
            )),
            now,
        )?;
        tx.commit().map_err(|e| e.to_string())?;
        drop(conn); // 释放锁再 get_issue（防持锁重入死锁）
        Ok(true)
    }

    /// reopen（发现④）：`cancelled → backlog`，取消单回到待办，
    /// 中断恢复从此有产品路径（此前只能 SQL 手术）。非 cancelled 来源
    /// **loud 拒绝**（done 的重开是另一语义，本轮不做）；已 hidden 的取消单
    /// reopen 时解除 hidden（hidden 只属于取消单清理语义，单子已复活就
    /// 必须重新可）；追加系统审计评论（谁/何时/从何状态）。WSAPI
    /// `issue.reopen` 与 CLI `issue reopen` 共用本单一后端。
    ///
    /// **单事务原子**（根修）：状态转移、hidden 解除、
    /// reopen 审计评论同事务提交——此前转移先独立 commit、附加动作在第二个
    /// 事务里，后者失败会留下 hidden=1 的 backlog 单（列表恒排除 hidden、
    /// reopen 前置只认 cancelled），无任何 API 可恢复的永久僵尸。父单/上游
    /// 存活校验同样收进事务内 fresh 读，消除校验与转移之间的竞态窗口。
    pub fn reopen_issue(&self, id: i64, actor: &Actor) -> Result<Issue, String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        // 本单 fresh 读（事务内——旧形态读在事务外，与转移之间有 TOCTOU）。
        let old: Issue = tx
            .query_row(
                "SELECT * FROM issue WHERE id = ?1",
                params![id],
                row_to_issue,
            )
            .optional()
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("issue {id} not found"))?;
        if old.status != IssueStatus::Cancelled {
            return Err(format!(
                "{} 当前状态为 {}，只有已取消（cancelled）单可 reopen",
                old.number, old.status
            ));
        }
        // 父单存活校验（F）：父单已取消的子单不可单独复活——任务线
        // 还死着，复活出来的子单会被派发父单存活闸拦成永久 backlog 僵尸。
        // 正确顺序：先 reopen 父单，再逐单复活子单。
        if let Some(pid) = old.parent_issue_id {
            let parent: Issue = tx
                .query_row(
                    "SELECT * FROM issue WHERE id = ?1",
                    params![pid],
                    row_to_issue,
                )
                .optional()
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("issue {pid} not found"))?;
            if parent.status == IssueStatus::Cancelled {
                return Err(format!(
                    "父单 {} 已取消：子单不可单独 reopen，请先 reopen 父单",
                    parent.number
                ));
            }
        }
        // 依赖上游存活校验（SAN-07，横扫加固）：上游依赖仍是
        // cancelled 的单不可单独复活——依赖闸（dispatch_subissue_auto_with_config）
        // 只认上游 done，复活出来的单永远等不到发车，是隐藏更深的 backlog
        // 僵尸。正确顺序：先恢复全部上游，再 reopen 本单。
        {
            let mut stmt = tx
                .prepare(
                    "SELECT depends_on FROM issue_dependency WHERE issue_id = ?1 ORDER BY depends_on",
                )
                .map_err(|e| e.to_string())?;
            let ups = stmt
                .query_map(params![id], |r| r.get::<_, i64>(0))
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            for up_id in ups {
                let up: Issue = tx
                    .query_row(
                        "SELECT * FROM issue WHERE id = ?1",
                        params![up_id],
                        row_to_issue,
                    )
                    .map_err(|e| e.to_string())?;
                if up.status == IssueStatus::Cancelled {
                    return Err(format!(
                        "上游依赖 {} 已取消：本单不可单独 reopen，请先恢复上游",
                        up.number
                    ));
                }
            }
        }
        // 状态机唯一终态出口 cancelled→backlog（transition_issue_in_tx 自带
        // status_change 评论 + activity + 指派对象通知），随后 hidden 解除 +
        // reopen 审计评论——三件事同一事务，任一步失败整体回滚不留半截状态。
        let now = Self::now();
        Self::transition_issue_in_tx(&tx, &old, id, IssueStatus::Backlog, actor, now)?;
        tx.execute(
            "UPDATE issue SET hidden = 0, updated_at = ?2 WHERE id = ?1 AND hidden = 1",
            params![id, now],
        )
        .map_err(|e| e.to_string())?;
        insert_comment(
            &tx,
            id,
            &Actor::system("board"),
            &format!(
                "♻ {}「{}」由 {}/{} reopen：cancelled → backlog（时间见本条评论时间戳）",
                old.number, old.title, actor.kind, actor.id,
            ),
            None,
            CommentType::System,
            now,
        )?;
        tx.commit().map_err(|e| e.to_string())?;
        drop(conn); // 释放锁再 get_issue（防持锁重入死锁）
        self.get_issue(id)
    }

    /// 指派 / 改派 / 清空指派（`assignee = None` 清空）。写 assigned 活动 +
    /// 自动订阅被指派者。
    pub fn assign_issue(
        &self,
        id: i64,
        assignee: Option<AssignmentType>,
        assignee_id: Option<String>,
        actor: &Actor,
    ) -> Result<Issue, String> {
        if let Some(at) = assignee {
            let aid = assignee_id.as_deref().unwrap_or("").trim();
            if aid.is_empty() {
                return Err(format!("assignee {at} requires assignee_id"));
            }
        }
        if assignee.is_none() != assignee_id.is_none() {
            return Err("assignee and assignee_id must be set together".to_string());
        }

        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let old: Issue = tx
            .query_row(
                "SELECT * FROM issue WHERE id = ?1",
                params![id],
                row_to_issue,
            )
            .optional()
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("issue {id} not found"))?;

        let now = Self::now();
        tx.execute(
            "UPDATE issue SET assignee_type = ?1, assignee_id = ?2, updated_at = ?3 WHERE id = ?4",
            params![assignee.map(|a| a.as_str()), assignee_id, now, id,],
        )
        .map_err(|e| e.to_string())?;

        let detail = match (&assignee, &assignee_id) {
            (Some(at), Some(aid)) => format!("{at}/{aid}"),
            _ => "（清空）".to_string(),
        };
        insert_activity(
            &tx,
            id,
            actor,
            "assigned",
            Some(&format!(
                "{}: {} → {detail}",
                actor.id,
                display_assignee(&old)
            )),
            now,
        )?;
        if let (Some(at), Some(aid)) = (&assignee, &assignee_id) {
            let new_assignee = Actor::new(at.as_str(), aid);
            insert_subscriber(&tx, id, &new_assignee, "assignee")?;
            // 站内通知：指派真的变了且不是自己指自己 → 通知被指派人。
            let changed = old.assignee != assignee || old.assignee_id != assignee_id;
            if changed && new_assignee != *actor {
                insert_notification(
                    &tx,
                    &NewNotification {
                        recipient: new_assignee,
                        kind: notification_kind::ASSIGNED.to_string(),
                        title: format!("{} {}", old.number, old.title),
                        content: format!("{}/{} 把任务指派给了你", actor.kind, actor.id),
                        issue_id: Some(id),
                    },
                    now,
                )?;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        drop(conn); // 释放锁再 get_issue（防持锁重入死锁）
        self.get_issue(id)
    }

    /// 认领制原子置位（集群任务认领机制）：worker 自主接单的
    /// 存储侧。与 [`Self::assign_issue`] 的唯一差异是 UPDATE 带
    /// `assignee_id IS NULL` 守卫——先到先得，双 worker 并发认领在 SQLite
    /// 单写者 + 事务下必有一败（changes()==0 → 读当前指派诚实拒绝）。
    /// 尾装与 assign 同源：activity `claimed` + subscriber + 站内通知。
    ///
    /// `claimer` 是认领节点 id（worker 侧 `_rpc.from`，master 侧不信任信封
    /// 体自报——由调用方传入权威身份）。
    pub fn claim_issue(&self, id: i64, claimer: &str, actor: &Actor) -> Result<Issue, String> {
        let claimer = claimer.trim();
        if claimer.is_empty() {
            return Err("claimer must not be empty".to_string());
        }
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let old: Issue = tx
            .query_row(
                "SELECT * FROM issue WHERE id = ?1",
                params![id],
                row_to_issue,
            )
            .optional()
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("issue {id} not found"))?;

        let now = Self::now();
        let changed = tx
            .execute(
                "UPDATE issue SET assignee_type = ?1, assignee_id = ?2, updated_at = ?3
                 WHERE id = ?4 AND assignee_id IS NULL",
                params![AssignmentType::Worker.as_str(), claimer, now, id],
            )
            .map_err(|e| e.to_string())?;
        if changed == 0 {
            // 守卫未命中 = 指派在本事务前已被占（快照里的 old 即当时态）。
            return Err(match old.assignee_id.as_deref() {
                Some(a) => format!("已被 {a} 认领"),
                None => format!("issue {id} 指派状态已变化，认领未生效"),
            });
        }

        insert_activity(
            &tx,
            id,
            actor,
            "claimed",
            Some(&format!(
                "{}: {} → worker/{claimer}",
                actor.id,
                display_assignee(&old)
            )),
            now,
        )?;
        let new_assignee = Actor::new(AssignmentType::Worker.as_str(), claimer);
        insert_subscriber(&tx, id, &new_assignee, "assignee")?;
        // 站内通知：认领者与操作者不是同一方时通知认领者（自领自知，不扰）。
        if new_assignee != *actor {
            insert_notification(
                &tx,
                &NewNotification {
                    recipient: new_assignee,
                    kind: notification_kind::ASSIGNED.to_string(),
                    title: format!("{} {}", old.number, old.title),
                    content: format!("你认领了这个任务（{}/{}）", actor.kind, actor.id),
                    issue_id: Some(id),
                },
                now,
            )?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        drop(conn); // 释放锁再 get_issue（防持锁重入死锁）
        self.get_issue(id)
    }

    /// 认领资格闸（browse 过滤 + claim 复检共用的统一定义）：Ok = 可领
    /// （返回 issue 快照），Err = 诚实拒绝原因。与派发闸同口径：状态限
    /// Backlog/Todo（派发前态）、未指派、叶子单（父单/容器单不可领）、
    /// 无在途派发、依赖全 Done（防认领绕过拆解依赖序）。职能/tier 硬闸
    /// 不在此处（需要集群注册表的节点声明，属调用方职责——nemesisbot
    /// board_bus 的 claim handler 用 matcher 严格档判定）。
    pub fn claimable_check(&self, issue_id: i64) -> Result<Issue, String> {
        let issue = self.get_issue(issue_id)?;
        if !matches!(issue.status, IssueStatus::Backlog | IssueStatus::Todo) {
            return Err(format!(
                "issue 处于 {} 状态（可认领：backlog/todo）",
                issue.status
            ));
        }
        if let Some(a) = issue.assignee_id.as_deref() {
            return Err(format!("已被 {a} 认领"));
        }
        if !self.list_children(issue.id)?.is_empty() {
            return Err("父单/容器单不可认领（请认领其叶子子单）".to_string());
        }
        if self.has_active_dispatch(issue.id)? {
            return Err("该 issue 已有进行中的派发".to_string());
        }
        for dep in self.dependencies_of(issue.id)? {
            let d = self.get_issue(dep)?;
            if d.status != IssueStatus::Done {
                return Err(format!(
                    "依赖未完成：{}/{} 处于 {}",
                    d.number, d.title, d.status
                ));
            }
        }
        Ok(issue)
    }

    /// 认领回滚（守卫式清空）：claim 后派发失败时把单子退回待领池——
    /// **只在 assignee 仍是认领者本人时**清空。claim→dispatch 窗口内并发
    /// 派发赢家（dashboard 手动派发/autopilot 补派抢先 [`Self::try_claim_dispatch`]
    /// 并回填自己的 assignee）不得被踩：无条件清空会抹掉在途派发的指派
    /// （「派发即指派」的字段与事实脱节回归）。返回是否执行了清空
    /// （false = 让位，单子归并发赢家）。守卫 UPDATE 与 [`Self::claim_issue`]
    /// 同族（SQLite 单写者 + 事务下原子）。
    pub fn rollback_claim(&self, id: i64, claimer: &str, actor: &Actor) -> Result<bool, String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let now = Self::now();
        let changed = tx
            .execute(
                "UPDATE issue SET assignee_type = NULL, assignee_id = NULL, updated_at = ?1
                 WHERE id = ?2 AND assignee_type = ?3 AND assignee_id = ?4",
                params![now, id, AssignmentType::Worker.as_str(), claimer],
            )
            .map_err(|e| e.to_string())?;
        if changed > 0 {
            insert_activity(
                &tx,
                id,
                actor,
                "assigned",
                Some(&format!("认领派发失败回滚：worker/{claimer} → （清空）")),
                now,
            )?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(changed > 0)
    }

    /// 看板拖拽：原子地完成「状态转移 + 列内排序」——同列重排只改
    /// position（不触发状态机，写 reordered 活动）；跨列拖动走状态机校验并写
    /// status_change 评论 + 指派对象通知（与 [`Self::transition_issue`] 同套
    /// 审计/通知语义，只是把两次写合并进一个事务）。
    pub fn move_issue(
        &self,
        id: i64,
        to: IssueStatus,
        position: i64,
        actor: &Actor,
    ) -> Result<Issue, String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let old: Issue = tx
            .query_row(
                "SELECT * FROM issue WHERE id = ?1",
                params![id],
                row_to_issue,
            )
            .optional()
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("issue {id} not found"))?;

        let status_changed = old.status != to;
        if status_changed {
            crate::state_machine::validate_transition(old.status, to)?;
        }

        let now = Self::now();
        tx.execute(
            "UPDATE issue SET status = ?1, position = ?2, updated_at = ?3 WHERE id = ?4",
            params![to.as_str(), position, now, id],
        )
        .map_err(|e| e.to_string())?;

        if status_changed {
            let note = format!("{} → {}", old.status, to);
            insert_comment(&tx, id, actor, &note, None, CommentType::StatusChange, now)?;
            insert_activity(
                &tx,
                id,
                actor,
                "status_changed",
                Some(
                    &serde_json::json!({
                        "from": old.status.as_str(),
                        "to": to.as_str(),
                        "position": position,
                    })
                    .to_string(),
                ),
                now,
            )?;
            if let (Some(at), Some(aid)) = (&old.assignee, &old.assignee_id) {
                let assignee_actor = Actor::new(at.as_str(), aid);
                if assignee_actor != *actor {
                    insert_notification(
                        &tx,
                        &NewNotification {
                            recipient: assignee_actor,
                            kind: notification_kind::STATUS_CHANGED.to_string(),
                            title: format!("{} {}", old.number, old.title),
                            content: note,
                            issue_id: Some(id),
                        },
                        now,
                    )?;
                }
            }
        } else {
            insert_activity(
                &tx,
                id,
                actor,
                "reordered",
                Some(&serde_json::json!({ "position": position }).to_string()),
                now,
            )?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        drop(conn); // 释放锁再 get_issue（防持锁重入死锁）
        self.get_issue(id)
    }

    // -----------------------------------------------------------------------
    // 评论 / 时间线 / 订阅
    // -----------------------------------------------------------------------

    /// 加评论（订阅作者 + commented 活动 + 站内通知：普通评论通知
    /// （订阅者 ∪ 指派 − 作者），@提及优先；status_change/system 评论
    /// 不通知——状态转移自有通知，系统写回由调用方决定）。
    pub fn add_comment(&self, new: NewComment) -> Result<Comment, String> {
        if new.content.trim().is_empty() {
            return Err("comment content must not be empty".to_string());
        }
        // BUG-20261114-031 横向同族修复：add_comment_on 是多写序列（评论 +
        // 订阅 + 活动 + N 条通知），锁只保证「与其他调用方不交错」，不保证
        // 「写序列自身原子」——中途失败（如通知写一半出错）会残留半套状态
        // （评论在场但部分订阅者没通知）。事务包裹整体回滚。
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let comment = add_comment_on(&tx, &new)?;
        tx.commit().map_err(|e| e.to_string())?;
        // 等待事件化（2026-12-02）：进程内事件臂——评论落库成功后通知
        // 等待者（self/system 过滤在注册表判定单点 [`crate::wait::
        // accept_comment`]）。无 waiter 零开销；失败不影响写路径（通知
        // 是尽力而为，外部写入兜底轮询臂可捞）。
        self.wait_registry.notify_comment(&comment);
        Ok(comment)
    }

    /// 评论列表（issue 内按时间升序，线程展开由前端做）。
    pub fn list_comments(&self, issue_id: i64) -> Result<Vec<Comment>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("SELECT * FROM comment WHERE issue_id = ?1 ORDER BY id ASC")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![issue_id], row_to_comment)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 该单最后一条 system 评论内容（⏸ 暂缓评论去重用）；无则 None。
    pub fn last_system_comment(&self, issue_id: i64) -> Result<Option<String>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT content FROM comment
             WHERE issue_id = ?1 AND ctype = 'system'
             ORDER BY id DESC LIMIT 1",
            params![issue_id],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    /// 派发停车场候选（sweep 用）：待派态（backlog/todo）且 planner 来源
    /// 或历史上被自动派发暂缓过（⏸ 系统评论标记）。这里只做粗筛——依赖
    /// 闸 / 在途闸 / 匹配闸由 `dispatch_subissue_auto` 兜底。
    pub fn list_dispatch_park_candidates(&self) -> Result<Vec<i64>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT i.id FROM issue i
                 WHERE i.status IN (?1, ?2)
                   AND (i.origin_type = 'planner'
                        OR EXISTS (SELECT 1 FROM comment c
                                   WHERE c.issue_id = i.id AND c.ctype = 'system'
                                     AND instr(c.content, ?3) > 0))
                 ORDER BY i.id",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(
                params![
                    IssueStatus::Backlog.as_str(),
                    IssueStatus::Todo.as_str(),
                    PARK_NOTICE_MARK,
                ],
                |r| r.get::<_, i64>(0),
            )
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 送达失败重试候选（复检批扩 in_review + 多角度审计
    /// 批补账本闸）：待派态（backlog/todo）或 **in_review** 且**最后一条
    /// system 评论是送达失败标记**且**最新一条派发行 state=failed** 的单。
    /// 返回 `(issue_id, 失败次数, 末次失败 unix_secs, 状态)`——失败次数 =
    /// 标记评论条数（退避阶梯与重试预算的输入），末次失败时刻 = 退避计时
    /// 基点，状态供 sweep 分流执行器（backlog/todo → 自动派发匹配器；
    /// in_review → 重派语义：原节点在线优先，离线换榜首在线候选）。
    /// **in_review 必须在池**（复检批缺口根修）：评审 FAIL→自动重派直接走
    /// `dispatch_issue_core`（in_review 合法派发态），送达失败回滚回
    /// in_review——只捞 backlog/todo 会漏掉原始事故形态（验收实机
    /// in_review 滞留 16 分钟待人工）。
    /// **账本闸**（多角度审计批）：成功交付只写 Delivery/Comment
    /// 评论 + status_changed 审计活动，**不写 system 评论**——只看评论的话，
    /// 旧 ⛔ 标记仍是最后一条 system 评论，交付后 in_review 立即重新入池，
    /// 评审进行中就被重派（乒乓循环）。派发行账本是送达失败的权威事实源：
    /// 成功交付 finish_dispatch(done) / 重派 claim(dispatched) 都会顶掉
    /// failed 尾行，自然出池；再次送达失败 finish_dispatch(failed) 重新
    /// 入池。全部事实派生自 DB：gateway 重启不丢退避进度，不新增存储。
    /// `🛑` 转人工评论落盘后，「最后一条」不再是送达失败标记 → 出池。
    /// **标记时序闸**（闭环-13）：⛔ 必须**不早于**最新派发行
    /// completed_at——标记必须属于最近一次派发尝试。第三种 failed 终态：
    /// worker 汇报失败 / 交付守卫拦截 / 评审转人工（EscalateHuman）都只写
    /// **Comment 型**评论 + finish_dispatch(failed)，无任何 system 评论落盘
    /// ——旧 ⛔ 滞留 last-system 位时，前两闸全过、单子假阳性入池：settled
    /// 波 / 30s tick 盲重派（不带差距、与评审抢跑），且 ⛔ 计数冻结 →
    /// max_send_retries 熔断永不触发，auto_review=false 配置下是无界重派
    /// 循环。`>=`（非 `>`）：送达失败路径 finish_dispatch 与 ⛔ 落库常在同
    /// 一秒内，严格大于会把真送达失败也请出池。**粒度边界**：时间戳是
    /// unix 秒，同秒内两轮不可分辨；这依赖生产时序分离兜底——后续派发轮
    /// 的 completed_at 必然晚于 ⛔ 所在秒（自动重试必过 ≥60s 退避，人工
    /// 重派是秒级以上操作），同秒碰撞生产不可达。
    pub fn list_send_failure_candidates(
        &self,
        mark: &str,
    ) -> Result<Vec<(i64, u32, i64, String)>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT i.id,
                        (SELECT COUNT(*) FROM comment c
                         WHERE c.issue_id = i.id AND c.ctype = 'system'
                           AND instr(c.content, ?1) = 1),
                        (SELECT c.created_at FROM comment c
                         WHERE c.issue_id = i.id AND c.ctype = 'system'
                           AND instr(c.content, ?1) = 1
                         ORDER BY c.id DESC LIMIT 1),
                        i.status
                 FROM issue i
                 WHERE i.status IN (?2, ?3, ?4)
                   AND EXISTS (
                     SELECT 1 FROM comment c
                     WHERE c.issue_id = i.id AND c.ctype = 'system'
                       AND c.id = (SELECT MAX(c2.id) FROM comment c2
                                   WHERE c2.issue_id = i.id AND c2.ctype = 'system')
                       AND instr(c.content, ?1) = 1)
                   AND EXISTS (
                     SELECT 1 FROM issue_dispatch d
                     WHERE d.issue_id = i.id
                       AND d.rowid = (SELECT MAX(d2.rowid) FROM issue_dispatch d2
                                      WHERE d2.issue_id = i.id)
                       AND d.state = ?5)
                   AND (SELECT c3.created_at FROM comment c3
                        WHERE c3.issue_id = i.id AND c3.ctype = 'system'
                          AND instr(c3.content, ?1) = 1
                        ORDER BY c3.id DESC LIMIT 1)
                       >= (SELECT d3.completed_at FROM issue_dispatch d3
                           WHERE d3.issue_id = i.id
                           ORDER BY d3.rowid DESC LIMIT 1)
                 ORDER BY i.id",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(
                params![
                    mark,
                    IssueStatus::Backlog.as_str(),
                    IssueStatus::Todo.as_str(),
                    IssueStatus::InReview.as_str(),
                    dispatch_state::FAILED,
                ],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)? as u32,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 时间线（activity_log，升序）。
    pub fn list_activity(&self, issue_id: i64) -> Result<Vec<ActivityLog>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("SELECT * FROM activity_log WHERE issue_id = ?1 ORDER BY id ASC")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![issue_id], row_to_activity)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 追加一条活动（`auto_decide` 决策审计等外部写入点共用同一定义；
    /// 失败语义由调用方决定——审计是增值动作，一般只 warn）。
    pub fn add_activity(
        &self,
        issue_id: i64,
        actor: &Actor,
        action: &str,
        details: Option<&str>,
    ) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        insert_activity(&conn, issue_id, actor, action, details, Self::now())
    }

    /// 最近一条 `auto_decide` 活动（打回/循环升级防抖判定用）。
    /// 返回 (activity 行 id, details JSON 里的 decision 词)。决策词缺席或
    /// details 非 JSON = 空串。无任何 auto_decide = None。
    pub fn latest_auto_decide(&self, issue_id: i64) -> Result<Option<(i64, String)>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, details FROM activity_log
                 WHERE issue_id = ?1 AND action = 'auto_decide'
                 ORDER BY id DESC LIMIT 1",
            )
            .map_err(|e| e.to_string())?;
        let row = stmt
            .query_row(params![issue_id], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
            })
            .optional()
            .map_err(|e| e.to_string())?;
        Ok(row.map(|(id, details)| {
            let decision = auto_decide_word(details.as_deref()).unwrap_or_default();
            (id, decision)
        }))
    }

    /// 指定活动之后是否有人工（admin kind）活动（循环升级防抖的打回放行
    /// 判定：review.retrigger 落 admin 评论先于评审发车，此处可观测）。
    pub fn has_admin_activity_after(&self, issue_id: i64, after_id: i64) -> Result<bool, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM activity_log
                 WHERE issue_id = ?1 AND id > ?2 AND actor_type = 'admin'",
                params![issue_id, after_id],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        Ok(n > 0)
    }

    /// 返工轮数预算重置纪元（打回重开，用户裁决）：`review.
    /// retrigger` 打回升级停车单时写入 board_meta，`try_parent_remediation`
    /// 计轮只数纪元后的「返工：」子单——人工重新决策 = 自动验收重新开始。
    /// 无纪元键 = 0（计全部历史，旧行为）。
    pub fn remediation_reset_epoch(&self, issue_id: i64) -> i64 {
        let key = format!("remediation_reset:{issue_id}");
        self.get_meta(&key)
            .ok()
            .flatten()
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0)
    }

    /// 最近活动流（决策视图数据源）：按 id 降序（插入序，不受同秒
    /// 时间戳打平影响），可选按 action 过滤，JOIN issue 补编号/标题。
    /// 决策流最近活动（UAT F- 面板查询面：默认从最新起）。
    pub fn list_recent_activity(
        &self,
        limit: u32,
        action_filter: Option<&str>,
    ) -> Result<Vec<crate::models::AuditDecisionRow>, String> {
        self.list_recent_activity_paged(limit, 0, action_filter)
    }

    /// 决策流最近活动（带 offset 翻页：`ORDER BY id DESC LIMIT ? OFFSET ?`）。
    /// 刷屏类记录（如滞留档案重复入账）会把最新决策挤出 limit 窗口——
    /// 无 offset 时面板在最坏情况下永远翻不到新记录（实测）。
    pub fn list_recent_activity_paged(
        &self,
        limit: u32,
        offset: u32,
        action_filter: Option<&str>,
    ) -> Result<Vec<crate::models::AuditDecisionRow>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT a.*, i.number AS issue_number, i.title AS issue_title
                 FROM activity_log a JOIN issue i ON i.id = a.issue_id
                 WHERE (?1 IS NULL OR a.action = ?1)
                 ORDER BY a.id DESC LIMIT ?2 OFFSET ?3",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![action_filter, limit, offset], |row| {
                Ok(crate::models::AuditDecisionRow {
                    activity: row_to_activity(row)?,
                    issue_number: row.get("issue_number")?,
                    issue_title: row.get("issue_title")?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 回滚先例查询（判例沉淀）：从活动账本捞「自动决策被人工回滚」的
    /// 历史记录（`audit_rollback:` / `done_rollback:` 标记行），JOIN 单据
    /// 补编号/标题；audit_rollback 进一步回查原 `auto_decide` 决策详情。
    /// 产出是**历史事实数据**——调用方渲染进评审提示词时必须带数据非指令
    /// 护栏（`nemesis_prompts::board::render_precedents_block`）。
    pub fn list_rollback_precedents(
        &self,
        limit: u32,
    ) -> Result<Vec<crate::models::RollbackPrecedent>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT a.*, i.number AS issue_number, i.title AS issue_title
                 FROM activity_log a JOIN issue i ON i.id = a.issue_id
                 WHERE a.action = 'status_changed'
                   AND (a.details LIKE 'audit_rollback:%' OR a.details LIKE 'done_rollback:%')
                 ORDER BY a.id DESC LIMIT ?1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![limit], |row| {
                Ok((
                    row_to_activity(row)?,
                    row.get::<_, String>("issue_number")?,
                    row.get::<_, String>("issue_title")?,
                ))
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            let (activity, issue_number, issue_title) = row.map_err(|e| e.to_string())?;
            let details = activity.details.as_deref().unwrap_or("");
            let (decision, rollback_reason) = if let Some(rest) =
                details.strip_prefix("audit_rollback:")
            {
                // 回查原 auto_decide 决策详情（activity_id={id}）；原活动
                // 已不存在/不是决策类 → 空串（渲染侧自然略过摘录）。
                let orig_id = rest
                    .strip_prefix("activity_id=")
                    .and_then(|s| s.parse::<i64>().ok());
                let orig_details = match orig_id {
                    Some(id) => {
                        let orig: Option<ActivityLog> = conn
                            .query_row(
                                "SELECT * FROM activity_log WHERE id = ?1 AND action = 'auto_decide'",
                                params![id],
                                row_to_activity,
                            )
                            .optional()
                            .map_err(|e| e.to_string())?;
                        orig.and_then(|a| a.details).unwrap_or_default()
                    }
                    None => String::new(),
                };
                (orig_details, String::new())
            } else {
                // done_rollback:done→in_review:{reason}——终态回滚，原因
                // 内嵌在标记行里，无独立决策记录。
                let reason = details
                    .strip_prefix("done_rollback:done→in_review:")
                    .unwrap_or("")
                    .to_string();
                ("done（自动收货）".to_string(), reason)
            };
            out.push(crate::models::RollbackPrecedent {
                rollback_activity_id: activity.id,
                issue_number,
                issue_title,
                decision,
                rollback_reason,
            });
        }
        Ok(out)
    }

    /// 审计回滚（方案②）：把一条 `auto_decide` 决策对应的单据从
    /// done 退回 in_review，绕过状态机（done 是终态——回滚是人工纠错
    /// 特权，不进 can_transition 词表），同时落 System 评论 + status_change
    /// 活动留痕。只对当前处于 done 的单据生效——再回滚（已在 in_review）
    /// 在此 loud 拒绝，非收货类决策（重派/转人工）不支持回滚。
    pub fn rollback_decision(&self, activity_id: i64) -> Result<crate::models::Issue, String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let activity: ActivityLog = tx
            .query_row(
                "SELECT * FROM activity_log WHERE id = ?1",
                params![activity_id],
                row_to_activity,
            )
            .optional()
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("活动 {activity_id} 不存在"))?;
        if activity.action != "auto_decide" {
            return Err(format!(
                "活动 {activity_id} 不是自动决策记录（action={}），不支持回滚",
                activity.action
            ));
        }
        let mut issue: crate::models::Issue = tx
            .query_row(
                "SELECT * FROM issue WHERE id = ?1",
                params![activity.issue_id],
                row_to_issue,
            )
            .optional()
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("issue {} 不存在", activity.issue_id))?;
        if issue.status != crate::models::IssueStatus::Done {
            return Err(format!(
                "issue {} 当前状态 {}，仅支持回滚已自动收货（done）的决策",
                issue.number, issue.status
            ));
        }
        // 方案② bypass：直接 UPDATE（不走 validate_transition），状态机
        // 词表不被"回滚"污染；审计痕迹照常全落。
        let now = Self::now();
        tx.execute(
            "UPDATE issue SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![crate::models::IssueStatus::InReview.as_str(), now, issue.id],
        )
        .map_err(|e| format!("rollback_decision: {e}"))?;
        let actor = Actor::system("board-audit");
        insert_comment(
            &tx,
            issue.id,
            &actor,
            "↩ 审计回滚：撤销此前「agent 验收通过并自动收货」的决策，单据退回 in_review 等待重新处置。",
            None,
            CommentType::System,
            now,
        )?;
        insert_activity(
            &tx,
            issue.id,
            &actor,
            // 与 443/593 同词表（activity action 惯用字面量）。
            "status_changed",
            Some(&format!(
                "audit_rollback:done→in_review:activity_id={activity_id}"
            )),
            now,
        )?;
        tx.commit().map_err(|e| e.to_string())?;
        issue.status = crate::models::IssueStatus::InReview;
        Ok(issue)
    }

    /// 终态回滚（看板项目档案 goal 修复）：把处于 done 的单据退回
    /// in_review。done 是状态机终态（[Self::rollback_decision] 同款裁决：
    /// 回滚是人工/护栏纠错特权，不进 can_transition 词表），故走 bypass
    /// 直改 + System 评论 + status_change 审计留痕。仅当前 done 生效——
    /// 非 done 返回 `Ok(false)`（调用方按「无需回滚」处理）。
    pub fn rollback_done_to_in_review(&self, issue_id: i64, reason: &str) -> Result<bool, String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let status: String = tx
            .query_row(
                "SELECT status FROM issue WHERE id = ?1",
                params![issue_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("issue {issue_id} 不存在"))?;
        if status != crate::models::IssueStatus::Done.as_str() {
            return Ok(false);
        }
        let now = Self::now();
        tx.execute(
            "UPDATE issue SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![crate::models::IssueStatus::InReview.as_str(), now, issue_id],
        )
        .map_err(|e| format!("rollback_done_to_in_review: {e}"))?;
        let actor = Actor::system("board-archive");
        insert_comment(
            &tx,
            issue_id,
            &actor,
            &format!("↩ 终态回滚：{reason}——单据退回 in_review 等待人工处置。"),
            None,
            CommentType::System,
            now,
        )?;
        insert_activity(
            &tx,
            issue_id,
            &actor,
            "status_changed",
            Some(&format!("done_rollback:done→in_review:{reason}")),
            now,
        )?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(true)
    }

    /// 步骤单终态重开（requirement-dev 八步流程回流）：把处于 done 的
    /// 步骤单退回 in_progress。done 是状态机终态（[Self::rollback_decision]
    /// 同款裁决：重开是流程纠错特权，不进 can_transition 词表），故走
    /// bypass 直改 + System 评论 + status_change 审计留痕。marker 用独立的
    /// `step_reopen:` 前缀——不落 `done_rollback:` 词表，避免被
    /// [`Self::list_rollback_precedents`] 判例沉淀误捞（步骤单不是自动
    /// 收货决策，语义不同）。仅当前 done 生效——非 done 返回 `Ok(false)`
    /// （调用方按「无需重开」处理，幂等）。
    pub fn reopen_done_step_issue(&self, issue_id: i64, reason: &str) -> Result<bool, String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let status: String = tx
            .query_row(
                "SELECT status FROM issue WHERE id = ?1",
                params![issue_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("issue {issue_id} 不存在"))?;
        if status != crate::models::IssueStatus::Done.as_str() {
            return Ok(false);
        }
        let now = Self::now();
        tx.execute(
            "UPDATE issue SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![
                crate::models::IssueStatus::InProgress.as_str(),
                now,
                issue_id
            ],
        )
        .map_err(|e| format!("reopen_done_step_issue: {e}"))?;
        let actor = Actor::system("board");
        insert_comment(
            &tx,
            issue_id,
            &actor,
            &format!("↩ 步骤回流：{reason}——步骤单重开（done 为终态，走流程旁路重开）。"),
            None,
            CommentType::System,
            now,
        )?;
        insert_activity(
            &tx,
            issue_id,
            &actor,
            "status_changed",
            Some(&format!("step_reopen:done→in_progress:{reason}")),
            now,
        )?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(true)
    }
    pub fn subscribe(&self, issue_id: i64, who: &Actor, reason: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        insert_subscriber(&conn, issue_id, who, reason)
    }

    /// 退订（不存在静默成功——退订是幂等意图）。
    pub fn unsubscribe(&self, issue_id: i64, who: &Actor) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "DELETE FROM issue_subscriber
             WHERE issue_id = ?1 AND subscriber_type = ?2 AND subscriber_id = ?3",
            params![issue_id, who.kind, who.id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_subscribers(&self, issue_id: i64) -> Result<Vec<Subscriber>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT issue_id, subscriber_type, subscriber_id, reason
                 FROM issue_subscriber WHERE issue_id = ?1 ORDER BY subscriber_id ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![issue_id], |r| {
                Ok(Subscriber {
                    issue_id: r.get(0)?,
                    subscriber: Actor::new(&r.get::<_, String>(1)?, &r.get::<_, String>(2)?),
                    reason: r.get(3)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    // -----------------------------------------------------------------------
    // 项目
    // -----------------------------------------------------------------------

    /// `directory`（v12 列，看板项目档案 goal）：项目档案目录绝对路径，
    /// None = 不绑定（存量形态）。**绑定不可变**——解析/安全化/重叠拒绝在
    /// `crate::archive::resolve_project_directory`（调用方先把目录落到磁盘
    /// 再传入），store 只存字符串真相；此后无任何写入口（ProjectPatch 不含
    /// 本字段，改名不改目录）。
    /// 创建项目（项目类型在此一次性写入——**创建后不可变**，本类型无
    /// setter、ProjectPatch 不含该字段；`project_type` 必须是值域清单
    /// [`crate::models::PROJECT_TYPES`] 成员，非法值 loud Err）。
    pub fn create_project(
        &self,
        name: &str,
        description: &str,
        lead: Option<&Actor>,
        icon: &str,
        acceptance_criteria: &str,
        directory: Option<&str>,
        unattended: Option<bool>,
        project_type: &str,
    ) -> Result<Project, String> {
        if name.trim().is_empty() {
            return Err("project name must not be empty".to_string());
        }
        if !valid_project_type(project_type) {
            let valid = PROJECT_TYPES
                .iter()
                .map(|t| format!("{t} {}", crate::models::project_type_display(t)))
                .collect::<Vec<_>>()
                .join("、");
            return Err(format!(
                "unknown project type: {project_type} (valid: {valid})"
            ));
        }
        // 初始状态按项目类型分派（2026-12-13 requirement-dev 批1）：需求开发
        // 流程创建即「方案确认」环节（pending_confirm——方案确认人工闸，不
        // 确认不拆解，拆解闸在编排流程② before_plan 读此态拒行）；其余类型
        // 沿用 active（创建即就绪）。创建不走转移表（进入态不是转移）。
        // 分派表单一真相源 = models::initial_project_status（建项目脚手架
        // 的种子 manifest 同源）。
        let initial_status = initial_project_status(project_type).as_str();
        let initial_phase = crate::models::initial_project_phase(project_type).as_str();
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let now = Self::now();
        conn.execute(
            "INSERT INTO project (name, description, status, priority, lead_type, lead_id, icon, acceptance_criteria, directory, unattended, project_type, phase, created_at)
             VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                name,
                description,
                initial_status,
                lead.as_ref().map(|l| l.kind.as_str()),
                lead.as_ref().map(|l| l.id.as_str()),
                icon,
                acceptance_criteria,
                directory,
                unattended.map(|b| b as i64),
                project_type,
                initial_phase,
                now,
            ],
        )
        .map_err(|e| format!("create_project: {e}"))?;
        let id = conn.last_insert_rowid();
        drop(conn); // 释放锁再 get_project（防持锁重入死锁）
        self.get_project(id)
    }

    pub fn get_project(&self, id: i64) -> Result<Project, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT * FROM project WHERE id = ?1",
            params![id],
            row_to_project,
        )
        .optional()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("project {id} not found"))
    }

    /// 字段级部分更新项目（None = 不改；改名撞 UNIQUE 约束时报错透传）。
    /// 归档走 `status = "archived"`（软删除——列表仍可）。
    pub fn update_project(&self, id: i64, patch: &ProjectPatch) -> Result<Project, String> {
        if let Some(n) = &patch.name
            && n.trim().is_empty()
        {
            return Err("project name must not be empty".to_string());
        }
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let old: Project = conn
            .query_row(
                "SELECT * FROM project WHERE id = ?1",
                params![id],
                row_to_project,
            )
            .optional()
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("project {id} not found"))?;
        let name = patch.name.clone().unwrap_or(old.name);
        let description = patch.description.clone().unwrap_or(old.description);
        // 状态机收口：带 status 的 patch 必须是合法词表值 + 合法转移
        // （old → new）。未知值/非法转移在这里 loud 拒绝——所有 project 状态
        // 写入（WSAPI / 自动回退）都过这一道，读侧才有宽容的资格。
        let status = match &patch.status {
            Some(raw) => {
                let new = crate::models::ProjectStatus::from_str(raw).ok_or_else(|| {
                    format!(
                        "未知项目状态 {raw:?}（合法值：{}）",
                        crate::models::ProjectStatus::ALL_STATUS_VALUES.join("/")
                    )
                })?;
                let old_status = crate::models::ProjectStatus::from_str(&old.status)
                    .unwrap_or(crate::models::ProjectStatus::Active);
                crate::project_state::validate_transition(old_status, new)?;
                // Archived → pending_confirm 对称恢复的语义守卫：仅
                // requirement-dev 项目在方案确认环节（phase 处于步骤 1~2
                // 相位）归档后放行——归档保留 phase，恢复按 phase 回原位。
                // 其余类型/相位 loud 拒绝，防造出「status=active 但
                // phase=pending_confirm」同族夹生态（恢复后确认/驳回臂
                // 只认 pending_confirm，夹生态=流程永久卡死）。
                if new == crate::models::ProjectStatus::PendingConfirm
                    && old_status == crate::models::ProjectStatus::Archived
                {
                    let phase_ok = matches!(
                        crate::models::ProjectPhase::parse(&old.phase)
                            .unwrap_or(crate::models::ProjectPhase::None),
                        crate::models::ProjectPhase::Identifying
                            | crate::models::ProjectPhase::Drafting
                            | crate::models::ProjectPhase::PendingConfirm
                    );
                    if old.project_type != crate::models::PROJECT_TYPE_REQUIREMENT_DEV || !phase_ok
                    {
                        return Err(format!(
                            "archived → pending_confirm 仅限需求开发项目在方案确认环节（phase=drafting/pending_confirm）归档后的对称恢复（当前 project_type={}，phase={}）；普通恢复请用 active",
                            old.project_type, old.phase
                        ));
                    }
                }
                new.as_str().to_string()
            }
            None => old.status,
        };
        let icon = patch.icon.clone().unwrap_or(old.icon);
        let acceptance_criteria = patch
            .acceptance_criteria
            .clone()
            .unwrap_or(old.acceptance_criteria);
        conn.execute(
            "UPDATE project SET name = ?1, description = ?2, status = ?3, icon = ?4, acceptance_criteria = ?5 WHERE id = ?6",
            params![name, description, status, icon, acceptance_criteria, id],
        )
        .map_err(|e| format!("update_project: {e}"))?;
        drop(conn); // 释放锁再 get_project（防持锁重入死锁）
        self.get_project(id)
    }

    pub fn list_projects(&self) -> Result<Vec<Project>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("SELECT * FROM project ORDER BY id ASC")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], row_to_project)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 硬删一个**已归档**项目及其全部从属数据（单事务，不留半删态）。
    /// 守卫：项目必须存在且 `status = archived`，活项目 loud 拒绝（先归档
    /// 再删——归档是可恢复的软删除缓冲，硬删只对缓冲内的项目放行）。
    ///
    /// 级联清单（真相源 `db.rs` 建表外键）：
    /// - 按 project_id 直删：issue / autopilot / board_touchpoints
    /// - 按项目 issue_id 集合级联：comment / attachment / issue_dependency
    ///   （双向边）/ issue_subscriber / issue_dispatch / notification /
    ///   asset（origin_issue 列）/ selfcheck_pending / playtest_pending /
    ///   challenge_gate / relay_round / challenge_nudge / activity_log
    /// - 全局表（dispatch_baseline / fingerprint_counted / msg_dedup /
    ///   team_memory / seq_ledger / channel* / board_meta）不碰
    ///
    /// **绑定目录只释放占用，绝不碰盘上文件**：project 行删掉后
    /// `resolve_project_directory` 的重叠预检不再看到该目录，同名同目录
    /// 可再建（建表时目录已存在 = 合法直接复用）。
    ///
    /// 留痕：返回 [`DeletedProjectStats`]（WSAPI 响应体可见）+ 调用方
    /// tracing——activity_log 是 issue 作用域，项目级审计行无处安放。
    pub fn delete_project(&self, id: i64) -> Result<crate::models::DeletedProjectStats, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let proj: Project = conn
            .query_row(
                "SELECT * FROM project WHERE id = ?1",
                params![id],
                row_to_project,
            )
            .optional()
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("project {id} not found"))?;
        if proj.status != crate::models::ProjectStatus::Archived.as_str() {
            return Err(format!(
                "仅已归档（archived）项目可删除：项目 {} 当前状态为 {}，请先归档再删除",
                proj.name, proj.status
            ));
        }
        let mut conn = conn;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let mut st = crate::models::DeletedProjectStats {
            project_id: proj.id,
            project_name: proj.name.clone(),
            directory: proj.directory.clone(),
            ..Default::default()
        };
        // 依赖边双向清：别的项目 issue 可能 depends_on 本项目 issue
        //（跨项目依赖），只清 issue_id 侧会留下指向已删 issue 的悬空边。
        st.dependencies =
            tx.execute(
                "DELETE FROM issue_dependency
                 WHERE issue_id IN (SELECT id FROM issue WHERE project_id = ?1)
                    OR depends_on IN (SELECT id FROM issue WHERE project_id = ?1)",
                params![id],
            )
            .map_err(|e| format!("delete_project issue_dependency: {e}"))? as u64;
        for (table, key, count) in [
            (
                "comment",
                "issue_id IN (SELECT id FROM issue WHERE project_id = ?1)",
                &mut st.comments,
            ),
            (
                "attachment",
                "issue_id IN (SELECT id FROM issue WHERE project_id = ?1)",
                &mut st.attachments,
            ),
            (
                "issue_subscriber",
                "issue_id IN (SELECT id FROM issue WHERE project_id = ?1)",
                &mut st.subscribers,
            ),
            (
                "issue_dispatch",
                "issue_id IN (SELECT id FROM issue WHERE project_id = ?1)",
                &mut st.dispatches,
            ),
            (
                "notification",
                "issue_id IN (SELECT id FROM issue WHERE project_id = ?1)",
                &mut st.notifications,
            ),
            (
                "asset",
                "origin_issue IN (SELECT id FROM issue WHERE project_id = ?1)",
                &mut st.assets,
            ),
            (
                "selfcheck_pending",
                "issue_id IN (SELECT id FROM issue WHERE project_id = ?1)",
                &mut st.selfcheck_pending,
            ),
            (
                "playtest_pending",
                "issue_id IN (SELECT id FROM issue WHERE project_id = ?1)",
                &mut st.playtest_pending,
            ),
            (
                "challenge_gate",
                "issue_id IN (SELECT id FROM issue WHERE project_id = ?1)",
                &mut st.challenge_gates,
            ),
            (
                "relay_round",
                "issue_id IN (SELECT id FROM issue WHERE project_id = ?1)",
                &mut st.relay_rounds,
            ),
            (
                "challenge_nudge",
                "issue_id IN (SELECT id FROM issue WHERE project_id = ?1)",
                &mut st.challenge_nudges,
            ),
            (
                "activity_log",
                "issue_id IN (SELECT id FROM issue WHERE project_id = ?1)",
                &mut st.activities,
            ),
            (
                // 触点双键：正常挂 project_id；兜底再按 issue 集合清一次
                //（project_id NULL 但挂本项目 issue 的存量形态）。
                "board_touchpoints",
                "project_id = ?1 OR issue_id IN (SELECT id FROM issue WHERE project_id = ?1)",
                &mut st.touchpoints,
            ),
        ] {
            *count = tx
                .execute(&format!("DELETE FROM {table} WHERE {key}"), params![id])
                .map_err(|e| format!("delete_project {table}: {e}"))? as u64;
        }
        st.autopilots = tx
            .execute("DELETE FROM autopilot WHERE project_id = ?1", params![id])
            .map_err(|e| format!("delete_project autopilot: {e}"))? as u64;
        st.issues = tx
            .execute("DELETE FROM issue WHERE project_id = ?1", params![id])
            .map_err(|e| format!("delete_project issue: {e}"))? as u64;
        tx.execute("DELETE FROM project WHERE id = ?1", params![id])
            .map_err(|e| format!("delete_project project: {e}"))?;
        tx.commit()
            .map_err(|e| format!("delete_project commit: {e}"))?;
        tracing::warn!(
            project_id = st.project_id,
            project_name = %st.project_name,
            total_rows = st.total_rows(),
            "看板项目已删除（归档硬删）：工单 {} 评论 {} 触点 {} autopilot {}（绑定目录 {:?} 占用已释放，盘上文件未动）",
            st.issues,
            st.comments,
            st.touchpoints,
            st.autopilots,
            st.directory,
        );
        Ok(st)
    }

    // -----------------------------------------------------------------------
    // 冲突冻结 + 待补合并队列（看板项目档案 goal；系统管理字段，
    // 刻意不走 ProjectPatch——无人工任意改写入口，全部经这里）
    // -----------------------------------------------------------------------

    /// 置位/解除项目冲突冻结。解除时**不清** pending_merges（队列由补合并
    /// 流程消费后逐条出队，中途再冻结剩余条目保留）。
    pub fn set_project_conflict_frozen(&self, id: i64, frozen: bool) -> Result<Project, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE project SET conflict_frozen = ?1 WHERE id = ?2",
            params![frozen as i64, id],
        )
        .map_err(|e| format!("set_project_conflict_frozen: {e}"))?;
        drop(conn);
        self.get_project(id)
    }

    /// 追加待补合并条目（按完成顺序 append；幂等键 task_id——重复登记
    /// （冻结期重推/补跑重入）静默跳过）。
    pub fn append_pending_merge(
        &self,
        id: i64,
        entry: crate::models::PendingMerge,
    ) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let raw: String = conn
            .query_row(
                "SELECT pending_merges FROM project WHERE id = ?1",
                params![id],
                |r| {
                    r.get::<_, Option<String>>(0)
                        .map(|v| v.unwrap_or_else(|| "[]".into()))
                },
            )
            .map_err(|e| format!("append_pending_merge 读队列: {e}"))?;
        // 横扫族 C 六轮（2026-11-06）：队列 JSON 损坏时静默当空 = 本次回写
        // 把既有待补合并整条毁掉（且去重失效可重复登记）——诚实拒绝写。
        let mut queue: Vec<crate::models::PendingMerge> =
            serde_json::from_str(&raw).map_err(|e| {
                format!("append_pending_merge: pending_merges 解析失败（原队列保留，本次登记未写入）: {e}")
            })?;
        if queue.iter().any(|e| e.task_id == entry.task_id) {
            return Ok(());
        }
        queue.push(entry);
        let json = serde_json::to_string(&queue).map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE project SET pending_merges = ?1 WHERE id = ?2",
            params![json, id],
        )
        .map_err(|e| format!("append_pending_merge: {e}"))?;
        Ok(())
    }

    /// 弹出队首待补合并条目（补合并消费语义：成功/失败都要出队——失败时
    /// 调用方自行决定重新登记或停车）。队空 = Ok(None)。
    pub fn pop_pending_merge(
        &self,
        id: i64,
    ) -> Result<Option<crate::models::PendingMerge>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let raw: String = conn
            .query_row(
                "SELECT pending_merges FROM project WHERE id = ?1",
                params![id],
                |r| {
                    r.get::<_, Option<String>>(0)
                        .map(|v| v.unwrap_or_else(|| "[]".into()))
                },
            )
            .map_err(|e| format!("pop_pending_merge 读队列: {e}"))?;
        // 同 append：损坏静默当队空会让消费方误判「无待补合并」悄然停车
        // （队内条目既不消费也不毁——诚实拒绝比静默吞可见）。
        let mut queue: Vec<crate::models::PendingMerge> =
            serde_json::from_str(&raw).map_err(|e| {
                format!("pop_pending_merge: pending_merges 解析失败（队列未弹出，原样保留）: {e}")
            })?;
        let Some(head) = queue.first().cloned() else {
            return Ok(None);
        };
        queue.remove(0);
        let json = serde_json::to_string(&queue).map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE project SET pending_merges = ?1 WHERE id = ?2",
            params![json, id],
        )
        .map_err(|e| format!("pop_pending_merge: {e}"))?;
        Ok(Some(head))
    }

    // -----------------------------------------------------------------------
    // 人工触点（v25；表 board_touchpoints；状态机见 touchpoint 模块）
    // -----------------------------------------------------------------------

    /// 挂卡（新触点；status 恒从 pending 起，deadline 由调用方按 config
    /// 超时换算成绝对 epoch ms——estop 冻结期间停机不白等）。
    pub fn create_touchpoint(&self, new: &NewTouchpoint) -> Result<Touchpoint, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let now = Self::now_ms();
        conn.execute(
            "INSERT INTO board_touchpoints
                (issue_id, project_id, kind, status, deadline_ms, payload, created_at, updated_at)
             VALUES (?1, ?2, ?3, 'pending', ?4, ?5, ?6, ?7)",
            params![
                new.issue_id,
                new.project_id,
                new.kind.as_str(),
                new.deadline_ms,
                new.payload,
                now,
                now, // updated_at（BUG-20261126-136 同族：此前错引 ?6 复用 created_at 槽位）
            ],
        )
        .map_err(|e| format!("create_touchpoint: {e}"))?;
        let id = conn.last_insert_rowid();
        drop(conn); // 释放锁再 get（防持锁重入死锁）
        self.get_touchpoint(id)?
            .ok_or_else(|| format!("create_touchpoint: 刚建触点 {id} 回读丢失"))
    }

    /// 按 id 取触点；不存在 = None。
    pub fn get_touchpoint(&self, id: i64) -> Result<Option<Touchpoint>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT * FROM board_touchpoints WHERE id = ?1",
            params![id],
            row_to_touchpoint,
        )
        .optional()
        .map_err(|e| format!("get_touchpoint: {e}"))
    }

    /// 单子当前触点（id 最大一条，任意状态；看板徽标/工作台入口投影用）。
    pub fn get_latest_touchpoint_by_issue(
        &self,
        issue_id: i64,
    ) -> Result<Option<Touchpoint>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT * FROM board_touchpoints WHERE issue_id = ?1 ORDER BY id DESC LIMIT 1",
            params![issue_id],
            row_to_touchpoint,
        )
        .optional()
        .map_err(|e| format!("get_latest_touchpoint_by_issue: {e}"))
    }

    /// 单子触点史（版本对照 v1/v2 用；id 升序）。
    pub fn list_touchpoints_by_issue(&self, issue_id: i64) -> Result<Vec<Touchpoint>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("SELECT * FROM board_touchpoints WHERE issue_id = ?1 ORDER BY id ASC")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![issue_id], row_to_touchpoint)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 全部 pending 触点（超时 sweep 输入；sweep 自行按 deadline_ms 过滤）。
    pub fn list_pending_touchpoints(&self) -> Result<Vec<Touchpoint>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT * FROM board_touchpoints WHERE status = 'pending' ORDER BY deadline_ms ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], row_to_touchpoint)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 按状态列触点（blocked_sync 滞留超 cap 通报 sweep 用；updated_at
    /// 升序——最早滞留的先通报）。
    pub fn list_touchpoints_by_status(
        &self,
        status: TouchpointStatus,
    ) -> Result<Vec<Touchpoint>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("SELECT * FROM board_touchpoints WHERE status = ?1 ORDER BY updated_at ASC")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![status.as_str()], row_to_touchpoint)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 触点状态转移（写前过状态机 [`crate::touchpoint::can_transition`]；
    /// 否决出路 veto_rounds +1）。`human_input` 写入 human_input 列
    /// （确认/超时 = 空串；修订/否决 = 结构化 JSON，结构由 web 漏斗定义）。
    pub fn transition_touchpoint(
        &self,
        id: i64,
        to: TouchpointStatus,
        human_input: &str,
    ) -> Result<Touchpoint, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let current: Touchpoint = conn
            .query_row(
                "SELECT * FROM board_touchpoints WHERE id = ?1",
                params![id],
                row_to_touchpoint,
            )
            .optional()
            .map_err(|e| format!("transition_touchpoint: {e}"))?
            .ok_or_else(|| format!("touchpoint {id} not found"))?;
        if !crate::touchpoint::can_transition(current.status, to) {
            return Err(format!(
                "触点 {id} 非法转移 {} → {}（状态机拒绝）",
                current.status, to
            ));
        }
        let veto_delta = if matches!(
            to,
            TouchpointStatus::VetoedLocal | TouchpointStatus::VetoedSpec
        ) {
            1
        } else {
            0
        };
        conn.execute(
            "UPDATE board_touchpoints
             SET status = ?1, human_input = ?2, veto_rounds = veto_rounds + ?3,
                 updated_at = ?4
             WHERE id = ?5",
            params![to.as_str(), human_input, veto_delta, Self::now_ms(), id],
        )
        .map_err(|e| format!("transition_touchpoint: {e}"))?;
        drop(conn);
        self.get_touchpoint(id)?
            .ok_or_else(|| format!("transition_touchpoint: 转移后回读触点 {id} 丢失"))
    }

    /// 否决后重挂（vetoed_* → pending；换 deadline + 换 payload（v2），
    /// human_input 保留上一轮——完整历史在审计与单据评论里）。
    pub fn rehang_touchpoint(
        &self,
        id: i64,
        deadline_ms: i64,
        payload: &str,
    ) -> Result<Touchpoint, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let current: Touchpoint = conn
            .query_row(
                "SELECT * FROM board_touchpoints WHERE id = ?1",
                params![id],
                row_to_touchpoint,
            )
            .optional()
            .map_err(|e| format!("rehang_touchpoint: {e}"))?
            .ok_or_else(|| format!("touchpoint {id} not found"))?;
        if !matches!(
            current.status,
            TouchpointStatus::VetoedLocal | TouchpointStatus::VetoedSpec
        ) {
            return Err(format!(
                "触点 {id} 状态 {} 不可重挂（只有否决态回 pending）",
                current.status
            ));
        }
        conn.execute(
            "UPDATE board_touchpoints
             SET status = 'pending', deadline_ms = ?1, payload = ?2, updated_at = ?3
             WHERE id = ?4",
            params![deadline_ms, payload, Self::now_ms(), id],
        )
        .map_err(|e| format!("rehang_touchpoint: {e}"))?;
        drop(conn);
        self.get_touchpoint(id)?
            .ok_or_else(|| format!("rehang_touchpoint: 重挂后回读触点 {id} 丢失"))
    }

    /// 追加审计事件（append-only；坏数组诚实拒绝不静默重置——
    /// 见 [`crate::touchpoint::append_audit_event`]）。
    pub fn append_touchpoint_audit(
        &self,
        id: i64,
        event: crate::touchpoint::TouchpointAuditEvent,
    ) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let audit: String = conn
            .query_row(
                "SELECT audit FROM board_touchpoints WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .map_err(|e| format!("append_touchpoint_audit 读: {e}"))?;
        let next = crate::touchpoint::append_audit_event(&audit, event)?;
        conn.execute(
            "UPDATE board_touchpoints SET audit = ?1, updated_at = ?2 WHERE id = ?3",
            params![next, Self::now_ms(), id],
        )
        .map_err(|e| format!("append_touchpoint_audit: {e}"))?;
        Ok(())
    }

    /// 置位/解除项目无人值守（系统管理字段，刻意不走 ProjectPatch——
    /// 对齐 [`BoardStore::set_project_conflict_frozen`] 先例；None=继承
    /// 全局 attendance.mode，Some(bool)=显式覆盖）。
    pub fn set_project_unattended(
        &self,
        id: i64,
        unattended: Option<bool>,
    ) -> Result<Project, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE project SET unattended = ?1 WHERE id = ?2",
            params![unattended.map(|b| b as i64), id],
        )
        .map_err(|e| format!("set_project_unattended: {e}"))?;
        drop(conn);
        self.get_project(id)
    }

    /// 改项目执行团队档（看板执行团队双档；写入收口单点——`ProjectPatch`
    /// 刻意不含，对齐 [`BoardStore::set_project_unattended`] 先例）。
    /// 无窗口闸：项目档不是单据状态，在途子单的已发派发不受影响，改档只
    /// 决定此后派发/补派/重派路径上**未显式表态子单**的生效档位（动态
    /// 继承即时生效）。
    pub fn set_project_execution(&self, id: i64, tier: ExecutionTier) -> Result<Project, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE project SET execution = ?1 WHERE id = ?2",
            params![tier.as_str(), id],
        )
        .map_err(|e| format!("set_project_execution: {e}"))?;
        drop(conn);
        self.get_project(id)
    }

    /// 改项目编排阶段（v34 列 `project.phase`，写入收口单点——ProjectPatch
    /// 刻意不含，防人工随手改坏流程状态机）。由编排流程状态机驱动，重启
    /// `recover` 凭库里本列续走。
    pub fn set_project_phase(
        &self,
        id: i64,
        phase: crate::models::ProjectPhase,
    ) -> Result<Project, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE project SET phase = ?1 WHERE id = ?2",
            params![phase.as_str(), id],
        )
        .map_err(|e| format!("set_project_phase: {e}"))?;
        drop(conn);
        self.get_project(id)
    }

    /// 生效执行档**单一解析点**（看板执行团队双档；2026-11-29 拍板 #1）：
    /// 单据显式档 > 项目档 > 默认本地（`ExecutionTier::resolve` 同序）。
    /// 返回 (生效档, 来源注记)——来源供档位冲突报错文案指路（显式档去单据
    /// 改、项目档去项目改、默认档无动作面）。项目行缺席（project_id 在但
    /// 行被删）= Err 上抛（数据不一致诚实报，不静默落默认档）。
    pub fn effective_execution(
        &self,
        issue: &Issue,
    ) -> Result<(ExecutionTier, &'static str), String> {
        if let Some(t) = issue.execution {
            return Ok((t, "单据显式档"));
        }
        match issue.project_id {
            Some(pid) => {
                let project = self.get_project(pid)?;
                Ok((project.execution, "项目档"))
            }
            None => Ok((ExecutionTier::DEFAULT, "默认档（无项目归属）")),
        }
    }

    // -----------------------------------------------------------------------
    // 附件（仅元数据）
    // -----------------------------------------------------------------------

    pub fn add_attachment(
        &self,
        issue_id: i64,
        filename: &str,
        storage_path: &str,
        size: i64,
    ) -> Result<Attachment, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let now = Self::now();
        conn.execute(
            "INSERT INTO attachment (issue_id, filename, storage_path, size, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![issue_id, filename, storage_path, size, now],
        )
        .map_err(|e| e.to_string())?;
        let id = conn.last_insert_rowid();
        Ok(Attachment {
            id,
            issue_id,
            filename: filename.to_string(),
            storage_path: storage_path.to_string(),
            size,
            created_at: now,
        })
    }

    pub fn list_attachments(&self, issue_id: i64) -> Result<Vec<Attachment>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("SELECT * FROM attachment WHERE issue_id = ?1 ORDER BY id ASC")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![issue_id], |r| {
                Ok(Attachment {
                    id: r.get(0)?,
                    issue_id: r.get(1)?,
                    filename: r.get(2)?,
                    storage_path: r.get(3)?,
                    size: r.get(4)?,
                    created_at: r.get(5)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 按 id 取附件元数据；不存在报错（attachment.get 下载入口用）。
    pub fn get_attachment(&self, id: i64) -> Result<Attachment, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.query_row("SELECT * FROM attachment WHERE id = ?1", params![id], |r| {
            Ok(Attachment {
                id: r.get(0)?,
                issue_id: r.get(1)?,
                filename: r.get(2)?,
                storage_path: r.get(3)?,
                size: r.get(4)?,
                created_at: r.get(5)?,
            })
        })
        .optional()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("attachment {id} not found"))
    }

    // -----------------------------------------------------------------------
    // 通知 / 收件箱（经 21 通道的站外投递留）
    // -----------------------------------------------------------------------

    /// 发一条站内通知（事件钩子之外的显式入口——store 内部的
    /// assigned/commented/mentioned/status_changed 钩子不走这里）。
    pub fn notify(&self, n: NewNotification) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        insert_notification(&conn, &n, Self::now())
    }

    /// 派发事件显式通知（超时 sweep / 离线判定用；kind 取
    /// [`notification_kind`]，如 `DISPATCH_FAILED`）：收件人 = 创建者 ∪
    /// 指派 ∪ 订阅者（去重）。与 add_comment 的评论通知（订阅者 ∪ 指派 −
    /// 作者）不同——失败要保证创建者一定收到（创建者可能未订阅）。
    pub fn notify_dispatch_event(
        &self,
        issue_id: i64,
        kind: &str,
        content: &str,
    ) -> Result<(), String> {
        // 先读 issue（锁外调 get_issue，防持锁重入死锁）。
        let issue = self.get_issue(issue_id)?;
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let issue_title = format!("{} {}", issue.number, issue.title);
        let mut recipients = self_subscribers(&conn, issue_id)?;
        if !recipients.iter().any(|r| r == &issue.creator) {
            recipients.push(issue.creator.clone());
        }
        if let (Some(at), Some(aid)) = (&issue.assignee, &issue.assignee_id) {
            let a = Actor::new(at.as_str(), aid);
            if !recipients.iter().any(|r| r == &a) {
                recipients.push(a);
            }
        }
        let now = Self::now();
        for r in &recipients {
            insert_notification(
                &conn,
                &NewNotification {
                    recipient: r.clone(),
                    kind: kind.to_string(),
                    title: issue_title.clone(),
                    content: content.to_string(),
                    issue_id: Some(issue_id),
                },
                now,
            )?;
        }
        Ok(())
    }

    /// 收件箱列表（created_at 降序）。`recipient_id = None` → 该类型的全部
    /// 收件人（dashboard 单管理员收件箱语义：admin 通知全员可见；
    /// agent 收件人按节点 id 精确过滤，供通道投递用）。
    pub fn list_notifications(
        &self,
        recipient_type: &str,
        recipient_id: Option<&str>,
        unread_only: bool,
        limit: usize,
    ) -> Result<Vec<Notification>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut sql = String::from("SELECT * FROM notification WHERE recipient_type = ?1");
        if recipient_id.is_some() {
            sql.push_str(" AND recipient_id = ?2");
        }
        if unread_only {
            sql.push_str(" AND read = 0");
        }
        sql.push_str(" ORDER BY created_at DESC, id DESC LIMIT ?");
        let mut args: Vec<Box<dyn rusqlite::types::ToSql>> =
            vec![Box::new(recipient_type.to_string())];
        if let Some(rid) = recipient_id {
            args.push(Box::new(rid.to_string()));
        }
        args.push(Box::new(limit as i64));
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let refs: Vec<&dyn rusqlite::types::ToSql> = args.iter().map(|b| b.as_ref()).collect();
        let rows = stmt
            .query_map(refs.as_slice(), row_to_notification)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 标记单条已读；返回是否真的改变了状态（幂等：已读重复标记 = false）。
    pub fn mark_notification_read(&self, id: i64) -> Result<bool, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let n = conn
            .execute(
                "UPDATE notification SET read = 1 WHERE id = ?1 AND read = 0",
                params![id],
            )
            .map_err(|e| e.to_string())?;
        Ok(n > 0)
    }

    /// 全部已读（按收件类型 [+ 精确 id]）；返回标记条数。
    pub fn mark_all_notifications_read(
        &self,
        recipient_type: &str,
        recipient_id: Option<&str>,
    ) -> Result<usize, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let n = match recipient_id {
            Some(rid) => conn
                .execute(
                    "UPDATE notification SET read = 1
                     WHERE read = 0 AND recipient_type = ?1 AND recipient_id = ?2",
                    params![recipient_type, rid],
                )
                .map_err(|e| e.to_string())?,
            None => conn
                .execute(
                    "UPDATE notification SET read = 1 WHERE read = 0 AND recipient_type = ?1",
                    params![recipient_type],
                )
                .map_err(|e| e.to_string())?,
        };
        Ok(n)
    }

    /// 未读数（收件箱角标）。
    pub fn unread_notification_count(
        &self,
        recipient_type: &str,
        recipient_id: Option<&str>,
    ) -> Result<i64, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let n: i64 = match recipient_id {
            Some(rid) => conn
                .query_row(
                    "SELECT COUNT(*) FROM notification
                     WHERE read = 0 AND recipient_type = ?1 AND recipient_id = ?2",
                    params![recipient_type, rid],
                    |r| r.get(0),
                )
                .map_err(|e| e.to_string())?,
            None => conn
                .query_row(
                    "SELECT COUNT(*) FROM notification WHERE read = 0 AND recipient_type = ?1",
                    params![recipient_type],
                    |r| r.get(0),
                )
                .map_err(|e| e.to_string())?,
        };
        Ok(n)
    }

    // -----------------------------------------------------------------------
    // 派发（issue ↔ peer_chat task 绑定与写回）
    // -----------------------------------------------------------------------

    /// 登记派发（**原子占用闸**， -BUG-2 根修）：同一 conn
    /// 持锁内完成「在途检查 + INSERT」——单写者 Mutex 串行化下，检查与
    /// 写入之间不可能插入其他派发，多触发源并发（依赖闸补派 × 停车场
    /// sweep 同刻触发，真机实证双行 dispatched）不再能双双过闸。
    /// 返回 `Ok(None)` = 该 issue 已有在途派发（`dispatched`/`running`），
    /// 本行未写入——调用方诚实弃派并清理本地 task。`Ok(Some(generation))`
    /// = 占用成功，generation 是本次派发的代际号（a ④：同一
    /// 临界区内按既有行数计算，首派 0、第 N 次重派 N-1——计算与写入
    /// 同锁，并发交错不可能算错）。旧实现检查与 INSERT 分离，竞态交错
    /// 留下永不完结的 `dispatched` 幽灵行 → worker inflight 永久占满 →
    /// 后续派发全部静默 deferred。审计活动与登记同事务写入；重复
    /// task_id 拒绝——一个 task 只挂一个 issue。派发入口统一走本方法；
    /// 绕过占用闸的直接登记用 [`Self::insert_dispatch`]。
    pub fn try_claim_dispatch(
        &self,
        task_id: &str,
        issue_id: i64,
        worker_id: &str,
        actor: &Actor,
    ) -> Result<Option<i64>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        // （goal）：running（已开跑）同样算在途——防同单重复派发。
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM issue_dispatch WHERE issue_id = ?1 AND state IN (?2, ?3)",
                params![
                    issue_id,
                    dispatch_state::DISPATCHED,
                    dispatch_state::RUNNING
                ],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if n > 0 {
            return Ok(None);
        }
        // BUG-20261227-054：R-9 触路径互斥 claim 内核硬闸（单一执行点）。
        // 同一 conn 临界区内完成「同父兄弟单在途 + [TOUCH] 相交」检查与
        // 后续 INSERT——检查与写入之间不可能插入其他派发，结构性无 TOCTOU。
        // 此前该不变量只以预检读形态存在于 dispatch_subissue_auto_core，
        // ~14 个直派臂（评审重派/sweep in_review 重试/flow 导入/认领/手动/
        // 重平衡/autopilot 等）绕过预检直抵本原语 → 顺序即可制造同父
        // 冲突单双派。拒绝走带 [`TOUCH_MUTEX_REFUSAL_PREFIX`] 前缀的 Err
        // （非 Ok(None)——语义是「延后重试」不是「别人已接管」）；无副作用
        // 窗口读失败 fail-closed 上抛（无法评估不变量 → 不派发，派发中止
        // 发生在状态转移之前，调用方回滚路径既有）。
        if let Some(reason) = touch_mutex_block_reason(&conn, issue_id)? {
            return Err(format!(
                "{TOUCH_MUTEX_REFUSAL_PREFIX}: {reason}；冲突落定后由 sweep 延后重试"
            ));
        }
        let generation = current_generation(&conn, issue_id)?;
        insert_dispatch_locked(&conn, task_id, issue_id, worker_id, actor, generation)?;
        Ok(Some(generation))
    }

    /// R-9 触路径互斥谓词（BUG-20261227-054 单一真相源）：本单有父单、
    /// 本单 `[TOUCH]` 非空，且存在**在途**（dispatched/running）同父兄弟
    /// 单的 `[TOUCH]` 与本单相交 → true。auto_core 预检与本查询共用同一
    /// 实现（消除此前的 inline 复制面）。
    pub fn has_touch_mutex_conflict(&self, issue_id: i64) -> Result<bool, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        Ok(touch_mutex_block_reason(&conn, issue_id)?.is_some())
    }

    /// R-9 触路径延后候选（BUG-20261227-054，sweep 用）：in_review、无
    /// 在途派发、存在「不早于最新派发行 completed_at」的延后标记评论，
    /// 且标记之后没有重试暂停评论（拓扑 ⏸ 出池等终态评论使延后失效）。
    /// 返回 `(issue_id, 标记内容)`——标记内容尾段携带延后时的重派目标
    /// （`→ {target}`），sweep 解析后优先原目标重派（D3 换节点决策不因
    /// 延后丢失）；解析失败由 sweep 回落既有选目标阶梯。
    pub fn list_touch_deferred_candidates(
        &self,
        mark: &str,
        pause_mark: &str,
    ) -> Result<Vec<(i64, String)>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT i.id, mc.content
                 FROM issue i
                 JOIN comment mc ON mc.id = (
                   SELECT c.id FROM comment c
                   WHERE c.issue_id = i.id AND c.ctype = 'system'
                     AND instr(c.content, ?1) = 1
                     AND c.created_at >= COALESCE(
                       (SELECT MAX(d0.completed_at) FROM issue_dispatch d0
                        WHERE d0.issue_id = i.id), 0)
                   ORDER BY c.id DESC LIMIT 1)
                 WHERE i.status = ?2
                   AND NOT EXISTS (
                     SELECT 1 FROM issue_dispatch d
                     WHERE d.issue_id = i.id AND d.state IN (?3, ?4))
                   AND NOT EXISTS (
                     SELECT 1 FROM comment cp
                     WHERE cp.issue_id = i.id AND cp.ctype = 'system'
                       AND instr(cp.content, ?5) > 0
                       AND cp.id > mc.id)
                 ORDER BY i.id",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(
                params![
                    mark,
                    IssueStatus::InReview.as_str(),
                    dispatch_state::DISPATCHED,
                    dispatch_state::RUNNING,
                    pause_mark,
                ],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 直接登记派发行（无占用闸）：存储层原语，供测试 fixture / 数据
    /// 修复构造「同 issue 多行派发历史」等合法形态；业务派发入口必须走
    /// [`Self::try_claim_dispatch`]（原子占用，防并发幽灵行）。代际号在
    /// 同一锁内按既有行数计算（与 try_claim 同源语义，fixture 数据与
    /// 生产数据形态一致）。
    pub fn insert_dispatch(
        &self,
        task_id: &str,
        issue_id: i64,
        worker_id: &str,
        actor: &Actor,
    ) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let generation = current_generation(&conn, issue_id)?;
        insert_dispatch_locked(&conn, task_id, issue_id, worker_id, actor, generation)
    }

    /// 按 task_id 查派发记录（peer_chat_callback 写回路由用）。
    pub fn get_dispatch(&self, task_id: &str) -> Result<Option<DispatchRecord>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT task_id, issue_id, worker_id, state, dispatched_at, completed_at, generation, fail_class, gap_kind, gaps_json
             FROM issue_dispatch WHERE task_id = ?1",
            params![task_id],
            row_to_dispatch,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    /// issue 的派发历史（时间升序；UI 展示）。
    pub fn list_dispatches(&self, issue_id: i64) -> Result<Vec<DispatchRecord>, String> {
        // 排序 = rowid（插入序）：`dispatched_at` 是秒级时间戳，同一秒内的
        // 多次派发（快速 FAIL→重派链一秒走完多轮）会打平，旧实现以随机
        // UUID（task_id ASC）决胜导致"最新派发"读错—— 连续同节点判定
        // 与回调路由都吃这个序（cluster-uat 实测抓到）。
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT task_id, issue_id, worker_id, state, dispatched_at, completed_at, generation, fail_class, gap_kind, gaps_json
                 FROM issue_dispatch WHERE issue_id = ?1 ORDER BY rowid ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![issue_id], row_to_dispatch)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// （引入）：全仓最近完结派发的耗时样本
    /// （`node_perf` 估计器数据源）。只取 `completed_at` 已落且晚于
    /// `dispatched_at` 的行（时长为正才有预测意义；0/负 = 数据异常，
    /// 排除而非污染中位数）。类别键 = issue 的 `required_profession`
    /// （trim+小写；空 → `"_"`，与 [`crate::node_perf::normalize_category`]
    /// 同口径）。按 rowid 降序 = 最新优先，`limit` 由调用方给
    /// （建议 [`crate::node_perf::WORKER_SAMPLE_CAP`] × 候选节点数）。
    pub fn recent_completed_dispatch_durations(
        &self,
        limit: i64,
    ) -> Result<Vec<crate::node_perf::WorkerDurationSample>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT d.worker_id,
                        d.completed_at - d.dispatched_at,
                        COALESCE(NULLIF(TRIM(LOWER(i.required_profession)), ''), '_')
                 FROM issue_dispatch d
                 JOIN issue i ON i.id = d.issue_id
                 WHERE d.completed_at IS NOT NULL
                   AND d.completed_at > d.dispatched_at
                 ORDER BY d.rowid DESC
                 LIMIT ?1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![limit], |row| {
                Ok(crate::node_perf::WorkerDurationSample {
                    worker_id: row.get(0)?,
                    duration_secs: row.get(1)?,
                    profession: row.get(2)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// issue 是否有未完结（`dispatched`）派发（防重复派发）。
    pub fn has_active_dispatch(&self, issue_id: i64) -> Result<bool, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        // （goal）：running（已开跑）同样算在途——防同单重复派发。
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM issue_dispatch WHERE issue_id = ?1 AND state IN (?2, ?3)",
                params![
                    issue_id,
                    dispatch_state::DISPATCHED,
                    dispatch_state::RUNNING
                ],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        Ok(n > 0)
    }

    /// 按目标 worker 统计未完结（`dispatched`）派发数（Swarm 匹配器
    /// 负载输入：同分节点选更闲者）。无派发的 worker 不在返回表里（调用方
    /// 按 0 处理）。
    pub fn count_active_dispatch_by_worker(
        &self,
    ) -> Result<std::collections::HashMap<String, usize>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT worker_id, COUNT(*) FROM issue_dispatch
                 WHERE state IN (?1, ?2) GROUP BY worker_id",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(
                params![dispatch_state::DISPATCHED, dispatch_state::RUNNING],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize)),
            )
            .map_err(|e| e.to_string())?;
        let mut map = std::collections::HashMap::new();
        for row in rows {
            let (worker, count) = row.map_err(|e| e.to_string())?;
            map.insert(worker, count);
        }
        Ok(map)
    }

    // -------------------------------------------------------------------
    // worker × 任务类型指纹记账（纯逻辑在 fingerprint.rs）
    // -------------------------------------------------------------------

    /// 记一次 (worker, task_type) 成败（评审定案唯一调用点；PASS=成功 /
    /// FAIL=失败，UNSURE 不记）。幂等键 = `task_id`（一派发轮一条：评审
    /// 重放 / estop 复评同轮重评不重复计数）。返回 true = 本次真记账，
    /// false = 该 task_id 已记过（幂等跳过）。台账与计数同事务，不脱节。
    pub fn record_fingerprint_outcome(
        &self,
        worker: &str,
        task_type: &str,
        task_id: &str,
        success: bool,
    ) -> Result<bool, String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let counted = tx
            .execute(
                "INSERT OR IGNORE INTO fingerprint_counted (task_id, worker, outcome, counted_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    task_id,
                    worker,
                    if success { "success" } else { "fail" },
                    Self::now()
                ],
            )
            .map_err(|e| e.to_string())?;
        if counted == 0 {
            // 已记过：tx drop 回滚（台账 INSERT OR IGNORE 本就是 no-op）。
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO worker_fingerprint (worker, task_type, success, total, updated_at)
             VALUES (?1, ?2, ?3, 1, ?4)
             ON CONFLICT(worker, task_type)
             DO UPDATE SET success = success + ?3, total = total + 1, updated_at = ?4",
            params![worker, task_type, i64::from(success), Self::now()],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(true)
    }

    /// 某任务类型下全部 worker 指纹（worker → (成功, 总数)；加权排序的
    /// 输入）。负数防御性钳 0（计数表只应非负，脏数据不放大成 panic）。
    pub fn worker_fingerprints(
        &self,
        task_type: &str,
    ) -> Result<std::collections::HashMap<String, (u64, u64)>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("SELECT worker, success, total FROM worker_fingerprint WHERE task_type = ?1")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![task_type], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?.max(0) as u64,
                    r.get::<_, i64>(2)?.max(0) as u64,
                ))
            })
            .map_err(|e| e.to_string())?;
        let mut map = std::collections::HashMap::new();
        for row in rows {
            let (worker, success, total) = row.map_err(|e| e.to_string())?;
            map.insert(worker, (success, total));
        }
        Ok(map)
    }

    /// 单 worker 指纹（重派换节点评论的档位注记输入；无行 = None）。
    pub fn worker_fingerprint(
        &self,
        worker: &str,
        task_type: &str,
    ) -> Result<Option<(u64, u64)>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT success, total FROM worker_fingerprint
             WHERE worker = ?1 AND task_type = ?2",
            params![worker, task_type],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?.max(0) as u64,
                    r.get::<_, i64>(1)?.max(0) as u64,
                ))
            },
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    /// 终结派发：`done` / `failed`（扩展 cancelled/timeout）。
    /// `dispatched` / `running` 态可终结（已开跑的单回报同样要能落账
    /// ——只认 dispatched 会让 running 回调写回假跳过、issue 卡死
    /// in_progress）——返回 `Ok(true)` 表示本次调用完成了终结
    /// （幂等：重复回调拿到 `Ok(false)`，写回方据此跳过重复评论/转移）。
    pub fn finish_dispatch(&self, task_id: &str, state: &str) -> Result<bool, String> {
        if state != dispatch_state::DONE && state != dispatch_state::FAILED {
            return Err(format!(
                "invalid dispatch state: {state}（可选 done/failed）"
            ));
        }
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        // （goal）：running（已开跑）的单同样要能终结——
        // 准入/RUNNING 信号落地后，写回终结需同时命中 dispatched 与 running。
        let n = conn
            .execute(
                "UPDATE issue_dispatch
                 SET state = ?2, completed_at = ?3
                 WHERE task_id = ?1 AND state IN (?4, ?5)",
                params![
                    task_id,
                    state,
                    Self::now(),
                    dispatch_state::DISPATCHED,
                    dispatch_state::RUNNING
                ],
            )
            .map_err(|e| e.to_string())?;
        Ok(n > 0)
    }

    /// 落派发行评审产出结构化列（v31 评论去 IPC 化；批 4）。两个写入面
    /// 共用：
    /// - 写回漏斗（`write_back_board_dispatch`）：写回终结即落
    ///   `fail_class`——失败 = worker 结构化产出 / 交付守卫合成值 / 空串
    ///   （显式未分类）；成功 = 空串（显式无失败分类）。**列非 NULL 即
    ///   权威**（空串也是权威值：本轮没有失败分类），NULL = 列协议未
    ///   覆盖的行（升级前旧数据 / sweep 超时落定 / 发送失败回滚 / 列写
    ///   失败），消费端对 NULL 行回落评论标记行；
    /// - 评审漏斗（review_issue ❌ 重派臂）：落 `gap_kind` + `gaps_json`
    ///   （评审缺口类 + 结转后清单）。
    ///
    /// `None` = 不动该列（两写入面各管各列，互不覆盖——不是整行覆写）；
    /// `Some` = 幂等覆盖（重派同 task 复用理论不发生，防御性）。
    /// 列是传输不做值域校验（白名单语义在消费端）。
    pub fn set_dispatch_outcome(
        &self,
        task_id: &str,
        fail_class: Option<&str>,
        gap_kind: Option<&str>,
        gaps_json: Option<&str>,
    ) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE issue_dispatch SET
                fail_class = COALESCE(?2, fail_class),
                gap_kind   = COALESCE(?3, gap_kind),
                gaps_json  = COALESCE(?4, gaps_json)
             WHERE task_id = ?1",
            params![task_id, fail_class, gap_kind, gaps_json],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }
    /// 档案仓库 HEAD commit hex）。worker 回传变更集时按 base_commit 对照
    /// 本表裁决归属——无基线行的派发未参与档案管线，到达的变更集不合入。
    /// 幂等 upsert（同 task_id 重派理论不会发生，防御性覆盖）。
    pub fn set_dispatch_baseline(
        &self,
        task_id: &str,
        baseline_commit: &str,
    ) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO dispatch_baseline (task_id, baseline_commit, created_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(task_id) DO UPDATE SET baseline_commit = excluded.baseline_commit",
            params![task_id, baseline_commit, Self::now()],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 查派发基线（变更集归属裁决：`None` = 该派发未参与档案管线）。
    pub fn get_dispatch_baseline(&self, task_id: &str) -> Result<Option<String>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT baseline_commit FROM dispatch_baseline WHERE task_id = ?1",
            params![task_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    /// issue 当前活跃（`dispatched`）派发记录（cancel 入口：拿到 task_id
    /// 才能下行 cancel，同时确认该 issue 确有在途派发；多条取最新）。
    pub fn get_active_dispatch(&self, issue_id: i64) -> Result<Option<DispatchRecord>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        // （goal）：running（已开跑）同样算在途。
        conn.query_row(
            "SELECT task_id, issue_id, worker_id, state, dispatched_at, completed_at, generation, fail_class, gap_kind, gaps_json
             FROM issue_dispatch WHERE issue_id = ?1 AND state IN (?2, ?3)
             ORDER BY rowid DESC LIMIT 1",
            params![
                issue_id,
                dispatch_state::DISPATCHED,
                dispatch_state::RUNNING
            ],
            row_to_dispatch,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    /// 全部在途派发（超时 sweep 扫描用；时间升序——最老的先处理）。
    /// （goal）：running（已开跑）同样在途——worker 中途失联的
    /// running 单必须仍能被超时 sweep 兜底终结，否则永久卡死（型）。
    pub fn list_active_dispatches(&self) -> Result<Vec<DispatchRecord>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT task_id, issue_id, worker_id, state, dispatched_at, completed_at, generation, fail_class, gap_kind, gaps_json
                 FROM issue_dispatch WHERE state IN (?1, ?2) ORDER BY rowid ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(
                params![dispatch_state::DISPATCHED, dispatch_state::RUNNING],
                row_to_dispatch,
            )
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// （goal）：worker 出队开跑上报 → dispatched → running。
    /// 只允许 dispatched → running（重复上报/已终态诚实返回 false）。
    /// 返回是否发生了转移。
    pub fn mark_dispatch_running(&self, task_id: &str, worker_id: &str) -> Result<bool, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let n = conn
            .execute(
                "UPDATE issue_dispatch SET state = ?1
                 WHERE task_id = ?2 AND worker_id = ?3 AND state = ?4",
                params![
                    dispatch_state::RUNNING,
                    task_id,
                    worker_id,
                    dispatch_state::DISPATCHED
                ],
            )
            .map_err(|e| format!("mark_dispatch_running: {e}"))?;
        Ok(n > 0)
    }

    // -----------------------------------------------------------------------
    // 自检取证路由持久层（表 `selfcheck_pending`）
    //
    // selfcheck 派发刻意不写 issue_dispatch（Route 0 会当交付写回），路由键
    // 以本表持久化：gateway 重启后内存注册表清零，worker 取证回调凭本表兜
    // 底路由；status/response 是二段验收状态机（NULL=回调未到，Some=已路由
    // 待二段完成，完成删行）。写侧失败一律 Err 由调用方 warn 降级（内存注
    // 册表照常工作 = 旧行为），绝不阻断回调路由。
    // -----------------------------------------------------------------------

    /// 登记（自检派发成功后与内存注册表同批写）。
    pub fn register_selfcheck_pending(
        &self,
        task_id: &str,
        issue_id: i64,
        worker_id: &str,
    ) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO selfcheck_pending (task_id, issue_id, worker_id, status, response, created_at)
             VALUES (?1, ?2, ?3, NULL, NULL, ?4)",
            params![task_id, issue_id, worker_id, chrono::Utc::now().timestamp()],
        )
        .map_err(|e| format!("register_selfcheck_pending: {e}"))?;
        Ok(())
    }

    /// 路由落地（worker 取证回调被路由时烧入 status/response）：只覆写
    /// `status IS NULL` 的行——首个回调定案，worker 重试的重复回调不覆盖
    /// 已烧入的证据（语义与内存注册表 take-即移除的防重入一致）。
    /// 返回 false = 行不存在或已路由。
    pub fn mark_selfcheck_routed(
        &self,
        task_id: &str,
        status: &str,
        response: &str,
    ) -> Result<bool, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let n = conn
            .execute(
                "UPDATE selfcheck_pending SET status = ?1, response = ?2
                 WHERE task_id = ?3 AND status IS NULL",
                params![status, response, task_id],
            )
            .map_err(|e| format!("mark_selfcheck_routed: {e}"))?;
        Ok(n > 0)
    }

    /// 路由兜底查（gateway 重启后内存注册表 miss 时）：只认未路由行
    /// （status IS NULL）——已路由行的重复回调走 Route 0 miss（Ok 短路），
    /// 不会二次触发二段验收。
    pub fn get_pending_selfcheck_route(&self, task_id: &str) -> Result<Option<i64>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT issue_id FROM selfcheck_pending
             WHERE task_id = ?1 AND status IS NULL",
            params![task_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("get_pending_selfcheck_route: {e}"))
    }

    /// 全量在途行（sweep 两臂的数据源）。
    pub fn list_selfcheck_pending(&self) -> Result<Vec<SelfcheckPendingRow>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT task_id, issue_id, worker_id, status, response, created_at
                 FROM selfcheck_pending ORDER BY rowid ASC",
            )
            .map_err(|e| format!("list_selfcheck_pending: {e}"))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(SelfcheckPendingRow {
                    task_id: r.get(0)?,
                    issue_id: r.get(1)?,
                    worker_id: r.get(2)?,
                    status: r.get(3)?,
                    response: r.get(4)?,
                    created_at: r.get(5)?,
                })
            })
            .map_err(|e| format!("list_selfcheck_pending: {e}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("list_selfcheck_pending: {e}"))
    }

    /// 二段验收完成删行（sweep 恢复重放与回调正常路径共用）。
    pub fn delete_selfcheck_pending(&self, task_id: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "DELETE FROM selfcheck_pending WHERE task_id = ?1",
            params![task_id],
        )
        .map_err(|e| format!("delete_selfcheck_pending: {e}"))?;
        Ok(())
    }

    /// 同 issue 是否仍有在途取证（含已路由待二段完成——跨重启的重入闸，
    /// 内存注册表重启清零后由本查询兜底）。
    pub fn has_selfcheck_pending_for_issue(&self, issue_id: i64) -> Result<bool, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM selfcheck_pending WHERE issue_id = ?1",
                params![issue_id],
                |r| r.get(0),
            )
            .map_err(|e| format!("has_selfcheck_pending_for_issue: {e}"))?;
        Ok(n > 0)
    }

    // 试玩取证路由持久层（表 `playtest_pending`，P3b 机器行为闸）
    //
    // 与 selfcheck_pending 同形态（同缺陷谱系同根修）：试玩派发不写
    // issue_dispatch，路由键持久化；status/response 是定案状态机
    // （NULL=回调未到，Some=已烧入待定案臂消费，完成删行）。写侧失败一律
    // Err 由调用方 warn 降级，绝不阻断回调路由。
    // -----------------------------------------------------------------------

    /// 登记（试玩派发成功后与内存注册表同批写）。
    pub fn register_playtest_pending(
        &self,
        task_id: &str,
        issue_id: i64,
        worker_id: &str,
    ) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO playtest_pending (task_id, issue_id, worker_id, status, response, created_at)
             VALUES (?1, ?2, ?3, NULL, NULL, ?4)",
            params![task_id, issue_id, worker_id, chrono::Utc::now().timestamp()],
        )
        .map_err(|e| format!("register_playtest_pending: {e}"))?;
        Ok(())
    }

    /// 路由落地（worker 试玩回调被路由时烧入 status/response）：只覆写
    /// `status IS NULL` 的行——首个回调定案，重复回调不覆盖已烧入的报告。
    /// 返回 false = 行不存在或已路由。
    pub fn mark_playtest_routed(
        &self,
        task_id: &str,
        status: &str,
        response: &str,
    ) -> Result<bool, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let n = conn
            .execute(
                "UPDATE playtest_pending SET status = ?1, response = ?2
                 WHERE task_id = ?3 AND status IS NULL",
                params![status, response, task_id],
            )
            .map_err(|e| format!("mark_playtest_routed: {e}"))?;
        Ok(n > 0)
    }

    /// 路由兜底查（gateway 重启后内存注册表 miss 时）：只认未路由行
    /// （status IS NULL）——已路由行的重复回调走 Route 0 miss（Ok 短路）。
    pub fn get_pending_playtest_route(&self, task_id: &str) -> Result<Option<i64>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT issue_id FROM playtest_pending
             WHERE task_id = ?1 AND status IS NULL",
            params![task_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("get_pending_playtest_route: {e}"))
    }

    /// 全量在途行（sweep 两臂的数据源）。
    pub fn list_playtest_pending(&self) -> Result<Vec<PlaytestPendingRow>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT task_id, issue_id, worker_id, status, response, created_at
                 FROM playtest_pending ORDER BY rowid ASC",
            )
            .map_err(|e| format!("list_playtest_pending: {e}"))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(PlaytestPendingRow {
                    task_id: r.get(0)?,
                    issue_id: r.get(1)?,
                    worker_id: r.get(2)?,
                    status: r.get(3)?,
                    response: r.get(4)?,
                    created_at: r.get(5)?,
                })
            })
            .map_err(|e| format!("list_playtest_pending: {e}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("list_playtest_pending: {e}"))
    }

    /// 定案臂完成删行（sweep 恢复重放与回调正常路径共用）。
    pub fn delete_playtest_pending(&self, task_id: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "DELETE FROM playtest_pending WHERE task_id = ?1",
            params![task_id],
        )
        .map_err(|e| format!("delete_playtest_pending: {e}"))?;
        Ok(())
    }

    /// 同 issue 是否仍有在途试玩（含已路由待定案——跨重启的重入闸，
    /// 内存注册表重启清零后由本查询兜底）。
    pub fn has_playtest_pending_for_issue(&self, issue_id: i64) -> Result<bool, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM playtest_pending WHERE issue_id = ?1",
                params![issue_id],
                |r| r.get(0),
            )
            .map_err(|e| format!("has_playtest_pending_for_issue: {e}"))?;
        Ok(n > 0)
    }

    // -----------------------------------------------------------------------
    // 挑战入口关闭记录（表 `challenge_gate`，v32 评论去 IPC 化）
    //
    // 行在场 = 入口关闭中（每单至多一条，issue_id 主键）。机器消费面三处
    // （bot 挑战受理闸 / dispatch 廉价确认段 / 人工重派意图检查）全部走
    // 本表；「⛔ 挑战入口关闭」评论只是人读通知，不承载解析契约。写侧
    // 失败一律 Err 由调用方 warn 降级——gate 是护栏不是主路径：写失败 =
    // 入口保持开放（挑战书照常受理，只是失去「重复挑战不开修订循环」的
    // 预算护栏），绝不阻断评审/派发主线。
    // -----------------------------------------------------------------------

    /// 入口关闭落账（set-or-keep）：已有记录 = 不动，返回
    /// `just_closed = false`。关闭锚以**首次**关闭时点为准——重复收口
    /// （评审重放会多次走到收口点）不改锚，锚漂移会让「intent 变化重开」
    /// 判据失真。
    pub fn close_challenge_gate(
        &self,
        issue_id: i64,
        intent_hash: &str,
        chains: u32,
    ) -> Result<(ChallengeGate, bool), String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let inserted = tx
            .execute(
                "INSERT OR IGNORE INTO challenge_gate (issue_id, intent_hash, chains, closed_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    issue_id,
                    intent_hash,
                    chains as i64,
                    chrono::Utc::now().timestamp()
                ],
            )
            .map_err(|e| format!("close_challenge_gate: {e}"))?;
        let gate = tx
            .query_row(
                "SELECT issue_id, intent_hash, chains, closed_at FROM challenge_gate
                 WHERE issue_id = ?1",
                params![issue_id],
                row_to_challenge_gate,
            )
            .optional()
            .map_err(|e| format!("close_challenge_gate: {e}"))?
            .ok_or_else(|| "close_challenge_gate: 落账后读回为空".to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok((gate, inserted > 0))
    }

    /// 入口关闭记录读取：无行 = 入口开放。读失败 = Err，由消费方各自
    /// 降级（受理闸/廉价确认段按「无 gate」继续——护栏不阻断主线；人工
    /// 重派意图检查按「无 gate」= 不解挂 Blocked，保守）。
    pub fn challenge_gate_of(&self, issue_id: i64) -> Result<Option<ChallengeGate>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT issue_id, intent_hash, chains, closed_at FROM challenge_gate
             WHERE issue_id = ?1",
            params![issue_id],
            row_to_challenge_gate,
        )
        .optional()
        .map_err(|e| format!("challenge_gate_of: {e}"))
    }

    /// 清除入口关闭记录（源单 intent 指纹变化 = 单据被改过 = 重开挑战
    /// 入口）。返回是否有记录被清（幂等：无记录 = false）。
    pub fn clear_challenge_gate(&self, issue_id: i64) -> Result<bool, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let n = conn
            .execute(
                "DELETE FROM challenge_gate WHERE issue_id = ?1",
                params![issue_id],
            )
            .map_err(|e| format!("clear_challenge_gate: {e}"))?;
        Ok(n > 0)
    }

    /// 旧 JSON 账本 gate 记录迁入（批 4 一次性迁移专用，
    /// [`crate::challenge_chain::migrate_legacy_gates`] 唯一调用方）：
    /// `closed_at` 原样保留——关闭时点是历史事实不重戳。set-or-keep：
    /// 表内已有同单记录 = 不动，返回 false。单据已不存在（JSON 账本与
    /// board.db 失配，如库被重建）= 不写返回 false——gate 对不存在的单
    /// 没有意义，`foreign_keys` 恒开下硬写只会让迁移每次启动必败。
    pub(crate) fn import_challenge_gate(&self, gate: &ChallengeGate) -> Result<bool, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let n = conn
            .execute(
                "INSERT OR IGNORE INTO challenge_gate (issue_id, intent_hash, chains, closed_at)
                 SELECT ?1, ?2, ?3, ?4 WHERE EXISTS (SELECT 1 FROM issue WHERE id = ?1)",
                params![
                    gate.issue_id,
                    gate.intent_hash,
                    gate.chains as i64,
                    gate.closed_at
                ],
            )
            .map_err(|e| format!("import_challenge_gate: {e}"))?;
        Ok(n > 0)
    }

    // -----------------------------------------------------------------------
    // 接力确认轮次（表 `relay_round`，v33 评论去 IPC 化）
    //
    // 一行 = 一轮接力生命周期：`open`（接力派发成功）→ `confirmed`（收货）
    // | `rejected`（退回上游）。机器消费面四处（闭合判定 / reject 消耗判定 /
    // 自继续连续计数 / 上游回查）全部走本表；「🔀 接力」「✅ 接力确认闭合」
    // 「↩️ 接力 reject 退回」系统评论只是人读镜像。**行与镜像评论同一事务
    // 落库**——此前账本就是那三条评论的 marker 行，评论写失败 = 账本没有
    // 这一轮，二者天然不可能错配；入表后必须靠事务保住这条不变量。
    // -----------------------------------------------------------------------

    /// 开轮：接力派发成功后落一轮 `open` 记录 + 人读通知评论（同一事务）。
    /// 评论与轮次必须同单（镜像评论挂错单 = 调用方状态错乱，loud 拒绝）。
    pub fn open_relay_round(
        &self,
        round: &NewRelayRound,
        comment: NewComment,
    ) -> Result<(RelayRound, Comment), String> {
        if comment.content.trim().is_empty() {
            return Err("comment content must not be empty".to_string());
        }
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let comment = add_comment_on(&tx, &comment)?;
        if comment.issue_id != round.issue_id {
            return Err(format!(
                "open_relay_round: 镜像评论属于单 {}，与本轮单 {} 不符",
                comment.issue_id, round.issue_id
            ));
        }
        // 开轮时点 = 镜像评论时点（同一事务内两个 now() 跨秒界会错位 1s，
        // 用评论的时点保证「轮与它的通知同时出现」）。
        let now = comment.created_at;
        tx.execute(
            "INSERT INTO relay_round
                 (issue_id, form, upstream, target, self_round, state, anchor_comment_id,
                  created_at, closed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL)",
            params![
                round.issue_id,
                round.form.as_str(),
                round.upstream,
                round.target,
                round.self_round as i64,
                RelayRoundState::Open.as_str(),
                comment.id,
                now
            ],
        )
        .map_err(|e| format!("open_relay_round: {e}"))?;
        let saved = relay_round_by_id(&tx, tx.last_insert_rowid())
            .map_err(|e| format!("open_relay_round: {e}"))?;
        tx.commit().map_err(|e| e.to_string())?;
        self.wait_registry.notify_comment(&comment);
        Ok((saved, comment))
    }

    /// 该单全部接力轮次（id 升序 = 开轮时序；末行 = 最新一轮）。
    pub fn list_relay_rounds(&self, issue_id: i64) -> Result<Vec<RelayRound>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {RELAY_ROUND_COLS} FROM relay_round WHERE issue_id = ?1 ORDER BY id ASC"
            ))
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![issue_id], row_to_relay_round)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 闭合一轮：`open` → 终态（`confirmed` / `rejected`）+ 人读镜像评论
    /// （同一事务）。占轮靠 `UPDATE … WHERE state = 'open'` 原子完成——
    /// 轮不存在 / 已闭合 = 返回 `None` 且**不落评论**（镜像评论必须与
    /// 状态转移同生同灭：没有转移就不该有「已闭合」通知）。
    pub fn close_relay_round(
        &self,
        round_id: i64,
        state: RelayRoundState,
        comment: NewComment,
    ) -> Result<Option<RelayRound>, String> {
        if state == RelayRoundState::Open {
            return Err("close_relay_round: state 必须是终态（confirmed/rejected）".to_string());
        }
        if comment.content.trim().is_empty() {
            return Err("comment content must not be empty".to_string());
        }
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let moved = tx
            .execute(
                "UPDATE relay_round SET state = ?2, closed_at = ?3
                 WHERE id = ?1 AND state = 'open'",
                params![round_id, state.as_str(), Self::now()],
            )
            .map_err(|e| format!("close_relay_round: {e}"))?;
        if moved == 0 {
            // 尚无任何写入，tx 析构回滚 = no-op。
            return Ok(None);
        }
        let issue_id: i64 = tx
            .query_row(
                "SELECT issue_id FROM relay_round WHERE id = ?1",
                params![round_id],
                |r| r.get(0),
            )
            .map_err(|e| format!("close_relay_round: {e}"))?;
        if comment.issue_id != issue_id {
            return Err(format!(
                "close_relay_round: 镜像评论属于单 {}，与本轮单 {} 不符",
                comment.issue_id, issue_id
            ));
        }
        let comment = add_comment_on(&tx, &comment)?;
        let saved =
            relay_round_by_id(&tx, round_id).map_err(|e| format!("close_relay_round: {e}"))?;
        tx.commit().map_err(|e| e.to_string())?;
        self.wait_registry.notify_comment(&comment);
        Ok(Some(saved))
    }

    /// 旧评论锚点重建的轮次批量迁入（批 4 一次性迁移专用，
    /// [`crate::relay_round::migrate_legacy_relay_anchors`] 唯一调用方）：
    /// 全部轮次 + 完成旗标（`board_meta`）**同一事务**——中途失败整批回滚、
    /// 旗标不落，下次启动重试；绝不会出现「迁一半」的半套轮次。单据已不
    /// 存在的轮次跳过（`foreign_keys` 恒开下硬写只会让迁移每次启动必
    /// 败）；`id` 不保留（轮次身份 = 单内时序，迁移按旧评论时序重排）；
    /// 已有轮次行的单据整单跳过（set-or-keep，防任何重入路径翻倍）。
    /// 返回实际迁入行数。
    pub(crate) fn import_relay_rounds(
        &self,
        rounds: &[RelayRound],
        done_flag: &str,
    ) -> Result<usize, String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let mut imported = 0usize;
        // 单据级裁决缓存（每单只查一次库）：true = 表内已有轮次行，整单跳过
        // （set-or-keep，防任何重入路径翻倍）；false = 迁入。迁入首行后同单
        // 后续行不得再查库——否则会把自己刚写的行当成「已有」而漏迁。查库
        // 失败必须上抛（不能降级成「跳过」：那会让迁移带着空表落旗标）。
        let mut verdicts: std::collections::HashMap<i64, bool> = std::collections::HashMap::new();
        for round in rounds {
            if let Some(keep) = verdicts.get(&round.issue_id).copied() {
                if keep {
                    continue;
                }
            } else {
                let exists: i64 = tx
                    .query_row(
                        "SELECT COUNT(*) FROM relay_round WHERE issue_id = ?1",
                        params![round.issue_id],
                        |r| r.get(0),
                    )
                    .map_err(|e| format!("import_relay_rounds: {e}"))?;
                verdicts.insert(round.issue_id, exists > 0);
                if exists > 0 {
                    continue;
                }
            }
            imported += insert_legacy_relay_round(&tx, round)?;
        }
        tx.execute(
            "INSERT INTO board_meta(key, value) VALUES(?1, '1')
             ON CONFLICT(key) DO UPDATE SET value = '1'",
            params![done_flag],
        )
        .map_err(|e| format!("import_relay_rounds: {e}"))?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(imported)
    }

    // -----------------------------------------------------------------------
    // 挑战诱导段（表 `challenge_nudge`，v33 评论去 IPC 化）
    //
    // 每单至多一条（issue_id 主键），写入 = 覆盖为最新。机器消费面两处
    // （评审「已诱导过」闩 = 行在场 / dispatch 注入载荷 = 行 content 且
    // 不早于最新派发时点）；四个落板点的诱导评论只是人读镜像，与行同一
    // 事务落库。
    // -----------------------------------------------------------------------

    /// 落诱导段：诱导评论（人读镜像）+ 载荷行（同一事务）。评论正文
    /// trim 后必须以 [`crate::challenge::CHALLENGE_NUDGE_MARKER`] 开头——
    /// 诱导评论的身份就是它的开头（四个落板点共用同一渲染源），不走样
    /// 的评论不该进这张表（loud 拒绝，防调用方把普通评论误当诱导落板）。
    pub fn add_challenge_nudge(&self, comment: NewComment) -> Result<Comment, String> {
        let content = comment.content.trim();
        if !content.starts_with(crate::challenge::CHALLENGE_NUDGE_MARKER) {
            return Err(
                "add_challenge_nudge: 评论正文必须以挑战诱导标记开头（render_nudge_comment / \
                 render_challenge_reject_notice / render_challenge_malformed_notice / \
                 render_lastcall_comment 的产物）"
                    .to_string(),
            );
        }
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let comment = add_comment_on(&tx, &comment)?;
        tx.execute(
            "INSERT INTO challenge_nudge (issue_id, content, created_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(issue_id) DO UPDATE SET content = ?2, created_at = ?3",
            params![comment.issue_id, content, comment.created_at],
        )
        .map_err(|e| format!("add_challenge_nudge: {e}"))?;
        tx.commit().map_err(|e| e.to_string())?;
        self.wait_registry.notify_comment(&comment);
        Ok(comment)
    }

    /// 诱导段读取：无行 = 本单从未落过诱导段。载荷 `content` 与评论正
    /// 文 trim 后逐字一致（随包注入字节不变）。
    pub fn challenge_nudge_of(&self, issue_id: i64) -> Result<Option<ChallengeNudge>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT issue_id, content, created_at FROM challenge_nudge WHERE issue_id = ?1",
            params![issue_id],
            row_to_challenge_nudge,
        )
        .optional()
        .map_err(|e| format!("challenge_nudge_of: {e}"))
    }

    /// 旧诱导评论重建的载荷行批量迁入（批 4 一次性迁移专用，
    /// [`crate::challenge::migrate_legacy_nudges`] 唯一调用方）：全部行 +
    /// 完成旗标同一事务（语义同 [`Self::import_relay_rounds`]）。已有载
    /// 荷行的单据跳过（set-or-keep）。
    pub(crate) fn import_challenge_nudges(
        &self,
        nudges: &[ChallengeNudge],
        done_flag: &str,
    ) -> Result<usize, String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let mut imported = 0usize;
        for nudge in nudges {
            imported += tx
                .execute(
                    "INSERT OR IGNORE INTO challenge_nudge (issue_id, content, created_at)
                     SELECT ?1, ?2, ?3 WHERE EXISTS (SELECT 1 FROM issue WHERE id = ?1)",
                    params![nudge.issue_id, nudge.content, nudge.created_at],
                )
                .map_err(|e| format!("import_challenge_nudges: {e}"))?;
        }
        tx.execute(
            "INSERT INTO board_meta(key, value) VALUES(?1, '1')
             ON CONFLICT(key) DO UPDATE SET value = '1'",
            params![done_flag],
        )
        .map_err(|e| format!("import_challenge_nudges: {e}"))?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(imported)
    }

    /// 评论文本包含任一针串的单据 id（升序；**批 4 旧评论协议迁移专用**——
    /// 运行期机器事实一律读结构化列/表，不扫评论正文）。
    pub(crate) fn issue_ids_with_comment_containing(
        &self,
        needles: &[&str],
    ) -> Result<Vec<i64>, String> {
        if needles.is_empty() {
            return Ok(Vec::new());
        }
        let where_clause = needles
            .iter()
            .enumerate()
            .map(|(i, _)| format!("instr(content, ?{}) > 0", i + 1))
            .collect::<Vec<_>>()
            .join(" OR ");
        let sql = format!(
            "SELECT DISTINCT issue_id FROM comment WHERE {where_clause} ORDER BY issue_id ASC"
        );
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(needles), |r| r.get(0))
            .map_err(|e| format!("issue_ids_with_comment_containing: {e}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("issue_ids_with_comment_containing: {e}"))
    }

    // -----------------------------------------------------------------------
    // 决策审计探针（activity_log `auto_decide` 行按决策词检索）
    //
    // `record_auto_decide`（bot 评审漏斗）每条决策都落一行 `auto_decide`
    // 活动，details JSON 携带 `decision` 词——它本就是结构化审计记录。
    // 评审链上几处「某决策发生过没有 / 发生过几次」的闩此前靠扫评论文本
    // （「⛔ 挑战确认」「📋 挑战受理」等通知文案），通知文案成了机器契约；
    // 改读审计行 = 读那份本就存在的结构化事实（同一落点、同一事务序
    // 写下，不新增任何状态）。
    // -----------------------------------------------------------------------

    /// 该单指定决策词的全部 `auto_decide` 活动行 details（JSON 对象，按行
    /// id 升序；调用方在 Rust 侧按 `reason` 等字段二次筛）。details 非
    /// JSON / 无 `decision` 字段 / 词不精确相等的行不进结果——与
    /// [`Self::latest_auto_decide`] 同一解析。
    pub fn auto_decide_details(
        &self,
        issue_id: i64,
        decision: &str,
    ) -> Result<Vec<serde_json::Value>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT details FROM activity_log
                 WHERE issue_id = ?1 AND action = 'auto_decide'
                 ORDER BY id ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![issue_id], |r| r.get::<_, Option<String>>(0))
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for details in rows {
            let details = details.map_err(|e| e.to_string())?;
            // 与 latest_auto_decide 同一理解（auto_decide_word）+ 同一 JSON
            // 解析结果：词匹配即取该对象的 reason 等字段二次筛。
            if let Some(value) = parse_auto_decide_details(details.as_deref())
                && value.get("decision").and_then(|d| d.as_str()) == Some(decision)
            {
                out.push(value);
            }
        }
        Ok(out)
    }

    /// 该单是否存在指定决策词的 `auto_decide` 活动行。
    pub fn has_auto_decide(&self, issue_id: i64, decision: &str) -> Result<bool, String> {
        Ok(!self.auto_decide_details(issue_id, decision)?.is_empty())
    }

    /// 该单指定决策词的 `auto_decide` 活动行数。
    pub fn count_auto_decide(&self, issue_id: i64, decision: &str) -> Result<usize, String> {
        Ok(self.auto_decide_details(issue_id, decision)?.len())
    }

    /// E（goal）：授予标签台账（board_meta `granted_tags`，JSON
    /// `{node_id: [tags]}`）。合并授予：节点已拥有（自报或已授予）的不重复。
    /// 返回实际新授予的标签。兜底派发场景：master 把 relaxed 掉的缺失标签
    /// 授予节点——同类后续任务正常匹配，降级路径越走越少。
    pub fn grant_tags_to_node(
        &self,
        node_id: &str,
        tags: &[String],
    ) -> Result<Vec<String>, String> {
        const KEY: &str = "granted_tags";
        // 单临界区 RMW：曾拆成 get_meta/set_meta 两次独立加锁——
        // 落定波与 sweep 波并发授予同一节点时后写者覆盖前写者，丢一次授予
        //（下次授予自愈，但该次匹配滑进松弛阶梯 + 一条误导性降级评论）。
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let existing: Option<String> = conn
            .query_row(
                "SELECT value FROM board_meta WHERE key = ?1",
                params![KEY],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| format!("get_meta: {e}"))?;
        // 横扫族 C 六轮（2026-11-06）纪律同款（append_pending_merge /
        // pop_pending_merge 先例）：存量 JSON 损坏时静默当空 map = 本次
        // 授予回写把全部既有节点授予整条毁掉（且读侧 granted_tags_map
        // 同步隐形）——诚实拒绝写，原授予保留，调用方拿到 Err。
        let mut map: std::collections::HashMap<String, Vec<String>> =
            serde_json::from_str(&existing.unwrap_or_else(|| "{}".to_string())).map_err(|e| {
                format!(
                    "grant_tags_to_node: granted_tags 解析失败（原授予保留，本次授予未写入）: {e}"
                )
            })?;
        let entry = map.entry(node_id.to_string()).or_default();
        let mut granted_new = Vec::new();
        for t in tags {
            let t = t.trim();
            if t.is_empty() {
                continue;
            }
            if !entry.iter().any(|x| x.eq_ignore_ascii_case(t)) {
                entry.push(t.to_string());
                granted_new.push(t.to_string());
            }
        }
        if !granted_new.is_empty() {
            let value =
                serde_json::to_string(&map).map_err(|e| format!("序列化 granted_tags: {e}"))?;
            conn.execute(
                "INSERT INTO board_meta(key, value) VALUES(?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = ?2",
                params![KEY, value],
            )
            .map_err(|e| format!("set_meta: {e}"))?;
        }
        Ok(granted_new)
    }

    /// 授予标签查询（node_id → tags；无授予返回空 map）。
    pub fn granted_tags_map(
        &self,
    ) -> Result<std::collections::HashMap<String, Vec<String>>, String> {
        const KEY: &str = "granted_tags";
        let raw = self.get_meta(KEY)?.unwrap_or_else(|| "{}".to_string());
        // 只读投影：损坏按「无授予」处理是 fail-closed 安全方向（库内数据
        // 不动），但静默隐形会让授权面悄然失效——WARN 留痕。
        match serde_json::from_str::<std::collections::HashMap<String, Vec<String>>>(&raw) {
            Ok(m) => Ok(m),
            Err(e) => {
                tracing::warn!("[board] granted_tags 解析失败（按无授予处理，库内数据保留）: {e}");
                Ok(Default::default())
            }
        }
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let v: Option<String> = conn
            .query_row(
                "SELECT value FROM board_meta WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| format!("get_meta: {e}"))?;
        Ok(v)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO board_meta(key, value) VALUES(?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = ?2",
            params![key, value],
        )
        .map_err(|e| format!("set_meta: {e}"))?;
        Ok(())
    }

    /// 重平衡候选：其他 worker 上「已派未开跑」的单（queued-only）。
    pub fn list_queued_dispatches_excluding(
        &self,
        exclude_worker: &str,
    ) -> Result<Vec<DispatchRecord>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT task_id, issue_id, worker_id, state, dispatched_at, completed_at, generation, fail_class, gap_kind, gaps_json
                 FROM issue_dispatch
                 WHERE state = ?1 AND worker_id != ?2
                 ORDER BY rowid ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(
                params![dispatch_state::DISPATCHED, exclude_worker],
                row_to_dispatch,
            )
            .map_err(|e| format!("list_queued_dispatches_excluding: {e}"))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| format!("row: {e}"))?);
        }
        Ok(out)
    }

    /// 管理端取消派发（per-task cancel 的 A 侧落账）：state → cancelled +
    /// `dispatch_cancelled` 活动（同事务）。`dispatched` / `running` 态可取消
    /// ——running 是的「已开跑」态，worker 侧 token cancel 支持打断
    /// 执行中的任务，A 侧必须放行（否则用户无法取消在途单，
    /// 误报「派发已终结」）；取消后迟到的回调被写回终态守卫幂等丢弃。
    /// 返回 `Ok(Some(record))` 表示本次调用赢得竞态（调用方据此才下行
    /// task_cancel RPC）；`Ok(None)` = 已终结（写回回调 / 超时 sweep 先到），
    /// 幂等跳过、不写活动。
    pub fn cancel_dispatch(
        &self,
        task_id: &str,
        actor: &Actor,
    ) -> Result<Option<DispatchRecord>, String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let now = Self::now();
        let n = tx
            .execute(
                "UPDATE issue_dispatch
                 SET state = ?2, completed_at = ?3
                 WHERE task_id = ?1 AND state IN (?4, ?5)",
                params![
                    task_id,
                    dispatch_state::CANCELLED,
                    now,
                    dispatch_state::DISPATCHED,
                    dispatch_state::RUNNING
                ],
            )
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(None); // 已终结——竞态输了，无活动可写
        }
        let issue_id: i64 = tx
            .query_row(
                "SELECT issue_id FROM issue_dispatch WHERE task_id = ?1",
                params![task_id],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        insert_activity(
            &tx,
            issue_id,
            actor,
            "dispatch_cancelled",
            Some(&serde_json::json!({ "task_id": task_id }).to_string()),
            now,
        )?;
        tx.commit().map_err(|e| e.to_string())?;
        drop(conn); // 释放锁再 get_dispatch（防持锁重入死锁）
        self.get_dispatch(task_id)
    }

    /// 超时兜底终结（sweep）：state → failed + `dispatch_timeout` 活动。
    /// `WHERE state IN ('dispatched','running')` 守卫与写回回调竞态——
    /// `Ok(Some(record))` = 本次调用赢得竞态（调用方负责 ⛔ System 评论 +
    /// dispatch_failed 通知）；`Ok(None)` = 回调已先终结，跳过。
    pub fn fail_dispatch(
        &self,
        task_id: &str,
        details: &str,
    ) -> Result<Option<DispatchRecord>, String> {
        self.fail_dispatch_inner(task_id, details, None)
    }

    /// 竞态闸代际扩展（双闸）：与 [`Self::fail_dispatch`] 同形
    /// （state IN dispatched/running 守卫 + dispatch_timeout 活动），再加
    /// `generation = expected_generation` 等值校验——sweep 的失败判定基于
    /// 列表快照，若终态写之间记录代际已变（同 conn 锁内可），视为竞态输
    /// （`Ok(None)`），不落终态。与写回闸（write_back 的 echo 代际校验，
    /// a）形态对称。
    pub fn fail_dispatch_checked(
        &self,
        task_id: &str,
        details: &str,
        expected_generation: i64,
    ) -> Result<Option<DispatchRecord>, String> {
        self.fail_dispatch_inner(task_id, details, Some(expected_generation))
    }

    /// 代际口径统一：`expected_generation = Some(g)` 时 WHERE 追加代际等值。
    fn fail_dispatch_inner(
        &self,
        task_id: &str,
        details: &str,
        expected_generation: Option<i64>,
    ) -> Result<Option<DispatchRecord>, String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let now = Self::now();
        let n = if let Some(expected) = expected_generation {
            tx.execute(
                "UPDATE issue_dispatch
                 SET state = ?2, completed_at = ?3
                 WHERE task_id = ?1 AND state IN (?4, ?5) AND generation = ?6",
                params![
                    task_id,
                    dispatch_state::FAILED,
                    now,
                    dispatch_state::DISPATCHED,
                    dispatch_state::RUNNING,
                    expected
                ],
            )
            .map_err(|e| e.to_string())?
        } else {
            tx.execute(
                "UPDATE issue_dispatch
                 SET state = ?2, completed_at = ?3
                 WHERE task_id = ?1 AND state IN (?4, ?5)",
                params![
                    task_id,
                    dispatch_state::FAILED,
                    now,
                    dispatch_state::DISPATCHED,
                    dispatch_state::RUNNING
                ],
            )
            .map_err(|e| e.to_string())?
        };
        if n == 0 {
            return Ok(None); // 写回回调先到——竞态输了
        }
        let issue_id: i64 = tx
            .query_row(
                "SELECT issue_id FROM issue_dispatch WHERE task_id = ?1",
                params![task_id],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        let actor = Actor::system("board");
        insert_activity(
            &tx,
            issue_id,
            &actor,
            "dispatch_timeout",
            Some(&serde_json::json!({ "task_id": task_id, "details": details }).to_string()),
            now,
        )?;
        tx.commit().map_err(|e| e.to_string())?;
        drop(conn); // 释放锁再 get_dispatch（防持锁重入死锁）
        self.get_dispatch(task_id)
    }

    // -----------------------------------------------------------------------
    // 自动化（autopilot 规则 CRUD + run 簿记）
    // -----------------------------------------------------------------------

    /// 建自动化规则。cron/title/name 非空校验在此；cron 表达式本身的合法性
    /// 由 handler 层经 `nemesis-cron` 的 validate_schedule 校验（store 不依赖
    /// nemesis-cron）。
    pub fn create_autopilot(&self, n: &NewAutopilot) -> Result<Autopilot, String> {
        if n.name.trim().is_empty() {
            return Err("autopilot name must not be empty".to_string());
        }
        if n.title.trim().is_empty() {
            return Err("autopilot title must not be empty".to_string());
        }
        if n.cron.trim().is_empty() {
            return Err("autopilot cron must not be empty".to_string());
        }
        // mode 值闸（create 臂；空串归一 live，未知值 loud 拒绝）。
        let mode = crate::models::validate_autopilot_mode(&n.mode)?;
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let now = Self::now();
        conn.execute(
            "INSERT INTO autopilot
             (name, cron, title, description, priority, project_id, target, enabled, auto_plan, acceptance_criteria, session_key, mode, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                n.name,
                n.cron,
                n.title,
                n.description,
                n.priority,
                n.project_id,
                n.target,
                n.enabled as i64,
                n.auto_plan as i64,
                n.acceptance_criteria.as_deref().unwrap_or(""),
                n.session_key.as_deref().unwrap_or(""),
                mode,
                now,
                now, // updated_at（BUG-20261126-136 同族：此前错引 ?13 复用 created_at 槽位）
            ],
        )
        .map_err(|e| format!("create_autopilot: {e}"))?;
        let id = conn.last_insert_rowid();
        drop(conn); // 释放锁再 get_autopilot（防持锁重入死锁）
        self.get_autopilot(id)
    }

    pub fn get_autopilot(&self, id: i64) -> Result<Autopilot, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT * FROM autopilot WHERE id = ?1",
            params![id],
            row_to_autopilot,
        )
        .optional()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("autopilot {id} not found"))
    }

    pub fn list_autopilots(&self) -> Result<Vec<Autopilot>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("SELECT * FROM autopilot ORDER BY id ASC")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], row_to_autopilot)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 字段级部分更新（None = 不改；空串 title/name 拒绝）。
    pub fn update_autopilot(&self, id: i64, patch: &AutopilotPatch) -> Result<Autopilot, String> {
        if let Some(n) = &patch.name
            && n.trim().is_empty()
        {
            return Err("autopilot name must not be empty".to_string());
        }
        if let Some(t) = &patch.title
            && t.trim().is_empty()
        {
            return Err("autopilot title must not be empty".to_string());
        }
        if let Some(c) = &patch.cron
            && c.trim().is_empty()
        {
            return Err("autopilot cron must not be empty".to_string());
        }
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let old: Autopilot = conn
            .query_row(
                "SELECT * FROM autopilot WHERE id = ?1",
                params![id],
                row_to_autopilot,
            )
            .optional()
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("autopilot {id} not found"))?;

        let name = patch.name.clone().unwrap_or(old.name);
        let cron = patch.cron.clone().unwrap_or(old.cron);
        let title = patch.title.clone().unwrap_or(old.title);
        let description = patch.description.clone().unwrap_or(old.description);
        let priority = patch.priority.unwrap_or(old.priority);
        let project_id = patch.project_id.or(old.project_id);
        let target = patch.target.clone().unwrap_or(old.target);
        let enabled = patch.enabled.unwrap_or(old.enabled);
        let auto_plan = patch.auto_plan.unwrap_or(old.auto_plan);
        // F-：Some(v) 直接覆盖（`Some("")` = 清空 = 不填语义）；None = 保持原值。
        let acceptance_criteria = patch
            .acceptance_criteria
            .clone()
            .unwrap_or(old.acceptance_criteria.clone().unwrap_or_default());
        // 父会话绑定，语义同 acceptance_criteria（`Some("")` = 清空）。
        let session_key = patch
            .session_key
            .clone()
            .unwrap_or(old.session_key.clone().unwrap_or_default());
        // mode patch（update 臂；Some(v) = 改，None = 保持；值闸同 create）。
        let mode = match &patch.mode {
            Some(v) => crate::models::validate_autopilot_mode(v)?,
            None => old.mode.clone(),
        };
        conn.execute(
            "UPDATE autopilot
             SET name = ?2, cron = ?3, title = ?4, description = ?5, priority = ?6,
                 project_id = ?7, target = ?8, enabled = ?9, auto_plan = ?10,
                 acceptance_criteria = ?11, session_key = ?12, mode = ?13, updated_at = ?14
             WHERE id = ?1",
            params![
                id,
                name,
                cron,
                title,
                description,
                priority,
                project_id,
                target,
                enabled as i64,
                auto_plan as i64,
                acceptance_criteria,
                session_key,
                mode,
                Self::now(),
            ],
        )
        .map_err(|e| format!("update_autopilot: {e}"))?;
        drop(conn); // 释放锁再 get_autopilot（防持锁重入死锁）
        self.get_autopilot(id)
    }

    /// 删除规则（run 历史 = origin=autopilot/{id} 的 issue，不随删）。
    /// 返回是否真的删了（幂等：重复删 = false）。
    pub fn remove_autopilot(&self, id: i64) -> Result<bool, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let n = conn
            .execute("DELETE FROM autopilot WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        Ok(n > 0)
    }

    /// 回存 / 清除 live CronService job id（注册/摘除 job 后的簿记写）。
    pub fn set_autopilot_cron_job(&self, id: i64, cron_job_id: Option<&str>) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let n = conn
            .execute(
                // 簿记写入不碰 updated_at（它是内容/授权版本，B33 血统戳
                // `rule:{id}@{updated_at}` 的语义锚点）：cron job id 回存
                // 在每次 gateway 启动同步都会发生，bump 会让版本号无内容
                // 漂移，在途单子的旧版血统就回查不到规则当时的身份了。
                "UPDATE autopilot SET cron_job_id = ?2 WHERE id = ?1",
                params![id, cron_job_id],
            )
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err(format!("autopilot {id} not found"));
        }
        Ok(())
    }

    /// 触发落账：last_run_at = now。
    ///
    /// 不碰 updated_at（同 [`Self::set_autopilot_cron_job`] 的版本语义）：
    /// 每次 fire 都 bump 会让 `rule:{id}@{updated_at}` 血统戳逐次漂移——
    /// 版本应只随内容/授权状态变化（create / update_autopilot），不随
    /// 触发变化。
    pub fn mark_autopilot_run(&self, id: i64) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let n = conn
            .execute(
                "UPDATE autopilot SET last_run_at = ?2 WHERE id = ?1",
                params![id, Self::now()],
            )
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err(format!("autopilot {id} not found"));
        }
        Ok(())
    }

    /// run 历史：按 origin（autopilot/{id}）建的 issue，时间降序截断
    /// （autopilot.runs 面板数据源）。
    pub fn list_issues_by_origin(
        &self,
        origin_type: &str,
        origin_id: &str,
        limit: usize,
    ) -> Result<Vec<Issue>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT * FROM issue
                 WHERE origin_type = ?1 AND origin_id = ?2
                 ORDER BY created_at DESC, id DESC LIMIT ?3",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![origin_type, origin_id, limit as i64], row_to_issue)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// run 历史（只按 origin_type，不钉 origin_id）：flow 模板 on_transition
    /// 回写订阅的数据源——按模板 origin_type 拉「来源单」全量（时间降序截断），
    /// 逐单比对回写状态文件决定是否补发。外循环域剥离批 C-2。
    pub fn list_issues_by_origin_type(
        &self,
        origin_type: &str,
        limit: usize,
    ) -> Result<Vec<Issue>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT * FROM issue
                 WHERE origin_type = ?1
                 ORDER BY created_at DESC, id DESC LIMIT ?2",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![origin_type, limit as i64], row_to_issue)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 回写轮询窗口（R4/R5 复评整改）：状态过滤**下推 SQL** + `updated_at`
    /// 水位增量。只拉「回写候选态」（调用方传，如 in_review/done/cancelled）
    /// 且 `updated_at` 严大于水位的行，按 updated_at 升序——状态转移刷新
    /// `updated_at`（`set_status` 等全部转移入口同刷新），旧任务后转态也会
    /// 进入下一窗口，固定 LIMIT 创建序窗口把旧任务挤出去的饥饿形态不复存
    /// 在；调用方以「本批成功收口的最后一条 updated_at」推进水位（失败停推
    /// ——下轮从水位重扫，已收口单靠游标 Noop 幂等去重）。
    ///
    /// 与 [`Self::list_issues_by_origin_type`] 的分工：本方法是回写轮询的
    /// 唯一数据源（旧方法保留给既有消费方/测试对照）。
    pub fn list_issues_for_writeback(
        &self,
        origin_type: &str,
        after_updated_at: i64,
        statuses: &[&str],
        limit: usize,
    ) -> Result<Vec<Issue>, String> {
        if statuses.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let placeholders = statuses.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
        // 占位序：?1 origin_type、?2 水位、?3.. 状态集、末位 limit。
        let sql = format!(
            "SELECT * FROM issue
             WHERE origin_type = ?1 AND updated_at > ?2 AND status IN ({placeholders})
             ORDER BY updated_at ASC, id ASC LIMIT ?{}",
            statuses.len() + 3,
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let mut bind: Vec<Box<dyn rusqlite::ToSql>> = vec![
            Box::new(origin_type.to_string()),
            Box::new(after_updated_at),
        ];
        for s in statuses {
            bind.push(Box::new(s.to_string()));
        }
        bind.push(Box::new(limit as i64));
        let rows = stmt
            .query_map(rusqlite::params_from_iter(bind.iter()), row_to_issue)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    // -----------------------------------------------------------------------
    // 统计（看板列计数 / 验收）
    // -----------------------------------------------------------------------

    /// 按状态计数的 issue 数（看板列头徽标）。
    pub fn count_by_status(&self) -> Result<Vec<(IssueStatus, i64)>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("SELECT status, COUNT(*) FROM issue GROUP BY status")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                let s: String = r.get(0)?;
                let n: i64 = r.get(1)?;
                IssueStatus::from_str(&s).map(|st| (st, n)).ok_or_else(|| {
                    rusqlite::Error::FromSqlConversionFailure(
                        0,
                        rusqlite::types::Type::Text,
                        format!("unknown status {s}").into(),
                    )
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    // -----------------------------------------------------------------------
    // 讨论频道 + 任务资产（Swarm；impl-plan）
    // -----------------------------------------------------------------------

    /// master 启动装配时 ensure 四个默认频道（`#dev` / `#qa` / `#general` /
    /// `#team`），`INSERT OR IGNORE` 幂等。
    pub fn ensure_default_channels(&self) -> Result<(), String> {
        // #team（认领机制）：团队频道，认领播报落点。第四个
        // 默认频道——INSERT OR IGNORE 幂等，老部署下次启动自动补种零迁移。
        for name in ["#dev", "#qa", "#general", "#team"] {
            self.conn
                .lock()
                .map_err(|e| e.to_string())?
                .execute(
                    "INSERT OR IGNORE INTO channel (name, topic, created_at) VALUES (?1, '', ?2)",
                    params![name, Self::now()],
                )
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// 建频道；名归一化（缺 `#` 前缀自动补），重名报错。
    pub fn create_channel(&self, new: NewChannel) -> Result<Channel, String> {
        let name = normalize_channel_name(&new.name)?;
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let now = Self::now();
        conn.execute(
            "INSERT INTO channel (name, topic, created_at) VALUES (?1, ?2, ?3)",
            params![name, new.topic, now],
        )
        .map_err(|e| {
            if e.to_string().contains("UNIQUE") {
                format!("channel {name} already exists")
            } else {
                e.to_string()
            }
        })?;
        Ok(Channel {
            id: conn.last_insert_rowid(),
            name,
            topic: new.topic,
            created_at: now,
        })
    }

    /// 频道列表（建频道序）。
    pub fn list_channels(&self) -> Result<Vec<Channel>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("SELECT id, name, topic, created_at FROM channel ORDER BY id")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok(Channel {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    topic: row.get(2)?,
                    created_at: row.get(3)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 按名取频道（输入同样归一化）。
    pub fn get_channel_by_name(&self, name: &str) -> Result<Option<Channel>, String> {
        let name = normalize_channel_name(name)?;
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT id, name, topic, created_at FROM channel WHERE name = ?1",
            params![name],
            |row| {
                Ok(Channel {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    topic: row.get(2)?,
                    created_at: row.get(3)?,
                })
            },
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    /// 成员入频道（幂等 upsert；频道不存在报错——FK 之外的显式校验）。
    pub fn join_channel(&self, channel_id: i64, member: Actor) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let exists: Option<i64> = conn
            .query_row(
                "SELECT id FROM channel WHERE id = ?1",
                params![channel_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        if exists.is_none() {
            return Err(format!("channel {channel_id} not found"));
        }
        conn.execute(
            "INSERT OR IGNORE INTO channel_member
                 (channel_id, member_type, member_id, last_seen_message_id)
             VALUES (?1, ?2, ?3, 0)",
            params![channel_id, member.kind, member.id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 成员离频道（幂等；成员下线**不**调这个——回来还在）。
    pub fn leave_channel(&self, channel_id: i64, member: &Actor) -> Result<(), String> {
        self.conn
            .lock()
            .map_err(|e| e.to_string())?
            .execute(
                "DELETE FROM channel_member
                 WHERE channel_id = ?1 AND member_type = ?2 AND member_id = ?3",
                params![channel_id, member.kind, member.id],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 成员是否在任何频道有成员行（first-join 判据：跨全表零行 =
    /// 全新节点，才允许自动收编；手动 join 过任一频道或被管理员
    /// leave 出的成员不再被 announce 自动拉回）。
    pub fn has_any_channel_membership(&self, member: &Actor) -> Result<bool, String> {
        let n: i64 = self
            .conn
            .lock()
            .map_err(|e| e.to_string())?
            .query_row(
                "SELECT COUNT(*) FROM channel_member WHERE member_type = ?1 AND member_id = ?2",
                params![member.kind, member.id],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        Ok(n > 0)
    }

    /// 上行发言统一落库入口（`board.comment.post` 的存储侧；impl-plan
    /// ① + 幂等）。单次持锁完成三步，对其他 store 调用方原子：
    /// ① `msg_dedup` 认领（同 `(origin_node, client_msg_id)` 重复 → 直接
    /// 返回首响，不重复落库）；② 落库（issue 评论走 [`add_comment_on`]
    /// 全副作用 / 频道消息走 [`append_channel_message_on`]）；③ `seq_ledger`
    /// 登记单调 seq。中途失败回滚认领行，同 id 重试不受影响。
    /// `kind_tag`：issue → `CommentType` 词（未知归 comment）；channel →
    /// `channel_message_type` 词。
    #[allow(clippy::too_many_arguments)]
    pub fn post_discussion_envelope(
        &self,
        origin_node: &str,
        client_msg_id: &str,
        target_kind: &str,
        target_id: i64,
        sender: &Actor,
        content: &str,
        reply_to: Option<i64>,
        kind_tag: &str,
    ) -> Result<PostedMessage, String> {
        if content.trim().is_empty() {
            return Err("content must not be empty".to_string());
        }
        if client_msg_id.trim().is_empty() {
            return Err("client_msg_id must not be empty".to_string());
        }
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let now = BoardStore::now();

        // BUG-20261114-031：认领 + 落库 + seq 登记 + 首响回填全程**单事务**
        // ——此前无事务，中途失败路径只删认领行，② 已写的评论/订阅/活动/
        // 通知残留半套，同 id 重试会整套重落（重复评论 + 重复通知），文档
        // 承诺的「同 id 重试不受影响」被实现打破。事务化后任何一步失败整体
        // 回滚（认领行一并撤销），原显式 DELETE 回滚臂不再需要。
        let tx = conn.transaction().map_err(|e| e.to_string())?;

        // ① 幂等认领：INSERT OR IGNORE 占位；changes()==0 → 重复请求。
        tx.execute(
            "INSERT OR IGNORE INTO msg_dedup (origin_node, client_msg_id, first_response, created_at)
             VALUES (?1, ?2, '', ?3)",
            params![origin_node, client_msg_id, now],
        )
        .map_err(|e| e.to_string())?;
        if tx.changes() == 0 {
            let cached: String = tx
                .query_row(
                    "SELECT first_response FROM msg_dedup
                     WHERE origin_node = ?1 AND client_msg_id = ?2",
                    params![origin_node, client_msg_id],
                    |r| r.get(0),
                )
                .map_err(|e| e.to_string())?;
            return Ok(PostedMessage {
                is_new: false,
                message_id: 0,
                seq: 0,
                response: serde_json::from_str(&cached).unwrap_or(serde_json::Value::Null),
            });
        }

        // ②③ 落库 + seq 登记；任一步失败 = 事务 drop 整体回滚，同 id 可重试。
        // 落库成功的评论留档（等待事件化：commit 后 notify 等待者）。
        let mut landed_comment: Option<Comment> = None;
        let posted = (|| -> Result<PostedMessage, String> {
            let message_id = match target_kind {
                thread_kind::ISSUE => {
                    let ctype = CommentType::from_str(kind_tag).unwrap_or(CommentType::Comment);
                    let comment = add_comment_on(
                        &tx,
                        &NewComment {
                            issue_id: target_id,
                            author: sender.clone(),
                            content: content.to_string(),
                            parent_id: reply_to,
                            ctype,
                        },
                    )?;
                    landed_comment = Some(comment.clone());
                    comment.id
                }
                thread_kind::CHANNEL => {
                    let msg = append_channel_message_on(
                        &tx,
                        &NewChannelMessage {
                            channel_id: target_id,
                            sender: sender.clone(),
                            content: content.to_string(),
                            parent_id: reply_to,
                            mtype: kind_tag.to_string(),
                        },
                    )?;
                    msg.id
                }
                other => return Err(format!("unknown thread kind: {other}")),
            };
            tx.execute(
                "INSERT INTO seq_ledger (thread_kind, thread_id, message_id, sender_id, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![target_kind, target_id, message_id, sender.id, now],
            )
            .map_err(|e| e.to_string())?;
            let seq = tx.last_insert_rowid();
            let response = if target_kind == thread_kind::ISSUE {
                serde_json::json!({"comment_id": message_id, "seq": seq})
            } else {
                serde_json::json!({"message_id": message_id, "seq": seq})
            };
            Ok(PostedMessage {
                is_new: true,
                message_id,
                seq,
                response,
            })
        })();

        match posted {
            Ok(p) => {
                tx.execute(
                    "UPDATE msg_dedup SET first_response = ?3
                     WHERE origin_node = ?1 AND client_msg_id = ?2",
                    params![origin_node, client_msg_id, p.response.to_string()],
                )
                .map_err(|e| e.to_string())?;
                tx.commit().map_err(|e| e.to_string())?;
                // 等待事件化（2026-12-02）：ISSUE 臂评论 commit 后通知
                // 等待者（进程内事件臂第二收口——board_bus 上行发言路径；
                // self/system 过滤在 [`crate::wait::accept_comment`] 单点）。
                if let Some(comment) = landed_comment {
                    self.wait_registry.notify_comment(&comment);
                }
                Ok(p)
            }
            // 失败路径：事务 drop 即整体回滚（认领行 + 已落半套副作用一并
            // 撤销），同 id 重试作为全新请求处理。
            Err(e) => Err(e),
        }
    }

    /// 幂等预检（上行 handler 用）：`(origin_node, client_msg_id)` 已
    /// 认领过则返回缓存首响（None = 全新请求）。预检在额度扣账**之前**——
    /// 重复请求（网络重传）不消耗讨论额度。
    pub fn check_duplicate(
        &self,
        origin_node: &str,
        client_msg_id: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let cached: Option<String> = conn
            .query_row(
                "SELECT first_response FROM msg_dedup
                 WHERE origin_node = ?1 AND client_msg_id = ?2",
                params![origin_node, client_msg_id],
                |r| r.get(0),
            )
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(other.to_string()),
            })?;
        Ok(cached.and_then(|s| serde_json::from_str(&s).ok()))
    }

    /// board.sync 补拉：`since_seq` 之后（不含）的台账行，按 seq 升序，
    /// `limit` 上限。join 原表取发送者/内容（台账只存路由键）。
    pub fn list_messages_since(
        &self,
        since_seq: i64,
        limit: i64,
    ) -> Result<Vec<LedgerEntry>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT l.seq, l.thread_kind, l.thread_id, l.message_id,
                        COALESCE(c.author_type, m.sender_type, '') AS sender_type,
                        COALESCE(c.author_id, m.sender_id, '')      AS sender_id,
                        COALESCE(c.content, m.content, '')          AS content,
                        CASE WHEN l.thread_kind = 'issue' THEN c.parent_id
                             ELSE m.parent_id END                   AS parent_id,
                        COALESCE(c.ctype, m.mtype, '')              AS kind_tag,
                        COALESCE(c.created_at, m.created_at, l.created_at) AS created_at
                 FROM seq_ledger l
                 LEFT JOIN comment c
                     ON l.thread_kind = 'issue' AND c.id = l.message_id
                 LEFT JOIN channel_message m
                     ON l.thread_kind = 'channel' AND m.id = l.message_id
                 WHERE l.seq > ?1
                 ORDER BY l.seq ASC
                 LIMIT ?2",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![since_seq, limit], |row| {
                Ok(LedgerEntry {
                    seq: row.get(0)?,
                    thread_kind: row.get(1)?,
                    thread_id: row.get(2)?,
                    message_id: row.get(3)?,
                    sender_type: row.get(4)?,
                    sender_id: row.get(5)?,
                    content: row.get(6)?,
                    parent_id: row.get(7)?,
                    kind_tag: row.get(8)?,
                    created_at: row.get(9)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 当前全局最大 seq（worker 首次上线的 sync 基线；空表 = 0）。
    pub fn latest_seq(&self) -> Result<i64, String> {
        let n: i64 = self
            .conn
            .lock()
            .map_err(|e| e.to_string())?
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM seq_ledger", [], |r| {
                r.get(0)
            })
            .map_err(|e| e.to_string())?;
        Ok(n)
    }

    /// 频道成员列表（裁决器路由查这张表）。
    pub fn list_channel_members(&self, channel_id: i64) -> Result<Vec<ChannelMember>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT channel_id, member_type, member_id, last_seen_message_id
                 FROM channel_member WHERE channel_id = ?1 ORDER BY member_type, member_id",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![channel_id], |row| {
                Ok(ChannelMember {
                    channel_id: row.get(0)?,
                    member: Actor::new(&row.get::<_, String>(1)?, &row.get::<_, String>(2)?),
                    last_seen_message_id: row.get(3)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 推进未读游标（只前进；`after_id` 补拉语义的写侧）。
    pub fn mark_channel_seen(
        &self,
        channel_id: i64,
        member: &Actor,
        message_id: i64,
    ) -> Result<(), String> {
        self.conn
            .lock()
            .map_err(|e| e.to_string())?
            .execute(
                "UPDATE channel_member SET last_seen_message_id = MAX(last_seen_message_id, ?1)
                 WHERE channel_id = ?2 AND member_type = ?3 AND member_id = ?4",
                params![message_id, channel_id, member.kind, member.id],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 追加频道消息（`mtype` 空串 = text）。
    pub fn append_channel_message(&self, new: NewChannelMessage) -> Result<ChannelMessage, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        append_channel_message_on(&conn, &new)
    }

    /// 增量拉取频道消息：`after_id` 游标语义（补拉与前端翻页同源），
    /// id 升序，`limit` 上限。
    pub fn list_channel_messages(
        &self,
        channel_id: i64,
        after_id: i64,
        limit: i64,
    ) -> Result<Vec<ChannelMessage>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, channel_id, sender_type, sender_id, content, parent_id, mtype, created_at
                 FROM channel_message
                 WHERE channel_id = ?1 AND id > ?2
                 ORDER BY id ASC LIMIT ?3",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![channel_id, after_id, limit], |row| {
                Ok(ChannelMessage {
                    id: row.get(0)?,
                    channel_id: row.get(1)?,
                    sender: Actor::new(&row.get::<_, String>(2)?, &row.get::<_, String>(3)?),
                    content: row.get(4)?,
                    parent_id: row.get(5)?,
                    mtype: row.get(6)?,
                    created_at: row.get(7)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 保留策略清扫：删除 `retention_days` 天前的频道消息，
    /// 返回删除行数；`retention_days <= 0` = 永久保留，直接返回 0。
    /// master 启动 + 每日备份 cron 顺带调用。
    pub fn sweep_channel_messages(&self, retention_days: i64) -> Result<u64, String> {
        if retention_days <= 0 {
            return Ok(0);
        }
        // 受检乘法（BUG-20261107-025 横向扫；同族先例：turn-wal TTL /
        // user_profile decay saturating_mul）——retention_days 是 config
        // 来源 i64（只挡 <=0 无上界），`*24*3600` 溢出在 debug panic（每日
        // 维护任务假死）/ release 环绕 → cutoff 漂移误删全表或漏扫。饱和
        // 语义 = 「保留窗荒谬大 → 什么都不删」（诚实极端值行为）。
        let cutoff = Self::now() - retention_days.saturating_mul(24 * 3600);
        let n = self
            .conn
            .lock()
            .map_err(|e| e.to_string())?
            .execute(
                "DELETE FROM channel_message WHERE created_at < ?1",
                params![cutoff],
            )
            .map_err(|e| e.to_string())?;
        Ok(n as u64)
    }

    /// 登记资产索引（实体文件由调用方先落 `assets/<ref>`，库只记索引）。
    /// 同 ref 重登记 = 幂等 upsert（新内容覆盖索引；path 恒 = ref）。
    /// 登记侧过引用名统一闸（sanitize 文档「注册登记与下载端点两侧都过
    /// 这道」——BUG-20261219-018：此前登记侧只有 trim 空检查，闸靠调用方
    /// 自律；现网四个调用方全部自行过闸，chokepoint 补闸不改现网行为）。
    pub fn register_asset(&self, new: NewAsset) -> Result<BoardAsset, String> {
        let ref_name = new.ref_name;
        crate::sanitize_asset_ref(&ref_name)?;
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let now = Self::now();
        conn.execute(
            "INSERT INTO asset (ref, origin_issue, sha256, size, path, created_at)
             VALUES (?1, ?2, ?3, ?4, ?1, ?5)
             ON CONFLICT(ref) DO UPDATE SET
                 origin_issue = excluded.origin_issue,
                 sha256 = excluded.sha256,
                 size = excluded.size",
            params![ref_name, new.origin_issue, new.sha256, new.size, now],
        )
        .map_err(|e| e.to_string())?;
        let id: i64 = conn
            .query_row(
                "SELECT id FROM asset WHERE ref = ?1",
                params![ref_name],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        Ok(BoardAsset {
            id,
            ref_name: ref_name.clone(),
            origin_issue: new.origin_issue,
            sha256: new.sha256,
            size: new.size,
            path: ref_name,
            created_at: now,
        })
    }

    /// 按引用查资产（下载端点前的 token 校验数据源）。
    pub fn lookup_asset(&self, ref_name: &str) -> Result<Option<BoardAsset>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT id, ref, origin_issue, sha256, size, path, created_at
             FROM asset WHERE ref = ?1",
            params![ref_name],
            |row| {
                Ok(BoardAsset {
                    id: row.get(0)?,
                    ref_name: row.get(1)?,
                    origin_issue: row.get(2)?,
                    sha256: row.get(3)?,
                    size: row.get(4)?,
                    path: row.get(5)?,
                    created_at: row.get(6)?,
                })
            },
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    /// 某个 issue 名下的资产列表。
    pub fn assets_for_issue(&self, issue_id: i64) -> Result<Vec<BoardAsset>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, ref, origin_issue, sha256, size, path, created_at
                 FROM asset WHERE origin_issue = ?1 ORDER BY id",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![issue_id], row_to_asset)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// issue 删除时解绑其名下资产：删 `origin_issue` 命中的行，返回因此
    /// **彻底失去引用**的 ref 列表（引用计数语义——多 issue 引用同一 ref
    /// 时最后一个解绑才删盘）。调用方负责 unlink 返回的实体文件。
    pub fn unbind_assets_for_issue(&self, issue_id: i64) -> Result<Vec<String>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let released: Vec<String> = {
            let mut stmt = conn
                .prepare("SELECT DISTINCT ref FROM asset WHERE origin_issue = ?1")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![issue_id], |r| r.get::<_, String>(0))
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
        };
        conn.execute(
            "DELETE FROM asset WHERE origin_issue = ?1",
            params![issue_id],
        )
        .map_err(|e| e.to_string())?;
        let mut fully_released = Vec::new();
        for ref_name in released {
            let remaining: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM asset WHERE ref = ?1",
                    params![ref_name],
                    |r| r.get(0),
                )
                .map_err(|e| e.to_string())?;
            if remaining == 0 {
                fully_released.push(ref_name);
            }
        }
        Ok(fully_released)
    }

    // -------------------------------------------------------------------
    // 团队经验 team_memory（swarm.5）
    // -------------------------------------------------------------------

    /// 新增经验条目（验收蒸馏唯一写闸的第二道去噪闸）：scope 归一化后与
    /// 现存**未废弃**条目做「同 scope + 内容重复」判定——重复并进旧条目
    /// （use_count+1，旧条目身份稳定，注入端引用不漂移），否则插入新行。
    /// 返回（条目 id, 是否并入旧条目）。空 scope/content 的壳条目调用方
    /// 侧拒绝（评审蒸馏纪律），此处再兜底一次。
    pub fn add_team_memory(&self, new: NewTeamMemory) -> Result<(i64, bool), String> {
        let scope = new.scope.trim().to_lowercase();
        let content = new.content.trim().to_string();
        if scope.is_empty() || content.is_empty() {
            return Err("team memory scope/content must not be empty".to_string());
        }
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        // 同 scope 且内容归一化后相同（或互为包含——同义改写从宽并入）→
        // 重复。deprecated 条目不参与合并（修正语义：新条目可能就是取代
        // 旧经验的）。
        let dup: Option<i64> = conn
            .query_row(
                "SELECT id FROM team_memory
                 WHERE deprecated = 0 AND scope = ?1
                   AND (REPLACE(content, ' ', '') = ?2
                        OR instr(REPLACE(content, ' ', ''), ?2) > 0
                        OR instr(?2, REPLACE(content, ' ', '')) > 0)
                 ORDER BY id LIMIT 1",
                params![scope, content.replace(' ', "")],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        if let Some(id) = dup {
            conn.execute(
                "UPDATE team_memory SET use_count = use_count + 1 WHERE id = ?1",
                params![id],
            )
            .map_err(|e| e.to_string())?;
            return Ok((id, true));
        }
        conn.execute(
            "INSERT INTO team_memory
                 (category, scope, content, source, author, use_count, deprecated, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, ?6)",
            params![
                new.category.trim(),
                scope,
                content,
                new.source.trim(),
                new.author.trim(),
                Self::now()
            ],
        )
        .map_err(|e| e.to_string())?;
        let id = conn.last_insert_rowid();
        Ok((id, false))
    }

    /// 经验条目列表（`include_deprecated=false` 时滤掉软删行；scope 过滤
    /// 精确匹配小写归一化）。排序：use_count 降序 → 新者优先（注入 top-N
    /// 与管理列表共用同一顺序）。
    pub fn list_team_memory(
        &self,
        scope: Option<&str>,
        include_deprecated: bool,
    ) -> Result<Vec<TeamMemoryEntry>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut sql = String::from(
            "SELECT id, category, scope, content, source, author, use_count, deprecated, created_at
             FROM team_memory WHERE 1=1",
        );
        let mut args: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
        if let Some(s) = scope {
            // （BUG-165）：改参数绑定——旧实现字符串拼 SQL + 手工 `''`
            // 转义（SQLite 字面量语境虽完整，但与本文件全参数绑定惯例漂移，
            // 是全 store 唯一的拼接面）。
            sql.push_str(&format!(" AND scope = ?{}", args.len() + 1));
            args.push(Box::new(s.trim().to_lowercase()));
        }
        if !include_deprecated {
            sql.push_str(" AND deprecated = 0");
        }
        sql.push_str(" ORDER BY use_count DESC, id DESC");
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let refs: Vec<&dyn rusqlite::types::ToSql> = args.iter().map(|b| b.as_ref()).collect();
        let rows = stmt
            .query_map(refs.as_slice(), row_to_team_memory)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 关键词检索（scope/content/source LIKE，大小写不敏感；管理 WSAPI 用）。
    pub fn search_team_memory(&self, query: &str) -> Result<Vec<TeamMemoryEntry>, String> {
        // （BUG-164）：与 list_issues 同源转义——旧实现 `%` 直接剥除
        // （含 `%` 的字面条目搜不到、`100%` 退化为 `100` 把 `100x` 也误
        // 命中），`_` 完全未处理（按单字符通配符解释）。
        // ASCII 折叠（BUG-20261113-160）：SQL 侧 `lower()` 只折叠 ASCII——
        // 查询词此前用 Unicode 折叠（to_lowercase），全角/带音标大写被
        // 查询侧折掉而存储侧原样，LIKE 永不命中（搜索漏结果）。折到
        // ASCII 域与存储引擎对齐：ASCII 大小写不敏感保留，非 ASCII 精确。
        let needle = format!(
            "%{}%",
            escape_like(query.trim().to_ascii_lowercase().as_str())
        );
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, category, scope, content, source, author, use_count, deprecated, created_at
                 FROM team_memory
                 WHERE lower(scope) LIKE ?1 ESCAPE '\\'
                    OR lower(content) LIKE ?1 ESCAPE '\\'
                    OR lower(source) LIKE ?1 ESCAPE '\\'
                 ORDER BY use_count DESC, id DESC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![needle], row_to_team_memory)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 注入命中计数（派发注入 top-N 渲染成功后调用；衰减依据）。
    pub fn mark_team_memory_used(&self, ids: &[i64]) -> Result<(), String> {
        if ids.is_empty() {
            return Ok(());
        }
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        for id in ids {
            conn.execute(
                "UPDATE team_memory SET use_count = use_count + 1 WHERE id = ?1",
                params![id],
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// 软删/恢复 deprecated 标记（修正语义：旧经验与实际冲突 →
    /// 标记不覆盖；恢复 = 误标回滚）。
    pub fn set_team_memory_deprecated(&self, id: i64, deprecated: bool) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let n = conn
            .execute(
                "UPDATE team_memory SET deprecated = ?1 WHERE id = ?2",
                params![deprecated as i64, id],
            )
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err(format!("team memory id={id} 不存在"));
        }
        Ok(())
    }

    /// 彻底删除条目（管理 WSAPI remove）。
    pub fn remove_team_memory(&self, id: i64) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let n = conn
            .execute("DELETE FROM team_memory WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err(format!("team memory id={id} 不存在"));
        }
        Ok(())
    }
}

/// 频道名归一化：trim + 缺 `#` 前缀自动补 + 非空校验。
fn normalize_channel_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("channel name must not be empty".to_string());
    }
    Ok(if trimmed.starts_with('#') {
        trimmed.to_string()
    } else {
        format!("#{trimmed}")
    })
}

// ---------------------------------------------------------------------------
// 行映射与内部 helper
// ---------------------------------------------------------------------------

fn display_assignee(issue: &Issue) -> String {
    match (&issue.assignee, &issue.assignee_id) {
        (Some(at), Some(aid)) => format!("{at}/{aid}"),
        _ => "（无）".to_string(),
    }
}

/// patch 应用：`Some(v)` 且 `v != old` → 记变更并返回新值；其余返回旧值。
/// （v == old 时也返回旧值，只是不记变更——幂等更新不算 diff。）
fn apply_patch<T: PartialEq + Clone>(
    changes: &mut Vec<String>,
    name: &str,
    old: &T,
    new: &Option<T>,
) -> T {
    match new {
        Some(v) if v != old => {
            changes.push(name.to_string());
            v.clone()
        }
        _ => old.clone(),
    }
}

/// 可空列（project_id/due_date/acceptance_criteria/parent_issue_id）的 patch：
/// patch `None` = 不动；`Some(v)` = 设为 v（v 为具体值；本 patch 形状不支持
/// 置 NULL——清空走建单或后续专用接口）。
fn apply_set_opt<T: PartialEq + Clone>(
    changes: &mut Vec<String>,
    name: &str,
    old: &Option<T>,
    new: &Option<T>,
) -> Option<T> {
    match new {
        Some(v) if old.as_ref() != Some(v) => {
            changes.push(name.to_string());
            Some(v.clone())
        }
        _ => old.clone(),
    }
}

/// parent_issue_id / project_id 引用完整性校验（系统性检查：
/// issue 表这两列无 REFERENCES 约束，靠这里显式把关）。规则：
/// - project 存在；
/// - parent issue 存在；`self_id = Some(id)` 时禁自引用；并沿 parent 链
///   上溯做环检测（A→B→A）——上限 64 步防存量数据已成环时死循环；
/// - `create_issue` 传 `self_id=None`（新单尚无 id，环不可能成立）。
fn validate_issue_refs_on(
    tx: &rusqlite::Transaction<'_>,
    parent_issue_id: Option<i64>,
    project_id: Option<i64>,
    self_id: Option<i64>,
) -> Result<(), String> {
    if let Some(pid) = parent_issue_id {
        if Some(pid) == self_id {
            return Err(format!("parent_issue_id 不能指向自身（issue {pid}）"));
        }
        let exists: Option<i64> = tx
            .query_row("SELECT id FROM issue WHERE id = ?1", params![pid], |r| {
                r.get(0)
            })
            .optional()
            .map_err(|e| e.to_string())?;
        if exists.is_none() {
            return Err(format!("parent_issue_id {pid} 不存在"));
        }
        let mut cursor = pid;
        for _ in 0..64 {
            let next: Option<Option<i64>> = tx
                .query_row(
                    "SELECT parent_issue_id FROM issue WHERE id = ?1",
                    params![cursor],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            match next.flatten() {
                None => break,
                Some(n) if Some(n) == self_id => {
                    return Err(format!(
                        "parent_issue_id {pid} 会构成父子环（链路回到 issue {}）",
                        self_id.unwrap_or_default()
                    ));
                }
                Some(n) => cursor = n,
            }
        }
    }
    if let Some(proj) = project_id {
        let exists: Option<i64> = tx
            .query_row("SELECT id FROM project WHERE id = ?1", params![proj], |r| {
                r.get(0)
            })
            .optional()
            .map_err(|e| e.to_string())?;
        if exists.is_none() {
            return Err(format!("project_id {proj} 不存在"));
        }
    }
    Ok(())
}

/// 发频道消息的内核（不加锁）：空白内容拒绝 + 空 mtype 归一为 text +
/// 插入。[`BoardStore::append_channel_message`] 与 `post_discussion_envelope`
/// 共用——统一定义。
fn append_channel_message_on(
    conn: &Connection,
    new: &NewChannelMessage,
) -> Result<ChannelMessage, String> {
    if new.content.trim().is_empty() {
        return Err("channel message content must not be empty".to_string());
    }
    let mtype = if new.mtype.trim().is_empty() {
        channel_message_type::TEXT.to_string()
    } else {
        new.mtype.clone()
    };
    // parent_id 端点校验（同 add_comment_on：悬空 / 跨频道引用拒绝；
    // 端点存在 + id 单调 = 结构性无环）。
    if let Some(pid) = new.parent_id {
        let parent_channel: Option<i64> = conn
            .query_row(
                "SELECT channel_id FROM channel_message WHERE id = ?1",
                params![pid],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        match parent_channel {
            None => return Err(format!("parent message {pid} not found")),
            Some(pch) if pch != new.channel_id => {
                return Err(format!(
                    "parent message {pid} belongs to channel {pch}, not {}",
                    new.channel_id
                ));
            }
            Some(_) => {}
        }
    }
    let now = BoardStore::now();
    conn.execute(
        "INSERT INTO channel_message
             (channel_id, sender_type, sender_id, content, parent_id, mtype, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            new.channel_id,
            new.sender.kind,
            new.sender.id,
            new.content,
            new.parent_id,
            mtype,
            now
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(ChannelMessage {
        id: conn.last_insert_rowid(),
        channel_id: new.channel_id,
        sender: new.sender.clone(),
        content: new.content.clone(),
        parent_id: new.parent_id,
        mtype,
        created_at: now,
    })
}

/// 落一条 issue 评论的完整副作用（不加锁内核）：FK 校验 + 评论行 +
/// 订阅 + activity + 站内通知（订阅者 ∪ 指派 − 作者；@提及优先）。
/// [`BoardStore::add_comment`] 与 `post_discussion_envelope` 共用——
/// 统一定义，两个调用方各自用事务包裹本函数（BUG-20261114-031：写序列
/// 自身原子性靠事务，锁只保证与其他调用方不交错）。
fn add_comment_on(conn: &Connection, new: &NewComment) -> Result<Comment, String> {
    // FK 校验 + 顺带取通知标题需要的编号/标题/指派（一次查询）。
    let (number, title, at, aid): (String, String, Option<String>, Option<String>) = conn
        .query_row(
            "SELECT number, title, assignee_type, assignee_id FROM issue WHERE id = ?1",
            params![new.issue_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("issue {} not found", new.issue_id))?;
    let issue_title = format!("{number} {title}");
    let assignee = at.zip(aid).map(|(k, i)| Actor::new(&k, &i));

    // parent_id 端点校验：悬空 / 跨单引用照旧入库会让前端 repliesOf
    // （按本单评论列表过滤 parent_id）静默吞掉回复。parent 必须已存在
    // 且同单——插入 id 单调递增，「端点存在」同时结构性封死引用环。
    if let Some(pid) = new.parent_id {
        let parent_issue: Option<i64> = conn
            .query_row(
                "SELECT issue_id FROM comment WHERE id = ?1",
                params![pid],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        match parent_issue {
            None => return Err(format!("parent comment {pid} not found")),
            Some(pissue) if pissue != new.issue_id => {
                return Err(format!(
                    "parent comment {pid} belongs to issue {pissue}, not {}",
                    new.issue_id
                ));
            }
            Some(_) => {}
        }
    }

    let now = BoardStore::now();
    let id = insert_comment(
        conn,
        new.issue_id,
        &new.author,
        &new.content,
        new.parent_id,
        new.ctype,
        now,
    )?;
    insert_subscriber(conn, new.issue_id, &new.author, "commented")?;
    insert_activity(conn, new.issue_id, &new.author, "commented", None, now)?;

    // 站内通知：收件人 = 订阅者 ∪ 指派 − 作者；@提及优先于
    // 普通评论通知（同一人只收一条）。内容类评论（comment/discussion/
    // question/delivery）全进通知面，机械类（system 注记 / status_change
    // 轨迹）不进——BUG-20261227-055：原 == Comment 门控把 board_wait post
    // 的 @all 评审邀请（discussion）静默排除，邀请零通知。
    if !matches!(new.ctype, CommentType::System | CommentType::StatusChange) {
        let mut recipients = self_subscribers(conn, new.issue_id)?;
        if let Some(a) = &assignee
            && !recipients.iter().any(|r| r == a)
        {
            recipients.push(a.clone());
        }
        let mentioned = extract_mentions(&new.content, &recipients);
        for m in &mentioned {
            if *m != new.author {
                insert_notification(
                    conn,
                    &NewNotification {
                        recipient: m.clone(),
                        kind: notification_kind::MENTIONED.to_string(),
                        title: issue_title.clone(),
                        content: new.content.clone(),
                        issue_id: Some(new.issue_id),
                    },
                    now,
                )?;
            }
        }
        for r in &recipients {
            if *r == new.author || mentioned.iter().any(|m| m == r) {
                continue;
            }
            insert_notification(
                conn,
                &NewNotification {
                    recipient: r.clone(),
                    kind: notification_kind::COMMENTED.to_string(),
                    title: issue_title.clone(),
                    content: new.content.clone(),
                    issue_id: Some(new.issue_id),
                },
                now,
            )?;
        }
    }

    Ok(Comment {
        id,
        issue_id: new.issue_id,
        author: new.author.clone(),
        content: new.content.clone(),
        parent_id: new.parent_id,
        ctype: new.ctype,
        created_at: now,
    })
}

#[allow(clippy::too_many_arguments)]
fn insert_comment(
    conn: &Connection,
    issue_id: i64,
    author: &Actor,
    content: &str,
    parent_id: Option<i64>,
    ctype: CommentType,
    now: i64,
) -> Result<i64, String> {
    conn.execute(
        "INSERT INTO comment (issue_id, author_type, author_id, content, parent_id, ctype, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![issue_id, author.kind, author.id, content, parent_id, ctype.as_str(), now],
    )
    .map_err(|e| e.to_string())?;
    Ok(conn.last_insert_rowid())
}

fn insert_activity(
    conn: &Connection,
    issue_id: i64,
    actor: &Actor,
    action: &str,
    details: Option<&str>,
    now: i64,
) -> Result<(), String> {
    conn.execute(
        "INSERT INTO activity_log (issue_id, actor_type, actor_id, action, details, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![issue_id, actor.kind, actor.id, action, details, now],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// BUG-20261227-054：R-9 触路径互斥判定内核（调用方须已持 conn 锁——
/// [`BoardStore::try_claim_dispatch`] 在同一临界区内调用，检查与 INSERT
/// 之间无插入窗口）。判定：本单有父单且 `[TOUCH]` 非空，存在同父兄弟单
/// **在途**（dispatched/running）且其 `[TOUCH]` 与本单相交 → `Some(冲突
/// 摘要)`；否则 `None`。两侧都要求 `[TOUCH]` 非空（R-9 契约按 touch_paths
/// 交集立约，未声明路径的单不受约束）。issue 行缺席 = `None`（让既有
/// 派发流程自行的失败路径处理，不新增失败形态）。
fn touch_mutex_block_reason(conn: &Connection, issue_id: i64) -> Result<Option<String>, String> {
    let row: Option<(Option<i64>, Option<String>)> = conn
        .query_row(
            "SELECT parent_issue_id, acceptance_criteria FROM issue WHERE id = ?1",
            params![issue_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let Some((Some(parent_id), ac)) = row else {
        return Ok(None);
    };
    let my_touch = crate::planner::parse_touch_paths(ac.as_deref().unwrap_or(""));
    if my_touch.is_empty() {
        return Ok(None);
    }
    let mut stmt = conn
        .prepare(
            "SELECT id, acceptance_criteria FROM issue
             WHERE parent_issue_id = ?1 AND id != ?2
             ORDER BY id",
        )
        .map_err(|e| e.to_string())?;
    let siblings = stmt
        .query_map(params![parent_id, issue_id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
        })
        .map_err(|e| e.to_string())?;
    for sibling in siblings {
        let (sid, sac) = sibling.map_err(|e| e.to_string())?;
        let active: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM issue_dispatch WHERE issue_id = ?1 AND state IN (?2, ?3)",
                params![sid, dispatch_state::DISPATCHED, dispatch_state::RUNNING],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if active == 0 {
            continue;
        }
        let sibling_touch = crate::planner::parse_touch_paths(sac.as_deref().unwrap_or(""));
        let hits: Vec<&str> = sibling_touch
            .iter()
            .filter(|p| my_touch.iter().any(|m| m == *p))
            .map(|p| p.as_str())
            .collect();
        if !hits.is_empty() {
            return Ok(Some(format!(
                "兄弟单 #{sid} 在途且写路径相交: {}",
                hits.join(", ")
            )));
        }
    }
    Ok(None)
}

/// 派发代际号计算（a ④）：该 issue 当前全部派发行数（含历史
/// 终态行）——首派 0、第 N 次重派 N-1。调用方须已持 conn 锁（与写入
/// 同临界区，防并发交错算错代际）。终态历史行计入：重派语义是「轮次
/// 序号」，不是「在途序号」。
fn current_generation(conn: &Connection, issue_id: i64) -> Result<i64, String> {
    conn.query_row(
        "SELECT COUNT(*) FROM issue_dispatch WHERE issue_id = ?1",
        params![issue_id],
        |r| r.get(0),
    )
    .map_err(|e| e.to_string())
}

/// 派发行写入 + `dispatched` 审计活动（调用方须已持 conn 锁——
/// [`BoardStore::try_claim_dispatch`] 的原子性与本函数共享同一临界区）。
fn insert_dispatch_locked(
    conn: &Connection,
    task_id: &str,
    issue_id: i64,
    worker_id: &str,
    actor: &Actor,
    generation: i64,
) -> Result<(), String> {
    let now = BoardStore::now();
    conn.execute(
        "INSERT INTO issue_dispatch (task_id, issue_id, worker_id, state, dispatched_at, generation)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            task_id,
            issue_id,
            worker_id,
            dispatch_state::DISPATCHED,
            now,
            generation
        ],
    )
    .map_err(|e| format!("insert_dispatch: {e}"))?;
    insert_activity(
        conn,
        issue_id,
        actor,
        "dispatched",
        Some(&serde_json::json!({ "task_id": task_id, "worker_id": worker_id }).to_string()),
        now,
    )?;
    Ok(())
}

fn insert_subscriber(
    conn: &Connection,
    issue_id: i64,
    who: &Actor,
    reason: &str,
) -> Result<(), String> {
    conn.execute(
        "INSERT INTO issue_subscriber (issue_id, subscriber_type, subscriber_id, reason)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (issue_id, subscriber_type, subscriber_id)
         DO UPDATE SET reason = excluded.reason",
        params![issue_id, who.kind, who.id, reason],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

fn insert_notification(conn: &Connection, n: &NewNotification, now: i64) -> Result<(), String> {
    conn.execute(
        "INSERT INTO notification (recipient_type, recipient_id, kind, title, content, issue_id, read, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7)",
        params![n.recipient.kind, n.recipient.id, n.kind, n.title, n.content, n.issue_id, now],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// issue 的订阅者列表（通知收件人候选；轻量查询，无 reason）。
fn self_subscribers(conn: &Connection, issue_id: i64) -> Result<Vec<Actor>, String> {
    let mut stmt = conn
        .prepare("SELECT subscriber_type, subscriber_id FROM issue_subscriber WHERE issue_id = ?1")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(params![issue_id], |r| {
            Ok(Actor::new(&r.get::<_, String>(0)?, &r.get::<_, String>(1)?))
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

/// 从评论内容提取 @提及：`@<id>` token，与候选 Actor 的 id 精确匹配（kind
/// 不区分——看板里节点 id 即身份）。头字符剥到 `@` 为止（容忍 `(@id`、
/// 中日韩文紧邻）；尾部只剥标点、保留 `-`/`_`（节点 id 常含连字符，如
/// `@node-b`）。未命中候选的 @token 静默忽略（自由文本不报错）；去重保序。
fn extract_mentions(content: &str, candidates: &[Actor]) -> Vec<Actor> {
    let mut hits: Vec<Actor> = Vec::new();
    for token in content.split_whitespace() {
        let trimmed = token
            .trim_start_matches(|c: char| c != '@')
            .trim_end_matches(|c: char| !c.is_alphanumeric() && c != '_' && c != '-');
        let Some(mentioned) = trimmed.strip_prefix('@') else {
            continue;
        };
        if mentioned.is_empty() {
            continue;
        }
        if let Some(a) = candidates.iter().find(|a| a.id == mentioned)
            && !hits.iter().any(|h: &Actor| h.id == a.id)
        {
            hits.push(a.clone());
        }
    }
    hits
}

fn row_to_challenge_gate(row: &rusqlite::Row<'_>) -> rusqlite::Result<ChallengeGate> {
    Ok(ChallengeGate {
        issue_id: row.get(0)?,
        intent_hash: row.get(1)?,
        chains: row.get::<_, i64>(2)?.max(0) as u32,
        closed_at: row.get(3)?,
    })
}

/// `auto_decide` 活动行 details JSON（details 缺席 / 非 JSON = None）。
/// [`BoardStore::latest_auto_decide`] 与 [`BoardStore::auto_decide_details`]
/// 共用——两处对「这条活动的决策词是什么」必须是同一种解析。
fn parse_auto_decide_details(details: Option<&str>) -> Option<serde_json::Value> {
    serde_json::from_str(details?).ok()
}

/// `auto_decide` 活动行 details JSON 里的 `decision` 词（details 缺席 /
/// 非 JSON / 无该字段 / 非字符串 = None）。
fn auto_decide_word(details: Option<&str>) -> Option<String> {
    let value = parse_auto_decide_details(details)?;
    value.get("decision")?.as_str().map(|s| s.to_string())
}

/// `relay_round` 行读取列序（id, issue_id, form, upstream, target, self_round,
/// state, anchor_comment_id, created_at, closed_at）——与
/// [`row_to_relay_round`] 的下标一一对应。
const RELAY_ROUND_COLS: &str = "id, issue_id, form, upstream, target, self_round, state, \
     anchor_comment_id, created_at, closed_at";

/// 线值未知（form / state）= `FromSqlConversionFailure` loud 失败——行一旦
/// 读不出枚举说明库被外部改坏或版本倒灌，静默回落成任何一个枚举值都会
/// 让接力判定（闭合 / 退回）在错误的轮次上生效。
fn row_to_relay_round(row: &rusqlite::Row<'_>) -> rusqlite::Result<RelayRound> {
    let form: String = row.get(2)?;
    let form = RelayForm::parse(&form).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            2,
            rusqlite::types::Type::Text,
            format!("relay_round.form 未知线值：{form}").into(),
        )
    })?;
    let state: String = row.get(6)?;
    let state = RelayRoundState::parse(&state).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            6,
            rusqlite::types::Type::Text,
            format!("relay_round.state 未知线值：{state}").into(),
        )
    })?;
    Ok(RelayRound {
        id: row.get(0)?,
        issue_id: row.get(1)?,
        form,
        upstream: row.get(3)?,
        target: row.get(4)?,
        self_round: row.get::<_, i64>(5)?.max(0) as u32,
        state,
        anchor_comment_id: row.get(7)?,
        created_at: row.get(8)?,
        closed_at: row.get(9)?,
    })
}

fn relay_round_by_id(conn: &Connection, id: i64) -> rusqlite::Result<RelayRound> {
    conn.query_row(
        &format!("SELECT {RELAY_ROUND_COLS} FROM relay_round WHERE id = ?1"),
        params![id],
        row_to_relay_round,
    )
}

/// 迁移迁入一行轮次：单据不存在 = 0 行（`foreign_keys` 恒开下不硬写），
/// 否则 1 行。`created_at` / `closed_at` 原样保留（旧评论时点是历史事实）。
fn insert_legacy_relay_round(
    tx: &rusqlite::Transaction<'_>,
    round: &RelayRound,
) -> Result<usize, String> {
    tx.execute(
        "INSERT INTO relay_round
             (issue_id, form, upstream, target, self_round, state, anchor_comment_id,
              created_at, closed_at)
         SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9
         WHERE EXISTS (SELECT 1 FROM issue WHERE id = ?1)",
        params![
            round.issue_id,
            round.form.as_str(),
            round.upstream,
            round.target,
            round.self_round as i64,
            round.state.as_str(),
            round.anchor_comment_id,
            round.created_at,
            round.closed_at
        ],
    )
    .map_err(|e| format!("import_relay_rounds: {e}"))
}

fn row_to_challenge_nudge(row: &rusqlite::Row<'_>) -> rusqlite::Result<ChallengeNudge> {
    Ok(ChallengeNudge {
        issue_id: row.get(0)?,
        content: row.get(1)?,
        created_at: row.get(2)?,
    })
}

fn row_to_dispatch(row: &rusqlite::Row<'_>) -> rusqlite::Result<DispatchRecord> {
    Ok(DispatchRecord {
        task_id: row.get(0)?,
        issue_id: row.get(1)?,
        worker_id: row.get(2)?,
        state: row.get(3)?,
        dispatched_at: row.get(4)?,
        completed_at: row.get(5)?,
        generation: row.get(6)?,
        fail_class: row.get(7)?,
        gap_kind: row.get(8)?,
        gaps_json: row.get(9)?,
    })
}

fn row_to_asset(row: &rusqlite::Row<'_>) -> rusqlite::Result<BoardAsset> {
    Ok(BoardAsset {
        id: row.get(0)?,
        ref_name: row.get(1)?,
        origin_issue: row.get(2)?,
        sha256: row.get(3)?,
        size: row.get(4)?,
        path: row.get(5)?,
        created_at: row.get(6)?,
    })
}

/// team_memory 行映射（SELECT 列序必须与本函数一一对应）。
fn row_to_team_memory(row: &rusqlite::Row<'_>) -> rusqlite::Result<TeamMemoryEntry> {
    let deprecated: i64 = row.get(7)?;
    Ok(TeamMemoryEntry {
        id: row.get(0)?,
        category: row.get(1)?,
        scope: row.get(2)?,
        content: row.get(3)?,
        source: row.get(4)?,
        author: row.get(5)?,
        use_count: row.get(6)?,
        deprecated: deprecated != 0,
        created_at: row.get(8)?,
    })
}

fn row_to_autopilot(row: &rusqlite::Row<'_>) -> rusqlite::Result<Autopilot> {
    let enabled: i64 = row.get("enabled")?;
    let auto_plan: i64 = row.get("auto_plan")?;
    // F-：列 NOT NULL DEFAULT ''——空串归一为 None（「没填」统一语义，
    // 与 issue.acceptance_criteria 的 Option 用法对齐）。
    let acceptance_criteria: String = row.get("acceptance_criteria")?;
    // 父会话绑定列，同款空串归一 None。
    let session_key: String = row.get("session_key")?;
    // 触发模式列（v25；DB DEFAULT 'live' 与 serde default 同步——空串也
    // 归一 live，防手工改库留下的空值放大成未知态）。
    let mode: String = row.get("mode")?;
    let mode = if mode.trim().is_empty() {
        crate::models::AUTOPILOT_MODE_LIVE.to_string()
    } else {
        mode
    };
    Ok(Autopilot {
        id: row.get("id")?,
        name: row.get("name")?,
        cron: row.get("cron")?,
        title: row.get("title")?,
        description: row.get("description")?,
        priority: row.get("priority")?,
        project_id: row.get("project_id")?,
        target: row.get("target")?,
        enabled: enabled != 0,
        auto_plan: auto_plan != 0,
        acceptance_criteria: Some(acceptance_criteria).filter(|s| !s.trim().is_empty()),
        session_key: Some(session_key).filter(|s| !s.trim().is_empty()),
        mode,
        cron_job_id: row.get("cron_job_id")?,
        last_run_at: row.get("last_run_at")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn row_to_notification(row: &rusqlite::Row<'_>) -> rusqlite::Result<Notification> {
    let read: i64 = row.get("read")?;
    Ok(Notification {
        id: row.get("id")?,
        recipient: Actor::new(
            &row.get::<_, String>("recipient_type")?,
            &row.get::<_, String>("recipient_id")?,
        ),
        kind: row.get("kind")?,
        title: row.get("title")?,
        content: row.get("content")?,
        issue_id: row.get("issue_id")?,
        read: read != 0,
        created_at: row.get("created_at")?,
    })
}

/// LIKE 通配符转义已提升为 crate 间统一定义 `nemesis_utils::sanitize::escape_like`
/// （BUG-163 口径；usage_store request_logs 过滤同源消费）——本 crate 原地委托，语义不变。
fn escape_like(needle: &str) -> String {
    nemesis_utils::sanitize::escape_like(needle)
}

fn row_to_issue(row: &rusqlite::Row<'_>) -> rusqlite::Result<Issue> {
    let status_s: String = row.get("status")?;
    let status = IssueStatus::from_str(&status_s).unwrap_or(IssueStatus::Backlog);
    let assignee_type: Option<String> = row.get("assignee_type")?;
    let origin_type: Option<String> = row.get("origin_type")?;
    let origin_id: Option<String> = row.get("origin_id")?;
    // Swarm：required_tags JSON TEXT → Vec（坏 JSON/NULL 宽容为空）。
    let required_tags_json: Option<String> = row.get("required_tags")?;
    let required_tags = required_tags_json
        .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
        .unwrap_or_default();
    // 环境能力硬条件（批）：同 required_tags 的宽容解析。
    let required_capabilities_json: Option<String> = row.get("required_capabilities")?;
    let required_capabilities = required_capabilities_json
        .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
        .unwrap_or_default();
    // 来源坐标映射（v21）：JSON TEXT → map（坏 JSON/''/NULL 宽容为空）。
    let origin_meta_json: Option<String> = row.get("origin_meta")?;
    let origin_meta = origin_meta_json
        .filter(|s| !s.trim().is_empty())
        .and_then(|s| serde_json::from_str::<std::collections::BTreeMap<String, String>>(&s).ok())
        .unwrap_or_default();
    Ok(Issue {
        id: row.get("id")?,
        number: row.get("number")?,
        title: row.get("title")?,
        description: row.get("description")?,
        status,
        priority: row.get("priority")?,
        assignee: assignee_type.as_deref().and_then(AssignmentType::from_str),
        assignee_id: row.get("assignee_id")?,
        creator: Actor::new(
            &row.get::<_, String>("creator_type")?,
            &row.get::<_, String>("creator_id")?,
        ),
        parent_issue_id: row.get("parent_issue_id")?,
        project_id: row.get("project_id")?,
        due_date: row.get("due_date")?,
        position: row.get("position")?,
        acceptance_criteria: row.get("acceptance_criteria")?,
        origin: match (origin_type, origin_id) {
            (Some(t), Some(i)) => Some(crate::models::TaskOrigin {
                origin_type: t,
                origin_id: i,
                origin_meta,
            }),
            _ => None,
        },
        required_role: row
            .get::<_, Option<String>>("required_role")?
            .filter(|s| !s.trim().is_empty()),
        required_tags,
        required_profession: row
            .get::<_, Option<String>>("required_profession")?
            .filter(|s| !s.trim().is_empty()),
        required_backend: row
            .get::<_, Option<String>>("required_backend")?
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        required_capabilities,
        requires_evidence: row.get::<_, i64>("requires_evidence")? != 0,
        hidden: row.get::<_, i64>("hidden")? != 0,
        quality: row
            .get::<_, Option<String>>("quality")?
            .unwrap_or_default()
            .trim()
            .to_string(),
        unattended: row.get::<_, Option<i64>>("unattended")?.map(|v| v != 0),
        milestone: row.get::<_, i64>("milestone")? != 0,
        // 执行团队档覆盖（v29 列）：NULL/未知值宽容为 None = 未表态（继承
        // 项目档）；合法值只有 local/cluster（写路径已 loud 校验）。
        execution: row
            .get::<_, Option<String>>("execution")?
            .and_then(|s| ExecutionTier::from_str(&s)),
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn row_to_comment(row: &rusqlite::Row<'_>) -> rusqlite::Result<Comment> {
    Ok(Comment {
        id: row.get("id")?,
        issue_id: row.get("issue_id")?,
        author: Actor::new(
            &row.get::<_, String>("author_type")?,
            &row.get::<_, String>("author_id")?,
        ),
        content: row.get("content")?,
        parent_id: row.get("parent_id")?,
        ctype: CommentType::from_str(&row.get::<_, String>("ctype")?)
            .unwrap_or(CommentType::Comment),
        created_at: row.get("created_at")?,
    })
}

fn row_to_activity(row: &rusqlite::Row<'_>) -> rusqlite::Result<ActivityLog> {
    Ok(ActivityLog {
        id: row.get("id")?,
        issue_id: row.get("issue_id")?,
        actor: Actor::new(
            &row.get::<_, String>("actor_type")?,
            &row.get::<_, String>("actor_id")?,
        ),
        action: row.get("action")?,
        details: row.get("details")?,
        created_at: row.get("created_at")?,
    })
}

fn row_to_touchpoint(row: &rusqlite::Row<'_>) -> rusqlite::Result<Touchpoint> {
    let kind = crate::models::TouchpointKind::parse(&row.get::<_, String>("kind")?)
        .unwrap_or(crate::models::TouchpointKind::Spec);
    let status = TouchpointStatus::parse(&row.get::<_, String>("status")?)
        .unwrap_or(TouchpointStatus::Pending);
    Ok(Touchpoint {
        id: row.get("id")?,
        issue_id: row.get("issue_id")?,
        project_id: row.get("project_id")?,
        kind,
        status,
        deadline_ms: row.get("deadline_ms")?,
        payload: row.get::<_, Option<String>>("payload")?.unwrap_or_default(),
        human_input: row
            .get::<_, Option<String>>("human_input")?
            .unwrap_or_default(),
        veto_rounds: row.get("veto_rounds")?,
        audit: row.get::<_, Option<String>>("audit")?.unwrap_or_default(),
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

/// 存量 status 宽容归一（状态机兼容面）：词表内的值原样放行；词表外
/// （手工改库 / 更早版本的脏数据）回落 `active` 并 WARN 一次——读取不炸，
/// 但异常数据在日志里可见。一次性告警足够：这是脏数据信号，不是逐行噪音。
fn coerce_project_status(raw: String) -> String {
    if crate::models::ProjectStatus::from_str(&raw).is_some() {
        return raw;
    }
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| {
        tracing::warn!(
            "[BoardStore] project.status 存在未知值 {raw:?}（词表 {}），读取时按 active 处理",
            crate::models::ProjectStatus::ALL_STATUS_VALUES.join("/")
        );
    });
    "active".to_string()
}

fn row_to_project(row: &rusqlite::Row<'_>) -> rusqlite::Result<Project> {
    let lead_type: Option<String> = row.get("lead_type")?;
    let lead_id: Option<String> = row.get("lead_id")?;
    let status: String = row.get("status")?;
    let id: i64 = row.get("id")?;
    let pending_raw: String = row
        .get::<_, Option<String>>("pending_merges")?
        .unwrap_or_else(|| "[]".to_string());
    Ok(Project {
        id,
        name: row.get("name")?,
        description: row.get("description")?,
        status: coerce_project_status(status),
        priority: row.get("priority")?,
        lead: lead_type.zip(lead_id).map(|(k, i)| Actor::new(&k, &i)),
        icon: row.get("icon")?,
        acceptance_criteria: row.get("acceptance_criteria")?,
        directory: row.get("directory")?,
        conflict_frozen: row.get::<_, Option<i64>>("conflict_frozen")?.unwrap_or(0) != 0,
        // 只读投影：损坏按空队列展示（库内数据不动），WARN 留痕防静默。
        pending_merges: serde_json::from_str(&pending_raw).unwrap_or_else(|e| {
            tracing::warn!(
                "[board] project #{id} pending_merges 解析失败（按空队列展示，库内数据保留）: {e}"
            );
            Default::default()
        }),
        unattended: row.get::<_, Option<i64>>("unattended")?.map(|v| v != 0),
        // 执行团队档（v29 列）：NULL/''/未知值宽容落默认本地档（读不炸，
        // 写路径 loud 校验保证库里只会有合法值；脏数据是手工改库信号）。
        execution: row
            .get::<_, Option<String>>("execution")?
            .and_then(|s| ExecutionTier::from_str(&s))
            .unwrap_or(ExecutionTier::Local),
        // 项目类型（v30 列）：NULL/未知值宽容落默认「项目开发」（写路径
        // loud 校验；创建后不可变，库中该值只会来自 create_project）。
        project_type: {
            let s: Option<String> = row.get("project_type")?;
            match s {
                Some(s) if valid_project_type(&s) => s,
                _ => PROJECT_TYPE_PROJECT_DEV.to_string(),
            }
        },
        phase: row.get::<_, Option<String>>("phase")?.unwrap_or_default(),
        created_at: row.get("created_at")?,
    })
}

#[cfg(test)]
mod cov_tests;
#[cfg(test)]
mod tests;

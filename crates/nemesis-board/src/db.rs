//! SQLite schema init + migration（镜像 `nemesis-data/src/db.rs` 的
//! WAL + `user_version` 模式；board.db 自包含，v1 = MVP ★ 表全量）。

use rusqlite::Connection;
use std::path::Path;

const SCHEMA_VERSION: i32 = 34;

const SCHEMA_V1: &str = r#"
CREATE TABLE IF NOT EXISTS board_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS issue (
    id                  INTEGER PRIMARY KEY AUTOINCREMENT,
    number              TEXT    NOT NULL UNIQUE,
    title               TEXT    NOT NULL,
    description         TEXT    NOT NULL DEFAULT '',
    status              TEXT    NOT NULL DEFAULT 'backlog',
    priority            INTEGER NOT NULL DEFAULT 1,
    assignee_type       TEXT,
    assignee_id         TEXT,
    creator_type        TEXT    NOT NULL DEFAULT 'admin',
    creator_id          TEXT    NOT NULL DEFAULT 'admin',
    parent_issue_id     INTEGER,
    project_id          INTEGER,
    due_date            INTEGER,
    position            INTEGER NOT NULL DEFAULT 0,
    acceptance_criteria TEXT,
    origin_type         TEXT,
    origin_id           TEXT,
    created_at          INTEGER NOT NULL,
    updated_at          INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_issue_status ON issue(status);
CREATE INDEX IF NOT EXISTS idx_issue_assignee ON issue(assignee_type, assignee_id);
CREATE INDEX IF NOT EXISTS idx_issue_project ON issue(project_id);

CREATE TABLE IF NOT EXISTS comment (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    issue_id    INTEGER NOT NULL REFERENCES issue(id),
    author_type TEXT    NOT NULL,
    author_id   TEXT    NOT NULL,
    content     TEXT    NOT NULL,
    parent_id   INTEGER,
    ctype       TEXT    NOT NULL DEFAULT 'comment',
    created_at  INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_comment_issue ON comment(issue_id);

CREATE TABLE IF NOT EXISTS activity_log (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    issue_id   INTEGER NOT NULL REFERENCES issue(id),
    actor_type TEXT    NOT NULL,
    actor_id   TEXT    NOT NULL,
    action     TEXT    NOT NULL,
    details    TEXT,
    created_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_activity_issue ON activity_log(issue_id);

CREATE TABLE IF NOT EXISTS issue_subscriber (
    issue_id        INTEGER NOT NULL REFERENCES issue(id),
    subscriber_type TEXT    NOT NULL,
    subscriber_id   TEXT    NOT NULL,
    reason          TEXT    NOT NULL DEFAULT '',
    PRIMARY KEY (issue_id, subscriber_type, subscriber_id)
);

CREATE TABLE IF NOT EXISTS project (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    name        TEXT    NOT NULL UNIQUE,
    description TEXT    NOT NULL DEFAULT '',
    status      TEXT    NOT NULL DEFAULT 'active',
    priority    INTEGER NOT NULL DEFAULT 1,
    lead_type   TEXT,
    lead_id     TEXT,
    icon        TEXT    NOT NULL DEFAULT '',
    created_at  INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS attachment (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    issue_id     INTEGER NOT NULL REFERENCES issue(id),
    filename     TEXT    NOT NULL,
    storage_path TEXT    NOT NULL,
    size         INTEGER NOT NULL DEFAULT 0,
    created_at   INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_attachment_issue ON attachment(issue_id);
"#;

/// v2（派发链路）：issue → peer_chat task 绑定表。task_id 主键
/// （peer_chat_callback 写回路由键）；state ∈ dispatched/done/failed。
const SCHEMA_V2: &str = r#"
CREATE TABLE IF NOT EXISTS issue_dispatch (
    task_id       TEXT PRIMARY KEY,
    issue_id      INTEGER NOT NULL REFERENCES issue(id),
    worker_id     TEXT    NOT NULL,
    state         TEXT    NOT NULL DEFAULT 'dispatched',
    dispatched_at INTEGER NOT NULL,
    completed_at  INTEGER
);

CREATE INDEX IF NOT EXISTS idx_dispatch_issue ON issue_dispatch(issue_id);
"#;

/// v3（收件箱）：站内通知表。收件人是多态 Actor（recipient_type +
/// recipient_id）；只做 store + dashboard 收件箱（inbox.list 按 admin 收，
/// MVP 单管理员语义），经 21 通道的站外投递留 。
const SCHEMA_V3: &str = r#"
CREATE TABLE IF NOT EXISTS notification (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    recipient_type TEXT    NOT NULL,
    recipient_id   TEXT    NOT NULL,
    kind           TEXT    NOT NULL,
    title          TEXT    NOT NULL,
    content        TEXT    NOT NULL DEFAULT '',
    issue_id       INTEGER,
    read           INTEGER NOT NULL DEFAULT 0,
    created_at     INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_notification_recipient
    ON notification(recipient_type, recipient_id, read);
"#;

/// v4（autopilot）：定时自动化规则表。run 历史不单独建表——触发的
/// issue 带 origin=autopilot/{id}，按 origin 反查。cron_job_id 回存 live
/// CronService 对应 job id（`board-ap:{id}` 名字约定）。
const SCHEMA_V4: &str = r#"
CREATE TABLE IF NOT EXISTS autopilot (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    name        TEXT    NOT NULL,
    cron        TEXT    NOT NULL,
    title       TEXT    NOT NULL,
    description TEXT    NOT NULL DEFAULT '',
    priority    INTEGER NOT NULL DEFAULT 1,
    project_id  INTEGER,
    target      TEXT    NOT NULL DEFAULT '',
    enabled     INTEGER NOT NULL DEFAULT 1,
    cron_job_id TEXT,
    last_run_at INTEGER,
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
);
"#;

/// v5（Swarm 任务拆解）：issue 加 planner 派发需求两列（角色/标签，
/// JSON 数组落 TEXT）+ 批内依赖表（补派触发器双向查询：dependents_of /
/// dependencies_of 都走索引，不用 JSON LIKE）。ALTER 只在 user_version
/// 升 5 时执行一次，新旧库统一路径。
const SCHEMA_V5: &str = r#"
ALTER TABLE issue ADD COLUMN required_role TEXT;
ALTER TABLE issue ADD COLUMN required_tags TEXT;

CREATE TABLE IF NOT EXISTS issue_dependency (
    issue_id   INTEGER NOT NULL REFERENCES issue(id),
    depends_on INTEGER NOT NULL REFERENCES issue(id),
    PRIMARY KEY (issue_id, depends_on)
);

CREATE INDEX IF NOT EXISTS idx_issue_dependency_dep ON issue_dependency(depends_on);
"#;

/// v6（Swarm 本地保存）：讨论频道三表 + 任务资产索引。全部
/// CREATE TABLE IF NOT EXISTS（幂等，旧库 ALTER-free）。设计：
/// `swarm-impl-plan` 。
///  - `channel_member.last_seen_message_id` 是未读游标：补拉与前端翻页
///    共用同一 after_id 语义。
///  - `channel_message.mtype`：text / system（信封落地后扩展）。
///  - `asset` 只存索引（ref/sha256/size/path），实体落
///    `workspace/board/assets/<ref>`；不设 TTL，随 issue 删除
///    级联清理（清扫只管 channel_message）。
const SCHEMA_V6: &str = r#"
CREATE TABLE IF NOT EXISTS channel (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    name       TEXT    NOT NULL UNIQUE,
    topic      TEXT    NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS channel_member (
    channel_id           INTEGER NOT NULL REFERENCES channel(id),
    member_type          TEXT    NOT NULL,
    member_id            TEXT    NOT NULL,
    last_seen_message_id INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (channel_id, member_type, member_id)
);

CREATE INDEX IF NOT EXISTS idx_channel_member_member
    ON channel_member(member_type, member_id);

CREATE TABLE IF NOT EXISTS channel_message (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    channel_id  INTEGER NOT NULL REFERENCES channel(id),
    sender_type TEXT    NOT NULL,
    sender_id   TEXT    NOT NULL,
    content     TEXT    NOT NULL,
    parent_id   INTEGER,
    mtype       TEXT    NOT NULL DEFAULT 'text',
    created_at  INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_channel_message_channel
    ON channel_message(channel_id, id);

CREATE TABLE IF NOT EXISTS asset (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    ref          TEXT    NOT NULL UNIQUE,
    origin_issue INTEGER,
    sha256       TEXT    NOT NULL,
    size         INTEGER NOT NULL DEFAULT 0,
    path         TEXT    NOT NULL,
    created_at   INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_asset_origin ON asset(origin_issue);
"#;

/// v7（swarm）：上行幂等去重表 + 统一 seq 台账。
///
/// - `msg_dedup`：`board.comment.post` 幂等双保险的落库层——
///   `(origin_node, client_msg_id)` 唯一；`first_response` 缓存首响
///   JSON，重发原样返回，不重复落库。
/// - `seq_ledger`：master 单调序号台账（wake.post 下发 + board.sync
///   补拉的游标）。issue 评论与频道消息混排，seq 由本表 AUTOINCREMENT
///   统一发号；`thread_kind + message_id` 指回原行取内容。
const SCHEMA_V7: &str = r#"
CREATE TABLE IF NOT EXISTS msg_dedup (
    origin_node    TEXT    NOT NULL,
    client_msg_id  TEXT    NOT NULL,
    first_response TEXT    NOT NULL,
    created_at     INTEGER NOT NULL,
    PRIMARY KEY (origin_node, client_msg_id)
);

CREATE TABLE IF NOT EXISTS seq_ledger (
    seq         INTEGER PRIMARY KEY AUTOINCREMENT,
    thread_kind TEXT    NOT NULL,
    thread_id   INTEGER NOT NULL,
    message_id  INTEGER NOT NULL,
    sender_id   TEXT    NOT NULL,
    created_at  INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_seq_ledger_thread
    ON seq_ledger(thread_kind, thread_id);
"#;

/// v8（swarm.5）：团队经验层——`team_memory` 表。验收 agent 蒸馏
/// 的结构化经验条目（唯一写闸），派发/planner 注入的检索源。`scope` 是
/// 检索键（模块/技术栈标签）；`deprecated` 走软删（旧经验与实际冲突时
/// 标记不覆盖）。
const SCHEMA_V8: &str = r#"
CREATE TABLE IF NOT EXISTS team_memory (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    category   TEXT    NOT NULL,
    scope      TEXT    NOT NULL,
    content    TEXT    NOT NULL,
    source     TEXT    NOT NULL,
    author     TEXT    NOT NULL,
    use_count  INTEGER NOT NULL DEFAULT 0,
    deprecated INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_team_memory_scope
    ON team_memory(scope);
"#;

/// v9（全自动流转）：autopilot 加 auto_plan 列（触发建单后自动
/// planner 拆解）。ALTER 只在 user_version 升 9 时执行一次；DEFAULT 0
/// 让存量规则行为不变（不自动拆解）。
const SCHEMA_V9: &str = r#"
ALTER TABLE autopilot ADD COLUMN auto_plan INTEGER NOT NULL DEFAULT 0;
"#;

/// v10（全自动流转 / 修复）：project 加 acceptance_criteria 列。此前
/// project.create 的 AC 只在 auto_start=true 时透传给自动拆解父单——项目
/// 自身无处可存，收口验收聚合父单 AC 时项目级标准被静默丢弃（前端表单
/// 占位文案承诺「完成判定会参考」，属承诺与行为不符）。DEFAULT '' 让存量
/// 项目行为不变（空 = 不参与验收聚合）。
const SCHEMA_V10: &str = r#"
ALTER TABLE project ADD COLUMN acceptance_criteria TEXT NOT NULL DEFAULT '';
"#;

/// v11（看板项目档案 goal 取消单清理出口）：issue 加 hidden 列。
/// hidden = 取消单「永久收起」标记（列表页「清理」批量打标；任何前端
/// 表面都不再出现，即使「显示已取消」开关打开）——board.db 仍保留行，
/// 审计链完整（不做物理删除，与 goal §一 Out 硬删除边界一致）。
/// DEFAULT 0 让存量单行为不变。
const SCHEMA_V11: &str = r#"
ALTER TABLE issue ADD COLUMN hidden INTEGER NOT NULL DEFAULT 0;
"#;

/// v12（看板项目档案 goal）：project 加 directory 列。项目档案目录
/// 绝对路径（字符串原样存，比较时走 nemesis-path 的 canonicalize_for_compare）。
/// 绑定不可变：只在 create_project 时写入，此后任何 patch 都不改它（改名
/// 不改目录）。NULL = 存量项目/未绑定目录——不参与档案管线（不回填，
/// goal §一 Out）。DEFAULT NULL 让存量项目行为不变。
const SCHEMA_V12: &str = r#"
ALTER TABLE project ADD COLUMN directory TEXT;
"#;

/// v13（看板项目档案 goal 变更集归属）：task_id → 派发时 master 下发
/// 的基线 commit hex。worker 回传变更集按 `base_commit` 对照本表裁决归属
/// （≠ 活跃 dispatch 轮次的基线 = superseded 丢弃 + 审计）。基线在
/// dispatch_issue_core 基线推送成功后写入；无基线行 = 该派发未参与档案
/// 管线（存量项目/基线推送失败），到达的变更集一律不合入。
const SCHEMA_V13: &str = r#"
CREATE TABLE IF NOT EXISTS dispatch_baseline (
    task_id        TEXT PRIMARY KEY,
    baseline_commit TEXT   NOT NULL,
    created_at     INTEGER NOT NULL
);
"#;

/// v14（看板项目档案 goal 冲突漏斗）：project 加冲突冻结标志 +
/// 待补合并队列。`conflict_frozen` = 项目域冻结（真冲突 human 档停车；冻结
/// 只限本项目，派发闸在 dispatch_issue_core，不动 ProjectStatus 状态机）。
/// `pending_merges` = 冻结期在途交付的未合入变更集队列（JSON 数组，按完成
/// 顺序 append；解冻 resume 时串行补合并）。DEFAULT 让存量项目行为不变。
const SCHEMA_V14: &str = r#"
ALTER TABLE project ADD COLUMN conflict_frozen INTEGER NOT NULL DEFAULT 0;
ALTER TABLE project ADD COLUMN pending_merges TEXT NOT NULL DEFAULT '[]';
"#;

/// v15（UAT F-：autopilot 验收标准）：定时规则加 `acceptance_criteria`
/// 列，触发建单时透传给 issue——此前 autopilot 建的单永远无验收标准，评审
/// 必然「验收标准（未提供）」转人工，全自动定时任务链在评审段必断。DEFAULT ''
/// 让存量规则行为不变（空 = 不填，评审保守转人工语义不变）。
const SCHEMA_V15: &str = r#"
ALTER TABLE autopilot ADD COLUMN acceptance_criteria TEXT NOT NULL DEFAULT '';
"#;

/// v16（重派决策量化）：worker × 任务类型指纹记账两表。
/// - `worker_fingerprint`：(worker, task_type) → 成功/总数计数（评审定案
///   upsert 累加；三档 prefer/avoid/neutral 判定的数据源）。
/// - `fingerprint_counted`：记账幂等台账（task_id 主键——同一派发轮的
///   评审重放 / estop 复评不重复计数）。
///
/// 记账与 `board.fingerprint_weighting` 开关解耦（开关只闸决策消费，
/// 灰度期照常攒数据，开闸即有历史可用）。
const SCHEMA_V16: &str = r#"
CREATE TABLE IF NOT EXISTS worker_fingerprint (
    worker     TEXT    NOT NULL,
    task_type  TEXT    NOT NULL,
    success    INTEGER NOT NULL DEFAULT 0,
    total      INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (worker, task_type)
);

CREATE TABLE IF NOT EXISTS fingerprint_counted (
    task_id    TEXT PRIMARY KEY,
    worker     TEXT NOT NULL,
    outcome    TEXT NOT NULL,
    counted_at INTEGER NOT NULL
);
"#;

/// v17（集群专业职能框架）：issue 加派发需求职能列（slug TEXT，NULL =
/// 不限职能）。沿 v5 派发需求两列的 ALTER 既有模式。
const SCHEMA_V17: &str = r#"
ALTER TABLE issue ADD COLUMN required_profession TEXT;
"#;

/// v18（16）：issue 加环境能力硬条件列（JSON 数组
/// TEXT，NULL/空数组 = 无能力需求）。沿 v17 的 ALTER 既有模式；JSON
/// 形态与 required_tags 同款（store 层空数组写 NULL、读取宽容解析）。
const SCHEMA_V18: &str = r#"
ALTER TABLE issue ADD COLUMN required_capabilities TEXT;
"#;

/// v19（交付证据契约）：issue 加交付证据要求列
/// （INTEGER 0/1，0 = 不要求）。沿 v17/v18 的 ALTER 既有模式；建单时
/// store 层按 `has_file_anchor` 谓词自动置位（无人工 patch 面），评审
/// 门据此在 PASS 前强制校验交付记录在场。
const SCHEMA_V19: &str = r#"
ALTER TABLE issue ADD COLUMN requires_evidence INTEGER NOT NULL DEFAULT 0;
"#;

/// v20（backend 派发闸）：issue 加派发需求运行时后端列
/// （TEXT，值域 `process`|`vm`，NULL/空 = 无需求不过闸）。沿 v17 单值
/// ALTER 既有模式；matcher 硬条件按精确匹配 + fail-closed（节点未宣告
/// = 排除），与 capabilities 硬条件 5 同款、刻意不同于 tier 闸 fail-open。
const SCHEMA_V20: &str = r#"
ALTER TABLE issue ADD COLUMN required_backend TEXT;
"#;

/// v21（外循环域剥离批 C-1）：issue 加 origin_meta 列（TEXT，
/// JSON object 字符串；`''` = 空 map）。来源坐标映射（owner/repo/number 等）
/// 在建单时由来源方写入，board 只存取不解释；v1 旧单空 map → 消费方（flow
/// 模板 on_transition 回写）按模板 parse 表达式兜底。
const SCHEMA_V21: &str = r#"
ALTER TABLE issue ADD COLUMN origin_meta TEXT NOT NULL DEFAULT '';
"#;

/// v22（三期定时任务父子上下文语义）：autopilot 加可选
/// 父会话绑定列（TEXT，空串 = 未绑定 = 现行行为零变化）。绑定的规则触发
/// 时先验父会话存活（jsonl 在档且非空）：存活 = 建单继承父会话近段上下文
/// （description 注入，plan/派发/评审三条既有链路自动看到）+ 单据可溯源
/// 父会话；消失（清空截空/删除移走）= 规则自动暂停 + 留痕评论，不孤儿
/// 运行。沿 v15 的 NOT NULL DEFAULT '' 单值 ALTER 模式（存量规则零迁移）。
/// v22 顺延（v21 已被 origin_meta 占用，合并重排）。
const SCHEMA_V22: &str = r#"
ALTER TABLE autopilot ADD COLUMN session_key TEXT NOT NULL DEFAULT '';
"#;

/// v23（a ④ 派发代际号）：issue_dispatch 加 `generation`
/// 列（INTEGER，首派 0、第 N 次重派 N-1——插入时按该 issue 已有派发行数
/// COUNT 计算，重派列值随派发下行、worker 写回原样回声）。写回闸用途：
/// 旧代派发的迟到回调与新一代派发冲突时诚实拒绝（防终态覆盖污染），是
/// 监察重估超时重派的前置闸。DEFAULT 0 让存量行天然视为首派（旧行为兼容）。
const SCHEMA_V23: &str = r#"
ALTER TABLE issue_dispatch ADD COLUMN generation INTEGER NOT NULL DEFAULT 0;
"#;

/// v24（自检取证路由持久层）：selfcheck 在途路由表。
/// selfcheck 派发刻意不写 issue_dispatch（那是正式派发的写回路由键，写了
/// 会被 Route 0 当交付写回推进状态）——但纯内存注册表在 gateway 重启后
/// 清零，worker 取证回调 miss 后 master 仍回 Ok("received")，worker 侧
/// `send_callback_or_persist` 见送达成功即销毁唯一持久副本，取证证据从此
/// 不存在于任何介质，单据永久卡死 in_review。本表 = 路由键持久化 +
/// 二段验收状态机（status/response 为 NULL = 回调未到；非空 = 已路由待
/// 二段完成，完成删行）。`worker_id` 供式 query_task_result 恢复轮询。
const SCHEMA_V24: &str = r#"
CREATE TABLE IF NOT EXISTS selfcheck_pending (
    task_id    TEXT PRIMARY KEY,
    issue_id   INTEGER NOT NULL REFERENCES issue(id),
    worker_id  TEXT NOT NULL DEFAULT '',
    status     TEXT,
    response   TEXT,
    created_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_selfcheck_pending_issue ON selfcheck_pending(issue_id);
"#;

/// v25（触发模式 / B33-B34 授权快照升级）：autopilot.mode 列
/// （live|shadow；serde default live 与本 DEFAULT 同步——存量规则行为
/// 零变化）。shadow = record-only 起步坡道（建单+意图评论+本地留痕，
/// 不派发不拆解）；promote = update mode 回 live。
const SCHEMA_V25: &str = r#"
ALTER TABLE autopilot ADD COLUMN mode TEXT NOT NULL DEFAULT 'live';
"#;

/// v26（触点体系 P3b 机器行为闸）：`playtest_pending` 表与
/// `selfcheck_pending` 同形态（同缺陷谱系根修）——试玩取证派发不写
/// issue_dispatch（Route 0 会当交付写回），路由键以本表持久化；worker
/// 回调烧入 status/response 后由机器行为闸定案臂消费，完成删行。
/// `worker_id` 供 query_task_result 恢复轮询。gateway 重启后内存注册表
/// 清零 = 两臂 sweep 兜底（同 selfcheck）。
const SCHEMA_V28: &str = r#"
CREATE TABLE IF NOT EXISTS playtest_pending (
    task_id    TEXT PRIMARY KEY,
    issue_id   INTEGER NOT NULL REFERENCES issue(id),
    worker_id  TEXT NOT NULL DEFAULT '',
    status     TEXT,
    response   TEXT,
    created_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_playtest_pending_issue ON playtest_pending(issue_id);
"#;

/// v27（看板人工触点体系）：`board_touchpoints` 表存触点语义字段
/// （deadline / 机器默认动作载荷 / veto 计数 / human_input / audit[]）；
/// 触点单本体是普通 issue（状态机/评论/任务树全现成），本表不重复存。
/// - `issue.quality`：质量档（''=标准 / `experience`=体验型——体验型才挂
///   规格确认 + 原型里程碑两触点）。
/// - `issue.unattended`：任务级无人值守覆盖（NULL=继承项目；0/1=显式覆盖
///   ——沿用 conflict_frozen 的 Option 形态：None 是「未表态」，不是 false）。
/// - `project.unattended`：项目级默认（NULL=按 config board.attendance.mode）。
///   就地翻转「别再问我」→ 项目置 1（系统管理，ProjectPatch 不含）。
///
/// `deadline_ms` 是**绝对时刻**（epoch ms）：estop 冻结 sweep 期间停机不白
/// 等（release 后按真实墙钟判定，已过线立即按默认动作收口）。
const SCHEMA_V26: &str = r#"
CREATE TABLE IF NOT EXISTS board_touchpoints (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    issue_id    INTEGER NOT NULL REFERENCES issue(id),
    project_id  INTEGER,
    kind        TEXT NOT NULL,
    status      TEXT NOT NULL DEFAULT 'pending',
    deadline_ms INTEGER NOT NULL,
    payload     TEXT NOT NULL DEFAULT '',
    human_input TEXT NOT NULL DEFAULT '',
    veto_rounds INTEGER NOT NULL DEFAULT 0,
    audit       TEXT NOT NULL DEFAULT '[]',
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_touchpoint_issue ON board_touchpoints(issue_id);
CREATE INDEX IF NOT EXISTS idx_touchpoint_status ON board_touchpoints(status);

ALTER TABLE issue ADD COLUMN quality TEXT NOT NULL DEFAULT '';
ALTER TABLE issue ADD COLUMN unattended INTEGER;
ALTER TABLE project ADD COLUMN unattended INTEGER;
"#;

/// v27（触点体系 P3）：`issue.milestone` 原型里程碑单标记。planner 拆解
/// 体验型任务时把首个可运行构建的子单标 1——其评审链（AutoAccept /
/// SuggestManual 两臂）先过机器行为闸再挂原型触点卡，不复用 Done 直通。
/// 父单非 experience 档时 confirm_plan 落库前归一清零（无消费方）。
const SCHEMA_V27: &str = r#"
ALTER TABLE issue ADD COLUMN milestone INTEGER NOT NULL DEFAULT 0;
"#;

/// v29（看板执行团队双档）：执行团队档列——`project.execution`（项目档，
/// NOT NULL DEFAULT 'local'，存量项目 ALTER 落默认本地档）+ `issue.execution`
/// （单据覆盖，NULL = 未表态 → 动态继承项目档）。只有 local/cluster 两档，
/// 默认本地是拍板语义（存量集群部署行为翻转已在计划 §六 声明）；planner
/// 拆解/autopilot/依赖波建的子单不落显式值 = 继承零拷贝。读取宽容（未知值
/// 按默认），写路径 loud 校验（models::ExecutionTier::from_str）。
const SCHEMA_V29: &str = r#"
ALTER TABLE project ADD COLUMN execution TEXT NOT NULL DEFAULT 'local';
ALTER TABLE issue ADD COLUMN execution TEXT;
"#;

/// v30（项目类型）：`project.project_type` 列（NOT NULL DEFAULT
/// 'project-dev'，存量项目 ALTER 落默认「项目开发」）。项目身份属性，
/// **创建后不可变**——只有 create_project 一个写入入口（ProjectPatch /
/// update_project / setter 刻意不含）；值域单一真相源
/// models::PROJECT_TYPES（写路径 loud 校验，读路径宽容未知值落默认）。
/// 现阶段编排流程无分支（现有全流程即「项目开发」流程）；未来类型
/// 手写编排差异。
const SCHEMA_V30: &str = r#"
ALTER TABLE project ADD COLUMN project_type TEXT NOT NULL DEFAULT 'project-dev';
"#;

/// v31（评论去 IPC 化，统一异常处置工作流批 4）：`issue_dispatch` 加
/// 评审产出结构化三列——`fail_class`（worker 失败分类，写回漏斗落）
/// / `gap_kind`（评审缺口类，评审漏斗落）/ `gaps_json`（跨轮缺口清单
/// JSON，评审漏斗落）。此前 fail_class 与缺口清单都只经评论文本标记行
/// 中转（`fail_class: <class>` 行 / 【评审差距】标记段），消费端逐行
/// parse——评论是人的可读面不是机器 IPC 面；列化后机器消费走列，
/// 评论降级为人读镜像。全部 NULL-able（旧行 = 无产出，消费端回落
/// 评论解析——存量单据中途升级零迁移）。
const SCHEMA_V31: &str = r#"
ALTER TABLE issue_dispatch ADD COLUMN fail_class TEXT;
ALTER TABLE issue_dispatch ADD COLUMN gap_kind TEXT;
ALTER TABLE issue_dispatch ADD COLUMN gaps_json TEXT;
"#;

/// v32（评论去 IPC 化，统一异常处置工作流批 4）：`challenge_gate` 表——
/// 挑战入口关闭记录（行在场 = 入口关闭中；`issue_id` 主键 = 每单至多
/// 一条；`intent_hash` = 关闭时点的源单 intent 指纹锚，现算指纹 ≠ 锚 =
/// 单据被改过 → 清行重开）。此前 gate 住 `<workspace>/board/
/// challenge_chains.json` 的 `gates` 段，dispatch prompt 组装侧（无
/// workspace 根）靠解析「⛔ 挑战入口关闭」评论首行 `chains=N | intent=
/// HASH` 投影——评论首行成了机器契约。入表后机器消费面三处（bot 受理
/// 闸 / dispatch 廉价确认段 / 人工重派意图检查）全部走表，评论降级为
/// 人读通知；存量 JSON `gates` 段由 gateway 启动一次性迁入
/// （`challenge_chain::migrate_legacy_gates`）。
const SCHEMA_V32: &str = r#"
CREATE TABLE IF NOT EXISTS challenge_gate (
    issue_id    INTEGER PRIMARY KEY REFERENCES issue(id),
    intent_hash TEXT NOT NULL,
    chains      INTEGER NOT NULL,
    closed_at   INTEGER NOT NULL
);
"#;

/// v33（评论去 IPC 化，统一异常处置工作流批 4）：接力轮次与挑战诱导两
/// 张结构化记录表——此前两者的机器事实都只以系统评论文本中转。
///
/// `relay_round`：接力确认轮次生命周期（同因 UNSURE 达闸后的换人验证闭
/// 环）。一行 = 一轮接力：`open`（接力派发成功）→ `confirmed`（后继/
/// 自继续交付验收通过，本单收货）| `rejected`（接力 worker 判上游方向性
/// 错误，退回原 worker）。此前靠三条系统评论的 marker 行
/// （`relay: dispatch` / `relay: reject` / `relay: confirmed`）当生命周期
/// 锚点：闭合判定/reject 消耗/自继续连续计数/上游回查全部扫评论流——
/// 评论落了账本没落（或反之）即状态错配，且 marker 行成了机器契约。
/// 入表后四个判定全部读表；`anchor_comment_id` = 开轮时落的人读通知评论
/// id（人工介入判据的时序锚：其后出现 admin 评论 = 计数作废），
/// **不设外键**（评论是镜像面，行存续不绑定镜像存续）。
///
/// `challenge_nudge`：挑战诱导段（每单至多一条，`issue_id` 主键，写 =
/// 覆盖为最新）。四个落板点（普通诱导 / 证据拒因弹回 / 格式弹回 / 最后
/// 通牒）的评论正文都以「⚡ 挑战诱导（失败第」开头，dispatch 组装靠
/// `starts_with(marker)` 找最新一条当注入载荷、评审靠 `contains(marker)`
/// 当「已诱导过」闩——诱导评论的前缀文本同时是闩和载荷载体。入表后闩 =
/// 行在场、载荷 = 行 `content`；评论降级为人读镜像。
const SCHEMA_V33: &str = r#"
CREATE TABLE IF NOT EXISTS relay_round (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    issue_id          INTEGER NOT NULL REFERENCES issue(id),
    form              TEXT NOT NULL,
    upstream          TEXT NOT NULL,
    target            TEXT NOT NULL,
    self_round        INTEGER NOT NULL DEFAULT 0,
    state             TEXT NOT NULL,
    anchor_comment_id INTEGER NOT NULL,
    created_at        INTEGER NOT NULL,
    closed_at         INTEGER
);
CREATE INDEX IF NOT EXISTS idx_relay_round_issue ON relay_round (issue_id, id);

CREATE TABLE IF NOT EXISTS challenge_nudge (
    issue_id   INTEGER PRIMARY KEY REFERENCES issue(id),
    content    TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
"#;

/// v34（看板 requirement-dev 批2）：项目编排阶段列 `project.phase`。
/// 与通用 `project.status` 解耦（不污染五态外部合同）：流程内部子阶段
/// （drafting / pending_confirm / planning / implementing / packaging /
/// integrating / delivering / completed）全部落此列，重启 `recover` 凭此
/// 续走；`project-dev` 及存量行缺省空串 `""`（不适用），零语义漂移。
const SCHEMA_V34: &str = r#"
ALTER TABLE project ADD COLUMN phase TEXT NOT NULL DEFAULT '';
"#;

/// migrate_step + 成功日志 `[BoardStore] {note}`，门面按序跳过已应用步）。
const fn mig(
    version: i32,
    sql: &'static str,
    log_note: &'static str,
) -> nemesis_utils::sqlite_preflight::Migration {
    nemesis_utils::sqlite_preflight::Migration {
        version,
        sql,
        log_note,
    }
}

static BOARD_MIGRATIONS: &[nemesis_utils::sqlite_preflight::Migration] = &[
    mig(1, SCHEMA_V1, "Database initialized (v1)"),
    mig(2, SCHEMA_V2, "Database migrated to v2 (issue_dispatch)"),
    mig(3, SCHEMA_V3, "Database migrated to v3 (notification)"),
    mig(4, SCHEMA_V4, "Database migrated to v4 (autopilot)"),
    mig(
        5,
        SCHEMA_V5,
        "Database migrated to v5 (planner: issue 派发需求列 + issue_dependency)",
    ),
    mig(
        6,
        SCHEMA_V6,
        "Database migrated to v6 (swarm M2: channel 三表 + asset)",
    ),
    mig(
        7,
        SCHEMA_V7,
        "Database migrated to v7 (swarm M3: msg_dedup + seq_ledger)",
    ),
    mig(
        8,
        SCHEMA_V8,
        "Database migrated to v8 (swarm M4.5: team_memory)",
    ),
    mig(
        9,
        SCHEMA_V9,
        "Database migrated to v9 (auto-flow D2: autopilot.auto_plan)",
    ),
    mig(
        10,
        SCHEMA_V10,
        "Database migrated to v10 (auto-flow F3: project.acceptance_criteria)",
    ),
    mig(
        11,
        SCHEMA_V11,
        "Database migrated to v11 (P1/A2b: issue.hidden 取消单清理)",
    ),
    mig(
        12,
        SCHEMA_V12,
        "Database migrated to v12 (P2/B1: project.directory 项目档案目录)",
    ),
    mig(
        13,
        SCHEMA_V13,
        "Database migrated to v13 (P4/E8: dispatch_baseline 变更集归属)",
    ),
    mig(
        14,
        SCHEMA_V14,
        "Database migrated to v14 (P5/F2+F3: project.conflict_frozen + pending_merges)",
    ),
    mig(
        15,
        SCHEMA_V15,
        "Database migrated to v15 (UAT U5 F-U5-1: autopilot.acceptance_criteria)",
    ),
    mig(
        16,
        SCHEMA_V16,
        "Database migrated to v16 (P34: worker_fingerprint + fingerprint_counted)",
    ),
    mig(
        17,
        SCHEMA_V17,
        "Database migrated to v17 (profession framework M2: issue.required_profession)",
    ),
    mig(
        18,
        SCHEMA_V18,
        "Database migrated to v18 (NB-122 batch: issue.required_capabilities)",
    ),
    mig(
        19,
        SCHEMA_V19,
        "Database migrated to v19 (G4 delivery evidence: issue.requires_evidence)",
    ),
    mig(
        20,
        SCHEMA_V20,
        "Database migrated to v20 (P6-R1 backend dispatch gate: issue.required_backend)",
    ),
    mig(
        21,
        SCHEMA_V21,
        "Database migrated to v21 (task origin_meta coordinates: issue.origin_meta)",
    ),
    mig(
        22,
        SCHEMA_V22,
        "Database migrated to v22 (L23 parent-session binding: autopilot.session_key)",
    ),
    mig(
        23,
        SCHEMA_V23,
        "Database migrated to v23 (AOR batch-2a: issue_dispatch.generation 代际号)",
    ),
    mig(
        24,
        SCHEMA_V24,
        "Database migrated to v24 (BUG-20261105-012: selfcheck_pending 取证路由持久层)",
    ),
    mig(
        25,
        SCHEMA_V25,
        "Database migrated to v25 (autopilot.mode 触发模式: live|shadow)",
    ),
    mig(
        26,
        SCHEMA_V26,
        "Database migrated to v26 (human touchpoints: board_touchpoints + issue.quality/unattended + project.unattended)",
    ),
    mig(
        27,
        SCHEMA_V27,
        "Database migrated to v27 (human touchpoints P3: issue.milestone 里程碑单)",
    ),
    mig(
        28,
        SCHEMA_V28,
        "Database migrated to v28 (human touchpoints P3b: playtest_pending 机器行为闸路由层)",
    ),
    mig(
        29,
        SCHEMA_V29,
        "Database migrated to v29 (execution team tier: project.execution + issue.execution)",
    ),
    mig(
        30,
        SCHEMA_V30,
        "Database migrated to v30 (project type: project.project_type, immutable after create)",
    ),
    mig(
        31,
        SCHEMA_V31,
        "Database migrated to v31 (dispatch review outcome columns: fail_class/gap_kind/gaps_json)",
    ),
    mig(
        32,
        SCHEMA_V32,
        "Database migrated to v32 (challenge gate table: challenge_gate)",
    ),
    mig(
        33,
        SCHEMA_V33,
        "Database migrated to v33 (relay round + challenge nudge tables: relay_round, challenge_nudge)",
    ),
    mig(
        34,
        SCHEMA_V34,
        "Database migrated to v34 (requirement-dev: project.phase)",
    ),
];

/// 单一装配点描述（`nemesis_utils::sqlite_preflight::open_sqlite_store`
/// 门面；busy_timeout 让 CLI 与 gateway 并开同库时写写冲突退避重试而不是
/// 立刻报 SQLITE_BUSY——board.db 支持多进程读）。
static BOARD_STORE: nemesis_utils::sqlite_preflight::StoreSpec =
    nemesis_utils::sqlite_preflight::StoreSpec {
        label: "[BoardStore]",
        db_noun: "board database",
        migrate_label: "Board schema",
        schema_version: SCHEMA_VERSION,
        migrations: BOARD_MIGRATIONS,
    };

/// Open (or create) the board database at `db_path` and run pending migrations.
pub fn init_db(db_path: &Path) -> Result<Connection, String> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create board directory: {e}"))?;
    }
    // 装配序（能力准入/WAL/漂移对账/迁移前备份/原子迁移链）单一真相源在
    // 共享件 sqlite_preflight::open_sqlite_store（门面）。
    nemesis_utils::sqlite_preflight::open_sqlite_store(
        db_path,
        &BOARD_STORE,
        &["PRAGMA busy_timeout = 5000"],
    )
}

#[cfg(test)]
mod cov_tests;
#[cfg(test)]
mod tests;

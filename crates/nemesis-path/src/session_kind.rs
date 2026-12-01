//! 会话类型分类器（v3 全体会话目录化，2026-11-28 计划批次 0 分派骨架）。
//!
//! 纯表驱动的 session_key → 归族分类（A5 归族表定稿，单一真相源）：
//! 前缀匹配产出 [`SessionKind`]，kind 携带类型段名（v3 目录
//! `agents/{类型}/{会话uuid}/home/` 的 `{类型}` 段）与族级 TTL（C18）。
//!
//! 两维分派纪律（评估文档四节）：
//! - **kind 维**（本模块）：只看键形状（前缀/形态），零 IO 零语义回查；
//! - **session 维**（nemesis-agent chat_log 分派函数）：meta.project_id /
//!   home_agent_id / home_type 路由锚决定是否落会话 home。分类器不读 meta；
//!   project 是 session 维对 chat 的提升（[`PROJECT_TYPE_SEGMENT`]），
//!   不设枚举变体——形状上无法区分 chat 与 project。
//!
//! 不分配档（type_segment = None）：legacy / subagent / workflow-node /
//! eval 岛——记录面原地平面位置，永不进 v3 树。
//!
//! 未知前缀 → chat（A5 保守默认：未知新族宁可落对话目录也不丢面）。
//! 注意形状分类的诚实边界：**含冒号的裸 id**（matrix room `!x:y` 等）
//! 与未知前缀键形状不可区分，落 chat 档（IM 键形状统一是 scope-out 债）。

/// project 类型段（session 维提升产物；chat 族 + meta.project_id 非空）。
pub const PROJECT_TYPE_SEGMENT: &str = "project";

/// 八个合法类型段（v3 目录 `{类型}` 段值域；读侧过滤用）。
pub const TYPE_SEGMENTS: &[&str] = &[
    "chat",
    PROJECT_TYPE_SEGMENT,
    "im",
    "cluster",
    "board",
    "workflow",
    "acp",
    "heartbeat",
];

/// 合法类型段判定（meta.home_type 读侧白名单；写侧分配点也应只产这些值）。
pub fn is_valid_type_segment(seg: &str) -> bool {
    TYPE_SEGMENTS.contains(&seg)
}

/// 自带前缀 IM 通道族（A5）+ 防御四前缀（telegram/discord/slack/mattermost
/// —— 现网全小写键，防御性纳入避免将来键形漂移落 chat）。
pub const IM_PREFIXES: &[&str] = &[
    "dingtalk",
    "feishu",
    "irc",
    "qq",
    "wechat",
    "wecom",
    "whatsapp",
    "maixcam",
    "telegram",
    "discord",
    "slack",
    "mattermost",
];

/// 会话族。`type_segment()` 返回 None 的变体 = 不分配档。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SessionKind {
    /// 对话族（web 主会话；session 维按 meta.project_id 可提升为 project）。
    Chat,
    /// IM 通道族（自带前缀 / 裸 id / routing 二代键 / DM direct 系）。
    Im,
    /// 集群 RPC 族（`cluster_rpc:{node}/{chat}`；B 端复合键）。
    Cluster,
    /// 看板族（`board_dispatch:{task}` / `board:{...}`）。
    Board,
    /// workflow_chat 独立页族（`wf_chat:{name}`）。
    Workflow,
    /// ACP 编辑器会话族（`acp:{id}`）。
    Acp,
    /// 心跳族（裸键精确 `heartbeat`；A3 完整模板）。
    Heartbeat,
    /// legacy 键（`agent:{x}:session:legacy`，含 `agent:main:session:legacy`
    /// 精确形态）——不分配档，原地平面自然消亡。
    Legacy,
    /// 子代理族（`subagent:{id}` / `agent:{x}:subagent:{id}`）——不分配档，
    /// 维持零盘面现状。
    Subagent,
    /// workflow agent 节点键（`workflow:{agent_id}`）——不分配档。
    WorkflowNode,
    /// eval 岛键（`eval:{ts}`，表外零盘面岛）——不分配档。
    EvalIsland,
}

impl SessionKind {
    /// v3 目录类型段；None = 不分配档（记录面原地平面位置）。
    pub fn type_segment(&self) -> Option<&'static str> {
        match self {
            SessionKind::Chat => Some("chat"),
            SessionKind::Im => Some("im"),
            SessionKind::Cluster => Some("cluster"),
            SessionKind::Board => Some("board"),
            SessionKind::Workflow => Some("workflow"),
            SessionKind::Acp => Some("acp"),
            SessionKind::Heartbeat => Some("heartbeat"),
            SessionKind::Legacy
            | SessionKind::Subagent
            | SessionKind::WorkflowNode
            | SessionKind::EvalIsland => None,
        }
    }

    /// 族级 TTL 天数（C18 定稿：对话类 30d / cluster 7d；None = 不分配档
    /// 不参与树级 TTL）。配置化覆盖由清扫器消费侧负责（批次 5）。
    pub fn ttl_days(&self) -> Option<u64> {
        match self {
            SessionKind::Cluster => Some(7),
            SessionKind::Chat
            | SessionKind::Im
            | SessionKind::Board
            | SessionKind::Workflow
            | SessionKind::Acp
            | SessionKind::Heartbeat => Some(30),
            SessionKind::Legacy
            | SessionKind::Subagent
            | SessionKind::WorkflowNode
            | SessionKind::EvalIsland => None,
        }
    }

    /// 是否分配档（v3 树内族）。
    pub fn assigned(&self) -> bool {
        self.type_segment().is_some()
    }
}

/// 分类结果（KindSpec）：kind + 侧栏可见性槽位（C19 治理 scope-out，
/// 本 goal 全部默认 true——槽位先留）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KindSpec {
    pub kind: SessionKind,
    /// 侧栏可见性（C19 槽位先留；True 默认）。
    pub sidebar_visible: bool,
}

impl KindSpec {
    pub fn type_segment(&self) -> Option<&'static str> {
        self.kind.type_segment()
    }
    pub fn ttl_days(&self) -> Option<u64> {
        self.kind.ttl_days()
    }
    pub fn assigned(&self) -> bool {
        self.kind.assigned()
    }
}

/// 归族分类（纯函数，零 IO）。routing 建键即小写（session_key.rs 真相源），
/// 前缀匹配对大小写不敏感；裸键（无冒号）不摘前缀。
pub fn session_kind(session_key: &str) -> KindSpec {
    let kind = classify(session_key);
    KindSpec {
        kind,
        sidebar_visible: true,
    }
}

fn classify(session_key: &str) -> SessionKind {
    let key = session_key.trim();
    if key.is_empty() {
        return SessionKind::Chat;
    }
    if !key.contains(':') {
        // 裸键：heartbeat 精确（大小写防御，与前缀臂口径一致）；
        // 其余 = IM 裸 id 族（含裸 "direct"）。
        return if key.eq_ignore_ascii_case("heartbeat") {
            SessionKind::Heartbeat
        } else {
            SessionKind::Im
        };
    }
    let lower = key.to_lowercase();
    let Some((prefix, rest)) = lower.split_once(':') else {
        return SessionKind::Chat;
    };
    match prefix {
        "agent" => classify_agent_shape(rest),
        "cluster_rpc" => SessionKind::Cluster,
        "board_dispatch" | "board" => SessionKind::Board,
        "wf_chat" => SessionKind::Workflow,
        "acp" => SessionKind::Acp,
        "subagent" => SessionKind::Subagent,
        "workflow" => SessionKind::WorkflowNode,
        "eval" => SessionKind::EvalIsland,
        // 归因键（flow:/publish:）从不进 chat_log；default 档归 chat（A5）。
        "flow" | "publish" => SessionKind::Chat,
        p if IM_PREFIXES.contains(&p) => SessionKind::Im,
        // 未知前缀 → chat（A5 保守默认）。
        _ => SessionKind::Chat,
    }
}

/// `agent:` 子形状判别（rest 已小写）：
/// - `{x}:session:legacy` 精确尾段 → legacy（含 `agent:main:session:legacy`）；
/// - `{x}:session:{sid}` → chat（web 族会话形态，agent 段不限 main——防御）；
/// - `{x}:subagent:{id}` → subagent；
/// - 其余 → im（routing 二代键 `{x}:main` / `{x}:direct:{p}` /
///   `{x}:{ch}:direct:{p}` / `{x}:{ch}:{kind}:{peer}`）；
/// - `agent:{x}` 两段形态（现实无此形状）→ im 防御。
fn classify_agent_shape(rest: &str) -> SessionKind {
    let Some((_agent, tail)) = rest.split_once(':') else {
        return SessionKind::Im;
    };
    if tail == "session:legacy" {
        return SessionKind::Legacy;
    }
    if tail.starts_with("session:") {
        return SessionKind::Chat;
    }
    if tail.starts_with("subagent:") {
        return SessionKind::Subagent;
    }
    SessionKind::Im
}

/// 两维合成（分配点用）：kind 维类型段 + project 维提升
/// （chat + meta.project_id 非空 → [`PROJECT_TYPE_SEGMENT`]）。
/// 不分配档恒 None——项目提升不越权（legacy/subagent 等永不进树）。
pub fn placement_type_segment(
    session_key: &str,
    meta_project_id: Option<&str>,
) -> Option<&'static str> {
    let spec = session_kind(session_key);
    let seg = spec.type_segment()?;
    if spec.kind == SessionKind::Chat
        && meta_project_id
            .map(|p| !p.trim().is_empty())
            .unwrap_or(false)
    {
        return Some(PROJECT_TYPE_SEGMENT);
    }
    Some(seg)
}

// —— 看板项目会话键（2026-12-01 看板项目会话化改造批次 1）——

/// 看板项目会话键构造单一真相源：`board:project:{pid}`。
///
/// 一个看板项目定形一个会话（执行/评审/master 轮报文 + spill 归因收拢进
/// 项目专属 home `agents/board/{uuid}/home/`），pid 是稳定 i64（项目行创建
/// 后不可变）。分类器 `"board"` 前缀已映射 [`SessionKind::Board`]——本键
/// 零改分类器直接进树（placement_type_segment → "board"）。本函数住
/// nemesis-path 的原因：键构造与消费横跨 nemesisbot / nemesis-web 两层
/// （web project.create 物化 + bot 报文归因），必须共同可见（nemesis-board
/// 不依赖 nemesis-path 之外的约束也自然满足——board crate 不消费本键）。
pub fn board_project_session_key(project_id: i64) -> String {
    format!("board:project:{project_id}")
}

/// 反向解析 [`board_project_session_key`]：`board:project:{pid}` → pid。
/// 非本族键 / pid 段非全数字返回 None。前缀匹配对大小写不敏感（与分类器
/// 同口径——routing 建键即小写，防御手工构造的键形）。
pub fn board_project_pid_from_key(session_key: &str) -> Option<i64> {
    session_key
        .trim()
        .to_lowercase()
        .strip_prefix("board:project:")?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests;

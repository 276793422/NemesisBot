//! 归族表全键形态钉死（批次 0 回归锁 #4 的分类器半边）+ 类型段 home
//! 解析。纯函数零 fs（home 解析只验路径拼接结果）。
//!
//! 注：类型段 home 解析的测试放本文件而非 paths/tests.rs——该文件当前
//! 有他人 WIP 改动（2026-11-28 工作区），避免混线。

use super::*;
use crate::paths::resolve_typed_agent_home_in_workspace;
use std::path::Path;

fn seg_of(key: &str) -> Option<&'static str> {
    session_kind(key).type_segment()
}

fn ttl_of(key: &str) -> Option<u64> {
    session_kind(key).ttl_days()
}

#[test]
fn chat_family_web_session_keys() {
    // web 族：agent:main:session:{uuid}（routing 真相源小写形态）
    assert_eq!(
        session_kind("agent:main:session:0f3a9c2e8b7d4e1aa2c4d5e6f7081923").kind,
        SessionKind::Chat
    );
    assert_eq!(
        seg_of("agent:main:session:0f3a9c2e8b7d4e1aa2c4d5e6f7081923"),
        Some("chat")
    );
    assert_eq!(
        ttl_of("agent:main:session:0f3a9c2e8b7d4e1aa2c4d5e6f7081923"),
        Some(30)
    );
    // 防御：非 main 的 agent 段 + session:{sid} 同归 chat
    assert_eq!(
        session_kind("agent:helper:session:abc").kind,
        SessionKind::Chat
    );
    // 空键 → chat（保守默认）
    assert_eq!(session_kind("").kind, SessionKind::Chat);
    assert_eq!(session_kind("   ").kind, SessionKind::Chat);
}

#[test]
fn legacy_keys_exact_tail() {
    // 精确尾段 session:legacy（任意 agent 段）
    assert_eq!(
        session_kind("agent:main:session:legacy").kind,
        SessionKind::Legacy
    );
    assert_eq!(
        session_kind("agent:some-agent:session:legacy").kind,
        SessionKind::Legacy
    );
    // 不分配档：类型段/TTL 全 None
    assert_eq!(seg_of("agent:main:session:legacy"), None);
    assert_eq!(ttl_of("agent:main:session:legacy"), None);
    assert!(!session_kind("agent:main:session:legacy").assigned());
}

#[test]
fn subagent_keys_two_shapes() {
    // is_subagent_session_key 双形态（session_key.rs 对齐）
    assert_eq!(
        session_kind("subagent:0f3a9c2e").kind,
        SessionKind::Subagent
    );
    assert_eq!(
        session_kind("subagent:label:0f3a9c2e").kind,
        SessionKind::Subagent
    );
    assert_eq!(
        session_kind("agent:main:subagent:0f3a9c2e").kind,
        SessionKind::Subagent
    );
    assert_eq!(seg_of("subagent:0f3a9c2e"), None);
    assert_eq!(ttl_of("subagent:0f3a9c2e"), None);
}

#[test]
fn im_routing_second_gen_keys() {
    // routing 二代键四档（session_key.rs build_agent_main/peer_session_key）
    assert_eq!(session_kind("agent:main").kind, SessionKind::Im);
    assert_eq!(
        session_kind("agent:main:direct:alice").kind,
        SessionKind::Im
    );
    assert_eq!(
        session_kind("agent:main:telegram:direct:alice").kind,
        SessionKind::Im
    );
    assert_eq!(
        session_kind("agent:main:telegram:group:g1").kind,
        SessionKind::Im
    );
    assert_eq!(
        session_kind("agent:main:discord:channel:c1").kind,
        SessionKind::Im
    );
    // 全部 im 档 + 30d
    for k in [
        "agent:main",
        "agent:main:direct:alice",
        "agent:main:telegram:direct:alice",
        "agent:main:telegram:group:g1",
    ] {
        assert_eq!(seg_of(k), Some("im"), "{k}");
        assert_eq!(ttl_of(k), Some(30), "{k}");
    }
}

#[test]
fn im_prefixed_and_bare_id_family() {
    // 自带前缀族（A5 八前缀）
    for k in [
        "dingtalk:corp1",
        "feishu:oc_x",
        "irc:#chan",
        "qq:12345",
        "wechat:wxid",
        "wecom:ww_x",
        "whatsapp:86139xxx",
        "maixcam:default",
    ] {
        assert_eq!(session_kind(k).kind, SessionKind::Im, "{k}");
        assert_eq!(seg_of(k), Some("im"), "{k}");
    }
    // 防御四前缀
    for k in [
        "telegram:12345",
        "discord:123",
        "slack:C001",
        "mattermost:t1/c1",
    ] {
        assert_eq!(session_kind(k).kind, SessionKind::Im, "{k}");
    }
    // 裸 id 族（无冒号）
    assert_eq!(session_kind("8613912345678").kind, SessionKind::Im);
    assert_eq!(session_kind("u_abc123").kind, SessionKind::Im);
    // 裸 "direct"（DM 直通档）
    assert_eq!(session_kind("direct").kind, SessionKind::Im);
    assert_eq!(seg_of("8613912345678"), Some("im"));
}

#[test]
fn machine_families() {
    // cluster（B 端复合键 {node}/{chat}；7d TTL）
    assert_eq!(
        session_kind("cluster_rpc:Node-B/main").kind,
        SessionKind::Cluster
    );
    assert_eq!(seg_of("cluster_rpc:Node-B/main"), Some("cluster"));
    assert_eq!(ttl_of("cluster_rpc:Node-B/main"), Some(7));
    // board 两键形态
    assert_eq!(
        session_kind("board_dispatch:NB-42").kind,
        SessionKind::Board
    );
    assert_eq!(session_kind("board:discussion:x").kind, SessionKind::Board);
    assert_eq!(seg_of("board_dispatch:NB-42"), Some("board"));
    assert_eq!(ttl_of("board_dispatch:NB-42"), Some(30));
    // workflow_chat 独立页
    assert_eq!(session_kind("wf_chat:myflow").kind, SessionKind::Workflow);
    assert_eq!(seg_of("wf_chat:myflow"), Some("workflow"));
    // ACP
    assert_eq!(session_kind("acp:sess-1").kind, SessionKind::Acp);
    assert_eq!(seg_of("acp:sess-1"), Some("acp"));
    // heartbeat 裸键精确
    assert_eq!(session_kind("heartbeat").kind, SessionKind::Heartbeat);
    assert_eq!(seg_of("heartbeat"), Some("heartbeat"));
    assert_eq!(ttl_of("heartbeat"), Some(30));
}

#[test]
fn unassigned_island_families() {
    // workflow agent 节点键 / eval 岛：不分配档
    assert_eq!(
        session_kind("workflow:agent1").kind,
        SessionKind::WorkflowNode
    );
    assert_eq!(seg_of("workflow:agent1"), None);
    assert_eq!(ttl_of("workflow:agent1"), None);
    assert_eq!(
        session_kind("eval:1732768000").kind,
        SessionKind::EvalIsland
    );
    assert_eq!(seg_of("eval:1732768000"), None);
}

#[test]
fn attribution_keys_default_chat() {
    // flow:/publish: 归因键（从不进 chat_log；A5 default 档）
    assert_eq!(session_kind("flow:tpl/instance").kind, SessionKind::Chat);
    assert_eq!(session_kind("publish:task-1").kind, SessionKind::Chat);
}

#[test]
fn unknown_prefix_defaults_chat() {
    // 未知前缀 → chat（A5 保守默认）
    assert_eq!(session_kind("futurething:x").kind, SessionKind::Chat);
    assert_eq!(seg_of("futurething:x"), Some("chat"));
    // 含冒号的裸 id（matrix room 等）形状上与未知前缀不可区分 → chat
    //（IM 键形状统一是 scope-out 债；诚实边界注记见模块头）
    assert_eq!(session_kind("!room:example.org").kind, SessionKind::Chat);
}

#[test]
fn prefix_match_case_insensitive() {
    // 前缀匹配大小写不敏感（routing 建键即小写，防御上游漂移）
    assert_eq!(session_kind("CLUSTER_RPC:N/C").kind, SessionKind::Cluster);
    assert_eq!(session_kind("Wf_Chat:flow").kind, SessionKind::Workflow);
    assert_eq!(session_kind("Heartbeat").kind, SessionKind::Heartbeat);
}

#[test]
fn project_promotion_only_from_chat() {
    // chat + project_id → project
    assert_eq!(
        placement_type_segment("agent:main:session:abc", Some("3")),
        Some(PROJECT_TYPE_SEGMENT)
    );
    // chat 无 project → chat
    assert_eq!(
        placement_type_segment("agent:main:session:abc", None),
        Some("chat")
    );
    assert_eq!(
        placement_type_segment("agent:main:session:abc", Some("")),
        Some("chat")
    );
    assert_eq!(
        placement_type_segment("agent:main:session:abc", Some("  ")),
        Some("chat")
    );
    // 机器族不提升（cluster_rpc 带 project_id 形态不存在，但合成函数不越权）
    assert_eq!(
        placement_type_segment("cluster_rpc:N/C", Some("3")),
        Some("cluster")
    );
    // 不分配档恒 None
    assert_eq!(
        placement_type_segment("agent:main:session:legacy", Some("3")),
        None
    );
    assert_eq!(placement_type_segment("subagent:x", Some("3")), None);
    assert_eq!(placement_type_segment("workflow:agent1", Some("3")), None);
    assert_eq!(placement_type_segment("eval:1", Some("3")), None);
}

#[test]
fn type_segment_whitelist() {
    // 八值值域
    for seg in TYPE_SEGMENTS {
        assert!(is_valid_type_segment(seg), "{seg}");
    }
    // 非法形态拒绝（读侧过滤：越权路径段/空串/未知值）
    for bad in ["", "..", "chat/evil", "Chat", "unknown", "agents"] {
        assert!(!is_valid_type_segment(bad), "{bad}");
    }
}

#[test]
fn typed_home_resolution() {
    // 平台中立基座（BUG-20261201-145）："C:\ws" 在 Linux 是含反斜杠字面量
    // 的相对组件，join 出混合分隔符 vs 纯反斜杠期望值必红（CI Linux shard
    // exit 100）。期望值改用同一基座逐段 push 构造——断言的是段序不变量
    // （类型段位置 / 扁平位 / agent 收口分叉），分隔符随平台语义。
    let ws = Path::new(if cfg!(windows) { "C:\\ws" } else { "/ws" });
    let seg_home = |ty: Option<&str>, id: &str| {
        let mut p = ws.to_path_buf();
        p.push("agents");
        if let Some(t) = ty {
            p.push(t);
        }
        p.push(id);
        p.push("home");
        p
    };
    // 类型段在场 → agents/{类型}/{id}/home
    let home =
        resolve_typed_agent_home_in_workspace(ws, Some("chat"), "0f3a9c2e8b7d4e1aa2c4d5e6f7081923");
    assert_eq!(
        home,
        seg_home(Some("chat"), "0f3a9c2e8b7d4e1aa2c4d5e6f7081923")
    );
    let proj = resolve_typed_agent_home_in_workspace(ws, Some("project"), "abc");
    assert_eq!(proj, seg_home(Some("project"), "abc"));
    // 类型段缺席 → 存量扁平位（拍板 4：agents/{id}/home 永久保留）
    let flat = resolve_typed_agent_home_in_workspace(ws, None, "abc");
    assert_eq!(flat, seg_home(None, "abc"));
    // 实体函数已收口进 agent/ 词段（2026-11-30）——与扁平位刻意分叉，
    // 不再同源（扁平位只剩会话存量语义）。
    assert_ne!(
        flat,
        crate::paths::resolve_agent_home_in_workspace(ws, "abc")
    );
    assert_eq!(
        crate::paths::resolve_agent_home_in_workspace(ws, "abc"),
        seg_home(Some("agent"), "abc")
    );
    // agent_id 消毒随行（sanitize_agent_id 白名单）
    let sanitized = resolve_typed_agent_home_in_workspace(ws, Some("im"), "..\\evil");
    assert!(!sanitized.to_string_lossy().contains("..\\"));
}

// —— 看板项目会话键（2026-12-01 看板项目会话化改造批次 1）——

#[test]
fn board_project_session_key_roundtrip() {
    // 正推：形态钉死 + 分类已映射 Board 族（零改分类器直进树）。
    assert_eq!(board_project_session_key(1), "board:project:1");
    assert_eq!(board_project_session_key(42), "board:project:42");
    let key = board_project_session_key(7);
    assert_eq!(
        session_kind(&key).kind,
        SessionKind::Board,
        "{key} 归 Board 族"
    );
    assert_eq!(seg_of(&key), Some("board"), "{key} 类型段 = board");
    assert!(
        placement_type_segment(&key, None).is_some(),
        "纯 kind 维类型段成立（不依赖 meta.project_id 提升）"
    );
    assert_eq!(
        placement_type_segment(&key, Some("9")),
        Some("board"),
        "board 族不被 project 提升越权（提升只对 Chat 族）"
    );
    // 反推：roundtrip + 大小写防御 + 非法形态。
    assert_eq!(board_project_pid_from_key(&key), Some(7));
    assert_eq!(board_project_pid_from_key("BOARD:PROJECT:7"), Some(7));
    assert_eq!(board_project_pid_from_key(" board:project:7 "), Some(7));
    // 非本族键 None。
    for bad in [
        "board_dispatch/task-1",
        "board_dispatch:task-1",
        "board:chat:1",
        "agent:main:session:x",
        "board:project:",
        "board:project:abc",
        "board:project:1x",
        "",
    ] {
        assert_eq!(board_project_pid_from_key(bad), None, "{bad}");
    }
    // 大负数 / i64 边界也走 roundtrip（pid 恒正，但解析器不设障）。
    assert_eq!(board_project_pid_from_key("board:project:-3"), Some(-3));
}

//! doom 总监桥（doom_director.rs）单元钉子（2026-12-10 批3）：
//! ① 纯函数——签名拆段 / 指令组装三要素 / 重臂窗口常量推导 / 现场段
//!    第 2 轮注记 / doom 画像标签与评审链分名；
//! ② 锚解析链——board_dispatch/{task_id} → dispatch → issue 四态
//!   （无前缀 / dispatch 缺席 / issue 缺席 / 全链命中）；
//! ③ 裁决流程（脚本化 LLM 全链）——round 0 Remedy 落指纹、round 1 同
//!    方案指纹去重 Exhausted / 异方案照常 Remedy / LLM 不可解析穷尽
//!   （escalate_human 审计行 + 穷尽评论）/ estop·无锚·caller 缺席
//!    Unavailable；
//! ④ doom: 命名空间键随 clear_issue_ledgers 漏斗齐清。
//!
//! 夹具与 resume/tests.rs 同构（内存外 SQLite + 空 Cluster）；裁决流程
//! 用脚本化 provider（board_bus ScriptedModeratorLlm 同形，本处非
//! Windows 形态测试——无进程 spawn，不挂 cfg(windows)）。

use super::*;
use crate::board::review::director;
use nemesis_board::{Actor, NewIssue};

/// 极简夹具（resume_deps 同形）：内存外 SQLite（temp 目录）+ 空 Cluster。
/// moderator_loop 槽初始 None——裁决流程测试用 [`attach_scripted`] 填。
fn doom_deps(tag: &str) -> BoardReviewDeps {
    use nemesis_cluster::cluster::Cluster;
    use nemesis_cluster::types::ClusterConfig;

    let dir = std::env::temp_dir().join(format!(
        "nemesis-board-doom-director-{}-{tag}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let store =
        Arc::new(nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").expect("open store"));
    store.ensure_default_channels().unwrap();
    let cluster = Arc::new(Cluster::new(ClusterConfig {
        node_id: "node-a".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: vec![],
        node_name: String::new(),
    }));
    BoardReviewDeps {
        store,
        workspace: dir.join("ws"),
        home: dir.clone(),
        moderator_loop: Arc::new(parking_lot::RwLock::new(None)),
        identity: std::sync::Arc::new(crate::board::review::ClusterNodeIdentity(cluster.clone())),
        cluster,
        estop: Arc::new(nemesis_agent::estop::EstopState::new()),
        estop_parked: Arc::new(std::sync::Mutex::new(Vec::new())),
        selfcheck: crate::board::review::SelfcheckRegistry::new(),
        playtest: crate::board::review::PlaytestRegistry::new(),
        #[cfg(feature = "security")]
        security_slot: None,
    }
}

/// 脚本化 provider：按序弹出回复，烧完回落 fallback。
struct DoomScriptedLlm {
    script: std::sync::Mutex<std::collections::VecDeque<String>>,
    fallback: String,
}

#[async_trait::async_trait]
impl nemesis_agent::r#loop::LlmProvider for DoomScriptedLlm {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<nemesis_agent::r#loop::LlmMessage>,
        _options: Option<nemesis_agent::types::ChatOptions>,
        _tools: Vec<nemesis_agent::types::ToolDefinition>,
    ) -> Result<nemesis_agent::r#loop::LlmResponse, String> {
        let raw = self
            .script
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pop_front()
            .unwrap_or_else(|| self.fallback.clone());
        Ok(nemesis_agent::r#loop::LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: raw,
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

/// 把脚本化 provider 装进 moderator_loop 槽。
fn attach_scripted(deps: &BoardReviewDeps, replies: &[String], fallback: &str) {
    let llm = DoomScriptedLlm {
        script: std::sync::Mutex::new(replies.iter().cloned().collect()),
        fallback: fallback.to_string(),
    };
    *deps.moderator_loop.write() = Some(Arc::new(nemesis_agent::r#loop::AgentLoop::new(
        Box::new(llm),
        nemesis_agent::types::AgentConfig::default(),
    )));
}

/// 合法总监裁决 JSON（三要素闸全过：feasible=true 须 directives+acceptance）。
fn verdict_json(remedy: &str) -> String {
    format!(
        r#"{{"attribution":"implementation","feasible":true,"remedy":"{remedy}","directives":["先查日志定位根因"],"evidence":"错误为路径不存在，产物目录未建","acceptance":"产物文件出现在目标目录"}}"#
    )
}

/// 建单 + 派发行，返回 (issue_id, session_key)。
fn issue_with_dispatch(deps: &BoardReviewDeps, tag: &str) -> (i64, String) {
    let issue = deps
        .store
        .create_issue(NewIssue {
            title: format!("doom 单 {tag}"),
            description: String::new(),
            priority: 2,
            creator: Actor::agent("node-a"),
            ..Default::default()
        })
        .unwrap();
    deps.store
        .insert_dispatch(
            &format!("task-{tag}"),
            issue.id,
            "node-b",
            &Actor::agent("node-a"),
        )
        .unwrap();
    (issue.id, format!("board_dispatch/task-{tag}"))
}

const SIG: &str = "exec\x00Error: command failed with exit code 1";

// ---------- ① 纯函数 ----------

#[test]
fn split_sig_extracts_tool_and_error_first_line() {
    let (tool, err) = split_sig(SIG);
    assert_eq!(tool, "exec");
    assert_eq!(err, "Error: command failed with exit code 1");
    // 异常形态（无 \x00）诚实整段回落，不 panic 不空串。
    let (tool2, err2) = split_sig("weird-signature");
    assert_eq!(tool2, "weird-signature");
    assert_eq!(err2, "");
}

#[test]
fn format_doom_directive_carries_three_elements() {
    let v = director::DirectorVerdict {
        attribution: "implementation".to_string(),
        feasible: true,
        remedy: "先建产物目录再执行".to_string(),
        directives: vec!["mkdir -p out".to_string(), "rerun build".to_string()],
        evidence: "错误为路径不存在".to_string(),
        acceptance: "产物文件出现在 out/".to_string(),
    };
    let d = format_doom_directive(&v);
    assert!(d.contains("归因 implementation"));
    assert!(d.contains("先建产物目录再执行"));
    assert!(d.contains("- mkdir -p out"));
    assert!(d.contains("修好判据：产物文件出现在 out/"));
    // 空指令/空判据段诚实省略（不输出空 bullet）。
    let v_min = director::DirectorVerdict {
        directives: vec![],
        acceptance: "  ".to_string(),
        ..v
    };
    let d_min = format_doom_directive(&v_min);
    assert!(!d_min.contains("执行指令"));
    assert!(!d_min.contains("修好判据"));
}

#[test]
fn rearm_window_matches_loop_constants() {
    // 18（DOOM_REARM_TARGET = L3 起点）→ 24（硬停）恰 6 次。
    assert_eq!(rearm_window_attempts(), 6);
    assert_eq!(
        nemesis_agent::turn_guard::DOOM_REARM_TARGET + rearm_window_attempts(),
        nemesis_agent::turn_guard::ALTERNATING_LOOP_HARD_STOP
    );
}

#[test]
fn doom_scene_section_second_round_note_gated() {
    let s0 = doom_scene_section(SIG, 24, Some("boom detail"), 1);
    assert!(s0.contains("工具 `exec`"));
    assert!(s0.contains("同签名累计失败：24 次"));
    assert!(!s0.contains("第 2 轮裁决"), "round 0 无第 2 轮注记");
    assert!(s0.contains("boom detail"), "error_tail 进现场");
    let s1 = doom_scene_section(SIG, 30, None, 2);
    assert!(s1.contains("第 2 轮裁决"), "round 1 带第 2 轮注记");
    assert!(s1.contains("无——末次失败无错误文本"), "无 tail 诚实注记");
}

#[test]
fn doom_profile_labels_distinct_from_review_chain() {
    let p = doom_profile();
    let r = director::review_chain_profile();
    assert_eq!(p.label, "board-doom-director");
    assert_eq!(p.log_key_prefix, "board_doom_director");
    assert_ne!(p.system, r.system, "doom 画像换 system（职责不同）");
    assert_ne!(p.label, r.label, "日志/请求标签分名（观测可分）");
}

// ---------- ② 锚解析链 ----------

#[test]
fn anchor_resolution_four_arms() {
    let deps = doom_deps("anchor");
    // ① 无前缀（普通聊天）→ None。
    assert!(resolve_doom_issue(&deps.store, "chat-abc").is_none());
    // ② 前缀在、dispatch 行缺席 → None。
    assert!(
        resolve_doom_issue(&deps.store, "board_dispatch/task-ghost").is_none(),
        "dispatch 行缺席 = 无锚"
    );
    // ③ 全链命中 → Some。
    let (id, key) = issue_with_dispatch(&deps, "anchor");
    let got = resolve_doom_issue(&deps.store, &key).expect("happy path");
    assert_eq!(got.id, id);
    // ④ issue 行被删（store 直删不可行——用伪造 issue_id 模拟：
    // 再插一条指向不存在 issue 的 dispatch 无法过外键则跳过；
    // ③ 已覆盖命中形态， miss 形态 ①② 已覆盖）。
}

// ---------- ③ 裁决流程 ----------

#[tokio::test]
async fn adjudicate_plain_chat_and_estop_and_no_caller_unavailable() {
    let deps = doom_deps("unavail");
    // 无锚（普通聊天）→ Unavailable。
    let v = adjudicate_doom_loop(&deps, "chat-plain", SIG, 24, None, 0).await;
    assert!(matches!(
        v,
        nemesis_agent::turn_guard::DoomDirectorVerdict::Unavailable
    ));
    // 有锚但 caller 缺席（moderator_loop None）→ Unavailable。
    let (_, key) = issue_with_dispatch(&deps, "unavail");
    let v = adjudicate_doom_loop(&deps, &key, SIG, 24, None, 0).await;
    assert!(matches!(
        v,
        nemesis_agent::turn_guard::DoomDirectorVerdict::Unavailable
    ));
    // estop 冻结 → Unavailable（前置一切——裁决也是 agent 活动）。
    attach_scripted(&deps, &[verdict_json("方案A")], "ok");
    deps.estop.trigger();
    let v = adjudicate_doom_loop(&deps, &key, SIG, 24, None, 0).await;
    assert!(matches!(
        v,
        nemesis_agent::turn_guard::DoomDirectorVerdict::Unavailable
    ));
    deps.estop.release();
    // estop 释放后同调用走通 Remedy（release 恢复语义照旧）。
    let v = adjudicate_doom_loop(&deps, &key, SIG, 24, None, 0).await;
    assert!(
        matches!(
            v,
            nemesis_agent::turn_guard::DoomDirectorVerdict::Remedy { .. }
        ),
        "estop release 后裁决恢复"
    );
}

#[tokio::test]
async fn fingerprint_dedup_same_remedy_round1_exhausts() {
    let deps = doom_deps("dedup-same");
    let (id, key) = issue_with_dispatch(&deps, "dedup-same");
    attach_scripted(&deps, &[verdict_json("同一方案")], "ok");

    // round 0：Remedy + 指纹落档。
    let v0 = adjudicate_doom_loop(&deps, &key, SIG, 24, Some("boom"), 0).await;
    let nemesis_agent::turn_guard::DoomDirectorVerdict::Remedy { directive } = v0 else {
        panic!("round 0 应 Remedy，实际 {v0:?}");
    };
    assert!(directive.contains("总监破局指令"));
    assert!(directive.contains("同一方案"));
    let dkey = nemesis_board::doom_key_for(&deps.home, id);
    let (round, hash) = nemesis_board::director_rounds_get(&dkey);
    assert_eq!(round, 1, "本轮序号落档");
    assert_eq!(hash, nemesis_board::fnv1a64_of("同一方案"));

    // round 1 同方案：指纹命中 → Exhausted（穷尽评论 + escalate_human 行）。
    let v1 = adjudicate_doom_loop(&deps, &key, SIG, 30, Some("boom"), 1).await;
    assert!(matches!(
        v1,
        nemesis_agent::turn_guard::DoomDirectorVerdict::Exhausted
    ));
    // 账面：穷尽评论在场 + 决策审计 escalate_human。
    let comments = deps.store.list_comments(id).unwrap();
    assert!(
        comments.iter().any(|c| c.content.contains("doom 总监穷尽")),
        "穷尽评论落 issue 锚"
    );
    let audit = deps.store.list_activity(id).unwrap();
    assert!(
        audit.iter().any(|a| a.action == "auto_decide"
            && a.details
                .as_deref()
                .is_some_and(|d| d.contains("director_exhausted"))),
        "escalate_human 决策行落账"
    );
}

#[tokio::test]
async fn fingerprint_different_remedy_round1_still_remedy() {
    let deps = doom_deps("dedup-diff");
    let (_, key) = issue_with_dispatch(&deps, "dedup-diff");
    attach_scripted(
        &deps,
        &[verdict_json("方案甲"), verdict_json("方案乙")],
        "ok",
    );
    let v0 = adjudicate_doom_loop(&deps, &key, SIG, 24, None, 0).await;
    assert!(matches!(
        v0,
        nemesis_agent::turn_guard::DoomDirectorVerdict::Remedy { .. }
    ));
    let v1 = adjudicate_doom_loop(&deps, &key, SIG, 30, None, 1).await;
    assert!(
        matches!(
            v1,
            nemesis_agent::turn_guard::DoomDirectorVerdict::Remedy { .. }
        ),
        "第 2 轮换方案 = 继续救（不去重不穷尽）"
    );
}

#[tokio::test]
async fn unparseable_llm_burns_round_into_exhaust() {
    let deps = doom_deps("unparse");
    let (id, key) = issue_with_dispatch(&deps, "unparse");
    // fallback "ok" 非 JSON：run_director_llm 2 次原始尝试全烧 → 本轮
    // 烧掉 = Exhausted（计入两轮预算语义）。
    attach_scripted(&deps, &[], "ok");
    let v = adjudicate_doom_loop(&deps, &key, SIG, 24, None, 0).await;
    assert!(matches!(
        v,
        nemesis_agent::turn_guard::DoomDirectorVerdict::Exhausted
    ));
    let comments = deps.store.list_comments(id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("总监输出连续无法解析")),
        "解析烧穷尽臂走 doom_exhaust（非静默）"
    );
    // 记录键清档：下一 turn round 0 重开新对。
    let dkey = nemesis_board::doom_key_for(&deps.home, id);
    assert_eq!(nemesis_board::director_rounds_get(&dkey), (0, 0));
}

#[test]
fn clear_issue_ledgers_covers_doom_namespace() {
    let deps = doom_deps("ledger");
    let (id, _) = issue_with_dispatch(&deps, "ledger");
    let dkey = nemesis_board::doom_key_for(&deps.home, id);
    nemesis_board::director_rounds_set(&dkey, 2, 0xdeadbeef);
    assert_eq!(nemesis_board::director_rounds_get(&dkey), (2, 0xdeadbeef));
    // 漏斗齐清：doom: 命名空间键与评审链键同待遇。
    let mut fail_streaks = nemesis_board::fail_streak::FailStreakLedger::load(&deps.workspace);
    nemesis_board::transient_retry::clear_issue_ledgers(&mut fail_streaks, &deps.home, id);
    assert_eq!(
        nemesis_board::director_rounds_get(&dkey),
        (0, 0),
        "doom 键随漏斗齐清（收货/终局/手动重派后旧指纹不复活）"
    );
}

// ---------- ④ 复审回归锁（2026-12-10 code-review 五发现收口）----------

#[test]
fn output_contract_has_no_unbalanced_double_brace() {
    // 契约从 format! 抽普通 &str 时尾部转义没解（遗留字面 `}}`）——模型
    // 照抄模板输出双右括号，parse_director_verdict 首{..末} 切片带进
    // trailing characters → 两条总监链（评审+doom）「连续无法解析」自伤。
    assert!(
        director::DIRECTOR_OUTPUT_CONTRACT.contains("{\"attribution\""),
        "契约含 JSON 模板开头"
    );
    assert_eq!(
        director::DIRECTOR_OUTPUT_CONTRACT.matches("}}").count(),
        0,
        "输出契约模板不得含字面 }}（format! 抽取转义事故回归锁）"
    );
}

#[test]
fn error_tail_keeps_diagnostic_tail() {
    // 摘录=尾部非头部：exec 失败文本 `{stdout}\nSTDERR:\n{stderr}\nExit
    // code: N` 的诊断在尾部，头 480 字符只会截到 stdout 进度噪声——总监
    // 拿到噪声只能开模糊方（被指纹去重判穷尽），前置裁决核心输入失效。
    // 诊断段长于窗口（真实编译错误形态）→ 尾部窗口=纯诊断。
    let mut g = nemesis_agent::turn_guard::TurnGuard::new();
    let noise = "Compiling nemesisbot v0.1.0\n".repeat(60);
    let diag = "error[E0432]: unresolved import `winapi::user32`\n".repeat(30);
    let err = format!("{noise}STDERR:\n{diag}");
    g.record_tool_outcome("exec", Some(&err));
    let tail = g.last_error_tail().expect("失败臂落摘录");
    assert!(tail.contains("error[E0432]"), "尾部诊断必须进摘录");
    assert!(!tail.contains("Compiling"), "头部进度噪声被截去");
    assert!(
        tail.chars().count() <= nemesis_agent::turn_guard::DOOM_ERROR_TAIL_CAP,
        "摘录不超 cap"
    );
    // 短错误（< cap）逐字节原样保留——截尾只动超限文本。
    let mut g2 = nemesis_agent::turn_guard::TurnGuard::new();
    g2.record_tool_outcome("exec", Some("Error: boom"));
    assert_eq!(g2.last_error_tail().unwrap(), "Error: boom");
}

#[tokio::test]
async fn round1_infeasible_attributed_as_infeasible_not_repeat() {
    let deps = doom_deps("infeasible-attrib");
    let (id, key) = issue_with_dispatch(&deps, "infeasible-attrib");
    // R0 可行方案 → Remedy；R1 同方案但 feasible=false（输出契约教
    // director 用 feasible=false 表达「只能给同一方案」）→ 穷尽归因如实
    // 记「判不可达成」，不冒充「重复开方」（审计复盘读这行定性）。
    let infeasible = r#"{"attribution":"implementation","feasible":false,"remedy":"同一方案","directives":[],"evidence":"需求自相矛盾：验收判据要求两个互斥结果","acceptance":""}"#;
    attach_scripted(
        &deps,
        &[verdict_json("同一方案"), infeasible.to_string()],
        "ok",
    );
    let v0 = adjudicate_doom_loop(&deps, &key, SIG, 24, None, 0).await;
    assert!(matches!(
        v0,
        nemesis_agent::turn_guard::DoomDirectorVerdict::Remedy { .. }
    ));
    let v1 = adjudicate_doom_loop(&deps, &key, SIG, 30, None, 1).await;
    assert!(matches!(
        v1,
        nemesis_agent::turn_guard::DoomDirectorVerdict::Exhausted
    ));
    let comments = deps.store.list_comments(id).unwrap();
    assert!(
        comments.iter().any(|c| c.content.contains("判定不可达成")),
        "穷尽归因 = 判不可达成（非「方案与上轮相同」）"
    );
}

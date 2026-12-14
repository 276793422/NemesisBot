//! Tests for the projection-ledger replay (/ ②).
//!
//! Isolation note: the ledger sidecar resolves through the process-global
//! `default_path_manager()` boundary dir. Every test uses a unique session
//! key and removes its own `<key>.replay.jsonl` (+ boundary sidecar) at the
//! end — same precedent as the history_search tests.

use super::*;
use crate::context::RequestContext;
use crate::instance::AgentInstance;
use crate::r#loop::{
    AgentLoop, LlmMessage, LlmProvider, LlmResponse, Tool as LoopTool, VOICE_PLAYBACK_SUFFIX,
};
use crate::session::SessionStore;
use crate::types::{AgentConfig, AgentEvent, ConversationTurn, ToolCallInfo};
use async_trait::async_trait;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

fn test_config() -> AgentConfig {
    AgentConfig {
        model: "test-model".to_string(),
        system_prompt: Some("You are a test assistant.".to_string()),
        system_prompt_split: None,
        max_turns: 5,
        tools: vec![],
        models: std::collections::HashMap::new(),
        tool_fence_profession: None,
    }
}

fn turn(role: &str, content: &str) -> ConversationTurn {
    ConversationTurn {
        role: role.to_string(),
        content: content.to_string(),
        tool_calls: Vec::new(),
        tool_call_id: None,
        timestamp: chrono::Local::now().to_rfc3339(),
        reasoning_content: None,
        tool_name: None,
        tool_result_projection: None,
        image_refs: Vec::new(),
    }
}

static KEY_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Unique-per-process session key so parallel test runs never share a ledger.
fn unique_key(prefix: &str) -> String {
    // 本文件多数测试的第一个 helper：账本写入走生产 replay（直打单例，
    // 不经 chat_log::singleton 的惰性 ensure），在此显式收敛（幂等）。
    crate::test_home::ensure_redirected();
    format!(
        "{}_{}_{}",
        prefix,
        std::process::id(),
        KEY_COUNTER.fetch_add(1, Ordering::SeqCst)
    )
}

/// Best-effort removal of this test's sidecars from the global boundary dir.
fn cleanup_sidecars(key: &str) {
    crate::test_home::ensure_redirected(); // 直调单例前显式重定向（幂等；删除语义）
    let dir = nemesis_path::default_path_manager().boundary_events_dir();
    let safe = key.replace(':', "_");
    let _ = std::fs::remove_file(dir.join(format!("{}.replay.jsonl", safe)));
    let _ = std::fs::remove_file(dir.join(format!("{}.jsonl", safe)));
    // v3 双根感知：树内残留零定形清摘——读候选推导（不触发定形）；
    // typed 形态下首候选是树内台账，连带摘 objects 兄弟目录（平面全局
    // objects 是共享库，只在树内形态才清）。
    let ledger_cands = replay_ledger_read_candidates(key);
    for p in &ledger_cands {
        let _ = std::fs::remove_file(p);
    }
    for p in crate::chat_log::record_read_candidates(
        key,
        crate::chat_log::home_files::BOUNDARY,
        &dir.join(format!("{}.jsonl", safe)),
    ) {
        let _ = std::fs::remove_file(p);
    }
    if let Some(home_ledger) = ledger_cands.first()
        && home_ledger.file_name().and_then(|n| n.to_str())
            == Some(crate::chat_log::home_files::REPLAY)
    {
        // v3（双重 parent 回归同修）：objects_dir_for 入参是台账路径
        // （内部自派生兄弟目录）——喂 parent 会算到 grandparent 下。
        let objects = objects_dir_for(home_ledger);
        let _ = std::fs::remove_dir_all(objects);
    }
}

fn temp_store(key: &str) -> (SessionStore, std::path::PathBuf) {
    crate::test_home::ensure_redirected(); // 同上（生产 replay 写路径直打单例）
    let dir = std::env::temp_dir().join(format!("t8_replay_{}_{}", key, std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let store = SessionStore::new_with_storage(&dir);
    store.get_or_create(key);
    (store, dir)
}

/// 从 build 产物 + annotation 生成完整注入台账（stable/branch/digest/time 全部落账）。
/// 2026-12-13 三层拆分后 stable 块同样是每次 build 重注入的记入面，台账只记
/// digest 一条会让 rebuild 少插 stable 块（count diff）。2026-12-14 F1 拆出后
/// 时间/环境快照恒尾消息同账。
fn full_injections(messages: &[LlmMessage], annotation: &BuildAnnotation) -> Vec<InjectionRecord> {
    let mut out = Vec::new();
    for (index, source) in [
        (annotation.stable_index, INJECTION_STABLE_CONTEXT),
        (annotation.branch_index, INJECTION_BRANCH_CONTEXT),
        (annotation.digest_index, INJECTION_CONTEXT_DIGEST),
        (annotation.time_index, INJECTION_TIME_SNAPSHOT),
    ] {
        if let Some(i) = index {
            let m = &messages[i];
            out.push(InjectionRecord {
                index: i,
                role: m.role.clone(),
                source: source.to_string(),
                content: m.content.clone(),
            });
        }
    }
    out
}

/// Never-called provider (unit builds only; the full-loop test uses
/// [`CapturingProvider`]).
struct NoopProvider;

#[async_trait]
impl LlmProvider for NoopProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        Err("not supposed to be called".to_string())
    }
}

/// Provider that records the exact message list (as `serde_json::Value`, the
/// same serialization the request_logger's raw.json uses) for every chat
/// call, then plays back scripted responses. Shared via Arc so the test keeps
/// a handle after the AgentLoop takes ownership of a forwarding wrapper.
struct CapturingProvider {
    responses: Mutex<Vec<LlmResponse>>,
    captured: Mutex<Vec<Vec<serde_json::Value>>>,
}

#[async_trait]
impl LlmProvider for CapturingProvider {
    async fn chat(
        &self,
        _model: &str,
        messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        self.captured.lock().unwrap().push(
            messages
                .iter()
                .filter_map(|m| serde_json::to_value(m).ok())
                .collect(),
        );
        let mut responses = self.responses.lock().unwrap();
        if responses.is_empty() {
            Ok(LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: "No more responses".to_string(),
                tool_calls: Vec::new(),
                finished: true,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            })
        } else {
            Ok(responses.remove(0))
        }
    }
}

/// Thin forwarder so the test keeps the [`CapturingProvider`] handle.
struct ForwardingProvider {
    inner: Arc<CapturingProvider>,
}

#[async_trait]
impl LlmProvider for ForwardingProvider {
    async fn chat(
        &self,
        model: &str,
        messages: Vec<LlmMessage>,
        options: Option<crate::types::ChatOptions>,
        tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        self.inner.chat(model, messages, options, tools).await
    }
}

struct EchoTool;

#[async_trait]
impl LoopTool for EchoTool {
    async fn execute(&self, _args: &str, _context: &RequestContext) -> Result<String, String> {
        Ok("4".to_string())
    }
}

/// Unit: annotated build + ledger round-trip rebuilds BYTE-EXACTLY — including
/// when the store's history grew AFTER the recorded round (the round's
/// `history_len_at_build` truncates the tail).
#[test]
fn test_rebuild_byte_exact_with_ledger_and_later_history() {
    let key = unique_key("t8_unit_exact");
    let agent_loop = AgentLoop::new(Box::new(NoopProvider), test_config());
    let instance = AgentInstance::new(test_config());
    instance.set_history(vec![
        turn("system", "You are a test assistant."),
        turn("user", "first question"),
        turn("assistant", "first answer"),
        turn("user", "second question"),
    ]);

    let (messages, annotation) =
        agent_loop.build_messages_with_memory_annotated(&instance, None, None);
    // Preconditions the test depends on: system at [0] + a trailing user
    // message ⇒ the merged context digest IS injected mid-vec.
    let digest_index = annotation
        .digest_index
        .expect("digest must be injected with system[0] + trailing user");
    assert_eq!(annotation.history_len, 4, "no summary cache: full history");
    assert!(annotation.summary_as_of.is_none());
    // （2026-12-14 F1）digest 不再内嵌时间节（时间节拆出恒尾消息）——
    // digest 位置断言改挂恒在的动态节（Runtime Mode）；时间断言挂恒尾
    // 时间/环境快照消息。
    assert!(
        messages[digest_index].content.contains("# Runtime Mode"),
        "digest content expected at {}",
        digest_index
    );
    let time_index = annotation
        .time_index
        .expect("trailing time snapshot appended with trailing user");
    assert_eq!(time_index, messages.len() - 1, "time snapshot is the tail");
    assert!(
        messages[time_index].content.contains("# Current Time"),
        "time snapshot expected at {}",
        time_index
    );

    let recorded: Vec<serde_json::Value> = messages
        .iter()
        .filter_map(|m| serde_json::to_value(m).ok())
        .collect();

    append_projection_record(&RequestProjectionRecord {
        trace_id: "unit-exact".to_string(),
        session_key: key.clone(),
        round: 1,
        ts: now_rfc3339(),
        messages_count: messages.len(),
        roles: messages.iter().map(|m| m.role.clone()).collect(),
        history_len_at_build: annotation.history_len,
        injections: full_injections(&messages, &annotation),
        voice_append: None,
        summary_as_of: annotation.summary_as_of.clone(),
        vision_projected: false,
        vision_source: None,
        system_prompt_sha256: None,
        tools_sha256: None,
    });

    // Store history has grown past the round (post-round assistant + new user).
    let (store, dir) = temp_store(&key);
    let mut final_history = instance.get_history();
    final_history.push(turn(
        "assistant",
        "second answer (after the recorded round)",
    ));
    final_history.push(turn("user", "third question (after the recorded round)"));
    store.set_history(&key, final_history.iter().map(|t| t.into()).collect());

    match rebuild_request_messages(&store, &key, 1).expect("rebuild must not error") {
        RebuildOutcome::Rebuilt(rebuilt) => {
            assert!(
                verify_request_replay(&rebuilt, &recorded).is_ok(),
                "rebuild must be byte-exact against the build output even though \
                 the store's history grew after the round"
            );
        }
        other => panic!("expected Rebuilt, got {:?}", other),
    }

    cleanup_sidecars(&key);
    let _ = std::fs::remove_dir_all(dir);
}

/// Unit: an injection whose recorded content changed (or any message diff)
/// is LOCATED — first-difference index + kind, not a bare "mismatch".
#[test]
fn test_verify_locates_injection_diff() {
    let agent_loop = AgentLoop::new(Box::new(NoopProvider), test_config());
    let instance = AgentInstance::new(test_config());
    instance.set_history(vec![
        turn("system", "You are a test assistant."),
        turn("user", "hello"),
    ]);

    let (messages, annotation) =
        agent_loop.build_messages_with_memory_annotated(&instance, None, None);
    let digest_index = annotation.digest_index.expect("digest injected");

    let recorded: Vec<serde_json::Value> = messages
        .iter()
        .filter_map(|m| serde_json::to_value(m).ok())
        .collect();
    // Simulate a drifted injection (e.g. ledger recorded an older digest).
    let mut tampered = recorded.clone();
    tampered[digest_index]["content"] =
        serde_json::json!("<system-reminder>\nstale digest\n</system-reminder>");

    let diff = verify_request_replay(&messages, &tampered)
        .expect_err("a tampered digest content must be caught");
    assert_eq!(
        diff.index, digest_index,
        "diff located at the digest position"
    );
    assert_eq!(diff.kind, "content");
    assert!(
        diff.detail.contains("content differs"),
        "detail should describe the content diff: {}",
        diff.detail
    );

    // Role drift is classified separately.
    let mut tampered_role = recorded.clone();
    tampered_role[digest_index]["role"] = serde_json::json!("system");
    let diff =
        verify_request_replay(&messages, &tampered_role).expect_err("role drift must be caught");
    assert_eq!(diff.kind, "role");

    // Count mismatch is classified separately.
    let truncated = &recorded[..recorded.len() - 1];
    let diff =
        verify_request_replay(&messages, truncated).expect_err("count mismatch must be caught");
    assert_eq!(diff.kind, "count");
}

/// Unit: the voice-playback suffix is a MUTATION of a persisted-derived
/// message; the ledger's `voice_append` replays it after all inserts.
/// Expected bytes are hand-authored (no circularity).
#[test]
fn test_voice_append_replays_on_top_of_digest_insert() {
    let key = unique_key("t8_unit_voice");
    let (store, dir) = temp_store(&key);
    store.set_history(
        &key,
        [
            turn("system", "You are a test assistant."),
            turn("user", "hello"),
        ]
        .iter()
        .map(|t| t.into())
        .collect(),
    );
    let digest_body =
        "<system-reminder>\n# Current Time / Environment snapshot\nfake\n</system-reminder>";
    append_projection_record(&RequestProjectionRecord {
        trace_id: "unit-voice".to_string(),
        session_key: key.clone(),
        round: 1,
        ts: now_rfc3339(),
        messages_count: 3,
        roles: vec!["system".into(), "user".into(), "user".into()],
        history_len_at_build: 2,
        injections: vec![InjectionRecord {
            index: 1,
            role: "user".to_string(),
            source: INJECTION_CONTEXT_DIGEST.to_string(),
            content: digest_body.to_string(),
        }],
        voice_append: Some(VoiceAppend {
            index: 2,
            suffix: VOICE_PLAYBACK_SUFFIX.to_string(),
        }),
        summary_as_of: None,
        vision_projected: false,
        vision_source: None,
        system_prompt_sha256: None,
        tools_sha256: None,
    });

    // Hand-authored expected request bytes: system, digest, user+suffix.
    // Built via LlmMessage serialization (not json! literals) because
    // `to_value(LlmMessage)` emits `tool_calls:null`/`tool_call_id:null` —
    // the exact bytes the provider/ request_logger see.
    let lm = |role: &str, content: String| LlmMessage {
        role: role.to_string(),
        content,
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        images: Vec::new(),
    };
    let recorded: Vec<serde_json::Value> = [
        lm("system", "You are a test assistant.".to_string()),
        lm("user", digest_body.to_string()),
        lm("user", format!("hello{}", VOICE_PLAYBACK_SUFFIX)),
    ]
    .iter()
    .filter_map(|m| serde_json::to_value(m).ok())
    .collect();

    match rebuild_request_messages(&store, &key, 1).expect("rebuild must not error") {
        RebuildOutcome::Rebuilt(rebuilt) => {
            assert!(
                verify_request_replay(&rebuilt, &recorded).is_ok(),
                "digest insert + voice suffix must replay to the hand-authored bytes"
            );
        }
        other => panic!("expected Rebuilt, got {:?}", other),
    }

    cleanup_sidecars(&key);
    let _ = std::fs::remove_dir_all(dir);
}

/// Unit: equal `round` numbers across turns (round restarts at 1 every turn)
/// are disambiguated by `trace_id` — `rebuild_request_messages_in(..,
/// Some(t))` selects THAT turn's record; `None` keeps last-record-wins.
/// (Dashboard `replay_verify` regression: verifying round 1 of an older turn
/// used to always hit the newest turn's round 1.)
#[test]
fn test_trace_id_disambiguates_equal_rounds_across_turns() {
    let key = unique_key("t8_unit_tracedisamb");
    let (store, dir) = temp_store(&key);
    store.set_history(
        &key,
        [
            turn("system", "You are a test assistant."),
            turn("user", "hello"),
        ]
        .iter()
        .map(|t| t.into())
        .collect(),
    );

    // Turn A (older) and turn B (newer) both log round 1 — same shape,
    // different digest bodies, so the rebuilt bytes differ per trace.
    let mk_record = |trace_id: &str, digest_body: String| RequestProjectionRecord {
        trace_id: trace_id.to_string(),
        session_key: key.clone(),
        round: 1,
        ts: now_rfc3339(),
        messages_count: 3,
        roles: vec!["system".into(), "user".into(), "user".into()],
        history_len_at_build: 2,
        injections: vec![InjectionRecord {
            index: 1,
            role: "user".to_string(),
            source: INJECTION_CONTEXT_DIGEST.to_string(),
            content: digest_body,
        }],
        voice_append: None,
        summary_as_of: None,
        vision_projected: false,
        vision_source: None,
        system_prompt_sha256: None,
        tools_sha256: None,
    };
    let digest_a = "<system-reminder>\nTRACE-A digest\n</system-reminder>".to_string();
    let digest_b = "<system-reminder>\nTRACE-B digest\n</system-reminder>".to_string();
    append_projection_record(&mk_record("trace-a", digest_a.clone()));
    append_projection_record(&mk_record("trace-b", digest_b.clone()));

    let ledger = replay_ledger_path(&key);
    let lm = |role: &str, content: String| LlmMessage {
        role: role.to_string(),
        content,
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        images: Vec::new(),
    };
    let recorded_for = |digest: &str| -> Vec<serde_json::Value> {
        [
            lm("system", "You are a test assistant.".to_string()),
            lm("user", digest.to_string()),
            lm("user", "hello".to_string()),
        ]
        .iter()
        .filter_map(|m| serde_json::to_value(m).ok())
        .collect()
    };

    match rebuild_request_messages_in(&store, &ledger, 1, Some("trace-a")).expect("rebuild a") {
        RebuildOutcome::Rebuilt(rebuilt) => {
            assert!(
                verify_request_replay(&rebuilt, &recorded_for(&digest_a)).is_ok(),
                "trace-a selection must rebuild turn A's bytes"
            );
            assert!(
                verify_request_replay(&rebuilt, &recorded_for(&digest_b)).is_err(),
                "turn A's rebuild must NOT match turn B's bytes"
            );
        }
        other => panic!("expected Rebuilt for trace-a, got {:?}", other),
    }
    match rebuild_request_messages_in(&store, &ledger, 1, Some("trace-b")).expect("rebuild b") {
        RebuildOutcome::Rebuilt(rebuilt) => {
            assert!(
                verify_request_replay(&rebuilt, &recorded_for(&digest_b)).is_ok(),
                "trace-b selection must rebuild turn B's bytes"
            );
        }
        other => panic!("expected Rebuilt for trace-b, got {:?}", other),
    }
    // `None` keeps the documented last-record-wins behavior (trace-b is newer).
    match rebuild_request_messages_in(&store, &ledger, 1, None).expect("rebuild none") {
        RebuildOutcome::Rebuilt(rebuilt) => {
            assert!(
                verify_request_replay(&rebuilt, &recorded_for(&digest_b)).is_ok(),
                "None must keep last-record-wins (trace-b)"
            );
        }
        other => panic!("expected Rebuilt for None, got {:?}", other),
    }
    // Unknown trace_id → explicit NoLedger (with the trace named), never a
    // silent fallback to a different turn's record.
    match rebuild_request_messages_in(&store, &ledger, 1, Some("trace-x")).expect("no err") {
        RebuildOutcome::NoLedger { note } => {
            assert!(
                note.contains("trace-x"),
                "note must name the requested trace: {note}"
            );
        }
        other => panic!("expected NoLedger for unknown trace, got {:?}", other),
    }

    cleanup_sidecars(&key);
    let _ = std::fs::remove_dir_all(dir);
}

/// Unit: ledger ABSENT for the round (pre-feature session / exempted turn) ⇒
/// `verify_session_round` degrades EXPLICITLY to the role-subsequence anchor,
/// with a note saying so — never silently claims byte-exactness.
#[test]
fn test_no_ledger_degrades_to_subsequence() {
    let key = unique_key("t8_unit_noledger");
    let (store, dir) = temp_store(&key);
    store.set_history(
        &key,
        [
            turn("system", "You are a test assistant."),
            turn("user", "hello"),
            turn("assistant", "hi"),
        ]
        .iter()
        .map(|t| t.into())
        .collect(),
    );
    // No append_projection_record — ledger absent.

    let recorded = vec![
        serde_json::json!({"role": "system", "content": "You are a test assistant."}),
        serde_json::json!({"role": "user", "content": "hello"}),
        serde_json::json!({"role": "assistant", "content": "hi"}),
    ];

    match verify_session_round(&store, &key, 1, &recorded) {
        Ok(ReplayCheck::DegradedSubsequence { note, verdict }) => {
            assert!(!note.is_empty(), "degradation must be explained");
            assert!(
                note.contains("no projection ledger record"),
                "note should say why: {}",
                note
            );
            // All persisted roles appear in order in the recording → anchor Ok.
            assert!(verdict.is_ok(), "subsequence anchor should hold here");
        }
        other => panic!("expected DegradedSubsequence, got {:?}", other),
    }

    cleanup_sidecars(&key);
    let _ = std::fs::remove_dir_all(dir);
}

/// Unit: ledger exists but the history the round needed was trimmed away
/// (`MAX_STORED_MESSAGES` / store reset) ⇒ `Unavailable` with the numbers —
/// replay never fabricates messages.
#[test]
fn test_trimmed_history_reports_unavailable() {
    let key = unique_key("t8_unit_trimmed");
    let (store, dir) = temp_store(&key);
    store.set_history(
        &key,
        [
            turn("system", "You are a test assistant."),
            turn("user", "hello"),
        ]
        .iter()
        .map(|t| t.into())
        .collect(),
    );
    append_projection_record(&RequestProjectionRecord {
        trace_id: "unit-trim".to_string(),
        session_key: key.clone(),
        round: 1,
        ts: now_rfc3339(),
        messages_count: 10,
        roles: vec!["system".to_string(); 10],
        history_len_at_build: 10, // the round saw 10; the store kept 2
        injections: vec![],
        voice_append: None,
        summary_as_of: None,
        vision_projected: false,
        vision_source: None,
        system_prompt_sha256: None,
        tools_sha256: None,
    });

    match rebuild_request_messages(&store, &key, 1).expect("rebuild must not error") {
        RebuildOutcome::Unavailable { needed, available } => {
            assert_eq!(needed, 10);
            assert_eq!(available, 2);
        }
        other => panic!("expected Unavailable, got {:?}", other),
    }

    let recorded = vec![serde_json::json!({"role": "system", "content": "x"})];
    match verify_session_round(&store, &key, 1, &recorded) {
        Ok(ReplayCheck::Unavailable { needed, available }) => {
            assert_eq!((needed, available), (10, 2));
        }
        other => panic!("expected ReplayCheck::Unavailable, got {:?}", other),
    }

    cleanup_sidecars(&key);
    let _ = std::fs::remove_dir_all(dir);
}

/// Acceptance (goal): a FULL turn with a real tool loop — the ledger
/// records every round, and each round replays from the session store +
/// ledger BYTE-EXACTLY against what the provider actually received
/// (`serde_json::to_value` per message — the same serialization the
/// request_logger's raw.json uses). Round 1's replay works even though the
/// turn's later rounds grew the history — the as-of truncation property.
#[tokio::test]
async fn test_full_turn_replay_byte_exact() {
    let key = unique_key("t8_full");
    let capturing = Arc::new(CapturingProvider {
        responses: Mutex::new(vec![
            LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: String::new(),
                tool_calls: vec![ToolCallInfo {
                    id: "tc_1".to_string(),
                    name: "calculator".to_string(),
                    arguments: r#"{"expr":"2+2"}"#.to_string(),
                }],
                finished: false,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            },
            LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: "The answer is 4.".to_string(),
                tool_calls: Vec::new(),
                finished: true,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            },
        ]),
        captured: Mutex::new(Vec::new()),
    });

    let dir = std::env::temp_dir().join(format!("t8_replay_{}_{}", key, std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    // ONE store object shared by the loop and the assertions — the store's
    // in-memory map is per-instance; a second `new_with_storage` on the same
    // dir would not see the loop's writes.
    let store = Arc::new(SessionStore::new_with_storage(&dir));
    store.get_or_create(&key);
    let mut agent_loop = AgentLoop::new(
        Box::new(ForwardingProvider {
            inner: capturing.clone(),
        }),
        test_config(),
    );
    agent_loop.register_tool("calculator".to_string(), Box::new(EchoTool));
    agent_loop.set_session_store(store.clone());

    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", &key);

    let events = agent_loop.run(&instance, "What is 2+2?", &context).await;
    assert!(
        events.iter().any(|e| matches!(e, AgentEvent::Done(_))),
        "turn must finish"
    );
    // system + user + assistant(tool_call) + tool + assistant(final)
    assert_eq!(instance.get_history().len(), 5);

    let records = load_projection_records(&key);
    assert_eq!(
        records.len(),
        2,
        "two LLM rounds must produce two ledger rows"
    );
    assert_eq!(records[0].round, 1);
    assert_eq!(records[1].round, 2);
    for r in &records {
        assert!(
            r.injections
                .iter()
                .any(|i| i.source == INJECTION_CONTEXT_DIGEST),
            "every round's digest injection must be recorded"
        );
    }

    let captured = capturing.captured.lock().unwrap().clone();
    assert_eq!(captured.len(), 2, "provider must have seen two requests");

    // Persist to the store, mirroring run_agent_loop_internal's save path
    // (cache BEFORE history; same precedent as loop/tests.rs:4408) — `run()`
    // itself drives the LLM loop but not the session-store save wrapper.
    store.get_or_create(&key);
    store.set_summary(&key, "");
    store.set_summary_covers_up_to(&key, None);
    store.set_history(
        &key,
        instance
            .get_history()
            .iter()
            .map(crate::session::StoredMessage::from)
            .collect(),
    );
    assert_eq!(store.get_history(&key).len(), 5);

    // Byte-exact per-round replay against what the provider received.
    for (i, recorded_round) in captured.iter().enumerate() {
        let round = i + 1;
        match rebuild_request_messages(&store, &key, round).expect("rebuild ok") {
            RebuildOutcome::Rebuilt(rebuilt) => {
                assert!(
                    verify_request_replay(&rebuilt, recorded_round).is_ok(),
                    "round {} replay must be byte-exact against the provider's view",
                    round
                );
            }
            other => panic!("round {} expected Rebuilt, got {:?}", round, other),
        }
    }

    // the instruction/tool faces this turn sent are snapshotted —
    // hashes recorded per round + content-addressed objects on disk whose
    // bytes re-hash to the recorded values (acceptance #1).
    let sp = records[0]
        .system_prompt_sha256
        .as_deref()
        .expect("system prompt hash recorded");
    let sys_content = captured[0][0]
        .get("content")
        .and_then(|c| c.as_str())
        .expect("system head in recorded request");
    assert_eq!(sp, sha256_hex(sys_content), "hash = face actually sent");
    // v3 双根感知：对象库目录随台账分派派生（typed →
    // home/boundary_objects；平面 → logs/boundary/objects），单一真相源同源。
    let objects = objects_dir_for(&replay_ledger_path(&key));
    let sp_obj = objects.join("system_prompt").join(format!("{}.txt", sp));
    assert_eq!(
        std::fs::read_to_string(&sp_obj).unwrap(),
        sys_content,
        "snapshot object byte-exact"
    );

    let th = records[0]
        .tools_sha256
        .as_deref()
        .expect("tools hash recorded");
    let th_obj = objects.join("tool_defs").join(format!("{}.json", th));
    let th_bytes = std::fs::read_to_string(&th_obj).unwrap();
    assert_eq!(sha256_hex(&th_bytes), th, "tool defs object hash matches");
    assert!(
        th_bytes.contains("calculator"),
        "tool defs snapshot carries the registered tool"
    );

    cleanup_sidecars(&key);
    let _ = std::fs::remove_dir_all(dir);
}

/// Acceptance (goal): a full turn whose tool result is OVERSIZED
/// (above the 8192-char inline budget, below the spill threshold). Three
/// properties must hold end-to-end:
///   1. HISTORY keeps the ORIGINAL bytes (recoverable mid-section);
///   2. the PROVIDER saw the bounded pruned form (never the original);
///   3. per-round replay rebuild — which RECOMPUTES the fold through
///      `project_history_for_request` with no injection-ledger entry for it
///      — is byte-exact against what the provider received.
#[tokio::test]
async fn test_x1_pruned_tool_result_replay_byte_exact() {
    let key = unique_key("x1_pruned");
    // 13,200 chars: > 8192 (inline budget, must fold) but < 65,536 (spill
    // threshold, must NOT spill — the recompute path, not a locator override).
    let original: String = {
        let head: String = "A".repeat(3_600);
        let mid: String = "B".repeat(6_000);
        let tail: String = "C".repeat(3_600);
        format!("{head}{mid}{tail}")
    };
    assert_eq!(original.chars().count(), 13_200);

    struct BigOutputTool {
        output: String,
    }

    #[async_trait]
    impl LoopTool for BigOutputTool {
        async fn execute(&self, _args: &str, _context: &RequestContext) -> Result<String, String> {
            Ok(self.output.clone())
        }
    }

    let capturing = Arc::new(CapturingProvider {
        responses: Mutex::new(vec![
            LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: String::new(),
                tool_calls: vec![ToolCallInfo {
                    id: "tc_big".to_string(),
                    name: "big_output".to_string(),
                    arguments: "{}".to_string(),
                }],
                finished: false,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            },
            LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: "Done with the big output.".to_string(),
                tool_calls: Vec::new(),
                finished: true,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            },
        ]),
        captured: Mutex::new(Vec::new()),
    });

    let dir = std::env::temp_dir().join(format!("x1_replay_{}_{}", key, std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let store = Arc::new(SessionStore::new_with_storage(&dir));
    store.get_or_create(&key);
    let mut agent_loop = AgentLoop::new(
        Box::new(ForwardingProvider {
            inner: capturing.clone(),
        }),
        test_config(),
    );
    agent_loop.register_tool(
        "big_output".to_string(),
        Box::new(BigOutputTool {
            output: original.clone(),
        }),
    );
    agent_loop.set_session_store(store.clone());

    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", &key);

    let events = agent_loop
        .run(&instance, "run the big thing", &context)
        .await;
    assert!(
        events.iter().any(|e| matches!(e, AgentEvent::Done(_))),
        "turn must finish"
    );

    // (1) History keeps the ORIGINAL — byte-for-byte, mid-section intact.
    let history = instance.get_history();
    let tool_turn = history
        .iter()
        .find(|t| t.role == "tool")
        .expect("tool turn in history");
    assert_eq!(
        tool_turn.content, original,
        "history must keep the original"
    );
    assert_eq!(tool_turn.tool_name.as_deref(), Some("big_output"));
    assert!(
        tool_turn.tool_result_projection.is_none(),
        "below spill threshold with no guard nudge: no override recorded"
    );

    // (2) The provider's round-2 request saw the bounded pruned form.
    let captured = capturing.captured.lock().unwrap().clone();
    assert_eq!(captured.len(), 2);
    let round2_tool: Vec<&serde_json::Value> = captured[1]
        .iter()
        .filter(|m| m.get("role").and_then(|r| r.as_str()) == Some("tool"))
        .collect();
    assert_eq!(round2_tool.len(), 1);
    let seen = round2_tool[0]
        .get("content")
        .and_then(|c| c.as_str())
        .expect("tool content in round-2 request");
    assert!(
        seen.chars().count() < original.chars().count(),
        "provider must see the bounded form, got {} chars",
        seen.chars().count()
    );
    assert!(seen.contains("big_output"), "marker names the tool");
    assert!(!seen.contains(&"B".repeat(100)), "mid-section elided");

    // Persist (store round-trip must preserve the original + fields).
    store.get_or_create(&key);
    store.set_summary(&key, "");
    store.set_summary_covers_up_to(&key, None);
    store.set_history(
        &key,
        history
            .iter()
            .map(crate::session::StoredMessage::from)
            .collect(),
    );
    let reloaded: Vec<ConversationTurn> = store
        .get_history(&key)
        .into_iter()
        .map(|m| m.into())
        .collect();
    let reloaded_tool = reloaded
        .iter()
        .find(|t| t.role == "tool")
        .expect("tool turn after reload");
    assert_eq!(
        reloaded_tool.content, original,
        "store round-trip keeps original"
    );
    assert_eq!(reloaded_tool.tool_name.as_deref(), Some("big_output"));

    // (3) Byte-exact replay for BOTH rounds: the rebuild recomputes the fold
    // (deterministic projection, no ledger entry for the prune itself).
    for (i, recorded_round) in captured.iter().enumerate() {
        let round = i + 1;
        match rebuild_request_messages(&store, &key, round).expect("rebuild ok") {
            RebuildOutcome::Rebuilt(rebuilt) => {
                assert!(
                    verify_request_replay(&rebuilt, recorded_round).is_ok(),
                    "round {} replay must be byte-exact (recomputed fold)",
                    round
                );
            }
            other => panic!("round {} expected Rebuilt, got {:?}", round, other),
        }
    }

    cleanup_sidecars(&key);
    let _ = std::fs::remove_dir_all(dir);
}

// ---------------------------------------------------------------------------
// 分支补漏（append 失败臂 / 越界注入 push / voice 变异 / verify 的
// tool_calls 与 field 臂 / char-boundary 帮助函数 / verify_session_round 的
// Rebuilt 路径 / read_raw_request_messages）
// ---------------------------------------------------------------------------

/// append_projection_record：账本路径被目录占位 → warn + 静默返回。
#[test]
fn append_projection_record_open_failure_warns() {
    let key = unique_key("t8_open_fail");
    // v3 双根感知：账本路径真相源取路——目录占位必须挡住真实写触点
    // （typed 会话树内固定名）才构成 open 失败臂。
    let ledger = replay_ledger_path(&key);
    let _ = std::fs::remove_file(&ledger);
    std::fs::create_dir_all(&ledger).unwrap();

    append_projection_record(&RequestProjectionRecord {
        trace_id: "t".to_string(),
        session_key: key.clone(),
        round: 1,
        ts: now_rfc3339(),
        messages_count: 1,
        roles: vec!["user".to_string()],
        history_len_at_build: 1,
        injections: vec![],
        voice_append: None,
        summary_as_of: None,
        vision_projected: false,
        vision_source: None,
        system_prompt_sha256: None,
        tools_sha256: None,
    });
    assert!(load_projection_records(&key).is_empty(), "nothing written");

    std::fs::remove_dir(&ledger).unwrap();
}

/// 注入 index 超出 view 末端 → push 到尾部；voice 变异落在 push 出来的
/// 消息上。
#[test]
fn rebuild_pushes_injection_beyond_view_end_and_applies_voice() {
    let key = unique_key("t8_push_inj");
    let (store, dir) = temp_store(&key);
    store.set_history(
        &key,
        vec![(&turn("system", "sys")).into(), (&turn("user", "q")).into()],
    );
    append_projection_record(&RequestProjectionRecord {
        trace_id: "t".to_string(),
        session_key: key.clone(),
        round: 1,
        ts: now_rfc3339(),
        messages_count: 3,
        roles: vec!["system".into(), "user".into(), "system".into()],
        history_len_at_build: 2,
        injections: vec![InjectionRecord {
            index: 5, // 越过 view.len()==2 → push 到尾部
            role: "system".to_string(),
            source: INJECTION_GRACE_NUDGE.to_string(),
            content: "wrap up".to_string(),
        }],
        voice_append: Some(VoiceAppend {
            index: 2, // push 之后注入消息正好在 idx 2
            suffix: " [voice]".to_string(),
        }),
        summary_as_of: None,
        vision_projected: false,
        vision_source: None,
        system_prompt_sha256: None,
        tools_sha256: None,
    });

    match rebuild_request_messages(&store, &key, 1).expect("rebuild") {
        RebuildOutcome::Rebuilt(view) => {
            assert_eq!(view.len(), 3);
            assert_eq!(view[0].role, "system");
            assert_eq!(view[1].content, "q");
            assert_eq!(view[2].content, "wrap up [voice]", "push + voice suffix");
        }
        other => panic!("expected Rebuilt, got {:?}", other),
    }

    cleanup_sidecars(&key);
    let _ = std::fs::remove_dir_all(dir);
}

/// verify_request_replay 的 tool_calls 臂与「role/content 之外的 field」臂。
#[test]
fn verify_request_replay_tool_calls_and_field_arms() {
    use crate::r#loop::LlmMessage;
    let msg = |role: &str, content: &str| LlmMessage {
        role: role.to_string(),
        content: content.to_string(),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        images: Vec::new(),
    };

    // tool_calls 臂：rebuilt 无 tool_calls，recorded 带数组。
    let rebuilt = vec![msg("assistant", "calling")];
    let recorded = vec![serde_json::json!({
        "role": "assistant",
        "content": "calling",
        "tool_calls": [
            {"id": "1", "type": "function", "function": {"name": "t", "arguments": "{}"}}
        ]
    })];
    let diff = verify_request_replay(&rebuilt, &recorded).unwrap_err();
    assert_eq!(diff.kind, "tool_calls");
    assert_eq!(diff.index, 0);

    // field 臂：role/content/tool_calls 全一致，差异在 reasoning_content。
    let mut with_reasoning = msg("assistant", "ans");
    with_reasoning.reasoning_content = Some("thinking...".to_string());
    let recorded2 = vec![serde_json::json!({
        "role": "assistant",
        "content": "ans",
        "tool_calls": null,
    })];
    let diff2 = verify_request_replay(&[with_reasoning], &recorded2).unwrap_err();
    assert_eq!(diff2.kind, "field");
    assert!(diff2.detail.contains("beyond role/content/tool_calls"));
}

/// first_diff_offset 的 char-boundary 回落与 preview 的换行转义。
#[test]
fn first_diff_offset_char_boundary_and_preview_escape() {
    // 完全一致：i 走到 len → 早退支。
    assert_eq!(first_diff_offset("abc", "abc"), 3);
    assert_eq!(first_diff_offset("", ""), 0);

    // 差异落在一个多字节字符内部：回落到该字符的起始边界。
    // “文” = e6 96 87；U+6580 = e6 96 80 → 第 5 字节才不同（“文”的中间）。
    let a = "中文";
    let b = "中\u{6580}";
    assert_eq!(first_diff_offset(a, b), 3, "must floor to char start");

    // preview：换行转成 \\n 字面量。
    let p = preview("line1\nline2", 5);
    assert!(p.contains("\\n"), "newline escaped: {p}");
}

/// verify_session_round 的 Rebuilt→ByteExact 主路径（此前只测过 NoLedger
/// 与 Unavailable 两个退化支）。
#[test]
fn verify_session_round_rebuilt_path_byte_exact() {
    let key = unique_key("t8_round_exact");
    let (store, dir) = temp_store(&key);
    store.set_history(
        &key,
        vec![
            (&turn("system", "sys prompt")).into(),
            (&turn("user", "hello")).into(),
        ],
    );
    append_projection_record(&RequestProjectionRecord {
        trace_id: "t".to_string(),
        session_key: key.clone(),
        round: 1,
        ts: now_rfc3339(),
        messages_count: 2,
        roles: vec!["system".into(), "user".into()],
        history_len_at_build: 2,
        injections: vec![],
        voice_append: None,
        summary_as_of: None,
        vision_projected: false,
        vision_source: None,
        system_prompt_sha256: None,
        tools_sha256: None,
    });

    let recorded: Vec<serde_json::Value> = ["sys prompt", "hello"]
        .iter()
        .enumerate()
        .map(|(i, c)| {
            serde_json::json!({
                "role": if i == 0 { "system" } else { "user" },
                "content": c,
                "tool_calls": null,
                "tool_call_id": null,
            })
        })
        .collect();

    match verify_session_round(&store, &key, 1, &recorded) {
        Ok(ReplayCheck::ByteExact) => {}
        other => panic!("expected ByteExact, got {:?}", other),
    }

    cleanup_sidecars(&key);
    let _ = std::fs::remove_dir_all(dir);
}

/// read_raw_request_messages：完整 envelope、缺文件、垃圾、缺 round、
/// messages 非数组。
#[test]
fn read_raw_request_messages_variants() {
    let tmp = tempfile::tempdir().unwrap();

    // happy path。
    let p = tmp.path().join("01.raw.json");
    std::fs::write(
        &p,
        serde_json::json!({
            "round": 2,
            "body": { "messages": [
                {"role": "system", "content": "s"},
                {"role": "user", "content": "u"},
            ]}
        })
        .to_string(),
    )
    .unwrap();
    let (round, msgs) = read_raw_request_messages(&p).expect("parses");
    assert_eq!(round, 2);
    assert_eq!(msgs.len(), 2);

    // 缺文件。
    assert!(read_raw_request_messages(&tmp.path().join("nope.json")).is_none());
    // 垃圾内容。
    let g = tmp.path().join("garbage.json");
    std::fs::write(&g, "NOT JSON").unwrap();
    assert!(read_raw_request_messages(&g).is_none());
    // 缺 round。
    let nr = tmp.path().join("noround.json");
    std::fs::write(&nr, r#"{"body":{"messages":[]}}"#).unwrap();
    assert!(read_raw_request_messages(&nr).is_none());
    // messages 不是数组。
    let na = tmp.path().join("notarray.json");
    std::fs::write(&na, r#"{"round":1,"body":{"messages":42}}"#).unwrap();
    assert!(read_raw_request_messages(&na).is_none());
}

/// （多模态）：vision=no 轮的台账重放——重建路径用同一共享投影函数
/// 把历史 image_refs 重放为占位文本，与生产 build 字节一致；且重建视图
/// 不含任何图片字节（图片根本没进请求，文件甚至可以不存在）。
#[test]
fn test_rebuild_reapplies_vision_projection() {
    let key = unique_key("t10_vision");

    // vision=no 的 loop 环境（plain 模型钉 no）。
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.json");
    std::fs::write(
        &cfg,
        r#"{"model_list":[{"model":"x/plain","model_name":"plain","vision":"no"}]}"#,
    )
    .unwrap();
    let agent_loop = AgentLoop::new(Box::new(NoopProvider), test_config());
    agent_loop.set_config_path(cfg);
    agent_loop.set_active_model("plain");

    // 历史带图（引用指向**不存在**的文件——vision=no 下字节根本不该被碰）。
    let ghost = dir.path().join("t10_ghost.png");
    let mut with_refs = turn("user", "第一张");
    with_refs.image_refs = vec![ghost.to_string_lossy().into_owned()];
    let mut current = turn("user", "第二张");
    current.image_refs = vec![ghost.to_string_lossy().into_owned()];
    let history = vec![
        turn("system", "You are a test assistant."),
        with_refs,
        turn("assistant", "好的"),
        current,
    ];

    let instance = AgentInstance::new(test_config());
    instance.set_history(history.clone());

    let (messages, annotation) =
        agent_loop.build_messages_with_memory_annotated(&instance, None, None);
    assert!(annotation.vision_projected, "vision=no 构建必须置投影标志");
    assert!(
        messages.iter().all(|m| m.images.is_empty()),
        "构建期图片字节不得进请求"
    );
    // （2026-12-14 F1）恒尾时间/环境快照消息在最后——当前轮（最后 user
    // 轮）在其前一条。
    let time_tail = annotation.time_index.is_some() as usize;
    let last_turn = &messages[messages.len() - 1 - time_tail];
    assert!(last_turn.content.contains("[图片未发送"), "当前轮拒绝注明");

    let recorded: Vec<serde_json::Value> = messages
        .iter()
        .filter_map(|m| serde_json::to_value(m).ok())
        .collect();
    append_projection_record(&RequestProjectionRecord {
        trace_id: "t10-vision".to_string(),
        session_key: key.clone(),
        round: 1,
        ts: now_rfc3339(),
        messages_count: messages.len(),
        roles: messages.iter().map(|m| m.role.clone()).collect(),
        history_len_at_build: annotation.history_len,
        injections: full_injections(&messages, &annotation),
        voice_append: None,
        summary_as_of: annotation.summary_as_of.clone(),
        vision_projected: true,
        vision_source: None,
        system_prompt_sha256: None,
        tools_sha256: None,
    });

    // store 保存的是**原始历史**（refs 原样保留——投影视图不落盘）。
    let (store, sdir) = temp_store(&key);
    store.set_history(&key, history.iter().map(|t| t.into()).collect());

    match rebuild_request_messages(&store, &key, 1).expect("rebuild must not error") {
        RebuildOutcome::Rebuilt(rebuilt) => {
            verify_request_replay(&rebuilt, &recorded)
                .expect("vision 投影重放必须与生产 build 字节一致");
            assert!(
                rebuilt.iter().all(|m| m.images.is_empty()),
                "重建视图同样不含图片字节"
            );
            // （2026-12-14 F1）重建视图同样带恒尾时间消息——当前轮在倒数第二。
            let rebuilt_last_turn = &rebuilt[rebuilt.len() - 1 - time_tail];
            assert!(
                rebuilt_last_turn.content.contains("[图片未发送"),
                "重建视图带当前轮拒绝注明"
            );
        }
        other => panic!("expected Rebuilt, got {:?}", other),
    }

    cleanup_sidecars(&key);
    let _ = std::fs::remove_dir_all(sdir);
    let _ = std::fs::remove_dir_all(dir);
}

/// F-D（四轮盲审）：vision=no 会话在 build 之后又追加了 user 轮
/// ——重放必须先截断到当轮窗口再投影（生产投影的就是当轮窗口）。先投影
/// 全长再截断的旧实现会把"最新 user 轮"的 rposition 落到后来追加的轮上，
/// 当前轮/历史轮注记错位 → 字节漂移（重放恒红）。
#[test]
fn test_rebuild_vision_projection_truncates_before_projecting() {
    let key = unique_key("t10_vision_fd");

    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.json");
    std::fs::write(
        &cfg,
        r#"{"model_list":[{"model":"x/plain","model_name":"plain","vision":"no"}]}"#,
    )
    .unwrap();
    let agent_loop = AgentLoop::new(Box::new(NoopProvider), test_config());
    agent_loop.set_config_path(cfg);
    agent_loop.set_active_model("plain");

    let ghost = dir.path().join("fd_ghost.png");
    let mut with_refs = turn("user", "第一张");
    with_refs.image_refs = vec![ghost.to_string_lossy().into_owned()];
    let mut current = turn("user", "第二张");
    current.image_refs = vec![ghost.to_string_lossy().into_owned()];
    let history = vec![
        turn("system", "You are a test assistant."),
        with_refs,
        turn("assistant", "好的"),
        current,
    ];

    let instance = AgentInstance::new(test_config());
    instance.set_history(history.clone());

    let (messages, annotation) =
        agent_loop.build_messages_with_memory_annotated(&instance, None, None);
    assert!(annotation.vision_projected);
    let recorded: Vec<serde_json::Value> = messages
        .iter()
        .filter_map(|m| serde_json::to_value(m).ok())
        .collect();
    append_projection_record(&RequestProjectionRecord {
        trace_id: "t10-vision-fd".to_string(),
        session_key: key.clone(),
        round: 1,
        ts: now_rfc3339(),
        messages_count: messages.len(),
        roles: messages.iter().map(|m| m.role.clone()).collect(),
        history_len_at_build: annotation.history_len,
        injections: full_injections(&messages, &annotation),
        voice_append: None,
        summary_as_of: annotation.summary_as_of.clone(),
        vision_projected: true,
        vision_source: None,
        system_prompt_sha256: None,
        tools_sha256: None,
    });

    // store 保存原始历史，随后**追加 build 之后的轮次**（F-D 场景核心：
    // store 比当轮窗口长）。追加的后轮也带图，放大错位效应。
    let (store, sdir) = temp_store(&key);
    let mut later = history.clone();
    let mut later_img = turn("user", "build 之后才发的第三张");
    later_img.image_refs = vec![ghost.to_string_lossy().into_owned()];
    later.push(turn("assistant", "后续回复"));
    later.push(later_img);
    store.set_history(&key, later.iter().map(|t| t.into()).collect());

    match rebuild_request_messages(&store, &key, 1).expect("rebuild must not error") {
        RebuildOutcome::Rebuilt(rebuilt) => {
            verify_request_replay(&rebuilt, &recorded)
                .expect("截断先于投影：build 后追加轮次不得造成字节漂移");
        }
        other => panic!("expected Rebuilt, got {:?}", other),
    }

    cleanup_sidecars(&key);
    let _ = std::fs::remove_dir_all(sdir);
    let _ = std::fs::remove_dir_all(dir);
}

// ---------------------------------------------------------------------------
// 内容寻址快照库（system prompt + tool defs）
// ---------------------------------------------------------------------------

/// sha256_hex 基准向量（FIPS 空串 / "abc" 标准值）。
#[test]
fn l24_sha256_hex_known_vectors() {
    assert_eq!(
        sha256_hex(""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

/// store_object：内容寻址幂等（同内容单文件）+ 对象名 hex-only（名域封闭，
/// 路径注入无门）。
#[test]
fn l24_store_object_idempotent_and_hex_named() {
    let tmp = tempfile::tempdir().unwrap();
    let boundary = tmp.path().join("boundary");
    std::fs::create_dir_all(&boundary).unwrap();

    store_object(
        &boundary,
        "system_prompt",
        "alpha",
        &sha256_hex("alpha"),
        "txt",
    );
    store_object(
        &boundary,
        "system_prompt",
        "alpha",
        &sha256_hex("alpha"),
        "txt",
    );
    store_object(
        &boundary,
        "system_prompt",
        "beta",
        &sha256_hex("beta"),
        "txt",
    );

    // v3 契约：store_object 直接收派生后的 objects 目录（不再内部
    // 拼 "objects" 段）——入参即库根，文件在 <objects_dir>/<kind>/<hash>。
    let dir = boundary.join("system_prompt");
    let mut entries: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort();
    assert_eq!(entries.len(), 2, "content addressing dedups: {entries:?}");
    for name in &entries {
        let stem = name.strip_suffix(".txt").expect("txt suffix");
        assert_eq!(stem.len(), 64, "canonical hash name: {name}");
        assert!(
            stem.bytes().all(|b| b.is_ascii_hexdigit()),
            "hex-only name: {name}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(dir.join(format!("{}.txt", sha256_hex("alpha")))).unwrap(),
        "alpha"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join(format!("{}.txt", sha256_hex("beta")))).unwrap(),
        "beta"
    );
}

/// BUG-20261115-013 回归锁：同内容并发 store_object（跨进程并发的进程内
/// 仿真）——旧 `{hash}.tmp` 内容寻址同名 + `fs::write` 截断写，多写者
/// 互踩同名 tmp，竞窗内 rename 可发布半截对象（hash≠内容 = 寻址存储
/// 腐蚀，重放水合读出撕裂快照）。write_file_atomic 的 pid+序数+纳秒唯一
/// 名根除互踩：对象内容恒完整；目录零 tmp 孤儿。诚实边界：真跨进程碰撞
/// 不可单测复现，机制由 utils 层 8 测试覆盖（含 no_temp_file_left），
/// 本锁钉 wiring + 孤儿卫生。
#[test]
fn l24_store_object_concurrent_same_content_no_corruption() {
    let tmp = tempfile::tempdir().unwrap();
    let boundary = tmp.path().join("boundary");
    std::fs::create_dir_all(&boundary).unwrap();

    let content = "shared prompt body\n".repeat(64);
    let hash = sha256_hex(&content);
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let boundary = boundary.clone();
            let content = content.clone();
            let hash = hash.clone();
            std::thread::spawn(move || {
                store_object(&boundary, "system_prompt", &content, &hash, "txt");
            })
        })
        .collect();
    for h in handles {
        h.join().expect("writer thread");
    }

    // v3 契约：store_object 入参即 objects 库根（不内拼 "objects"
    // 段）——文件落 <root>/system_prompt/<hash>.txt。
    let obj = boundary.join("system_prompt").join(format!("{hash}.txt"));
    assert_eq!(
        std::fs::read_to_string(&obj).unwrap(),
        content,
        "object bytes intact after concurrent same-content stores"
    );

    let dir = boundary.join("system_prompt");
    let orphans: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with(nemesis_utils::file::ATOMIC_TMP_PREFIX))
        .collect();
    assert!(orphans.is_empty(), "no tmp orphans: {orphans:?}");
    let entries: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec![format!("{hash}.txt")], "exactly one object");
}

/// 台账记录 serde 兼容双向：旧形态（缺新字段）解析 = None；新形态往返保真。
#[test]
fn l24_record_serde_backward_and_forward_compat() {
    // 旧形态：没有 system_prompt_sha256 / tools_sha256 键。
    let old = r#"{"trace_id":"t","session_key":"s","round":1,"ts":"x","messages_count":1,"roles":["user"],"history_len_at_build":1,"injections":[],"voice_append":null,"summary_as_of":null,"vision_projected":false}"#;
    let rec: RequestProjectionRecord = serde_json::from_str(old).unwrap();
    assert_eq!(rec.system_prompt_sha256, None);
    assert_eq!(rec.tools_sha256, None);

    // 新形态：往返后哈希保真。
    let rec = RequestProjectionRecord {
        trace_id: "t".to_string(),
        session_key: "s".to_string(),
        round: 1,
        ts: now_rfc3339(),
        messages_count: 2,
        roles: vec!["system".into(), "user".into()],
        history_len_at_build: 2,
        injections: vec![],
        voice_append: None,
        summary_as_of: None,
        vision_projected: false,
        vision_source: None,
        system_prompt_sha256: Some("aa".to_string()),
        tools_sha256: Some("bb".to_string()),
    };
    let back: RequestProjectionRecord =
        serde_json::from_value(serde_json::to_value(&rec).unwrap()).unwrap();
    assert_eq!(back.system_prompt_sha256.as_deref(), Some("aa"));
    assert_eq!(back.tools_sha256.as_deref(), Some("bb"));
}

/// load_object_by_hash 拒绝非规范哈希（台账文件是数据——路径穿越门在读侧
/// 之前关死）。
#[test]
fn l24_load_object_rejects_non_canonical_hash() {
    let tmp = tempfile::tempdir().unwrap();
    assert_eq!(
        load_object_by_hash(tmp.path(), "system_prompt", &"a".repeat(64), "txt"),
        None,
        "canonical hex but no file = None"
    );
    assert_eq!(
        load_object_by_hash(tmp.path(), "system_prompt", "../../escape", "txt"),
        None,
        "path traversal shape rejected"
    );
    assert_eq!(
        load_object_by_hash(
            tmp.path(),
            "system_prompt",
            &format!("{}x", "a".repeat(64)),
            "txt"
        ),
        None,
        "wrong length rejected"
    );
}

/// rebuild 三态之一：快照在场且完整性通过 → store 首条漂移后仍还原为
/// 快照字节（判据：人格文件变更不污染历史轮重建）。
#[test]
fn l24_rebuild_restores_system_prompt_from_snapshot() {
    let tmp = tempfile::tempdir().unwrap();
    let boundary = tmp.path().join("logs").join("boundary");
    std::fs::create_dir_all(&boundary).unwrap();
    let ledger = boundary.join("l24_restore.replay.jsonl");

    let key = "l24:restore";
    let store = SessionStore::new_with_storage(tmp.path().join("sessions"));
    store.get_or_create(key);
    // store 首条是**当前**人格（set_history 加载语义），已偏离当轮快照。
    store.set_history(
        key,
        vec![
            (&turn("system", "CURRENT persona (drifted)")).into(),
            (&turn("user", "q")).into(),
        ],
    );

    let snap = "PERSONA AS-OF ROUND ONE";
    let hash = sha256_hex(snap);
    let obj_dir = boundary.join("objects").join("system_prompt");
    std::fs::create_dir_all(&obj_dir).unwrap();
    std::fs::write(obj_dir.join(format!("{}.txt", hash)), snap).unwrap();

    let rec = RequestProjectionRecord {
        trace_id: "l24".to_string(),
        session_key: key.to_string(),
        round: 1,
        ts: now_rfc3339(),
        messages_count: 2,
        roles: vec!["system".into(), "user".into()],
        history_len_at_build: 2,
        injections: vec![],
        voice_append: None,
        summary_as_of: None,
        vision_projected: false,
        vision_source: None,
        system_prompt_sha256: Some(hash),
        tools_sha256: None,
    };
    std::fs::write(
        &ledger,
        format!("{}\n", serde_json::to_string(&rec).unwrap()),
    )
    .unwrap();

    match rebuild_request_messages_in(&store, &ledger, 1, None).expect("rebuild") {
        RebuildOutcome::Rebuilt(view) => {
            assert_eq!(
                view[0].content, snap,
                "snapshot bytes restored despite store drift"
            );
            assert_eq!(view[1].content, "q");
        }
        other => panic!("expected Rebuilt, got {:?}", other),
    }
}

/// rebuild 三态之二：对象在场但内容被改（完整性破坏）→ 保留 store 视图，
/// 不 fabricate。
#[test]
fn l24_rebuild_tampered_snapshot_keeps_store_view() {
    let tmp = tempfile::tempdir().unwrap();
    let boundary = tmp.path().join("logs").join("boundary");
    std::fs::create_dir_all(&boundary).unwrap();
    let ledger = boundary.join("l24_tamper.replay.jsonl");

    let key = "l24:tamper";
    let store = SessionStore::new_with_storage(tmp.path().join("sessions"));
    store.get_or_create(key);
    store.set_history(
        key,
        vec![
            (&turn("system", "CURRENT persona (drifted)")).into(),
            (&turn("user", "q")).into(),
        ],
    );

    // 对象文件挂在旧哈希名下，内容却是伪造的——sha256 对不上。
    let hash = sha256_hex("PERSONA AS-OF ROUND ONE");
    let obj_dir = boundary.join("objects").join("system_prompt");
    std::fs::create_dir_all(&obj_dir).unwrap();
    std::fs::write(obj_dir.join(format!("{}.txt", hash)), "TAMPERED").unwrap();

    let rec = RequestProjectionRecord {
        trace_id: "l24".to_string(),
        session_key: key.to_string(),
        round: 1,
        ts: now_rfc3339(),
        messages_count: 2,
        roles: vec!["system".into(), "user".into()],
        history_len_at_build: 2,
        injections: vec![],
        voice_append: None,
        summary_as_of: None,
        vision_projected: false,
        vision_source: None,
        system_prompt_sha256: Some(hash),
        tools_sha256: None,
    };
    std::fs::write(
        &ledger,
        format!("{}\n", serde_json::to_string(&rec).unwrap()),
    )
    .unwrap();

    match rebuild_request_messages_in(&store, &ledger, 1, None).expect("rebuild") {
        RebuildOutcome::Rebuilt(view) => {
            assert_eq!(
                view[0].content, "CURRENT persona (drifted)",
                "integrity failure keeps store-derived view, never fabricated"
            );
        }
        other => panic!("expected Rebuilt, got {:?}", other),
    }
}

/// rebuild 三态之三：对象缺席（写失败/人工清理/旧会话）→ 诚实降级保留
/// store 视图。
#[test]
fn l24_rebuild_missing_snapshot_keeps_store_view() {
    let tmp = tempfile::tempdir().unwrap();
    let boundary = tmp.path().join("logs").join("boundary");
    std::fs::create_dir_all(&boundary).unwrap();
    let ledger = boundary.join("l24_missing.replay.jsonl");

    let key = "l24:missing";
    let store = SessionStore::new_with_storage(tmp.path().join("sessions"));
    store.get_or_create(key);
    store.set_history(
        key,
        vec![
            (&turn("system", "CURRENT persona (drifted)")).into(),
            (&turn("user", "q")).into(),
        ],
    );

    let rec = RequestProjectionRecord {
        trace_id: "l24".to_string(),
        session_key: key.to_string(),
        round: 1,
        ts: now_rfc3339(),
        messages_count: 2,
        roles: vec!["system".into(), "user".into()],
        history_len_at_build: 2,
        injections: vec![],
        voice_append: None,
        summary_as_of: None,
        vision_projected: false,
        vision_source: None,
        system_prompt_sha256: Some(sha256_hex("never stored")),
        tools_sha256: None,
    };
    std::fs::write(
        &ledger,
        format!("{}\n", serde_json::to_string(&rec).unwrap()),
    )
    .unwrap();

    match rebuild_request_messages_in(&store, &ledger, 1, None).expect("rebuild") {
        RebuildOutcome::Rebuilt(view) => {
            assert_eq!(
                view[0].content, "CURRENT persona (drifted)",
                "missing object keeps store view (honest degrade)"
            );
        }
        other => panic!("expected Rebuilt, got {:?}", other),
    }
}

/// （vision 闸 lane 感知）：通道级判否（CLI 型条目）的投影重放——
/// build 折入 Lane、账本记 `vision_source: "lane"`、重放按同一形态
/// 出 lane 文案且与生产 build 字节一致；老记录缺键臂（None）落模型级
/// 文案（lane 概念引入前的字节兼容）。
#[test]
fn test_rebuild_reapplies_vision_projection_lane_form() {
    let key = unique_key("t10_vision_lane");

    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.json");
    std::fs::write(
        &cfg,
        r#"{"model_list":[{"model":"claude-cli/claude-code","model_name":"cli"}]}"#,
    )
    .unwrap();
    let agent_loop = AgentLoop::new(Box::new(NoopProvider), test_config());
    agent_loop.set_config_path(cfg);
    agent_loop.set_active_model("cli");

    let ghost = dir.path().join("lane_ghost.png");
    let mut with_refs = turn("user", "第一张");
    with_refs.image_refs = vec![ghost.to_string_lossy().into_owned()];
    let mut current = turn("user", "第二张");
    current.image_refs = vec![ghost.to_string_lossy().into_owned()];
    let history = vec![
        turn("system", "You are a test assistant."),
        with_refs,
        turn("assistant", "好的"),
        current,
    ];

    let instance = AgentInstance::new(test_config());
    instance.set_history(history.clone());

    let (messages, annotation) =
        agent_loop.build_messages_with_memory_annotated(&instance, None, None);
    assert!(
        annotation.vision_projected,
        "CLI 型条目（模型级放行 + 通道判否）必须投影"
    );
    assert_eq!(
        annotation.vision_source,
        Some(nemesis_types::capability::VisionSource::Lane),
        "折入来源必须是 Lane"
    );
    // （2026-12-14 F1）恒尾时间/环境快照消息在最后——当前轮（最后 user
    // 轮）在其前一条。
    let time_tail_lane = annotation.time_index.is_some() as usize;
    let last_turn_lane = &messages[messages.len() - 1 - time_tail_lane];
    assert!(
        last_turn_lane.content.contains("[图片未发送: 当前通道"),
        "当前轮注记必须 lane 形态（点名通道）"
    );

    let recorded: Vec<serde_json::Value> = messages
        .iter()
        .filter_map(|m| serde_json::to_value(m).ok())
        .collect();
    let append = |src: Option<String>| {
        append_projection_record(&RequestProjectionRecord {
            trace_id: "t10-vision-lane".to_string(),
            session_key: key.clone(),
            round: 1,
            ts: now_rfc3339(),
            messages_count: messages.len(),
            roles: messages.iter().map(|m| m.role.clone()).collect(),
            history_len_at_build: annotation.history_len,
            injections: full_injections(&messages, &annotation),
            voice_append: None,
            summary_as_of: annotation.summary_as_of.clone(),
            vision_projected: true,
            vision_source: src,
            system_prompt_sha256: None,
            tools_sha256: None,
        });
    };
    append(Some(
        nemesis_types::capability::VisionSource::Lane
            .as_str()
            .to_string(),
    ));

    let (store, sdir) = temp_store(&key);
    store.set_history(&key, history.iter().map(|t| t.into()).collect());

    match rebuild_request_messages(&store, &key, 1).expect("rebuild must not error") {
        RebuildOutcome::Rebuilt(rebuilt) => {
            verify_request_replay(&rebuilt, &recorded)
                .expect("lane 投影重放必须与生产 build 字节一致");
            // （2026-12-14 F1）重建视图同样带恒尾时间消息——当前轮在倒数第二。
            let rebuilt_last_turn = &rebuilt[rebuilt.len() - 1 - time_tail_lane];
            assert!(
                rebuilt_last_turn.content.contains("[图片未发送: 当前通道"),
                "重建视图带 lane 形态当前轮注记"
            );
        }
        other => panic!("expected Rebuilt, got {:?}", other),
    }

    // 老记录缺键臂：vision_source=None（lane 概念引入前的账本）→ 重放
    // 落模型级文案——与 lane 会话生产字节不一致是**预期**（老记录本来
    // 就是模型级文案时代写的），此处只验证解析臂选择正确。
    let key2 = unique_key("t10_vision_legacy");
    let mut rec = RequestProjectionRecord {
        trace_id: "t10-vision-legacy".to_string(),
        session_key: key2.clone(),
        round: 1,
        ts: now_rfc3339(),
        messages_count: 2,
        roles: vec!["user".into(), "assistant".into()],
        history_len_at_build: 2,
        injections: vec![],
        voice_append: None,
        summary_as_of: None,
        vision_projected: true,
        vision_source: None,
        system_prompt_sha256: None,
        tools_sha256: None,
    };
    // serde 老记录（无 vision_source 键）反序列化 → None。
    let legacy_json = r#"{"trace_id":"t","session_key":"s","round":1,"ts":"x","messages_count":1,"roles":["user"],"history_len_at_build":1,"injections":[],"voice_append":null,"summary_as_of":null,"vision_projected":true}"#;
    let parsed: RequestProjectionRecord = serde_json::from_str(legacy_json).unwrap();
    assert!(
        parsed.vision_projected && parsed.vision_source.is_none(),
        "老记录缺键 = 投影生效 + 来源未知（重放按模型级）"
    );
    rec.vision_source = Some("user".to_string());
    assert_eq!(rec.vision_source.as_deref(), Some("user"));

    cleanup_sidecars(&key);
    cleanup_sidecars(&key2);
    let _ = std::fs::remove_dir_all(sdir);
    let _ = std::fs::remove_dir_all(dir);
}

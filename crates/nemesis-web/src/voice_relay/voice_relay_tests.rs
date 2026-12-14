//! voice_relay 热态/注册槽/接管判定测试（跨平台纯逻辑；OnceLock 全局态经
//! 进程内共享，用例共享同一组 atomics/注册槽 → 模块级锁串行化）。

use super::*;
use std::sync::atomic::Ordering;

/// 全局态串行化锁（同 crate handlers 测试的 voice_state_lock 同款模式）。
static HOT_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn apply_updates_flags_and_defaults_off() {
    let _serial = HOT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let h = realtime_hot_state();
    // 默认全关（首次触达）
    apply_realtime_config(&serde_json::json!({
        "enabled": false, "stream_stt": false, "two_pass": false,
        "tts_relay": false, "barge_in": false, "spoken_form": false,
        "voice_prompt": false,
    }));
    assert!(!h.enabled.load(Ordering::Relaxed));
    assert!(!h.tts_relay.load(Ordering::Relaxed));

    apply_realtime_config(&serde_json::json!({
        "enabled": true, "stream_stt": true, "two_pass": true,
        "tts_relay": true, "barge_in": true, "spoken_form": true,
        "voice_prompt": true,
    }));
    assert!(h.enabled.load(Ordering::Relaxed));
    assert!(h.stream_stt.load(Ordering::Relaxed));
    assert!(h.two_pass.load(Ordering::Relaxed));
    assert!(h.tts_relay.load(Ordering::Relaxed));
    assert!(h.barge_in.load(Ordering::Relaxed));
    assert!(h.spoken_form.load(Ordering::Relaxed));
    // voice_prompt 镜像同步（AgentLoop 持有的 Arc 读到同一值）
    assert!(voice_prompt_flag().load(Ordering::Relaxed));

    // 收尾回默认，避免污染同进程其他用例
    apply_realtime_config(&serde_json::json!({
        "enabled": false, "stream_stt": false, "two_pass": false,
        "tts_relay": false, "barge_in": false, "spoken_form": false,
        "voice_prompt": false,
    }));
    assert!(!voice_prompt_flag().load(Ordering::Relaxed));
}

#[test]
fn apply_ignores_missing_keys() {
    let _serial = HOT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let h = realtime_hot_state();
    apply_realtime_config(&serde_json::json!({ "enabled": true }));
    assert!(h.enabled.load(Ordering::Relaxed));
    // 缺键不翻其他位：未写 stream_stt 则维持原值（这里此前为 false）
    assert!(!h.stream_stt.load(Ordering::Relaxed));
    apply_realtime_config(&serde_json::json!({ "enabled": false }));
    assert!(!h.enabled.load(Ordering::Relaxed));
}

#[test]
fn takeover_requires_hot_and_assistant_and_match() {
    let _serial = HOT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_relay_registration(None);
    // 无注册：热态开也不接管
    apply_realtime_config(&serde_json::json!({ "enabled": true, "tts_relay": true }));
    assert!(!relay_should_take_over(
        Some("agent:main:session:s1"),
        "assistant",
        "你好"
    ));

    // 注册了别会话：不接管
    set_relay_registration(Some(Arc::new(RelayRegistration {
        session_key: "agent:main:session:s1".to_string(),
        voice_dir: std::path::PathBuf::from("."),
        config_dir: std::path::PathBuf::from("."),
        agent_loop: None,
    })));
    assert!(!relay_should_take_over(
        Some("agent:main:session:s2"),
        "assistant",
        "你好"
    ));

    // 匹配会话 + assistant 非空：接管
    assert!(relay_should_take_over(
        Some("agent:main:session:s1"),
        "assistant",
        "你好"
    ));

    // user 角色 / 空内容：不接管
    assert!(!relay_should_take_over(
        Some("agent:main:session:s1"),
        "user",
        "你好"
    ));
    assert!(!relay_should_take_over(
        Some("agent:main:session:s1"),
        "assistant",
        "   "
    ));
    // 无 session_key 的旧路径帧：不接管
    assert!(!relay_should_take_over(None, "assistant", "你好"));

    // 热态关：不接管
    apply_realtime_config(&serde_json::json!({ "enabled": false }));
    assert!(!relay_should_take_over(
        Some("agent:main:session:s1"),
        "assistant",
        "你好"
    ));

    // 只关 tts_relay：不接管
    apply_realtime_config(&serde_json::json!({ "enabled": true, "tts_relay": false }));
    assert!(!relay_should_take_over(
        Some("agent:main:session:s1"),
        "assistant",
        "你好"
    ));

    // 收尾
    apply_realtime_config(&serde_json::json!({ "enabled": false, "tts_relay": false }));
    set_relay_registration(None);
}

#[test]
fn load_voice_json_object_classifies_all_cases() {
    let dir = tempfile::tempdir().unwrap();

    // 1. 缺失 → Missing（voiceprint 冷态静默分支）
    let missing = dir.path().join("absent.json");
    assert_eq!(
        load_voice_json_object(&missing),
        VoiceJsonLoadOutcome::Missing
    );

    // 2. 合法 JSON 对象（含前导 UTF-8 BOM）→ Loaded
    let ok_path = dir.path().join("ok.json");
    std::fs::write(&ok_path, "\u{feff}{\"volume\": 60}").unwrap();
    assert_eq!(
        load_voice_json_object(&ok_path),
        VoiceJsonLoadOutcome::Loaded(serde_json::json!({"volume": 60}))
    );

    // 3. 空文件 / 截断 JSON → Failed("非合法 JSON：...")
    for (name, body) in [("empty.json", ""), ("trunc.json", "{\"a\":")] {
        let p = dir.path().join(name);
        std::fs::write(&p, body).unwrap();
        match load_voice_json_object(&p) {
            VoiceJsonLoadOutcome::Failed(why) => {
                assert!(why.contains("非合法 JSON"), "{name}: {why}");
            }
            other => panic!("{name} expected Failed, got {other:?}"),
        }
    }

    // 4. 顶层非对象（null / [] / 标量）→ Failed("顶层非 JSON 对象")
    for (name, body) in [
        ("null.json", "null"),
        ("arr.json", "[]"),
        ("num.json", "42"),
        ("str.json", "\"oops\""),
    ] {
        let p = dir.path().join(name);
        std::fs::write(&p, body).unwrap();
        match load_voice_json_object(&p) {
            VoiceJsonLoadOutcome::Failed(why) => {
                assert!(why.contains("顶层非 JSON 对象"), "{name}: {why}");
            }
            other => panic!("{name} expected Failed, got {other:?}"),
        }
    }

    // 5. 路径为目录（非 NotFound 读错误）→ Failed("读取失败：...")
    let subdir = dir.path().join("as_dir.json");
    std::fs::create_dir(&subdir).unwrap();
    match load_voice_json_object(&subdir) {
        VoiceJsonLoadOutcome::Failed(why) => {
            assert!(why.contains("读取失败"), "dir read error: {why}");
        }
        other => panic!("dir path expected Failed, got {other:?}"),
    }
}

#[test]
fn init_realtime_hot_non_object_falls_back_to_default_template() {
    let _serial = HOT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let h = realtime_hot_state();
    // BUG-20261214-032：config.chat.json 为 null/[] 时此前未走默认模板，
    // two_pass 默认 true 被跳过；现经单一入口回落 DEFAULT_CHAT_CONFIG。
    for body in ["null", "[]", "{broken"] {
        apply_realtime_config(&serde_json::json!({ "two_pass": false }));
        assert!(!h.two_pass.load(Ordering::Relaxed));

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(CHAT_CONFIG_FILENAME), body).unwrap();
        init_realtime_hot(dir.path());
        assert!(
            h.two_pass.load(Ordering::Relaxed),
            "body={body} must fall back to DEFAULT_CHAT_CONFIG (two_pass=true)"
        );
    }

    // 收尾恢复，不污染同进程其他用例
    apply_realtime_config(&serde_json::json!({
        "enabled": false, "stream_stt": false, "two_pass": false,
        "tts_relay": false, "barge_in": false, "spoken_form": false,
        "voice_prompt": false,
    }));
}

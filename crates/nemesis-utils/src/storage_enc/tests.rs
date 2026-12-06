//! storage_enc 单测：往返 / 双形态共存 / 篡改诚实降级 / DEK 缺席明文降级
//! / decrypt_content 混合内容 / 组件清单闸 / 限频。全部走进程级静态
//! （STATE/LAST_WARN/degraded 注册表），TEST_LOCK 串行防并行互染。

use super::*;
use parking_lot::Mutex;

static TEST_LOCK: Mutex<()> = Mutex::new(());

const KEY: &[u8] = &[0x42u8; 32];

fn provider_ok(_component: &str) -> Option<Vec<u8>> {
    Some(KEY.to_vec())
}

#[test]
fn encrypt_decrypt_roundtrip_preserves_utf8() {
    let _g = TEST_LOCK.lock();
    reset_for_tests();
    configure(true, vec!["chat_log".into()]);
    set_dek_provider(Some(Arc::new(provider_ok)));
    let plain = "你好 nemesis 🌏 \"quoted\" \t tab";
    let env = encrypt_line("chat_log", plain);
    assert!(env.starts_with(ENVELOPE_PREFIX), "形态前缀：{env}");
    assert!(!env.contains("你好"), "明文不得出现在信封行");
    assert!(env.contains("\"kid\":\"chat_log\""), "kid 记录组件");
    match decrypt_line(&env) {
        Cow::Owned(s) => assert_eq!(s, plain),
        Cow::Borrowed(_) => panic!("信封行应解密为 owned 明文"),
    }
    reset_for_tests();
}

#[test]
fn plaintext_line_passes_through_zero_copy() {
    let _g = TEST_LOCK.lock();
    reset_for_tests();
    configure(true, vec!["chat_log".into()]);
    set_dek_provider(Some(Arc::new(provider_ok)));
    let plain = r#"{"role":"user","content":"hello"}"#;
    match decrypt_line(plain) {
        Cow::Borrowed(s) => assert_eq!(s, plain),
        Cow::Owned(_) => panic!("明文行必须零拷贝放行"),
    }
    reset_for_tests();
}

#[test]
fn gate_off_returns_plaintext() {
    let _g = TEST_LOCK.lock();
    reset_for_tests();
    configure(false, vec!["chat_log".into()]);
    set_dek_provider(Some(Arc::new(provider_ok)));
    let out = encrypt_line("chat_log", "secret-content");
    assert_eq!(out, "secret-content");
    // 组件不在清单：同样明文；清单内组件正常加密。
    configure(true, vec!["audit_chain".into()]);
    assert_eq!(encrypt_line("chat_log", "secret-content"), "secret-content");
    assert_ne!(
        encrypt_line("audit_chain", "secret-content"),
        "secret-content"
    );
    reset_for_tests();
}

#[test]
fn missing_dek_degrades_to_plaintext() {
    let _g = TEST_LOCK.lock();
    reset_for_tests();
    configure(true, vec!["chat_log".into()]);
    // provider 未装配。
    assert_eq!(encrypt_line("chat_log", "x"), "x");
    // provider 在但返回 None（vault 锁定形态）。
    set_dek_provider(Some(Arc::new(|_: &str| None)));
    assert_eq!(encrypt_line("chat_log", "x"), "x");
    // 长度非法的 DEK 同样拒绝。
    set_dek_provider(Some(Arc::new(|_: &str| Some(vec![1u8; 16]))));
    assert_eq!(encrypt_line("chat_log", "x"), "x");
    reset_for_tests();
}

#[test]
fn tampered_ciphertext_returns_original_and_flags() {
    let _g = TEST_LOCK.lock();
    reset_for_tests();
    crate::degraded::reset_for_tests();
    configure(true, vec!["chat_log".into()]);
    set_dek_provider(Some(Arc::new(provider_ok)));
    let env = encrypt_line("chat_log", "integrity-check");
    // 篡改 ct 尾字符（base64 字符翻转，保持合法 b64 形态）。
    let mut tampered = env.clone();
    let last = tampered.pop().unwrap();
    tampered.push(if last == 'A' { 'B' } else { 'A' });
    match decrypt_line(&tampered) {
        Cow::Borrowed(s) => assert_eq!(s, &tampered, "认证失败按原串放行"),
        Cow::Owned(s) => panic!("篡改信封不得解密成功：{s}"),
    }
    // 换 DEK（密钥不匹配同族）。
    set_dek_provider(Some(Arc::new(|_: &str| Some([0x01u8; 32].to_vec()))));
    assert!(matches!(decrypt_line(&env), Cow::Borrowed(_)));
    reset_for_tests();
    crate::degraded::reset_for_tests();
}

#[test]
fn decrypt_content_mixed_lines() {
    let _g = TEST_LOCK.lock();
    reset_for_tests();
    configure(true, vec!["audit_chain".into()]);
    set_dek_provider(Some(Arc::new(provider_ok)));
    let plain_old = "{\"id\":\"legacy\"}";
    let env = encrypt_line("audit_chain", "{\"id\":\"sealed\"}");
    let mixed = format!("{plain_old}\n{env}\n{{\"id\":\"plain2\"}}");
    match decrypt_content(&mixed) {
        Cow::Owned(s) => {
            let lines: Vec<&str> = s.lines().collect();
            assert_eq!(lines[0], plain_old);
            assert_eq!(lines[1], "{\"id\":\"sealed\"}");
            assert_eq!(lines[2], "{\"id\":\"plain2\"}");
        }
        Cow::Borrowed(_) => panic!("含信封行必须重建"),
    }
    // 无信封内容 = 零拷贝。
    match decrypt_content(plain_old) {
        Cow::Borrowed(s) => assert_eq!(s, plain_old),
        Cow::Owned(_) => panic!("纯明文内容必须零拷贝"),
    }
    reset_for_tests();
}

#[test]
fn is_active_reflects_gate_and_provider() {
    let _g = TEST_LOCK.lock();
    reset_for_tests();
    configure(true, vec!["chat_log".into(), " audit_chain ".into()]);
    // provider 未装配 → 恒 false。
    assert!(!is_active("chat_log"));
    set_dek_provider(Some(Arc::new(provider_ok)));
    assert!(is_active("chat_log"));
    assert!(is_active("audit_chain"), "组件名 trim 归一");
    assert!(!is_active("unknown"));
    reset_for_tests();
}

#[test]
fn decrypt_without_dek_keeps_envelope_visible() {
    let _g = TEST_LOCK.lock();
    reset_for_tests();
    // 加密后摘除 provider（vault 锁定模拟）：解密失败 → 原串放行（调用方
    // 宽容纪律跳行），信封行不会伪装成空内容。
    configure(true, vec!["chat_log".into()]);
    set_dek_provider(Some(Arc::new(provider_ok)));
    let env = encrypt_line("chat_log", "locked-out");
    set_dek_provider(None);
    assert!(matches!(decrypt_line(&env), Cow::Borrowed(_)));
    reset_for_tests();
}

#[test]
fn corrupt_nonce_length_is_honestly_rejected_not_panic() {
    let _g = TEST_LOCK.lock();
    reset_for_tests();
    configure(true, vec!["chat_log".into()]);
    set_dek_provider(Some(Arc::new(provider_ok)));
    // 被篡改/损坏的信封行 nonce 解码出非 12B——GenericArray::from_slice
    // 长度不符会 panic，解码侧长度闸必须拦住（读者面吃进损坏数据不炸）。
    let short = r#"{"enc":"a256gcm","kid":"chat_log","nonce":"QUJDRA==","ct":"YQ=="}"#;
    assert!(
        matches!(decrypt_line(short), Cow::Borrowed(_)),
        "8B nonce 按原串放行"
    );
    let long = format!(
        r#"{{"enc":"a256gcm","kid":"chat_log","nonce":"{}","ct":"YQ=="}}"#,
        B64.encode([0u8; 16])
    );
    assert!(
        matches!(decrypt_line(&long), Cow::Borrowed(_)),
        "16B nonce 按原串放行"
    );
    reset_for_tests();
}

#[test]
fn dek_unavailable_reflects_provider_absence_and_none() {
    let _g = TEST_LOCK.lock();
    reset_for_tests();
    // 刻意不带组件闸（读侧 kid 寻址不走清单）：provider 缺席 = 不可读。
    assert!(dek_unavailable("audit_chain"));
    set_dek_provider(Some(Arc::new(provider_ok)));
    assert!(!dek_unavailable("audit_chain"));
    assert!(
        !dek_unavailable("unknown-kid"),
        "provider 按 kid 可解析即视为可读"
    );
    set_dek_provider(Some(Arc::new(|_: &str| None)));
    assert!(
        dek_unavailable("audit_chain"),
        "provider 返回 None = 不可读"
    );
    reset_for_tests();
}

#[test]
fn unique_nonce_per_line() {
    let _g = TEST_LOCK.lock();
    reset_for_tests();
    configure(true, vec!["chat_log".into()]);
    set_dek_provider(Some(Arc::new(provider_ok)));
    let a = encrypt_line("chat_log", "same-plain");
    let b = encrypt_line("chat_log", "same-plain");
    assert_ne!(a, b, "同明文两行 nonce 必不同");
    reset_for_tests();
}

#[test]
fn warn_throttle_counts_one_per_window() {
    let _g = TEST_LOCK.lock();
    reset_for_tests();
    crate::degraded::reset_for_tests();
    configure(true, vec!["chat_log".into()]);
    set_dek_provider(Some(Arc::new(|_: &str| None))); // 恒取不到 DEK
    for _ in 0..50 {
        let _ = encrypt_line("chat_log", "x");
    }
    let pending = crate::degraded::take_pending();
    let n = pending.iter().filter(|d| d.kind == "storage_enc").count();
    assert_eq!(n, 1, "限频窗口内 50 次降级只登记 1 条（实际 {n}）");
    reset_for_tests();
    crate::degraded::reset_for_tests();
}

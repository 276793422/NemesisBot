//! #32 executor_credential 单元测试：roundtrip / 篡改 / 错钥 / 时窗 /
//! workspace 绑定 / claims 核查 / env 三态 / jti 唯一性。

use super::*;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use std::path::PathBuf;
use std::sync::Mutex;

/// env 是进程全局态——三态测试互斥（防并行测试互相拆 env）；
/// edition 2024 下 set_var/remove_var 是 unsafe（仓内既有惯例同款 unsafe 块）。
static ENV_LOCK: Mutex<()> = Mutex::new(());

fn env_set(key: &str, value: &str) {
    // SAFETY: 测试独占 ENV_LOCK 互斥，无并行读写。
    unsafe { std::env::set_var(key, value) };
}

fn env_remove(key: &str) {
    // SAFETY: 测试独占 ENV_LOCK 互斥，无并行读写。
    unsafe { std::env::remove_var(key) };
}

struct TempWorkspace(PathBuf);

impl TempWorkspace {
    fn new(tag: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join(tag);
        std::fs::create_dir_all(&root).expect("mkdir");
        std::mem::forget(dir); // 测试进程退出统一回收
        Self(root)
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn now() -> u64 {
    now_secs()
}

#[test]
fn issue_verify_roundtrip_claims_shape() {
    let key = generate_signing_key();
    let ws = TempWorkspace::new("cred-rt");
    let token = issue(&key, &ws.0, 600).expect("issue");
    let wid = workspace_fingerprint(&ws.0).expect("fingerprint");
    let claims = verify(&key.verifying_key(), &token, &wid, now()).expect("verify");

    assert_eq!(claims.sub, "executor");
    assert_eq!(claims.aud, "executor");
    assert_eq!(claims.exp - claims.iat, 600);
    assert!(!claims.jti.is_empty());
    assert_eq!(claims.wid.as_deref(), Some(wid.as_str()));
    // 指纹形态：16 位小写 hex。
    assert_eq!(wid.len(), 16);
    assert!(
        wid.chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    );
    // 三段 JWS compact。
    assert_eq!(token.matches('.').count(), 2);
}

#[test]
fn tampered_payload_rejected() {
    let key = generate_signing_key();
    let ws = TempWorkspace::new("cred-tamper-p");
    let token = issue(&key, &ws.0, 600).expect("issue");
    let wid = workspace_fingerprint(&ws.0).expect("fingerprint");

    // 解出 payload，改 wid，重新编码 → 签名必不匹配。
    let parts: Vec<&str> = token.split('.').collect();
    let payload = URL_SAFE_NO_PAD.decode(parts[1]).expect("payload b64");
    let mut json: serde_json::Value = serde_json::from_slice(&payload).expect("payload json");
    json["wid"] = serde_json::Value::String("0".repeat(16));
    let forged = format!(
        "{}.{}.{}",
        parts[0],
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json).expect("re-serialize")),
        parts[2]
    );
    match verify(&key.verifying_key(), &forged, &wid, now()) {
        Err(CredentialError::BadSignature) => {}
        other => panic!("expected BadSignature, got {:?}", other.map(|_| ())),
    }
}

#[test]
fn tampered_signature_rejected() {
    let key = generate_signing_key();
    let ws = TempWorkspace::new("cred-tamper-s");
    let token = issue(&key, &ws.0, 600).expect("issue");
    let wid = workspace_fingerprint(&ws.0).expect("fingerprint");

    // 翻转签名段尾字符（保持在 base64 字母表内）。
    let mut token = token.clone();
    let last = token.pop().expect("non-empty");
    token.push(if last == 'A' { 'B' } else { 'A' });
    match verify(&key.verifying_key(), &token, &wid, now()) {
        Err(CredentialError::BadSignature) => {}
        Err(CredentialError::Malformed(m)) if m.contains("signature") => {}
        other => panic!(
            "expected BadSignature/Malformed(signature), got {:?}",
            other.map(|_| ())
        ),
    }
}

#[test]
fn wrong_verifying_key_rejected() {
    let key = generate_signing_key();
    let other = generate_signing_key();
    let ws = TempWorkspace::new("cred-wrongkey");
    let token = issue(&key, &ws.0, 600).expect("issue");
    let wid = workspace_fingerprint(&ws.0).expect("fingerprint");
    match verify(&other.verifying_key(), &token, &wid, now()) {
        Err(CredentialError::BadSignature) => {}
        other => panic!("expected BadSignature, got {:?}", other.map(|_| ())),
    }
}

#[test]
fn expired_and_not_yet_valid_windows() {
    let key = generate_signing_key();
    let ws = TempWorkspace::new("cred-window");
    let wid = workspace_fingerprint(&ws.0).expect("fingerprint");
    let t0 = 1_000_000u64;
    let token = issue_at(&key, &wid, 600, t0).expect("issue_at");

    // 窗内通过（exp 是排他上界——到期秒本身已判过期）。
    assert!(verify(&key.verifying_key(), &token, &wid, t0 + 599).is_ok());
    // 过期一秒拒。
    match verify(&key.verifying_key(), &token, &wid, t0 + 601) {
        Err(CredentialError::Expired {
            expired_at_secs,
            now_secs,
        }) => {
            assert_eq!(expired_at_secs, t0 + 600);
            assert_eq!(now_secs, t0 + 601);
        }
        other => panic!("expected Expired, got {:?}", other.map(|_| ())),
    }
    // 签发前一刻拒（时钟回拨）。
    match verify(&key.verifying_key(), &token, &wid, t0 - 1) {
        Err(CredentialError::NotYetValid { .. }) => {}
        other => panic!("expected NotYetValid, got {:?}", other.map(|_| ())),
    }
}

#[test]
fn workspace_binding_enforced() {
    let key = generate_signing_key();
    let ws_a = TempWorkspace::new("cred-ws-a");
    let ws_b = TempWorkspace::new("cred-ws-b");
    let token = issue(&key, &ws_a.0, 600).expect("issue");
    let wid_a = workspace_fingerprint(&ws_a.0).expect("fingerprint a");
    let wid_b = workspace_fingerprint(&ws_b.0).expect("fingerprint b");
    assert_ne!(wid_a, wid_b, "distinct workspaces → distinct fingerprints");

    // 用 b 的工作区指纹验 → WorkspaceMismatch。
    match verify(&key.verifying_key(), &token, &wid_b, now()) {
        Err(CredentialError::WorkspaceMismatch { expected, got }) => {
            assert_eq!(expected, wid_b);
            assert_eq!(got, wid_a);
        }
        other => panic!("expected WorkspaceMismatch, got {:?}", other.map(|_| ())),
    }
    // 用 a 的指纹验 → 通过。
    assert!(verify(&key.verifying_key(), &token, &wid_a, now()).is_ok());
}

#[test]
fn missing_wid_and_wrong_sub_aud_rejected() {
    let key = generate_signing_key();
    let wid = "a".repeat(16);

    // wid=None → MissingWorkspace（fail-closed）。
    let no_wid = ExecutorClaims {
        sub: "executor".into(),
        aud: "executor".into(),
        iat: now(),
        exp: now() + 600,
        jti: "t".into(),
        wid: None,
    };
    let token = sign_claims(&key, &no_wid).expect("sign");
    match verify(&key.verifying_key(), &token, &wid, now()) {
        Err(CredentialError::MissingWorkspace) => {}
        other => panic!("expected MissingWorkspace, got {:?}", other.map(|_| ())),
    }

    // sub/aud 不符 → ClaimMismatch。
    let mut bad_sub = ExecutorClaims {
        sub: "other".into(),
        ..no_wid.clone()
    };
    bad_sub.wid = Some(wid.clone());
    let token = sign_claims(&key, &bad_sub).expect("sign");
    match verify(&key.verifying_key(), &token, &wid, now()) {
        Err(CredentialError::ClaimMismatch(m)) => assert!(m.contains("sub")),
        other => panic!("expected ClaimMismatch(sub), got {:?}", other.map(|_| ())),
    }

    let mut bad_aud = ExecutorClaims {
        aud: "other".into(),
        ..no_wid.clone()
    };
    bad_aud.wid = Some(wid.clone());
    let token = sign_claims(&key, &bad_aud).expect("sign");
    match verify(&key.verifying_key(), &token, &wid, now()) {
        Err(CredentialError::ClaimMismatch(m)) => assert!(m.contains("aud")),
        other => panic!("expected ClaimMismatch(aud), got {:?}", other.map(|_| ())),
    }
}

#[test]
fn malformed_tokens_rejected() {
    let key = generate_signing_key();
    let wid = "b".repeat(16);
    let vk = key.verifying_key();

    let bad_json = {
        let h = URL_SAFE_NO_PAD.encode(br#"{"alg":"EdDSA","typ":"JWT"}"#);
        let p = URL_SAFE_NO_PAD.encode(b"not json");
        let s = URL_SAFE_NO_PAD.encode([0u8; 64]);
        format!("{}.{}.{}", h, p, s)
    };
    // alg 混淆：header 换 none（哪怕签名是我们的钥）。
    let alg_none = {
        let h = URL_SAFE_NO_PAD.encode(br#"{"alg":"none","typ":"JWT"}"#);
        let claims = ExecutorClaims {
            sub: "executor".into(),
            aud: "executor".into(),
            iat: 0,
            exp: u64::MAX,
            jti: "t".into(),
            wid: Some(wid.clone()),
        };
        let p = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).expect("json"));
        let s = URL_SAFE_NO_PAD.encode([0u8; 64]);
        format!("{}.{}.{}", h, p, s)
    };
    let cases: Vec<(&str, String)> = vec![
        ("empty", String::new()),
        ("two-segments", "a.b".to_string()),
        ("four-segments", "a.b.c.d".to_string()),
        ("garbage", "not-a-token!!".to_string()),
        ("bad-payload-json", bad_json),
        ("alg-none", alg_none),
    ];
    for (label, token) in cases {
        match verify(&vk, &token, &wid, now()) {
            Err(CredentialError::Malformed(_)) => {}
            other => panic!(
                "case {}: expected Malformed, got {:?}",
                label,
                other.map(|_| ())
            ),
        }
    }
}

#[test]
fn alg_header_roundtrip_byte_face() {
    // header 字节面钉死：签出的 token header 段解码后必须等于固定 JSON
    // （防日后无意改 header 破坏 wire 兼容）。
    let key = generate_signing_key();
    let ws = TempWorkspace::new("cred-header");
    let token = issue(&key, &ws.0, 600).expect("issue");
    let h = token.split('.').next().expect("header segment");
    let decoded = URL_SAFE_NO_PAD.decode(h).expect("header b64");
    assert_eq!(decoded, br#"{"alg":"EdDSA","typ":"JWT"}"#);
}

#[test]
fn jti_unique_across_issues() {
    let key = generate_signing_key();
    let wid = "c".repeat(16);
    let t1 = issue_at(&key, &wid, 600, now()).expect("issue 1");
    let t2 = issue_at(&key, &wid, 600, now()).expect("issue 2");
    let parse_jti = |token: &str| -> String {
        let p = token.split('.').nth(1).expect("payload");
        let claims: ExecutorClaims =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(p).expect("b64")).expect("json");
        claims.jti
    };
    assert_ne!(
        parse_jti(&t1),
        parse_jti(&t2),
        "同进程内连续签发 jti 必不重复"
    );
}

#[test]
fn ttl_overflow_is_error_not_panic() {
    let key = generate_signing_key();
    let wid = "d".repeat(16);
    assert!(issue_at(&key, &wid, u64::MAX, now()).is_err());
}

#[test]
fn env_credential_three_states() {
    let _guard = ENV_LOCK.lock().expect("env lock");
    let key = generate_signing_key();
    let ws = TempWorkspace::new("cred-env");
    let wid = workspace_fingerprint(&ws.0).expect("fingerprint");

    // ① 双缺席 = Absent（老网关/功能关闭兼容）。
    env_remove(ENV_TOKEN);
    env_remove(ENV_PUBKEY);
    assert_eq!(
        check_env_credential_at(&ws.0, now()),
        EnvCredentialStatus::Absent
    );

    // ② 半 env（只有 token）= Invalid。
    let token = issue(&key, &ws.0, 600).expect("issue");
    env_set(ENV_TOKEN, &token);
    match check_env_credential_at(&ws.0, now()) {
        EnvCredentialStatus::Invalid(m) => assert!(m.contains("incomplete"), "msg: {}", m),
        other => panic!("expected Invalid(half env), got {:?}", other),
    }

    // ③ 双齐 + 有效 = Valid。
    env_set(ENV_PUBKEY, &public_key_b64(&key));
    match check_env_credential_at(&ws.0, now()) {
        EnvCredentialStatus::Valid(claims) => assert_eq!(claims.wid.as_deref(), Some(wid.as_str())),
        other => panic!("expected Valid, got {:?}", other),
    }

    // ④ 双齐但 token 篡改 = Invalid（fail-closed）。
    env_set(ENV_TOKEN, &format!("{}x", token));
    match check_env_credential_at(&ws.0, now()) {
        EnvCredentialStatus::Invalid(m) => assert!(m.contains("rejected"), "msg: {}", m),
        other => panic!("expected Invalid(tampered), got {:?}", other),
    }

    // ⑤ 错工作区 = Invalid（凭据搬去别处用）。
    let ws_other = TempWorkspace::new("cred-env-other");
    env_set(ENV_TOKEN, &token);
    match check_env_credential_at(&ws_other.0, now()) {
        EnvCredentialStatus::Invalid(m) => assert!(m.contains("mismatch"), "msg: {}", m),
        other => panic!("expected Invalid(wrong workspace), got {:?}", other),
    }

    // 清理（不留 env 污染同进程其他测试）。
    env_remove(ENV_TOKEN);
    env_remove(ENV_PUBKEY);
}

#[test]
fn workspace_fingerprint_needs_real_dir() {
    // canonicalize 不存在的路径 = None（签发/验证两侧 fail-closed）。
    assert!(workspace_fingerprint(Path::new("Z:/definitely/not/existing/nb-cred-test")).is_none());
}

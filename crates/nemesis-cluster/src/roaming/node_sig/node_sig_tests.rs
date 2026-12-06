//! #34 节点签名模块测试（数据形态 / 签验 roundtrip / policy 全矩阵 /
//! 五绑定 / 时窗 / 钉存钥四态）。

use std::path::PathBuf;

use p256::ecdsa::SigningKey;
use rand::rngs::OsRng;

use super::*;
use crate::config_loader::NodeSigMode;
use crate::roaming::mandate::public_key_bytes;
use crate::roaming::trust::{mandate_pin_forced, mandate_revoke, trust_book_path};

/// 临时 workspace（trust.toml / mandate_key.json 隔离）。
fn temp_workspace(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nb_l13b_node_sig_{}_{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn cleanup(dir: &PathBuf) {
    let _ = std::fs::remove_dir_all(dir);
}

/// 生成一对密钥（KeyFile 形态）。
fn make_key_file(tag: &str) -> MandateKeyFile {
    let sk = SigningKey::random(&mut OsRng);
    MandateKeyFile {
        private_key: hex::encode(sk.to_bytes().as_slice()),
        public_key: hex::encode(public_key_bytes(sk.verifying_key())),
        created_at: format!("test-{tag}"),
    }
}

/// 独立密钥（不落 KeyFile）。
fn random_key() -> SigningKey {
    SigningKey::random(&mut OsRng)
}

/// policy 构造（warn 闸内建）。
fn policy_for(ws: &std::path::Path, mode: NodeSigMode) -> NodeSigPolicy {
    NodeSigPolicy::new(ws.to_path_buf(), mode, 300)
}

/// 用给定密钥对 (from,to,id,action,payload,ts) 签出信封 wire Value。
fn signed_value(
    sk: &SigningKey,
    from: &str,
    to: &str,
    id: &str,
    action: &str,
    payload: &serde_json::Value,
    ts: u64,
) -> serde_json::Value {
    let body = NodeSigBody {
        v: 1,
        from: from.into(),
        to: to.into(),
        id: id.into(),
        action: action.into(),
        ts,
        ph: payload_digest_hex(payload).unwrap(),
    };
    serde_json::to_value(sign_node_sig(&body, sk).unwrap()).unwrap()
}

/// 标准测试载荷。
fn std_payload() -> serde_json::Value {
    serde_json::json!({"task_id": "t-9", "content": "hello"})
}

// ---------------------------------------------------------------------------
// 规范化 / 摘要 / roundtrip
// ---------------------------------------------------------------------------

#[test]
fn canonical_bytes_deterministic_and_order_stable() {
    let now = now_unix();
    let mk = |ts: u64| NodeSigBody {
        v: 1,
        from: "node-a".into(),
        to: "node-b".into(),
        id: "req-1".into(),
        action: "peer_chat".into(),
        ts,
        ph: "ab".repeat(32),
    };
    let b1 = mk(now);
    let b2 = mk(now);
    assert_eq!(canonical_bytes(&b1).unwrap(), canonical_bytes(&b2).unwrap());
    // 声明序：v 打头（防字段重排悄悄破坏 wire 契约）。
    let text = String::from_utf8(canonical_bytes(&b1).unwrap()).unwrap();
    assert!(text.starts_with(r#"{"v":1,"from":"node-a""#), "got: {text}");
}

#[test]
fn envelope_roundtrip_preserves_canonical_bytes() {
    let now = now_unix();
    let sk = random_key();
    let payload = std_payload();
    let body = NodeSigBody {
        v: 1,
        from: "node-a".into(),
        to: "node-b".into(),
        id: "req-1".into(),
        action: "peer_chat".into(),
        ts: now,
        ph: payload_digest_hex(&payload).unwrap(),
    };
    let env = sign_node_sig(&body, &sk).unwrap();
    // wire 字节形态：sig 收尾（serde_json::to_value 产物是排序 BTreeMap，
    // 键序断言必须落在 to_string 字节上）。
    let wire = serde_json::to_string(&env).unwrap();
    assert!(
        wire.ends_with(&format!(r#""sig":"{}"}}"#, env.sig)),
        "sig 字段应收尾: {wire}"
    );
    // 反序列化后重规范化 == 原规范化字节（canonical roundtrip 前提）。
    let value = serde_json::to_value(&env).unwrap();
    let parsed = parse_envelope(&value).unwrap();
    assert_eq!(
        canonical_bytes(&parsed.body).unwrap(),
        canonical_bytes(&body).unwrap()
    );
}

#[test]
fn parse_envelope_rejects_malformed() {
    // 非对象
    assert!(matches!(
        parse_envelope(&serde_json::json!("not-an-object")),
        Err(NodeSigViolation::Malformed(_))
    ));
    // 缺字段（strict：不给缺省猜测，canonical roundtrip 前提）
    let sk = random_key();
    let payload = std_payload();
    let body = NodeSigBody {
        v: 1,
        from: "node-a".into(),
        to: "".into(),
        id: "req-1".into(),
        action: "ping".into(),
        ts: now_unix(),
        ph: payload_digest_hex(&payload).unwrap(),
    };
    let env = sign_node_sig(&body, &sk).unwrap();
    let mut v = serde_json::to_value(&env).unwrap();
    v.as_object_mut().unwrap().remove("ph");
    assert!(matches!(
        parse_envelope(&v),
        Err(NodeSigViolation::Malformed(_))
    ));
    // 未知版本
    let mut v = serde_json::to_value(&env).unwrap();
    v["v"] = serde_json::json!(2);
    assert!(matches!(
        parse_envelope(&v),
        Err(NodeSigViolation::Malformed(_))
    ));
    // sig 非 hex → verify 阶段 Malformed（parse_envelope 只查形态与版本）
    let mut v = serde_json::to_value(&env).unwrap();
    v["sig"] = serde_json::json!("zzzz");
    let parsed = parse_envelope(&v).unwrap();
    let vk = hex::encode(public_key_bytes(sk.verifying_key()));
    assert!(matches!(
        verify_node_sig(&parsed, &vk),
        Err(NodeSigViolation::Malformed(_))
    ));
}

// ---------------------------------------------------------------------------
// 摘取 / 摘要
// ---------------------------------------------------------------------------

#[test]
fn extract_sig_removes_key_and_is_idempotent() {
    let mut payload = serde_json::json!({"task_id": "t-1", "_node_sig": {"v": 1}});
    let extracted = extract_sig(&mut payload);
    assert!(extracted.is_some());
    // 键已从载荷移除（handler 永不见 `_node_sig`）。
    assert!(payload.get("_node_sig").is_none());
    // 二次摘取 = None（幂等）。
    assert!(extract_sig(&mut payload).is_none());
    // 非对象载荷 = None（无法承载签名）。
    let mut scalar = serde_json::json!(42);
    assert!(extract_sig(&mut scalar).is_none());
    // null 签名值照常摘出（policy 侧缺失臂按 null 处理）。
    let mut with_null = serde_json::json!({"k": 1, "_node_sig": null});
    let v = extract_sig(&mut with_null).unwrap();
    assert!(v.is_null());
}

#[test]
fn payload_digest_hex_detects_tamper() {
    let p1 = std_payload();
    let d1 = payload_digest_hex(&p1).unwrap();
    let mut p2 = p1.clone();
    p2["content"] = serde_json::json!("tampered");
    let d2 = payload_digest_hex(&p2).unwrap();
    assert_ne!(d1, d2);
    // hex 形态 = 64 字符（SHA-256）。
    assert_eq!(d1.len(), 64);
}

// ---------------------------------------------------------------------------
// 签验 roundtrip
// ---------------------------------------------------------------------------

#[test]
fn sign_verify_roundtrip_ok() {
    let sk = random_key();
    let vk = hex::encode(public_key_bytes(sk.verifying_key()));
    let payload = std_payload();
    let body = NodeSigBody {
        v: 1,
        from: "node-a".into(),
        to: "node-b".into(),
        id: "req-1".into(),
        action: "peer_chat".into(),
        ts: now_unix(),
        ph: payload_digest_hex(&payload).unwrap(),
    };
    let env = sign_node_sig(&body, &sk).unwrap();
    verify_node_sig(&env, &vk).expect("合法签名必须通过");
    // 篡改 ph（载荷摘要）→ BadSignature。
    let mut tampered = env.clone();
    tampered.body.ph = "00".repeat(32);
    assert!(matches!(
        verify_node_sig(&tampered, &vk),
        Err(NodeSigViolation::BadSignature)
    ));
    // 换公钥（钉存钥与签发钥不一致）→ BadSignature。
    let other = random_key();
    let other_vk = hex::encode(public_key_bytes(other.verifying_key()));
    assert!(matches!(
        verify_node_sig(&env, &other_vk),
        Err(NodeSigViolation::BadSignature)
    ));
}

#[test]
fn signer_from_key_file_signs_verifiable_request() {
    let kf = make_key_file("signer");
    let signer = NodeSigSigner::from_key_file(&kf).expect("构造");
    // key_fp = SHA-256(65B SEC1) hex 小写（mandate 同口径）。
    assert_eq!(signer.key_fp.len(), 64);
    let payload = std_payload();
    let sig_value = signer
        .sign_for_request("node-a", "node-b", "req-7", "peer_chat", &payload)
        .expect("签名");
    // wire 形态：顶层 body 字段 + sig 收尾。
    assert_eq!(sig_value.get("v"), Some(&serde_json::json!(1)));
    assert_eq!(sig_value.get("from"), Some(&serde_json::json!("node-a")));
    assert_eq!(
        sig_value.get("ph").and_then(|v| v.as_str()).map(str::len),
        Some(64)
    );
    // 钉存同钥后 policy 全链应验过。
    let ws = temp_workspace("signer-pinned");
    mandate_pin_forced(&ws, "node-a", &signer.public_key).unwrap();
    let policy = policy_for(&ws, NodeSigMode::Require);
    policy
        .check(
            "node-a",
            "node-b",
            "req-7",
            "peer_chat",
            &payload,
            Some(&sig_value),
            now_unix(),
        )
        .expect("Require + 钉存同钥必须全链通过");
    cleanup(&ws);
}

// ---------------------------------------------------------------------------
// Policy：posture 三态 × 签名缺失
// ---------------------------------------------------------------------------

#[test]
fn policy_off_skips_all() {
    let ws = temp_workspace("policy-off");
    let policy = policy_for(&ws, NodeSigMode::Off);
    let payload = std_payload();
    // 缺失放行
    policy
        .check("node-a", "", "r1", "echo", &payload, None, now_unix())
        .expect("off + 缺失放行");
    // 垃圾签名也放行（off = 不验不拒回滚开关）。
    policy
        .check(
            "node-a",
            "",
            "r1",
            "echo",
            &payload,
            Some(&serde_json::json!({"garbage": true})),
            now_unix(),
        )
        .expect("off + 垃圾签名放行");
    cleanup(&ws);
}

#[test]
fn policy_verify_missing_sig_allows() {
    let ws = temp_workspace("policy-verify-missing");
    let policy = policy_for(&ws, NodeSigMode::Verify);
    let payload = std_payload();
    // 键缺席（None）→ 放行（旧行为字节兼容）。
    policy
        .check("node-a", "", "r1", "echo", &payload, None, now_unix())
        .expect("verify + 缺失放行");
    // 键在场但 null → 同缺失语义。
    policy
        .check(
            "node-a",
            "",
            "r1",
            "echo",
            &payload,
            Some(&serde_json::Value::Null),
            now_unix(),
        )
        .expect("verify + null 放行");
    cleanup(&ws);
}

#[test]
fn policy_require_missing_sig_rejects() {
    let ws = temp_workspace("policy-require-missing");
    let policy = policy_for(&ws, NodeSigMode::Require);
    let payload = std_payload();
    // 键缺席 → 拒（防剥离攻击）。
    let err = policy
        .check("node-a", "", "r1", "echo", &payload, None, now_unix())
        .unwrap_err();
    assert!(
        err.to_string().contains("节点签名缺失"),
        "require 缺失文案: {err}"
    );
    // null 同拒。
    assert!(
        policy
            .check(
                "node-a",
                "",
                "r1",
                "echo",
                &payload,
                Some(&serde_json::Value::Null),
                now_unix()
            )
            .is_err()
    );
    cleanup(&ws);
}

// ---------------------------------------------------------------------------
// Policy：钉存钥四态
// ---------------------------------------------------------------------------

#[test]
fn policy_verify_absent_pin_allows_dormant_regime() {
    let ws = temp_workspace("policy-verify-absent");
    // 簿缺席（trust.toml 不存在）= regime 休眠 → verify 放行。
    assert!(!trust_book_path(&ws).exists());
    let policy = policy_for(&ws, NodeSigMode::Verify);
    let sk = random_key();
    let payload = std_payload();
    let sig_value = signed_value(&sk, "node-x", "", "r1", "echo", &payload, now_unix());
    policy
        .check(
            "node-x",
            "",
            "r1",
            "echo",
            &payload,
            Some(&sig_value),
            now_unix(),
        )
        .expect("verify + 簿缺席 = 放行（regime 休眠）");
    cleanup(&ws);
}

#[test]
fn policy_require_absent_pin_rejects() {
    let ws = temp_workspace("policy-require-absent");
    let policy = policy_for(&ws, NodeSigMode::Require);
    let sk = random_key();
    let payload = std_payload();
    let sig_value = signed_value(&sk, "node-x", "", "r1", "echo", &payload, now_unix());
    assert!(matches!(
        policy.check(
            "node-x",
            "",
            "r1",
            "echo",
            &payload,
            Some(&sig_value),
            now_unix()
        ),
        Err(NodeSigViolation::NoPinnedKey)
    ));
    cleanup(&ws);
}

#[test]
fn policy_pinned_full_verify_ok() {
    let ws = temp_workspace("policy-pinned-ok");
    let kf = make_key_file("ppo");
    mandate_pin_forced(&ws, "node-a", &kf.public_key).unwrap();
    let sk = signing_key_from_hex(&kf.private_key).unwrap();
    let policy = policy_for(&ws, NodeSigMode::Verify);
    let payload = std_payload();
    let sig_value = signed_value(
        &sk,
        "node-a",
        "node-b",
        "req-3",
        "peer_chat",
        &payload,
        now_unix(),
    );
    policy
        .check(
            "node-a",
            "node-b",
            "req-3",
            "peer_chat",
            &payload,
            Some(&sig_value),
            now_unix(),
        )
        .expect("钉存同钥全链必须通过");
    cleanup(&ws);
}

#[test]
fn policy_rejects_payload_tamper_after_extract() {
    let ws = temp_workspace("policy-tamper");
    let kf = make_key_file("pt");
    mandate_pin_forced(&ws, "node-a", &kf.public_key).unwrap();
    let sk = signing_key_from_hex(&kf.private_key).unwrap();
    let policy = policy_for(&ws, NodeSigMode::Verify);
    let payload = std_payload();
    let sig_value = signed_value(&sk, "node-a", "", "r1", "echo", &payload, now_unix());
    // 签名对原载荷签，但 check 收到的是篡改后载荷 → PayloadMismatch。
    let mut tampered = payload.clone();
    tampered["content"] = serde_json::json!("evil");
    assert!(matches!(
        policy.check(
            "node-a",
            "",
            "r1",
            "echo",
            &tampered,
            Some(&sig_value),
            now_unix()
        ),
        Err(NodeSigViolation::PayloadMismatch)
    ));
    cleanup(&ws);
}

#[test]
fn policy_rejects_binding_mismatches() {
    let ws = temp_workspace("policy-bindings");
    let kf = make_key_file("pb");
    mandate_pin_forced(&ws, "node-a", &kf.public_key).unwrap();
    let sk = signing_key_from_hex(&kf.private_key).unwrap();
    let policy = policy_for(&ws, NodeSigMode::Verify);
    let payload = std_payload();
    let now = now_unix();
    // from 冒名：签名体 from=node-a，wire 声明 from=node-evil。
    let sig_value = signed_value(&sk, "node-a", "", "r1", "echo", &payload, now);
    assert!(matches!(
        policy.check(
            "node-evil",
            "",
            "r1",
            "echo",
            &payload,
            Some(&sig_value),
            now
        ),
        Err(NodeSigViolation::FromMismatch)
    ));
    // to 不匹配。
    let sig_value = signed_value(&sk, "node-a", "node-b", "r1", "echo", &payload, now);
    assert!(matches!(
        policy.check(
            "node-a",
            "node-c",
            "r1",
            "echo",
            &payload,
            Some(&sig_value),
            now
        ),
        Err(NodeSigViolation::ToMismatch)
    ));
    // id 不匹配（跨请求移植）。
    let sig_value = signed_value(&sk, "node-a", "", "r1", "echo", &payload, now);
    assert!(matches!(
        policy.check("node-a", "", "r2", "echo", &payload, Some(&sig_value), now),
        Err(NodeSigViolation::IdMismatch)
    ));
    // action 不匹配。
    let sig_value = signed_value(&sk, "node-a", "", "r1", "echo", &payload, now);
    assert!(matches!(
        policy.check("node-a", "", "r1", "other", &payload, Some(&sig_value), now),
        Err(NodeSigViolation::ActionMismatch)
    ));
    cleanup(&ws);
}

#[test]
fn policy_rejects_expired_and_not_yet_valid() {
    let ws = temp_workspace("policy-window");
    let kf = make_key_file("pw");
    mandate_pin_forced(&ws, "node-a", &kf.public_key).unwrap();
    let sk = signing_key_from_hex(&kf.private_key).unwrap();
    let policy = policy_for(&ws, NodeSigMode::Verify); // window_secs=300
    let payload = std_payload();
    let now = now_unix();
    // 过期：ts = now - 400，window 300 → now >= ts+300 → Expired。
    let old = signed_value(&sk, "node-a", "", "r1", "echo", &payload, now - 400);
    assert!(matches!(
        policy.check("node-a", "", "r1", "echo", &payload, Some(&old), now),
        Err(NodeSigViolation::Expired { .. })
    ));
    // 边界秒拒（now == ts + window → Expired，mandate 同纪律）。
    let edge = signed_value(&sk, "node-a", "", "r1", "echo", &payload, now - 300);
    assert!(matches!(
        policy.check("node-a", "", "r1", "echo", &payload, Some(&edge), now),
        Err(NodeSigViolation::Expired { .. })
    ));
    // 未生效：ts 超前超过 60s 容差 → NotYetValid。
    let future = signed_value(&sk, "node-a", "", "r1", "echo", &payload, now + 3600);
    assert!(matches!(
        policy.check("node-a", "", "r1", "echo", &payload, Some(&future), now),
        Err(NodeSigViolation::NotYetValid { .. })
    ));
    // 容差内（ts = now + 30）放行。
    let skew_ok = signed_value(&sk, "node-a", "", "r1", "echo", &payload, now + 30);
    policy
        .check("node-a", "", "r1", "echo", &payload, Some(&skew_ok), now)
        .expect("容差内时钟超前放行");
    cleanup(&ws);
}

#[test]
fn policy_revoked_rejects() {
    let ws = temp_workspace("policy-revoked");
    let kf = make_key_file("pr");
    mandate_pin_forced(&ws, "node-a", &kf.public_key).unwrap();
    mandate_revoke(&ws, "node-a").unwrap();
    let sk = signing_key_from_hex(&kf.private_key).unwrap();
    let policy = policy_for(&ws, NodeSigMode::Verify);
    let payload = std_payload();
    let sig_value = signed_value(&sk, "node-a", "", "r1", "echo", &payload, now_unix());
    // 吊销一票否决（verify 模式也拒——优先于其他臂）。
    assert!(matches!(
        policy.check(
            "node-a",
            "",
            "r1",
            "echo",
            &payload,
            Some(&sig_value),
            now_unix()
        ),
        Err(NodeSigViolation::Revoked)
    ));
    cleanup(&ws);
}

#[test]
fn policy_corrupt_book_fail_closed() {
    let ws = temp_workspace("policy-corrupt-book");
    let kf = make_key_file("pcb");
    let path = trust_book_path(&ws);
    std::fs::create_dir_all(path.parent().unwrap()).expect("mkdir");
    std::fs::write(&path, "{{ not toml").expect("write");
    let sk = signing_key_from_hex(&kf.private_key).unwrap();
    let payload = std_payload();
    let sig_value = signed_value(&sk, "node-a", "", "r1", "echo", &payload, now_unix());
    // Verify 与 Require 均拒不降级（坏簿 = regime 已激活而基础设施失效）。
    let policy_v = policy_for(&ws, NodeSigMode::Verify);
    assert!(matches!(
        policy_v.check(
            "node-a",
            "",
            "r1",
            "echo",
            &payload,
            Some(&sig_value),
            now_unix()
        ),
        Err(NodeSigViolation::TrustBookUnreadable)
    ));
    let policy_r = policy_for(&ws, NodeSigMode::Require);
    assert!(matches!(
        policy_r.check(
            "node-a",
            "",
            "r1",
            "echo",
            &payload,
            Some(&sig_value),
            now_unix()
        ),
        Err(NodeSigViolation::TrustBookUnreadable)
    ));
    cleanup(&ws);
}

#[test]
fn policy_wrong_pinned_key_rejects() {
    let ws = temp_workspace("policy-wrong-key");
    // 钉的是 node-b 的钥，签名由 node-a 的钥产出（冒名 + 钥不符）。
    let pinned = make_key_file("pwk-pinned");
    mandate_pin_forced(&ws, "node-a", &pinned.public_key).unwrap();
    let actual = make_key_file("pwk-actual");
    let sk = signing_key_from_hex(&actual.private_key).unwrap();
    let policy = policy_for(&ws, NodeSigMode::Verify);
    let payload = std_payload();
    let sig_value = signed_value(&sk, "node-a", "", "r1", "echo", &payload, now_unix());
    assert!(matches!(
        policy.check(
            "node-a",
            "",
            "r1",
            "echo",
            &payload,
            Some(&sig_value),
            now_unix()
        ),
        Err(NodeSigViolation::BadSignature)
    ));
    cleanup(&ws);
}

#[test]
fn violation_display_prefix_consistent() {
    // Display 前缀「节点签名拒绝: 」内建（wire error reason 统一定义）。
    assert!(
        NodeSigViolation::Revoked
            .to_string()
            .starts_with("节点签名拒绝: ")
    );
    assert!(
        NodeSigViolation::BadSignature
            .to_string()
            .starts_with("节点签名拒绝: ")
    );
    assert!(
        NodeSigViolation::FromMismatch
            .to_string()
            .starts_with("节点签名拒绝: ")
    );
    assert!(
        NodeSigViolation::Malformed("x".into())
            .to_string()
            .starts_with("节点签名拒绝: ")
    );
    assert!(
        NodeSigViolation::Expired { ts: 1, now: 2 }
            .to_string()
            .starts_with("节点签名拒绝: ")
    );
}

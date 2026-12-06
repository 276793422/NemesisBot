//! node_sig 裁剪态 shim 行为契约（批 0 编译裁剪 2026-12-06）。
//!
//! 契约 = **W1-W6 增强包之前的集群旧行为**：出站恒不签（signer 两条
//! 构造/签名路径诚实报错）、入站恒过（policy check 对任意 mode/时窗/
//! 缺签名载荷全放行）、wire 兼容契约保留（extract_sig 无条件摘键、
//! 纯函数面 sign/verify 往返可用、violation Display 文案逐字节一致）。

use super::*;
use crate::roaming::node_sig;

/// 测试用 P-256 身份钥（确定性种子；mandate 同源构造形态）。
fn test_signing_key(seed: u8) -> p256::ecdsa::SigningKey {
    p256::ecdsa::SigningKey::from_slice(&[seed; 32]).unwrap()
}

/// extract_sig 摘键契约：有键摘除（返回键值且原载荷不再含键）、无键恒
/// None、非对象载荷恒 None——dispatch 无条件先摘是 wire 契约，与合规
/// 增强无关，裁剪态照常工作。
#[test]
fn extract_sig_unconditional_contract() {
    let mut payload = serde_json::json!({"action": "ping", "_node_sig": {"v": 1}});
    let sig = extract_sig(&mut payload);
    assert!(sig.is_some(), "带签名键应摘出");
    assert!(
        payload.get(node_sig::PAYLOAD_KEY).is_none(),
        "摘除后 handler 视角不得再见签名键（wire 契约）"
    );
    let mut bare = serde_json::json!({"action": "ping"});
    assert!(extract_sig(&mut bare).is_none());
    let mut scalar = serde_json::Value::Null;
    assert!(extract_sig(&mut scalar).is_none());
}

/// B 端前置闸恒过：任意 mode/时窗、带签名/缺签名载荷全放行（旧行为）。
#[test]
fn policy_check_always_allows() {
    let payload = serde_json::json!({"action": "peer_chat"});
    for mode in [
        crate::config_loader::NodeSigMode::Off,
        crate::config_loader::NodeSigMode::Verify,
        crate::config_loader::NodeSigMode::Require,
    ] {
        let p = node_sig::NodeSigPolicy::new(std::env::temp_dir(), mode, 300);
        assert!(
            p.check(
                "node-a",
                "node-b",
                "req-1",
                "peer_chat",
                &payload,
                None,
                1_000
            )
            .is_ok(),
            "裁剪态 policy 恒过（mode={mode:?}、缺签名）"
        );
    }
    // 带（伪造的）签名载荷同样放行——不消费不验证。
    let sig = serde_json::json!({"v": 1, "sig": "deadbeef"});
    let p = node_sig::NodeSigPolicy::new(
        std::env::temp_dir(),
        crate::config_loader::NodeSigMode::Require,
        300,
    );
    assert!(
        p.check(
            "node-a",
            "node-b",
            "req-1",
            "peer_chat",
            &payload,
            Some(&sig),
            1_000
        )
        .is_ok(),
        "裁剪态带签名载荷同样恒过"
    );
}

/// A 端签名器诚实报缺：from_key_file 恒 Err（无装配路径）、
/// sign_for_request 恒 Err（防御性语义——公开类型面不撒谎）。
#[test]
fn signer_paths_honest_errors() {
    let kf = super::super::mandate::MandateKeyFile {
        private_key: "00".repeat(32),
        public_key: "04".to_string() + &"00".repeat(64),
        created_at: "2026-01-01T00:00:00Z".to_string(),
    };
    let err = node_sig::NodeSigSigner::from_key_file(&kf).unwrap_err();
    assert!(err.contains("未编译"), "报错文案须点明子系统未编译: {err}");
    // 即便手工拼一个 signer 实例（pub 字段），签名路径也恒 Err。
    let signer = node_sig::NodeSigSigner {
        key_fp: "fp".to_string(),
        public_key: "00".to_string(),
    };
    let payload = serde_json::json!({"action": "ping"});
    assert!(
        signer
            .sign_for_request("a", "b", "id", "ping", &payload)
            .is_err(),
        "签名路径恒 Err（防剥离攻击下的诚实语义）"
    );
}

/// 纯函数面往返：sign_node_sig 产物经 parse_envelope + verify_node_sig
/// 验过（密码学内核逐字节保留）；篡改载荷 → PayloadMismatch。
#[test]
fn pure_crypto_roundtrip_intact() {
    let sk = test_signing_key(1);
    let body = node_sig::NodeSigBody {
        v: 1,
        from: "node-a".into(),
        to: "node-b".into(),
        id: "req-9".into(),
        action: "peer_chat".into(),
        ts: 1_700_000_000,
        ph: node_sig::payload_digest_hex(&serde_json::json!({"k": 1})).unwrap(),
    };
    let env = node_sig::sign_node_sig(&body, &sk).unwrap();
    // 钉存钥 hex = SEC1 uncompressed 130 hex（verifying_key_from_hex 消费形态）。
    let pin_hex = hex::encode(sk.verifying_key().to_encoded_point(false).as_bytes());
    let parsed = node_sig::parse_envelope(&serde_json::to_value(&env).unwrap()).unwrap();
    node_sig::verify_node_sig(&parsed, &pin_hex).expect("原签验过");
    // 篡改 body → 签名失配（BadSignature——纯验证面只对账签名 vs body
    // 摘要，与真实现测试同构；ph 对账的 PayloadMismatch 在 dispatch
    // 前置闸 policy check 纯函数面，不在本函数）。
    let mut tampered = parsed.clone();
    tampered.body.action = "other".into();
    let err = node_sig::verify_node_sig(&tampered, &pin_hex).unwrap_err();
    assert_eq!(err, node_sig::NodeSigViolation::BadSignature);
    // 错误钉存钥 → BadSignature。
    let other_sk = test_signing_key(2);
    let err = node_sig::verify_node_sig(
        &parsed,
        &hex::encode(other_sk.verifying_key().to_encoded_point(false).as_bytes()),
    )
    .unwrap_err();
    assert_eq!(err, node_sig::NodeSigViolation::BadSignature);
}

/// Display 文案锚点（消费方日志/审计按文案定性——逐字节回归锁）。
#[test]
fn violation_display_anchors() {
    assert_eq!(
        node_sig::NodeSigViolation::NoPinnedKey.to_string(),
        "节点签名拒绝: 无钉存公钥（等待 announce 分发）"
    );
    assert_eq!(
        node_sig::NodeSigViolation::Expired { ts: 10, now: 999 }.to_string(),
        "节点签名拒绝: 已过期（ts=10+window <= now=999）"
    );
}

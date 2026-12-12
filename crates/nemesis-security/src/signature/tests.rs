use super::*;

#[test]
fn test_generate_key_pair() {
    let kp = generate_key_pair().unwrap();
    assert_eq!(kp.private_key.len(), 64);
    assert_eq!(kp.public_key.len(), 64);
}

/// Debug 脱敏回归锁：Debug 输出不得携带私钥任何片段（前缀也不行——
/// 日志聚合/错误上报路径可能把 Debug 产物带出去）。
#[test]
fn test_keypair_debug_redacts_private_key() {
    let kp = generate_key_pair().unwrap();
    let dbg = format!("{kp:?}");
    assert!(
        !dbg.contains(&kp.private_key),
        "Debug 不得包含私钥明文: {dbg}"
    );
    for i in (4..=16).step_by(4) {
        // BUG-20261210-013：片段扫描 haystack 剔除公钥字段——公钥按定义
        // 非秘密（下方断言要求原样展示），随机 keypair 下 priv[..4] 撞入
        // 64hex 公钥窗口的概率 ≈61/65536≈0.09%（CI 实证一次假红）；脱敏
        // 本体（private_key 字段）仍须零片段泄漏，故只在剔除公钥后的串上扫。
        let dbg_wo_pub = dbg.replace(&kp.public_key, "");
        assert!(
            !dbg_wo_pub.contains(&kp.private_key[..i]),
            "Debug 不得包含私钥前 {i} 字符片段: {dbg}"
        );
    }
    assert!(dbg.contains("<redacted"), "私钥以 redacted 形态展示: {dbg}");
    assert!(dbg.contains(&kp.public_key), "公钥非秘密，原样展示: {dbg}");
    // 存量行为面：Debug 脱敏不影响真实签名路径。
    let verifier = SignatureVerifier::new();
    verifier.add_trusted_key(&kp.public_key, "debug-redact-author");
    let sig = sign_content_hex("debug-redact-probe", &kp.private_key).unwrap();
    assert!(verifier.verify_signature("debug-redact-probe", &sig, &kp.public_key));
}

#[test]
fn test_sign_and_verify() {
    let kp = generate_key_pair().unwrap();
    let verifier = SignatureVerifier::new();
    verifier.add_trusted_key(&kp.public_key, "test-author");

    let content = "hello, this is a skill";
    let sig = sign_content_hex(content, &kp.private_key).unwrap();

    assert!(verifier.verify_signature(content, &sig, &kp.public_key));
}

#[test]
fn test_verify_rejects_untrusted_key() {
    let verifier = SignatureVerifier::new();
    let kp = generate_key_pair().unwrap();
    let content = "some content";
    let sig = sign_content_hex(content, &kp.private_key).unwrap();

    assert!(!verifier.verify_signature(content, &sig, &kp.public_key));
}

#[test]
fn test_verify_rejects_tampered_content() {
    let kp = generate_key_pair().unwrap();
    let verifier = SignatureVerifier::new();
    verifier.add_trusted_key(&kp.public_key, "author");

    let original = "original content";
    let sig = sign_content_hex(original, &kp.private_key).unwrap();

    assert!(!verifier.verify_signature("tampered content", &sig, &kp.public_key));
}

#[test]
fn test_forged_hash_signature_rejected() {
    // 回归锁：哈希"签名"（sha256(content||pubkey)）不是签名——
    // 公钥是公开信息（合法技能的.signature 里就带着受信公钥），任何人都
    // 能对任意内容算出这个哈希。旧实现把它当验签 fallback → 整个 Ed25519
    // 信任模型被架空（改内容 + 自算哈希 = valid + trusted）。修复 = 验签
    // 只认 Ed25519，哈希形态一律拒绝。
    let verifier = SignatureVerifier::new();
    let pk = "test-public-key-001";
    verifier.add_trusted_key(pk, "test-author");

    let content = "hello, this is a skill";
    // 攻击者视角：不需要任何私钥，受信公钥字符串 + 内容即可伪造。
    let mut hasher = sha2::Sha256::new();
    hasher.update(content.as_bytes());
    hasher.update(pk.as_bytes());
    let forged = hex_encode(&hasher.finalize());

    assert!(!verifier.verify_signature(content, &forged, pk));
    assert!(!verifier.verify_signature_bytes(content.as_bytes(), &forged, pk));
}

#[test]
fn test_trust_store_management() {
    let store = TrustStore::in_memory();
    assert!(store.key_count() == 0);

    store.add_key("key-a", "alice", TrustLevel::Community);
    store.add_key("key-b", "bob", TrustLevel::Verified);
    assert_eq!(store.key_count(), 2);
    assert!(store.is_trusted("key-a").1);
    assert!(store.is_trusted("key-b").1);
    assert!(!store.is_trusted("key-c").1);

    assert!(store.remove_key("alice"));
    assert_eq!(store.key_count(), 1);
    assert!(!store.is_trusted("key-a").1);

    let keys = store.list_keys();
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].public_key, "key-b");
    assert_eq!(keys[0].name, "bob");
}

#[test]
fn test_trust_levels() {
    let store = TrustStore::in_memory();
    store.add_key("key-1", "normal", TrustLevel::Community);
    store.add_key("key-2", "trusted", TrustLevel::Verified);

    assert_eq!(store.trust_level("key-1"), TrustLevel::Community);
    assert_eq!(store.trust_level("key-2"), TrustLevel::Verified);
    assert_eq!(store.trust_level("key-unknown"), TrustLevel::Unknown);
}

#[test]
fn test_verify_skill_legacy() {
    let kp = generate_key_pair().unwrap();
    let verifier = SignatureVerifier::new();
    verifier.add_trusted_key(&kp.public_key, "test-author");

    let content = "# My Skill\nHello world";
    let sig = sign_content_hex(content, &kp.private_key).unwrap();
    let result = verifier.verify_skill(content, &sig, &kp.public_key);

    assert!(result.valid);
    assert!(result.trusted);
    assert_eq!(result.trust_level, TrustLevel::Verified);
    assert!(result.error.is_empty());
}

#[test]
fn test_persistence() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("trust_store.json");

    let kp = generate_key_pair().unwrap();
    let sk_bytes = hex_decode_32(&kp.private_key).unwrap();
    let signing_key = SigningKey::from_bytes(&sk_bytes);
    let verifying_key = signing_key.verifying_key();
    let public_key_b64 = export_public_key(&verifying_key);

    {
        let store = TrustStore::new(Some(&path));
        store.add_key(&public_key_b64, "author1", TrustLevel::Verified);
        assert_eq!(store.key_count(), 1);
    }

    // Load from file
    let store2 = TrustStore::new(Some(&path));
    assert_eq!(store2.key_count(), 1);
    assert!(store2.is_trusted(&public_key_b64).1);
}

#[test]
fn test_revoke_key() {
    let store = TrustStore::in_memory();
    store.add_key("key-a", "alice", TrustLevel::Verified);
    assert!(store.is_trusted("key-a").1);

    store.revoke_key("alice").unwrap();
    assert!(!store.is_trusted("key-a").1);
    assert_eq!(store.trust_level("key-a"), TrustLevel::Revoked);
    assert_eq!(store.key_count(), 1); // Still in store, just revoked
}

#[test]
fn test_revoke_key_not_found() {
    let store = TrustStore::in_memory();
    assert!(store.revoke_key("nonexistent").is_err());
}

#[test]
fn test_remove_key_not_found() {
    let store = TrustStore::in_memory();
    assert!(!store.remove_key("nonexistent"));
}

#[test]
fn test_remove_key_by_public_key() {
    let store = TrustStore::in_memory();
    store.add_key("pk-abc", "alice", TrustLevel::Verified);
    assert!(store.remove_key_by_public_key("pk-abc"));
    assert!(!store.remove_key_by_public_key("pk-abc")); // already removed
}

#[test]
fn test_revoke_key_by_public_key() {
    let store = TrustStore::in_memory();
    store.add_key("pk-xyz", "bob", TrustLevel::Community);
    store.revoke_key_by_public_key("pk-xyz").unwrap();
    assert!(!store.is_trusted("pk-xyz").1);
    assert_eq!(store.trust_level("pk-xyz"), TrustLevel::Revoked);
}

#[test]
fn test_revoke_key_by_public_key_not_found() {
    let store = TrustStore::in_memory();
    assert!(store.revoke_key_by_public_key("nonexistent").is_err());
}

/// BUG-20261202-016 回归锁：hex64 公钥信任库查找/入库的大小写归一。
/// 验签侧（`from_str_radix`）大小写不敏感而查库侧原样精确匹配的不对称，
/// 让：①大写形态 trust 的密钥永远匹配不上小写形态的 sig 公钥（Verified
/// 徽标永不命中）；②库内小写吊销条目可被 sig 内 public_key 大写改写绕过
/// （Revoked→拒收变 Community→收录，改写不动签名、验签照过）；
/// ③trust-revoke 按大写形态查钥假阴性。canonical 归一后三面同堵。
#[test]
fn test_trust_store_hex64_case_insensitive_lookup() {
    let pair = generate_key_pair().expect("keygen");
    let lower = pair.public_key; // keygen 输出小写 hex64
    let upper = lower.to_ascii_uppercase();
    assert_ne!(lower, upper);

    // ① 小写入库（keygen/trust 常态）+ 大写查找/吊销/get_key 全命中。
    let ts = TrustStore::in_memory();
    ts.add_key(&lower, "author", TrustLevel::Verified);
    assert!(ts.is_trusted(&upper).1, "大写形态查找必须命中小写条目");
    assert_eq!(ts.trust_level(&upper), TrustLevel::Verified);
    assert!(
        ts.get_key(&upper).is_some(),
        "get_key 同族归一（吊销解析面）"
    );
    assert!(
        ts.revoke_key_by_public_key(&upper).is_ok(),
        "大写形态吊销必须命中小写条目"
    );
    assert_eq!(ts.trust_level(&lower), TrustLevel::Revoked);

    // ② 大写入库（手工输入 trust）+ 小写查找命中；入库即 canonical 形态。
    let ts = TrustStore::in_memory();
    ts.add_key(&upper, "author", TrustLevel::Verified);
    assert!(ts.is_trusted(&lower).1, "大写入库必须被小写形态命中");
    assert_eq!(
        ts.get_key(&lower).expect("命中").public_key,
        lower,
        "hex64 入库即 canonical 小写形态（trust-list/fingerprint 一致性）"
    );

    // ③ 非 hex64 键（skills base64 生态 / 测试杂形）不归一——原样精确
    // 匹配保持不变（base64 大小写敏感，折叠会错并不同钥）。
    let ts = TrustStore::in_memory();
    ts.add_key("AbCdEf", "legacy", TrustLevel::Verified);
    assert!(ts.is_trusted("AbCdEf").1);
    assert!(!ts.is_trusted("abcdef").1, "非 hex64 键不得大小写折叠");
    assert!(!ts.is_trusted(" AbCdEf ").1, "非 hex64 键不得 trim 归一");
}

#[test]
fn test_get_key_by_name() {
    let store = TrustStore::in_memory();
    store.add_key("key-a", "alice", TrustLevel::Verified);
    store.add_key("key-b", "bob", TrustLevel::Community);

    let found = store.get_key_by_name("alice");
    assert!(found.is_some());
    assert_eq!(found.unwrap().public_key, "key-a");

    assert!(store.get_key_by_name("charlie").is_none());
}

#[test]
fn test_compute_fingerprint() {
    let fp = compute_fingerprint("test-public-key");
    assert!(!fp.is_empty());
    assert_eq!(fp.len(), 64); // SHA-256 hex
}

#[test]
fn test_verification_result_ok() {
    let result = VerificationResult::ok("key-a", TrustLevel::Verified, 3);
    assert!(result.valid);
    assert_eq!(result.files_verified, 3);
    assert!(result.error.is_empty());
}

#[test]
fn test_verification_result_err() {
    let result = VerificationResult::err("signature mismatch");
    assert!(!result.valid);
    assert_eq!(result.error, "signature mismatch");
}

// ----- Full file-level tests -----

#[test]
fn test_sign_file_and_verify_file_with_key() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("test.txt");
    std::fs::write(&file_path, b"hello, this is a test file").unwrap();

    let kp = generate_key_pair().unwrap();
    let signing_key_bytes = hex_decode_32(&kp.private_key).unwrap();
    let signing_key = SigningKey::from_bytes(&signing_key_bytes);
    let verifying_key = signing_key.verifying_key();

    let sig = sign_file(&file_path, &signing_key).unwrap();
    assert_eq!(sig.len(), 64);

    let result = verify_file_with_key(&file_path, &verifying_key, &sig).unwrap();
    assert!(result.valid);
    assert_eq!(result.files_verified, 1);
}

#[test]
fn test_sign_file_tampered_content() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("test.txt");
    std::fs::write(&file_path, b"original content").unwrap();

    let kp = generate_key_pair().unwrap();
    let signing_key_bytes = hex_decode_32(&kp.private_key).unwrap();
    let signing_key = SigningKey::from_bytes(&signing_key_bytes);
    let verifying_key = signing_key.verifying_key();

    let sig = sign_file(&file_path, &signing_key).unwrap();

    // Tamper.
    std::fs::write(&file_path, b"tampered content").unwrap();

    let result = verify_file_with_key(&file_path, &verifying_key, &sig).unwrap();
    assert!(!result.valid);
}

#[test]
fn test_sign_file_nonexistent() {
    let kp = generate_key_pair().unwrap();
    let signing_key_bytes = hex_decode_32(&kp.private_key).unwrap();
    let signing_key = SigningKey::from_bytes(&signing_key_bytes);
    assert!(sign_file(Path::new("/nonexistent/file.txt"), &signing_key).is_err());
}

#[test]
fn test_verify_file_with_key_wrong_key() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("test.txt");
    std::fs::write(&file_path, b"hello").unwrap();

    let kp1 = generate_key_pair().unwrap();
    let kp2 = generate_key_pair().unwrap();
    let sk1_bytes = hex_decode_32(&kp1.private_key).unwrap();
    let sk1 = SigningKey::from_bytes(&sk1_bytes);
    let vk2_bytes = hex_decode_32(&kp2.public_key).unwrap();
    let vk2 = VerifyingKey::from_bytes(&vk2_bytes).unwrap();

    let sig = sign_file(&file_path, &sk1).unwrap();
    let result = verify_file_with_key(&file_path, &vk2, &sig).unwrap();
    assert!(!result.valid);
}

#[test]
fn test_sign_skill_and_verify_skill() {
    let dir = tempfile::tempdir().unwrap();
    let skill_dir = dir.path().join("myskill");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(skill_dir.join("SKILL.md"), "# My Skill\nA test skill.").unwrap();
    std::fs::write(skill_dir.join("config.json"), r#"{"name":"test"}"#).unwrap();

    let kp = generate_key_pair().unwrap();
    let signing_key_bytes = hex_decode_32(&kp.private_key).unwrap();
    let signing_key = SigningKey::from_bytes(&signing_key_bytes);
    let verifying_key = signing_key.verifying_key();
    let public_key_b64 = export_public_key(&verifying_key);

    // Sign the skill.
    sign_skill(&skill_dir, &signing_key, "test-signer").unwrap();

    // Verify.signature file was created.
    assert!(skill_dir.join(SIGNATURE_FILE_NAME).exists());

    // Create verifier and add key.
    let ts_path = dir.path().join("truststore.json");
    let v = Verifier::new(Config {
        enabled: true,
        strict: false,
        trust_store_path: ts_path.to_string_lossy().to_string(),
    })
    .unwrap();
    v.trust_store()
        .add_key(&public_key_b64, "test-signer", TrustLevel::Verified);

    let result = v.verify_skill(&skill_dir);
    assert!(result.valid);
    assert_eq!(result.signer, "test-signer");
    assert_eq!(result.trust_level, TrustLevel::Verified);
    assert!(result.files_verified >= 2);
}

#[test]
fn test_verify_skill_no_signature_file() {
    let dir = tempfile::tempdir().unwrap();
    let skill_dir = dir.path().join("nosig");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(skill_dir.join("SKILL.md"), "# Test").unwrap();

    let ts_path = dir.path().join("truststore.json");
    let v = Verifier::new(Config {
        enabled: true,
        strict: false,
        trust_store_path: ts_path.to_string_lossy().to_string(),
    })
    .unwrap();

    let result = v.verify_skill(&skill_dir);
    assert!(!result.valid);
    assert!(!result.error.is_empty());
}

#[test]
fn test_verify_skill_not_a_directory() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("notadir.txt");
    std::fs::write(&file_path, b"test").unwrap();

    let ts_path = dir.path().join("truststore.json");
    let v = Verifier::new(Config {
        enabled: true,
        strict: false,
        trust_store_path: ts_path.to_string_lossy().to_string(),
    })
    .unwrap();

    let result = v.verify_skill(&file_path);
    assert!(!result.valid);
}

#[test]
fn test_sign_skill_tampered_content() {
    let dir = tempfile::tempdir().unwrap();
    let skill_dir = dir.path().join("tampered");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(skill_dir.join("SKILL.md"), "original").unwrap();

    let kp = generate_key_pair().unwrap();
    let sk_bytes = hex_decode_32(&kp.private_key).unwrap();
    let signing_key = SigningKey::from_bytes(&sk_bytes);

    sign_skill(&skill_dir, &signing_key, "signer").unwrap();

    // Tamper.
    std::fs::write(skill_dir.join("SKILL.md"), "tampered").unwrap();

    let ts_path = dir.path().join("truststore.json");
    let v = Verifier::new(Config {
        enabled: true,
        strict: false,
        trust_store_path: ts_path.to_string_lossy().to_string(),
    })
    .unwrap();

    let result = v.verify_skill(&skill_dir);
    assert!(!result.valid);
}

#[test]
fn test_verifier_verify_file_with_trust_store() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("test.txt");
    std::fs::write(&file_path, b"hello world").unwrap();

    let kp = generate_key_pair().unwrap();
    let sk_bytes = hex_decode_32(&kp.private_key).unwrap();
    let signing_key = SigningKey::from_bytes(&sk_bytes);
    let verifying_key = signing_key.verifying_key();
    let public_key_b64 = export_public_key(&verifying_key);

    let ts_path = dir.path().join("truststore.json");
    let v = Verifier::new(Config {
        enabled: true,
        strict: false,
        trust_store_path: ts_path.to_string_lossy().to_string(),
    })
    .unwrap();
    v.trust_store()
        .add_key(&public_key_b64, "test-signer", TrustLevel::Community);

    let sig = sign_file(&file_path, &signing_key).unwrap();
    let result = v.verify_file(&file_path, &sig).unwrap();
    assert!(result.valid);
    assert_eq!(result.signer, "test-signer");
}

#[test]
fn test_verifier_verify_file_unknown_key() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("test.txt");
    std::fs::write(&file_path, b"hello").unwrap();

    let kp = generate_key_pair().unwrap();
    let sk_bytes = hex_decode_32(&kp.private_key).unwrap();
    let signing_key = SigningKey::from_bytes(&sk_bytes);

    let ts_path = dir.path().join("truststore.json");
    let v = Verifier::new(Config {
        enabled: true,
        strict: false,
        trust_store_path: ts_path.to_string_lossy().to_string(),
    })
    .unwrap();

    let sig = sign_file(&file_path, &signing_key).unwrap();
    let result = v.verify_file(&file_path, &sig).unwrap();
    assert!(!result.valid);
}

#[test]
fn test_verifier_verify_file_revoked_key() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("test.txt");
    std::fs::write(&file_path, b"hello").unwrap();

    let kp = generate_key_pair().unwrap();
    let sk_bytes = hex_decode_32(&kp.private_key).unwrap();
    let signing_key = SigningKey::from_bytes(&sk_bytes);
    let verifying_key = signing_key.verifying_key();
    let public_key_b64 = export_public_key(&verifying_key);

    let ts_path = dir.path().join("truststore.json");
    let v = Verifier::new(Config {
        enabled: true,
        strict: false,
        trust_store_path: ts_path.to_string_lossy().to_string(),
    })
    .unwrap();
    v.trust_store()
        .add_key(&public_key_b64, "revoke-me", TrustLevel::Verified);
    v.trust_store().revoke_key("revoke-me").unwrap();

    let sig = sign_file(&file_path, &signing_key).unwrap();
    let result = v.verify_file(&file_path, &sig).unwrap();
    assert!(!result.valid);
}

#[test]
fn test_export_import_public_key() {
    let kp = generate_key_pair().unwrap();
    let sk_bytes = hex_decode_32(&kp.private_key).unwrap();
    let signing_key = SigningKey::from_bytes(&sk_bytes);
    let verifying_key = signing_key.verifying_key();

    let exported = export_public_key(&verifying_key);
    assert!(!exported.is_empty());

    let imported = import_public_key(&exported).unwrap();
    assert_eq!(verifying_key.to_bytes(), imported.to_bytes());
}

#[test]
fn test_import_public_key_invalid_base64() {
    assert!(import_public_key("not-valid-base64!!!").is_err());
}

#[test]
fn test_import_public_key_wrong_size() {
    assert!(import_public_key("aG93ZHk=").is_err()); // "howdy" = 6 bytes
}

#[test]
fn test_import_public_key_empty_string() {
    assert!(import_public_key("").is_err());
}

#[test]
fn test_concurrent_trust_store_access() {
    use std::sync::Arc;
    use std::thread;

    let store = Arc::new(TrustStore::in_memory());
    let mut handles = Vec::new();

    for i in 0..10 {
        let s = Arc::clone(&store);
        handles.push(thread::spawn(move || {
            s.add_key(
                &format!("key-{}", i),
                &format!("name-{}", i),
                TrustLevel::Community,
            );
        }));
    }
    for _ in 0..10 {
        let s = Arc::clone(&store);
        handles.push(thread::spawn(move || {
            let _ = s.list_keys();
            let _ = s.key_count();
        }));
    }

    for h in handles {
        h.join().unwrap();
    }

    assert_eq!(store.key_count(), 10);
}

#[test]
fn test_trust_store_persistence_multiple_keys() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("trust.json");

    let mut public_keys = Vec::new();
    {
        let store = TrustStore::new(Some(&path));
        for i in 0..5 {
            let kp = generate_key_pair().unwrap();
            let sk_bytes = hex_decode_32(&kp.private_key).unwrap();
            let signing_key = SigningKey::from_bytes(&sk_bytes);
            let verifying_key = signing_key.verifying_key();
            let pk = export_public_key(&verifying_key);
            public_keys.push(pk.clone());
            store.add_key(&pk, &format!("name-{}", i), TrustLevel::Community);
        }
    }

    let store2 = TrustStore::new(Some(&path));
    assert_eq!(store2.key_count(), 5);
    for pk in &public_keys {
        assert!(store2.is_trusted(pk).1);
    }
}

#[test]
fn test_trust_store_persistence_skip_malformed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("trust.json");

    // Write a trust store with a malformed key entry.
    let content = r#"{"version":1,"keys":[{"public_key":"invalid-base64!!!","name":"bad","level":"community","added_at":"2026-01-01T00:00:00Z","fingerprint":"abc"}]}"#;
    std::fs::write(&path, content).unwrap();

    let store = TrustStore::new(Some(&path));
    assert_eq!(store.key_count(), 0);
}

#[test]
fn test_new_verifier_empty_trust_store() {
    let v = Verifier::new(Config {
        enabled: true,
        strict: false,
        trust_store_path: String::new(),
    })
    .unwrap();
    assert_eq!(v.trust_store().key_count(), 0);
}

#[test]
fn test_sign_skill_empty_directory() {
    let dir = tempfile::tempdir().unwrap();
    let skill_dir = dir.path().join("empty");
    std::fs::create_dir_all(&skill_dir).unwrap();

    let kp = generate_key_pair().unwrap();
    let sk_bytes = hex_decode_32(&kp.private_key).unwrap();
    let signing_key = SigningKey::from_bytes(&sk_bytes);

    sign_skill(&skill_dir, &signing_key, "signer").unwrap();
    assert!(skill_dir.join(SIGNATURE_FILE_NAME).exists());
}

// ---- Additional coverage tests ----

#[test]
fn test_trust_level_display() {
    assert_eq!(format!("{}", TrustLevel::Unknown), "unknown");
    assert_eq!(format!("{}", TrustLevel::Community), "community");
    assert_eq!(format!("{}", TrustLevel::Verified), "verified");
    assert_eq!(format!("{}", TrustLevel::Revoked), "revoked");
}

#[test]
fn test_trust_level_default() {
    assert_eq!(TrustLevel::default(), TrustLevel::Unknown);
}

#[test]
fn test_trust_level_serialization_roundtrip() {
    for level in [
        TrustLevel::Unknown,
        TrustLevel::Community,
        TrustLevel::Verified,
        TrustLevel::Revoked,
    ] {
        let json = serde_json::to_string(&level).unwrap();
        let parsed: TrustLevel = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, level);
    }
}

#[test]
fn test_trusted_key_serialization() {
    let key = TrustedKey {
        public_key: "test-key".to_string(),
        name: "test-author".to_string(),
        level: TrustLevel::Verified,
        added_at: "2026-01-01T00:00:00Z".to_string(),
        fingerprint: "abc123".to_string(),
    };
    let json = serde_json::to_string(&key).unwrap();
    let parsed: TrustedKey = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.public_key, "test-key");
    assert_eq!(parsed.name, "test-author");
    assert_eq!(parsed.level, TrustLevel::Verified);
}

#[test]
fn test_trust_store_is_trusted_unknown_key() {
    let store = TrustStore::in_memory();
    let (level, trusted) = store.is_trusted("nonexistent");
    assert_eq!(level, TrustLevel::Unknown);
    assert!(!trusted);
}

#[test]
fn test_trust_store_is_trusted_revoked_key() {
    let store = TrustStore::in_memory();
    store.add_key("key-1", "revoked-author", TrustLevel::Verified);
    store.revoke_key("revoked-author").unwrap();
    let (level, trusted) = store.is_trusted("key-1");
    assert_eq!(level, TrustLevel::Revoked);
    assert!(!trusted);
}

#[test]
fn test_trust_store_get_key_by_public_key() {
    let store = TrustStore::in_memory();
    store.add_key("pk-abc", "alice", TrustLevel::Community);

    // Keys can be found via get_key_by_name
    let found = store.get_key_by_name("alice");
    assert!(found.is_some());
    assert_eq!(found.unwrap().public_key, "pk-abc");
}

#[test]
fn test_verifier_config_enabled_field() {
    let config = Config {
        enabled: false,
        strict: true,
        trust_store_path: String::new(),
    };
    assert!(!config.enabled);
    assert!(config.strict);
}

#[test]
fn test_verifier_verify_file_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let ts_path = dir.path().join("truststore.json");
    let v = Verifier::new(Config {
        enabled: true,
        strict: false,
        trust_store_path: ts_path.to_string_lossy().to_string(),
    })
    .unwrap();

    let result = v.verify_file(Path::new("/nonexistent/file.txt"), b"somesig");
    // verify_file returns an error for nonexistent files
    assert!(result.is_err() || !result.unwrap().valid);
}

#[test]
fn test_signature_file_name_constant() {
    assert_eq!(SIGNATURE_FILE_NAME, ".signature");
}

#[test]
fn test_hex_decode_32_invalid_hex() {
    let result = hex_decode_32("not-valid-hex");
    assert!(result.is_err());
}

#[test]
fn test_hex_decode_32_wrong_length() {
    let result = hex_decode_32("abcd");
    assert!(result.is_err());
}

#[test]
fn test_sign_content_hex_roundtrip() {
    let kp = generate_key_pair().unwrap();
    let content = "test content for signing";
    let sig = sign_content_hex(content, &kp.private_key).unwrap();
    assert!(!sig.is_empty());
    assert_eq!(sig.len(), 128); // 64 bytes hex = 128 chars
}

#[test]
fn test_sign_content_hex_invalid_key() {
    let result = sign_content_hex("content", "invalid-key");
    assert!(result.is_err());
}

#[test]
fn test_compute_fingerprint_different_keys() {
    let fp1 = compute_fingerprint("key-1");
    let fp2 = compute_fingerprint("key-2");
    assert_ne!(fp1, fp2);
}

#[test]
fn test_signature_verifier_no_trusted_keys() {
    let verifier = SignatureVerifier::new();
    let kp = generate_key_pair().unwrap();
    let sig = sign_content_hex("content", &kp.private_key).unwrap();
    assert!(!verifier.verify_signature("content", &sig, &kp.public_key));
}

#[test]
fn test_signature_verifier_remove_trusted_key() {
    // 顺带：信任移除语义改用真实 Ed25519 签名验证
    // （旧版借哈希 fallback 凑断言，fallback 删除后该断言不再成立）。
    let verifier = SignatureVerifier::new();
    let kp = generate_key_pair().unwrap();
    verifier.add_trusted_key(&kp.public_key, "author-1");
    let sig = sign_content_hex("content", &kp.private_key).unwrap();
    assert!(verifier.verify_signature("content", &sig, &kp.public_key));

    assert!(verifier.trust_store.remove_key("author-1"));
    assert!(!verifier.verify_signature("content", &sig, &kp.public_key));
}

#[test]
fn test_verification_result_default_fields() {
    let result = VerificationResult::err("test");
    assert!(!result.valid);
    assert_eq!(result.trust_level, TrustLevel::Unknown);
    assert!(result.signer.is_empty());
    assert_eq!(result.error, "test");
    assert_eq!(result.files_verified, 0);
}

#[test]
fn test_verify_skill_not_strict_unknown_key() {
    let dir = tempfile::tempdir().unwrap();
    let skill_dir = dir.path().join("skill");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(skill_dir.join("SKILL.md"), "# Test").unwrap();

    let kp = generate_key_pair().unwrap();
    let sk_bytes = hex_decode_32(&kp.private_key).unwrap();
    let signing_key = SigningKey::from_bytes(&sk_bytes);
    sign_skill(&skill_dir, &signing_key, "unknown-signer").unwrap();

    let ts_path = dir.path().join("ts.json");
    let v = Verifier::new(Config {
        enabled: true,
        strict: false, // not strict -> should report valid but unknown trust
        trust_store_path: ts_path.to_string_lossy().to_string(),
    })
    .unwrap();

    let result = v.verify_skill(&skill_dir);
    // Not strict: valid signature but key not in trust store
    assert!(result.valid);
    assert_eq!(result.trust_level, TrustLevel::Unknown);
}

#[test]
fn test_verifier_no_signature_file_returns_invalid() {
    let dir = tempfile::tempdir().unwrap();
    let skill_dir = dir.path().join("skill");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(skill_dir.join("SKILL.md"), "# Test").unwrap();
    // No.signature file

    let ts_path = dir.path().join("truststore.json");
    let v = Verifier::new(Config {
        enabled: true,
        strict: false,
        trust_store_path: ts_path.to_string_lossy().to_string(),
    })
    .unwrap();

    let result = v.verify_skill(&skill_dir);
    assert!(!result.valid);
    assert!(result.error.contains("no signature file"));
}

#[test]
fn test_algorithm_name_constant() {
    assert_eq!(ALGORITHM_NAME, "ed25519");
}

// ============================================================
// Additional tests for 95%+ coverage
// ============================================================

#[test]
fn test_sign_skill_creates_signature_file_with_correct_format() {
    let dir = tempfile::tempdir().unwrap();
    let skill_dir = dir.path().join("sigtest");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(skill_dir.join("SKILL.md"), "# Test Skill\nContent here.").unwrap();
    std::fs::write(skill_dir.join("data.json"), r#"{"version":"1.0"}"#).unwrap();

    let kp = generate_key_pair().unwrap();
    let sk_bytes = hex_decode_32(&kp.private_key).unwrap();
    let signing_key = SigningKey::from_bytes(&sk_bytes);

    sign_skill(&skill_dir, &signing_key, "test-author").unwrap();

    // Verify.signature file exists and is valid JSON
    let sig_path = skill_dir.join(SIGNATURE_FILE_NAME);
    assert!(sig_path.exists());
    let content = std::fs::read_to_string(&sig_path).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
    assert_eq!(parsed["algorithm"], "ed25519");
    assert_eq!(parsed["signer_name"], "test-author");
    assert!(parsed["signature"].is_string());
    assert!(parsed["public_key"].is_string());
    assert!(parsed["file_count"].is_number());
    assert!(parsed["signed_at"].is_string());
    assert!(parsed["hash"].is_string());
}

#[test]
fn test_verifier_strict_mode_unknown_key_untrusted() {
    let dir = tempfile::tempdir().unwrap();
    let skill_dir = dir.path().join("strict-skill");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(skill_dir.join("SKILL.md"), "# Test").unwrap();

    let kp = generate_key_pair().unwrap();
    let sk_bytes = hex_decode_32(&kp.private_key).unwrap();
    let signing_key = SigningKey::from_bytes(&sk_bytes);

    sign_skill(&skill_dir, &signing_key, "unknown-signer").unwrap();

    let ts_path = dir.path().join("ts.json");
    let v = Verifier::new(Config {
        enabled: true,
        strict: true, // strict mode
        trust_store_path: ts_path.to_string_lossy().to_string(),
    })
    .unwrap();

    let result = v.verify_skill(&skill_dir);
    // Signature is cryptographically valid but signer is unknown (not trusted)
    assert!(result.valid); // signature is valid
    assert_eq!(result.trust_level, TrustLevel::Unknown); // but not trusted
    assert_eq!(result.signer, "unknown-signer");
}

#[test]
fn test_signature_verifier_default() {
    let verifier = SignatureVerifier::default();
    assert_eq!(verifier.trust_store_ref().key_count(), 0);
}

#[test]
fn test_signature_verifier_with_trust_store() {
    let store = TrustStore::in_memory();
    store.add_key("key-a", "alice", TrustLevel::Verified);
    let verifier = SignatureVerifier::with_trust_store(store);
    assert_eq!(verifier.trust_store_ref().key_count(), 1);
}

#[test]
fn test_signature_verifier_with_persistence() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ts.json");
    let verifier = SignatureVerifier::with_persistence(&path);
    assert_eq!(verifier.trust_store_ref().key_count(), 0);
}

#[test]
fn test_verify_skill_legacy_untrusted_key() {
    let verifier = SignatureVerifier::new();
    let kp = generate_key_pair().unwrap();
    // Don't add key to trust store
    let content = "# My Skill";
    let sig = sign_content_hex(content, &kp.private_key).unwrap();
    let result = verifier.verify_skill(content, &sig, &kp.public_key);
    assert!(!result.valid);
    assert!(!result.trusted);
    assert_eq!(result.trust_level, TrustLevel::Unknown);
    assert!(!result.error.is_empty());
}

#[test]
fn test_verify_skill_legacy_valid_trusted() {
    let verifier = SignatureVerifier::new();
    let kp = generate_key_pair().unwrap();
    verifier.add_trusted_key(&kp.public_key, "test-author");
    let content = "# My Skill";
    let sig = sign_content_hex(content, &kp.private_key).unwrap();
    let result = verifier.verify_skill(content, &sig, &kp.public_key);
    assert!(result.valid);
    assert!(result.trusted);
    assert_eq!(result.trust_level, TrustLevel::Verified);
    assert!(result.error.is_empty());
}

#[test]
fn test_verify_skill_legacy_wrong_content() {
    let verifier = SignatureVerifier::new();
    let kp = generate_key_pair().unwrap();
    verifier.add_trusted_key(&kp.public_key, "test-author");
    let sig = sign_content_hex("original content", &kp.private_key).unwrap();
    let result = verifier.verify_skill("wrong content", &sig, &kp.public_key);
    assert!(!result.valid);
}

#[test]
fn test_trust_store_get_key_by_name_not_found() {
    let store = TrustStore::in_memory();
    assert!(store.get_key_by_name("nonexistent").is_none());
}

#[test]
fn test_trust_store_add_multiple_same_name_different_keys() {
    let store = TrustStore::in_memory();
    store.add_key("key-1", "alice", TrustLevel::Community);
    store.add_key("key-2", "alice", TrustLevel::Verified);
    // Both keys are stored since they have different public_key values
    assert_eq!(store.key_count(), 2);
    // get_key_by_name returns a match（BUG-20261122-012 起 = (added_at,
    // public_key) 字典序最早者，确定序而非 HashMap 迭代序任意首个）。
    let key = store.get_key_by_name("alice");
    assert!(key.is_some());
}

#[test]
fn test_hex_decode_vec_valid() {
    let result = hex_decode_vec("48656c6c6f");
    assert!(result.is_ok());
    assert_eq!(result.unwrap(), b"Hello");
}

#[test]
fn test_hex_decode_vec_odd_length() {
    let result = hex_decode_vec("abc");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("odd hex length"));
}

#[test]
fn test_hex_decode_vec_invalid_chars() {
    let result = hex_decode_vec("ghij");
    assert!(result.is_err());
}

#[test]
fn test_sign_content_hex_produces_128_char_hex() {
    let kp = generate_key_pair().unwrap();
    let sig = sign_content_hex("content", &kp.private_key).unwrap();
    assert_eq!(sig.len(), 128);
    // Should be valid hex
    for c in sig.chars() {
        assert!(c.is_ascii_hexdigit(), "char '{}' is not hex", c);
    }
}

#[test]
fn test_verifier_verify_file_corrupt_signature() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("test.txt");
    std::fs::write(&file_path, b"hello world").unwrap();

    let ts_path = dir.path().join("truststore.json");
    let v = Verifier::new(Config {
        enabled: true,
        strict: false,
        trust_store_path: ts_path.to_string_lossy().to_string(),
    })
    .unwrap();

    // Pass a corrupt signature (wrong length)
    let result = v.verify_file(&file_path, b"corrupt_sig");
    // Should return error or invalid result
    assert!(result.is_err() || !result.as_ref().unwrap().valid);
}

#[test]
fn test_trust_store_list_keys_empty() {
    let store = TrustStore::in_memory();
    let keys = store.list_keys();
    assert!(keys.is_empty());
}

#[test]
fn test_verifier_verify_file_with_strict_mode() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("test.txt");
    std::fs::write(&file_path, b"hello world").unwrap();

    let kp = generate_key_pair().unwrap();
    let sk_bytes = hex_decode_32(&kp.private_key).unwrap();
    let signing_key = SigningKey::from_bytes(&sk_bytes);
    let verifying_key = signing_key.verifying_key();
    let public_key_b64 = export_public_key(&verifying_key);

    let ts_path = dir.path().join("truststore.json");
    let v = Verifier::new(Config {
        enabled: true,
        strict: true,
        trust_store_path: ts_path.to_string_lossy().to_string(),
    })
    .unwrap();
    // Don't add key - strict mode should reject unknown keys
    v.trust_store()
        .add_key(&public_key_b64, "test-signer", TrustLevel::Verified);

    let sig = sign_file(&file_path, &signing_key).unwrap();
    let result = v.verify_file(&file_path, &sig).unwrap();
    assert!(result.valid);
}

#[test]
fn test_sign_file_empty_content() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("empty.txt");
    std::fs::write(&file_path, b"").unwrap();

    let kp = generate_key_pair().unwrap();
    let sk_bytes = hex_decode_32(&kp.private_key).unwrap();
    let signing_key = SigningKey::from_bytes(&sk_bytes);
    let verifying_key = signing_key.verifying_key();

    let sig = sign_file(&file_path, &signing_key).unwrap();
    let result = verify_file_with_key(&file_path, &verifying_key, &sig).unwrap();
    assert!(result.valid);
}

#[test]
fn test_verifier_verify_skill_with_tampered_signature_file() {
    let dir = tempfile::tempdir().unwrap();
    let skill_dir = dir.path().join("tampered_sig");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(skill_dir.join("SKILL.md"), "# Test").unwrap();

    let kp = generate_key_pair().unwrap();
    let sk_bytes = hex_decode_32(&kp.private_key).unwrap();
    let signing_key = SigningKey::from_bytes(&sk_bytes);

    sign_skill(&skill_dir, &signing_key, "signer").unwrap();

    // Tamper with the.signature file
    let sig_path = skill_dir.join(SIGNATURE_FILE_NAME);
    let mut content: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&sig_path).unwrap()).unwrap();
    content["signature"] = serde_json::json!("aaaa0000bbbb1111");
    std::fs::write(&sig_path, serde_json::to_string(&content).unwrap()).unwrap();

    let ts_path = dir.path().join("truststore.json");
    let v = Verifier::new(Config {
        enabled: true,
        strict: false,
        trust_store_path: ts_path.to_string_lossy().to_string(),
    })
    .unwrap();

    let result = v.verify_skill(&skill_dir);
    assert!(!result.valid);
}

#[test]
fn test_verifier_verify_skill_with_invalid_signature_json() {
    let dir = tempfile::tempdir().unwrap();
    let skill_dir = dir.path().join("invalid_sig");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(skill_dir.join("SKILL.md"), "# Test").unwrap();
    // Write invalid JSON as.signature
    std::fs::write(skill_dir.join(SIGNATURE_FILE_NAME), "not valid json {{{{").unwrap();

    let ts_path = dir.path().join("truststore.json");
    let v = Verifier::new(Config {
        enabled: true,
        strict: false,
        trust_store_path: ts_path.to_string_lossy().to_string(),
    })
    .unwrap();

    let result = v.verify_skill(&skill_dir);
    assert!(!result.valid);
}

#[test]
fn test_trust_level_equality() {
    assert_eq!(TrustLevel::Verified, TrustLevel::Verified);
    assert_eq!(TrustLevel::Unknown, TrustLevel::Unknown);
    assert_ne!(TrustLevel::Verified, TrustLevel::Community);
    assert_ne!(TrustLevel::Community, TrustLevel::Unknown);
    assert_ne!(TrustLevel::Unknown, TrustLevel::Revoked);
}

#[test]
fn test_trusted_key_all_fields() {
    let key = TrustedKey {
        public_key: "pk-123".to_string(),
        name: "author".to_string(),
        level: TrustLevel::Community,
        added_at: "2026-01-15T10:30:00Z".to_string(),
        fingerprint: "abc123def456".to_string(),
    };
    assert_eq!(key.public_key, "pk-123");
    assert_eq!(key.name, "author");
    assert_eq!(key.level, TrustLevel::Community);
    assert_eq!(key.added_at, "2026-01-15T10:30:00Z");
    assert_eq!(key.fingerprint, "abc123def456");
}

#[test]
fn test_verification_result_ok_with_all_fields() {
    let result = VerificationResult::ok("key-a", TrustLevel::Verified, 5);
    assert!(result.valid);
    assert_eq!(result.signer, "key-a");
    assert_eq!(result.trust_level, TrustLevel::Verified);
    assert_eq!(result.files_verified, 5);
    assert_eq!(result.algorithm, "ed25519");
    assert!(result.error.is_empty());
    assert!(!result.timestamp.is_empty());
}

#[test]
fn test_verification_result_err_message() {
    let result = VerificationResult::err("something broke");
    assert!(!result.valid);
    assert_eq!(result.error, "something broke");
    assert_eq!(result.trust_level, TrustLevel::Unknown);
    assert_eq!(result.files_verified, 0);
    assert!(result.signer.is_empty());
    assert_eq!(result.algorithm, "ed25519");
    assert_eq!(result.files_verified, 0);
    assert!(result.signer.is_empty());
}

#[test]
fn test_sign_skill_with_many_files() {
    let dir = tempfile::tempdir().unwrap();
    let skill_dir = dir.path().join("bigskill");
    std::fs::create_dir_all(&skill_dir).unwrap();
    for i in 0..10 {
        std::fs::write(
            skill_dir.join(format!("file{}.txt", i)),
            format!("content {}", i),
        )
        .unwrap();
    }

    let kp = generate_key_pair().unwrap();
    let sk_bytes = hex_decode_32(&kp.private_key).unwrap();
    let signing_key = SigningKey::from_bytes(&sk_bytes);
    let verifying_key = signing_key.verifying_key();
    let public_key_b64 = export_public_key(&verifying_key);

    sign_skill(&skill_dir, &signing_key, "multi-author").unwrap();

    let ts_path = dir.path().join("truststore.json");
    let v = Verifier::new(Config {
        enabled: true,
        strict: false,
        trust_store_path: ts_path.to_string_lossy().to_string(),
    })
    .unwrap();
    v.trust_store()
        .add_key(&public_key_b64, "multi-author", TrustLevel::Verified);

    let result = v.verify_skill(&skill_dir);
    assert!(result.valid);
    assert!(result.files_verified >= 10);
}

#[test]
fn test_sign_skill_overwrites_existing_signature() {
    let dir = tempfile::tempdir().unwrap();
    let skill_dir = dir.path().join("resign");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(skill_dir.join("SKILL.md"), "# V1").unwrap();

    let kp = generate_key_pair().unwrap();
    let sk_bytes = hex_decode_32(&kp.private_key).unwrap();
    let signing_key = SigningKey::from_bytes(&sk_bytes);

    sign_skill(&skill_dir, &signing_key, "author-v1").unwrap();
    let sig1 = std::fs::read_to_string(skill_dir.join(SIGNATURE_FILE_NAME)).unwrap();

    // Modify and re-sign
    std::fs::write(skill_dir.join("SKILL.md"), "# V2").unwrap();
    sign_skill(&skill_dir, &signing_key, "author-v2").unwrap();
    let sig2 = std::fs::read_to_string(skill_dir.join(SIGNATURE_FILE_NAME)).unwrap();

    assert_ne!(sig1, sig2);
}

#[test]
fn test_import_export_roundtrip_multiple_keys() {
    for _ in 0..5 {
        let kp = generate_key_pair().unwrap();
        let sk_bytes = hex_decode_32(&kp.private_key).unwrap();
        let signing_key = SigningKey::from_bytes(&sk_bytes);
        let verifying_key = signing_key.verifying_key();
        let exported = export_public_key(&verifying_key);
        let imported = import_public_key(&exported).unwrap();
        assert_eq!(verifying_key.to_bytes(), imported.to_bytes());
    }
}

// ============================================================
// TrustStore save/load error arms + defaults (push)
// ============================================================

#[test]
fn test_trust_store_file_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ts.json");
    let store = TrustStore::new(Some(&path));
    assert_eq!(store.file_path(), Some(path.as_path()));

    let mem = TrustStore::in_memory();
    assert!(mem.file_path().is_none());
}

#[test]
fn test_trust_store_default_is_in_memory() {
    let store = TrustStore::default();
    assert_eq!(store.key_count(), 0);
    assert!(store.file_path().is_none());
}

#[test]
fn test_verifier_config_default() {
    let cfg = Config::default();
    assert!(cfg.enabled);
    assert!(!cfg.strict);
    assert!(cfg.trust_store_path.is_empty());
}

#[test]
fn test_verification_result_err_with_files() {
    let result = VerificationResult::err_with_files("content mismatch", 7);
    assert!(!result.valid);
    assert_eq!(result.error, "content mismatch");
    assert_eq!(result.files_verified, 7);
    assert_eq!(result.trust_level, TrustLevel::Unknown);
    assert_eq!(result.algorithm, "ed25519");
    assert!(result.signer.is_empty());
    assert!(!result.timestamp.is_empty());
}

#[test]
fn test_trust_store_save_parent_is_file_errors() {
    // path 的父目录是个文件 → create_dir_all Err → save Err（save 私有，
    // 同模块测试可直接调用观察 Err，而非只能靠 `let _ =` 吞掉）。
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("blocker.txt");
    std::fs::write(&blocker, "i am a file").unwrap();
    let path = blocker.join("ts.json");
    let store = TrustStore::new(Some(&path));
    let err = store.save().unwrap_err();
    assert!(!err.is_empty(), "save must fail when parent is a file");
    // 内存操作不受影响
    store.add_key("key-a", "alice", TrustLevel::Verified);
    assert_eq!(store.key_count(), 1);
    assert!(!path.exists());
}

#[test]
fn test_trust_store_save_rename_to_directory_errors() {
    // 目标 path 是已存在目录 → rename(tmp→目录) 失败 → 诚实报错 + 无 tmp 残留。
    // 统一原子写入后错误文本走 helper 契约
    // （"atomic write {path}: rename: …"），旧自制实现的固定
    // `store_dir.tmp` 名不复存在——残留断言改按唯一临时名前缀 `.tmp-` glob。
    let dir = tempfile::tempdir().unwrap();
    let store_dir = dir.path().join("store_dir");
    std::fs::create_dir_all(&store_dir).unwrap();
    let store = TrustStore::new(Some(&store_dir));
    store.add_key("key-a", "alice", TrustLevel::Verified);
    // 再显式调一次观察错误文本
    let err = store.save().unwrap_err();
    assert!(
        err.contains("atomic write") && err.contains("rename"),
        "unexpected error: {err}"
    );
    // 成功/失败后都不允许遗留任何唯一临时文件
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "no tmp leftovers allowed, found: {:?}",
        leftovers.iter().map(|e| e.file_name()).collect::<Vec<_>>()
    );
}

#[test]
fn test_trust_store_load_empty_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ts.json");
    std::fs::write(&path, "").unwrap();
    let store = TrustStore::new(Some(&path));
    assert_eq!(store.key_count(), 0);
    // 空文件加载后 store 仍可正常写读。key 必须用**真 hex 公钥**：
    // load() 侧会对每条 key 做 hex+Ed25519 校验并跳过坏条目（见
    // signature.rs load 注释），假串 "key-a" 会在重载时被跳过 → 0。
    let kp = generate_key_pair().unwrap();
    store.add_key(&kp.public_key, "alice", TrustLevel::Verified);
    let store2 = TrustStore::new(Some(&path));
    assert_eq!(store2.key_count(), 1);
}

// ============================================================
// verify_skill error-envelope arms (push)
// ============================================================

fn make_verifier(dir: &Path) -> Verifier {
    Verifier::new(Config {
        enabled: true,
        strict: false,
        trust_store_path: dir.join("truststore.json").to_string_lossy().to_string(),
    })
    .unwrap()
}

fn write_envelope(skill: &Path, algorithm: &str, public_key: &str, signature: &str) {
    let env = serde_json::json!({
        "algorithm": algorithm,
        "signature": signature,
        "public_key": public_key,
        "signer_name": "tester",
        "signed_at": "2026-01-01T00:00:00Z",
        "file_count": 1,
        "hash": "00",
    });
    std::fs::write(skill.join(SIGNATURE_FILE_NAME), env.to_string()).unwrap();
}

fn make_skill_dir(dir: &Path, name: &str) -> std::path::PathBuf {
    let skill = dir.join(name);
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("SKILL.md"), "# Test").unwrap();
    skill
}

#[test]
fn test_verify_skill_path_not_exists() {
    let dir = tempfile::tempdir().unwrap();
    let v = make_verifier(dir.path());
    let result = v.verify_skill(&dir.path().join("definitely_missing_skill"));
    assert!(!result.valid);
    assert!(
        result.error.contains("cannot access skill path"),
        "error: {}",
        result.error
    );
    assert_eq!(result.files_verified, 0);
}

#[test]
fn test_verify_skill_signature_file_is_directory() {
    // .signature 是目录 → read_to_string Err（非 NotFound）→ read-error 分支。
    let dir = tempfile::tempdir().unwrap();
    let skill = make_skill_dir(dir.path(), "sigdir");
    std::fs::create_dir_all(skill.join(SIGNATURE_FILE_NAME)).unwrap();
    let v = make_verifier(dir.path());
    let result = v.verify_skill(&skill);
    assert!(!result.valid);
    assert!(
        result.error.contains("cannot read signature file"),
        "error: {}",
        result.error
    );
}

#[test]
fn test_verify_skill_unsupported_algorithm() {
    let dir = tempfile::tempdir().unwrap();
    let skill = make_skill_dir(dir.path(), "algoal");
    write_envelope(&skill, "rsa4096", "AAAA", "AAAA");
    let v = make_verifier(dir.path());
    let result = v.verify_skill(&skill);
    assert!(!result.valid);
    assert!(
        result.error.contains("unsupported algorithm: rsa4096"),
        "error: {}",
        result.error
    );
    assert_eq!(result.algorithm, "rsa4096");
}

#[test]
fn test_verify_skill_invalid_public_key_b64() {
    let dir = tempfile::tempdir().unwrap();
    let skill = make_skill_dir(dir.path(), "badpk");
    write_envelope(&skill, "ed25519", "not-base64!!!", "AAAA");
    let v = make_verifier(dir.path());
    let result = v.verify_skill(&skill);
    assert!(!result.valid);
    assert!(
        result.error.contains("invalid public key in signature"),
        "error: {}",
        result.error
    );
}

#[test]
fn test_verify_skill_invalid_signature_b64() {
    let dir = tempfile::tempdir().unwrap();
    let skill = make_skill_dir(dir.path(), "badsig");
    // public_key 必须合法（32 字节 b64），否则走不到 signature 解码分支
    let kp = generate_key_pair().unwrap();
    let sk_bytes = hex_decode_32(&kp.private_key).unwrap();
    let signing_key = SigningKey::from_bytes(&sk_bytes);
    let valid_pk = export_public_key(&signing_key.verifying_key());
    write_envelope(&skill, "ed25519", &valid_pk, "%%%not-base64%%%");
    let v = make_verifier(dir.path());
    let result = v.verify_skill(&skill);
    assert!(!result.valid);
    assert!(
        result.error.contains("invalid signature encoding"),
        "error: {}",
        result.error
    );
}

#[test]
fn test_verify_skill_signature_by_wrong_key() {
    // envelope 的 hash 与内容一致，但公钥被换成另一个人的 →
    // hash 校验通过、Ed25519 验签失败 → "signature verification failed"。
    let dir = tempfile::tempdir().unwrap();
    let skill = make_skill_dir(dir.path(), "wrongkey");

    let kp_a = generate_key_pair().unwrap();
    let sk_a = SigningKey::from_bytes(&hex_decode_32(&kp_a.private_key).unwrap());
    sign_skill(&skill, &sk_a, "signer-a").unwrap();

    // 篡改 envelope：只换 public_key 为 B 的
    let kp_b = generate_key_pair().unwrap();
    let sk_b = SigningKey::from_bytes(&hex_decode_32(&kp_b.private_key).unwrap());
    let pk_b = export_public_key(&sk_b.verifying_key());

    let sig_path = skill.join(SIGNATURE_FILE_NAME);
    let mut env: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&sig_path).unwrap()).unwrap();
    env["public_key"] = serde_json::json!(pk_b);
    std::fs::write(&sig_path, env.to_string()).unwrap();

    let v = make_verifier(dir.path());
    let result = v.verify_skill(&skill);
    assert!(!result.valid);
    assert!(
        result.error.contains("signature verification failed"),
        "error: {}",
        result.error
    );
    assert!(result.files_verified >= 1);
}

// ============================================================
// verify_file fall-through / verify_file_with_key length arm
// ============================================================

#[test]
fn test_verify_file_non_matching_key_in_store_falls_through() {
    // store 里有未吊销的合法 key，但签名不匹配 / 长度不对 →
    // 逐 key 落空后走到最终 invalid（覆盖 for 循环体三层 if 的穿透路径）。
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("test.txt");
    std::fs::write(&file_path, b"hello").unwrap();

    let kp1 = generate_key_pair().unwrap();
    let sk1 = SigningKey::from_bytes(&hex_decode_32(&kp1.private_key).unwrap());
    let pk1_b64 = export_public_key(&sk1.verifying_key());

    let kp2 = generate_key_pair().unwrap();
    let sk2 = SigningKey::from_bytes(&hex_decode_32(&kp2.private_key).unwrap());
    let wrong_key_sig = sign_file(&file_path, &sk2).unwrap();

    let v = make_verifier(dir.path());
    v.trust_store()
        .add_key(&pk1_b64, "alice", TrustLevel::Verified);

    // 64 字节但由别的 key 签的 → verify 失败穿透
    let result = v.verify_file(&file_path, &wrong_key_sig).unwrap();
    assert!(!result.valid);
    assert!(
        result.error.contains("does not match any trusted key"),
        "error: {}",
        result.error
    );

    // 非 64 字节 → len 分支穿透
    let result = v.verify_file(&file_path, b"short").unwrap();
    assert!(!result.valid);
}

#[test]
fn test_verify_file_with_key_wrong_length() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("test.txt");
    std::fs::write(&file_path, b"hello").unwrap();

    let kp = generate_key_pair().unwrap();
    let sk = SigningKey::from_bytes(&hex_decode_32(&kp.private_key).unwrap());
    let vk = sk.verifying_key();

    let result = verify_file_with_key(&file_path, &vk, b"short").unwrap();
    assert!(!result.valid);
    assert!(
        result.error.contains("invalid signature length"),
        "error: {}",
        result.error
    );
    assert_eq!(result.files_verified, 1);
}

// ============================================================
// verify_signature_ed25519 穿透臂 + compute_directory_hash 嵌套
// ============================================================

#[test]
fn test_verify_signature_ed25519_fallthrough_arms() {
    let kp = generate_key_pair().unwrap();
    let _sk = SigningKey::from_bytes(&hex_decode_32(&kp.private_key).unwrap());
    let sig_hex = sign_content_hex("content", &kp.private_key).unwrap();

    // ① sig hex 合法但解码后非 64 字节
    assert!(!verify_signature_ed25519(
        b"content",
        "abcd",
        &kp.public_key
    ));
    // ② sig 合法 64 字节但 pk hex 长度不对（hex_decode_32 Err）
    assert!(!verify_signature_ed25519(b"content", &sig_hex, "abcd"));
    // ③ sig 本身不是合法 hex（hex_decode_vec Err）
    assert!(!verify_signature_ed25519(
        b"content",
        "not-hex!",
        &kp.public_key
    ));
    // 正向对照：真实签名验证通过
    assert!(verify_signature_ed25519(
        b"content",
        &sig_hex,
        &kp.public_key
    ));
}

#[test]
fn test_compute_directory_hash_nested_signature_included() {
    // 根级.signature 被 filter_entry 排除；嵌套在子目录里的.signature
    // 不会被跳过，作为普通文件参与哈希（walk 循环内的 954-957 检查路径）。
    let dir = tempfile::tempdir().unwrap();
    let skill = dir.path().join("nested");
    std::fs::create_dir_all(skill.join("sub")).unwrap();
    std::fs::write(skill.join("SKILL.md"), "# Test").unwrap();
    std::fs::write(
        skill.join("sub").join(SIGNATURE_FILE_NAME),
        "junk-signature",
    )
    .unwrap();
    // 根级.signature 也会被排除，不计数
    std::fs::write(skill.join(SIGNATURE_FILE_NAME), "root sig").unwrap();

    let (hash1, count) = compute_directory_hash(&skill).unwrap();
    assert_eq!(
        count, 2,
        "SKILL.md + nested sub/.signature, root .signature excluded"
    );
    let (hash2, _) = compute_directory_hash(&skill).unwrap();
    assert_eq!(hash1, hash2, "hash must be deterministic");
}

// ============================================================
// batch 3: trust-store revoke/save-with-parent, verify_skill
// hash mismatch, verify_file success, directory-hash round trip
// ============================================================

#[test]
fn test_trust_store_revoke_key_by_name_success() {
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("sub").join("truststore.json"); // 父目录不存在 → save 里 create_dir_all
    let store = TrustStore::new(Some(&store_path));

    let kp = generate_key_pair().unwrap();
    let sk = SigningKey::from_bytes(&hex_decode_32(&kp.private_key).unwrap());
    let pk_b64 = export_public_key(&sk.verifying_key());
    store.add_key(&pk_b64, "carol", TrustLevel::Verified);
    assert!(store_path.exists(), "save() must create parent + file");

    // 按名字吊销成功 → level 变 Revoked，且持久化
    store.revoke_key("carol").unwrap();
    assert!(matches!(
        store.get_key_by_name("carol").map(|k| k.level),
        Some(TrustLevel::Revoked)
    ));

    // 不存在的名字 → Err
    assert!(store.revoke_key("nobody").is_err());

    // 重新加载磁盘文件，吊销状态被持久化
    let reloaded = TrustStore::new(Some(&store_path));
    assert!(matches!(
        reloaded.get_key_by_name("carol").map(|k| k.level),
        Some(TrustLevel::Revoked)
    ));
}

#[test]
fn test_verify_skill_content_hash_mismatch() {
    // 签名后修改目录内容 → 聚合哈希对不上 → "hash mismatch" 失败臂。
    let dir = tempfile::tempdir().unwrap();
    let skill = dir.path().join("tampered-skill");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("SKILL.md"), "# original").unwrap();
    std::fs::write(skill.join("extra.txt"), "data").unwrap();

    let kp = generate_key_pair().unwrap();
    let sk = SigningKey::from_bytes(&hex_decode_32(&kp.private_key).unwrap());
    let pk_b64 = export_public_key(&sk.verifying_key());
    sign_skill(&skill, &sk, "signer-t").unwrap();

    // 篡改内容（不动签名文件）
    std::fs::write(skill.join("extra.txt"), "tampered").unwrap();

    let v = make_verifier(dir.path());
    v.trust_store()
        .add_key(&pk_b64, "signer-t", TrustLevel::Verified);
    let result = v.verify_skill(&skill);
    assert!(!result.valid);
    assert!(
        result.error.contains("hash mismatch"),
        "error: {}",
        result.error
    );
}

#[test]
fn test_verify_file_success_with_trusted_key() {
    // verify_file 的成功返回臂（valid + signer + trust_level）。
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("signed.txt");
    std::fs::write(&file_path, b"hello world").unwrap();

    let kp = generate_key_pair().unwrap();
    let sk = SigningKey::from_bytes(&hex_decode_32(&kp.private_key).unwrap());
    let pk_b64 = export_public_key(&sk.verifying_key());
    let sig = sign_file(&file_path, &sk).unwrap();

    let v = make_verifier(dir.path());
    v.trust_store()
        .add_key(&pk_b64, "dave", TrustLevel::Verified);
    let result = v.verify_file(&file_path, &sig).unwrap();
    assert!(result.valid, "error: {}", result.error);
    assert_eq!(result.signer, "dave");
    assert!(matches!(result.trust_level, TrustLevel::Verified));
    assert_eq!(result.files_verified, 1);
}

#[test]
fn test_compute_directory_hash_signature_file_excluded_roundtrip() {
    // 根级.signature 不参与哈希：sign → hash 与手算（排除.signature）一致。
    let dir = tempfile::tempdir().unwrap();
    let skill = dir.path().join("rt-skill");
    std::fs::create_dir_all(skill.join("nested")).unwrap();
    std::fs::write(skill.join("SKILL.md"), "# body").unwrap();
    std::fs::write(skill.join("nested").join("data.bin"), b"\x00\x01").unwrap();

    let (h_before, count) = compute_directory_hash(&skill).unwrap();
    assert_eq!(count, 2);

    let kp = generate_key_pair().unwrap();
    let sk = SigningKey::from_bytes(&hex_decode_32(&kp.private_key).unwrap());
    sign_skill(&skill, &sk, "rt").unwrap();

    // 签名后重算：根级.signature 被排除，其余文件未变 → 哈希不变
    let (h_after, count_after) = compute_directory_hash(&skill).unwrap();
    assert_eq!(count_after, 2);
    assert_eq!(h_before, h_after);
}

// 非 ASCII hex 输入诚实拒绝（全仓横扫）：远端技能清单的签名/
// 公钥字段可控行——字节长度门挡不住多字节字符，裸字节切片曾会落在字符
// 中间 panic，现为 Err。
#[test]
fn test_hex_decode_rejects_non_ascii() {
    // hex_decode_32：64 字节但字节 7..10 是多字节字符（字节 8 = 续字节）。
    let mut s = "0".repeat(7);
    s.push('中');
    s.push_str(&"0".repeat(64 - 10));
    assert_eq!(s.len(), 64);
    let err = hex_decode_32(&s).unwrap_err();
    assert_eq!(err, "non-ascii hex");

    // hex_decode_vec：偶数字节长度但含多字节字符。
    let err = hex_decode_vec("0中0").unwrap_err();
    assert_eq!(err, "non-ascii hex");
}

// ---------------------------------------------------------------------------
// BUG-20261114-033 回归锁：TrustStore refresh 的 merge 语义对跨进程
// remove 不可见——CLI `plugin trust-remove`（独立进程）删盘后，常驻进程
// （gateway 装配漏斗 / skills installer 持有的持久化 TrustStore）信任判定
// 前 refresh→load 仍是 merge（只覆盖插入、不删除内存多余条目）：被删公钥
// 永驻内存，其签名的插件装回按 trusted 放行；且常驻进程后续 add_key 的
// 全量 save 把已删条目复活回盘。修复 = load 成功后以盘上清单为准替换
// 内存 map（解析失败仍走「最后好状态」缓存降级，不受影响）。
// ---------------------------------------------------------------------------

#[test]
fn test_cross_process_remove_visible_after_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("trust.json");

    let kp = generate_key_pair().unwrap();
    let signing_key = SigningKey::from_bytes(&hex_decode_32(&kp.private_key).unwrap());
    let public_key_b64 = export_public_key(&signing_key.verifying_key());

    // 进程 A（trust 写入）：add + save（盘上有 pk）。
    {
        let store = TrustStore::new(Some(&path));
        store.add_key(&public_key_b64, "author", TrustLevel::Verified);
    }
    // 常驻进程 B（gateway）：构造期 load，内存持有 pk。
    let resident = TrustStore::new(Some(&path));
    assert!(resident.is_trusted(&public_key_b64).1);

    // 进程 C（CLI trust-remove）：整条删除 + save（盘上无 pk）。
    {
        let cli = TrustStore::new(Some(&path));
        assert!(cli.remove_key_by_public_key(&public_key_b64));
    }

    // 常驻进程 B 下一次信任判定：refresh 读盘必须看见删除。
    assert!(
        !resident.is_trusted(&public_key_b64).1,
        "跨进程 remove 后常驻进程 is_trusted 必须放否（refresh merge 语义看不见删除）"
    );
}

#[test]
fn test_cross_process_remove_not_resurrected_by_save() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("trust.json");

    let kp = generate_key_pair().unwrap();
    let key1 = SigningKey::from_bytes(&hex_decode_32(&kp.private_key).unwrap());
    let public_key_b64 = export_public_key(&key1.verifying_key());
    let kp2 = generate_key_pair().unwrap();
    let key2 = SigningKey::from_bytes(&hex_decode_32(&kp2.private_key).unwrap());
    let public_key_b64_2 = export_public_key(&key2.verifying_key());
    let kp3 = generate_key_pair().unwrap();
    let key3 = SigningKey::from_bytes(&hex_decode_32(&kp3.private_key).unwrap());
    let public_key_b64_3 = export_public_key(&key3.verifying_key());

    // 进程 A：add 两个 key。
    {
        let store = TrustStore::new(Some(&path));
        store.add_key(&public_key_b64, "author", TrustLevel::Verified);
        store.add_key(&public_key_b64_2, "author2", TrustLevel::Verified);
    }
    // 常驻进程 B：内存视图含两个 key。
    let resident = TrustStore::new(Some(&path));
    // 进程 C：CLI remove 掉第一个。
    {
        let cli = TrustStore::new(Some(&path));
        assert!(cli.remove_key_by_public_key(&public_key_b64));
    }
    // 常驻进程 B 添加第三个 key（全量 save）——不得把 C 删掉的条目复活。
    resident.add_key(&public_key_b64_3, "author3", TrustLevel::Verified);

    // 盘上真相回读：pk1 必须不在，pk2/pk3 在。
    let after = TrustStore::new(Some(&path));
    assert!(
        after.get_key(&public_key_b64).is_none(),
        "被 CLI 删除的条目不得被常驻进程的全量 save 复活"
    );
    assert_eq!(after.key_count(), 2);
}

// BUG-20261122-012 回归锁：同名异钥按名解析必须是确定序。旧实现走
// HashMap 迭代序任意取——CLI 每进程新 RandomState，同一信任库同一
// --name 在不同 run 可落到不同公钥条目（信任吊销面跨 run 翻转）。
// 期望序从数据自身推导（(added_at, public_key) 字典序），不假设
// add_key 的时钟精度（同毫秒双 add 时 added_at 可能相同，public_key
// 决胜仍确定）。
#[test]
fn test_by_name_resolution_deterministic_on_duplicate_names() {
    let kp1 = generate_key_pair().unwrap();
    let key1 = SigningKey::from_bytes(&hex_decode_32(&kp1.private_key).unwrap());
    let pk1 = export_public_key(&key1.verifying_key());
    let kp2 = generate_key_pair().unwrap();
    let key2 = SigningKey::from_bytes(&hex_decode_32(&kp2.private_key).unwrap());
    let pk2 = export_public_key(&key2.verifying_key());

    let store = TrustStore::in_memory();
    store.add_key(&pk1, "signer-a", TrustLevel::Verified);
    store.add_key(&pk2, "signer-a", TrustLevel::Verified);

    // 期望序：从 list_keys 数据自身按 (added_at, public_key) 排序推导。
    let mut expected = store.list_keys();
    expected.sort_by(|a, b| (&a.added_at, &a.public_key).cmp(&(&b.added_at, &b.public_key)));
    assert_ne!(
        expected[0].public_key, expected[1].public_key,
        "两条异钥条目决胜后不得重合"
    );

    // 全量取回：两条都在且序确定。
    let matches = store.get_keys_by_name("signer-a");
    assert_eq!(matches.len(), 2, "同名异钥必须全量可见");
    assert_eq!(matches[0].public_key, expected[0].public_key);
    assert_eq!(matches[1].public_key, expected[1].public_key);

    // 单条解析：恒等确定序最早者（不再随 HashMap 迭代序翻转）。
    let first = store.get_key_by_name("signer-a").expect("同名解析必须命中");
    assert_eq!(first.public_key, expected[0].public_key);

    // remove_key（兜底直调路径）：移除的是确定序最早者，另一条保留。
    assert!(store.remove_key("signer-a"));
    assert_eq!(store.key_count(), 1);
    let remain = store.get_keys_by_name("signer-a");
    assert_eq!(remain.len(), 1);
    assert_eq!(
        remain[0].public_key, expected[1].public_key,
        "必须保留的是确定序较晚条目"
    );
}

// BUG-20261122-012 回归锁：revoke_key 按名吊销同样必须钉死确定序最早者
// （吊销面错改条目 = 错误的信任状态，比 remove 更敏感）。
#[test]
fn test_revoke_key_by_name_targets_earliest_deterministically() {
    let kp1 = generate_key_pair().unwrap();
    let key1 = SigningKey::from_bytes(&hex_decode_32(&kp1.private_key).unwrap());
    let pk1 = export_public_key(&key1.verifying_key());
    let kp2 = generate_key_pair().unwrap();
    let key2 = SigningKey::from_bytes(&hex_decode_32(&kp2.private_key).unwrap());
    let pk2 = export_public_key(&key2.verifying_key());

    let store = TrustStore::in_memory();
    store.add_key(&pk1, "signer-a", TrustLevel::Verified);
    store.add_key(&pk2, "signer-a", TrustLevel::Verified);

    let mut expected = store.list_keys();
    expected.sort_by(|a, b| (&a.added_at, &a.public_key).cmp(&(&b.added_at, &b.public_key)));

    store.revoke_key("signer-a").expect("按名吊销必须成功");
    let matches = store.get_keys_by_name("signer-a");
    assert_eq!(matches.len(), 2, "吊销不移除条目，两条都在");
    let revoked = matches
        .iter()
        .find(|k| k.public_key == expected[0].public_key)
        .expect("最早条目必须仍在");
    let other = matches
        .iter()
        .find(|k| k.public_key == expected[1].public_key)
        .expect("较晚条目必须仍在");
    assert_eq!(
        revoked.level,
        TrustLevel::Revoked,
        "吊销必须落在确定序最早条目"
    );
    assert_eq!(other.level, TrustLevel::Verified, "较晚条目必须不受牵连");
}

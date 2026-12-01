// plugin.rs CLI 单元测试（信任吊销面 resolve_trust_entry 族）。

use super::*;

// BUG-20261122-012 回归锁（mirror connector 同名助手同款用例）：同名异钥
// 按 name 解析必须拒歧义——旧实现走 HashMap 迭代序任意取（CLI 每进程新
// RandomState，同一信任库同一 --name 跨 run 可落到不同公钥条目，吊销/
// 移除可错改）。单名/零名行为不变；重名列出 fingerprint 前缀要求
// --key 精确指定。
#[test]
fn test_resolve_trust_entry_duplicate_name_refuses() {
    let store = nemesis_security::signature::TrustStore::in_memory();
    let pair1 = nemesis_security::signature::generate_key_pair().expect("keygen");
    let pair2 = nemesis_security::signature::generate_key_pair().expect("keygen");
    store.add_key(&pair1.public_key, "signer-dup", {
        use nemesis_security::signature::TrustLevel;
        TrustLevel::Verified
    });
    store.add_key(&pair2.public_key, "signer-dup", {
        use nemesis_security::signature::TrustLevel;
        TrustLevel::Community
    });

    // 重名 → Err 且带拒歧义指引（同名异钥 / --key）。
    let err = resolve_trust_entry(&store, &None, &Some("signer-dup".into()))
        .expect_err("同名异钥必须拒绝而非任意取");
    let msg = format!("{err:#}");
    assert!(msg.contains("同名异钥"), "报错须点名同名异钥: {msg}");
    assert!(msg.contains("--key"), "报错须指引 --key 精确指定: {msg}");
    // 两条 fingerprint 前缀都要在列（用户能据此挑条目）。
    for fp in [
        store.get_key(&pair1.public_key).unwrap().fingerprint,
        store.get_key(&pair2.public_key).unwrap().fingerprint,
    ] {
        assert!(
            msg.contains(&fp.chars().take(12).collect::<String>()),
            "报错须列出 fingerprint 前缀: {msg}"
        );
    }

    // 单名仍 Ok、零名仍 not_found（既有行为不回归）。
    let solo = nemesis_security::signature::generate_key_pair().unwrap();
    store.add_key(&solo.public_key, "signer-solo", {
        use nemesis_security::signature::TrustLevel;
        TrustLevel::Verified
    });
    assert!(
        resolve_trust_entry(&store, &None, &Some("signer-solo".into())).is_ok(),
        "唯一名解析不受拒歧义臂影响"
    );
    assert!(
        resolve_trust_entry(&store, &None, &Some("没有这个名字".into())).is_err(),
        "无名条目仍 not_found"
    );
}

// 基线用例：按 key / 按 name / 两者一致（既有行为钉死，防拒歧义臂
// 误伤单条目路径）。
#[test]
fn test_resolve_trust_entry_single_entry_variants() {
    let store = nemesis_security::signature::TrustStore::in_memory();
    let pair = nemesis_security::signature::generate_key_pair().expect("keygen");
    store.add_key(&pair.public_key, "signer-a", {
        use nemesis_security::signature::TrustLevel;
        TrustLevel::Verified
    });

    let by_key =
        resolve_trust_entry(&store, &Some(pair.public_key.clone()), &None).expect("按 key 解析");
    assert_eq!(by_key.name, "signer-a");
    let by_name =
        resolve_trust_entry(&store, &None, &Some("signer-a".into())).expect("按 name 解析");
    assert_eq!(by_name.public_key, pair.public_key);
    let both = resolve_trust_entry(
        &store,
        &Some(pair.public_key.clone()),
        &Some("signer-a".into()),
    )
    .expect("两者一致");
    assert_eq!(both.public_key, pair.public_key);

    // 不一致 / 不在库 / 缺一 → Err（既有行为不变）。
    assert!(
        resolve_trust_entry(
            &store,
            &Some(pair.public_key.clone()),
            &Some("别的名".into())
        )
        .is_err()
    );
    assert!(resolve_trust_entry(&store, &Some("a".repeat(64)), &None).is_err());
    assert!(resolve_trust_entry(&store, &None, &None).is_err());
}

// BUG-20261201-163 延伸回归锁：plugin sign 写回面原子化（写回调用换
// write_file_atomic 单一出口，与 plugin registry/lockfile 同纪律）。本用例
// 钉 sign_manifest 纯函数输出不变量——它是写回载体的唯一来源：
// ① 旧 [signature] 表剥离（防旧签名残留：换钥重签时旧签名若不剥，
//    验签侧读到陈旧公钥/签名对 = 永远失配）；② 其余表保形保留
//    （toml_edit format-preserving，用户手写注释/顺序不丢）；
// ③ 签名表四键齐且 public-key 与签名钥一致。
#[test]
fn test_sign_manifest_strips_old_signature_and_preserves_tables() {
    let kp = nemesis_security::signature::generate_key_pair().expect("keygen");
    let raw = [
        "[plugin]",
        "slug = \"demo\"",
        "version = \"1.0.0\"",
        "",
        "[signature]",
        "algorithm = \"ed25519\"",
        "public-key = \"deadbeef_old\"",
        "signature = \"old-sig-bits\"",
        "signed-at = \"2026-01-01T00:00:00Z\"",
        "",
        "[permissions]",
        "x-secret = [\"api_key\"]",
    ]
    .join("\n");

    let (signed, public_key) = sign_manifest(&raw, &kp.private_key).expect("sign");
    assert_eq!(public_key, kp.public_key, "返回公钥须与签名钥一致");

    let doc = signed
        .parse::<toml_edit::DocumentMut>()
        .expect("签名产物必须仍是可解析 TOML（原子写回的载体）");
    // ① 旧签名剥离 + 新公钥落位。
    let sig = doc.get("signature").expect("签名表必须在");
    assert_eq!(
        sig.get("public-key").and_then(|v| v.as_str()),
        Some(kp.public_key.as_str()),
        "旧 public-key 必须被剥离换新"
    );
    assert_ne!(
        sig.get("signature").and_then(|v| v.as_str()),
        Some("old-sig-bits"),
        "旧签名字节不得残留"
    );
    for key in ["algorithm", "public-key", "signature", "signed-at"] {
        assert!(sig.get(key).is_some(), "签名表缺键 {key}");
    }
    // ② 其余表保形。
    assert_eq!(
        doc.get("plugin")
            .and_then(|t| t.get("slug"))
            .and_then(|v| v.as_str()),
        Some("demo"),
        "plugin 表内容不得丢"
    );
    assert!(doc.get("permissions").is_some(), "permissions 表不得丢");
    // 再签名幂等：对已签产物重签 = 旧签名剥净 + 新签名落位（换钥重签路径）。
    let kp2 = nemesis_security::signature::generate_key_pair().expect("keygen2");
    let (re_signed, re_pub) = sign_manifest(&signed, &kp2.private_key).expect("re-sign");
    let re_doc = re_signed
        .parse::<toml_edit::DocumentMut>()
        .expect("重签产物必须可解析");
    assert_eq!(
        re_doc
            .get("signature")
            .and_then(|t| t.get("public-key"))
            .and_then(|v| v.as_str()),
        Some(kp2.public_key.as_str()),
        "重签必须换到新钥（旧钥公钥不得残留）"
    );
    assert_eq!(re_pub, kp2.public_key);
}

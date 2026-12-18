//! storage_enc_setup 单测：hex 编解码形态闸 + provision 幂等（真实 vault）。
//! 加密写入/读取效果面测试在 nemesis-utils / nemesis-security / nemesis-agent
//! 效果面集成测试二进制，本文件只覆盖装配侧纯函数与 vault 交互。

use super::*;

// ---------- decode_dek_hex 形态闸 ----------

#[test]
fn decode_dek_hex_accepts_wellformed() {
    let hex = encode_hex(&[0xABu8; 32]);
    assert_eq!(hex.len(), 64);
    let got = decode_dek_hex(&hex).expect("合法 hex 必须解码");
    assert_eq!(got, vec![0xABu8; 32]);
}

#[test]
fn decode_dek_hex_rejects_bad_shapes() {
    assert!(decode_dek_hex("").is_none(), "空串");
    assert!(decode_dek_hex(&"a".repeat(63)).is_none(), "63 字符");
    assert!(decode_dek_hex(&"a".repeat(65)).is_none(), "65 字符");
    assert!(decode_dek_hex(&"zz".repeat(32)).is_none(), "非 hex 字符");
    // 首尾空白被刻意 trim（vault 复制粘贴伪影宽容）——内嵌空白 trim
    // 不掉，trim 后长度超限仍 None。
    assert!(
        decode_dek_hex(&format!("{} {}", "a".repeat(32), "a".repeat(32))).is_none(),
        "内嵌空白超长"
    );
}

// ---------- provision 幂等（真实 vault，平台默认模式） ----------

/// vault 测试串行（纪律同款）：provider 槽是进程级全局，并行互踩会让
/// 对方闭包按错 vault 解析（audit_chain 断言假绿/假红）。
static VAULT_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn provision_is_idempotent_and_provider_resolves() {
    let _serial = VAULT_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // BUG-20261213-042：口令 env 是 crate 级单例，只持模块私锁 = 假互斥
    // （BUG-20261110-049 同族）——test_restore_passphrase_env 的 Windows
    // remove 臂会摘掉并行 connector 测试窗口内的解锁口令。
    let _root = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    crate::security::vault_runtime::test_restore_passphrase_env();
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("home");
    std::fs::create_dir_all(home.join("workspace")).expect("ws dir");
    let vault_path = nemesis_path::resolve_vault_path_in_workspace(&home.join("workspace"));
    // 防 GLOBAL 互染：组件闸/provider 槽/限频是进程级单例，测试完复位。
    let _guard = nemesis_utils::storage_enc::TestStateGuard::install_for_tests();

    // 首次 provision：建库 + 写两组件 DEK。
    provision_and_register(&vault_path, &["chat_log".into(), "audit_chain".into()])
        .expect("首次 provision 必须成功");

    // 幂等：重跑不炸、DEK 不变。
    let dek_before =
        crate::security::vault_runtime::resolve_alias_at(&vault_path, "storage/chat_log")
            .expect("读到 DEK");
    provision_and_register(&vault_path, &["chat_log".into(), "audit_chain".into()])
        .expect("幂等重跑必须成功");
    let dek_after =
        crate::security::vault_runtime::resolve_alias_at(&vault_path, "storage/chat_log")
            .expect("读到 DEK");
    assert_eq!(dek_before, dek_after, "幂等重跑不得换 DEK");

    // provider 解析：经全局槽按组件取回 32B。
    let got = nemesis_utils::storage_enc::dek_for_tests("chat_log").expect("provider 已注册");
    assert_eq!(got.len(), 32);
    let hex = encode_hex(&got);
    // BUG-20261218-012 附带修复：resolve_alias_at 12-15 起（vault 内存擦除
    // 加固）返回 Zeroizing<String>，本断言未跟上类型（E0277，compliance
    // 组合编译才暴露）。
    assert_eq!(
        hex,
        dek_after.as_str(),
        "provider 取回的 DEK 与 vault 条目一致"
    );

    // 未知组件不入册。
    assert!(
        crate::security::vault_runtime::resolve_alias_at(&vault_path, "storage/unknown").is_err(),
        "未知组件不得被 provision"
    );
}

#[test]
fn provider_resolution_failure_degrades_to_none() {
    let _serial = VAULT_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // BUG-20261213-042：同上——口令 env 突变必须持 crate 级锁（假互斥族）。
    let _root = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    crate::security::vault_runtime::test_restore_passphrase_env();
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("home");
    std::fs::create_dir_all(home.join("workspace")).expect("ws dir");
    let vault_path = nemesis_path::resolve_vault_path_in_workspace(&home.join("workspace"));
    let _guard = nemesis_utils::storage_enc::TestStateGuard::install_for_tests();

    // provider 闭包按组件走 vault 别名：只 provision 了 chat_log，所以
    // audit_chain（别名不存在）解析为 None = 明文降级语义。
    provision_and_register(&vault_path, &["chat_log".into()]).expect("provision");
    assert!(
        nemesis_utils::storage_enc::dek_for_tests("chat_log").is_some(),
        "已 provision 组件必须解析到 DEK"
    );
    assert!(
        nemesis_utils::storage_enc::dek_for_tests("audit_chain").is_none(),
        "未 provision 的组件必须解析为 None（明文降级）"
    );
}

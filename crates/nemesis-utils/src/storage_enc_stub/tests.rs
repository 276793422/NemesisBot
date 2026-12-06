//! storage_enc 裁剪态 no-op shim 行为契约（批 0 编译裁剪 2026-12-06）。
//!
//! 本测试文件随 shim 模块只在 compliance-off 下进编译（真实现的测试在
//! `storage_enc/tests.rs`，两态互斥不重复跑）。契约 = 「总闸关」逐字节
//! 一致：加解密恒透传、诊断面诚实投影（is_active=false /
//! dek_unavailable=true）、装配面 no-op 不 panic、无副作用（无 WARN 无
//! degraded 登记——裁剪态用户显式关闭了增强包，运行期噪音反而误导）。

use super::*;
use std::borrow::Cow;

/// 加密恒明文：任意组件名/任意总闸参数，返回与输入逐字节一致。
#[test]
fn encrypt_line_always_plain_identical() {
    configure(
        true,
        vec!["chat_log".to_string(), "audit_chain".to_string()],
    );
    set_dek_provider(Some(std::sync::Arc::new(|_kid| Some(vec![0u8; 32]))));
    // provider 面在 + 总闸开参数也压不过 stub——恒明文。
    for (component, plain) in [
        ("chat_log", "{\"role\":\"user\",\"content\":\"秘密\"}"),
        ("audit_chain", "{\"id\":\"e1\",\"ts\":1}"),
        ("", "空组件名也透传"),
    ] {
        assert_eq!(
            encrypt_line(component, plain),
            plain,
            "裁剪态 encrypt_line 必须恒明文原样（组件 {component}）"
        );
    }
}

/// 解密恒透传：明文行零拷贝；**增强版存量信封行也按原串放行**（真实现
/// 「DEK 不可用放行」同形态——调用方宽容纪律接管，不是进程错误）。
#[test]
fn decrypt_line_passthrough_plain_and_envelope() {
    let plain = "{\"role\":\"assistant\",\"content\":\"hi\"}";
    assert!(matches!(decrypt_line(plain), Cow::Borrowed(_)));
    // 真 implementation 的信封形态（含全部键）——stub 无 DEK 体系，
    // 诚实按原串放行。
    let envelope =
        "{\"enc\":\"a256gcm\",\"kid\":\"chat_log\",\"nonce\":\"AAAAAAAAAAAAAAAA\",\"ct\":\"AAAA\"}";
    assert_eq!(decrypt_line(envelope), envelope);
    // 损坏信封行同样透传（无解析无 WARN）。
    let broken = "{\"enc\":\"a256gcm\",\"kid\":";
    assert_eq!(decrypt_line(broken), broken);
    // 整段形态同契约。
    let content = format!("{plain}\n{envelope}\n{plain}");
    assert_eq!(decrypt_content(&content), content);
}

/// 诊断面诚实投影：is_active 恒 false、dek_unavailable 恒 true——
/// 「合规增强包未编译」对增强版存量信封行「不可读」是真实语义。
#[test]
fn diagnostics_honest_projection() {
    assert!(!is_active("chat_log"));
    assert!(!is_active("audit_chain"));
    assert!(dek_unavailable("chat_log"));
    // provider 注册是 no-op：注册后仍恒 None / 恒不可读。
    set_dek_provider(Some(std::sync::Arc::new(|_kid| Some(vec![1u8; 32]))));
    assert!(dek_for_tests("chat_log").is_none());
    assert!(dek_unavailable("chat_log"));
    assert!(!is_active("chat_log"));
}

/// 装配面 no-op 不 panic + 测试守护/重置面无副作用。
#[test]
fn assembly_surfaces_noop() {
    // 任意参数组合都安静接受。
    configure(true, vec![]);
    configure(false, vec!["chat_log".to_string()]);
    reset_for_tests();
    let _guard = TestStateGuard::install_for_tests();
    // ENVELOPE_PREFIX 常量与真实现逐字节一致（消费方 API 零漂移）。
    assert_eq!(ENVELOPE_PREFIX, "{\"enc\":\"a256gcm\"");
}

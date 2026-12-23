use super::*;
use crate::limits::PluginLimits;
use std::sync::atomic::AtomicU32;

fn caps_with(log_cap: usize, line_max: usize) -> CallCaps {
    CallCaps {
        slug: "t".into(),
        kind: PluginKind::Tool,
        observer_frame: false,
        frame: FrameBudget {
            remaining: AtomicU32::new(4),
        },
        logs: Arc::new(PluginLogBuffer::new(log_cap, line_max)),
        limits: PluginLimits {
            log_line_max_bytes: line_max,
            ..PluginLimits::default()
        },
        config: Arc::new(InstanceConfig::default()),
        secrets: Arc::new(NoSecrets),
        workspace_root: std::env::temp_dir(),
        egress: Arc::new(crate::egress::EgressPolicy::default()),
        invoker: None,
        llm: None,
        secret_write: None,
        config_write: None,
        tokio_handle: None,
        audit: None,
        session_key: String::new(),
        invocation_depth: 0,
    }
}

struct NoSecrets;
impl SecretResolver for NoSecrets {
    fn resolve(&self, _alias: &str) -> Option<String> {
        None
    }
}

// -- 日志环形缓冲 ---------------------------------------------------------

#[test]
fn log_buffer_snapshot_empty() {
    let buf = PluginLogBuffer::new(8, 256);
    let (lines, dropped) = buf.snapshot();
    assert!(lines.is_empty());
    assert_eq!(dropped, 0);
}

#[test]
fn log_buffer_evicts_oldest_and_counts() {
    let caps = caps_with(3, 4096);
    for i in 0..5 {
        caps.log_line("info", &format!("line-{i}"));
    }
    let (lines, dropped) = caps.logs.snapshot();
    assert_eq!(dropped, 2);
    let msgs: Vec<&str> = lines.iter().map(|l| l.message.as_str()).collect();
    assert_eq!(msgs, vec!["line-2", "line-3", "line-4"]);
    assert!(lines[0].ts_ms > 0);
    assert_eq!(lines[0].level, "info");
}

// -- log_line：脱敏 → 截断 → 环形 ------------------------------------------

#[test]
fn log_line_redacts_credentials_before_truncation() {
    let caps = caps_with(8, 4096);
    // 假 AWS Key 形态（Scanner 词表命中即脱敏——形态由其词表定）。夹具
    // 必须含数字：16 字符值段全大写会命中占位符豁免（SCREAMING 判据——
    // `YOURACCESSKEY` 类教程形态合法降权不脱敏），裸大写夹具测不出
    // 词表命中臂。
    caps.log_line("info", "AKIA1A2B3C4D5E6F7G8H");
    let (lines, _) = caps.logs.snapshot();
    assert_eq!(lines.len(), 1);
    assert!(
        !lines[0].message.contains("AKIA1A2B3C4D5E6F7G8H"),
        "凭据原文必须脱敏: {}",
        lines[0].message
    );
}

#[test]
fn log_line_truncates_overlong_multibyte_safely() {
    let caps = caps_with(8, 64);
    // 全中文（每字符 3 字节）：64 字节判据命中，切点必须落在字符边界。
    let long = "页".repeat(64);
    caps.log_line("warn", &long);
    let (lines, _) = caps.logs.snapshot();
    assert_eq!(lines.len(), 1);
    let m = &lines[0].message;
    assert!(m.contains("…[截断]"), "超长截断注记: {m}");
    // 截断点前的内容必须是合法 UTF-8（String 化已保证）且无替换符。
    assert!(!m.contains('\u{FFFD}'), "不得切进多字节序列中间: {m}");
}

#[test]
fn log_line_short_message_untouched() {
    let caps = caps_with(8, 4096);
    caps.log_line("error", "普通错误文本");
    let (lines, _) = caps.logs.snapshot();
    assert_eq!(lines[0].message, "普通错误文本");
    assert_eq!(lines[0].level, "error");
}

// -- 帧预算 ----------------------------------------------------------------

#[test]
fn frame_budget_consumes_until_exhausted() {
    let budget = FrameBudget::new(2);
    assert!(budget.consume().is_ok());
    assert!(budget.consume().is_ok());
    let err = budget
        .consume()
        .err()
        .unwrap_or_else(|| panic!("exhausted"));
    assert_eq!(err, "host call budget exhausted");
    // 0 值反复消耗也只报错（饱和语义，不下探）。
    assert!(budget.consume().is_err());
}

// -- 实例配置 --------------------------------------------------------------

#[test]
fn instance_config_with_schema_json() {
    let cfg = InstanceConfig::default()
        .with_schema_json(Some(r#"{"properties":{"a":{"type":"string"},"b":{}}}"#));
    assert_eq!(cfg.declared_keys, vec!["a".to_string(), "b".to_string()]);
    // 非 JSON / 缺 properties → 保持空。
    let cfg = InstanceConfig::default().with_schema_json(Some("not-json"));
    assert!(cfg.declared_keys.is_empty());
    let cfg = InstanceConfig::default().with_schema_json(Some(r#"{"other":1}"#));
    assert!(cfg.declared_keys.is_empty());
    let cfg = InstanceConfig::default().with_schema_json(None);
    assert!(cfg.declared_keys.is_empty());
}

// -- 审计 ------------------------------------------------------------------

#[test]
fn audit_event_without_logger_is_silent() {
    let caps = caps_with(4, 4096);
    // audit None = 静默跳过，不 panic。
    caps.audit_event("plugin_secret_get", "denied", "plugin/t/x", "MEDIUM", "no");
}

#[test]
fn audit_event_with_logger_writes_record() {
    let dir = crate::test_support::test_tempdir();
    let logger = nemesis_security::audit_log::AuditLogger::new(
        nemesis_security::audit_log::AuditLogConfig {
            audit_log_dir: dir.path().to_path_buf(),
            enabled: true,
        },
    )
    .expect("logger");
    let mut caps = caps_with(4, 4096);
    caps.audit = Some(Arc::new(std::sync::Mutex::new(logger)));
    caps.session_key = "sess-x".into();
    caps.audit_event("plugin_http_send", "denied", "http://x", "MEDIUM", "egress");
    // 审计文件落地（有记录 = 链路通）。
    let entries: Vec<_> = std::fs::read_dir(dir.path()).expect("dir").collect();
    assert!(!entries.is_empty(), "审计文件必须落盘");
}

// -- workspace 只读闸 --------------------------------------------------------

#[test]
fn read_workspace_rel_rejects_malformed_paths() {
    let dir = crate::test_support::test_tempdir();
    // 根 canonicalize（与闸内 canonical 比较同形态，Windows \?\ 前缀对齐）。
    let root = dir.path().canonicalize().expect("canonical root");
    let reject = |rel: &str, needle: &str| {
        let err = read_workspace_rel(&root, rel, 1024).expect_err(rel);
        assert!(
            matches!(err, WorkspaceReadError::Denied(_)),
            "{rel}: 应为 Denied 臂，实际 {err:?}"
        );
        assert!(err.text().contains(needle), "{rel}: {:?}", err.text());
    };
    // 平台分叉形态带臂预期（BUG-20261212-096 分型后：解析不到且不存在 =
    // NotFound 臂——文件确实不存在，NotFound 语义诚实）。
    let reject_arm = |rel: &str, denied: bool, needle: &str| {
        let err = read_workspace_rel(&root, rel, 1024).expect_err(rel);
        assert_eq!(
            matches!(err, WorkspaceReadError::Denied(_)),
            denied,
            "{rel}: 臂预期不符，实际 {err:?}"
        );
        assert!(err.text().contains(needle), "{rel}: {:?}", err.text());
    };
    reject("", "empty path");
    // 盘符形态的平台语义分叉：Windows 下 `C:\x` 是绝对路径（Denied/absolute
    // 臂）、`/x` 是盘符相对且不存在（NotFound/cannot resolve）；POSIX 相反。
    reject_arm(
        "C:\\abs\\path.txt",
        cfg!(windows),
        if cfg!(windows) {
            "absolute"
        } else {
            "cannot resolve"
        },
    );
    reject_arm(
        "/abs/path.txt",
        !cfg!(windows),
        if cfg!(windows) {
            "cannot resolve"
        } else {
            "absolute"
        },
    );
    reject("../escape.txt", "escapes workspace");
    reject("a/../b.txt", "escapes workspace");
    reject("a~b.txt", "malformed");
    reject("ABCDEF~1", "malformed");
    // 目录拒绝。
    std::fs::create_dir_all(root.join("sub")).expect("mkdir");
    reject("sub", "directory");
    // 超限拒绝。
    std::fs::write(root.join("big.txt"), vec![0u8; 2048]).expect("write");
    match read_workspace_rel(&root, "big.txt", 1024) {
        Err(WorkspaceReadError::Denied(e)) => {
            assert!(e.contains("exceeds workspace-read limit"), "{e}");
        }
        other => panic!("over limit 应为 Denied 臂，实际 {other:?}"),
    }
}

/// BUG-20261212-095：宿主配置面（`config/` 子树）拒绝——vault.enc /
/// credentials.yaml / 集群 token 所在面不进 guest 读面；`configs/`、
/// `myconfig/` 等前缀近邻不受累。
#[test]
fn read_workspace_rel_denies_host_config_subtree() {
    let dir = crate::test_support::test_tempdir();
    let root = dir.path().canonicalize().expect("canonical root");
    std::fs::create_dir_all(root.join("config").join("nested")).expect("mkdir");
    std::fs::write(root.join("config").join("vault.enc"), b"ciphertext").expect("write");
    std::fs::write(root.join("config").join("nested").join("x.json"), b"{}").expect("write");
    for rel in ["config/vault.enc", "config/nested/x.json", "config"] {
        match read_workspace_rel(&root, rel, 1024) {
            Err(WorkspaceReadError::Denied(e)) => {
                assert!(e.contains("host config face is not readable"), "{rel}: {e}");
            }
            other => panic!("{rel} 应为 Denied 臂（宿主配置面），实际 {other:?}"),
        }
    }
    // 前缀近邻不受累：configs/ 与 myconfig/ 下的普通文件照常可读。
    std::fs::create_dir_all(root.join("configs")).expect("mkdir");
    std::fs::create_dir_all(root.join("myconfig")).expect("mkdir");
    std::fs::write(root.join("configs").join("a.txt"), b"a").expect("write");
    std::fs::write(root.join("myconfig").join("b.txt"), b"b").expect("write");
    assert_eq!(
        read_workspace_rel(&root, "configs/a.txt", 1024).expect("configs ok"),
        b"a"
    );
    assert_eq!(
        read_workspace_rel(&root, "myconfig/b.txt", 1024).expect("myconfig ok"),
        b"b"
    );
}

/// BUG-20261220-010：NTFS 规范化拼写不得让 config 面内容可读——字面前闸
/// 只认原始拼写 `config`，而 Windows NTFS 大小写不敏感使 `Config/`
/// 物理解析进真 config 目录（活绕过，canonicalize 真身权威复核收口）。
/// 尾点/尾空格形态（`config./`、`config /`）对中间元素的规范化因 Windows
/// 版本而异（Win11 26300 实证不剥 → OS 报 NotFound；剥的版本 → 命中
/// 权威复核 Denied）——只断言内容不可读，不钉 OS 行为。
#[test]
fn read_workspace_rel_config_face_normalization_bypass() {
    let dir = crate::test_support::test_tempdir();
    let root = dir.path().canonicalize().expect("canonical root");
    std::fs::create_dir_all(root.join("config")).expect("mkdir");
    std::fs::write(root.join("config").join("vault.enc"), b"ciphertext").expect("write");
    for (rel, hard) in [
        ("Config/vault.enc", true),
        ("config./vault.enc", false),
        ("config /vault.enc", false),
    ] {
        match read_workspace_rel(&root, rel, 1024) {
            Err(e) => {
                if cfg!(windows) && hard {
                    assert!(
                        matches!(e, WorkspaceReadError::Denied(_))
                            && e.text().contains("host config face is not readable"),
                        "{rel}: {}",
                        e.text()
                    );
                }
            }
            Ok(bytes) => panic!("{rel} 内容可读（{} 字节）——config 面绕过实锤", bytes.len()),
        }
    }
}

/// BUG-20261212-096：文件不存在 = NotFound 分型（WIT not-found 语义），
/// 不再与策略拒绝混同。
#[test]
fn read_workspace_rel_classifies_missing_file_as_not_found() {
    let dir = crate::test_support::test_tempdir();
    let root = dir.path().canonicalize().expect("canonical root");
    match read_workspace_rel(&root, "ghost.txt", 1024) {
        Err(WorkspaceReadError::NotFound(e)) => {
            assert!(e.contains("cannot resolve"), "{e}");
        }
        other => panic!("缺席文件应为 NotFound 臂，实际 {other:?}"),
    }
}

#[test]
fn read_workspace_rel_reads_file_within_root() {
    let dir = crate::test_support::test_tempdir();
    // 根先行 canonicalize（与闸内 canonical 比较同形态，Windows \?\ 前缀
    // 才能对齐）。
    let root = dir.path().canonicalize().expect("canonical root");
    std::fs::create_dir_all(dir.path().join("nested")).expect("mkdir");
    std::fs::write(root.join("nested").join("ok.txt"), b"payload").expect("write");
    let bytes = read_workspace_rel(&root, "nested/ok.txt", 1024).expect("read");
    assert_eq!(bytes, b"payload");
}

// -- 错误文本 ---------------------------------------------------------------

#[test]
fn truncate_err_boundaries() {
    assert_eq!(truncate_err("short", 10), "short");
    let long = "a".repeat(20);
    assert_eq!(truncate_err(&long, 10), format!("{}…", "a".repeat(10)));
    // 多字节切点回退到字符边界。
    let multibyte = "页".repeat(10);
    let out = truncate_err(&multibyte, 10);
    assert!(out.ends_with('…'));
    assert!(!out.contains('\u{FFFD}'));
    assert_eq!(out.chars().count(), 4); // 3 字符 + 省略号
}

#[test]
fn plugin_error_text_all_buckets() {
    assert_eq!(
        plugin_error_text(&PluginError::Timeout { ms: 1234 }),
        "Tool error: plugin execution timeout after 1234ms"
    );
    assert_eq!(
        plugin_error_text(&PluginError::Busy(3)),
        "Tool error: plugin instance limit reached (3)"
    );
    let trap = plugin_error_text(&PluginError::Trap("boom".into()));
    assert!(trap.contains("plugin trapped: boom"));
    // Trap 文本超 300 截断。
    let long_trap = plugin_error_text(&PluginError::Trap("x".repeat(500)));
    assert!(long_trap.chars().count() < 500);
    let manifest = plugin_error_text(&PluginError::Manifest("bad".into()));
    assert!(manifest.contains("manifest invalid: bad"));
}

#[test]
fn unix_millis_is_positive() {
    assert!(super::unix_millis() > 0);
}

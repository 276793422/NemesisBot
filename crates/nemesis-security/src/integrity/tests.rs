use super::*;

#[test]
fn test_append_event() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);

    let event = chain
        .append(
            "file_read",
            "read_file",
            "user1",
            "cli",
            "/tmp/test.txt",
            "allowed",
            "rule match",
        )
        .unwrap();
    assert_eq!(event.decision, "allowed");
    assert_ne!(event.hash, event.prev_hash);
    assert_eq!(chain.event_count(), 1);
    assert!(event.sign.is_none());
}

#[test]
fn test_append_with_sign() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);

    let event = chain
        .append_with_sign(
            "file_read",
            "read_file",
            "u",
            "c",
            "/tmp",
            "allowed",
            "",
            Some("sig123".to_string()),
        )
        .unwrap();
    assert_eq!(event.sign, Some("sig123".to_string()));
}

#[test]
fn test_chain_hash_progression() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);

    let e1 = chain
        .append(
            "file_read",
            "read_file",
            "user1",
            "cli",
            "/tmp/a",
            "allowed",
            "ok",
        )
        .unwrap();
    let e2 = chain
        .append(
            "file_write",
            "write_file",
            "user1",
            "cli",
            "/tmp/b",
            "denied",
            "blocked",
        )
        .unwrap();
    let e3 = chain
        .append(
            "process_exec",
            "exec",
            "user1",
            "cli",
            "ls",
            "allowed",
            "ok",
        )
        .unwrap();

    assert_eq!(e2.prev_hash, e1.hash);
    assert_eq!(e3.prev_hash, e2.hash);
    assert_eq!(chain.event_count(), 3);
}

#[test]
fn test_verify_chain() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);

    let e1 = chain
        .append("file_read", "read_file", "u", "c", "/tmp", "allowed", "")
        .unwrap();
    let e2 = chain
        .append("file_write", "write_file", "u", "c", "/tmp", "denied", "")
        .unwrap();

    assert!(AuditChain::verify_chain(&[e1.clone(), e2.clone()]));

    // Tamper with an event
    let mut tampered = e2.clone();
    tampered.hash = "tampered".to_string();
    assert!(!AuditChain::verify_chain(&[e1, tampered]));
}

// ----：hash 覆盖面缺 source/reason ----
// 旧公式只进 prev/timestamp/operation/tool/user/target/decision 七字段，
// 篡改 jsonl 行的 reason（为何放行/拒绝的取证叙述）不破坏链验证。

use sha2::{Digest, Sha256};

/// 旧七字段公式（测试内复刻，钉死 v0 兼容契约不被静默改动）。
fn legacy_formula_hash(ev: &AuditEvent) -> String {
    let mut hasher = Sha256::new();
    hasher.update(ev.prev_hash.as_bytes());
    hasher.update(ev.timestamp.as_bytes());
    hasher.update(ev.operation.as_bytes());
    hasher.update(ev.tool_name.as_bytes());
    hasher.update(ev.user.as_bytes());
    hasher.update(ev.target.as_bytes());
    hasher.update(ev.decision.as_bytes());
    format!("{:x}", hasher.finalize())
}

#[test]
fn test_reason_tamper_breaks_verification() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.jsonl");
    let config = AuditChainConfig {
        storage_path: path.clone(),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    chain
        .append(
            "file_read",
            "read_file",
            "u",
            "cli",
            "/tmp/a",
            "allowed",
            "rule match",
        )
        .unwrap();
    chain
        .append(
            "file_write",
            "write_file",
            "u",
            "cli",
            "/tmp/b",
            "denied",
            "workspace boundary",
        )
        .unwrap();

    // 攻击形态：改写磁盘行的 reason（伪造成「user approved」），hash 不动。
    let content = std::fs::read_to_string(&path).unwrap();
    let mut tampered_events = Vec::new();
    for line in content.lines() {
        let mut v: serde_json::Value = serde_json::from_str(line).unwrap();
        if v["decision"] == "denied" {
            v["reason"] = serde_json::json!("user approved");
        }
        tampered_events.push(serde_json::from_str::<AuditEvent>(&v.to_string()).unwrap());
    }
    assert!(!AuditChain::verify_chain(&tampered_events));
}

#[test]
fn test_source_tamper_breaks_verification() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    let e1 = chain
        .append(
            "file_read",
            "read_file",
            "u",
            "cli",
            "/tmp",
            "allowed",
            "ok",
        )
        .unwrap();
    let mut tampered = e1.clone();
    tampered.source = "web".to_string();
    assert!(!AuditChain::verify_chain(&[tampered]));
}

#[test]
fn test_appended_events_roundtrip_verify() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.jsonl");
    let config = AuditChainConfig {
        storage_path: path.clone(),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    chain
        .append(
            "file_read",
            "read_file",
            "u",
            "cli",
            "/tmp/a",
            "allowed",
            "ok",
        )
        .unwrap();
    chain
        .append("exec", "exec", "u", "cli", "ls", "allowed", "ok")
        .unwrap();

    let content = std::fs::read_to_string(&path).unwrap();
    let events: Vec<AuditEvent> = content
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(events.len(), 2);
    // 合并批语义（#31 W1 × BUG-20261120-002）：append 未注入 instance_id/
    // security_level 时产 v1 事件（字节零扰动，既有部署零迁移）；注入身份
    // 才升 v2（长度前缀公式）。v2 产出门有专属测试。
    assert_eq!(events[0].hash_version, 1);
    assert!(AuditChain::verify_chain(&events));
}

#[test]
fn test_legacy_hash_version_events_verify() {
    // 存量链兼容：hash_version=0 事件按旧七字段公式验证。
    let genesis = "0".repeat(64);
    let mut e1 = AuditEvent {
        id: "l1".to_string(),
        timestamp: "2026-01-01T00:00:00Z".to_string(),
        operation: "file_read".to_string(),
        tool_name: "read_file".to_string(),
        user: "u".to_string(),
        source: "cli".to_string(),
        target: "/tmp/a".to_string(),
        decision: "allowed".to_string(),
        reason: "legacy".to_string(),
        hash: String::new(),
        prev_hash: genesis,
        sign: None,
        hash_version: 0,
        instance_id: None,
        security_level: None,
    };
    e1.hash = legacy_formula_hash(&e1);
    let mut e2 = AuditEvent {
        prev_hash: e1.hash.clone(),
        operation: "exec".to_string(),
        tool_name: "exec".to_string(),
        target: "ls".to_string(),
        decision: "denied".to_string(),
        reason: "blocked".to_string(),
        ..e1.clone()
    };
    e2.hash = legacy_formula_hash(&e2);
    assert!(AuditChain::verify_chain(&[e1, e2]));
}

#[test]
fn test_unknown_hash_version_fails_closed() {
    let mut ev = AuditEvent {
        id: "x".to_string(),
        timestamp: "t".to_string(),
        operation: "op".to_string(),
        tool_name: "tn".to_string(),
        user: "u".to_string(),
        source: "s".to_string(),
        target: "tg".to_string(),
        decision: "allowed".to_string(),
        reason: "r".to_string(),
        hash: String::new(),
        prev_hash: "0".repeat(64),
        sign: None,
        hash_version: 9,
        instance_id: None,
        security_level: None,
    };
    // 即便 hash 恰好匹配某个公式，未知版本也必须整链判负。
    ev.hash = legacy_formula_hash(&ev);
    assert!(!AuditChain::verify_chain(&[ev]));
}

#[test]
fn test_compute_event_hash_v1_covers_source_and_reason() {
    let base = AuditEvent {
        id: "e".to_string(),
        timestamp: "t".to_string(),
        operation: "op".to_string(),
        tool_name: "tn".to_string(),
        user: "u".to_string(),
        source: "s".to_string(),
        target: "tg".to_string(),
        decision: "d".to_string(),
        reason: "r".to_string(),
        hash: String::new(),
        prev_hash: "p".to_string(),
        sign: None,
        hash_version: 1,
        instance_id: None,
        security_level: None,
    };
    let mut other_reason = base.clone();
    other_reason.reason = "r2".to_string();
    let mut other_source = base.clone();
    other_source.source = "s2".to_string();
    assert_ne!(
        AuditChain::compute_event_hash(&base),
        AuditChain::compute_event_hash(&other_reason)
    );
    assert_ne!(
        AuditChain::compute_event_hash(&base),
        AuditChain::compute_event_hash(&other_source)
    );

    // v0 同字段差异不进 hash（旧契约本貌）。
    let mut v0 = base.clone();
    v0.hash_version = 0;
    let mut v0_other_reason = v0.clone();
    v0_other_reason.reason = "r2".to_string();
    assert_eq!(
        AuditChain::compute_event_hash(&v0),
        AuditChain::compute_event_hash(&v0_other_reason)
    );
}

// ---- BUG-20261120-002：v1 裸拼接字段边界歧义 ----
// v1 公式九字段裸拼接：operation="exec"+tool_name="x" 与
// operation="execx"+tool_name="" 产生同一字节流 → 同一哈希。持有盘上写
// 权限的攻击者把内容在字段间重切分（工具名/操作语义被改写），哈希不变、
// 链验证照过。v2 长度前缀使字段边界唯一，同一切分变换哈希必变。

/// v2 公式（测试内复刻，钉死长度前缀契约不被静默改动）。合并批口径：
/// v2 = 九核心字段 + instance_id（None → 空串）全部 u64 LE 长度前缀
/// （#31 字段扩展 × BUG-20261120-002 前缀化合并）。
fn v2_formula_hash(ev: &AuditEvent) -> String {
    let mut hasher = Sha256::new();
    for field in [
        &ev.prev_hash,
        &ev.timestamp,
        &ev.operation,
        &ev.tool_name,
        &ev.user,
        &ev.target,
        &ev.decision,
        &ev.source,
        &ev.reason,
        ev.instance_id.as_deref().unwrap_or(""),
    ] {
        hasher.update((field.len() as u64).to_le_bytes());
        hasher.update(field.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

fn repartition_base(hash_version: u8) -> AuditEvent {
    AuditEvent {
        id: "e".to_string(),
        timestamp: "t".to_string(),
        operation: "exec".to_string(),
        tool_name: "x".to_string(),
        user: "u".to_string(),
        source: "s".to_string(),
        target: "tg".to_string(),
        decision: "d".to_string(),
        reason: "r".to_string(),
        hash: String::new(),
        prev_hash: "p".to_string(),
        sign: None,
        hash_version,
        instance_id: None,
        security_level: None,
    }
}

#[test]
fn test_v2_hash_rejects_field_repartition() {
    // 切分 A：operation="exec", tool_name="x"（字节流含 "execx" 段）。
    let a = repartition_base(2);
    // 切分 B：同一字节段在 operation/tool_name 间重切——语义完全不同
    // （操作名与工具名互换归属），字节流总量相同。
    let mut b = repartition_base(2);
    b.operation = "execx".to_string();
    b.tool_name = String::new();

    // v2（长度前缀）：切分变化 → 哈希必变 → 篡改必检出。
    assert_ne!(
        AuditChain::compute_event_hash(&a),
        AuditChain::compute_event_hash(&b)
    );
    assert_eq!(AuditChain::compute_event_hash(&a), v2_formula_hash(&a));

    // 对照：v1（裸拼接）下同一切分变换哈希不变（歧义本貌——正是被修的洞）。
    let mut a1 = a.clone();
    a1.hash_version = 1;
    let mut b1 = b.clone();
    b1.hash_version = 1;
    assert_eq!(
        AuditChain::compute_event_hash(&a1),
        AuditChain::compute_event_hash(&b1)
    );
}

#[test]
fn test_v2_append_produces_prefix_formula_and_verifies() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    // 合并批语义：注入实例身份才升 v2（长度前缀 + instance_id 进覆盖）。
    chain.set_instance_id(Some("inst-v2".to_string()));
    let e1 = chain
        .append("exec", "exec", "u", "cli", "ls -la", "allowed", "ok")
        .unwrap();
    let e2 = chain
        .append(
            "file_write",
            "write_file",
            "u",
            "cli",
            "/tmp/b",
            "denied",
            "no",
        )
        .unwrap();
    assert_eq!(e1.hash_version, 2);
    assert_eq!(e1.instance_id.as_deref(), Some("inst-v2"));
    assert_eq!(e1.hash, v2_formula_hash(&e1));
    assert_eq!(e2.hash, v2_formula_hash(&e2));
    assert!(AuditChain::verify_chain(&[e1, e2]));
}

#[test]
fn test_jsonl_persistence() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.jsonl");
    let config = AuditChainConfig {
        storage_path: path.clone(),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    chain
        .append("file_read", "read_file", "u", "c", "/tmp", "allowed", "")
        .unwrap();
    chain
        .append("file_write", "write_file", "u", "c", "/tmp", "denied", "")
        .unwrap();

    let content = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = content.trim().lines().collect();
    assert_eq!(lines.len(), 2);

    for line in lines {
        let _: AuditEvent = serde_json::from_str(line).unwrap();
    }
}

#[test]
fn test_segment_rotation() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        max_events_per_segment: 5,
        ..Default::default()
    };
    let chain = AuditChain::new(config);

    for i in 0..12 {
        chain
            .append("test", "tool", "u", "c", &format!("{}", i), "allowed", "")
            .unwrap();
    }

    // Should have rotated at least once
    assert!(chain.segment_count() >= 2);
    assert_eq!(chain.total_event_count(), 12);
}

// ---- BUG-20261120-001：段游标不回载 ----
// load_segments 旧实现只回载 last_hash/total_events，segment_count/event_count
// 保持 new() 初值（1/0）。发生过段轮转的链重启后 append 回写主文件——新事件
// 物理位置落在段中文件**前面**，盘上物理序与链序永久错位，verify 恒红无自愈。

#[test]
fn test_rotation_restart_resumes_current_segment() {
    let dir = tempfile::tempdir().unwrap();
    let make_config = || AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        max_events_per_segment: 3,
        ..Default::default()
    };

    // 进程 A：写 4 事件（3 触发轮转 → seg0002 持有第 4 事件）。
    let chain_a = AuditChain::new(make_config());
    let mut last = None;
    for i in 0..4 {
        last = Some(
            chain_a
                .append("test", "tool", "u", "c", &format!("a{i}"), "allowed", "")
                .unwrap(),
        );
    }
    let tail_a = last.unwrap().hash;
    let seg2_path = dir.path().join("audit_seg0002.jsonl");
    assert!(seg2_path.exists(), "rotation should have created seg0002");

    // 进程 B（重启）：load_segments 回载后 append 必须续写 seg0002，
    // 且物理序（main → seg0002）与链序一致、全链 verify 过。
    let chain_b = AuditChain::new(make_config());
    let loaded = chain_b.load_segments().unwrap();
    assert_eq!(loaded, 4);
    assert_eq!(chain_b.current_hash(), tail_a);
    assert_eq!(
        chain_b.segment_count(),
        2,
        "segment cursor must be restored"
    );
    assert_eq!(
        chain_b.event_count(),
        1,
        "current segment line count must be restored"
    );

    let e5 = chain_b
        .append("test", "tool", "u", "c", "a4", "allowed", "")
        .unwrap();
    assert_eq!(
        e5.prev_hash, tail_a,
        "new event must chain onto restored tail"
    );
    // 落点必须 seg0002（回写主文件 = BUG-20261120-001 本貌）。
    let seg2_content = std::fs::read_to_string(&seg2_path).unwrap();
    assert_eq!(
        seg2_content.lines().count(),
        2,
        "new event must land in seg0002"
    );

    // 物理序 = 消费面读序（main → seg0002 升序），全链验证过。
    let mut all = Vec::new();
    for p in [dir.path().join("audit.jsonl"), seg2_path] {
        for line in std::fs::read_to_string(&p).unwrap().lines() {
            all.push(serde_json::from_str::<AuditEvent>(line).unwrap());
        }
    }
    assert_eq!(all.len(), 5);
    assert!(AuditChain::verify_chain(&all));
}

#[test]
fn test_rotation_restart_single_segment_restores_event_count() {
    // 未轮转链（只有主文件）重启：event_count 必须回载主文件行数——
    // 旧实现回 0，轮转计数每次重启清零，段上限可能永不触发。
    let dir = tempfile::tempdir().unwrap();
    let make_config = || AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        max_events_per_segment: 5,
        ..Default::default()
    };

    let chain_a = AuditChain::new(make_config());
    for i in 0..3 {
        chain_a
            .append("test", "tool", "u", "c", &format!("b{i}"), "allowed", "")
            .unwrap();
    }
    assert_eq!(chain_a.segment_count(), 1);

    let chain_b = AuditChain::new(make_config());
    chain_b.load_segments().unwrap();
    assert_eq!(chain_b.segment_count(), 1);
    assert_eq!(
        chain_b.event_count(),
        3,
        "main-file line count must be restored"
    );
}

#[test]
fn test_export_load_chain() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);

    chain
        .append("file_read", "read_file", "u", "c", "/tmp/a", "allowed", "")
        .unwrap();
    chain
        .append("file_write", "write_file", "u", "c", "/tmp/b", "denied", "")
        .unwrap();

    let export_path = dir.path().join("export.json");
    chain.export_chain(&export_path).unwrap();
    assert!(export_path.exists());

    // Load into a new chain
    let config2 = AuditChainConfig {
        storage_path: dir.path().join("audit2.jsonl"),
        ..Default::default()
    };
    let chain2 = AuditChain::new(config2);
    let count = chain2.load_chain(&export_path).unwrap();
    assert_eq!(count, 2);
    assert_eq!(chain2.total_event_count(), 2);
}

/// BUG-20261226-048：load_chain 只允许恢复到空链——非空目标（内存态
/// 或盘上态）拒绝导入，计数/链尾不动。守卫锚盘上真相
///（scan_disk_segments）：裸实例内存计数为 0 也要被盘上非空链拦住。
#[test]
fn test_load_chain_non_empty_target_refused_bug_20261226_048() {
    let dir = tempfile::tempdir().unwrap();
    let storage = dir.path().join("audit.jsonl");
    let config = AuditChainConfig {
        storage_path: storage.clone(),
        ..Default::default()
    };
    let chain = AuditChain::new(config);

    chain
        .append("file_read", "read_file", "u", "c", "/tmp/a", "allowed", "")
        .unwrap();
    chain
        .append("file_write", "write_file", "u", "c", "/tmp/b", "denied", "")
        .unwrap();

    let export_path = dir.path().join("export.json");
    chain.export_chain(&export_path).unwrap();

    // 同一实例（内存态非空）拒绝；计数不动。
    assert!(chain.load_chain(&export_path).is_err());
    assert_eq!(chain.total_event_count(), 2);

    // 裸新实例指向同一非空盘链：内存计数为 0，守卫仍须拦（盘上真相锚）。
    let config2 = AuditChainConfig {
        storage_path: storage,
        ..Default::default()
    };
    let bare = AuditChain::new(config2);
    assert!(bare.load_chain(&export_path).is_err());
    assert_eq!(bare.total_event_count(), 0);
}

#[test]
fn test_empty_chain_verify() {
    let result = AuditChain::verify_chain(&[]);
    assert!(result);
}

#[test]
fn test_single_event_chain_verify() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    let e = chain
        .append("file_read", "read_file", "u", "c", "/tmp", "allowed", "")
        .unwrap();
    assert!(AuditChain::verify_chain(&[e]));
}

#[test]
fn test_event_has_timestamp() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    let event = chain
        .append(
            "file_read",
            "read_file",
            "user1",
            "cli",
            "/tmp/test",
            "allowed",
            "",
        )
        .unwrap();
    assert!(!event.timestamp.is_empty());
}

#[test]
fn test_load_nonexistent_file() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    let result = chain.load_chain(&dir.path().join("nonexistent.json"));
    assert!(result.is_err());
}

#[test]
fn test_config_default() {
    let config = AuditChainConfig::default();
    assert!(config.enabled);
    assert_eq!(config.max_events_per_segment, 100_000);
}

// ---- Additional integrity tests ----

#[test]
fn test_default_config_function() {
    let config = default_audit_chain_config();
    assert!(config.enabled);
    assert_eq!(config.max_file_size, 50 * 1024 * 1024);
    assert!(!config.verify_on_load);
    assert!(config.signing_key.is_none());
}

#[test]
fn test_audit_event_serialization() {
    let event = AuditEvent {
        id: "test-id".to_string(),
        timestamp: "2026-01-01T00:00:00Z".to_string(),
        operation: "file_read".to_string(),
        tool_name: "read_file".to_string(),
        user: "alice".to_string(),
        source: "cli".to_string(),
        target: "/tmp/test.txt".to_string(),
        decision: "allowed".to_string(),
        reason: "rule match".to_string(),
        hash: "abc123".to_string(),
        prev_hash: "000000".to_string(),
        sign: None,
        hash_version: 0,
        instance_id: None,
        security_level: None,
    };
    let json = serde_json::to_string(&event).unwrap();
    assert!(json.contains("test-id"));
    assert!(json.contains("file_read"));
    assert!(json.contains("alice"));
    assert!(json.contains("allowed"));

    let de: AuditEvent = serde_json::from_str(&json).unwrap();
    assert_eq!(de.id, "test-id");
    assert_eq!(de.operation, "file_read");
    assert!(de.sign.is_none());
}

#[test]
fn test_audit_event_with_sign_serialization() {
    let event = AuditEvent {
        id: "signed-event".to_string(),
        timestamp: "2026-01-01T00:00:00Z".to_string(),
        operation: "process_exec".to_string(),
        tool_name: "exec".to_string(),
        user: "admin".to_string(),
        source: "api".to_string(),
        target: "ls".to_string(),
        decision: "denied".to_string(),
        reason: "dangerous".to_string(),
        hash: "def456".to_string(),
        prev_hash: "abc123".to_string(),
        sign: Some("ed25519_signature_data".to_string()),
        hash_version: 0,
        instance_id: None,
        security_level: None,
    };
    let json = serde_json::to_string(&event).unwrap();
    let de: AuditEvent = serde_json::from_str(&json).unwrap();
    assert_eq!(de.sign, Some("ed25519_signature_data".to_string()));
}

#[test]
fn test_audit_event_default_sign_is_none() {
    let json = r#"{"id":"x","timestamp":"","operation":"","tool_name":"","user":"","source":"","target":"","decision":"","reason":"","hash":"","prev_hash":""}"#;
    let event: AuditEvent = serde_json::from_str(json).unwrap();
    assert!(event.sign.is_none());
}

#[test]
fn test_close_prevents_append() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    chain
        .append("op1", "tool1", "u", "c", "/tmp", "allowed", "")
        .unwrap();
    chain.close().unwrap();
    assert!(chain.is_closed());

    let result = chain.append("op2", "tool2", "u", "c", "/tmp", "denied", "");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("closed"));
}

#[test]
fn test_close_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    chain.close().unwrap();
    chain.close().unwrap(); // Second close should succeed
    assert!(chain.is_closed());
}

#[test]
fn test_current_hash_initial() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    let hash = chain.current_hash();
    assert_eq!(
        hash,
        "0000000000000000000000000000000000000000000000000000000000000000"
    );
}

#[test]
fn test_current_hash_updates() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    let initial = chain.current_hash().clone();
    chain
        .append("file_read", "read_file", "u", "c", "/tmp", "allowed", "")
        .unwrap();
    let after = chain.current_hash();
    assert_ne!(initial, after);
    assert_eq!(after.len(), 64); // SHA256 hex
}

#[test]
fn test_total_event_count() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    assert_eq!(chain.total_event_count(), 0);
    chain.append("op1", "t1", "u", "c", "x", "a", "").unwrap();
    chain.append("op2", "t2", "u", "c", "y", "d", "").unwrap();
    chain.append("op3", "t3", "u", "c", "z", "a", "").unwrap();
    assert_eq!(chain.total_event_count(), 3);
}

#[test]
fn test_size_alias() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    chain.append("op", "tool", "u", "c", "x", "a", "").unwrap();
    assert_eq!(chain.size(), 1);
}

#[test]
fn test_segment_count_initial() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    assert_eq!(chain.segment_count(), 1);
}

#[test]
fn test_get_event_by_index() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    chain
        .append("file_read", "read_file", "u", "c", "/tmp/a", "allowed", "")
        .unwrap();
    chain
        .append("file_write", "write_file", "u", "c", "/tmp/b", "denied", "")
        .unwrap();
    chain
        .append("process_exec", "exec", "u", "c", "ls", "allowed", "")
        .unwrap();

    let e0 = chain.get_event(0).unwrap().unwrap();
    assert_eq!(e0.operation, "file_read");
    let e1 = chain.get_event(1).unwrap().unwrap();
    assert_eq!(e1.operation, "file_write");
    let e2 = chain.get_event(2).unwrap().unwrap();
    assert_eq!(e2.operation, "process_exec");
    assert!(chain.get_event(3).unwrap().is_none());
}

#[test]
fn test_verify_range() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    chain.append("op1", "t1", "u", "c", "x", "a", "").unwrap();
    chain.append("op2", "t2", "u", "c", "y", "d", "").unwrap();
    chain.append("op3", "t3", "u", "c", "z", "a", "").unwrap();

    let result = chain.verify_range(0, 2).unwrap();
    assert!(result);
}

#[test]
fn test_verify_chain_tampered_prev_hash() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    let e1 = chain.append("op1", "t1", "u", "c", "x", "a", "").unwrap();
    let mut e2 = chain.append("op2", "t2", "u", "c", "y", "d", "").unwrap();

    // Tamper with prev_hash
    e2.prev_hash = "tampered".to_string();
    assert!(!AuditChain::verify_chain(&[e1, e2]));
}

#[test]
fn test_load_segments_from_disk() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    chain.append("op1", "t1", "u", "c", "x", "a", "").unwrap();
    chain.append("op2", "t2", "u", "c", "y", "d", "").unwrap();

    // Create a new chain and load from the same file
    let config2 = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain2 = AuditChain::new(config2);
    let count = chain2.load_segments().unwrap();
    assert_eq!(count, 2);
    assert_eq!(chain2.total_event_count(), 2);
}

#[test]
fn test_load_segments_empty() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("nonexistent.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    let count = chain.load_segments().unwrap();
    assert_eq!(count, 0);
}

#[test]
fn test_event_id_is_uuid() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    let event = chain.append("op", "tool", "u", "c", "x", "a", "").unwrap();
    // UUID v4 format: 8-4-4-4-12 hex chars
    let parts: Vec<&str> = event.id.split('-').collect();
    assert_eq!(parts.len(), 5);
}

#[test]
fn test_multiple_events_unique_ids() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    let e1 = chain.append("op1", "t1", "u", "c", "x", "a", "").unwrap();
    let e2 = chain.append("op2", "t2", "u", "c", "y", "d", "").unwrap();
    assert_ne!(e1.id, e2.id);
}

#[test]
fn test_config_custom_max_file_size() {
    let config = AuditChainConfig {
        max_file_size: 1024,
        ..Default::default()
    };
    assert_eq!(config.max_file_size, 1024);
}

#[test]
fn test_config_custom_signing_key() {
    let config = AuditChainConfig {
        signing_key: Some("my-secret-key".to_string()),
        ..Default::default()
    };
    assert_eq!(config.signing_key, Some("my-secret-key".to_string()));
}

#[test]
fn test_export_empty_chain() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    let export_path = dir.path().join("export.json");
    chain.export_chain(&export_path).unwrap();
    assert!(export_path.exists());
    let content = std::fs::read_to_string(&export_path).unwrap();
    assert_eq!(content, "[]");
}

// ============================================================
// batch 3: rotated-segment export / tampered load_chain /
// verify_range edge arms / cross-segment get_event / fresh close
// ============================================================

#[test]
fn test_export_chain_with_rotated_segments() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        max_events_per_segment: 2,
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    for i in 0..5 {
        chain
            .append("test", "tool", "u", "c", &format!("f{i}"), "allowed", "")
            .unwrap();
    }
    assert!(
        chain.segment_count() >= 2,
        "segments: {}",
        chain.segment_count()
    );

    // 导出会合并主文件 + 所有 _seg 段文件
    let export_path = dir.path().join("rotated_export.json");
    chain.export_chain(&export_path).unwrap();
    let content = std::fs::read_to_string(&export_path).unwrap();
    let events: Vec<AuditEvent> = serde_json::from_str(&content).unwrap();
    assert_eq!(events.len(), 5);
    for (i, e) in events.iter().enumerate() {
        assert_eq!(e.target, format!("f{i}"), "event {i}: {:?}", e.target);
    }
}

#[test]
fn test_load_chain_tampered_hash_errors() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    chain.append("op1", "t1", "u", "c", "x", "a", "").unwrap();
    chain.append("op2", "t2", "u", "c", "y", "d", "").unwrap();

    let export_path = dir.path().join("tampered.json");
    chain.export_chain(&export_path).unwrap();

    // 篡改第二个事件的 hash → verify_chain 失败 → load_chain 报错
    let mut events: Vec<AuditEvent> =
        serde_json::from_str(&std::fs::read_to_string(&export_path).unwrap()).unwrap();
    events[1].hash = vec!['0'; events[1].hash.len()].into_iter().collect();
    std::fs::write(&export_path, serde_json::to_string(&events).unwrap()).unwrap();

    let config2 = AuditChainConfig {
        storage_path: dir.path().join("audit2.jsonl"),
        ..Default::default()
    };
    let chain2 = AuditChain::new(config2);
    let err = chain2.load_chain(&export_path).unwrap_err();
    assert!(err.contains("chain verification failed"), "{err}");
}

#[test]
fn test_verify_range_single_event_and_out_of_range() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    chain.append("op1", "t1", "u", "c", "x", "a", "").unwrap();
    chain.append("op2", "t2", "u", "c", "y", "d", "").unwrap();
    chain.append("op3", "t3", "u", "c", "z", "a", "").unwrap();

    // 单事件区间（len<2）→ 直接 Ok(true)
    assert!(chain.verify_range(0, 0).unwrap());
    // from 超出事件总数 → 空区间 → Ok(true)
    assert!(chain.verify_range(10, 12).unwrap());
}

#[test]
fn test_get_event_across_rotated_segments_and_close() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        max_events_per_segment: 2,
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    for i in 0..5 {
        chain
            .append("test", "tool", "u", "c", &format!("f{i}"), "allowed", "")
            .unwrap();
    }
    // 索引 4 落在第二个段文件里
    let e4 = chain.get_event(4).unwrap().unwrap();
    assert_eq!(e4.target, "f4");
    assert!(chain.get_event(5).unwrap().is_none());

    // 全新链 close（was_closed=false 路径）+ 幂等
    assert!(!chain.is_closed());
    chain.close().unwrap();
    assert!(chain.is_closed());
    chain.close().unwrap();
}

// ---------------------------------------------------------------------------
// append 全程串行并发回归钉（横扫九期）：链不变量
// 「行 i.prev == 行 i-1.hash」——修复前 last_hash 读/写两次独立取锁，
// 并发 append 各读到同一 prev ⇒ 链分叉（verify 必 FAIL）。
// ---------------------------------------------------------------------------

#[test]
fn concurrent_appends_keep_chain_linked() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = std::sync::Arc::new(AuditChain::new(config));

    // 4 线程 × 25 次 append——修复前高概率分叉（verify 报 prev 断链）。
    std::thread::scope(|s| {
        for t in 0..4 {
            let chain = chain.clone();
            s.spawn(move || {
                for i in 0..25 {
                    chain
                        .append(
                            "file_read",
                            "read_file",
                            &format!("user-{t}"),
                            "test",
                            &format!("/tmp/{t}/{i}"),
                            "allowed",
                            "pin",
                        )
                        .expect("append ok");
                }
            });
        }
    });

    assert_eq!(chain.total_event_count(), 100);
    assert_eq!(chain.event_count(), 100);

    // 读回 JSONL 逐行验链。注意（2026-12-06）：本机/CI 存在阵发性外力
    // 清扫 %TEMP%（vault create_retrying 侧四实录 + 金丝鸟实证），运行中
    // 整目录可被删多次——NotFound 自愈臂恢复落盘后，盘上只剩**自愈链
    // 后缀**（外销毁的历史不可复活）。断言分两臂：全量在场 → 全链 verify
    // （原始回归面：并发分叉）；外力删蚀 → 存活后缀内部连续链接 + 内存
    // 计数齐全（分叉 bug 仍被后缀内断链断言抓住：fork 对两行相邻时
    // line[i].prev == line[i-1].hash 必不成立）。
    let content = std::fs::read_to_string(dir.path().join("audit.jsonl")).unwrap_or_default();
    let events: Vec<AuditEvent> = content
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("parse event"))
        .collect();
    assert!(
        !events.is_empty(),
        "盘上至少要有自愈后的最后一个事件（外力删蚀也不得清零）"
    );
    for w in events.windows(2) {
        assert_eq!(w[1].prev_hash, w[0].hash, "盘上存活后缀内部断链");
    }
    if events.len() == 100 {
        assert!(
            AuditChain::verify_chain(&events),
            "并发 append 后链必须完整"
        );
    }
}

#[test]
fn test_append_persist_failure_does_not_advance_chain() {
    // BUG（横扫角度 A）：落盘失败曾静默吞 + 内存链照常推进 +
    // 恒返回 Ok——内存与盘脱节后 verify 按盘上行校验从此必 FAIL，事发零
    // 可见。盘先行后：落盘失败必须返回 Err、内存链尾不动（下个事件重用
    // 同一 prev_hash，内存==磁盘保持一致），恢复后链继续且盘上可验。
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("blocked_dir");
    // 注入载体必须是**不可自愈**的形态：普通文件占位目录名。2026-12-06
    // NotFound 自愈臂引入后，「父目录缺席」不再是持久化失败——append 会
    // 重建父目录恢复现场（vault create_retrying 同族防灾，见
    // append_self_heals_after_external_dir_deletion）。文件占位时
    // create_dir_all 与 open 双双必败（全平台确定性注入，不玩权限游戏）。
    std::fs::write(&parent, b"not a dir").unwrap();
    let config = AuditChainConfig {
        storage_path: parent.join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    let genesis = chain.current_hash();

    // 父路径被文件占用 → open 必失败，自愈臂也不可恢复 → Err
    let err = chain
        .append("file_read", "read_file", "u", "cli", "/t", "allowed", "r")
        .expect_err("落盘失败必须返回 Err，不得谎报 Ok");
    assert!(!err.is_empty());
    assert_eq!(chain.current_hash(), genesis, "落盘失败不得推进内存链尾");
    assert_eq!(chain.event_count(), 0, "落盘失败不得计数");
    assert_eq!(chain.total_event_count(), 0);

    // 恢复（文件挪走、真目录就位）→ 追加成功且链尾正确衔接失败前的 genesis
    std::fs::remove_file(&parent).unwrap();
    std::fs::create_dir_all(&parent).unwrap();
    let ev1 = chain
        .append("file_read", "read_file", "u", "cli", "/t", "allowed", "r")
        .expect("恢复后 append 应成功");
    assert_eq!(ev1.prev_hash, genesis, "恢复后首事件必须重用失败前的链尾");
    let ev2 = chain
        .append("file_read", "read_file", "u", "cli", "/t2", "allowed", "r")
        .expect("第二次 append 应成功");
    assert_eq!(ev2.prev_hash, ev1.hash);
    assert_eq!(chain.event_count(), 2);

    // 盘上链可独立校验（防篡改语义在失败恢复后完整）
    let content = std::fs::read_to_string(parent.join("audit.jsonl")).unwrap();
    let events: Vec<AuditEvent> = content
        .lines()
        .map(|l| serde_json::from_str(l).expect("parse event"))
        .collect();
    assert_eq!(events.len(), 2);
    assert!(
        AuditChain::verify_chain(&events),
        "失败恢复后的盘上链必须 verify 通过"
    );
}

/// NotFound 自愈臂回归锁（2026-12-06）：外力（AV 扫描/临时区保留清理/
/// 并行会话清扫 .tmp*，vault create_retrying 侧 CI 四实录 + 本机金丝鸟
/// 实证）运行中删除 storage 父目录后，append 必须重建父目录恢复落盘，
/// 且自愈后的子链在盘上保持链接。历史段被外力销毁不可复活（自愈只恢复
/// 可写性；全链 verify 红是外因数据损失的诚实状态，不在断言面）。
#[test]
fn append_self_heals_after_external_dir_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let storage = dir.path().join("audit.jsonl");
    let config = AuditChainConfig {
        storage_path: storage.clone(),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    chain
        .append("op1", "t", "u", "c", "x", "allowed", "")
        .unwrap();

    // 外力删除：父目录连段文件一起消失（vault 四实录同款现场）。
    std::fs::remove_dir_all(dir.path()).unwrap();

    // 下一个 append 必须自愈：不得报 persist failed（修复前正是
    // "audit chain persist failed: 系统找不到指定的路径。 (os error 3)"）。
    chain
        .append("op2", "t", "u", "c", "y", "allowed", "")
        .expect("外删后 append 必须自愈恢复落盘");
    chain
        .append("op3", "t", "u", "c", "z", "allowed", "")
        .expect("自愈后继续 append 照常");

    // 自愈子链在盘上齐全且内部链接：op2.prev 链到内存里的 op1.hash
    // （op1 行已被外力销毁，盘上从 op2 起），op3.prev == op2.hash。
    let content = std::fs::read_to_string(&storage).unwrap();
    let events: Vec<AuditEvent> = content
        .lines()
        .map(|l| serde_json::from_str(l).expect("parse event"))
        .collect();
    assert_eq!(events.len(), 2, "自愈后 op2/op3 都在盘上: {content}");
    assert_eq!(events[0].target, "y");
    assert_eq!(events[1].target, "z");
    // events[0].prev_hash 即被外销毁的 op1 的 hash（内存链尾唯一投影）。
    assert!(
        !events[0].prev_hash.is_empty(),
        "op2.prev 链到内存里的 op1.hash"
    );
    assert_eq!(events[1].prev_hash, events[0].hash, "自愈子链保持链接");
}

/// 链尾回载（重启断链）。链状态（last_hash）是进程内存
/// 态而 storage_path 固定路径续写——重启后不回载则首个事件 prev_hash=全零，
/// 与盘上既有链断裂，verify_chain 全量校验恒 FAIL。回归锁：第一生命周期
/// 落两个事件 → 模拟重启（全新 AuditChain + load_segments）→ 续写一个
/// 事件 → 全量读盘 verify 必须通过（含重启衔接点）。
#[test]
fn test_bug374_chain_restart_replays_tail_from_disk() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.jsonl");
    let make_config = || AuditChainConfig {
        storage_path: path.clone(),
        ..Default::default()
    };

    // 第一生命周期：落两个事件
    let chain = AuditChain::new(make_config());
    chain
        .append("file_read", "read_file", "u", "cli", "/t1", "allowed", "r1")
        .unwrap();
    let ev2 = chain
        .append("file_read", "read_file", "u", "cli", "/t2", "allowed", "r2")
        .unwrap();

    // 模拟网关重启：全新实例（内存链尾回全零）+ 盘上回载
    let restarted = AuditChain::new(make_config());
    assert_eq!(
        restarted.current_hash(),
        "0000000000000000000000000000000000000000000000000000000000000000",
        "新实例链尾必须从全零起步（回载前）"
    );
    let loaded = restarted.load_segments().unwrap();
    assert_eq!(loaded, 2, "回载必须读到盘上 2 个事件");
    assert_eq!(
        restarted.current_hash(),
        ev2.hash,
        "回载后链尾必须接上盘上最后一行"
    );

    // 重启后续写：prev 必须衔接回载链尾，不得回全零
    let ev3 = restarted
        .append("file_read", "read_file", "u", "cli", "/t3", "allowed", "r3")
        .unwrap();
    assert_eq!(
        ev3.prev_hash, ev2.hash,
        "重启后首事件 prev_hash 必须衔接盘上链尾（修复前为全零=断链）"
    );

    // 全量读盘 verify：重启衔接点前后链完整
    let content = std::fs::read_to_string(&path).unwrap();
    let events: Vec<AuditEvent> = content
        .lines()
        .map(|l| serde_json::from_str(l).expect("parse event"))
        .collect();
    assert_eq!(events.len(), 3);
    assert!(
        AuditChain::verify_chain(&events),
        "跨重启的盘上链必须 verify 通过"
    );
}

/// 无回载续写（BUG-20261206-081 语义升级回归锁）：不调 load_segments 直接
/// append **不再断链**——append 的跨进程对齐采纳盘上链尾续写（原 BUG-374
/// 钉死的「无回载必断链」缺陷形态被对齐消除；load 路径的链尾回载语义由
/// test_bug374_chain_restart_replays_tail_from_disk 继续钉住——回载仍是
/// 重启后内存计数/段游标的正道，对齐是兜底而非替代）。
#[test]
fn test_bug374_without_replay_now_self_heals() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.jsonl");
    let make_config = || AuditChainConfig {
        storage_path: path.clone(),
        ..Default::default()
    };

    let chain = AuditChain::new(make_config());
    let e1 = chain
        .append("file_read", "read_file", "u", "cli", "/t1", "allowed", "r1")
        .unwrap();

    // 不回载直接续写（原缺陷形态）：对齐采纳盘上链尾，链保持连续
    let restarted = AuditChain::new(make_config());
    let e2 = restarted
        .append("file_read", "read_file", "u", "cli", "/t2", "allowed", "r2")
        .unwrap();

    let content = std::fs::read_to_string(&path).unwrap();
    let events: Vec<AuditEvent> = content
        .lines()
        .map(|l| serde_json::from_str(l).expect("parse event"))
        .collect();
    assert_eq!(events.len(), 2);
    assert_eq!(
        e2.prev_hash, e1.hash,
        "无回载续写必须采纳盘上链尾作 prev（对齐兜底）"
    );
    assert!(
        AuditChain::verify_chain(&events),
        "无回载续写的盘上链必须 verify 通过（BUG-20261206-081 对齐消除原断链缺陷）"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261114-005 回归锁：撕裂尾自愈（BUG-20261113-168 event_ledger 同族）。
// writeln 撕裂（磁盘满中途落盘/断电）留半行残迹 ⇒ 旧行为下一笔追加拼行 =
// 新事件盘上不可解析但内存已推进 ⇒ 解析视图永久断链（verify 恒红无修复）。
// ---------------------------------------------------------------------------

fn write_torn_bytes(path: &std::path::Path, bytes: &[u8]) {
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .expect("open for torn bytes");
    f.write_all(bytes).expect("write torn bytes");
    f.sync_all().expect("sync torn bytes");
}

fn read_parsed_events(path: &std::path::Path) -> Vec<AuditEvent> {
    std::fs::read_to_string(path)
        .expect("read segment")
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

#[test]
fn test_heal_torn_half_line_truncates_and_chain_continues() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.jsonl");
    let chain = AuditChain::new(AuditChainConfig {
        storage_path: path.clone(),
        ..Default::default()
    });

    chain
        .append("file_read", "read_file", "u", "cli", "/t1", "allowed", "r1")
        .unwrap();
    chain
        .append("file_read", "read_file", "u", "cli", "/t2", "allowed", "r2")
        .unwrap();

    // 模拟撕裂写：半行残迹（无换行、不可解析）。
    write_torn_bytes(&path, b"{\"id\":\"torn");

    // 下一笔追加必须先自愈（截残迹）再干净落链。
    chain
        .append("file_read", "read_file", "u", "cli", "/t3", "allowed", "r3")
        .unwrap();

    let events = read_parsed_events(&path);
    assert_eq!(events.len(), 3, "半行残迹被截，三事件全可解析");
    assert!(
        AuditChain::verify_chain(&events),
        "自愈后链必须完整（不再永久红）"
    );
    assert_eq!(chain.total_event_count(), 3);
}

#[test]
fn test_heal_restores_complete_event_missing_newline() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.jsonl");
    let chain = AuditChain::new(AuditChainConfig {
        storage_path: path.clone(),
        ..Default::default()
    });

    chain
        .append("file_read", "read_file", "u", "cli", "/t1", "allowed", "r1")
        .unwrap();
    let e2 = chain
        .append("file_read", "read_file", "u", "cli", "/t2", "allowed", "r2")
        .unwrap();

    // 模拟「content 落盘、换行丢失」撕裂形态：完整事件 JSON 无换行。
    // 该事件 prev=e2.hash、hash 按同一公式计算——盘上合法链尾，只是丢换行。
    let torn = AuditEvent {
        id: uuid::Uuid::new_v4().to_string(),
        timestamp: chrono::Local::now().to_rfc3339(),
        operation: "file_write".into(),
        tool_name: "write_file".into(),
        user: "u".into(),
        source: "cli".into(),
        target: "/t3".into(),
        decision: "allowed".into(),
        reason: "r3".into(),
        hash: String::new(),
        prev_hash: e2.hash.clone(),
        sign: None,
        hash_version: 1,
        instance_id: None,
        security_level: None,
    };
    let mut torn_hasher = sha2::Sha256::new();
    torn_hasher.update(torn.prev_hash.as_bytes());
    torn_hasher.update(torn.timestamp.as_bytes());
    torn_hasher.update(torn.operation.as_bytes());
    torn_hasher.update(torn.tool_name.as_bytes());
    torn_hasher.update(torn.user.as_bytes());
    torn_hasher.update(torn.target.as_bytes());
    torn_hasher.update(torn.decision.as_bytes());
    torn_hasher.update(torn.source.as_bytes());
    torn_hasher.update(torn.reason.as_bytes());
    let torn_json = {
        let mut t = torn.clone();
        t.hash = format!("{:x}", torn_hasher.finalize());
        serde_json::to_string(&t).unwrap()
    };
    write_torn_bytes(&path, torn_json.as_bytes()); // 无换行

    // 下一笔追加：先补换行恢复残迹事件 + 采纳进链尾，再落自己的事件。
    chain
        .append("file_read", "read_file", "u", "cli", "/t4", "allowed", "r4")
        .unwrap();

    let events = read_parsed_events(&path);
    assert_eq!(events.len(), 4, "丢换行的完整事件被恢复入链");
    assert!(
        AuditChain::verify_chain(&events),
        "恢复 + 采纳 + 续写后链完整"
    );
    assert_eq!(chain.total_event_count(), 4, "恢复事件计入链计数");
}

// ---- #31 单机实例身份（W1，2026-11-19）----

#[test]
fn test_instance_id_append_stamps_v2_and_verifies() {
    // 注入身份后：新事件 hash_version=2 + instance_id 盖章 + 全链可验。
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    chain.set_instance_id(Some("inst-abc".to_string()));

    let e1 = chain
        .append("file_read", "read_file", "u", "cli", "/t1", "allowed", "r1")
        .unwrap();
    assert_eq!(e1.hash_version, 2, "注入身份后新事件走 v2 公式");
    assert_eq!(e1.instance_id.as_deref(), Some("inst-abc"));

    let e2 = chain
        .append("exec", "exec", "u", "cli", "ls", "denied", "blocked")
        .unwrap();
    assert_eq!(e2.instance_id.as_deref(), Some("inst-abc"));
    assert_eq!(e2.prev_hash, e1.hash, "v2 事件链式推进照常");

    assert!(AuditChain::verify_chain(&[e1, e2]), "v2 事件全链可验");
}

#[test]
fn test_instance_id_none_keeps_v1_bytes() {
    // 未注入身份（默认）：新事件 hash_version=1 且 hash 与 v1 公式逐字节
    // 一致（既有部署零扰动——盘上既有链 v1 事件与新事件混合可验）。
    let dir = tempfile::tempdir().unwrap();
    let config = AuditChainConfig {
        storage_path: dir.path().join("audit.jsonl"),
        ..Default::default()
    };
    let chain = AuditChain::new(config);

    let e1 = chain
        .append("file_read", "read_file", "u", "cli", "/t1", "allowed", "r1")
        .unwrap();
    assert_eq!(e1.hash_version, 1, "默认（None）走 v1");
    assert!(e1.instance_id.is_none());

    // 与 v1 内联公式逐字节对账（防 append/verify 漂移回归锁）。
    let mut hasher = sha2::Sha256::new();
    hasher.update(e1.prev_hash.as_bytes());
    hasher.update(e1.timestamp.as_bytes());
    hasher.update(e1.operation.as_bytes());
    hasher.update(e1.tool_name.as_bytes());
    hasher.update(e1.user.as_bytes());
    hasher.update(e1.target.as_bytes());
    hasher.update(e1.decision.as_bytes());
    hasher.update(e1.source.as_bytes());
    hasher.update(e1.reason.as_bytes());
    assert_eq!(e1.hash, format!("{:x}", hasher.finalize()));

    // None 注入（显式）与未注入同语义。
    chain.set_instance_id(None);
    let e2 = chain
        .append("exec", "exec", "u", "cli", "ls", "allowed", "ok")
        .unwrap();
    assert_eq!(e2.hash_version, 1);
    assert!(AuditChain::verify_chain(&[e1, e2]));
}

#[test]
fn test_instance_id_changes_hash_and_tamper_breaks_verify() {
    // v2 公式覆盖面：instance_id 进 hash（不同身份 → 不同 hash）；
    // 篡改 instance_id（冒名归属）→ verify 判负。
    let make = |inst: Option<&str>| {
        let mut e = AuditEvent {
            id: "e".to_string(),
            timestamp: "t".to_string(),
            operation: "op".to_string(),
            tool_name: "tn".to_string(),
            user: "u".to_string(),
            source: "s".to_string(),
            target: "tg".to_string(),
            decision: "allowed".to_string(),
            reason: "r".to_string(),
            hash: String::new(),
            prev_hash: "0".repeat(64),
            sign: None,
            hash_version: 2,
            instance_id: inst.map(|s| s.to_string()),
            security_level: None,
        };
        e.hash = AuditChain::compute_event_hash(&e);
        e
    };
    let a = make(Some("inst-1"));
    let b = make(Some("inst-2"));
    assert_ne!(a.hash, b.hash, "instance_id 进 hash 覆盖");

    let mut forged = make(Some("inst-1"));
    forged.instance_id = Some("inst-victim".to_string());
    assert!(
        AuditChain::compute_event_hash(&forged) != forged.hash,
        "身份冒名后重算 hash 不匹配"
    );
    assert!(
        !AuditChain::verify_chain(&[forged]),
        "篡改 instance_id 破坏链验证"
    );

    // v2 与 v1 事件共存同链可验（旧链上叠加新事件是常态形态）。
    let mut v1 = AuditEvent {
        hash_version: 1,
        instance_id: None,
        security_level: None,
        ..make(Some("inst-1"))
    };
    v1.hash = AuditChain::compute_event_hash(&v1);
    let mut v2chained = make(Some("inst-1"));
    v2chained.prev_hash = v1.hash.clone();
    v2chained.hash = AuditChain::compute_event_hash(&v2chained);
    assert!(AuditChain::verify_chain(&[v1, v2chained]));
}

// ---------------------------------------------------------------------------
// #2 审计携带级别（W2，2026-11-20）：hash v3 = v2 字段 + security_level
// 进防篡改覆盖。盖「放行/拒绝发生在什么安全姿态下」。
// ---------------------------------------------------------------------------

#[test]
fn test_security_level_append_stamps_v3_and_verifies() {
    let tmp = tempfile::tempdir().unwrap();
    let chain = AuditChain::new(AuditChainConfig {
        enabled: true,
        storage_path: tmp.path().join("chain.jsonl"),
        verify_on_load: false,
        ..Default::default()
    });
    // 档位 + 身份双注入（生产装配两注都打——v3 优先级高于 v2）。
    chain.set_instance_id(Some("inst-1".to_string()));
    chain.set_security_level(Some("strict".to_string()));
    let e1 = chain
        .append("exec", "exec", "u", "cli", "ls", "allowed", "ok")
        .unwrap();
    assert_eq!(e1.hash_version, 3, "档位注入后新事件走 v3");
    assert_eq!(e1.security_level.as_deref(), Some("strict"));
    assert_eq!(e1.instance_id.as_deref(), Some("inst-1"));
    // 事件延续盖档位 + 全链可验（含盘回路）。
    let e2 = chain
        .append(
            "file_write",
            "filesystem",
            "u",
            "web",
            "x.txt",
            "allowed",
            "r",
        )
        .unwrap();
    assert_eq!(e2.security_level.as_deref(), Some("strict"));
    assert!(AuditChain::verify_chain(&[e1.clone(), e2]));
    let disk = std::fs::read_to_string(tmp.path().join("chain.jsonl")).unwrap();
    let events: Vec<AuditEvent> = disk
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(events.len(), 2);
    assert!(AuditChain::verify_chain(&events), "盘回路 v3 链可验");
}

#[test]
fn test_security_level_none_keeps_v2_bytes() {
    // 未注入档位（默认）= v2 及以下公式字节不变（既有部署零扰动）。
    let tmp = tempfile::tempdir().unwrap();
    let chain = AuditChain::new(AuditChainConfig {
        enabled: true,
        storage_path: tmp.path().join("chain.jsonl"),
        verify_on_load: false,
        ..Default::default()
    });
    chain.set_instance_id(Some("inst-1".to_string()));
    let e1 = chain
        .append("exec", "exec", "u", "cli", "ls", "allowed", "ok")
        .unwrap();
    assert_eq!(e1.hash_version, 2, "无档位注入保持 v2");
    assert!(e1.security_level.is_none());

    // 显式 None 注入（档位清除）同语义。
    chain.set_security_level(None);
    let e2 = chain
        .append("exec", "exec", "u", "cli", "ls", "allowed", "ok2")
        .unwrap();
    assert_eq!(e2.hash_version, 2);
    assert!(AuditChain::verify_chain(&[e1, e2]));
}

#[test]
fn test_security_level_changes_hash_and_tamper_breaks_verify() {
    // v3 公式覆盖面：security_level 进 hash（不同档位 → 不同 hash）；
    // 篡改档位（伪造「放行发生在 strict 姿态下」的取证叙述）→ verify 判负。
    let make = |lvl: Option<&str>| {
        let mut e = AuditEvent {
            id: "e".to_string(),
            timestamp: "t".to_string(),
            operation: "op".to_string(),
            tool_name: "tn".to_string(),
            user: "u".to_string(),
            source: "s".to_string(),
            target: "tg".to_string(),
            decision: "allowed".to_string(),
            reason: "r".to_string(),
            hash: String::new(),
            prev_hash: "0".repeat(64),
            sign: None,
            hash_version: 3,
            instance_id: Some("inst-1".to_string()),
            security_level: lvl.map(|s| s.to_string()),
        };
        e.hash = AuditChain::compute_event_hash(&e);
        e
    };
    let a = make(Some("basic"));
    let b = make(Some("strict"));
    assert_ne!(a.hash, b.hash, "security_level 进 hash 覆盖");

    let mut forged = make(Some("basic"));
    forged.security_level = Some("strict".to_string());
    assert!(
        AuditChain::compute_event_hash(&forged) != forged.hash,
        "档位冒名后重算 hash 不匹配"
    );
    assert!(
        !AuditChain::verify_chain(&[forged]),
        "篡改 security_level 破坏链验证"
    );

    // v3 与 v2 事件共存同链可验（#31 部署上叠加 #2 批事件是常态形态）。
    let mut v2 = AuditEvent {
        hash_version: 2,
        security_level: None,
        ..make(Some("strict"))
    };
    v2.hash = AuditChain::compute_event_hash(&v2);
    let mut v3chained = make(Some("strict"));
    v3chained.prev_hash = v2.hash.clone();
    v3chained.hash = AuditChain::compute_event_hash(&v3chained);
    assert!(AuditChain::verify_chain(&[v2, v3chained]));
}

#[test]
fn test_unknown_hash_version_above_v3_fails_closed() {
    // 超支持上限（v4+）= 覆盖面契约不可判定 → verify fail-closed +
    // compute_event_hash 空串（Dashboard 诊断同语义）。
    let mut e = AuditEvent {
        id: "e".to_string(),
        timestamp: "t".to_string(),
        operation: "op".to_string(),
        tool_name: "tn".to_string(),
        user: "u".to_string(),
        source: "s".to_string(),
        target: "tg".to_string(),
        decision: "allowed".to_string(),
        reason: "r".to_string(),
        hash: String::new(),
        prev_hash: "0".repeat(64),
        sign: None,
        hash_version: 4,
        instance_id: Some("i".to_string()),
        security_level: Some("strict".to_string()),
    };
    // 签发者按 v3 公式预填一个「合法」hash——即便如此版本守卫仍判负。
    e.hash_version = 3;
    e.hash = AuditChain::compute_event_hash(&e);
    e.hash_version = 4;
    assert!(
        !AuditChain::verify_chain(&[e.clone()]),
        "hash_version=4 超支持上限 → fail-closed"
    );
    assert!(
        AuditChain::compute_event_hash(&e).is_empty(),
        "超限版本 compute 返回空串（诊断面恒 mismatch）"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261224-001：审计链读面枚举/段读失败诚实化回归锁
// ---------------------------------------------------------------------------

/// 条目流注入核：_seg 族过滤 + 排序正常路径 + 中途故障 = 整体 Err
/// （不得返回截断清单——丢尾段 = 前缀链 verify 恒绿）。
#[test]
fn segment_files_in_mid_enumeration_fault_is_err_not_truncation() {
    let dir = tempfile::tempdir().unwrap();
    let stem = "audit";
    std::fs::write(dir.path().join("audit_seg0001.jsonl"), "x").unwrap();
    std::fs::write(dir.path().join("audit_seg0002.jsonl"), "x").unwrap();
    std::fs::write(dir.path().join("unrelated.txt"), "x").unwrap();

    // 正常路径：只收 _seg 族、字典序排序。
    let entries = std::fs::read_dir(dir.path()).unwrap();
    let segs = segment_files_in(entries, stem).unwrap();
    assert_eq!(segs.len(), 2, "非段名不收");
    assert!(
        segs[0]
            .file_name()
            .unwrap()
            .to_string_lossy()
            .contains("seg0001"),
        "字典序排序"
    );

    // 中途故障：条目流注入 Err → 整体 Err。
    let real = std::fs::read_dir(dir.path()).unwrap();
    let injected = real
        .take(1)
        .chain(std::iter::once(Err(std::io::Error::other(
            "injected fault",
        ))));
    let err = segment_files_in(injected, stem).unwrap_err();
    assert!(err.to_string().contains("枚举中断"), "{err}");
}

/// 段文件读取失败（两平台确定性注入：当前段替换为同名目录——Windows
/// ERROR_ACCESS_DENIED / Unix EISDIR）跨全部读面 fail-closed：回载拒绝
/// 短链、导出拒绝残链、get_event/verify_range 拒绝（不混同 None/true）、
/// 追加拒绝（对齐面诚实诊断而非「整链被清」误诊）。
#[test]
fn unreadable_segment_refused_by_all_read_faces() {
    let dir = tempfile::tempdir().unwrap();
    let storage = dir.path().join("audit.jsonl");
    let config = AuditChainConfig {
        storage_path: storage.clone(),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    chain
        .append("file_read", "read_file", "u", "cli", "/t0", "allowed", "")
        .unwrap();
    chain
        .append("file_write", "write_file", "u", "cli", "/t1", "allowed", "")
        .unwrap();

    // 当前段（主文件）替换成同名目录 = 段读取失败确定性注入。
    std::fs::remove_file(&storage).unwrap();
    std::fs::create_dir(&storage).unwrap();

    // 回载拒绝（不静默短链）。
    let cfg2 = AuditChainConfig {
        storage_path: storage.clone(),
        ..Default::default()
    };
    let chain2 = AuditChain::new(cfg2);
    assert!(
        chain2.load_segments().is_err(),
        "段读失败必须 Err，不得按空段静默短链"
    );

    // 导出拒绝（残链自证绿 = 假完整导出）。
    let out = dir.path().join("export.json");
    assert!(chain.export_chain(&out).is_err(), "残链导出必须放弃");

    // get_event / verify_range 拒绝（不混同 None/true）。
    assert!(chain.get_event(0).is_err());
    assert!(chain.verify_range(0, 1).is_err());

    // 追加拒绝：对齐面扫描段读失败 = Err（诚实诊断），不得误采陈旧链尾
    // 续链、也不得误诊成「整链被清」篡改嫌疑。
    let err = chain
        .append("process_exec", "exec", "u", "cli", "/t2", "allowed", "")
        .unwrap_err();
    assert!(
        err.contains("段读取失败") || err.contains("段枚举失败"),
        "诚实诊断（非篡改误诊）: {err}"
    );
}

/// 缺头闸：段文件在场但主链段缺失（首事件 prev 非创世零值的残集）——
/// verify 对缺头链恒绿（首事件免 prev 检查），导出与导入都必须显式拒绝。
#[test]
fn headless_event_set_refused_by_export_and_load_chain() {
    let dir = tempfile::tempdir().unwrap();
    let storage = dir.path().join("audit.jsonl");
    let config = AuditChainConfig {
        storage_path: storage.clone(),
        ..Default::default()
    };
    let chain = AuditChain::new(config);
    chain
        .append("file_read", "read_file", "u", "cli", "/t0", "allowed", "")
        .unwrap();
    chain
        .append("file_write", "write_file", "u", "cli", "/t1", "allowed", "")
        .unwrap();

    // 构造缺头残集：主链删除，只留第二个事件（prev = 第一事件 hash ≠ 零）
    // 组成的段文件。
    let main_content = std::fs::read_to_string(&storage).unwrap();
    let second_line = main_content.lines().nth(1).expect("第二事件行");
    std::fs::remove_file(&storage).unwrap();
    std::fs::write(dir.path().join("audit_seg0001.jsonl"), second_line).unwrap();

    // 导出拒绝（缺头残集自证绿 = 假完整导出）。
    let out = dir.path().join("export.json");
    let err = chain.export_chain(&out).unwrap_err();
    assert!(err.contains("缺头"), "{err}");
    assert!(!out.exists(), "拒绝导出不得落盘残链");

    // 导入拒绝（verify 对缺头链恒绿，必须在链校验前显式拒绝）。
    // 用真实事件行组装单事件缺头 JSON。
    let import_path = dir.path().join("headless.json");
    let ev: AuditEvent = serde_json::from_str(second_line).unwrap();
    std::fs::write(
        &import_path,
        serde_json::to_string_pretty(&vec![ev]).unwrap(),
    )
    .unwrap();
    let cfg2 = AuditChainConfig {
        storage_path: dir.path().join("import_target.jsonl"),
        ..Default::default()
    };
    let chain2 = AuditChain::new(cfg2);
    let err = chain2.load_chain(&import_path).unwrap_err();
    assert!(err.contains("缺头"), "{err}");
}

// ---------------------------------------------------------------------------
// BUG-20261225-006：诊断哈希截断字符安全（可篡改面字段字节切片 panic）
// ---------------------------------------------------------------------------

/// 链文件/锚文件是可篡改面（审计链威胁模型），哈希字段无格式校验——
/// 诊断截断按字节 `[..n]` 在多字节 UTF-8 中段 panic（诚实拒绝路径自身
/// 崩溃，iotsmall panic=abort 即进程死）。载荷 `"链é"`×4（5 字节/周期，
/// 字节 12/16 均落字符中段）注入三臂：导出缺头闸（prev_hash@12）/
/// 锚对账不一致臂（head_hash+disk_head@16）/ 锚对账空链臂
/// （head_hash@16）。修复前三臂全 panic，修复后诚实 Err / 正常返回。
#[test]
fn diagnostic_hash_truncation_is_char_safe_on_tampered_multibyte_fields() {
    let tampered = "链é".repeat(4); // 20 字节；字节 12 与 16 均在字符中段

    // ① 导出缺头闸：首事件 prev_hash 多字节 → Err（含「缺头」）非 panic。
    {
        let dir = tempfile::tempdir().unwrap();
        let storage = dir.path().join("audit.jsonl");
        let chain = AuditChain::new(AuditChainConfig {
            storage_path: storage.clone(),
            ..Default::default()
        });
        chain
            .append("file_read", "read_file", "u", "cli", "/t0", "allowed", "")
            .unwrap();
        chain
            .append("file_write", "write_file", "u", "cli", "/t1", "allowed", "")
            .unwrap();
        // 构造缺头残集：只留第二事件行（prev ≠ 创世零值），篡改 prev_hash
        // 为多字节。verify 对缺头链恒绿——缺头闸是唯一防线，闸的错误信息
        // 构造不得 panic。
        let main_content = std::fs::read_to_string(&storage).unwrap();
        let mut ev: AuditEvent =
            serde_json::from_str(main_content.lines().nth(1).unwrap()).unwrap();
        ev.prev_hash = tampered.clone();
        std::fs::remove_file(&storage).unwrap();
        std::fs::write(
            dir.path().join("audit_seg0001.jsonl"),
            serde_json::to_string(&ev).unwrap(),
        )
        .unwrap();
        let out = dir.path().join("export.json");
        let err = chain.export_chain(&out).unwrap_err();
        assert!(err.contains("缺头"), "{err}");
        assert!(!out.exists(), "拒绝导出不得落盘残链");
    }

    // ② 锚对账不一致臂：锚 head_hash 多字节 ≠ 盘上链尾 → 走 warn 臂
    //    不 panic，回载照常返回。
    {
        let dir = tempfile::tempdir().unwrap();
        let storage = dir.path().join("audit.jsonl");
        let chain = AuditChain::new(AuditChainConfig {
            storage_path: storage.clone(),
            ..Default::default()
        });
        chain
            .append("file_read", "read_file", "u", "cli", "/t0", "allowed", "")
            .unwrap();
        let anchor_path = dir.path().join("anchor.json");
        std::fs::write(
            &anchor_path,
            format!(
                "{}\n",
                serde_json::json!({
                    "head_hash": tampered,
                    "total_events": 1,
                    "segment_count": 1,
                    "updated_at": "2026-12-25T00:00:00+08:00"
                })
            ),
        )
        .unwrap();
        chain.set_anchor_path(Some(anchor_path));
        let restored = chain.load_segments().unwrap();
        assert_eq!(restored, 1, "对账不一致臂只告警不阻断回载");
    }

    // ③ 锚对账空链臂：链目录空 + 锚有账（head_hash 多字节）→ error 臂
    //    不 panic，回载返回 0。
    {
        let dir = tempfile::tempdir().unwrap();
        let chain = AuditChain::new(AuditChainConfig {
            storage_path: dir.path().join("audit.jsonl"),
            ..Default::default()
        });
        let anchor_path = dir.path().join("anchor.json");
        std::fs::write(
            &anchor_path,
            format!(
                "{}\n",
                serde_json::json!({
                    "head_hash": tampered,
                    "total_events": 5,
                    "segment_count": 1,
                    "updated_at": "2026-12-25T00:00:00+08:00"
                })
            ),
        )
        .unwrap();
        chain.set_anchor_path(Some(anchor_path));
        let restored = chain.load_segments().unwrap();
        assert_eq!(restored, 0, "空链回载零事件");
    }
}

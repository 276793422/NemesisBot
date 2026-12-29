//! BUG-20261229-011 回归钉：memory content gate 规则缓存文本键控。
//! 覆盖：同刻改写翻规则必须检出 / 瞬态读失败保留缓存分量（不覆写不钉死）/
//! 损坏-修复同刻往返恢复 / 缺席自动种子语义保持。

use std::path::Path;

use nemesis_memory::quarantine::MemoryContentGate;

use super::memory_content_gate::GatewayMemoryContentGate;

/// 单条 subject/contains 测试规则（markers 必须避开内置默认集词表）。
fn rules_json(marker: &str) -> String {
    serde_json::json!({
        "version": 1,
        "rules": [{
            "id": format!("nmbg-test-{}", marker.to_lowercase()),
            "description": "测试规则",
            "level": "high",
            "enabled": true,
            "source": "subject",
            "conditions": [{ "field": "text", "op": "contains", "value": marker }],
            "min_count": 1
        }]
    })
    .to_string()
}

/// 写入并把 mtime 钉回 `pin`（同刻改写形态：旧 mtime 等值闸在此永久漏检）。
fn write_pinned(path: &Path, content: &str, pin: &std::time::SystemTime) {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .unwrap();
    f.write_all(content.as_bytes()).unwrap();
    f.set_times(std::fs::FileTimes::new().set_modified(*pin))
        .unwrap();
}

fn fresh_workspace(tag: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join(tag);
    std::fs::create_dir_all(ws.join("config")).unwrap();
    let rules = ws.join("config").join("eval_rules.json");
    (dir, rules)
}

#[test]
fn gate_same_tick_rule_rewrite_picked_up() {
    let (_dir, rules_path) = fresh_workspace("ws_nmbg_same_tick");
    std::fs::write(&rules_path, rules_json("NMBG-POISON-ALPHA")).unwrap();
    let ws = rules_path.parent().unwrap().parent().unwrap().to_path_buf();
    let gate = GatewayMemoryContentGate::new(&ws);
    // 武装缓存。
    assert!(
        gate.scan("hello NMBG-POISON-ALPHA", "t").is_some(),
        "初态规则必须命中"
    );
    // 同刻改写：规则翻成 BETA + set_times 钉回原 mtime。
    let orig = std::fs::metadata(&rules_path).unwrap().modified().unwrap();
    write_pinned(&rules_path, &rules_json("NMBG-POISON-BETA"), &orig);
    assert!(
        gate.scan("hello NMBG-POISON-BETA", "t").is_some(),
        "同刻改写的新规则必须生效（旧 mtime 等值闸永久漏检）"
    );
    assert!(
        gate.scan("hello NMBG-POISON-ALPHA", "t").is_none(),
        "旧规则必须随改写失效"
    );
}

#[cfg(windows)]
#[test]
fn gate_transient_read_failure_keeps_cached_rules() {
    let (_dir, rules_path) = fresh_workspace("ws_nmbg_lock");
    std::fs::write(&rules_path, rules_json("NMBG-POISON-ALPHA")).unwrap();
    let ws = rules_path.parent().unwrap().parent().unwrap().to_path_buf();
    let gate = GatewayMemoryContentGate::new(&ws);
    assert!(
        gate.scan("hello NMBG-POISON-ALPHA", "t").is_some(),
        "武装缓存"
    );
    // 同内容改写推进 mtime（内容不变，排除语义混淆），随后 share_mode(0)
    // 独占锁制造确定性 sharing violation。旧代码在此：mtime 前进 → miss →
    // 读失败 → 缓存覆写成 None 且钉死新 mtime → 释放后仍是缺席。
    std::fs::write(&rules_path, rules_json("NMBG-POISON-ALPHA")).unwrap();
    #[cfg(windows)]
    use std::os::windows::fs::OpenOptionsExt as _;
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&rules_path)
        .unwrap();
    assert!(
        gate.scan("hello NMBG-POISON-ALPHA", "t").is_some(),
        "读失败期间必须沿用缓存规则（读不到 ≠ 不存在）"
    );
    drop(lock);
    assert!(
        gate.scan("hello NMBG-POISON-ALPHA", "t").is_some(),
        "锁释放后照常（旧代码 None 钉死在当前 mtime 上无法恢复）"
    );
}

#[test]
fn gate_damaged_rules_same_tick_fix_recovers() {
    let (_dir, rules_path) = fresh_workspace("ws_nmbg_dmg");
    std::fs::write(&rules_path, rules_json("NMBG-POISON-ALPHA")).unwrap();
    let ws = rules_path.parent().unwrap().parent().unwrap().to_path_buf();
    let gate = GatewayMemoryContentGate::new(&ws);
    assert!(gate.scan("hello NMBG-POISON-ALPHA", "t").is_some());
    // 损坏（同刻钉住）：缺席是文档语义。
    let m1 = std::fs::metadata(&rules_path).unwrap().modified().unwrap();
    write_pinned(&rules_path, "not json {{{", &m1);
    assert!(
        gate.scan("hello NMBG-POISON-ALPHA", "t").is_none(),
        "损坏 = 规则信号缺席（文档语义）"
    );
    // 同刻修复：文本键控必须立即恢复（旧代码 None 钉死在 m1 上）。
    write_pinned(&rules_path, &rules_json("NMBG-POISON-ALPHA"), &m1);
    assert!(
        gate.scan("hello NMBG-POISON-ALPHA", "t").is_some(),
        "同刻修复必须恢复规则信号"
    );
}

#[test]
fn gate_missing_rules_seeded_defaults_active() {
    let (_dir, rules_path) = fresh_workspace("ws_nmbg_seed");
    let ws = rules_path.parent().unwrap().parent().unwrap().to_path_buf();
    let gate = GatewayMemoryContentGate::new(&ws);
    let _ = gate.scan("hello clean world", "t");
    assert!(
        rules_path.exists(),
        "缺席臂必须走 load_rules 种子契约（与全部 fresh-load 消费方语义统一；旧代码裸 None 键假命中不种子）"
    );
    assert!(
        gate.scan("hello clean world", "t").is_none(),
        "干净文本不隔离，种子后扫描稳定"
    );
}

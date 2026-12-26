//! #59 静态加密 × audit_chain 效果面回归（独立测试二进制 = 进程隔离）。
//!
//! ⚠ compliance-gated（#59 是合规增强包射程）：断言加密信封行为，裁剪态
//!（storage_enc no-op shim 恒明文）下这些断言必然失败——文件级守卫使本
//! 目标在裁剪态空编译（0 用例），默认关 opt-in（2026-12-06 晚拍板）下
//! 仅带 feature 时进测试面。
#![cfg(feature = "compliance")]
//!
//! WHY 独立二进制：storage_enc 的组件闸/provider 槽是进程级全局；lib
//! 测试二进制里 cov_tests 等兄弟测试直接断言链文件原始字节为明文（「签
//! 名必须落盘」）——加密窗口与它们并行交错必假红。AuditChain 的
//! storage_path 走显式 tempdir（不依赖全局 path manager），进程隔离 +
//! 目录隔离双保险；本二进制内用 family lock 串行（共享进程级加密态）。

use nemesis_security::integrity::{AuditChain, AuditChainConfig};
use nemesis_utils::storage_enc::{ENVELOPE_PREFIX, TestStateGuard, configure, set_dek_provider};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// 固定测试 DEK（32B）。
const KEY: &[u8] = &[0x5Au8; 32];

/// 本二进制全测试串行（进程级加密态共享）。
static FAMILY_LOCK: Mutex<()> = Mutex::new(());

/// 加密态装配（先拿串行锁再装态——顺序是正确性，同 chat_log 侧纪律）。
/// 返回锁守护 + 状态守护；调用方随后自建 AuditChain（tempdir storage_path）。
fn family_enc() -> (std::sync::MutexGuard<'static, ()>, TestStateGuard) {
    let lock = FAMILY_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let enc = TestStateGuard::install_for_tests();
    configure(true, vec!["audit_chain".to_string()]);
    set_dek_provider(Some(Arc::new(|_: &str| Some(KEY.to_vec()))));
    (lock, enc)
}

fn new_chain(dir: &Path) -> AuditChain {
    AuditChain::new(AuditChainConfig {
        storage_path: dir.join("chain.jsonl"),
        ..Default::default()
    })
}

/// 信封行形态断言（四键 + kid=audit_chain），返回 nonce 供去重断言。
fn assert_envelope_line(line: &str) -> String {
    assert!(
        line.starts_with(ENVELOPE_PREFIX),
        "链文件行必须是信封形态: {line}"
    );
    let v: serde_json::Value = serde_json::from_str(line).expect("信封行必须是合法 JSON");
    assert_eq!(v["enc"], "a256gcm");
    assert_eq!(v["kid"], "audit_chain");
    let nonce = v["nonce"].as_str().expect("nonce 键").to_string();
    assert!(v["ct"].as_str().is_some());
    nonce
}

fn append_three(chain: &AuditChain, tag: &str) {
    chain
        .append(
            "exec",
            "shell",
            "tester",
            "chat",
            &format!("目标A-{tag}"),
            "allow",
            &format!("原因甲-{tag}"),
        )
        .expect("append 1");
    chain
        .append(
            "file_write",
            "write_file",
            "tester",
            "chat",
            &format!("目标B-{tag}"),
            "deny",
            &format!("原因乙-{tag}"),
        )
        .expect("append 2");
    chain
        .append_with_sign(
            "download",
            "web_fetch",
            "tester",
            "chat",
            &format!("目标C-{tag}"),
            "allow",
            &format!("原因丙-{tag}"),
            Some("sig===".into()),
        )
        .expect("append 3");
}

/// 效果面①：加密 append → 盘上字节无明文 + 信封四键（nonce 逐行唯一）
/// + load_segments/get_event/verify_range 全绿（解密读面）。
#[test]
fn encrypted_chain_disk_envelope_verify_roundtrip() {
    let (_g, _enc) = family_enc();
    let dir = tempfile::tempdir().expect("tempdir");
    let chain = new_chain(dir.path());
    append_three(&chain, "rt");

    let raw = std::fs::read_to_string(dir.path().join("chain.jsonl")).expect("链文件");
    assert!(!raw.contains("目标A-rt"), "盘上不得含明文 target: {raw}");
    assert!(!raw.contains("原因丙-rt"), "盘上不得含明文 reason: {raw}");
    assert!(!raw.contains("sig==="), "盘上不得含明文 sign: {raw}");
    let lines: Vec<&str> = raw.lines().collect();
    assert_eq!(lines.len(), 3);
    let mut nonces = std::collections::HashSet::new();
    for l in &lines {
        nonces.insert(assert_envelope_line(l));
    }
    assert_eq!(nonces.len(), 3, "每行 nonce 必须唯一（逐行独立加密）");

    // 解密读面：回载计数 + 逐事件字段 + 链验证。
    // BUG-20261224-004：get_event = Result<Option<_>>（BUG-20261224-001 起段
    // 枚举/读失败 = Err，不混同 None）——read 失败必须炸红，不得静默跳过。
    // 本二进制整文件 compliance 门控：默认面 check/clippy/nextest 全都编不到，
    // 签名变更的调用方横扫必须带 `--features compliance` 面（003 漏网实证）。
    assert_eq!(chain.load_segments().expect("load_segments"), 3);
    let ev0 = chain.get_event(0).expect("read").expect("event 0");
    assert_eq!(ev0.target, "目标A-rt");
    assert_eq!(ev0.decision, "allow");
    let ev1 = chain.get_event(1).expect("read").expect("event 1");
    assert_eq!(ev1.decision, "deny");
    assert_eq!(ev1.reason, "原因乙-rt");
    let ev2 = chain.get_event(2).expect("read").expect("event 2");
    assert_eq!(ev2.target, "目标C-rt");
    assert_eq!(
        ev2.sign.as_deref(),
        Some("sig==="),
        "签名字段随事件解密回载"
    );
    assert!(
        chain.verify_range(0, 2).expect("verify_range"),
        "加密链 verify 必须全绿（hash 公式零改动：先解密再验）"
    );
}

/// 效果面②：存量明文行与新信封行同文件平滑共存，混合链 verify 不断。
#[test]
fn plaintext_legacy_lines_coexist_in_chain() {
    let (_g, _enc) = family_enc();
    let dir = tempfile::tempdir().expect("tempdir");
    let chain = new_chain(dir.path());

    // 前半段：显式关窗（family_enc 装的是开态，这里先关）→ 两行明文落盘。
    configure(false, vec![]);
    chain
        .append(
            "exec",
            "shell",
            "tester",
            "chat",
            "旧目标1",
            "allow",
            "旧原因1",
        )
        .expect("legacy 1");
    chain
        .append(
            "exec",
            "shell",
            "tester",
            "chat",
            "旧目标2",
            "allow",
            "旧原因2",
        )
        .expect("legacy 2");
    let path = dir.path().join("chain.jsonl");
    let raw = std::fs::read_to_string(&path).expect("链文件");
    assert_eq!(raw.lines().count(), 2);
    assert!(raw.contains("旧目标1"), "加密关窗期必须明文落盘");
    assert!(!raw.contains(ENVELOPE_PREFIX));

    // 后半段：开闸 → 同链继续 append 两行信封（链尾连续：新事件 prev =
    // 旧明文事件 hash）。
    configure(true, vec!["audit_chain".to_string()]);
    set_dek_provider(Some(Arc::new(|_: &str| Some(KEY.to_vec()))));
    chain
        .append(
            "exec",
            "shell",
            "tester",
            "chat",
            "新目标3",
            "deny",
            "新原因3",
        )
        .expect("enc 3");
    chain
        .append(
            "exec",
            "shell",
            "tester",
            "chat",
            "新目标4",
            "allow",
            "新原因4",
        )
        .expect("enc 4");

    let raw = std::fs::read_to_string(&path).expect("链文件");
    let lines: Vec<&str> = raw.lines().collect();
    assert_eq!(lines.len(), 4);
    assert!(!lines[0].starts_with(ENVELOPE_PREFIX), "前两行保持明文");
    assert!(!lines[1].starts_with(ENVELOPE_PREFIX));
    assert!(lines[2].starts_with(ENVELOPE_PREFIX), "后两行走信封");
    assert!(lines[3].starts_with(ENVELOPE_PREFIX));

    // 新链实例回载混合文件：计数 4 + 逐事件解密 + 全范围 verify 绿
    //（链连续性跨明文/信封边界成立——hash 只算事件内容，与信封无关）。
    let chain2 = new_chain(dir.path());
    assert_eq!(chain2.load_segments().expect("load_segments"), 4);
    assert_eq!(
        chain2.get_event(1).expect("read").expect("e1").target,
        "旧目标2"
    );
    assert_eq!(
        chain2.get_event(2).expect("read").expect("e2").target,
        "新目标3"
    );
    assert!(chain2.verify_range(0, 3).expect("verify_range"));
}

/// 效果面③：DEK 取不到 → 明文降级 append（加密是增强不是依赖）。
#[test]
fn dek_missing_degrades_to_plaintext_append() {
    let (_g, _enc) = family_enc();
    set_dek_provider(None); // 覆写为无 DEK 态
    let dir = tempfile::tempdir().expect("tempdir");
    let chain = new_chain(dir.path());

    chain
        .append(
            "exec",
            "shell",
            "tester",
            "chat",
            "降级目标",
            "allow",
            "降级原因",
        )
        .expect("降级 append 必须成功");

    let raw = std::fs::read_to_string(dir.path().join("chain.jsonl")).expect("链文件");
    assert!(raw.contains("降级目标"), "DEK 缺席必须明文落盘: {raw}");
    assert!(!raw.contains(ENVELOPE_PREFIX));
    assert_eq!(
        chain.get_event(0).expect("read").expect("e0").target,
        "降级目标"
    );
}

/// 效果面④：export_chain 导出明文 JSON（外部可验证形态）；
/// load_chain 回写进链存储重新走信封。
#[test]
fn export_plaintext_load_chain_reencrypts() {
    let (_g, _enc) = family_enc();
    let dir = tempfile::tempdir().expect("tempdir");
    let chain = new_chain(dir.path());
    append_three(&chain, "ex");

    // 导出 = 明文 JSON 数组（导出即脱密是导出语义的一部分）。
    let export_path = dir.path().join("export.json");
    chain.export_chain(&export_path).expect("export");
    let exported = std::fs::read_to_string(&export_path).expect("导出文件");
    assert!(
        exported.contains("目标A-ex"),
        "导出物必须含明文（可外部验证形态）"
    );
    assert!(!exported.contains(ENVELOPE_PREFIX), "导出物不得含信封行");

    // 新链 load_chain 回写 → 盘上重新信封化 + verify 绿。
    let dir2 = tempfile::tempdir().expect("tempdir2");
    let chain2 = new_chain(dir2.path());
    assert_eq!(chain2.load_chain(&export_path).expect("load_chain"), 3);
    let raw = std::fs::read_to_string(dir2.path().join("chain.jsonl")).expect("回写链文件");
    let lines: Vec<&str> = raw.lines().collect();
    assert_eq!(lines.len(), 3);
    for l in &lines {
        assert_envelope_line(l);
    }
    assert!(!raw.contains("目标A-ex"));
    assert_eq!(chain2.load_segments().expect("load_segments"), 3);
    assert_eq!(
        chain2.get_event(2).expect("read").expect("e2").reason,
        "原因丙-ex"
    );
    assert!(chain2.verify_range(0, 2).expect("verify_range"));
}

/// 效果面⑤：盘上密文被篡改 = AEAD 认证失败 → 该行诚实跳过（计数下降
/// 可见，不假绿）——链自校验语义与加密降级纪律的交汇点。
#[test]
fn tampered_envelope_line_is_honestly_skipped() {
    let (_g, _enc) = family_enc();
    let dir = tempfile::tempdir().expect("tempdir");
    let chain = new_chain(dir.path());
    append_three(&chain, "tp");

    // 篡改第 2 行密文（b64 首字符改写 → 解码字节必变或解码失败 → AEAD
    // 认证失败同路）。
    let path = dir.path().join("chain.jsonl");
    let raw = std::fs::read_to_string(&path).expect("链文件");
    let mut lines: Vec<String> = raw.lines().map(str::to_string).collect();
    {
        let mut v: serde_json::Value = serde_json::from_str(&lines[1]).expect("信封行 JSON");
        let ct = v["ct"].as_str().expect("ct 键").to_string();
        let first = ct.chars().next().expect("ct 非空");
        let flipped = if first == 'A' { 'B' } else { 'A' };
        v["ct"] = serde_json::Value::String(format!("{flipped}{}", &ct[first.len_utf8()..]));
        lines[1] = serde_json::to_string(&v).expect("re-serialize");
    }
    std::fs::write(&path, lines.join("\n") + "\n").expect("写回");

    // 新链实例回载：篡改行解密失败 → 解析失败 → 跳行 → 计数 2（诚实
    // 下降，不是 3 假绿）；get_event 按可解析序数取 → 跳行后序数重映射
    // （ordinal 1 = 原 ordinal 2 的事件）；untampered 行照常可读。
    let chain2 = new_chain(dir.path());
    assert_eq!(
        chain2.load_segments().expect("load_segments"),
        2,
        "被篡改信封行必须诚实跳过（计数下降），不得静默当有效事件"
    );
    assert_eq!(
        chain2
            .get_event(1)
            .expect("read")
            .expect("序数重映射后可达")
            .target,
        "目标C-tp",
        "跳行后 get_event(1) = 原 ordinal 2（位置语义），被篡改事件本身不可达"
    );
    assert_eq!(
        chain2.get_event(0).expect("read").expect("e0").target,
        "目标A-tp"
    );
}

/// 效果面⑥（BUG-20261227-051 回归锁）：加密链的链尾快读必须解密可达
/// ——跨进程对齐快路径（align_memory_with_disk_locked → read_last_event_hash）
/// 若漏解密，信封行按 AuditEvent 解析恒败 → None → 快路径恒 miss，每次
/// append 都退化全量扫描慢路径（审计热路径 O(链) IO，行为等价但代价失控，
/// 黑盒不可分辨——白盒探针直读锁住解密语义）。变异敏感：去掉
/// read_last_event_hash 内的 decrypt_line，本测试 RED。
#[test]
fn encrypted_chain_tail_hash_fast_path_readable() {
    let (_g, _enc) = family_enc();
    let dir = tempfile::tempdir().expect("tempdir");
    let chain = new_chain(dir.path());
    append_three(&chain, "fp");

    let path = dir.path().join("chain.jsonl");
    let tail = nemesis_security::integrity::probe_chain_tail_hash(&path);
    assert_eq!(
        tail.as_deref(),
        Some(chain.current_hash().as_str()),
        "加密链尾快读必须解密可达（对齐快路径存活前提；None = 快路径对加密档已死）"
    );

    // 混合档变体：前两行明文（关窗期）+ 尾行信封——快读按尾行解密语义
    // 依旧可达（明文行 passthrough，与效果面②的混合读面互补）。
    configure(false, vec![]);
    chain
        .append(
            "exec",
            "shell",
            "tester",
            "chat",
            "旧目标D-fp",
            "allow",
            "旧原因丁-fp",
        )
        .expect("legacy append");
    let raw = std::fs::read_to_string(&path).expect("链文件");
    assert!(
        !raw.lines()
            .last()
            .expect("非空")
            .starts_with(ENVELOPE_PREFIX)
    );
    let tail_mixed = nemesis_security::integrity::probe_chain_tail_hash(&path);
    assert_eq!(
        tail_mixed.as_deref(),
        Some(chain.current_hash().as_str()),
        "混合链（明文尾）快读可达"
    );

    // 重开闸继续 append：下一笔对齐快路径在此形态（内存尾 == 盘尾）命中，
    // 修复前快读恒 None 必落全量扫描——append 成功 + 快读跟进锁住闭环。
    configure(true, vec!["audit_chain".to_string()]);
    set_dek_provider(Some(Arc::new(|_: &str| Some(KEY.to_vec()))));
    chain
        .append(
            "exec",
            "shell",
            "tester",
            "chat",
            "新目标E-fp",
            "deny",
            "新原因戊-fp",
        )
        .expect("re-encrypt append");
    let tail_final = nemesis_security::integrity::probe_chain_tail_hash(&path);
    assert_eq!(
        tail_final.as_deref(),
        Some(chain.current_hash().as_str()),
        "重开窗后链尾（信封）快读可达"
    );
}

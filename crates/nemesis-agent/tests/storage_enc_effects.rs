//! #59 静态加密 × chat_log 效果面回归（独立测试二进制 = 进程隔离）。
//!
//! ⚠ compliance-gated（#59 是合规增强包射程）：断言加密信封行为，裁剪态
//!（storage_enc no-op shim 恒明文）下这些断言必然失败——文件级守卫使本
//! 目标在裁剪态空编译（0 用例），默认关 opt-in（2026-12-06 晚拍板）下
//! 仅带 feature 时进测试面。
#![cfg(feature = "compliance")]
//!
//! WHY 独立二进制：storage_enc 的组件闸/provider 槽是进程级全局；lib
//! 测试二进制里有大量兄弟测试直接断言盘上原始字节为明文（c4/r100/t6
//! 族 read_to_string(log_path)）——加密窗口与它们并行交错必假红。本
//! 二进制只跑加密效果面（family lock 串行），并复刻 history_search_fts
//! 的 NEMESISBOT_HOME 隔离模式：进程首个 path 解析前钉进一次性 tempdir
//! ——零跨进程互染、零跨跑残骸。

use nemesis_agent::chat_log::{
    append_chat_log, create_chat_log_exclusive, delete_chat_log, first_user_message, read_chat_log,
    truncate_chat_log_rows,
};
use nemesis_utils::storage_enc::{
    ENVELOPE_PREFIX, TestStateGuard, configure, dek_for_tests, set_dek_provider,
};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, OnceLock};

/// 全 family 串行（全局加密状态 + 每进程 home 共享）。
static FAMILY_LOCK: Mutex<()> = Mutex::new(());
static FAMILY_HOME: OnceLock<PathBuf> = OnceLock::new();

/// 固定测试 DEK（32B）；provider 闭包对其组件恒返回。
const KEY: &[u8] = &[0x42u8; 32];

/// family 入口：先拿串行锁，再装配隔离 home，最后开启加密态。
/// 两守护按此顺序持有——锁全程罩住加密态，测试体内状态独占。
/// （顺序是正确性：先 enc 后锁会让「锁内测试 drop 复位全局态」砸掉
/// 锁外等待者的加密窗口。）
fn family() -> (MutexGuard<'static, ()>, TestStateGuard) {
    let lock = FAMILY_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    FAMILY_HOME.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!(
            "nb_storage_enc_home_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY：FAMILY_LOCK 由本函数持有——本二进制其余测试线程全部
        // 阻塞在外，env 单次写入无竞窗（fts 先例同款纪律）。
        unsafe { std::env::set_var("NEMESISBOT_HOME", &dir) };
        // 烘焙单例（本进程首次解析）——全部 chat_log 落盘在 tempdir 下。
        let _ = nemesis_path::default_path_manager();
        dir
    });
    let enc = enc_on();
    (lock, enc)
}

/// 开启 chat_log 加密（固定 DEK provider）。调用方必须已持 family 锁。
fn enc_on() -> TestStateGuard {
    let g = TestStateGuard::install_for_tests();
    configure(true, vec!["chat_log".to_string()]);
    set_dek_provider(Some(std::sync::Arc::new(|_: &str| Some(KEY.to_vec()))));
    g
}

fn fresh_session(prefix: &str) -> String {
    format!(
        "test:strenc:{prefix}:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

/// 全局平面位公式（存量形态；coexist 测试手写平面文件模拟存量用）。
fn flat_log(key: &str) -> PathBuf {
    let safe = nemesis_utils::sanitize::sanitize_path_segment(key);
    nemesis_path::default_path_manager()
        .sessions_log_dir()
        .join(format!("{safe}.jsonl"))
}

/// 盘上 jsonl 绝对路径——镜像生产路由（v3 记录面分派：assigned kind 新键
/// 首写定形进树内 `agents/{t}/{id}/home/chat_log.jsonl` 固定名；存量
/// flat / 不分配档在 `sessions_log_dir/<sanitize>.jsonl`）。lenient 双读
/// 语义同 `chat_log_exists`：树内在场优先，缺席回落平面位。
fn actual_log(key: &str) -> PathBuf {
    let flat = flat_log(key);
    match nemesis_agent::chat_log::resolve_session_record_root(key) {
        nemesis_agent::chat_log::RecordRoot::SessionHome(home) => {
            let tree = home.join(nemesis_path::TYPED_HOME_CHAT_LOG);
            if tree.exists() { tree } else { flat }
        }
        nemesis_agent::chat_log::RecordRoot::GlobalFlat => flat,
    }
}

fn read_raw(key: &str) -> String {
    std::fs::read_to_string(actual_log(key)).expect("jsonl 应存在")
}

/// 信封行形态断言（写入契约：enc/kid/nonce/ct 四键）。
fn assert_envelope_line(line: &str, kid: &str) {
    assert!(
        line.starts_with(ENVELOPE_PREFIX),
        "盘上行必须是信封形态: {line}"
    );
    let v: serde_json::Value = serde_json::from_str(line).expect("信封行必须是合法 JSON");
    assert_eq!(v["enc"], "a256gcm");
    assert_eq!(v["kid"], kid);
    assert!(v["nonce"].as_str().is_some());
    assert!(v["ct"].as_str().is_some());
}

/// 效果面①：加密写入 → 盘上字节无明文 + 信封形态四键 + read 解密回读。
#[test]
fn encrypted_append_disk_envelope_read_roundtrip() {
    let (_g, _enc) = family();
    let k = fresh_session("roundtrip");
    let marker = "机密内容-MARKER-7f3a";

    append_chat_log(&k, "user", marker);

    let raw = read_raw(&k);
    assert!(!raw.contains(marker), "盘上字节不得含明文内容: {raw}");
    for line in raw.lines() {
        assert_envelope_line(line, "chat_log");
    }

    let (rows, total, _, _) = read_chat_log(&k, 10, None);
    assert_eq!(total, 1);
    assert_eq!(rows[0]["content"].as_str(), Some(marker));
    assert_eq!(rows[0]["role"].as_str(), Some("user"));
    delete_chat_log(&k);
}

/// 效果面②：旧明文行与新信封行平滑共存（无回填命令，读侧双形态）。
#[test]
fn plaintext_legacy_lines_coexist_with_envelope() {
    let (_g, _enc) = family();
    let k = fresh_session("coexist");
    let legacy = r#"{"role":"user","content":"旧明文行","timestamp":"2026-01-01T00:00:00Z"}"#;
    // 直接落一行明文（模拟存量）。
    let path = flat_log(&k);
    std::fs::create_dir_all(path.parent().unwrap()).expect("dir");
    std::fs::write(&path, format!("{legacy}\n")).expect("legacy write");

    append_chat_log(&k, "assistant", "新信封行");

    let raw = read_raw(&k);
    let lines: Vec<&str> = raw.lines().collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0], legacy, "存量明文行必须逐字节保留");
    assert!(lines[1].starts_with(ENVELOPE_PREFIX), "新行走信封");

    let (rows, total, _, _) = read_chat_log(&k, 10, None);
    assert_eq!(total, 2);
    assert_eq!(rows[0]["content"].as_str(), Some("旧明文行"));
    assert_eq!(rows[1]["content"].as_str(), Some("新信封行"));
    delete_chat_log(&k);
}

/// 效果面③：DEK 取不到 → 明文降级写入（加密是增强不是依赖）。
#[test]
fn dek_missing_degrades_to_plaintext_write() {
    let (_g, _enc) = family();
    // 覆写为无 DEK 态（family() 装的是有键 provider——本测试显式摘除）。
    set_dek_provider(None);
    let k = fresh_session("degraded");
    let marker = "明文降级-MARKER";

    append_chat_log(&k, "user", marker);

    let raw = read_raw(&k);
    assert!(raw.contains(marker), "DEK 缺席必须明文落盘: {raw}");
    let (rows, total, _, _) = read_chat_log(&k, 10, None);
    assert_eq!(total, 1);
    assert_eq!(rows[0]["content"].as_str(), Some(marker));
    delete_chat_log(&k);
}

/// 效果面④：truncate kept_lines 重新加密（rewind 出口）——盘上 1 行
/// 信封、读回原内容。
#[test]
fn truncate_kept_lines_reencrypt() {
    let (_g, _enc) = family();
    let k = fresh_session("truncate");
    append_chat_log(&k, "user", "第一轮");
    append_chat_log(&k, "assistant", "回复一");
    append_chat_log(&k, "user", "第二轮");

    let (rows, total, _, _) = read_chat_log(&k, usize::MAX, None);
    assert_eq!(total, 3);
    // rewind 语义：保留第一行（解密 Value 出口 → truncate 重新加密）。
    let n = truncate_chat_log_rows(&k, &rows[..1]);
    assert_eq!(n, 1);

    let raw = read_raw(&k);
    let lines: Vec<&str> = raw.lines().collect();
    assert_eq!(lines.len(), 1, "截断后只剩 kept 行");
    assert!(
        lines[0].starts_with(ENVELOPE_PREFIX),
        "kept 行重新落盘必须走信封（每行新 nonce）: {}",
        lines[0]
    );
    let (rows2, total2, _, _) = read_chat_log(&k, 10, None);
    assert_eq!(total2, 1);
    assert_eq!(rows2[0]["content"].as_str(), Some("第一轮"));
    delete_chat_log(&k);
}

/// 效果面⑤：fork 批写重新加密（write_chat_log_rows 出口）。
#[test]
fn fork_rows_reencrypt() {
    let (_g, _enc) = family();
    let k = fresh_session("src");
    append_chat_log(&k, "user", "源会话消息");
    let (rows, _, _, _) = read_chat_log(&k, usize::MAX, None);

    let fk = fresh_session("fork");
    // 生产 fork 出口（排他创建；write_chat_log_rows 宽容包装是 #[cfg(test)]
    // 仅本 crate 测试可见——集成测试走这个 pub Result 变体，同一加密写路径）。
    let n = create_chat_log_exclusive(&fk, &rows).expect("fork 创建必须成功");
    assert_eq!(n, 1);

    let raw = read_raw(&fk);
    for line in raw.lines() {
        assert!(
            line.starts_with(ENVELOPE_PREFIX),
            "fork 行必须走信封: {line}"
        );
    }
    let (frows, ftotal, _, _) = read_chat_log(&fk, 10, None);
    assert_eq!(ftotal, 1);
    assert_eq!(frows[0]["content"].as_str(), Some("源会话消息"));
    delete_chat_log(&k);
    delete_chat_log(&fk);
}

/// 效果面⑥（history-search feature 在场时）：加密内容可被 FTS 检索
/// ——reindex 走解密读面（信封行进索引的是明文词条）。
#[cfg(feature = "history-search")]
#[test]
fn encrypted_history_is_fts_searchable() {
    use nemesis_agent::history_search::{reindex_session_logs, search};

    let (_g, _enc) = family();
    let k = fresh_session("fts");
    let needle = "加密可检索-MARKER-qx92";
    append_chat_log(&k, "user", needle);

    reindex_session_logs();
    let hits = search(needle, 10);
    assert!(
        hits.iter()
            .any(|h| h.session_key == nemesis_utils::sanitize::sanitize_path_segment(&k)),
        "加密内容必须可检索（reindex 解密读面）：{hits:?}"
    );
    delete_chat_log(&k);
}

/// 效果面⑦：装配侧 provider 解析契约（dek_for_tests 直读 32B，kid 寻址）。
#[test]
fn provider_resolution_contract() {
    let (_g, _enc) = family();
    let got = dek_for_tests("chat_log").expect("provider 已注册");
    assert_eq!(got, KEY.to_vec());
    // 未配置组件同样走 provider（kid 寻址，组件闸在 configure 层）。
    let got2 = dek_for_tests("audit_chain").expect("同一 provider 闭包按 kid 取键");
    assert_eq!(got2, KEY.to_vec());
}

/// 效果面⑧（BUG-20261227-053 回归锁）：加密会话的首条 user 消息必须可提取
/// ——first_user_message 是 E7 会话标题自动生成的输入（loop/turn 截断消费），
/// 若漏解密，信封行按 JSON 解析恒败 continue → 恒 None → 标题生成静默失效
/// （盘上数据完好、无任何报错，黑盒上只表现为「标题永远是默认值」）。变异
/// 敏感：去掉 first_user_message 内的 decrypt_line，本测试 RED。
#[test]
fn encrypted_first_user_message_extractable() {
    let (_g, _enc) = family();
    let k = fresh_session("title");
    let content = "帮我修复登录页的样式问题，按钮错位了";
    append_chat_log(&k, "user", content);

    // 盘上字节必须是信封形态（前提面：确实写了密文）。
    let raw = read_raw(&k);
    assert!(
        raw.lines().any(|l| l.starts_with(ENVELOPE_PREFIX)),
        "信封前提面：新 append 行必须是信封"
    );

    // 修复前：原始行解析恒败 → None（标题链路静默死）；修复后解密可达。
    assert_eq!(
        first_user_message(&k, 200).as_deref(),
        Some(content),
        "加密会话首条 user 消息必须解密可达（None = E7 自动标题静默失效）"
    );

    // 明文行共存变体（关窗期遗留）：混合档同样可达（passthrough 面）。
    configure(false, vec![]);
    append_chat_log(&k, "user", "明文遗留行补充说明");
    assert_eq!(
        first_user_message(&k, 200).as_deref(),
        Some(content),
        "首条仍是信封行，混合档提取不变"
    );

    delete_chat_log(&k);
}

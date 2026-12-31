//! selfupdate 单测：journal 往返、待装包（updates/ pending）往返与损坏
//! 整清、commit 身份提取、boot 收口相位矩阵、PID 存活探测；`selfupdate`
//! feature 下追加 zip/tar.gz 双臂解包（含 `./` 前缀、unix mode、目录跳过、
//! symlink/嵌套条目拒收、条目名归一）、plugins 绑定校验矩阵、plugins 安装
//! /回滚舞步、apply/download 前置闸（estop/journal/单飞/平台——全部先于网
//! 络，可离线测）与 ** 签名更新清单**套件（验签解析往返/篡改/字段校验/
//! exe+plugins 摘要绑定/applied 副本写入读回/sequence 顺序闸矩阵）。exe
//! 本体验签的在线路径归集成验证（见 docs/REPORT 交付记录的诚实边界节）。

use super::*;
use crate::handlers::release_fetch::{parse_release_list, resolve_release_for_asset};
use std::path::PathBuf;

fn tmp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "nemesis-selfupdate-{}-{}-{tag}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::create_dir_all(&d).expect("create tmp dir");
    d
}

fn journal(phase: &str, target: &str, old: &str) -> UpdateJournal {
    UpdateJournal {
        phase: phase.to_string(),
        target_commit: target.to_string(),
        target_version: "v-test".to_string(),
        old_path: old.to_string(),
        started_ms: now_ms(),
        target_manifest: String::new(),
        // 默认无 plugins 舞步记录（exe 单侧场景）；plugins 用例单独构造。
        plugins_backup_dir: String::new(),
        plugins_new_dir: String::new(),
        // 默认无逐文件清单；plugins 用例按舞步现场单独构造（空清单 + 双目录
        // 在场 = 旧 journal 保守回滚路径）。
        plugins_files: Vec::new(),
    }
}

// journal

#[test]
fn journal_roundtrip_and_clear() {
    let ws = tmp_dir("journal");
    assert!(load_journal(&ws).is_none(), "无 journal = None");
    let j = journal("staging", "abc123def456", "C:\\x\\nemesisbot.old");
    save_journal(&ws, &j).expect("save");
    let loaded = load_journal(&ws).expect("loaded");
    assert_eq!(loaded.phase, "staging");
    assert_eq!(loaded.target_commit, "abc123def456");
    assert_eq!(loaded.old_path, "C:\\x\\nemesisbot.old");
    // 原子写不留 tmp 残留（write_file_atomic 成功路径把唯一临时名 rename 走，
    // state 目录里只剩 journal 本体）。
    let names: Vec<String> = std::fs::read_dir(journal_path(&ws).parent().expect("state dir"))
        .expect("read state dir")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        vec!["selfupdate.json".to_string()],
        "原子写成功后 state 目录无 tmp 残留"
    );
    assert!(clear_journal(&ws), "clear 成功");
    assert!(load_journal(&ws).is_none(), "clear 后 = None");
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn journal_corrupt_json_reads_none() {
    let ws = tmp_dir("journal-bad");
    std::fs::create_dir_all(ws.join("state")).unwrap();
    std::fs::write(journal_path(&ws), "{not json").unwrap();
    assert!(
        load_journal(&ws).is_none(),
        "坏 JSON = None（boot 收口当无事）"
    );
    let _ = std::fs::remove_dir_all(&ws);
}

/// 同理：journal 原子写在 state 目录不可写时诚实报错（不静默丢现场）。
#[test]
fn save_journal_err_when_state_unwritable() {
    let ws = tmp_dir("journal-fail");
    std::fs::write(ws.join("state"), b"x").expect("make state a file");
    assert!(
        save_journal(&ws, &journal("staging", "x", "y")).is_err(),
        "journal 落盘失败必须上抛"
    );
    let _ = std::fs::remove_dir_all(&ws);
}

// commit 身份

#[test]
fn commit_matches_prefix_and_empty_semantics() {
    let full = "0123456789abcdef0123456789abcdef01234567";
    assert!(commit_matches("0123456", full));
    assert!(commit_matches(full, full));
    assert!(!commit_matches("9999999", full));
    assert!(!commit_matches("", full), "当前未知 = 不命中");
    assert!(!commit_matches("0123456", ""), "目标未知 = 不命中");
}

/// 短显截断字符边界安全：磁盘文件（pending.json / journal）字符串可被
/// 篡改/损坏成任意合法 UTF-8，展示性截断必须无条件不 panic。纯 ASCII
/// 输入与旧 `&s[..len().min(max)]` 逐字节一致。
#[test]
fn trunc_prefix_char_boundary_safe() {
    assert_eq!(trunc_prefix("0123456789abcdef", 12), "0123456789ab");
    assert_eq!(trunc_prefix("short", 12), "short");
    assert_eq!(trunc_prefix("", 12), "");
    // max 恰在多字节字符边界（4×3=12）
    assert_eq!(trunc_prefix("中文中文中文你好", 12), "中文中文");
    // max 落在多字节字符中间 → 回退到最近边界（旧实现 panic 点）
    assert_eq!(trunc_prefix("aaaaaaaaaaa中文", 12), "aaaaaaaaaaa");
    assert_eq!(trunc_prefix("中", 12), "中");
}

#[test]
fn version_txt_commit_extraction() {
    let real = "NemesisBot Nightly Build\n========================\nBuild Date : 2026-10-13 00:00:00 UTC\nCommit     : 0123456789ABCDEF0123456789ABCDEF01234567\nBranch     : main\n";
    assert_eq!(
        extract_commit_from_version_txt(real).as_deref(),
        Some("0123456789abcdef0123456789abcdef01234567"),
        "真实模板命中（大小写归一）"
    );
    // 「Commit Date」行不误命中（冒号前多一段）。
    let date_only = "Commit Date : 2026-10-13 00:00:00 UTC\n";
    assert_eq!(extract_commit_from_version_txt(date_only), None);
    assert_eq!(extract_commit_from_version_txt("no commit here"), None);
}

#[test]
fn release_body_commit_extraction() {
    let body = "## 📦 Nightly Build\n\n| 项 | 值 |\n|---|---|\n| Commit | `fedcba9876543210fedcba9876543210fedcba98` |\n| Branch | `main` |\n";
    assert_eq!(
        extract_commit_from_release_body(body).as_deref(),
        Some("fedcba9876543210fedcba9876543210fedcba98")
    );
    assert_eq!(extract_commit_from_release_body("no table"), None);
    // 非全量 40 hex 的反引号段不命中。
    let short = "| Commit | `abc123` |\n";
    assert_eq!(extract_commit_from_release_body(short), None);
}

// 发布列表同源解析（check / apply 单一权威源）

/// 复评整改回归锁：首条 release 无主包资产、更旧的第二条有 →
/// resolve 落在第二条，meta（tag/body commit/下载 URL）同源——check 展示
/// 与 apply 实际下载从此指向同一对象。
#[test]
fn release_list_resolution_same_source() {
    let json = serde_json::json!([
        {
            "tag_name": "nightly-build",
            "name": "Nightly（主包未产出）",
            "body": "| Commit | `aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa` |",
            "assets": [
                { "name": "nightly-windows-plugins.zip",
                  "browser_download_url": "https://example.com/plugins.zip" }
            ]
        },
        {
            "tag_name": "nightly-build",
            "name": "Nightly（含主包）",
            "body": "| Commit | `bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb` |",
            "assets": [
                { "name": "nightly-windows.zip",
                  "browser_download_url": "https://example.com/pkg.zip" },
                { "name": "nightly-linux.tar.gz",
                  "browser_download_url": "https://example.com/pkg.tar.gz" }
            ]
        }
    ]);
    let list = parse_release_list(&json).expect("parse ok");
    assert_eq!(list.len(), 2, "顺序保留（新→旧）");

    let resolved =
        resolve_release_for_asset(&list, "nightly-windows.zip").expect("落在含资产的第二条");
    assert_eq!(
        resolved.body_commit().as_deref(),
        Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
        "body commit 来自含资产的 release（非列表首条）"
    );
    assert_eq!(
        resolved.asset_url("nightly-windows.zip"),
        Some("https://example.com/pkg.zip"),
        "下载 URL 同源"
    );
    assert!(resolved.has_asset("nightly-windows.zip"));

    assert!(
        resolve_release_for_asset(&list, "nightly-missing.zip").is_none(),
        "无资产命中 = None（调用方诚实回落）"
    );
}

#[test]
fn parse_release_list_rejects_non_array() {
    let err = parse_release_list(&serde_json::json!({"message": "Not Found"}))
        .expect_err("非列表响应必须报错");
    assert!(err.contains("不是列表"), "诚实报错: {err}");
}

// boot 收口相位矩阵

#[test]
fn boot_recovery_no_journal_is_none() {
    let ws = tmp_dir("boot-none");
    let r = recover_on_boot_in(&ws, "0123456", std::path::Path::new("unused.exe"));
    assert_eq!(r.action, "none");
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn boot_recovery_restarting_commit_hit_success() {
    let ws = tmp_dir("boot-hit");
    let full = "0123456789abcdef0123456789abcdef01234567";
    save_journal(&ws, &journal("restarting", full, "nowhere.old")).unwrap();
    let r = recover_on_boot_in(&ws, "0123456", std::path::Path::new("unused.exe"));
    assert_eq!(
        r.action, "update_success",
        "命中目标 = 收口成功: {:?}",
        r.detail
    );
    assert!(load_journal(&ws).is_none(), "成功后 journal 清除");
    let _ = std::fs::remove_dir_all(&ws);
}

/// journal.target_commit 多字节污染（合法 UTF-8，字节 12 落在字符中间）：
/// 成功收口路径的短显日志不得 panic（旧实现字节切片越界崩 gateway 启动），
/// 照常 update_success + journal 清除。
#[test]
fn boot_recovery_multibyte_target_commit_no_panic() {
    let ws = tmp_dir("boot-multibyte");
    // 11 ASCII + 多字节：字节 12 恰在字符中间——旧 `&s[..len().min(12)]` panic 点
    let target = "aaaaaaaaaaa污染目标提交哈希多字节字段";
    save_journal(&ws, &journal("restarting", target, "nowhere.old")).unwrap();
    let r = recover_on_boot_in(&ws, target, std::path::Path::new("unused.exe"));
    assert_eq!(
        r.action, "update_success",
        "命中目标 = 收口成功（不 panic）: {:?}",
        r.detail
    );
    assert!(load_journal(&ws).is_none(), "成功后 journal 清除");
    let _ = std::fs::remove_dir_all(&ws);
}

/// 更新成功收口 = staging 残留就地清扫（用户不该手删 back/ 抽屉内的旧
/// exe / plugins staging）。安全前提：本进程是新进程且旧进程已退场；回滚
/// 分支不扫。新布局五件套全部住 `back/`，成功 = 整目录消失；旧布局根目录
/// 残留由过渡兼容层收掉；真实插件目录与无关文件永不在清扫面。
#[cfg(feature = "selfupdate")]
#[test]
fn boot_recovery_success_sweeps_staging_residue() {
    let ws = tmp_dir("boot-sweep");
    let full = "0123456789abcdef0123456789abcdef01234567";
    save_journal(&ws, &journal("restarting", full, "nowhere.old")).unwrap();
    // staging 残留（新布局）：back/ 抽屉 = exe.old 文件 + plugins.old/.new
    // 目录（PID 后缀形态，与生产 staging_paths/plugins_staging_paths 同构）。
    let exe = ws.join("current.exe");
    std::fs::write(&exe, b"new-image").unwrap();
    let back = ws.join("back");
    std::fs::create_dir_all(&back).unwrap();
    let old_exe = back.join("current.old-424242");
    std::fs::write(&old_exe, b"old-image").unwrap();
    let plugins_old = back.join("plugins.old-424242");
    std::fs::create_dir_all(plugins_old.join("some-plugin")).unwrap();
    std::fs::write(plugins_old.join("some-plugin").join("f.txt"), b"x").unwrap();
    let plugins_new = back.join("plugins.new-424242");
    std::fs::create_dir_all(&plugins_new).unwrap();
    // 旧布局过渡面：根目录历史残留（老用户升级后的现场）也该被收掉
    let legacy_old = ws.join(format!("current.old-{}", std::process::id() + 1));
    std::fs::write(&legacy_old, b"legacy").unwrap();
    // 非清扫面：真实插件目录、updates/ 下载区、无关文件必须存活
    let real_plugins = ws.join("plugins");
    std::fs::create_dir_all(&real_plugins).unwrap();
    std::fs::write(real_plugins.join("keep.txt"), b"k").unwrap();
    std::fs::create_dir_all(ws.join("updates")).unwrap();
    std::fs::write(ws.join("updates").join("pending.json"), b"{}").unwrap();
    std::fs::write(ws.join("unrelated.txt"), b"u").unwrap();

    let r = recover_on_boot_in(&ws, "0123456", &exe);
    assert_eq!(r.action, "update_success");
    assert!(!old_exe.exists(), "back/ 内旧 exe 残留应随收口清扫");
    assert!(!plugins_old.exists(), "back/plugins.old 残留应随收口清扫");
    assert!(!plugins_new.exists(), "back/plugins.new 残留应随收口清扫");
    assert!(
        !back.exists(),
        "成功收口 = back/ 抽屉整目录消失（成功才删）"
    );
    assert!(!legacy_old.exists(), "旧布局根目录残留由过渡清扫收掉");
    assert!(real_plugins.exists(), "真实 plugins 目录永不在清扫面");
    assert!(
        ws.join("updates").join("pending.json").exists(),
        "updates/ 下载区不在 staging 清扫面（物理隔离）"
    );
    assert!(ws.join("unrelated.txt").exists(), "无关文件不动");
    let _ = std::fs::remove_dir_all(&ws);
}

/// 回滚分支绝不清扫（rollback 消耗 `.old`——扫了就丢回滚源）。back/ 抽屉
/// 与旧布局根目录残留都原样保留（失败零删除——失败现场等 boot 重试或下次
/// apply 起步清扫）。
#[cfg(feature = "selfupdate")]
#[test]
fn boot_recovery_rollback_does_not_sweep_residue() {
    let ws = tmp_dir("boot-rollback-no-sweep");
    let old = ws.join("current.exe.old");
    std::fs::write(&old, b"old-bytes").unwrap();
    let exe = ws.join("current.exe");
    std::fs::write(&exe, b"broken-new").unwrap();
    let other_old = ws.join("current.old-999");
    std::fs::write(&other_old, b"other").unwrap();
    let back = ws.join("back");
    std::fs::create_dir_all(&back).unwrap();
    std::fs::write(back.join("current.old-777"), b"drawer").unwrap();
    save_journal(
        &ws,
        &journal(
            "restarting",
            "ffffffffffffffffffffffffffffffffffffffff",
            &old.display().to_string(),
        ),
    )
    .unwrap();

    let r = recover_on_boot_in(&ws, "0123456", &exe);
    assert_eq!(r.action, "rolled_back");
    assert!(other_old.exists(), "回滚路径不清扫其他 staging 残留");
    assert!(
        back.join("current.old-777").exists(),
        "回滚路径不清扫 back/ 抽屉（失败零删除）"
    );
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn boot_recovery_restarting_mismatch_rolls_back() {
    let ws = tmp_dir("boot-rollback");
    // .old 现场文件 + 假 exe 目标（不碰测试二进制）。
    let old = ws.join("nemesisbot.exe.old");
    std::fs::write(&old, b"old-bytes").unwrap();
    let target_exe = ws.join("current.exe");
    std::fs::write(&target_exe, b"broken-new").unwrap();
    save_journal(
        &ws,
        &journal(
            "restarting",
            "ffffffffffffffffffffffffffffffffffffffff",
            &old.display().to_string(),
        ),
    )
    .unwrap();

    let r = recover_on_boot_in(&ws, "0123456", &target_exe);
    assert_eq!(r.action, "rolled_back");
    assert!(load_journal(&ws).is_none(), "回滚后 journal 清除");
    // .old 已归位到 target（内容 = old-bytes）。
    let restored = std::fs::read(&target_exe).unwrap();
    assert_eq!(restored, b"old-bytes", "回滚后 target 内容 = .old 内容");
    assert!(!old.exists(), ".old 消失（已 rename 走）");
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn boot_recovery_staging_phase_rolls_back() {
    let ws = tmp_dir("boot-staging");
    let old = ws.join("nemesisbot.exe.old");
    std::fs::write(&old, b"old").unwrap();
    let target_exe = ws.join("current.exe");
    std::fs::write(&target_exe, b"partial").unwrap();
    save_journal(&ws, &journal("staging", "ff00", &old.display().to_string())).unwrap();
    let r = recover_on_boot_in(&ws, "anything", &target_exe);
    assert_eq!(r.action, "rolled_back");
    assert_eq!(std::fs::read(&target_exe).unwrap(), b"old");
    assert!(load_journal(&ws).is_none());
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn boot_recovery_unknown_phase_cleared() {
    let ws = tmp_dir("boot-unknown");
    save_journal(&ws, &journal("bogus", "x", "y")).unwrap();
    let r = recover_on_boot_in(&ws, "0123456", std::path::Path::new("unused.exe"));
    assert_eq!(r.action, "rolled_back");
    assert!(r.detail.contains("unknown phase"));
    assert!(load_journal(&ws).is_none());
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn rollback_missing_old_is_noop_message() {
    let msg = rollback_old_exe_to("definitely-not-there.old", std::path::Path::new("t.exe"))
        .expect("缺 .old = Ok（无需回滚）");
    assert!(msg.contains("不在场"));
    assert!(
        msg.starts_with("rollback_noop"),
        "noop 分支必须带可识别前缀供调用方分臂：{msg}"
    );
}

/// 复查补口：restarting + commit 不匹配 + `.old` 缺失 = 无可恢复现场的
/// noop——journal 照常清（重试修不回来，留着只会闸死后续 apply），但 action
/// 必须是 rollback_noop 而非失实的 rolled_back。
#[test]
fn boot_recovery_missing_old_is_noop_not_rolled_back() {
    let ws = tmp_dir("boot-noop");
    let target_exe = ws.join("current.exe");
    std::fs::write(&target_exe, b"whatever").unwrap();
    save_journal(
        &ws,
        &journal(
            "restarting",
            "ffffffffffffffffffffffffffffffffffffffff",
            &ws.join("nope.old").display().to_string(),
        ),
    )
    .unwrap();

    let r = recover_on_boot_in(&ws, "0123456", &target_exe);
    assert_eq!(r.action, "rollback_noop", "没回滚就不能宣称 rolled_back");
    assert!(r.detail.contains("不在场"));
    assert!(
        load_journal(&ws).is_none(),
        "journal 照常清理（重试无意义）"
    );
    let _ = std::fs::remove_dir_all(&ws);
}

// plugins 整包替换舞步（rollback 侧不门控 feature——journal 双字段随主
// 结构进出，boot 收口在任何 feature 组合下都可能读到 plugins 舞步记录）

/// 双空字段（旧 journal / 无插件包）= plugins 侧 noop，可识别前缀在场。
#[test]
fn rollback_plugins_noop_when_no_journal_fields() {
    let detail = rollback_plugins_to("", "", &[], std::path::Path::new("unused-plugins"))
        .expect("无舞步记录 = Ok");
    assert!(
        detail.starts_with(ROLLBACK_PLUGINS_NOOP_PREFIX),
        "noop 分支必须带可识别前缀: {detail}"
    );
    assert!(detail.contains("无 plugins 舞步记录"), "{detail}");
}

/// rollback_update 合成语义：exe.old 缺席 + plugins 双字段空 = 双 noop
/// （noop=true 的唯一形态——boot 收口据此判 rollback_noop 而非 rolled_back）。
#[test]
fn rollback_update_double_noop_when_no_recoverable_state() {
    let ws = tmp_dir("rollback-double-noop");
    let exe = ws.join("current.exe");
    std::fs::write(&exe, b"cur").unwrap();
    let j = journal(
        "restarting",
        "ff00",
        &ws.join("nope.old").display().to_string(),
    );
    let (detail, noop) = rollback_update(&j, &exe).expect("双 noop = Ok");
    assert!(noop, "exe .old 缺席 + plugins 无记录 = 全 noop: {detail}");
    assert!(detail.contains(ROLLBACK_NOOP_PREFIX), "{detail}");
    assert!(detail.contains(ROLLBACK_PLUGINS_NOOP_PREFIX), "{detail}");
    let _ = std::fs::remove_dir_all(&ws);
}

/// exe 侧真实回滚（.old 在场）+ plugins 侧 noop = 合成非 noop——boot 收口
/// 必须报 rolled_back 而非 rollback_noop（有一侧真动了）。
#[test]
fn rollback_update_exe_side_real_rollback_not_noop() {
    let ws = tmp_dir("rollback-exe-side");
    let old = ws.join("nemesisbot.exe.old");
    std::fs::write(&old, b"old-bytes").unwrap();
    let exe = ws.join("current.exe");
    std::fs::write(&exe, b"broken-new").unwrap();
    let j = journal(
        "restarting",
        "ffffffffffffffffffffffffffffffffffffffff",
        &old.display().to_string(),
    );
    let (detail, noop) = rollback_update(&j, &exe).expect("exe 回滚 + plugins noop");
    assert!(!noop, "exe 侧真实回滚 = 非 noop: {detail}");
    assert_eq!(std::fs::read(&exe).unwrap(), b"old-bytes", ".old 归位");
    assert!(
        detail.contains(ROLLBACK_PLUGINS_NOOP_PREFIX),
        "plugins noop 段仍在场（双字段空）: {detail}"
    );
    let _ = std::fs::remove_dir_all(&ws);
}

/// plugins 回滚全舞步（清单驱动，修复后语义）：backup 归位（同名让位先
/// 删）→ 清单 new_install 条目清理（用户自装件不受伤——不在清单 = 不动）→
/// staging 双目录收尾；二次调用幂等 = noop 前缀。
#[test]
fn rollback_plugins_restores_and_clears_new_only_then_noop() {
    let dir = tmp_dir("rollback-plugins");
    let plugins = dir.join("plugins");
    let backup = dir.join("plugins.old-7");
    let new = dir.join("plugins.new-7");
    for d in [&plugins, &backup, &new] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(plugins.join("a.dll"), b"new-a").unwrap();
    std::fs::write(plugins.join("keep.dll"), b"user-keep").unwrap();
    std::fs::write(plugins.join("c.dll"), b"new-c").unwrap();
    std::fs::write(backup.join("a.dll"), b"old-a").unwrap();
    std::fs::write(new.join("a.dll"), b"new-a").unwrap();
    std::fs::write(new.join("c.dll"), b"new-c").unwrap();
    // 清单 = journal 构造时快照：a.dll 替换既有（旧版让位 backup）、c.dll
    // 新装（plugins/ 原无）；keep.dll 是用户自装件，不在包内 = 不在清单。
    let manifest = vec![
        PluginsFileEntry {
            name: "a.dll".to_string(),
            new_install: false,
        },
        PluginsFileEntry {
            name: "c.dll".to_string(),
            new_install: true,
        },
    ];

    let detail = rollback_plugins_to(
        &backup.display().to_string(),
        &new.display().to_string(),
        &manifest,
        &plugins,
    )
    .expect("rollback");
    assert!(
        !detail.starts_with(ROLLBACK_PLUGINS_NOOP_PREFIX),
        "有真回滚 = 非 noop: {detail}"
    );
    assert_eq!(
        std::fs::read(plugins.join("a.dll")).unwrap(),
        b"old-a",
        "旧版归位"
    );
    assert_eq!(
        std::fs::read(plugins.join("keep.dll")).unwrap(),
        b"user-keep",
        "用户自装插件不受伤（不在清单 = 不动）"
    );
    assert!(
        !plugins.join("c.dll").exists(),
        "清单 new_install 条目清理（只同名覆盖不删，回滚侧按清单删新装）"
    );
    assert!(!backup.exists() && !new.exists(), "staging 双目录收尾");

    // 幂等：现场已收光，二次回滚 = noop。
    let again = rollback_plugins_to(
        &backup.display().to_string(),
        &new.display().to_string(),
        &manifest,
        &plugins,
    )
    .expect("rollback 2");
    assert!(
        again.starts_with(ROLLBACK_PLUGINS_NOOP_PREFIX),
        "二次回滚 = noop: {again}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 回归锁（外评 ′ 崩溃窗口反演）：journal 已写 + 新文件已
/// stage 进 new_dir、backup 尚未让位任何文件——清单 Replaced 条目在 backup
/// 缺席时**跳过**（plugins/ 里就是旧版），绝不当 new-only 删掉。修复前的
/// 差集推断在这窗口会把用户旧插件删光还谎报 rollback_noop。
#[test]
fn rollback_w0_prime_staged_without_backup_keeps_original() {
    let ws = tmp_dir("w0-prime");
    let root = ws.join("install");
    let plugins = root.join("plugins");
    let backup = root.join("plugins.old-9");
    let new = root.join("plugins.new-9");
    std::fs::create_dir_all(&plugins).unwrap();
    std::fs::create_dir_all(&new).unwrap();
    std::fs::write(plugins.join("a.dll"), b"original-a").unwrap();
    // 崩溃现场：舞步第 1 步（new_dir 全集副本）完成、第 2 步（让位）未开始。
    std::fs::write(new.join("a.dll"), b"new-a").unwrap();
    let exe = root.join("nemesisbot.exe");
    std::fs::write(&exe, b"old exe placeholder").unwrap();
    let mut state = journal(
        "staging",
        "new-commit",
        &root.join("absent.old").display().to_string(),
    );
    state.plugins_backup_dir = backup.display().to_string();
    state.plugins_new_dir = new.display().to_string();
    // 修复后 journal 必带清单：plugins/a.dll 在 journal 时刻已存在 = Replaced。
    state.plugins_files = vec![PluginsFileEntry {
        name: "a.dll".to_string(),
        new_install: false,
    }];
    save_journal(&ws, &state).unwrap();

    let recovered = recover_on_boot_in(&ws, "old-commit", &exe);
    assert!(
        plugins.join("a.dll").exists(),
        "旧插件原样保留（清单 Replaced + backup 缺席 = 跳过，不删）"
    );
    assert_eq!(
        std::fs::read(plugins.join("a.dll")).unwrap(),
        b"original-a",
        "内容为原版（未被 new 版覆盖）"
    );
    assert_eq!(
        recovered.action, "rollback_noop",
        "无任何文件需要回滚 + exe .old 缺席 = 双 noop（诚实）：{:?}",
        recovered.detail
    );
    assert!(
        load_journal(&ws).is_none(),
        "staging 收口成功 = journal 清除"
    );
    assert!(!new.exists(), "new staging 残留已清");
    let _ = std::fs::remove_dir_all(&ws);
}

/// 回归锁（外评部分失败重试窗口反演）：首轮回滚在 z.dll 上
/// 失败（运行中映射），a.dll 已归位；重试轮 a.dll 的 backup 已不在——清单
/// Replaced 条目 backup 缺席 = 已归位，跳过。修复前差集推断会把已归位的
/// a.dll 当 new-only 删掉。
#[cfg(windows)]
#[test]
fn rollback_retry_after_partial_failure_keeps_restored_file() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tmp_dir("rollback-retry");
    let plugins = dir.join("plugins");
    let backup = dir.join("plugins.old-7");
    let new = dir.join("plugins.new-7");
    for d in [&plugins, &backup, &new] {
        std::fs::create_dir_all(d).unwrap();
    }
    for name in ["a.dll", "z.dll"] {
        std::fs::write(plugins.join(name), b"new-version").unwrap();
        std::fs::write(backup.join(name), b"original-version").unwrap();
        std::fs::write(new.join(name), b"new-version").unwrap();
    }
    let manifest = vec![
        PluginsFileEntry {
            name: "a.dll".to_string(),
            new_install: false,
        },
        PluginsFileEntry {
            name: "z.dll".to_string(),
            new_install: false,
        },
    ];
    // 锁住 plugins/z.dll（share 读+写、不共享删除）→ remove_loaded_file 的
    // 删除与旁置 rename 双双失败 → 首轮回滚在 z.dll 上 Err（a.dll 已归位）。
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(3)
        .open(plugins.join("z.dll"))
        .unwrap();
    let first = rollback_plugins_to(
        &backup.display().to_string(),
        &new.display().to_string(),
        &manifest,
        &plugins,
    );
    assert!(first.is_err(), "锁定文件上的回滚必须诚实 Err");
    assert_eq!(
        std::fs::read(plugins.join("a.dll")).unwrap(),
        b"original-version",
        "首轮已归位 a.dll"
    );
    drop(lock);

    let second = rollback_plugins_to(
        &backup.display().to_string(),
        &new.display().to_string(),
        &manifest,
        &plugins,
    )
    .expect("重试轮成功");
    assert_eq!(
        std::fs::read(plugins.join("a.dll")).unwrap(),
        b"original-version",
        "已归位的 a.dll 在重试轮保持原版（backup 缺席 = 跳过，绝不当 new-only 删）"
    );
    assert_eq!(
        std::fs::read(plugins.join("z.dll")).unwrap(),
        b"original-version",
        "重试轮完成 z.dll 归位"
    );
    assert!(
        !second.starts_with(ROLLBACK_PLUGINS_NOOP_PREFIX),
        "重试轮有真归位 = 非 noop: {second}"
    );
    assert!(!backup.exists() && !new.exists(), "重试轮收尾 staging 双清");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 旧 journal（清单缺键 = 空）保守路径：只归位 backup 在场文件，**不做任何
/// 删除**（差集推断不可信，宁留毋删）；new staging 残留路径在 detail 里报
/// 出供人工核查。
#[test]
fn legacy_journal_without_manifest_restores_only_and_keeps_new_files() {
    let dir = tmp_dir("rollback-legacy");
    let plugins = dir.join("plugins");
    let backup = dir.join("plugins.old-7");
    let new = dir.join("plugins.new-7");
    for d in [&plugins, &backup, &new] {
        std::fs::create_dir_all(d).unwrap();
    }
    // 崩溃现场（修复前 journal，无清单）：a.dll 已让位+新拷就位；c.dll 新装
    // 已拷；keep.dll 用户自装。
    std::fs::write(plugins.join("a.dll"), b"new-a").unwrap();
    std::fs::write(plugins.join("c.dll"), b"new-c").unwrap();
    std::fs::write(plugins.join("keep.dll"), b"user-keep").unwrap();
    std::fs::write(backup.join("a.dll"), b"old-a").unwrap();
    std::fs::write(new.join("a.dll"), b"new-a").unwrap();
    std::fs::write(new.join("c.dll"), b"new-c").unwrap();

    let detail = rollback_plugins_to(
        &backup.display().to_string(),
        &new.display().to_string(),
        &[], // 旧 journal：清单缺键
        &plugins,
    )
    .expect("legacy rollback");
    assert_eq!(
        std::fs::read(plugins.join("a.dll")).unwrap(),
        b"old-a",
        "backup 在场文件照常归位（这部分推断无风险）"
    );
    assert!(
        plugins.join("c.dll").exists(),
        "保守模式不做新装清理（差集推断会误删，宁留毋删——残留最多版本错配，删错找不回）"
    );
    assert_eq!(
        std::fs::read(plugins.join("keep.dll")).unwrap(),
        b"user-keep"
    );
    assert!(
        detail.contains("保守模式"),
        "detail 必须如实标注保守模式: {detail}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// BUG-20261223-042 回归锁：备份清单枚举不可信 = 回滚中止（宁留毋删）。
// 破坏面（修复前形态）：`.flatten()` 吞中途 Err → 残缺清单照常归位 +
// `remove_dir_all_resilient(backup)` 连备份一并删 = 未枚举到的备份插件
// 永久消失。std ReadDir 两平台均无真 OS 确定性中途失败触发形态——逐项
// Err 臂经故障拼接条目流注入。
// ---------------------------------------------------------------------------

/// 真目录清单 + 指定序位拼入中途 Err（按文件名排序后注入，序位确定；
/// `None` = 不注入，健康对照）。
fn backup_entries_with_fault_at(
    dir: &std::path::Path,
    fault_index: Option<usize>,
) -> Vec<std::io::Result<std::fs::DirEntry>> {
    let mut entries: Vec<std::io::Result<std::fs::DirEntry>> = std::fs::read_dir(dir)
        .expect("fixture dir must be listable")
        .map(|e| e.map_err(|e| std::io::Error::new(e.kind(), e.to_string())))
        .collect();
    entries.sort_by_key(|e| match e {
        Ok(en) => en.file_name(),
        Err(_) => std::ffi::OsString::new(),
    });
    if let Some(idx) = fault_index {
        assert!(idx <= entries.len(), "fault index out of range");
        entries.insert(
            idx,
            Err(std::io::Error::other("injected mid-iteration fault")),
        );
    }
    entries
}

/// 注入核：备份目录枚举中途 Err = `Err`（宁留毋删文案），不得落残缺清单。
#[test]
fn backup_names_in_faults_on_mid_iteration_error() {
    let dir = tmp_dir("r6526-backup-names");
    let backup = dir.join("plugins.old-9");
    std::fs::create_dir_all(&backup).unwrap();
    std::fs::write(backup.join("a.dll"), b"old-a").unwrap();
    std::fs::write(backup.join("b.dll"), b"old-b").unwrap();

    let stream = backup_entries_with_fault_at(&backup, Some(1));
    let err =
        super::backup_names_in(stream.into_iter()).expect_err("枚举不可信必须 Err（宁留毋删）");
    assert!(err.contains("宁留毋删"), "错误文案必须自带处置语义: {err}");

    // 健康对照：完整可信清单 = 排序后的普通文件名（子目录滤除）。
    std::fs::create_dir_all(backup.join("sub")).unwrap();
    let stream = backup_entries_with_fault_at(&backup, None);
    let names = super::backup_names_in(stream.into_iter()).expect("trusted listing must be Ok");
    assert_eq!(names, vec!["a.dll".to_string(), "b.dll".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 破坏性不变量端到端：清单 Err 在任何归位 rename / 备份删除之前原样
/// 返回——备份文件全数在场、plugins_dir 与 new staging 零改动。
#[test]
fn rollback_legacy_untrusted_listing_aborts_before_any_mutation() {
    let dir = tmp_dir("r6526-rollback-abort");
    let plugins = dir.join("plugins");
    let backup = dir.join("plugins.old-9");
    let new = dir.join("plugins.new-9");
    for d in [&plugins, &backup, &new] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(backup.join("a.dll"), b"old-a").unwrap();
    std::fs::write(backup.join("b.dll"), b"old-b").unwrap();
    std::fs::write(new.join("a.dll"), b"new-a").unwrap();

    let err = super::rollback_plugins_legacy_with_names(
        &backup,
        &new,
        &plugins,
        Err("枚举中断：injected".to_string()),
    )
    .expect_err("清单不可信必须 Err");
    // seam 直通恒等（宁留毋删包装在枚举核 backup_names_in，已由
    // backup_names_in_faults_on_mid_iteration_error 断言）；本层钉的是
    // abort-before-mutation 不变量。
    assert!(err.contains("枚举中断"), "{err}");
    assert!(
        backup.join("a.dll").exists(),
        "备份原样保留（未归位不删备份）"
    );
    assert!(
        backup.join("b.dll").exists(),
        "备份原样保留（未归位不删备份）"
    );
    assert_eq!(
        std::fs::read(plugins.join("a.dll")).unwrap_or_else(|_| b"MISSING".to_vec()),
        b"MISSING",
        "plugins_dir 零改动（abort 在任何 rename 之前）"
    );
    assert!(
        new.join("a.dll").exists(),
        "new staging 零改动（不删新装清理面）"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 清单计算纯函数：包内条目在 plugins/ 已有同名 = Replaced（false），缺席 =
/// NewInstall（true）；用户自装件不在包内 = 天然不在清单。
#[cfg(all(
    feature = "selfupdate",
    any(target_os = "windows", target_os = "linux")
))]
#[test]
fn compute_plugins_manifest_marks_existing_vs_new() {
    let dir = tmp_dir("manifest-compute");
    let plugins = dir.join("plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    std::fs::write(plugins.join("a.dll"), b"old-a").unwrap();
    let mut files = std::collections::BTreeMap::new();
    files.insert("a.dll".to_string(), b"new-a".to_vec());
    files.insert("c.dll".to_string(), b"new-c".to_vec());
    let m = compute_plugins_manifest(&plugins, &files);
    assert_eq!(m.len(), 2, "清单覆盖包内全部条目");
    assert_eq!(m[0].name, "a.dll", "BTreeMap 序 = 名字序");
    assert!(!m[0].new_install, "既有同名 = 替换");
    assert_eq!(m[1].name, "c.dll");
    assert!(m[1].new_install, "无同名 = 新装");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 旁置名形态钉死（追加非替换）：同词干不同扩展名（a.dll/a.wasm）的旁置名
/// 必须互不相撞——with_extension 是替换扩展位，两文件撞同一个 `a.failed-P`
/// 时第二份让位在 Windows 上撞已存在目标直接失败，boot 回滚卡死循环。
#[test]
fn loaded_sidecar_name_appends_not_replaces_extension() {
    let dir = tmp_dir("sidecar-name");
    let pid = std::process::id();
    let a = loaded_sidecar_path(&dir.join("a.dll"));
    let b = loaded_sidecar_path(&dir.join("a.wasm"));
    assert_ne!(a, b, "同词干不同扩展名旁置名互不相撞");
    assert_eq!(a, dir.join(format!("a.dll.failed-{pid}")));
    assert_eq!(b, dir.join(format!("a.wasm.failed-{pid}")));
    // 无扩展名文件同样成立（追加语义天然覆盖）。
    let c = loaded_sidecar_path(&dir.join("plain"));
    assert_eq!(c, dir.join(format!("plain.failed-{pid}")));
    let _ = std::fs::remove_dir_all(&dir);
}

/// remove_loaded_file 常规双路径：可删文件直接删干净（无旁置残留）；缺席
/// = 幂等 Ok。
#[test]
fn remove_loaded_file_removes_and_ignores_missing() {
    let dir = tmp_dir("remove-loaded");
    let f = dir.join("x.dll");
    std::fs::write(&f, b"x").unwrap();
    super::remove_loaded_file(&f).expect("可删文件直接删");
    assert!(!f.exists(), "已删干净");
    let leftovers: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(leftovers.is_empty(), "无旁置残留: {leftovers:?}");
    super::remove_loaded_file(&f).expect("缺席 = Ok（幂等）");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 复查补口 + back/ 抽屉迁位：新布局 = `back/` 抽屉整目录
/// 韧性删（staging_paths 本体生成的五件套全在抽屉内，随整删一起走——含
/// 历史 `.failed` 诊断，已被 boot 收口 detail 记录过）；旧布局过渡兼容 =
/// 根目录历史 `.old-{pid}`/`.new-{pid}` 逐文件删、根目录 `.failed` 诊断现场
/// 不清。updates/ 下载区与真实插件目录永不在清扫面。
#[cfg(feature = "selfupdate")]
#[test]
fn sweep_stale_staging_removes_pid_suffixed_leaves_failed() {
    let ws = tmp_dir("sweep-staging");
    let exe = ws.join("nemesisbot.exe");
    std::fs::write(&exe, b"running").unwrap();
    // 新布局：staging_paths 本体生成（名字在 back/ 抽屉内，带 PID 后缀）。
    let (old_path, new_path) = staging_paths(&exe);
    let back = ws.join("back");
    std::fs::create_dir_all(&back).unwrap();
    let back_failed = back.join("nemesisbot.failed");
    let stale = [old_path, new_path, back_failed];
    for f in &stale {
        std::fs::write(f, b"stale").unwrap();
    }
    // 旧布局过渡面：根目录他进程 PID 残留 + 根目录.failed 诊断现场。
    let legacy_old = ws.join(format!(
        "nemesisbot.old-{}",
        std::process::id() + 1 // 模拟他进程 PID 残留（避开本进程真名）
    ));
    std::fs::write(&legacy_old, b"stale").unwrap();
    let root_failed = exe.with_extension("failed");
    std::fs::write(&root_failed, b"diagnostic").unwrap();
    // 非清扫面：updates/ 下载区。
    std::fs::create_dir_all(ws.join("updates")).unwrap();
    std::fs::write(ws.join("updates").join("pending.json"), b"{}").unwrap();

    let removed = sweep_stale_staging(&exe);
    assert_eq!(
        removed, 2,
        "back/ 抽屉整删(1) + 根目录旧前缀(1) + 根目录 plugins(0)"
    );
    assert!(
        !back.exists(),
        "back/ 抽屉整目录消失（含 .failed 历史——诊断已被收口记录）"
    );
    assert!(!legacy_old.exists(), "旧布局根目录残留由过渡清扫收掉");
    assert!(
        root_failed.exists(),
        "旧布局根目录 .failed 诊断现场过渡清扫不清"
    );
    assert!(exe.exists(), "本体不得清扫");
    assert!(
        ws.join("updates").join("pending.json").exists(),
        "updates/ 下载区不在 staging 清扫面（物理隔离）"
    );
    let _ = std::fs::remove_dir_all(&ws);
}

// 回滚诚实化（失败保留现场）/ 单飞 / 跨进程锁 / staging 名去固定化

/// 主断言（boot restarting 相位）：回滚执行失败 → action=recovery_failed、
/// journal **保留**（下次 boot 重试）、目标 exe 内容不被破坏。
/// 失败注入（Windows）：.old 被本进程以 share_mode=0 独占打开 → rename 报
/// 占用。Windows 舞步下运行中 exe（target）先让位.failed，.old→target
/// 撞锁失败后.failed 回手——target 最终保持原内容。
#[cfg(windows)]
#[test]
fn rollback_failure_keeps_journal_and_reports_recovery_failed() {
    use std::os::windows::fs::OpenOptionsExt;
    let ws = tmp_dir("boot-rollback-fail");
    let old = ws.join("nemesisbot.exe.old");
    std::fs::write(&old, b"old-bytes").unwrap();
    let target_exe = ws.join("current.exe");
    std::fs::write(&target_exe, b"broken-new").unwrap();
    save_journal(
        &ws,
        &journal(
            "restarting",
            "ffffffffffffffffffffffffffffffffffffffff",
            &old.display().to_string(),
        ),
    )
    .unwrap();
    // 独占.old（无共享）→ rename(.old→target) 必败。
    let _lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&old)
        .expect("open old with share_mode=0");

    let r = recover_on_boot_in(&ws, "0123456", &target_exe);
    assert_eq!(
        r.action, "recovery_failed",
        "回滚失败要诚实上报: {:?}",
        r.detail
    );
    assert!(
        load_journal(&ws).is_some(),
        "回滚失败 = journal 保留（下次 boot 重试）"
    );
    assert_eq!(
        std::fs::read(&target_exe).unwrap(),
        b"broken-new",
        "目标位内容不变（.failed 回手成功）"
    );
    assert!(old.exists(), ".old 现场保留");
    let _ = std::fs::remove_dir_all(&ws);
}

/// 主断言（boot staging 相位）：回滚失败同样 recovery_failed + journal 保留。
#[cfg(windows)]
#[test]
fn boot_recovery_staging_rollback_failure_keeps_journal() {
    use std::os::windows::fs::OpenOptionsExt;
    let ws = tmp_dir("boot-staging-fail");
    let old = ws.join("nemesisbot.exe.old");
    std::fs::write(&old, b"old").unwrap();
    let target_exe = ws.join("current.exe");
    std::fs::write(&target_exe, b"partial").unwrap();
    save_journal(&ws, &journal("staging", "ff00", &old.display().to_string())).unwrap();
    let _lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&old)
        .expect("lock old");

    let r = recover_on_boot_in(&ws, "anything", &target_exe);
    assert_eq!(r.action, "recovery_failed");
    assert!(load_journal(&ws).is_some(), "staging 回滚失败 journal 保留");
    let _ = std::fs::remove_dir_all(&ws);
}

/// Windows 舞步正例（boot restarting 相位，目标被占用态由测试文件模拟）：
/// 回滚成功 = target 内容为.old、.old 消失、被替换的 exe 留.failed 诊断
/// 现场（与回滚源同目录——随 old 路径推导，journal 布局透明）、journal 清除。
#[test]
fn boot_recovery_rollback_windows_dance_leaves_failed_diagnostics() {
    let ws = tmp_dir("boot-dance");
    let old = ws.join("nemesisbot.exe.old");
    std::fs::write(&old, b"old-bytes").unwrap();
    let target_exe = ws.join("current.exe");
    std::fs::write(&target_exe, b"broken-new").unwrap();
    save_journal(
        &ws,
        &journal(
            "restarting",
            "ffffffffffffffffffffffffffffffffffffffff",
            &old.display().to_string(),
        ),
    )
    .unwrap();

    let r = recover_on_boot_in(&ws, "0123456", &target_exe);
    assert_eq!(r.action, "rolled_back");
    assert_eq!(std::fs::read(&target_exe).unwrap(), b"old-bytes");
    assert!(!old.exists());
    assert!(load_journal(&ws).is_none());
    #[cfg(windows)]
    {
        let failed = old.with_extension("failed");
        assert!(
            failed.exists() && std::fs::read(&failed).unwrap() == b"broken-new",
            "被替换的 exe 留 .failed 诊断现场（old 同目录）"
        );
    }
    let _ = std::fs::remove_dir_all(&ws);
}

/// staging 名 PID 后缀去固定化：两名字都带 pid、互不相同、住 back/ 抽屉
/// （exe 同级 back 目录—— 迁位；stem 形态与旧 with_extension 一致）。
#[cfg(feature = "selfupdate")]
#[test]
fn staging_paths_are_pid_suffixed_and_distinct() {
    // exe 字面量随平台取分隔符：Windows 盘符路径在 Linux 是「一个组件」
    // （反斜杠不是分隔符），file_stem/parent 语义全变——coverage job 在
    // Linux 跑 --workspace --lib，字面量必须平台无关才可比。
    let exe: std::path::PathBuf = if cfg!(windows) {
        std::path::PathBuf::from("C:\\install\\nemesisbot.exe")
    } else {
        std::path::PathBuf::from("/opt/install/nemesisbot.exe")
    };
    let (old, new) = staging_paths(&exe);
    let pid = std::process::id();
    let expected_dir = exe.parent().unwrap().join("back");
    let old_name = old.file_name().unwrap().to_string_lossy();
    let new_name = new.file_name().unwrap().to_string_lossy();
    assert_eq!(
        old_name,
        format!("nemesisbot.old-{pid}"),
        "old 名形态（stem + PID）"
    );
    assert_eq!(
        new_name,
        format!("nemesisbot.new-{pid}"),
        "new 名形态（stem + PID）"
    );
    assert_ne!(old, new);
    assert_eq!(
        old.parent(),
        Some(expected_dir.as_path()),
        "staging 名住 back/ 抽屉（exe 同级）"
    );
    assert_eq!(new.parent(), old.parent());
}

/// 安装目录跨进程锁：第一次获取成功；持锁期间第二次获取诚实拒绝；释放后
/// 可再获取（OS 文件锁语义）。
#[cfg(feature = "selfupdate")]
#[test]
fn install_lock_serializes_holders() {
    let dir = tmp_dir("install-lock");
    let first = acquire_install_lock(&dir).expect("首次获取成功");
    let err = acquire_install_lock(&dir).unwrap_err();
    assert!(err.contains("另一进程正在自更新"), "持锁期间拒绝: {err}");
    drop(first);
    let again = acquire_install_lock(&dir).expect("释放后可再获取");
    drop(again);
    let _ = std::fs::remove_dir_all(&dir);
}

// PID 存活探测

/// 构造「合法域内但当前未分配」的死 PID（两平台各自探针；None = 环境
/// 不满足，诚实跳过——环境探针纪律）。BUG-20261231-007②：旧 Windows 臂
/// 用 u32::MAX——越界值吃 tasklist `ERROR: Invalid query` 非零退出
/// （实测钉死），修正后的探测失败语义归保守「按还在」，u32::MAX 不再
/// 可证死，前提换成真实域内空位（现役最大 PID + 1000）。
fn in_range_dead_pid() -> Option<u32> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let out = std::process::Command::new("tasklist")
            .args(["/NH", "/FO", "CSV"])
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW（黑窗纪律）
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        text.lines()
            .filter_map(|l| l.split("\",").nth(1))
            .filter_map(|p| p.trim_matches('"').parse::<u32>().ok())
            .max()
            .and_then(|m| m.checked_add(1000))
    }
    #[cfg(not(windows))]
    {
        // Linux：procps 4 的 /usr/bin/kill 对超 pid_t 域的值反而 rc=0
        // （判活假象，CI；bash builtin rc=1 但 Command 找的
        // 是 PATH 上的二进制）——用 ns_last_pid+N 构造域内空位。
        std::fs::read_to_string("/proc/sys/kernel/ns_last_pid")
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .and_then(|last| last.checked_add(1000))
    }
}

#[test]
fn wait_for_pid_exit_returns_fast_for_dead_pid() {
    let Some(dead_pid) = in_range_dead_pid() else {
        eprintln!("skip: cannot construct in-range dead pid (probe unavailable)");
        return;
    };
    assert!(wait_for_pid_exit(dead_pid, 5_000), "死 PID 立即判退场");
}

#[test]
fn wait_for_pid_exit_timeout_for_self() {
    // 自身 PID 恒存活 → 等到超时返回 false（1s 上限控制测试时长）。
    assert!(!wait_for_pid_exit(std::process::id(), 1_000));
}

/// BUG-20261231-010 回归锁：tasklist /FI 的 PID 过滤域只到 i32::MAX，超域值
/// 查询必吃 `ERROR: Invalid query` 非零退出——探测失败按 007② 保守臂判
/// 「还在」→ 白等整个退场窗。守卫让超域 PID 免探针直判退场：判定 + 墙钟
/// 双断言（Windows 无守卫 = 吃满 timeout_ms 且判 false，两断言同红）。
/// 非 Windows 无 tasklist 非法查询形态（ps 空 stdout 即判死），守卫在两
/// 平台同语义——本测试两平台恒绿，Windows 上锚定守卫。
#[test]
fn wait_for_pid_exit_over_i32_max_pid_exits_without_probe() {
    let over_domain_pid = 4_000_000_000u32; // i32::MAX 之上（007② 家族自检棒同值）
    let t0 = std::time::Instant::now();
    assert!(
        wait_for_pid_exit(over_domain_pid, 2_000),
        "超域 PID 必须免探针直判退场（BUG-20261231-010 守卫）"
    );
    assert!(
        t0.elapsed() < std::time::Duration::from_secs(1),
        "超域 PID 判定必须免探针瞬时返回，实际耗时 {:?}",
        t0.elapsed()
    );
}

/// 串行化读写 `NEMESISBOT_SELFUPDATE_WAIT_PID` 的测试，避免多线程并行踩 env。
static WAIT_PID_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// BUG-20261203-003：锁前等待入口（ungated）在 env 缺席与死 PID 下均立即放行。
#[test]
fn lock_pre_wait_env_absent_or_dead_pid_proceeds() {
    let _guard = WAIT_PID_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: 持 WAIT_PID_ENV_LOCK 串行操作测试私有 env 键，退出前还原。
    unsafe {
        std::env::remove_var("NEMESISBOT_SELFUPDATE_WAIT_PID");
    }
    assert!(
        wait_old_process_before_lock(),
        "env 缺席 = 非受控重启，放行"
    );

    let dead_pid: Option<u32> = in_range_dead_pid();

    if let Some(pid) = dead_pid {
        unsafe {
            std::env::set_var("NEMESISBOT_SELFUPDATE_WAIT_PID", pid.to_string());
        }
        let ok = wait_old_process_before_lock();
        unsafe {
            std::env::remove_var("NEMESISBOT_SELFUPDATE_WAIT_PID");
        }
        assert!(ok, "死 PID（{pid}）等待立即成功，放行取锁");
    }
}

// feature=selfupdate：zip 解包 + apply 前置闸（离线可达的三闸）

/// `updates/`（测试二进制同目录）是跨测试共享面：download/apply 读
/// pending，任何测试遗留 pending 都会改写他人断言——所有触碰方持同一
/// 把 crate 级锁串行化（guard 有意横跨 await 直到异步体结束）。
/// tokio::sync::Mutex：持锁跨 await 是它的设计用途——std/parking_lot
/// 同步 guard 都会触发 `await_holding_lock`（-D warnings 下即错；
/// parking_lot 同样不豁免，实测）。
/// 放文件顶层 + pub(crate)（复查 2026-11-26）：handlers::selfupdate 的
/// status 投影测试同样读真实 exe 旁 updates/（生产语义=读盘），必须同锁
/// 串行——曾因 gated 测试 panic 跳过清理、残留 pending 让该测试假红。
pub(crate) static UPDATES_SHARED_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(feature = "selfupdate")]
mod gated {
    use super::*;
    use crate::selfupdate::SelfUpdateManager;

    fn zip_bytes(entries: Vec<(&str, Vec<u8>)>) -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut buf);
            let opts: zip::write::SimpleFileOptions = Default::default();
            for (name, data) in entries {
                w.start_file(name, opts).unwrap();
                std::io::Write::write_all(&mut w, &data).unwrap();
            }
            w.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn extract_bundle_reads_exe_and_commit() {
        let full = "0123456789abcdef0123456789abcdef01234567";
        let vt = format!("NemesisBot\nCommit     : {full}\n");
        let bytes = zip_bytes(vec![
            ("nemesisbot.exe", b"pe-bytes".to_vec()),
            ("version.txt", vt.into_bytes()),
            ("plugins/x.dll", b"plug".to_vec()),
        ]);
        let bundle = super::super::extract_update_bundle(&bytes).expect("extract");
        assert_eq!(bundle.exe_bytes, b"pe-bytes");
        assert_eq!(bundle.commit.as_deref(), Some(full));
    }

    #[test]
    fn extract_bundle_missing_exe_rejected() {
        let bytes = zip_bytes(vec![("version.txt", b"Commit : 0123456".to_vec())]);
        let err = super::super::extract_update_bundle(&bytes).unwrap_err();
        assert!(
            err.contains("nemesisbot") && err.contains("包结构异常"),
            "诚实报包结构异常（双形态名 nemesisbot(.exe)）: {err}"
        );
    }

    #[test]
    fn extract_zip_captures_flat_plugins_and_rejects_nested() {
        // Windows 主包（zip）形态：plugins/ 平面文件全集捕获，回滚/绑定面可用。
        let flat = zip_bytes(vec![
            ("nemesisbot.exe", b"pe".to_vec()),
            (
                "version.txt",
                b"Commit     : 0123456789abcdef0123456789abcdef01234567\n".to_vec(),
            ),
            ("plugins/a.dll", b"pa".to_vec()),
            ("plugins/libui.so", b"pb".to_vec()),
        ]);
        let bundle = super::super::extract_update_bundle(&flat).expect("flat plugins");
        assert_eq!(bundle.plugins.len(), 2);
        assert_eq!(
            bundle.plugins.get("a.dll").map(Vec::as_slice),
            Some(b"pa".as_slice())
        );
        // 嵌套子目录 = 拒收（插件平面名清单，listdir 语义装不下子树）。
        let nested = zip_bytes(vec![
            ("nemesisbot.exe", b"pe".to_vec()),
            ("plugins/sub/x.dll", b"px".to_vec()),
        ]);
        let err = super::super::extract_update_bundle(&nested).unwrap_err();
        assert!(err.contains("子目录嵌套"), "{err}");
    }

    // tar.gz 臂（Linux 主包 / macOS 留位同型）：CI `tar -czf … -C staging.`
    // 条目带 `./` 前缀、目录条目跳过、裸名 nemesisbot、unix mode 记录。

    fn tar_gz_bytes(entries: Vec<(tar::EntryType, &str, Option<u32>, Vec<u8>)>) -> Vec<u8> {
        let enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut b = tar::Builder::new(enc);
        for (ty, name, mode, data) in entries {
            let mut h = tar::Header::new_gnu();
            match ty {
                tar::EntryType::Regular => {
                    h.set_size(data.len() as u64);
                    h.set_mode(mode.unwrap_or(0o644));
                    h.set_cksum();
                    b.append_data(&mut h, name, std::io::Cursor::new(data))
                        .unwrap();
                }
                _ => {
                    h.set_size(0);
                    h.set_entry_type(ty);
                    if let Some(m) = mode {
                        h.set_mode(m);
                    }
                    h.set_cksum();
                    b.append_data(&mut h, name, std::io::empty()).unwrap();
                }
            }
        }
        b.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn extract_tar_gz_reads_bare_exe_mode_and_plugins() {
        let full = "0123456789abcdef0123456789abcdef01234567";
        let vt = format!("NemesisBot\nCommit     : {full}\n");
        let bytes = tar_gz_bytes(vec![
            (
                tar::EntryType::Regular,
                "./nemesisbot",
                Some(0o755),
                b"elf-bytes".to_vec(),
            ),
            (
                tar::EntryType::Regular,
                "./version.txt",
                None,
                vt.into_bytes(),
            ),
            (tar::EntryType::Directory, "./plugins", None, Vec::new()),
            (
                tar::EntryType::Regular,
                "./plugins/libui.so",
                None,
                b"so-bytes".to_vec(),
            ),
        ]);
        let bundle = super::super::extract_update_bundle(&bytes).expect("tar.gz extract");
        assert_eq!(
            bundle.exe_bytes, b"elf-bytes",
            "裸名 nemesisbot = 主程序条目"
        );
        assert_eq!(bundle.commit.as_deref(), Some(full));
        assert_eq!(
            bundle.exe_unix_mode,
            Some(0o755),
            "unix mode 记录（重装 chmod 恢复执行位）"
        );
        assert_eq!(
            bundle.plugins.get("libui.so").map(Vec::as_slice),
            Some(b"so-bytes".as_slice()),
            "目录条目跳过、平面文件捕获"
        );
    }

    #[test]
    fn extract_tar_gz_rejects_symlink_entry() {
        let bytes = tar_gz_bytes(vec![
            (
                tar::EntryType::Regular,
                "./nemesisbot",
                Some(0o755),
                b"elf".to_vec(),
            ),
            (tar::EntryType::Symlink, "./evil", None, Vec::new()),
        ]);
        let err = super::super::extract_update_bundle(&bytes).unwrap_err();
        assert!(err.contains("symlink"), "link 型条目拒收并点名: {err}");
    }

    #[test]
    fn extract_rejects_unknown_magic() {
        let err = super::super::extract_update_bundle(b"MZ\xffbinary").unwrap_err();
        assert!(err.contains("格式不可识别"), "{err}");
    }

    #[test]
    fn normalize_entry_name_matrix() {
        use super::super::normalize_entry_name;
        assert_eq!(normalize_entry_name("./nemesisbot").unwrap(), "nemesisbot");
        assert_eq!(
            normalize_entry_name("a\\b.dll").unwrap(),
            "a/b.dll",
            "Windows 反斜杠归一"
        );
        assert_eq!(
            normalize_entry_name("././plugins/x").unwrap(),
            "plugins/x",
            "循环剥 ./ 前缀"
        );
        assert!(
            normalize_entry_name("/abs/x")
                .unwrap_err()
                .contains("绝对路径"),
            "绝对路径条目拒收"
        );
        assert!(
            normalize_entry_name("a/../b").unwrap_err().contains(".."),
            "逃逸条目拒收"
        );
        assert!(normalize_entry_name("").unwrap_err().contains("空"));
        // BUG-20261208-058：ADS 冒号 / Windows 保留设备名主干拒收。
        assert!(
            normalize_entry_name("plugins/CON.dll")
                .unwrap_err()
                .contains("Windows 特殊名"),
            "保留设备名主干拒收"
        );
        assert!(
            normalize_entry_name("plugins/nul.dll")
                .unwrap_err()
                .contains("Windows 特殊名"),
            "带扩展名保留主干拒收"
        );
        assert!(
            normalize_entry_name("plugins/x:ads.dll")
                .unwrap_err()
                .contains("Windows 特殊名"),
            "ADS 冒号条目拒收"
        );
        // BUG-20261218-017：保留名主干带尾随空格（`NUL ` 同设备）与尾随
        // 点/空格组件（Win32 剥尾随——落盘名与包内记录名不一致）同拒收。
        for bad in [
            "plugins/nul .dll",
            "plugins/NUL ",
            "plugins/x.dll.",
            "plugins/y.dll ",
            "dir./x.dll",
        ] {
            assert!(
                normalize_entry_name(bad)
                    .unwrap_err()
                    .contains("Windows 特殊名"),
                "{bad:?} 须按 Windows 特殊名拒收"
            );
        }
        assert_eq!(
            normalize_entry_name("plugins/libfoo.dll").unwrap(),
            "plugins/libfoo.dll",
            "形近合法名不误伤"
        );
    }

    // sequence 顺序闸（签名清单权威，列表位次判定退役）

    use crate::selfupdate::{DowngradeVerdict, downgrade_gate_error, sequence_verdict};

    /// sequence 数值比较判定矩阵：None（applied 基准缺失）= Unknown；
    /// 数值比较三态。列表位次版（downgrade_verdict）已退役。
    #[test]
    fn sequence_verdict_matrix() {
        assert_eq!(
            sequence_verdict(None, 42),
            DowngradeVerdict::Unknown,
            "无 applied 基准 = Unknown（存量安装首次更新）"
        );
        assert_eq!(
            sequence_verdict(Some(41), 42),
            DowngradeVerdict::Upgrade,
            "目标序号更新 = 升级"
        );
        assert_eq!(sequence_verdict(Some(42), 42), DowngradeVerdict::Same);
        assert_eq!(
            sequence_verdict(Some(43), 42),
            DowngradeVerdict::Downgrade,
            "目标序号更旧 = 降级"
        );
    }

    /// 闸语义（语义反转）：Downgrade 与 **Unknown** 未显式豁免都拒；
    /// allow_downgrade 豁免两者；Upgrade 恒放行；Same 恒拒（防御性——
    /// 同版应在更早的同版闸短路，漏到此处 = 异常形态，诚实拒绝）。
    #[test]
    fn downgrade_gate_error_matrix() {
        assert!(
            downgrade_gate_error(DowngradeVerdict::Downgrade, false, false).is_some(),
            "降级未豁免 = 拒"
        );
        assert!(
            downgrade_gate_error(DowngradeVerdict::Downgrade, true, false).is_none(),
            "显式豁免 = 放行"
        );
        assert!(
            downgrade_gate_error(DowngradeVerdict::Unknown, false, false).is_some(),
            "顺序未知未豁免 = 拒（R1 语义反转主断言）"
        );
        assert!(
            downgrade_gate_error(DowngradeVerdict::Unknown, true, false).is_none(),
            "顺序未知显式豁免 = 放行"
        );
        assert!(
            downgrade_gate_error(DowngradeVerdict::Same, false, false).is_some()
                && downgrade_gate_error(DowngradeVerdict::Same, true, false).is_some(),
            "Same 恒拒（不随 allow_downgrade 豁免放开）"
        );
        assert!(
            downgrade_gate_error(DowngradeVerdict::Upgrade, false, false).is_none(),
            "升级恒放行"
        );
    }

    /// force（强制更新）只豁免 `Same` 臂——「重装当前版本」的
    /// 意志，不是降级豁免：Downgrade/Unknown 在 force 下仍由
    /// `allow_downgrade` 管辖。
    #[test]
    fn downgrade_gate_error_force_matrix() {
        assert!(
            downgrade_gate_error(DowngradeVerdict::Same, false, true).is_none(),
            "Same × force = 放行（强制更新重装当前版本）"
        );
        assert!(
            downgrade_gate_error(DowngradeVerdict::Same, true, true).is_none(),
            "Same × force × allow_downgrade = 放行（力大者胜，同向）"
        );
        assert!(
            downgrade_gate_error(DowngradeVerdict::Downgrade, false, true).is_some()
                && downgrade_gate_error(DowngradeVerdict::Downgrade, true, true).is_none(),
            "Downgrade 不随 force 放开——仍由 allow_downgrade 管辖"
        );
        assert!(
            downgrade_gate_error(DowngradeVerdict::Unknown, false, true).is_some()
                && downgrade_gate_error(DowngradeVerdict::Unknown, true, true).is_none(),
            "Unknown 不随 force 放开——仍由 allow_downgrade 管辖"
        );
        assert!(
            downgrade_gate_error(DowngradeVerdict::Upgrade, false, true).is_none(),
            "升级 × force 恒放行"
        );
    }

    // 签名更新清单（验签解析 / 完整性绑定 / applied 副本链路）

    /// 测试签名锚：keygen 三级链 + 根证书指纹（与 builtin_root_anchors 无关，
    /// 免环境注入——boot 端到端不测的原因，见模块头诚实边界）。
    fn sign_manifest(json: &serde_json::Value, now: u64) -> (Vec<u8>, Vec<[u8; 32]>) {
        let kh = nemesis_verify::keygen::generate().expect("keygen");
        let body = serde_json::to_vec(json).expect("serialize manifest json");
        let carrier =
            nemesis_verify::verify::sign_content_v4(&body, &kh.leaf_sk, now, &kh.chain(), None)
                .expect("sign manifest carrier");
        (carrier, vec![kh.root_anchor_fingerprint()])
    }

    /// 当前 unix 秒（证书按当前时刻铸，验签时刻必须落在有效窗内——固定历史
    /// 时间戳会撞 not-before = Expired 误报）。
    fn now_secs() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }

    fn sample_manifest_json() -> serde_json::Value {
        serde_json::json!({
            "commit": "0123456789abcdef0123456789abcdef01234567",
            "sequence": 42,
            "exe_sha256": format!("{:064x}", 0xdead_beefu64),
            "built_at": "2026-10-16T00:00:00Z",
            "plugins_sha256": {"plugin-x.dll": sha256_hex(b"plugin-x-bytes")}
        })
    }

    #[test]
    fn manifest_verify_parse_roundtrip() {
        let (carrier, anchors) = sign_manifest(&sample_manifest_json(), now_secs());
        let m = verify_and_parse_manifest(&carrier, &anchors, now_secs() + 60)
            .expect("Valid + 剥 footer + 解析全通");
        assert_eq!(m.commit, "0123456789abcdef0123456789abcdef01234567");
        assert_eq!(m.sequence, 42);
        assert_eq!(m.exe_sha256, format!("{:064x}", 0xdead_beefu64));
        assert_eq!(
            m.plugins_sha256.get("plugin-x.dll").map(String::as_str),
            Some(sha256_hex(b"plugin-x-bytes").as_str()),
            "plugins 逐文件绑定表随清单往返"
        );
    }

    #[test]
    fn manifest_tampered_byte_rejected() {
        let (mut carrier, anchors) = sign_manifest(&sample_manifest_json(), now_secs());
        carrier[0] ^= 1;
        let err = verify_and_parse_manifest(&carrier, &anchors, now_secs() + 60)
            .expect_err("单字节翻转必须拒绝");
        assert!(err.contains("清单"), "错误指认清单验签失败: {err}");
    }

    #[test]
    fn manifest_untrusted_anchor_rejected() {
        let (carrier, _) = sign_manifest(&sample_manifest_json(), now_secs());
        let other = nemesis_verify::keygen::generate().expect("other keygen");
        let wrong_anchors = vec![other.root_anchor_fingerprint()];
        assert!(
            verify_and_parse_manifest(&carrier, &wrong_anchors, now_secs() + 60).is_err(),
            "锚不匹配 = Untrusted = 拒"
        );
    }

    #[test]
    fn manifest_bare_json_rejected() {
        // 裸 JSON（无 CMS/footer）：签名验证不可能 Valid——诚实拒绝而非解析放行。
        let body = serde_json::to_vec(&sample_manifest_json()).unwrap();
        let kh = nemesis_verify::keygen::generate().unwrap();
        let anchors = vec![kh.root_anchor_fingerprint()];
        let err =
            verify_and_parse_manifest(&body, &anchors, now_secs() + 60).expect_err("裸 JSON 必拒");
        assert!(err.contains("清单"), "错误指认清单验签: {err}");
    }

    #[test]
    fn manifest_field_validation_rejects_garbage() {
        let kh = nemesis_verify::keygen::generate().unwrap();
        let anchors = vec![kh.root_anchor_fingerprint()];
        let cases = [
            (
                "空 commit",
                serde_json::json!({"commit": "", "sequence": 1,
             "exe_sha256": format!("{:064x}", 0), "built_at": "t"}),
            ),
            (
                "sequence 0",
                serde_json::json!({"commit": "0123456789abcdef0123456789abcdef01234567",
             "sequence": 0, "exe_sha256": format!("{:064x}", 0), "built_at": "t"}),
            ),
            (
                "坏 sha 长度",
                serde_json::json!({"commit": "0123456789abcdef0123456789abcdef01234567",
             "sequence": 1, "exe_sha256": "abc123", "built_at": "t"}),
            ),
            (
                "commit 非 hex",
                serde_json::json!({"commit": "zzzz456789abcdef0123456789abcdef01234567",
             "sequence": 1, "exe_sha256": format!("{:064x}", 0), "built_at": "t"}),
            ),
        ];
        for (tag, json) in cases {
            let body = serde_json::to_vec(&json).unwrap();
            let carrier = nemesis_verify::verify::sign_content_v4(
                &body,
                &kh.leaf_sk,
                now_secs(),
                &kh.chain(),
                None,
            )
            .unwrap();
            let err = verify_and_parse_manifest(&carrier, &anchors, now_secs() + 60)
                .expect_err(&format!("{tag} 必须被字段校验拒绝"));
            assert!(!err.is_empty(), "{tag} 错误信息非空");
        }
    }
    #[test]
    fn manifest_exe_digest_binding() {
        let m = crate::selfupdate::UpdateManifest {
            commit: "0123456789abcdef0123456789abcdef01234567".into(),
            sequence: 1,
            exe_sha256: sha256_hex(b"pe-bytes"),
            built_at: "t".into(),
            plugins_sha256: Default::default(),
        };
        assert!(
            manifest_exe_digest_matches(&m, b"pe-bytes"),
            "摘要一致 = 绑定成立"
        );
        assert!(
            !manifest_exe_digest_matches(&m, b"other-bytes"),
            "摘要不一致 = 调包/损坏，apply 侧无条件硬拒"
        );
        // 大小写不敏感（CI 侧 sha256sum 小写、清单若手写大写同样命中）。
        let upper = crate::selfupdate::UpdateManifest {
            exe_sha256: sha256_hex(b"pe-bytes").to_uppercase(),
            ..m
        };
        assert!(
            manifest_exe_digest_matches(&upper, b"pe-bytes"),
            "hex 大小写归一"
        );
    }

    #[test]
    fn applied_manifest_save_load_roundtrip() {
        let dir = tmp_dir("applied-roundtrip");
        let exe = dir.join("nemesisbot.exe");
        std::fs::write(&exe, b"pe").unwrap();
        let (carrier, anchors) = sign_manifest(&sample_manifest_json(), now_secs());
        save_applied_manifest(&exe, &carrier, &anchors, now_secs() + 60).expect("save");
        let seq = load_applied_sequence(&exe, &anchors, now_secs() + 120);
        assert_eq!(seq, Some(42), "applied 副本读回 sequence");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn applied_manifest_tampered_loads_none() {
        let dir = tmp_dir("applied-tamper");
        let exe = dir.join("nemesisbot.exe");
        std::fs::write(&exe, b"pe").unwrap();
        let (mut carrier, anchors) = sign_manifest(&sample_manifest_json(), now_secs());
        carrier[3] ^= 0x80;
        std::fs::write(applied_manifest_path(&exe), &carrier).unwrap();
        assert_eq!(
            load_applied_sequence(&exe, &anchors, now_secs() + 60),
            None,
            "applied 副本被篡改 = 验签失败 = 顺序 Unknown（默认拒）"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn applied_manifest_wrong_anchor_loads_none() {
        let dir = tmp_dir("applied-anchor");
        let exe = dir.join("nemesisbot.exe");
        std::fs::write(&exe, b"pe").unwrap();
        let (carrier, _) = sign_manifest(&sample_manifest_json(), now_secs());
        std::fs::write(applied_manifest_path(&exe), &carrier).unwrap();
        let other = nemesis_verify::keygen::generate().unwrap();
        assert_eq!(
            load_applied_sequence(&exe, &[other.root_anchor_fingerprint()], now_secs() + 60),
            None,
            "锚不匹配的 applied 副本不可作顺序基准"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_applied_manifest_requires_anchors() {
        let dir = tmp_dir("applied-noanchor");
        let exe = dir.join("nemesisbot.exe");
        std::fs::write(&exe, b"pe").unwrap();
        let (carrier, _) = sign_manifest(&sample_manifest_json(), now_secs());
        // 空锚表 → 验签必 Untrusted → 拒绝写入（fail-closed，无独立锚闸——
        // 验签路径本身就是闸）。
        let err = save_applied_manifest(&exe, &carrier, &[], now_secs() + 60)
            .expect_err("空锚表必须写入失败");
        assert!(err.contains("验签"), "诚实报验签未过: {err}");
        assert!(
            !applied_manifest_path(&exe).exists(),
            "失败路径不落任何 applied 副本"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extract_bundle_reads_manifest_entry() {
        let (carrier, _) = sign_manifest(&sample_manifest_json(), now_secs());
        let bytes = zip_bytes(vec![
            ("nemesisbot.exe", b"pe-bytes".to_vec()),
            (
                "version.txt",
                b"Commit     : 0123456789abcdef0123456789abcdef01234567\n".to_vec(),
            ),
            ("manifest.json", carrier.clone()),
        ]);
        let bundle = super::super::extract_update_bundle(&bytes).expect("extract");
        assert_eq!(
            bundle.manifest_bytes.as_deref(),
            Some(carrier.as_slice()),
            "manifest 原样字节出包（签名覆盖面不被解包破坏）"
        );
    }

    #[test]
    fn extract_bundle_without_manifest_is_none() {
        let bytes = zip_bytes(vec![
            ("nemesisbot.exe", b"pe-bytes".to_vec()),
            (
                "version.txt",
                b"Commit     : 0123456789abcdef0123456789abcdef01234567\n".to_vec(),
            ),
        ]);
        let bundle = super::super::extract_update_bundle(&bytes).expect("extract");
        assert!(
            bundle.manifest_bytes.is_none(),
            "旧 CI 包 / 用户自打包 = 无清单（apply 侧 Unknown 类处理）"
        );
    }

    /// journal 旧文件兼容：之前的 journal JSON（无 target_manifest 键）
    /// 必须能反序列化（serde default 空 = 无清单，收口不写 applied 副本）。
    #[test]
    fn journal_without_target_manifest_field_loads() {
        let legacy = serde_json::json!({
            "phase": "restarting",
            "target_commit": "0123456789abcdef0123456789abcdef01234567",
            "target_version": "v-test",
            "old_path": "C:\\x\\old",
            "started_ms": 1
        });
        let j: UpdateJournal = serde_json::from_value(legacy).expect("旧 journal 兼容");
        assert_eq!(j.target_manifest, "", "缺键 = 空串默认");
        assert!(
            j.plugins_backup_dir.is_empty() && j.plugins_new_dir.is_empty(),
            "plugins 双字段同样缺键默认空（无舞步记录 = 回滚 noop）"
        );
        assert!(
            j.plugins_files.is_empty(),
            "逐文件清单缺键默认空（旧 journal = 保守回滚路径）"
        );
        // 反向：带清单的 journal 往返不丢字段。
        let full = UpdateJournal {
            target_manifest: "Y2Fycmllcg==".to_string(),
            plugins_files: vec![PluginsFileEntry {
                name: "a.dll".to_string(),
                new_install: false,
            }],
            ..journal("staging", "abc", "old")
        };
        let round: UpdateJournal =
            serde_json::from_value(serde_json::to_value(&full).unwrap()).unwrap();
        assert_eq!(round.target_manifest, "Y2Fycmllcg==");
        assert_eq!(round.plugins_files.len(), 1, "逐文件清单往返不丢");
        assert_eq!(round.plugins_files[0].name, "a.dll");
        assert!(!round.plugins_files[0].new_install);
    }

    fn manager_for(
        ws: PathBuf,
        estop: std::sync::Arc<nemesis_agent::estop::EstopState>,
    ) -> SelfUpdateManager {
        // 两段式改版：审批卡退役（确认在 Dashboard 侧完成，v4 验签
        // 是安全闸）——Manager 不再持有 ApprovalManager；新增下载编排三件
        // （download_flight/download_cancel/download_progress）+ check 缓存。
        SelfUpdateManager {
            workspace: ws,
            estop,
            audit: None,
            shutdown: std::sync::Arc::new(|| {}),
            flight: tokio::sync::Mutex::new(()),
            download_flight: tokio::sync::Mutex::new(()),
            download_cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            download_progress: std::sync::Arc::new(parking_lot::Mutex::new(
                DownloadProgress::default(),
            )),
            last_check: std::sync::Arc::new(parking_lot::Mutex::new(None)),
            last_apply_error: std::sync::Arc::new(parking_lot::Mutex::new(None)),
            downgrade_denied: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            download_fail_streak: std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0)),
            download_last_fail_ms: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            download_backoff_warned: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    // 两段式：pending 包（updates）往返与损坏整清

    fn sample_pending() -> PendingUpdate {
        PendingUpdate {
            asset: TARGET_ASSET.to_string(),
            release_tag: "v0.0.0-test".to_string(),
            target_commit: "0123456789abcdef0123456789abcdef01234567".to_string(),
            zip_sha256: sha256_hex(b"zip-bytes"),
            size_bytes: 9,
            downloaded_at_ms: 1_700_000_000_000,
        }
    }

    /// updates/ 空（目录已删，或删挂起幻影目录内零条目——Windows
    /// RemoveDirectory 已成功但名字仍可短暂枚举，断言条目而非目录存在性）。
    fn updates_dir_is_empty(exe: &std::path::Path) -> bool {
        match std::fs::read_dir(updates_dir(exe)) {
            Err(_) => true,
            Ok(rd) => rd.filter_map(|e| e.ok()).next().is_none(),
        }
    }

    /// meta 后写不变量 + 正常往返：zip 先于 meta 在场时 load=None（半截下载
    /// 不产生可装形态——「见 meta 必有 zip」）；meta 落盘后完整读回。
    #[test]
    fn pending_roundtrip_meta_last_invariant() {
        let dir = tmp_dir("pending-roundtrip");
        let exe = dir.join("nemesisbot.exe");
        std::fs::write(&exe, b"pe").unwrap();
        assert!(load_pending(&exe).is_none(), "无 meta = None");
        std::fs::create_dir_all(updates_dir(&exe)).unwrap();
        std::fs::write(pending_package_path(&exe, TARGET_ASSET), b"zip-bytes").unwrap();
        assert!(load_pending(&exe).is_none(), "只有包无 meta = None");
        save_pending(&exe, &sample_pending()).expect("save meta");
        let p = load_pending(&exe).expect("loaded");
        assert_eq!(p.release_tag, "v0.0.0-test");
        assert_eq!(p.target_commit, "0123456789abcdef0123456789abcdef01234567");
        assert_eq!(p.zip_sha256, sha256_hex(b"zip-bytes"));
        assert_eq!(p.size_bytes, 9);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 坏 meta（坏包宁可重下）→ None + 整清 updates/。
    #[test]
    fn pending_bad_meta_clears_updates_dir() {
        let dir = tmp_dir("pending-bad-meta");
        let exe = dir.join("nemesisbot.exe");
        std::fs::create_dir_all(updates_dir(&exe)).unwrap();
        std::fs::write(pending_package_path(&exe, TARGET_ASSET), b"zip").unwrap();
        std::fs::write(pending_meta_path(&exe), "{not json").unwrap();
        assert!(load_pending(&exe).is_none(), "坏 meta = None");
        assert!(updates_dir_is_empty(&exe), "坏 meta → updates/ 整清重来");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// sha 复验不匹配（下载后字节被改/包损坏）→ None + 整清，不给坏包安装机会。
    #[test]
    fn pending_sha_mismatch_clears_updates_dir() {
        let dir = tmp_dir("pending-sha");
        let exe = dir.join("nemesisbot.exe");
        std::fs::create_dir_all(updates_dir(&exe)).unwrap();
        std::fs::write(pending_package_path(&exe, TARGET_ASSET), b"corrupted").unwrap();
        save_pending(&exe, &sample_pending()).expect("save meta");
        assert!(load_pending(&exe).is_none(), "sha 不符 = None");
        assert!(updates_dir_is_empty(&exe), "sha 不符 → updates/ 整清重来");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// meta 字段被污染成合法 JSON + 合法 UTF-8 多字节（篡改/损坏形态）：
    /// sha 复验不匹配臂的短显日志不得 panic（旧实现字节 12 切片越界崩），
    /// 照常 None + 整清——损坏 → 诚实清理，不崩。
    #[test]
    fn pending_multibyte_meta_sha_mismatch_clears_no_panic() {
        let dir = tmp_dir("pending-multibyte");
        let exe = dir.join("nemesisbot.exe");
        std::fs::create_dir_all(updates_dir(&exe)).unwrap();
        std::fs::write(pending_package_path(&exe, TARGET_ASSET), b"zip").unwrap();
        let mut p = sample_pending();
        // 11 ASCII + 多字节：字节 12 恰落在字符中间——旧 `&s[..len().min(12)]` panic 点
        p.zip_sha256 = "aaaaaaaaaaa中文污染摘要字段".to_string();
        p.target_commit = "bbbbbbbbbbb污染目标提交哈希".to_string();
        save_pending(&exe, &p).expect("save meta");
        assert!(
            load_pending(&exe).is_none(),
            "污染 meta → sha 不匹配 = None（不 panic）"
        );
        assert!(updates_dir_is_empty(&exe), "污染 meta → updates/ 整清重来");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// meta 在 zip 不在（正常顺序见不到的异常现场）→ None + 整清。
    #[test]
    fn pending_meta_without_zip_clears_updates_dir() {
        let dir = tmp_dir("pending-no-zip");
        let exe = dir.join("nemesisbot.exe");
        std::fs::create_dir_all(updates_dir(&exe)).unwrap();
        save_pending(&exe, &sample_pending()).expect("save meta");
        assert!(load_pending(&exe).is_none(), "zip 缺失 = None");
        assert!(updates_dir_is_empty(&exe), "zip 缺失 → updates/ 整清");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// download 前置闸（离线可达）：estop 生效 = 拒绝（pending 未就绪时
    /// estop 闸是第一道——测试进程 exe 目录无 updates/，不触网）。
    #[tokio::test]
    // 整测试体持锁串行（updates/ 跨测试共享面，见 UPDATES_SHARED_LOCK 注）
    // ——跨 await 刻意为之（锁语义就是「整个测试独占」），非误用。
    #[allow(clippy::await_holding_lock)]
    async fn download_denied_by_estop() {
        let _shared_updates = UPDATES_SHARED_LOCK.lock().await;
        let estop = std::sync::Arc::new(nemesis_agent::estop::EstopState::new());
        estop.trigger();
        let m = manager_for(tmp_dir("dl-estop"), estop);
        let err = m.download("0123456", false).await.unwrap_err();
        assert!(err.contains("estop"), "estop 闸拒下载: {err}");
    }

    /// estop 生效 + pending 已就绪：download 必须拒绝——estop 闸在最前，
    /// 「pending 已就绪」幂等早退不得越闸（契约「下载段同受急停冻结」）。
    /// 共享 updates/ 面持锁串行 + 首尾清场（窗口最短化）。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn download_denied_by_estop_even_with_pending_ready() {
        let _shared = UPDATES_SHARED_LOCK.lock().await;
        let exe_path = std::env::current_exe().unwrap();
        clear_updates_dir(&exe_path);
        let dir = updates_dir(&exe_path);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(pending_package_path(&exe_path, TARGET_ASSET), b"zip-bytes").unwrap();
        save_pending(&exe_path, &sample_pending()).expect("save meta");
        let estop = std::sync::Arc::new(nemesis_agent::estop::EstopState::new());
        estop.trigger();
        let m = manager_for(tmp_dir("dl-estop-pending"), estop);
        let err = m.download("0123456", false).await.unwrap_err();
        assert!(
            err.contains("estop"),
            "estop 闸拒下载，pending 就绪也不例外: {err}"
        );
        assert!(
            load_pending(&exe_path).is_some(),
            "estop 拒绝不动 pending（释放急停后可直接装）"
        );
        clear_updates_dir(&exe_path);
        let _ = std::fs::remove_dir_all(&m.workspace);
    }

    // apply 全链路主体：Windows + Linux 同一份 cfg 编译体（Linux
    // 接入）；macOS/android 是桩（诚实拒，见下方 apply_refused_on_stub_platforms
    // _before_any_network）。闸序测试与被测函数同 cfg 域（漏 gate Linux
    // coverage 三连红，——教训保持）。
    #[cfg(any(windows, target_os = "linux"))]
    #[tokio::test]
    // 整测试体持锁串行（见 download_denied_by_estop 注）。
    #[allow(clippy::await_holding_lock)]
    async fn apply_denied_by_estop() {
        let _shared_updates = UPDATES_SHARED_LOCK.lock().await;
        let ws = tmp_dir("gate-estop");
        let estop = std::sync::Arc::new(nemesis_agent::estop::EstopState::new());
        estop.trigger();
        let m = manager_for(ws.clone(), estop);
        let err = m.apply("v1", "0123456", false, false).await.unwrap_err();
        assert!(err.contains("estop"), "estop 闸拒: {err}");
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[tokio::test]
    // 整测试体持锁串行（见 download_denied_by_estop 注）。
    #[allow(clippy::await_holding_lock)]
    async fn apply_denied_by_pending_journal() {
        let _shared_updates = UPDATES_SHARED_LOCK.lock().await;
        // 锚确定性：入口锚闸（BUG-5 ①）需已知指纹放行——本测的拒绝者是 journal 闸。
        let _anchor_guard = RuntimeAnchorGuard::new(
            "441e577bb0111d305f68fd83c96fd0e1e1c2ccb10f27c7a3dfdc00ff12ab3412".to_string(),
        );
        let ws = tmp_dir("gate-journal");
        save_journal(&ws, &journal("staging", "x", "y")).unwrap();
        let m = manager_for(
            ws.clone(),
            std::sync::Arc::new(nemesis_agent::estop::EstopState::new()),
        );
        let err = m.apply("v1", "0123456", false, false).await.unwrap_err();
        assert!(err.contains("未收口"), "journal 闸拒: {err}");
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// apply 失败反馈面（挂死修复）：Err 必须入案
    /// last_apply_error（status 投影面 + downgrade_denied 旗标）；第二次尝试
    /// 发起时先清旧错、失败再落新错——编排进行中 status 不残留上一轮失败
    /// （前端粘滞态解挂依据）。estop/journal 两闸离线可达，恰好覆盖记录流转。
    #[cfg(any(windows, target_os = "linux"))]
    #[tokio::test]
    // 整测试体持锁串行（见 download_denied_by_estop 注）。
    #[allow(clippy::await_holding_lock)]
    async fn apply_failure_recorded_and_replaced_by_next_attempt() {
        let _shared_updates = UPDATES_SHARED_LOCK.lock().await;
        // 锚确定性：入口锚闸（BUG-5 ①）需已知指纹放行——phase2 的拒绝者是 journal 闸。
        let _anchor_guard = RuntimeAnchorGuard::new(
            "441e577bb0111d305f68fd83c96fd0e1e1c2ccb10f27c7a3dfdc00ff12ab3412".to_string(),
        );
        let ws = tmp_dir("gate-apply-error");
        let estop = std::sync::Arc::new(nemesis_agent::estop::EstopState::new());
        estop.trigger();
        let m = manager_for(ws.clone(), estop.clone());
        let err = m.apply("v1", "0123456", false, false).await.unwrap_err();
        assert!(err.contains("estop"), "estop 闸拒: {err}");
        let rec = m.last_apply_error_snapshot().expect("失败必须入案");
        assert!(rec.message.contains("estop"), "{rec:?}");
        assert!(!rec.downgrade_denied, "estop 拒绝不是顺序判定类: {rec:?}");
        assert!(rec.at_ms > 0, "{rec:?}");

        // 第二次尝试（换 journal 闸）：发起清旧错 → 新失败改写记录。
        estop.release();
        save_journal(&ws, &journal("staging", "x", "y")).unwrap();
        let err2 = m.apply("v1", "0123456", false, false).await.unwrap_err();
        assert!(err2.contains("未收口"), "journal 闸拒: {err2}");
        let rec2 = m.last_apply_error_snapshot().expect("第二次失败也要入案");
        assert!(rec2.message.contains("未收口"), "{rec2:?}");
        assert!(!rec2.downgrade_denied, "{rec2:?}");
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// sequence_baseline_present：applied 副本在场性探测（首更形态=false 是
    /// 前端提前告知豁免语义的依据；只看存在性，权威判定在顺序闸）。
    #[test]
    fn sequence_baseline_present_tracks_applied_manifest_file() {
        let dir = tmp_dir("baseline-present");
        let exe = dir.join("nemesisbot.exe");
        std::fs::write(&exe, b"pe").unwrap();
        assert!(
            !sequence_baseline_present(&exe),
            "无 applied 副本 = false（存量安装首更形态）"
        );
        std::fs::write(applied_manifest_path(&exe), b"carrier").unwrap();
        assert!(sequence_baseline_present(&exe), "副本在场 = true");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 进程内单飞：flight 已被持有时 apply 诚实拒绝（estop 未触发、
    /// journal 干净——单飞闸是这一轮唯一的拒绝者）。
    ///
    /// 锚确定性：入口锚闸（BUG-5 ①，estop 之后、apply_inner 单飞闸之前）
    /// 需已知指纹放行——本测的拒绝者必须是单飞闸。
    #[cfg(any(windows, target_os = "linux"))]
    #[tokio::test]
    // 整测试体持锁串行（见 download_denied_by_estop 注）。
    #[allow(clippy::await_holding_lock)]
    async fn apply_rejected_when_singleflight_held() {
        let _shared_updates = UPDATES_SHARED_LOCK.lock().await;
        let _anchor_guard = RuntimeAnchorGuard::new(
            "441e577bb0111d305f68fd83c96fd0e1e1c2ccb10f27c7a3dfdc00ff12ab3412".to_string(),
        );
        let ws = tmp_dir("gate-singleflight");
        let m = manager_for(
            ws.clone(),
            std::sync::Arc::new(nemesis_agent::estop::EstopState::new()),
        );
        let held = m.flight.lock().await;
        let err = m.apply("v1", "0123456", false, false).await.unwrap_err();
        assert!(err.contains("已有自更新在进行"), "单飞闸拒: {err}");
        drop(held);
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// 平台闸（桩平台：macOS 留位 / Android APK 发行形态）：必须**先于一切
    /// 网络/磁盘动作**诚实拒绝——Android 文案点名 APK 通道（非「暂不支持」，
    /// 那是能力缺席不是形态错位）；macOS 文案「暂不支持」+ 手动替换指引。
    /// 本测试在 Windows/Linux 编译期消失（Linux 起接入全链路主
    /// 体），由对应桩平台的本地构建兜底执行。
    #[cfg(all(test, not(any(target_os = "windows", target_os = "linux"))))]
    #[tokio::test]
    async fn apply_refused_on_stub_platforms_before_any_network() {
        let ws = tmp_dir("gate-platform");
        // 故意放一个未收口 journal：平台闸必须排更前——若平台闸失效，
        // 这里会先撞 journal 错误信息，测试即红。
        save_journal(&ws, &journal("staging", "x", "y")).unwrap();
        let m = manager_for(
            ws.clone(),
            std::sync::Arc::new(nemesis_agent::estop::EstopState::new()),
        );
        let err = m.apply("v1", "0123456", false, false).await.unwrap_err();
        if TARGET_ASSET.is_empty() {
            assert!(err.contains("APK"), "Android 桩诚实指认 APK 通道: {err}");
        } else {
            assert!(
                err.contains("暂不支持"),
                "macOS 留位桩诚实拒（先于 journal/estop/网络）: {err}"
            );
        }
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// 验签负例矩阵在 apply 缝合处的映射钉：九态各构造一次，断言
    /// outcome_kind 全部给出非 Valid 的诚实档名（Valid-only 收口——除
    /// Valid 外任何态都必须映射到自己的名字而不是笼统「失败」，排障时
    /// 日志能直接区分被篡改/无签名/吊销/过期）。
    #[test]
    fn outcome_kind_maps_all_nine_states() {
        use nemesis_verify::verify::VerifyOutcome;
        let samples = [
            VerifyOutcome::Valid {
                signed_at: 0,
                key_fp: [0u8; 32],
                pubkey: [0u8; 65],
            },
            VerifyOutcome::NoSignature,
            VerifyOutcome::Tampered("t".into()),
            VerifyOutcome::SignatureInvalid,
            VerifyOutcome::UnsupportedVersion("v".into()),
            VerifyOutcome::Malformed("m".into()),
            VerifyOutcome::Untrusted,
            VerifyOutcome::Revoked {
                dim: nemesis_verify::RevDim::KeyFp,
                value: "x".into(),
                revoked_at: 0,
                reason: "r".into(),
            },
            VerifyOutcome::Expired("e".into()),
        ];
        let kinds: Vec<&str> = samples.iter().map(outcome_kind).collect();
        assert_eq!(
            kinds,
            [
                "Valid",
                "NoSignature",
                "Tampered",
                "SignatureInvalid",
                "UnsupportedVersion",
                "Malformed",
                "Untrusted",
                "Revoked",
                "Expired"
            ]
        );
    }

    // plugins 整包替换：绑定校验矩阵 + 安装舞步 + sweep 面

    fn manifest_with_plugins(table: &[(&str, &str)]) -> crate::selfupdate::UpdateManifest {
        crate::selfupdate::UpdateManifest {
            commit: "0123456789abcdef0123456789abcdef01234567".into(),
            sequence: 1,
            exe_sha256: format!("{:064x}", 0),
            built_at: "t".into(),
            plugins_sha256: table
                .iter()
                .map(|(n, s)| (n.to_string(), s.to_string()))
                .collect(),
        }
    }

    fn plugins_map(pairs: &[(&str, &[u8])]) -> std::collections::BTreeMap<String, Vec<u8>> {
        pairs
            .iter()
            .map(|(n, b)| (n.to_string(), b.to_vec()))
            .collect()
    }

    /// ②-b 绑定闸语义矩阵（「1. 可以加」）：空表 = 诚实降级 Ok；
    /// 集合差异（数量不等 / 名单不同）= 拒；摘要失配 = 拒；全链大小写不
    /// 敏感（CI 侧 sha256sum 小写 / 手写大写清单同命中）。
    #[test]
    fn plugins_binding_matrix() {
        // 空绑定 + 包内有插件 = 降级 Ok（旧 CI 包 / 无插件包形态）。
        let m = manifest_with_plugins(&[]);
        assert!(
            verify_plugins_binding_map(&m, &plugins_map(&[("a.dll", b"x")])).is_ok(),
            "空表 = 无绑定语义，诚实降级"
        );
        // 数量不等（清单 2 / 包 1）= 拒，错误点名缺失与多出。
        let m =
            manifest_with_plugins(&[("a.dll", &sha256_hex(b"1")), ("b.dll", &sha256_hex(b"2"))]);
        let err = verify_plugins_binding_map(&m, &plugins_map(&[("a.dll", b"1")]))
            .expect_err("集合不一致必拒");
        assert!(err.contains("集合"), "指认集合不一致: {err}");
        // 数量相等、名单不同 = 拒（缺清单绑定项）。
        let m = manifest_with_plugins(&[("b.dll", &sha256_hex(b"2"))]);
        let err = verify_plugins_binding_map(&m, &plugins_map(&[("a.dll", b"1")]))
            .expect_err("名单不同必拒");
        assert!(err.contains("缺清单绑定"), "点名缺失文件: {err}");
        // 摘要不匹配 = 拒（完整性问题）。
        let m = manifest_with_plugins(&[("a.dll", &sha256_hex(b"good"))]);
        let err = verify_plugins_binding_map(&m, &plugins_map(&[("a.dll", b"evil")]))
            .expect_err("摘要失配必拒");
        assert!(err.contains("摘要不匹配"), "指认完整性问题: {err}");
        // 大小写不敏感：大写文件名 + 大写摘要清单 vs 包内小写字节 = Ok。
        let m = manifest_with_plugins(&[("A.DLL", &sha256_hex(b"payload").to_uppercase())]);
        assert!(
            verify_plugins_binding_map(&m, &plugins_map(&[("a.dll", b"payload")])).is_ok(),
            "hex 与文件名全归一"
        );
        // 正例：精确匹配 = Ok。
        let m = manifest_with_plugins(&[("a.dll", &sha256_hex(b"payload"))]);
        assert!(verify_plugins_binding_map(&m, &plugins_map(&[("a.dll", b"payload")])).is_ok(),);
    }

    /// 清单 plugins_sha256 字段级校验（签名后仍拒垃圾）：文件名空/绝对路径/
    /// 反斜杠/逃逸/嵌套 + 摘要非 64 hex，全部诚实拒绝且点名 plugins_sha256。
    #[test]
    fn manifest_plugins_sha256_field_validation() {
        let kh = nemesis_verify::keygen::generate().unwrap();
        let anchors = vec![kh.root_anchor_fingerprint()];
        let good = sha256_hex(b"x");
        let cases = [
            ("空文件名", serde_json::json!({"": good})),
            ("绝对路径名", serde_json::json!({"/abs.dll": good})),
            ("反斜杠名", serde_json::json!({"a\\b.dll": good})),
            ("逃逸名", serde_json::json!({"../x.dll": good})),
            ("嵌套名", serde_json::json!({"sub/x.dll": good})),
            ("短摘要", serde_json::json!({"a.dll": "abc123"})),
        ];
        for (tag, table) in cases {
            let json = serde_json::json!({
                "commit": "0123456789abcdef0123456789abcdef01234567",
                "sequence": 1,
                "exe_sha256": format!("{:064x}", 0),
                "built_at": "t",
                "plugins_sha256": table,
            });
            let body = serde_json::to_vec(&json).unwrap();
            let carrier = nemesis_verify::verify::sign_content_v4(
                &body,
                &kh.leaf_sk,
                now_secs(),
                &kh.chain(),
                None,
            )
            .unwrap();
            let err = verify_and_parse_manifest(&carrier, &anchors, now_secs() + 60)
                .expect_err(&format!("{tag} 必拒"));
            assert!(
                err.contains("plugins_sha256"),
                "{tag}: 错误须点名字段: {err}"
            );
        }
    }

    /// 安装舞步（「2. 可以」）：new_dir 全集先写 + 同名让位进
    /// backup + 只同名覆盖不删（用户自装插件不受伤）。
    #[test]
    fn install_plugins_files_replaces_and_preserves_extras() {
        let dir = tmp_dir("install-plugins");
        let plugins = dir.join("plugins");
        let backup = dir.join("plugins.old-1");
        let new = dir.join("plugins.new-1");
        std::fs::create_dir_all(&plugins).unwrap();
        std::fs::write(plugins.join("a.dll"), b"old-a").unwrap();
        std::fs::write(plugins.join("keep.dll"), b"user-keep").unwrap();
        let files = std::collections::BTreeMap::from([
            ("a.dll".to_string(), b"new-a".to_vec()),
            ("c.dll".to_string(), b"new-c".to_vec()),
        ]);
        let replaced =
            super::super::install_plugins_files(&plugins, &backup, &new, &files).expect("install");
        assert_eq!(replaced, 2, "replaced = 同名让位数 + 新装数（全集）");
        assert_eq!(
            std::fs::read(plugins.join("a.dll")).unwrap(),
            b"new-a",
            "同名覆盖"
        );
        assert_eq!(
            std::fs::read(plugins.join("keep.dll")).unwrap(),
            b"user-keep",
            "用户自装插件不在包内 = 不动"
        );
        assert_eq!(
            std::fs::read(plugins.join("c.dll")).unwrap(),
            b"new-c",
            "新装落位"
        );
        assert_eq!(
            std::fs::read(backup.join("a.dll")).unwrap(),
            b"old-a",
            "旧版让位进 backup（回滚原料）"
        );
        assert_eq!(
            std::fs::read(new.join("a.dll")).unwrap(),
            b"new-a",
            "new_dir 全集副本（回滚 new-only 清理名单）"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 同名**目录**冲突预检（目录面）：包内平面文件撞既有目录 =
    /// 诚实拒绝，用户目录原地不动、backup 不创建（预检先于任何落盘）。
    /// 不拒的后果：目录被让位进 backup，回滚名单只认文件、收尾整删 backup
    /// = 用户自装内容永久丢失。
    #[test]
    fn install_plugins_files_rejects_directory_collision() {
        let dir = tmp_dir("install-plugins-dircoll");
        let plugins = dir.join("plugins");
        let backup = dir.join("plugins.old-1");
        let new = dir.join("plugins.new-1");
        let user_dir = plugins.join("a.dll");
        std::fs::create_dir_all(&user_dir).unwrap();
        std::fs::write(user_dir.join("user-data.txt"), b"keep").unwrap();
        let files = std::collections::BTreeMap::from([("a.dll".to_string(), b"new-a".to_vec())]);
        let err = super::super::install_plugins_files(&plugins, &backup, &new, &files)
            .expect_err("目录冲突必须拒");
        assert!(err.contains("目录"), "错误须点名目录冲突: {err}");
        assert!(
            user_dir.join("user-data.txt").exists(),
            "用户目录原地不动（未被让位）"
        );
        assert!(!backup.exists(), "预检失败 = backup 不创建（先于任何落盘）");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// sweep 扩展面：plugins.staging 双前缀目录清除；**裸 plugins 真实目录
    /// 永不在清扫面**（前缀排除裸名——真插件目录沾清扫面 = 生产事故）。
    #[test]
    fn sweep_stale_staging_removes_plugins_dirs_spares_real_plugins() {
        let ws = tmp_dir("sweep-plugins");
        let exe = ws.join("nemesisbot.exe");
        std::fs::write(&exe, b"running").unwrap();
        let real = ws.join("plugins");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("keep.dll"), b"real").unwrap();
        let stale_old = ws.join(format!("plugins.old-{}", std::process::id() + 1));
        let stale_new = ws.join(format!("plugins.new-{}", std::process::id() + 2));
        for d in [&stale_old, &stale_new] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join("x.dll"), b"x").unwrap();
        }
        let removed = super::super::sweep_stale_staging(&exe);
        assert_eq!(removed, 2, "两个 plugins staging 目录清除");
        assert!(!stale_old.exists() && !stale_new.exists());
        assert!(
            real.join("keep.dll").exists(),
            "裸 plugins 真实目录不在清扫面"
        );
        let _ = std::fs::remove_dir_all(&ws);
    }

    // 完整性检查：纯分类器（hand-build 清单）+ 签名基线全链
    //（save_applied_manifest → integrity_snapshot_at）。判定语义：ok /
    // mismatch / missing / unreadable（逐文件）+ ok / mismatch / no_baseline /
    // baseline_error（总判定）；extra_files 信息性收集不定罪。

    /// hand-build 清单（纯分类器用——不经验签，直接喂分类器）。
    fn manifest_for(exe_bytes: &[u8], plugins: &[(&str, &[u8])]) -> UpdateManifest {
        UpdateManifest {
            commit: "0123456789abcdef0123456789abcdef01234567".to_string(),
            sequence: 7,
            exe_sha256: sha256_hex(exe_bytes),
            plugins_sha256: plugins
                .iter()
                .map(|(n, b)| (n.to_string(), sha256_hex(b)))
                .collect(),
            built_at: "2026-10-30T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn integrity_classifier_all_ok() {
        let dir = tmp_dir("integrity-ok");
        let exe = dir.join("nemesisbot.exe");
        std::fs::write(&exe, b"exe-bytes").unwrap();
        std::fs::create_dir_all(dir.join("plugins")).unwrap();
        std::fs::write(dir.join("plugins/a.dll"), b"plug-a").unwrap();
        let m = manifest_for(b"exe-bytes", &[("a.dll", b"plug-a")]);
        let r = super::super::integrity_report_from_manifest(&exe, &m);
        assert_eq!(r.verdict, IntegrityVerdict::Ok);
        assert_eq!(r.baseline_commit, m.commit);
        assert_eq!(r.baseline_sequence, 7);
        assert_eq!(r.files.len(), 2, "exe + a.dll 两条目");
        assert!(
            r.files
                .iter()
                .all(|f| f.verdict == IntegrityFileVerdict::Ok),
            "全绿：{:?}",
            r.files
        );
        assert!(r.extra_files.is_empty(), "无多余文件: {:?}", r.extra_files);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn integrity_classifier_tampered_and_missing() {
        let dir = tmp_dir("integrity-damage");
        let exe = dir.join("nemesisbot.exe");
        std::fs::write(&exe, b"exe-bytes").unwrap();
        std::fs::create_dir_all(dir.join("plugins")).unwrap();
        std::fs::write(dir.join("plugins/a.dll"), b"plug-a").unwrap();
        // b.dll 盘上字节 ≠ 清单绑定；c.dll 清单绑定但盘上缺席。
        std::fs::write(dir.join("plugins/b.dll"), b"plug-b-TAMPERED").unwrap();
        let m = manifest_for(
            b"exe-bytes",
            &[
                ("a.dll", b"plug-a"),
                ("b.dll", b"plug-b-original"),
                ("c.dll", b"plug-c"),
            ],
        );
        let r = super::super::integrity_report_from_manifest(&exe, &m);
        assert_eq!(r.verdict, IntegrityVerdict::Mismatch);
        let find = |n: &str| r.files.iter().find(|f| f.name == n).expect(n);
        assert_eq!(find("nemesisbot.exe").verdict, IntegrityFileVerdict::Ok);
        assert_eq!(find("a.dll").verdict, IntegrityFileVerdict::Ok);
        let b = find("b.dll");
        assert_eq!(b.verdict, IntegrityFileVerdict::Mismatch);
        assert!(
            !b.actual_sha256.is_empty(),
            "摘要不匹配但字节读到了：实际值照报（人读比对现场）: {:?}",
            b
        );
        assert_eq!(find("c.dll").verdict, IntegrityFileVerdict::Missing);
        assert!(
            r.note.contains("强制更新"),
            "修复指引点名强制更新: {}",
            r.note
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn integrity_classifier_extra_files_informational() {
        let dir = tmp_dir("integrity-extra");
        let exe = dir.join("nemesisbot.exe");
        std::fs::write(&exe, b"exe-bytes").unwrap();
        std::fs::create_dir_all(dir.join("plugins")).unwrap();
        std::fs::write(dir.join("plugins/a.dll"), b"plug-a").unwrap();
        std::fs::write(dir.join("plugins/user_extra.dll"), b"user-installed").unwrap();
        let m = manifest_for(b"exe-bytes", &[("a.dll", b"plug-a")]);
        let r = super::super::integrity_report_from_manifest(&exe, &m);
        assert_eq!(
            r.verdict,
            IntegrityVerdict::Ok,
            "用户自装插件不定罪（install_plugins_files 只同名覆盖不删既有的镜像语义）"
        );
        assert_eq!(r.extra_files, vec!["user_extra.dll".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn integrity_classifier_exe_mismatch_reports_actual() {
        let dir = tmp_dir("integrity-exe");
        let exe = dir.join("nemesisbot.exe");
        // 清单绑定原始字节，盘上是篡改字节 → exe 条目 Mismatch 且实际值照报。
        std::fs::write(&exe, b"tampered-exe").unwrap();
        let m = manifest_for(b"original-exe", &[]);
        let r = super::super::integrity_report_from_manifest(&exe, &m);
        assert_eq!(r.verdict, IntegrityVerdict::Mismatch);
        assert_eq!(r.files.len(), 1);
        assert_eq!(r.files[0].verdict, IntegrityFileVerdict::Mismatch);
        assert_eq!(r.files[0].actual_sha256, sha256_hex(b"tampered-exe"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 签名基线夹具：写 exe + plugins/x.dll + 签名清单落 applied 副本。
    /// 返回测试锚集（integrity_snapshot_at 锚穿参注入——不碰 builtin，
    /// 免进程级 env 竞态）。验签时刻 +60s 避开证书 not-before 边界。
    fn write_signed_baseline(exe: &Path, exe_bytes: &[u8], plugin_bytes: &[u8]) -> Vec<[u8; 32]> {
        std::fs::write(exe, exe_bytes).unwrap();
        std::fs::create_dir_all(exe.parent().unwrap().join("plugins")).unwrap();
        std::fs::write(exe.parent().unwrap().join("plugins/x.dll"), plugin_bytes).unwrap();
        let json = serde_json::json!({
            "commit": "0123456789abcdef0123456789abcdef01234567",
            "sequence": 7,
            "exe_sha256": sha256_hex(exe_bytes),
            "built_at": "2026-10-30T00:00:00Z",
            "plugins_sha256": {"x.dll": sha256_hex(plugin_bytes)}
        });
        let (carrier, anchors) = sign_manifest(&json, now_secs());
        super::super::save_applied_manifest(exe, &carrier, &anchors, now_secs() + 60)
            .expect("applied 副本落盘");
        anchors
    }

    #[test]
    fn integrity_snapshot_baseline_ok() {
        let dir = tmp_dir("integrity-snap-ok");
        let exe = dir.join("nemesisbot.exe");
        let anchors = write_signed_baseline(&exe, b"exe-signed", b"plug-signed");
        let r = super::super::integrity_snapshot_at(&exe, &anchors);
        assert_eq!(r.verdict, IntegrityVerdict::Ok, "{}", r.note);
        assert_eq!(
            r.baseline_commit,
            "0123456789abcdef0123456789abcdef01234567"
        );
        assert_eq!(r.baseline_sequence, 7);
        assert!(
            r.files
                .iter()
                .all(|f| f.verdict == IntegrityFileVerdict::Ok),
            "盘上布局与基线一致：{:?}",
            r.files
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn integrity_snapshot_tampered_plugin_reports_mismatch() {
        let dir = tmp_dir("integrity-snap-tamper");
        let exe = dir.join("nemesisbot.exe");
        let anchors = write_signed_baseline(&exe, b"exe-signed", b"plug-signed");
        // 基线落盘后篡改插件 → 总判定 Mismatch + 修复指引。
        std::fs::write(dir.join("plugins/x.dll"), b"plug-TAMPERED").unwrap();
        let r = super::super::integrity_snapshot_at(&exe, &anchors);
        assert_eq!(r.verdict, IntegrityVerdict::Mismatch);
        assert!(r.note.contains("强制更新"), "{}", r.note);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn integrity_snapshot_no_baseline_honest() {
        let dir = tmp_dir("integrity-snap-none");
        let exe = dir.join("nemesisbot.exe");
        std::fs::write(&exe, b"manual-install").unwrap();
        let r = super::super::integrity_snapshot_at(&exe, &[[0u8; 32]; 0]);
        assert_eq!(r.verdict, IntegrityVerdict::NoBaseline);
        assert!(r.files.is_empty() && r.extra_files.is_empty());
        assert!(
            r.note.contains("无已验签基线") && r.note.contains("强制更新"),
            "诚实说明基线缺席 + 指路强制更新: {}",
            r.note
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn integrity_snapshot_corrupted_baseline_error() {
        let dir = tmp_dir("integrity-snap-corrupt");
        let exe = dir.join("nemesisbot.exe");
        std::fs::write(&exe, b"exe-signed").unwrap();
        std::fs::write(dir.join("applied_manifest.json"), b"garbage-not-a-carrier").unwrap();
        let r = super::super::integrity_snapshot_at(&exe, &[[0u8; 32]; 0]);
        assert_eq!(r.verdict, IntegrityVerdict::BaselineError);
        assert!(r.note.contains("强制更新"), "{}", r.note);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── 第三批次：诚实报错臂 / 副本写入链 / 舞步失败臂 / manager 观测面 ──

    /// clear_journal 三臂：在册删除 / 本就不在（NotFound=成功）/ 删除失败
    ///（journal 路径是目录 → PermissionDenied → false）。
    #[test]
    fn clear_journal_three_outcomes() {
        let ws = tmp_dir("clear-journal");
        std::fs::create_dir_all(ws.join("state")).unwrap();
        assert!(clear_journal(&ws), "无 journal = 已不在");
        save_journal(&ws, &journal("staging", "x", "y")).unwrap();
        assert!(clear_journal(&ws), "在册删除 = true");
        std::fs::create_dir_all(journal_path(&ws)).unwrap();
        assert!(!clear_journal(&ws), "目录占据 = 删除失败 = false");
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// clear_journal_logged：失败时走 warn 分支（boot 收口等无审计路径用）。
    #[test]
    fn clear_journal_logged_survives_failure() {
        let ws = tmp_dir("clear-journal-logged");
        std::fs::create_dir_all(journal_path(&ws)).unwrap(); // 目录占据 → 删除失败
        super::super::clear_journal_logged(&ws); // 不得 panic（warn 分支）
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// version.txt 的 Commit 行带非法 sha（非 hex）→ 落空继续，不误取。
    #[test]
    fn version_txt_invalid_commit_line_falls_through() {
        assert_eq!(
            extract_commit_from_version_txt("Commit : zzzz\nCommit : 0123456789abcdef\n"),
            Some("0123456789abcdef".to_string()),
            "前一行落空，后一行命中"
        );
        assert_eq!(
            extract_commit_from_version_txt("Commit : abc\n"),
            None,
            "过短 sha 落空"
        );
    }

    /// 待装包 .part 中转名推导（zip / tar.gz 双资产形态）——与正式名同目录。
    #[test]
    fn pending_part_path_derivation() {
        let exe = Path::new("nemesisbot.exe");
        let expect = |asset: &str| {
            updates_dir(exe).join(format!(
                "pending.{}.part",
                asset.strip_prefix("nightly-").unwrap_or(asset)
            ))
        };
        assert_eq!(
            super::super::pending_package_part_path(exe, "nightly-windows.zip"),
            expect("nightly-windows.zip"),
            "zip 资产 → pending.windows.zip.part"
        );
        assert_eq!(
            super::super::pending_package_part_path(exe, "nightly-linux.tar.gz"),
            expect("nightly-linux.tar.gz"),
            "tar.gz 资产 → pending.linux.tar.gz.part"
        );
    }

    /// load_pending 完整性复验失败矩阵：包体读取失败（目录伪装包体）→
    /// sha256 打不开 → 整清 + None。
    #[test]
    fn pending_package_unreadable_clears_updates_dir() {
        let dir = tmp_dir("pending-unreadable");
        let exe = dir.join("nemesisbot.exe");
        std::fs::write(&exe, b"pe").unwrap();
        let pending = sample_pending();
        std::fs::create_dir_all(updates_dir(&exe)).unwrap();
        std::fs::create_dir_all(pending_package_path(&exe, &pending.asset)).unwrap();
        save_pending(&exe, &pending).unwrap();
        assert!(
            load_pending(&exe).is_none(),
            "包体不可读 = 复验失败 = 整清 + None"
        );
        assert!(updates_dir_is_empty(&exe), "updates/ 已整清");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// load_pending：meta 在场但包体缺席（异常现场）→ 整清 + None。
    #[test]
    fn pending_meta_without_package_file_clears() {
        let dir = tmp_dir("pending-no-pkg");
        let exe = dir.join("nemesisbot.exe");
        std::fs::write(&exe, b"pe").unwrap();
        let mut pending = sample_pending();
        pending.asset = "ghost.zip".to_string(); // 与包体名错位
        save_pending(&exe, &pending).unwrap();
        assert!(load_pending(&exe).is_none(), "meta 在包不在 = 异常现场");
        assert!(updates_dir_is_empty(&exe), "整清兜底");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// journal → applied 副本写入链：空清单（旧 journal）= 无事；空锚集 =
    /// 诚实跳过；坏 base64 = Err；合法载体 = 落盘（写前再验签）。
    #[test]
    fn applied_manifest_from_journal_all_arms() {
        use base64::Engine as _;
        let dir = tmp_dir("applied-journal");
        let exe = dir.join("nemesisbot.exe");
        std::fs::write(&exe, b"pe").unwrap();

        let empty_j = journal("restarting", "x", "y");
        super::super::write_applied_manifest_from_journal(&exe, &empty_j, &[[0u8; 32]])
            .expect("空清单 = Ok");
        assert!(!applied_manifest_path(&exe).exists(), "无事不落盘");

        let (carrier, anchors) = sign_manifest(&sample_manifest_json(), now_secs());
        let mut j = journal("restarting", "x", "y");
        j.target_manifest = base64::engine::general_purpose::STANDARD.encode(&carrier);
        super::super::write_applied_manifest_from_journal(&exe, &j, &[]).expect("空锚 = Ok");
        assert!(!applied_manifest_path(&exe).exists(), "空锚不落盘");

        let mut bad = journal("restarting", "x", "y");
        bad.target_manifest = "!!not-base64!!".to_string();
        let err = super::super::write_applied_manifest_from_journal(&exe, &bad, &anchors)
            .expect_err("坏 base64 必须报错");
        assert!(err.contains("base64"), "{err}");

        super::super::write_applied_manifest_from_journal(&exe, &j, &anchors)
            .expect("合法载体落盘");
        assert_eq!(
            load_applied_sequence(&exe, &anchors, now_secs() + 120),
            Some(42),
            "applied 副本读回 sequence"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 完整性报告：exe 本体不可读（路径缺席）= Unreadable；插件条目是
    /// 目录（sha256 打不开）= Unreadable；目录条目不算 extra_files。
    #[test]
    fn integrity_report_unreadable_and_dir_entry_arms() {
        let dir = tmp_dir("integrity-unreadable");
        let exe = dir.join("nemesisbot.exe");
        let m = crate::selfupdate::UpdateManifest {
            commit: "0123456789abcdef0123456789abcdef01234567".into(),
            sequence: 1,
            exe_sha256: sha256_hex(b"pe"),
            built_at: "t".into(),
            plugins_sha256: std::collections::BTreeMap::from([(
                "plug.dll".to_string(),
                sha256_hex(b"plug"),
            )]),
        };
        std::fs::create_dir_all(dir.join("plugins").join("plug.dll")).unwrap(); // 插件位是目录
        std::fs::create_dir_all(dir.join("plugins").join("subdir")).unwrap(); // 目录不算 extra
        std::fs::write(dir.join("plugins").join("user_extra.dll"), b"x").unwrap();
        let r = super::super::integrity_report_from_manifest(&exe, &m);
        assert_eq!(r.verdict, IntegrityVerdict::Mismatch);
        let exe_row = r.files.iter().find(|f| f.name == "nemesisbot.exe").unwrap();
        assert_eq!(
            exe_row.verdict,
            IntegrityFileVerdict::Unreadable,
            "exe 缺席 = Unreadable"
        );
        let plug_row = r.files.iter().find(|f| f.name == "plug.dll").unwrap();
        assert_eq!(
            plug_row.verdict,
            IntegrityFileVerdict::Unreadable,
            "插件位是目录 = 读取失败"
        );
        assert!(
            !r.extra_files.iter().any(|n| n == "subdir"),
            "目录条目不算 extra（只收平面文件）: {:?}",
            r.extra_files
        );
        assert!(r.extra_files.contains(&"user_extra.dll".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// applied 基线在场但读取失败（基线位是目录）= BaselineError 读取臂。
    #[test]
    fn integrity_snapshot_baseline_unreadable() {
        let dir = tmp_dir("integrity-baseline-dir");
        let exe = dir.join("nemesisbot.exe");
        std::fs::write(&exe, b"pe").unwrap();
        std::fs::create_dir_all(applied_manifest_path(&exe)).unwrap();
        let r = super::super::integrity_snapshot_at(&exe, &[[0u8; 32]; 1]);
        assert_eq!(r.verdict, IntegrityVerdict::BaselineError);
        assert!(r.note.contains("读取失败"), "{}", r.note);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// recover_on_boot 包装层：current_exe 注入 + journal 缺席 = none。
    #[test]
    fn recover_on_boot_wrapper_no_journal() {
        let ws = tmp_dir("boot-wrapper");
        let r = recover_on_boot(&ws, "0123456789abcdef");
        assert_eq!(r.action, "none");
        assert!(r.detail.is_empty());
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// env 接力棒：WAIT_PID 在场且 pid 已死 → 立即放行继续（等旧进程退场的
    /// 成功臂；env 为进程全局，测试内设置后立即清除）。
    #[test]
    fn boot_wait_pid_env_with_dead_pid_continues() {
        let _guard = super::WAIT_PID_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let ws = tmp_dir("boot-wait-env");
        // SAFETY: 持 WAIT_PID_ENV_LOCK 串行操作测试私有 env 键，退出前还原。
        unsafe {
            std::env::set_var("NEMESISBOT_SELFUPDATE_WAIT_PID", "4000000000");
        }
        let r = recover_on_boot_in(&ws, "0123456789abcdef", &ws.join("nb.exe"));
        unsafe {
            std::env::remove_var("NEMESISBOT_SELFUPDATE_WAIT_PID");
        }
        assert_eq!(r.action, "none", "死 pid 放行后 journal 缺席 = none");
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// update_success 收口：journal 携带坏清单载体 → 写副本失败 warn 但
    /// 收口继续（诚实边界：副本缺失 = 下次 apply 走 Unknown 拒）。
    #[test]
    fn boot_success_with_bad_manifest_carrier_still_succeeds() {
        let ws = tmp_dir("boot-bad-manifest");
        let dir = tmp_dir("boot-bad-manifest-exe");
        let exe = dir.join("nemesisbot.exe");
        std::fs::write(&exe, b"pe").unwrap();
        let mut j = journal("restarting", "0123456789abcdef", "nonexistent-old-path");
        j.target_manifest = "!!bad!!".to_string();
        save_journal(&ws, &j).unwrap();
        let r = recover_on_boot_in(&ws, "0123456789abcdef", &exe);
        assert_eq!(r.action, "update_success", "副本写失败不阻塞收口: {:?}", r);
        assert!(load_journal(&ws).is_none(), "journal 已清");
        let _ = std::fs::remove_dir_all(&ws);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Windows 舞步失败臂：让位目标（`.failed` 位）被目录占据 →
    /// rename(exe → .failed) 撞已存在目录 → Err 且现场原样保留。
    #[cfg(windows)]
    #[test]
    fn rollback_windows_dance_failed_slot_occupied_errors() {
        let dir = tmp_dir("rb-failed-occupied");
        let target = dir.join("nemesisbot.exe");
        std::fs::write(&target, b"running").unwrap();
        let old = dir.join("nemesisbot.old");
        std::fs::write(&old, b"old-bytes").unwrap();
        std::fs::create_dir_all(dir.join("nemesisbot.failed")).unwrap();
        let err = super::super::rollback_old_exe_to(old.to_str().unwrap(), &target)
            .expect_err("让位失败必须 Err");
        assert!(err.contains("让位失败"), "{err}");
        assert!(target.exists() && old.exists(), "现场原样保留");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 目标位缺席（target 不存在）→ 单步 rename 直通 Ok（Windows 回落臂 /
    /// 非 Windows 主体臂，同一份代码）。
    #[test]
    fn rollback_plain_rename_when_target_absent() {
        let dir = tmp_dir("rb-target-absent");
        let target = dir.join("fresh-nemesisbot.exe");
        let old = dir.join("nemesisbot.old");
        std::fs::write(&old, b"old").unwrap();
        let ok =
            super::super::rollback_old_exe_to(old.to_str().unwrap(), &target).expect("单步回滚");
        assert!(ok.contains("已回滚"), "{ok}");
        assert!(target.exists() && !old.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 目标位父目录缺席 → rename 必败 → 残留 .old 诚实报错。
    #[test]
    fn rollback_plain_rename_failure_keeps_old() {
        let dir = tmp_dir("rb-rename-fail");
        let old = dir.join("nemesisbot.old");
        std::fs::write(&old, b"old").unwrap();
        let target = dir.join("missing-sub").join("nemesisbot.exe"); // 父目录不存在
        let err = super::super::rollback_old_exe_to(old.to_str().unwrap(), &target)
            .expect_err("父目录缺席 rename 必败");
        assert!(err.contains("残留 .old"), "{err}");
        assert!(old.exists(), "失败现场保留");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// rollback_update 单侧失败（exe Ok noop + plugins Err）→ Err 透传
    ///（不吞 plugins 失败——boot 收口据 Err 保 journal 等下次重试）。
    #[test]
    fn rollback_update_plugins_side_error_surfaces() {
        let dir = tmp_dir("rb-plug-err");
        let exe = dir.join("nemesisbot.exe");
        std::fs::write(&exe, b"pe").unwrap();
        let mut j = journal("restarting", "x", "nonexistent-old-path"); // exe noop
        j.plugins_backup_dir = dir.join("back").join("plugins.old-2").display().to_string();
        j.plugins_new_dir = dir.join("back").join("plugins.new-2").display().to_string();
        std::fs::create_dir_all(dir.join("back")).unwrap();
        std::fs::write(&j.plugins_backup_dir, b"file-not-dir").unwrap(); // legacy read_dir 必败
        let err = super::super::rollback_update(&j, &exe).expect_err("plugins 失败上抛");
        assert!(
            err.contains("备份目录读取失败") || err.contains("plugins"),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// plugins staging 三路径形态：真实目录在根 + 让位/新件双目录在 back/
    /// 抽屉（PID 后缀去固定化）。
    #[test]
    fn plugins_staging_paths_shape() {
        let dir = tmp_dir("plug-paths");
        let exe = dir.join("nemesisbot.exe");
        let (real, backup, new) = super::super::plugins_staging_paths(&exe);
        assert_eq!(real, dir.join("plugins"), "真实插件目录在安装根");
        let pid = std::process::id();
        assert_eq!(backup, dir.join("back").join(format!("plugins.old-{pid}")));
        assert_eq!(new, dir.join("back").join(format!("plugins.new-{pid}")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// install_plugins_files 让位失败臂：backup 目标位被目录占据 →
    /// rename(existing → backup) 必败 → Err，既有文件未受损。
    #[test]
    fn install_plugins_files_backup_slot_occupied_errors() {
        let dir = tmp_dir("plug-backup-occupied");
        let plugins = dir.join("plugins");
        let backup = dir.join("back").join("plugins.old-x");
        let new = dir.join("back").join("plugins.new-x");
        std::fs::create_dir_all(&plugins).unwrap();
        std::fs::write(plugins.join("a.dll"), b"old-a").unwrap();
        std::fs::create_dir_all(&backup).unwrap();
        std::fs::create_dir_all(backup.join("a.dll")).unwrap(); // 让位目标位是目录
        let err = super::super::install_plugins_files(
            &plugins,
            &backup,
            &new,
            &std::collections::BTreeMap::from([("a.dll".to_string(), b"new-a".to_vec())]),
        )
        .expect_err("让位失败必须 Err");
        assert!(err.contains("让位失败"), "{err}");
        assert_eq!(
            std::fs::read(plugins.join("a.dll")).unwrap(),
            b"old-a",
            "既有文件未受损"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// remove_loaded_file：让位目标（`.failed-{pid}` 位）被目录占据 →
    /// rename 失败 → Err 上抛。
    #[test]
    fn remove_loaded_file_sidecar_slot_occupied_errors() {
        let dir = tmp_dir("remove-loaded-fail");
        let target = dir.join("plug.dll");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("inner.bin"), b"x").unwrap(); // 非空目录：remove_file 必败（非 NotFound）→ 走让位臂
        let pid = std::process::id();
        let sidecar = dir.join(format!("plug.dll.failed-{pid}"));
        std::fs::create_dir_all(&sidecar).unwrap();
        std::fs::write(sidecar.join("occupied.bin"), b"x").unwrap(); // 非空目录占据：dir→dir 替换必败
        let err = super::super::remove_loaded_file(&target).expect_err("让位失败上抛");
        assert!(err.contains("让位失败"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 清单驱动回滚：new_install 条目在 plugins/ 在场 → 删除归零；全部
    /// 条目收敛后重入 = noop 文案。
    #[test]
    fn rollback_plugins_manifest_new_install_removal() {
        let dir = tmp_dir("plug-manifest-new");
        let plugins = dir.join("plugins");
        let backup = dir.join("back").join("plugins.old-3");
        let new = dir.join("back").join("plugins.new-3");
        std::fs::create_dir_all(&plugins).unwrap();
        std::fs::write(plugins.join("fresh.dll"), b"new-install").unwrap();
        let manifest = vec![PluginsFileEntry {
            name: "fresh.dll".to_string(),
            new_install: true,
        }];
        let detail = super::super::rollback_plugins_to(
            backup.to_str().unwrap(),
            new.to_str().unwrap(),
            &manifest,
            &plugins,
        )
        .expect("新装清理成功");
        assert!(detail.contains("清理新装 1"), "{detail}");
        assert!(!plugins.join("fresh.dll").exists(), "新装文件已删除归零");
        let detail2 = super::super::rollback_plugins_to(
            backup.to_str().unwrap(),
            new.to_str().unwrap(),
            &manifest,
            &plugins,
        )
        .expect("重入幂等");
        assert!(detail2.starts_with("rollback_plugins_noop"), "{detail2}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 旧 journal 保守回滚：dst 在场（替换形态）先让位再归位；new staging
    /// 一并清理；backup 缺席重入 = noop 文案（保守模式）。
    #[test]
    fn rollback_plugins_legacy_dst_present_and_noop_arms() {
        let dir = tmp_dir("plug-legacy");
        let plugins = dir.join("plugins");
        let backup = dir.join("back").join("plugins.old-4");
        let new = dir.join("back").join("plugins.new-4");
        std::fs::create_dir_all(&plugins).unwrap();
        std::fs::create_dir_all(&backup).unwrap();
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(backup.join("old.dll"), b"backup").unwrap();
        std::fs::write(plugins.join("old.dll"), b"current").unwrap(); // dst 在场 → 让位臂
        std::fs::write(new.join("stale.bin"), b"stale").unwrap();
        let detail = super::super::rollback_plugins_to(
            backup.to_str().unwrap(),
            new.to_str().unwrap(),
            &[], // 旧 journal：无清单
            &plugins,
        )
        .expect("保守回滚成功");
        assert!(
            detail.contains("归位 1") && detail.contains("未做新装清理"),
            "{detail}"
        );
        assert_eq!(
            std::fs::read(plugins.join("old.dll")).unwrap(),
            b"backup",
            "旧版归位"
        );
        assert!(!new.exists(), "new staging 已清");

        let detail2 = super::super::rollback_plugins_to(
            backup.to_str().unwrap(),
            new.to_str().unwrap(),
            &[],
            &plugins,
        )
        .expect("noop");
        assert!(detail2.starts_with("rollback_plugins_noop"), "{detail2}");
        assert!(detail2.contains("保守模式"), "{detail2}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// sweep 边界：无父目录 / 无 stem 的 exe 路径诚实 0；父目录是文件 →
    /// read_dir 失败 0；after_boot 锁失败不抢扫（无 panic）。
    #[test]
    fn sweep_edge_paths_return_zero() {
        assert_eq!(
            super::super::sweep_stale_staging(Path::new("/")),
            0,
            "无父目录 = 0"
        );
        assert_eq!(
            super::super::sweep_stale_staging(Path::new("..")),
            0,
            "无 stem = 0"
        );
        let dir = tmp_dir("sweep-file-parent");
        let parent_file = dir.join("not-a-dir");
        std::fs::write(&parent_file, b"x").unwrap();
        assert_eq!(
            super::super::sweep_stale_staging(&parent_file.join("nb.exe")),
            0,
            "read_dir 失败 = 0"
        );
        super::super::sweep_staging_after_boot(&parent_file.join("nb.exe"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// manager 观测面：cancel_download 置旗；进度快照往返；check 缓存写读；
    /// integrity_snapshot 真实 exe 投影不 panic（无基线 = NoBaseline）。
    #[test]
    fn manager_observation_surface_roundtrip() {
        let estop = std::sync::Arc::new(nemesis_agent::estop::EstopState::new());
        let m = manager_for(tmp_dir("mgr-obs"), estop);
        m.cancel_download();
        assert!(
            m.download_cancel.load(std::sync::atomic::Ordering::SeqCst),
            "取消旗标已置位"
        );
        let snap = m.progress_snapshot();
        assert!(!snap.active && snap.phase == "idle", "默认 idle: {snap:?}");

        let check = UpdateCheck {
            current_version: "v1".into(),
            current_commit: "abc".into(),
            latest_tag: "v2".into(),
            latest_name: "n".into(),
            latest_commit: "def".into(),
            asset: TARGET_ASSET.to_string(),
            asset_present: true,
            update_available: true,
            current_commit_known: true,
        };
        m.store_check(check);
        let (cached, at) = m.cached_check().expect("缓存可读");
        assert_eq!(cached.latest_tag, "v2");
        assert!(at > 0);
        assert!(m.last_apply_error_snapshot().is_none(), "无失败记录");
        let _report = m.integrity_snapshot();
    }

    /// download 幂等面矩阵（全部先于网络分叉点收敛；pending 就绪早退臂
    /// 不在此测——共享 updates/ 不长窗口持包）：
    /// ① download_flight 被占 + 无活跃进度 = 异常态 Err；
    /// ② 同持锁 + 活跃进度 = 幂等受理 Ok；
    /// ③ estop 生效 + force = force 审计文案行后 estop 拒（不碰网络）。
    #[tokio::test]
    // 整测试体持锁串行（见 download_denied_by_estop 注）。
    #[allow(clippy::await_holding_lock)]
    async fn download_flight_busy_and_force_estop_arms() {
        let _shared = UPDATES_SHARED_LOCK.lock().await;
        // 锚确定性：arm①② 无 estop，入口锚闸（BUG-5 ①）需已知指纹放行。
        let _anchor_guard = RuntimeAnchorGuard::new(
            "441e577bb0111d305f68fd83c96fd0e1e1c2ccb10f27c7a3dfdc00ff12ab3412".to_string(),
        );
        let estop = std::sync::Arc::new(nemesis_agent::estop::EstopState::new());
        let m = manager_for(tmp_dir("dl-matrix"), estop.clone());

        // ① 持锁无进度：异常态
        let guard = m.download_flight.try_lock().expect("空锁立即得手");
        let err = m.download("0123456", false).await.unwrap_err();
        assert!(err.contains("下载通道被占用"), "{err}");
        drop(guard);

        // ② 持锁有进度：幂等受理
        {
            let mut p = m.download_progress.lock();
            p.active = true;
            p.phase = "downloading".into();
        }
        let guard = m.download_flight.try_lock().expect("锁空闲");
        let ok = m.download("0123456", false).await.unwrap();
        assert!(ok.contains("幂等受理"), "{ok}");
        drop(guard);
        m.download_progress.lock().active = false;

        // ③ estop + force：force 审计行（audit=None 仅求值）后 estop 拒
        estop.trigger();
        let err = m.download("0123456", true).await.unwrap_err();
        assert!(err.contains("estop"), "{err}");

        let _ = std::fs::remove_dir_all(&m.workspace);
    }

    /// pending meta 字段多字节污染 + download「pending 已就绪」幂等早退臂：
    /// 就绪文案构造不得 panic（旧实现字节 12 切片越界崩 WSAPI 任务）。sha
    /// 对齐使 load_pending 成功返回 Some 才能走到早退臂；共享 updates/ 面
    /// 持锁串行 + 首尾清场（窗口最短化）。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn download_pending_ready_with_multibyte_meta_no_panic() {
        let _shared = UPDATES_SHARED_LOCK.lock().await;
        // 锚确定性：无 estop，入口锚闸（BUG-5 ①）需已知指纹放行。
        let _anchor_guard = RuntimeAnchorGuard::new(
            "441e577bb0111d305f68fd83c96fd0e1e1c2ccb10f27c7a3dfdc00ff12ab3412".to_string(),
        );
        let exe_path = std::env::current_exe().unwrap();
        clear_updates_dir(&exe_path);
        let zip = b"zip-bytes";
        let dir = updates_dir(&exe_path);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(pending_package_path(&exe_path, TARGET_ASSET), zip).unwrap();
        let p = PendingUpdate {
            asset: TARGET_ASSET.to_string(),
            release_tag: "v0-multibyte".to_string(),
            // 11 ASCII + 多字节：字节 12 恰在字符中间——旧实现 panic 点
            target_commit: "aaaaaaaaaaa中文污染提交".to_string(),
            zip_sha256: sha256_hex(zip), // 匹配 → load_pending Some → 走早退臂
            size_bytes: zip.len() as u64,
            downloaded_at_ms: now_ms(),
        };
        save_pending(&exe_path, &p).expect("save meta");
        let estop = std::sync::Arc::new(nemesis_agent::estop::EstopState::new());
        let m = manager_for(tmp_dir("dl-multibyte"), estop);
        let ok = m
            .download("0123456", false)
            .await
            .expect("pending 就绪早退不得 panic");
        assert!(ok.contains("待装包已就绪"), "{ok}");
        assert!(
            ok.contains("aaaaaaaaaaa"),
            "多字节 commit 回退到最近边界短显: {ok}"
        );
        clear_updates_dir(&exe_path);
        let _ = std::fs::remove_dir_all(&m.workspace);
    }

    /// apply 编排离线可达段（安装锁 → sweep → pending → 解包 → 清单验签拒）：
    /// pending 三形态 × 确定性 Err 终点。target_commit 留空跳过发布源 stale
    /// 对账臂，随机 sha 恒不命中「已最新」臂——离线（对账拉取失败按 pending
    /// 继续）与在线（对账成功也无臂命中）终点一致。验签拒绝 = 内置锚对测试
    /// 密钥载体恒 Untrusted——确定性离线终点。
    #[cfg(any(windows, target_os = "linux"))]
    #[tokio::test]
    // 整测试体持锁串行（见 download_denied_by_estop 注）。
    #[allow(clippy::await_holding_lock)]
    async fn apply_reaches_pending_and_manifest_gates_with_deterministic_denial() {
        let _shared = UPDATES_SHARED_LOCK.lock().await;
        // 锚确定性：测试构建无编译期锚时 builtin_root_anchors 回落运行时
        // NEMESIS_ROOT_ANCHOR——测试内注入已知指纹使锚闸恒通过（终点确定）。
        let runtime_anchor_hex =
            "441e577bb0111d305f68fd83c96fd0e1e1c2ccb10f27c7a3dfdc00ff12ab3412".to_string();
        let _anchor_guard = RuntimeAnchorGuard::new(runtime_anchor_hex);
        let ws = tmp_dir("apply-pending-gates");
        let estop = std::sync::Arc::new(nemesis_agent::estop::EstopState::new());
        let m = manager_for(ws.clone(), estop);
        let exe_path = std::env::current_exe().unwrap();
        clear_updates_dir(&exe_path);

        // 阶段①：包体 = 垃圾字节（sha 对齐）→ 解包失败整清 + Err
        let garbage = b"NOT-A-PACKAGE!".to_vec();
        seed_updates(&exe_path, &garbage, "", true);
        let err = m
            .apply(
                "v1",
                "ffffffffffffffffffffffffffffffffffffffff",
                false,
                false,
            )
            .await
            .unwrap_err();
        assert!(
            err.contains("解包更新包失败") || err.contains("格式不可识别"),
            "{err}"
        );
        assert!(updates_dir_is_empty(&exe_path), "解包失败整清 updates/");

        // 阶段②：合法 zip + 测试密钥签名清单 → 锚验签 Untrusted → 顺序未知
        // 默认拒 + downgrade_denied 旗标（签名验真不豁免）
        let (carrier, _) = sign_manifest(&sample_manifest_json(), now_secs());
        let zip = zip_bytes(vec![
            ("nemesisbot.exe", b"pe-bytes".to_vec()),
            ("manifest.json", carrier),
        ]);
        seed_updates(&exe_path, &zip, "", true);
        let err = m
            .apply(
                "v1",
                "ffffffffffffffffffffffffffffffffffffffff",
                false,
                false,
            )
            .await
            .unwrap_err();
        assert!(
            err.contains("无法证明版本顺序") || err.contains("验签"),
            "{err}"
        );
        let rec = m.last_apply_error_snapshot().expect("失败入案");
        assert!(
            rec.downgrade_denied,
            "清单验签失败 = 顺序判定拒绝类: {rec:?}"
        );

        // 阶段③：无清单无 version.txt + 显式豁免 → 身份缺失无条件拒
        let zip3 = zip_bytes(vec![("nemesisbot.exe", b"pe-bytes".to_vec())]);
        seed_updates(&exe_path, &zip3, "", true);
        let err = m
            .apply(
                "v1",
                "ffffffffffffffffffffffffffffffffffffffff",
                true,
                false,
            )
            .await
            .unwrap_err();
        assert!(err.contains("无任何 commit 身份"), "{err}");

        clear_updates_dir(&exe_path);
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// BUG-20261227-059：apply 拒绝记录不得继承上一轮的陈旧 downgrade_denied
    /// 旗标——先造一次降级类拒绝（清单载体 Untrusted → 顺序未知默认拒，
    /// 旗标置 true），再触发 estop 拒绝，本轮入案记录的 downgrade_denied
    /// 必须为 false（旗标描述「本次尝试」，estop 拒绝与降级豁免无关）。
    #[cfg(any(windows, target_os = "linux"))]
    #[tokio::test]
    // 整测试体持锁串行（见 download_denied_by_estop 注）。
    #[allow(clippy::await_holding_lock)]
    async fn apply_denial_record_does_not_inherit_stale_downgrade_flag_bug_20261227_059() {
        let _shared = UPDATES_SHARED_LOCK.lock().await;
        let runtime_anchor_hex =
            "441e577bb0111d305f68fd83c96fd0e1e1c2ccb10f27c7a3dfdc00ff12ab3412".to_string();
        let _anchor_guard = RuntimeAnchorGuard::new(runtime_anchor_hex);
        let ws = tmp_dir("apply-stale-flag");
        let estop = std::sync::Arc::new(nemesis_agent::estop::EstopState::new());
        let m = manager_for(ws.clone(), estop.clone());
        let exe_path = std::env::current_exe().unwrap();
        clear_updates_dir(&exe_path);

        // ① 降级类拒绝：合法 zip + 测试密钥签名清单 → 锚验签 Untrusted →
        //    顺序未知默认拒 → downgrade_denied = true（既有行为，本测试前提）。
        let (carrier, _) = sign_manifest(&sample_manifest_json(), now_secs());
        let zip = zip_bytes(vec![
            ("nemesisbot.exe", b"pe-bytes".to_vec()),
            ("manifest.json", carrier),
        ]);
        seed_updates(&exe_path, &zip, "", true);
        let err = m
            .apply(
                "v1",
                "ffffffffffffffffffffffffffffffffffffffff",
                false,
                false,
            )
            .await
            .unwrap_err();
        assert!(
            err.contains("无法证明版本顺序") || err.contains("验签"),
            "{err}"
        );
        assert!(
            m.last_apply_error_snapshot()
                .expect("失败入案")
                .downgrade_denied,
            "降级类拒绝旗标置位（前提断言）"
        );

        // ② estop 拒绝：新记录不得继承 ① 的 true。
        estop.trigger();
        let err2 = m
            .apply(
                "v1",
                "ffffffffffffffffffffffffffffffffffffffff",
                false,
                false,
            )
            .await
            .unwrap_err();
        assert!(err2.contains("estop"), "{err2}");
        let rec2 = m.last_apply_error_snapshot().expect("拒绝入案");
        assert!(
            !rec2.downgrade_denied,
            "estop 拒绝记录不继承陈旧降级旗标: {rec2:?}"
        );

        estop.release();
        clear_updates_dir(&exe_path);
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// 运行时锚环境守卫：进入设置 NEMESIS_ROOT_ANCHOR，退出（含 panic）
    /// 清除该键（不恢复进程原值——清除后同锁内下一写者自设自值）。
    /// BUG-20261129-017：与 skins 锚写者共用 crate 级统一锚锁——该键是
    /// 进程级 env，此前本模块 6 个锚测试只持 UPDATES_SHARED_LOCK（模块内
    /// 串行），与 skins 的 7 个锚测试（持 ANCHOR_ENV_LOCK）并发时同键
    /// set/remove/drop-remove 互踩双向假红。guard 活跃期全程持锁；
    /// Drop::drop 先于字段释放执行 → remove 在持锁窗口内完成。
    struct RuntimeAnchorGuard {
        _anchor_lock: parking_lot::MutexGuard<'static, ()>,
    }
    impl RuntimeAnchorGuard {
        fn new(hex: String) -> Self {
            let _anchor_lock = crate::ANCHOR_ENV_LOCK.lock();
            // SAFETY: 统一锚锁持有中，写窗口独占；该键仅锚解析消费。
            unsafe {
                std::env::set_var("NEMESIS_ROOT_ANCHOR", hex);
            }
            Self { _anchor_lock }
        }
    }
    impl Drop for RuntimeAnchorGuard {
        fn drop(&mut self) {
            // SAFETY: 统一锚锁仍持有（本 Drop 先于 _anchor_lock 字段
            // 释放执行）。
            unsafe {
                std::env::remove_var("NEMESIS_ROOT_ANCHOR");
            }
        }
    }

    /// updates/ 种子（pending 包体 + sha 对齐 meta）。target_commit 传空串
    /// 可跳过发布源 stale 对账臂（终点确定性）。
    fn seed_updates(exe: &Path, pkg_bytes: &[u8], target_commit: &str, with_sha: bool) {
        clear_updates_dir(exe);
        let dir = updates_dir(exe);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(pending_package_path(exe, TARGET_ASSET), pkg_bytes).unwrap();
        let pending = PendingUpdate {
            asset: TARGET_ASSET.to_string(),
            release_tag: "v0-test".to_string(),
            target_commit: target_commit.to_string(),
            zip_sha256: if with_sha {
                sha256_hex(pkg_bytes)
            } else {
                "deadbeef".to_string()
            },
            size_bytes: pkg_bytes.len() as u64,
            downloaded_at_ms: now_ms(),
        };
        save_pending(exe, &pending).unwrap();
    }

    /// 解包面补臂：zip 目录条目 `plugins/` 走 Ignored；tar 带清单与无关
    /// 文件（Ignored）；版本描述回退 unknown / version.txt 命中。
    #[test]
    fn bundle_ignored_and_manifest_entry_arms() {
        // zip 目录条目（`plugins/` 本体）+ 随机文件 → Ignored
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut buf);
            let opts: zip::write::SimpleFileOptions = Default::default();
            w.add_directory("plugins", opts).unwrap();
            w.start_file("README.md", opts).unwrap();
            std::io::Write::write_all(&mut w, b"hi").unwrap();
            w.start_file("nemesisbot.exe", opts).unwrap();
            std::io::Write::write_all(&mut w, b"pe").unwrap();
            w.finish().unwrap();
        }
        let bytes = buf.into_inner();
        let b = super::super::extract_update_bundle(&bytes).expect("zip 带目录条目");
        assert!(b.plugins.is_empty(), "目录条目不进 plugins 映射");
        assert_eq!(b.commit, None, "无 version.txt = commit 缺席");

        // tar.gz：manifest.json 条目 + 无关文件（Ignored）
        let (carrier, _) = sign_manifest(&sample_manifest_json(), now_secs());
        let tar = tar_gz_bytes(vec![
            (
                tar::EntryType::Regular,
                "./nemesisbot",
                None,
                b"pe".to_vec(),
            ),
            (tar::EntryType::Regular, "./manifest.json", None, carrier),
            (tar::EntryType::Regular, "./NOTES.txt", None, b"n".to_vec()),
        ]);
        let b = super::super::extract_update_bundle(&tar).expect("tar 带清单");
        assert!(b.manifest_bytes.is_some(), "tar manifest 条目捕获");
        assert_eq!(
            super::super::ExtractedBundle::version_txt_commit_desc(&b),
            "unknown",
            "无 version.txt → unknown"
        );

        let tar2 = tar_gz_bytes(vec![
            (
                tar::EntryType::Regular,
                "./nemesisbot",
                None,
                b"pe".to_vec(),
            ),
            (
                tar::EntryType::Regular,
                "./version.txt",
                None,
                b"Commit     : 0123456789abcdef0123456789abcdef01234567\n".to_vec(),
            ),
        ]);
        let b2 = super::super::extract_update_bundle(&tar2).expect("tar 带 version.txt");
        assert_eq!(
            super::super::ExtractedBundle::version_txt_commit_desc(&b2),
            "0123456789abcdef0123456789abcdef01234567"
        );
    }

    // -- BUG-5（2026-11-25 远程 home 取证）下载失败退避 ------------------

    #[test]
    fn download_backoff_window_semantics() {
        use std::sync::atomic::Ordering;
        let m = manager_for(
            PathBuf::from("."),
            std::sync::Arc::new(nemesis_agent::estop::EstopState::new()),
        );

        // streak=0：不在退避中。
        assert!(m.download_backoff_msg().is_none(), "无失败记录 = 可下载");

        // 失败 1 次（刚发生）：窗口内 → 拒绝文案带连续次数。
        m.download_fail_streak.store(1, Ordering::Relaxed);
        m.download_last_fail_ms
            .store(super::super::now_ms(), Ordering::Relaxed);
        let msg = m.download_backoff_msg().expect("窗口内必须拒绝");
        assert!(msg.contains("连续失败 1 次"), "{msg}");
        assert!(msg.contains("退避"), "{msg}");
        assert!(msg.contains("强制更新"), "必须指路 force 豁免: {msg}");

        // 窗口过（31 分钟前失败）：不再拒绝。
        m.download_last_fail_ms.store(
            super::super::now_ms()
                .saturating_sub(super::super::DOWNLOAD_BACKOFF_SECS * 1000 + 60_000),
            Ordering::Relaxed,
        );
        assert!(m.download_backoff_msg().is_none(), "窗口过期 = 恢复可下载");
    }

    #[test]
    fn download_backoff_cleared_on_success_semantics() {
        use std::sync::atomic::Ordering;
        let m = manager_for(
            PathBuf::from("."),
            std::sync::Arc::new(nemesis_agent::estop::EstopState::new()),
        );

        // 退避中 → 成功收口清零（download_to_pending Ok 臂的记账语义；
        // 此处直接复刻三原子位的清零动作，与实现同源字段）。
        m.download_fail_streak.store(5, Ordering::Relaxed);
        m.download_last_fail_ms
            .store(super::super::now_ms(), Ordering::Relaxed);
        m.download_backoff_warned.store(true, Ordering::Relaxed);
        assert!(m.download_backoff_msg().is_some());

        m.download_fail_streak.store(0, Ordering::Relaxed);
        m.download_backoff_warned.store(false, Ordering::Relaxed);
        assert!(m.download_backoff_msg().is_none(), "成功清零后必须可下载");
        assert!(
            !m.download_backoff_warned.load(Ordering::Relaxed),
            "WARN 旗标复位（下轮失败周期重新汇总）"
        );
    }

    #[test]
    fn download_backoff_consts_shape() {
        // 退避窗口 30 分钟、WARN 汇总阈值 3 次——常量形态钉死（改动需
        // 有意识地同步文案与测试）。
        assert_eq!(super::super::DOWNLOAD_BACKOFF_SECS, 1800);
        assert_eq!(super::super::DOWNLOAD_BACKOFF_WARN_STREAK, 3);
    }

    #[test]
    fn download_backoff_message_reports_remaining_time() {
        use std::sync::atomic::Ordering;
        let m = manager_for(
            PathBuf::from("."),
            std::sync::Arc::new(nemesis_agent::estop::EstopState::new()),
        );
        // 复查（2026-11-26）：拒绝文案报「剩余分钟」而非恒定全窗口——
        // 29 分钟前失败 → 剩余 ~1 分钟；恒窗口文案在此会说「30 分钟后」。
        m.download_fail_streak.store(2, Ordering::Relaxed);
        m.download_last_fail_ms.store(
            super::super::now_ms().saturating_sub(29 * 60_000),
            Ordering::Relaxed,
        );
        let msg = m.download_backoff_msg().expect("窗口内必须拒绝");
        assert!(
            msg.contains("约 1 分钟后自动恢复"),
            "退避中段必须报剩余时间: {msg}"
        );
        assert!(!msg.contains("30 分钟后自动恢复"), "不得谎报全窗口: {msg}");
    }

    /// BUG-20261129-017 回归锁：RuntimeAnchorGuard 活跃期必须持有
    /// `crate::ANCHOR_ENV_LOCK`（统一锚 env 锁）——
    /// NEMESIS_ROOT_ANCHOR 是进程级 env，本模块 6 个锚测试与 skins
    /// 模块 7 个锚测试（持同一把锁）在本地并行 cargo test 下同键
    /// set/remove/drop-remove 互踩双向假红。修复前 guard 无锁：本测试
    /// try_lock 成功（无人持锁）即红。
    #[test]
    fn runtime_anchor_guard_holds_shared_anchor_env_lock() {
        let guard = RuntimeAnchorGuard::new("aa".repeat(64));
        assert!(
            crate::ANCHOR_ENV_LOCK.try_lock().is_none(),
            "RuntimeAnchorGuard 活跃期必须持有统一锚锁 ANCHOR_ENV_LOCK \
             （与 skins 锚写者互斥）——无锁形态下并行测试同键互踩 \
             （BUG-20261129-017）"
        );
        drop(guard);
        // BUG-20261208-059：drop→断言窗口存在竞态——本地并行 cargo test
        // 下其他锚测试可在窗口内合法持锁（非守卫泄漏），裸 try_lock 一次
        // 即断言=随机假红。bounded 重试等待锁回归：守卫真泄漏（永不释放）
        // 才会在预算内等不到 → 红。（2026-12-02 有界 try_lock_for 形态的
        // 同题先行修复，被本版有界重试取代。）
        let mut released = false;
        for _ in 0..200 {
            if crate::ANCHOR_ENV_LOCK.try_lock().is_some() {
                released = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(released, "guard 释放后统一锚锁必须可用（2s 重试预算内）");
    }
}

/// 自更新展示性截断统一走 `trunc_prefix`（BUG-20261225-006 横向收口）。
/// 模块契约「损坏 → 诚实清理/拒绝，不崩」：release body / pending.json /
/// journal / version.txt 是可篡改/可损坏面，裸 `&s[..s.len().min(N)]`
/// 字节切片在多字节 UTF-8 中段 panic（诚实拒绝路径自崩）。守卫形态：源里
/// （非注释行）不得再出现 `.len().min(` 截断——既有位点 revert 或新增位点
/// 都会在此红出来；bytes 切片（&buf/&carrier）不经该形态不受影响；
/// trunc_prefix 自身行为由 `trunc_prefix_char_boundary_safe` 钉住。
#[test]
fn diagnostic_truncation_all_delegate_to_trunc_prefix() {
    let src = include_str!("../selfupdate.rs");
    let offenders: Vec<String> = src
        .lines()
        .enumerate()
        .filter(|(_, l)| {
            let t = l.trim_start();
            !t.starts_with("//") && l.contains(".len().min(")
        })
        .map(|(i, l)| format!("{}: {}", i + 1, l.trim()))
        .collect();
    assert!(
        offenders.is_empty(),
        "自更新诊断截断必须走 trunc_prefix（char 边界安全），发现裸字节切片形态：\n{}",
        offenders.join("\n")
    );
}

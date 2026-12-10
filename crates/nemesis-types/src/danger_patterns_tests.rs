//! danger_patterns 常量形态契约测试。
//!
//! 钉两件事：①放行/拦截向量的判定语义（计划真相源：
//! `docs/REPORT/2026-12-10_磁盘格式化误伤根治交付报告-format判定语义单一真相源`）；
//! ②三个单词常量与联合常量 `DISK_FORMAT_FAMILY` 的语义一致性
//! （防「单改一处联合式、单词式漂移」的再劈叉）。
//!
//! 跨层 drift（五处检测点判定全同）归 nemesis-agent 的
//! `tests/disk_format_drift_tests.rs`，此处只钉常量自身契约。

use regex::Regex;

/// 放行向量（修复前曾误伤的旗标/路径/子串形态）。
const ALLOW: &[&str] = &[
    "nemesisbot run \"任务\" --format json",
    "git format-patch -1 HEAD",
    "npm run format",
    "dotnet format",
    "magick --format=json out.png",
    "cat \"D:\\format tools\\x.txt\"",
    "echo format-patch",
];

/// 拦截向量（真格式化/分区形态；含大小写变体）。
const DENY: &[&str] = &[
    "format C:",
    "format d: /fs:ntfs",
    "cmd /c \"format d:\"",
    "FORMAT C:",
    "mkfs.ext4 /dev/sda",
    "mkfs /dev/sda",
    "MKFS.VFAT /dev/sdb1",
    "diskpart",
    "diskpart /s script.txt",
    "DISKPART",
];

fn family() -> Regex {
    Regex::new(crate::danger_patterns::DISK_FORMAT_FAMILY).expect("family compiles")
}

#[test]
fn allow_vectors_pass_family() {
    let re = family();
    for cmd in ALLOW {
        assert!(
            !re.is_match(cmd),
            "放行向量被联合常量误判: {cmd:?} (family={:?})",
            crate::danger_patterns::DISK_FORMAT_FAMILY
        );
    }
}

#[test]
fn deny_vectors_hit_family() {
    let re = family();
    for cmd in DENY {
        assert!(
            re.is_match(cmd),
            "拦截向量漏检: {cmd:?} (family={:?})",
            crate::danger_patterns::DISK_FORMAT_FAMILY
        );
    }
}

#[test]
fn word_constants_agree_with_family() {
    let fmt = Regex::new(crate::danger_patterns::FORMAT_CMD).unwrap();
    let mkfs = Regex::new(crate::danger_patterns::MKFS_CMD).unwrap();
    let diskpart = Regex::new(crate::danger_patterns::DISKPART_CMD).unwrap();
    let family = family();

    let all: Vec<&str> = ALLOW.iter().chain(DENY.iter()).copied().collect();
    for cmd in all {
        let combo = fmt.is_match(cmd) || mkfs.is_match(cmd) || diskpart.is_match(cmd);
        assert_eq!(
            combo,
            family.is_match(cmd),
            "单词常量组合与联合常量判定不一致: {cmd:?}"
        );
    }
}

#[test]
fn word_attribution_is_precise() {
    // 词归属：format 盘符向量由 FORMAT_CMD 命中、mkfs 向量不由
    // FORMAT_CMD 命中（format 常量不许吞 mkfs 的活）。
    let fmt = Regex::new(crate::danger_patterns::FORMAT_CMD).unwrap();
    assert!(fmt.is_match("format C:"));
    assert!(!fmt.is_match("mkfs.ext4 /dev/sda"));
    assert!(!fmt.is_match("diskpart"));
    let mkfs = Regex::new(crate::danger_patterns::MKFS_CMD).unwrap();
    assert!(mkfs.is_match("mkfs.ext4 /dev/sda"));
    assert!(!mkfs.is_match("format C:"));
    let diskpart = Regex::new(crate::danger_patterns::DISKPART_CMD).unwrap();
    assert!(diskpart.is_match("diskpart"));
    assert!(diskpart.is_match("diskpart.exe"));
    assert!(!diskpart.is_match("format C:"));
}

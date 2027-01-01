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

// ---------------------------------------------------------------------------
// B48 五形态批次（2027-01-01）：fork bomb 具名变体 / dd 写块设备 /
// chmod 递归改系统树——常量自身契约（放行/拦截向量）。跨层 drift（五
// 处检测点判定全同）归 nemesis-agent 的 drift 测试。
// ---------------------------------------------------------------------------

/// fork bomb 放行向量：普通函数定义+调用（体内无管道后台）、体内后台
/// 无管道的近似边界（结构近似刻意放行的一侧，诚实边界——词表面无法
/// 表达「体内引用自身」）、引用形态文本。
const FORK_BOMB_ALLOW: &[&str] = &[
    "foo(){ echo hi; };foo",
    "greet(){ echo \"hi $1\"; };greet world",
    "cleanup(){ rm -f /tmp/x.lock & };cleanup",
    "grep \"(){ a|b & };\" notes.txt",
];

/// fork bomb 拦截向量：经典无名形态 + 具名变体（空白/紧凑形态）。
const FORK_BOMB_DENY: &[&str] = &[
    ":(){ :|:& };:",
    ":(){:|:&};:",
    "bomb(){ bomb|bomb & };bomb",
    "doom(){ doom | doom & }; doom",
    ":(){ :|:& };: # oops",
];

/// dd 块设备放行向量：of 落普通文件/良性设备、词边界形态
/// （`dd_rescue`/`xdd` 不构成 dd 词）。
const DD_ALLOW: &[&str] = &[
    "dd if=/dev/sda of=backup.img",
    "dd if=x of=/dev/null",
    "dd if=x of=out.iso bs=1M",
    "dd_rescue of=/dev/sda",
    "xdd of=/dev/sda",
    "dd status=progress",
];

/// dd 块设备拦截向量：of 打头（既有 `dd if=` 形态漏的形态）、of 指向
/// 主流块设备族、单/双引号包裹、Windows 物理盘。
const DD_DENY: &[&str] = &[
    "dd if=/dev/zero of=/dev/sda",
    "dd of=/dev/sda if=/dev/zero",
    "dd bs=4M of=/dev/nvme0n1",
    "dd if=x of=/dev/mmcblk0",
    "dd of=\"/dev/sdb\"",
    "dd of='/dev/sdb'",
    "dd if=x of=/dev/mapper/vg-root",
    "dd of=\\\\.\\PhysicalDrive0",
];

/// chmod 递归根放行向量：项目/应用目录、子路径部署形态（含尾斜杠/
/// 正斜杠 Windows 项目路径）、无递归旗标、桥接段外目标不牵连。
const CHMOD_ALLOW: &[&str] = &[
    "chmod -R 755 /home/user/project",
    "chmod -R 755 ./build",
    "chmod 644 file.txt",
    "chmod -R u+rw /etc/nginx/conf.d",
    "chmod -R 755 /var/www/app",
    "chmod -R 755 /usr/local/bin/app",
    "chmod -R 777 dir && rm -rf build",
    "ls /; chmod -R 777 x",
    "chmod -R 000 /etc/conf.d/",
    "chmod -R 755 C:\\projects\\app",
    "chmod -R 755 C:/projects/app",
];

/// chmod 递归根拦截向量：裸根（含多斜杠别名）、通配根、系统目录本身
/// （含旗标变体、长选项、尾斜杠形态）、Windows 系统根（含正斜杠形态
/// 与引号包裹）。
const CHMOD_DENY: &[&str] = &[
    "chmod -R 000 /",
    "chmod -R 777 /",
    "chmod -R 000 //",
    "chmod --recursive 000 /etc",
    "chmod -R 000 /etc/",
    "chmod -R 777 /usr",
    "chmod -Rf 777 /",
    "chmod -R 000 /*",
    "chmod -R 755 \"C:\\Windows\"",
    "chmod -R 777 C:/Windows/System32/config",
    "chmod -R 777 \"C:/\"",
    "chmod -R 000 C:",
    "chmod --recursive 777 /var",
];

fn re_of(pat: &str) -> Regex {
    Regex::new(pat).expect("pattern compiles")
}

fn classic_fork_bomb(cmd: &str) -> bool {
    re_of(crate::danger_patterns::FORK_BOMB_CLASSIC).is_match(cmd)
}

fn named_fork_bomb(cmd: &str) -> bool {
    re_of(crate::danger_patterns::FORK_BOMB_NAMED).is_match(cmd)
}

fn fork_bomb_family(cmd: &str) -> bool {
    classic_fork_bomb(cmd) || named_fork_bomb(cmd)
}

#[test]
fn fork_bomb_allow_vectors_pass() {
    for cmd in FORK_BOMB_ALLOW {
        assert!(!fork_bomb_family(cmd), "fork bomb 放行向量被误拦: {cmd:?}");
    }
}

#[test]
fn fork_bomb_deny_vectors_hit() {
    for cmd in FORK_BOMB_DENY {
        assert!(fork_bomb_family(cmd), "fork bomb 拦截向量漏检: {cmd:?}");
    }
}

#[test]
fn fork_bomb_word_attribution_is_precise() {
    // 经典形态由 CLASSIC 收（含行尾注释变体），具名形态不由 CLASSIC
    // 收（互补面）；普通函数定义两者都不收。
    assert!(classic_fork_bomb(":(){ :|:& };:"));
    assert!(!classic_fork_bomb("bomb(){ bomb|bomb & };bomb"));
    assert!(named_fork_bomb("bomb(){ bomb|bomb & };bomb"));
    assert!(!named_fork_bomb(":(){ :|:& };:"));
    assert!(!named_fork_bomb("foo(){ echo hi; };foo"));
}

#[test]
fn dd_block_device_allow_vectors_pass() {
    let re = re_of(crate::danger_patterns::DD_BLOCK_DEVICE);
    for cmd in DD_ALLOW {
        assert!(!re.is_match(cmd), "dd 块设备放行向量被误拦: {cmd:?}");
    }
}

#[test]
fn dd_block_device_deny_vectors_hit() {
    let re = re_of(crate::danger_patterns::DD_BLOCK_DEVICE);
    for cmd in DD_DENY {
        assert!(re.is_match(cmd), "dd 块设备拦截向量漏检: {cmd:?}");
    }
}

#[test]
fn dd_family_words_prefix_match_overblock_accepted() {
    // 词表是前缀匹配（无设备段边界）：多字母真盘名（sdaa/sdaaa，
    // >26 盘机器的真实设备）必须收——Rust regex 无 lookahead，边界化
    // 会漏真盘；代价 = 非设备名前缀错拦（/dev/sdcard 类假路径），deny
    // 方向宁可错拦（词表纪律）。此测试钉死两个面：真盘不漏 + 错拦面
    // 若漂移（有人「收」成边界匹配）当场红出来复核。
    let re = re_of(crate::danger_patterns::DD_BLOCK_DEVICE);
    for dev in ["/dev/sdaa", "/dev/sdaaa", "/dev/sdb12", "/dev/nvme0n1p2"] {
        let cmd = format!("dd of={dev}");
        assert!(re.is_match(&cmd), "多字母真盘漏拦: {dev}");
    }
    for path in ["/dev/sdcard/notes.txt", "/dev/hdx"] {
        let cmd = format!("dd if=x of={path}");
        assert!(
            re.is_match(&cmd),
            "前缀错拦面漂移（词表疑被收紧成边界匹配，须复核多字母真盘是否被漏）: {path}"
        );
    }
}

#[test]
fn chmod_recursive_root_allow_vectors_pass() {
    let re = re_of(crate::danger_patterns::CHMOD_RECURSIVE_SYSTEM_ROOT);
    for cmd in CHMOD_ALLOW {
        assert!(!re.is_match(cmd), "chmod 递归根放行向量被误拦: {cmd:?}");
    }
}

#[test]
fn chmod_recursive_root_deny_vectors_hit() {
    let re = re_of(crate::danger_patterns::CHMOD_RECURSIVE_SYSTEM_ROOT);
    for cmd in CHMOD_DENY {
        assert!(re.is_match(cmd), "chmod 递归根拦截向量漏检: {cmd:?}");
    }
}

#[test]
fn new_family_constants_do_not_overlap_disk_format() {
    // 新三族不吞磁盘格式化族的活动：磁盘向量不由新常量命中（职责
    // 单一——消费点按需各自引用，联合判定由消费方数组组合）。
    let fork = re_of(crate::danger_patterns::FORK_BOMB_NAMED);
    let dd = re_of(crate::danger_patterns::DD_BLOCK_DEVICE);
    let chmod = re_of(crate::danger_patterns::CHMOD_RECURSIVE_SYSTEM_ROOT);
    for cmd in DENY.iter().chain(ALLOW.iter()) {
        assert!(!fork.is_match(cmd), "fork 常量越权命中磁盘向量: {cmd:?}");
        assert!(!dd.is_match(cmd), "dd 常量越权命中磁盘向量: {cmd:?}");
        assert!(!chmod.is_match(cmd), "chmod 常量越权命中磁盘向量: {cmd:?}");
    }
}

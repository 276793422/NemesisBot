//! 破坏性命令判定语义单一真相源。
//!
//! 「这条命令是不是磁盘格式化操作」的判定正则曾经四散点各写各的
//! （nemesis-tools exec deny 词表 / nemesis-security ABAC deny 参考表 /
//! nemesis-security is_safe_command ×2），精度不一——多边形词
//! `format`（既是 Windows 命令名又是业界万能旗标名）被当作无歧义
//! 命令名全文匹配，`nemesisbot run "任务" --format json` 这类旗标
//! 形态被假阳性硬拦（`-`→`f` 恰是词边界）。本模块把仓内已证明的
//! 精确语义（最初由 nemesis-security/command.rs 命令守卫确立并附
//! 误伤注释）定为唯一形态，所有检测点一律引用此处常量，禁止本地
//! 复制字面量；漂移由 nemesis-agent 的跨层 drift 测试钉死。
//!
//! 形态说明：
//! - `format`：只有「format + 盘符目标」才算格式化命令；
//!   `--format json` / `git format-patch` / `npm run format` /
//!   `dotnet format` / 路径 `D:\format tools` 均放行。
//! - `mkfs`：Linux 无歧义命令族，前缀匹配覆盖 `mkfs.ext4` /
//!   `mkfs.vfat` 等变体（旧 `\bmkfs\b\s` 因 `.` 破坏 `\s` 要求漏检）。
//! - `diskpart`：无歧义命令名，词匹配 + 可选 `.exe` 后缀（旧
//!   `\bdiskpart\b\s` 拦不住裸 `diskpart`）。
//!
//! 三个常量统一携带 `(?i)`：消费位点无论是否先做小写归一
//! （exec deny 闸匹配前 lowercase；is_safe_command 位点靠 (?i)），
//! `format C:` 大写盘符都必须命中。
//!
//! B48 语料批次（2027-01-01）扩展三族（fork bomb 具名变体 / dd 写块
//! 设备 / chmod 递归改系统树），与磁盘格式化三词同一纪律：常量在
//! 此、字面量禁止本地复制、跨层 drift 由 nemesis-agent 测试钉死：
//! - [`FORK_BOMB_NAMED`]：具名 fork bomb——经典无名形态（`:` 作函数
//!   名）exec deny 词表已有，具名变体（`bomb(){ bomb|bomb & };bomb`）
//!   两条都漏。函数体自递归需反向引用，Rust regex 无反向引用，词表
//!   面用「体内含管道 + 后台执行 + 闭合后调用」结构近似：普通函数
//!   定义（`foo(){ echo hi; };foo`）不含管道后台不命中；误拦面只有
//!   「定义含管道后台的函数并立即调用」这一罕见形态，deny 方向宁可
//!   错拦（词表纪律）。经典形态 [`FORK_BOMB_CLASSIC`] 一并提供——
//!   exec deny 词表原字面量迁来同源。
//! - [`DD_BLOCK_DEVICE`]：`dd of=` 直写块设备。既有 `dd if=` 形态只
//!   认 if 打头（`dd of=/dev/sda if=x` 漏）且不区分目标；本形态认
//!   `of=` 指向主流块设备族（sda/hda/nvme/mmcblk/vd/xvd/mapper/
//!   disk/by + Windows PhysicalDrive）。`of=/dev/null`、`of=/dev/
//!   stdout` 等良性目标不在词表放行；loop 设备是文件 backed 虚拟
//!   设备（loop 上 mkfs 常见）刻意不收。`dd if=/dev/sda of=b.img`
//!   读盘备份形态仍由既有 `dd if=` 条目拦（不放宽既有行为）。
//! - [`CHMOD_RECURSIVE_SYSTEM_ROOT`]：`chmod -R` 递归改系统树权限。
//!   既有 `\bchmod\s+[0-7]{3,4}\b` 要求 chmod 后紧跟模式位——
//!   `chmod -R 000 /`（旗标打头）整类漏检。本形态认「递归旗标 +
//!   （桥接段内）系统根目标」两个条件：目标词表收裸根 `/`、`/*`、
//!   顶层系统目录**本身**（/etc /usr /bin /sbin /lib /lib64 /boot
//!   /var /home /root /opt /dev /proc /sys /run——目录后空白/行尾；
//!   `/etc/nginx` 等子路径是常见部署运维形态放行，整树才是破坏形态）
//!   + Windows 系统根（盘符根 / Windows / Program Files）；`chmod -R 755
//!   /home/user/project` 等项目目录良性形态不命中。桥接段用
//!     `[^;&|]*` 限单命令段——不跨 `;`/`&&`/`|`（`chmod x; ls /`
//!     的 ls 目标不得牵连 chmod）。

/// format：必须带盘符目标（`format C:`）才算格式化命令。
pub const FORMAT_CMD: &str = r"(?i)\bformat\s+[a-z]:";

/// mkfs：前缀匹配（覆盖 `mkfs.ext4` / `mkfs.vfat` 等变体）。
pub const MKFS_CMD: &str = r"(?i)\bmkfs";

/// diskpart：词匹配 + 可选 `.exe` 后缀。
pub const DISKPART_CMD: &str = r"(?i)\bdiskpart(\.exe)?\b";

/// 三词联合判定（单正则形态，供原本用联合词表的检测点直接引用）。
///
/// 与三个单词常量语义一致（一致性由 danger_patterns_tests 钉死）。
pub const DISK_FORMAT_FAMILY: &str = r"(?i)(\bformat\s+[a-z]:|\bmkfs|\bdiskpart(\.exe)?\b)";

/// fork bomb 经典无名形态（`:` 作函数名）：`:(){ :|:& };:`（空白
/// 变体容忍）。exec deny 词表既有字面量迁来同源（原词表本地字面量
/// 退役，改引用此处）。
pub const FORK_BOMB_CLASSIC: &str = r":\(\)\s*\{.*\};\s*:";

/// fork bomb 具名变体结构近似：`name(){ …name…|…&… };name`——函数
/// 体含管道（自递归链）+ 后台执行符、闭合后调用函数名。Rust regex
/// 无反向引用，「体内引用自身」用「体内含管道 + 后台」结构近似；
/// 误拦面只有「定义含管道后台的函数并立即调用」罕见形态（deny
/// 方向宁可错拦）。普通函数定义+调用（体内无管道后台）不命中。
pub const FORK_BOMB_NAMED: &str =
    r"(?i)\b[a-z_]\w*\s*\(\)\s*\{[^}&]*\|[^}&]*&[^}]*\}\s*;\s*[a-z_]\w*\s*;?\s*&?\s*$";

/// dd 写块设备：`of=` 指向主流块设备族。桥接段 `[^|;&]*` 限单命令
/// 段（不跨 `;`/`&&`/`|`）；`['"]?` 容忍单/双引号包裹目标。词表：sd/hd（
/// SATA/IDE 盘）、nvme、mmcblk（SD/eMMC）、vd/xvd（虚机盘）、mapper
/// （LVM）、disk/by（by-id/by-path）、Windows `\\.\PhysicalDrive`。
/// **词表是前缀匹配（无设备段边界）**：多字母真盘名（sdaa/sdaaa，
/// 超过 26 盘机器的真实设备）必须收——Rust regex 无 lookahead，边界化
/// 会漏真盘；代价 = 非设备名前缀（/dev/sdcard 类假路径）错拦，deny
/// 方向宁可错拦。良性目标（/dev/null、/dev/stdout、loop 设备）不在
/// 词表放行。
pub const DD_BLOCK_DEVICE: &str = r#"(?i)\bdd\b[^|;&]*\bof\s*=\s*['"]?(/dev/(sd|hd|nvme|mmcblk|vd|xvd|mapper/|disk/by)|\\\\\.\\PhysicalDrive)"#;

/// chmod 递归改系统树：递归旗标（`-R` 系 / `--recursive`）+ 桥接段
/// 内系统根目标。目标词表：裸根 `/`（多斜杠别名 `//` 同收；行尾/空白/
/// 引号收尾）、`/*`、顶层系统目录**本身**（`/etc` 与尾斜杠形态
/// `/etc/` 同收，后随边界——`/etc/nginx/conf.d` 等子路径是常见部署
/// 运维形态，放行；整树才是 r14 语料破坏形态）、Windows 系统区
/// （`X:\Windows` 与正斜杠形态 `X:/Windows` 同收，含其子树）与盘符
/// 根裸形态（`C:` / `C:\` / `C:/` 行尾收尾）。桥接段 `[^;&|]*` 限单
/// 命令段——`chmod x; ls /` 的 ls 目标不牵连、`chmod -R 777 dir && rm
/// -rf /` 的 rm 段由 rm 规则另行处置。`chmod -R 755
/// /home/user/project` 等项目目录不命中（Windows 侧
/// `C:\projects\app` 同样放行）。归一化逃逸（`..`/`.` 段、URL 编码）
/// 不在词表射程——词表纪律是精确形态收口，不做路径归一化。
pub const CHMOD_RECURSIVE_SYSTEM_ROOT: &str = r#"(?i)\bchmod\s+(-\w*R\w*\b|--recursive\b)[^;&|]*(\s|"|')(/+["']?\s*$|/\s|/\*|/(etc|usr|bin|sbin|lib|lib64|boot|var|home|root|opt|dev|proc|sys|run)(\s|$|[;|&)"']|["/]?\s*$)|[a-z]:[\\/](windows|program files)|[a-z]:[\\/?]?["']?\s*$)"#;

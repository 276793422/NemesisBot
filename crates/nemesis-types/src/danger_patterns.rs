//! 磁盘格式化判定语义单一真相源。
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

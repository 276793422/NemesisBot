//! console 子进程 spawn 漂移守卫（BUG-20261223-025）。
//!
//! 背景：release 镜像整体是 windows 子系统（无 console），console 子进程
//! 默认各自新分配可见控制台窗口（实机：Windows Terminal 窗口随子进程寿命
//! 闪现）。release 镜像下 CLI 子命令同样无 console——「手动 CLI 命令」不是
//! 豁免理由（BUG-20261109-011 曾按该前提豁免 cluster / scanner / channel
//! 三处，前提对 release 镜像不成立）。
//!
//! 不变量（`src/commands/**` 与 `crates/nemesis-tools/src/**` 生产源码，文本级
//! 扫描，全平台同判；BUG-20261226-021 扩域——tools 是 exec/shell 工具族四位点
//! 漏网面）：
//! 每个 `Command::new(` 位点到下一 site（上限 [`WINDOW_LINES`] 行）的窗口内
//! 必须出现 console 抑制标记；否则必须登记在 [`ALLOW`]，且该条目在本文件
//! 内命中的未抑制位点数与登记数精确相等——多一位点 = 新漂移，少一位点 =
//! 豁免清单陈旧。注释（行注释 / 文档注释 / 块注释）里出现的位点与标记
//! 一律不计——只认代码部分。
//!
//! 局限（诚实）：只认 `Command::new(` 文本形态（`Command::default()` /
//! `Command::from` 不在闸内）；字符串字面量里的位点文本会被当位点（生产
//! 源码不应有，出现即红出来人工处理）；经辅助函数内部加 flag 的 funnel
//! 位点会被判未抑制——新增 funnel 请让 builder 自带的 `Command::new` 与
//! flag 落在同一窗口（netsh_cmd / sbieini_cmd / extract_cmd 同款）。
//! 其余 crates/ 仍在闸外（本轮逐文件 spawn×flags 差集清点为净或非 Windows/GUI
//! 豁免；机械闸扩到全 crates/ 待独立轮评估 ALLOW 表规模）。

use std::borrow::Cow;
use std::path::{Path, PathBuf};

/// 位点到下一 site 的最大扫描行数（flag 可能落在 builder 链后段）。
const WINDOW_LINES: usize = 60;
const SITE_NEEDLE: &str = "Command::new(";
const MARKERS: &[&str] = &[
    "CREATE_NO_WINDOW",
    "0x0800_0000",
    "0x08000000",
    "creation_flags(",
    "DETACHED_PROCESS",
];

/// (文件, 位点文本锚, 该文件内命中该锚的未抑制位点数, 豁免理由)。
/// 文本锚 = `Command::new(<程序>)`（位点文本剥除全部空白与逗号后子串
/// 匹配；锚自带右引号+右括号——`"kill"` 不命中 `"killall"`，豁免不外溢）。
const ALLOW: &[(&str, &str, usize, &str)] = &[
    (
        "channel.rs",
        "Command::new(\"kill\")",
        1,
        "非 Windows 臂（unix `kill -TERM`），cfg(not(target_os = \"windows\"))",
    ),
    (
        "cluster.rs",
        "Command::new(\"which\")",
        2,
        "Linux 防火墙臂，cfg(target_os = \"linux\")，Windows 不编译",
    ),
    (
        "cluster.rs",
        "Command::new(\"ufw\")",
        4,
        "Linux 防火墙臂，cfg(target_os = \"linux\")，Windows 不编译",
    ),
    (
        "cluster.rs",
        "Command::new(\"iptables\")",
        4,
        "Linux 防火墙臂，cfg(target_os = \"linux\")，Windows 不编译",
    ),
    (
        "eval.rs",
        "Command::new(start_exe)",
        1,
        "Start.exe 是 GUI 子系统（Sandboxie Sandbox64.props SubSystem=Windows）——\
         spawn 不分配 console，flag 无效亦无必要",
    ),
    (
        "sandbox.rs",
        "Command::new(start_exe)",
        1,
        "非 Windows 臂，cfg(not(target_os = \"windows\"))",
    ),
    (
        "security.rs",
        "Command::new(&editor)",
        1,
        "真交互豁免：用户编辑器必须可见可用（stdio inherit + 阻塞等待）",
    ),
    (
        "scanner.rs",
        "Command::new(program)",
        1,
        "非 Windows 臂（cfg(not(target_os = \"windows\"))），Unix 无 console 窗口概念；\
         Windows 臂位点自带 creation_flags 判抑制，不进 ALLOW（BUG-20261223-029）",
    ),
    (
        "tools/async_shell.rs",
        "Command::new(\"pgrep\")",
        1,
        "Unix 探针臂（runtime cfg! else 分支，Windows 运行期不走；无 console 概念）",
    ),
    (
        "tools/shell.rs",
        "Command::new(\"kill\")",
        1,
        "非 Windows 臂 cfg(not(windows))，unix kill -9 树杀",
    ),
    (
        "gateway/display.rs",
        "Command::new(\"explorer\")",
        1,
        "explorer.exe 是 GUI 子系统，无控制台窗",
    ),
    (
        "gateway/display.rs",
        "Command::new(\"open\")",
        1,
        "macOS 臂，cfg(target_os = \"macos\")",
    ),
    (
        "gateway/display.rs",
        "Command::new(\"xdg-open\")",
        1,
        "Linux 臂，cfg(target_os = \"linux\")",
    ),
];

#[derive(Debug)]
struct Site {
    line: usize,
    /// 展示用：本行起 3 行、空白归一。
    snippet: String,
    /// 匹配用：同上文本再剥除全部空白与逗号（rustfmt 折行 + 参数尾逗号
    /// 不改变文本锚命中）。
    key: String,
    suppressed: bool,
}

/// 在字符串字面量之外查找 `pat` 的首字节下标（转义 `\"` 不算结束引号；
/// char 字面量 `'"'` 与 raw string 不识别——spawn 位点不涉及）。
fn find_outside_str(line: &str, pat: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let pat = pat.as_bytes();
    let mut in_str = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if b == b'\\' {
                i += 1;
            } else if b == b'"' {
                in_str = false;
            }
        } else if b == b'"' {
            in_str = true;
        } else if bytes[i..].starts_with(pat) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// 剥掉行尾 `//` 注释（字符串字面量内的 `//` 不算）——注释里提到标记
/// 不算抑制。
fn strip_comment(line: &str) -> &str {
    match find_outside_str(line, "//") {
        Some(i) => &line[..i],
        None => line,
    }
}

/// 本行不属于注释的部分（行内块注释前后两段代码拼接）。`in_block` = 进入
/// 本行前是否已在 `/* */` 块注释内（跨行块注释靠调用方逐行传递状态）。
/// 无块注释的行零拷贝。（`pub(crate)`：tree_kill_guard_tests 复用同一
/// 文本层——BUG-20261223-026。）
pub(crate) fn code_part<'a>(line: &'a str, in_block: &mut bool) -> Cow<'a, str> {
    if !*in_block && find_outside_str(line, "/*").is_none() {
        return Cow::Borrowed(strip_comment(line));
    }
    let mut out = String::new();
    let mut rest = line;
    // 每轮至少消费一个注释定界符（2 字节）或 break，循环有界。
    while !rest.is_empty() {
        if *in_block {
            match find_outside_str(rest, "*/") {
                Some(end) => {
                    *in_block = false;
                    rest = &rest[end + 2..];
                }
                None => break,
            }
            continue;
        }
        let block = find_outside_str(rest, "/*");
        let line_comment = find_outside_str(rest, "//");
        let cut = match (line_comment, block) {
            // 行注释先于块注释起点：其后整段是注释。
            (Some(c), b) if b.is_none_or(|s| c <= s) => {
                out.push_str(&rest[..c]);
                break;
            }
            (_, Some(s)) => s,
            (None, None) => {
                out.push_str(rest);
                break;
            }
            (Some(_), None) => unreachable!("上一臂已覆盖行注释先于空块注释起点"),
        };
        out.push_str(&rest[..cut]);
        *in_block = true;
        rest = &rest[cut + 2..];
    }
    Cow::Owned(out)
}

/// 扫描一份源码：每个 `Command::new(` 位点一行（只看代码部分），窗口 =
/// [本行, 下一 site) ∩ [本行, 本行 + WINDOW_LINES)。
fn scan_source(src: &str) -> Vec<Site> {
    let mut in_block = false;
    let lines: Vec<Cow<'_, str>> = src.lines().map(|l| code_part(l, &mut in_block)).collect();
    let site_idx: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.contains(SITE_NEEDLE))
        .map(|(i, _)| i)
        .collect();
    site_idx
        .iter()
        .enumerate()
        .map(|(k, &i)| {
            let next = site_idx
                .get(k + 1)
                .copied()
                .unwrap_or(lines.len())
                .min(i + WINDOW_LINES);
            let suppressed = lines[i..next]
                .iter()
                .any(|l| MARKERS.iter().any(|m| l.contains(m)));
            let joined = lines[i..(i + 3).min(lines.len())].join(" ");
            Site {
                line: i + 1,
                snippet: joined.split_whitespace().collect::<Vec<_>>().join(" "),
                key: joined
                    .chars()
                    .filter(|c| !c.is_whitespace() && *c != ',')
                    .collect(),
                suppressed,
            }
        })
        .collect()
}

/// 生产源码枚举（read_dir 结果显式排序——目录序是平台实现细节）：
/// 跳过 `tests/` 目录与 `*tests.rs` 文件（测试在 test runner 的 console 下
/// spawn，不在闸内）。
fn production_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .expect("read commands dir")
        .map(|e| e.expect("dir entry").path())
        .collect();
    entries.sort();
    for path in entries {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if path.is_dir() {
            if name != "tests" {
                production_sources(&path, out);
            }
        } else if name.ends_with(".rs") && !name.ends_with("tests.rs") {
            out.push(path);
        }
    }
}

/// 主闸：commands/ 与 crates/nemesis-tools/src 下每个未抑制位点要么被 ALLOW
/// 精确命中，要么红。
#[test]
fn commands_console_children_carry_no_window_flags_or_are_allowlisted() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    // BUG-20261226-021：扫描域从 commands/ 扩到 crates/nemesis-tools/src——
    // exec/shell 工具族四位点（shell.rs exec+taskkill、async_shell 后台
    // spawn+tasklist）是 011/017/021/025 四波横扫漏网的同族位点，闸只盖
    // commands/ 让 crates/ 面零机械保护，是漏网存活的直接条件。
    let roots: [(PathBuf, &str); 2] = [
        (manifest.join("src").join("commands"), ""),
        (
            manifest
                .join("..")
                .join("crates")
                .join("nemesis-tools")
                .join("src"),
            "tools/",
        ),
    ];
    let mut files: Vec<(String, String)> = Vec::new();
    let mut commands_count = 0usize;
    for (root, prefix) in &roots {
        let mut root_files = Vec::new();
        production_sources(root, &mut root_files);
        if prefix.is_empty() {
            commands_count = root_files.len();
        } else {
            assert!(
                root_files.len() > 3,
                "tools 源码枚举异常：仅 {} 个文件",
                root_files.len()
            );
        }
        for path in root_files {
            let rel = format!(
                "{prefix}{}",
                path.strip_prefix(root)
                    .expect("path under scan root")
                    .to_string_lossy()
                    .replace('\\', "/")
            );
            let src = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
            files.push((rel, src));
        }
    }
    assert!(
        commands_count > 20,
        "commands 源码枚举异常：仅 {commands_count} 个文件"
    );

    let mut problems = Vec::new();
    let mut allow_hits = vec![0usize; ALLOW.len()];
    for (rel, src) in &files {
        for site in scan_source(src).iter().filter(|s| !s.suppressed) {
            let matched: Vec<usize> = ALLOW
                .iter()
                .enumerate()
                .filter(|(_, (file, needle, _, _))| *file == rel && site.key.contains(needle))
                .map(|(k, _)| k)
                .collect();
            match matched.as_slice() {
                [] => problems.push(format!(
                    "{rel}:{} console 子进程 spawn 缺抑制标记：{}——补 CREATE_NO_WINDOW；\
                     属豁免（非 Windows 臂 / GUI 子系统 / 真交互）则登记 ALLOW 并注明理由",
                    site.line, site.snippet
                )),
                [k] => allow_hits[*k] += 1,
                _ => problems.push(format!(
                    "{rel}:{} 位点同时命中多条 ALLOW（文本锚重叠）：{}",
                    site.line, site.snippet
                )),
            }
        }
    }
    for ((file, needle, expected, _), hits) in ALLOW.iter().zip(&allow_hits) {
        if hits != expected {
            problems.push(format!(
                "ALLOW 陈旧：{file} `{needle}` 登记 {expected} 处，实际 {hits} 处\
                 （位点已加 flag → 删条目；文件改名 → 改文件名；新增 → 核对后改数）"
            ));
        }
    }
    assert!(
        problems.is_empty(),
        "console 子进程 spawn 漂移（BUG-20261223-025）:\n{}",
        problems.join("\n")
    );
}

/// 扫描器自身的阳性/阴性对照（零命中先怀疑扫描器坏的教训落闸）。
#[test]
fn scan_source_controls() {
    // 未抑制位点：恰好一处、判未抑制。
    let unsup = "fn a() {\n    let _ = std::process::Command::new(\"netsh\").output();\n}\n";
    let sites = scan_source(unsup);
    assert_eq!(sites.len(), 1);
    assert_eq!(sites[0].line, 2);
    assert!(!sites[0].suppressed);

    // 注释里的标记不算抑制。
    let commented = "let _ = Command::new(\"netsh\") // CREATE_NO_WINDOW\n    .output();\n";
    assert!(!scan_source(commented)[0].suppressed);

    // 块注释里的标记同样不算。
    let block = "Command::new(\"git\"); /* creation_flags(0x0800_0000) */\n";
    assert!(!scan_source(block)[0].suppressed);

    // 注释里的位点不算位点（行注释 / 文档注释 / 跨行块注释三形态）——
    // 首版实录：mod.rs 的守卫声明注释被当成位点，全仓首跑即假红。
    let commented_sites = "// 每个 `Command::new(` 位点\n/// 文档里的 Command::new(\"x\")\n\
         /* Command::new(\"y\")\n   多行块注释 Command::new(\"z\") */\n";
    assert!(scan_source(commented_sites).is_empty());

    // 块注释收尾后同一行的位点是位点（首版实录：行内块注释之后的代码被
    // 整段丢弃）。
    let after_block = "/* 说明 */ let c = Command::new(\"c\");\n";
    let sites = scan_source(after_block);
    assert_eq!(sites.len(), 1);
    assert_eq!(sites[0].line, 1);
    assert!(!sites[0].suppressed);
    let around_block = "let a = 1; /* 说明 */ let c = Command::new(\"c\"); // 尾注\n";
    let sites = scan_source(around_block);
    assert_eq!(sites.len(), 1);
    assert_eq!(sites[0].line, 1);
    // 行注释先于块注释起点：块注释不成立，其后全是注释。
    let line_first = "// 说明 /* 不是块起点\nlet c = Command::new(\"c\");\n";
    let sites = scan_source(line_first);
    assert_eq!(sites.len(), 1);
    assert_eq!(sites[0].line, 2);

    // 字符串字面量里的 `//` 不是注释起点（其后真实标记仍算）。
    let in_literal = "Command::new(\"http://x\")\n    .creation_flags(0x0800_0000);\n";
    assert!(scan_source(in_literal)[0].suppressed);

    // builder 形态：flag 在后续语句、窗口内 → 抑制。
    let builder =
        "let mut c = Command::new(\"netsh\");\n    c.creation_flags(0x0800_0000);\n    c\n";
    assert!(scan_source(builder)[0].suppressed);

    // 窗口上限：flag 落在上限之外不算。
    let far = format!(
        "Command::new(\"git\");\n{}creation_flags(0x0800_0000);",
        "\n".repeat(WINDOW_LINES)
    );
    assert!(!scan_source(&far)[0].suppressed);

    // 下一 site 截断窗口：前一位点不得借用后一位点的 flag。
    let two =
        "let a = Command::new(\"a\");\nlet b = Command::new(\"b\").creation_flags(0x0800_0000);\n";
    let sites = scan_source(two);
    assert_eq!(sites.len(), 2);
    assert!(!sites[0].suppressed);
    assert!(sites[1].suppressed);

    // 折行 + 参数尾逗号归一：`Command::new(\n  "powershell",\n)` 的文本锚
    // 仍可子串命中（首版实录：尾逗号留在 key 里，锚打不中）。
    let wrapped = "let _ = Command::new(\n    \"powershell\",\n)\n.creation_flags(0x0800_0000);\n";
    let sites = scan_source(wrapped);
    assert_eq!(sites.len(), 1);
    assert!(sites[0].suppressed);
    assert!(sites[0].key.contains("Command::new(\"powershell\")"));

    // 锚带右引号+右括号：`"kill"` 不命中 `"killall"`（豁免不外溢）。
    let killall = scan_source("Command::new(\"killall\");\n");
    assert!(!killall[0].key.contains("Command::new(\"kill\")"));

    // 阳性对照（真实源码）：cluster.rs 的 netsh 出口在场且判抑制；mod.rs
    // 只有守卫声明注释，零位点。
    let real = scan_source(include_str!("cluster.rs"));
    assert!(
        real.iter()
            .any(|s| s.suppressed && s.key.contains("Command::new(\"netsh\")")),
        "cluster.rs netsh_cmd 位点未被识别为已抑制"
    );
    let mod_sites = scan_source(include_str!("mod.rs"));
    assert!(
        mod_sites.is_empty(),
        "mod.rs 不应有位点（注释里的位点被计入）：{mod_sites:?}"
    );
}

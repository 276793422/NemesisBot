//! cli_reference 静态目录漂移守卫（BUG-20261110 → REPORT 归档）。
//!
//! 真相源 = `crate::Cli::command()`（clap 内省，feature cfg 自动跟随——
//! feature 裁掉的命令不进编译也不进断言；手写目录是超集，多出的臂无害）。
//! 不变量（nemesis-agent 的 `cli_overview`/`cli_detail` 手写目录 vs 实际 CLI）：
//! 1. 每个非 hidden 顶层命令名在概览文本中出现（词边界）；
//! 2. `cli_detail(name)` 对每个非 hidden 顶层命令返回 Ok（match 臂在场）；
//! 3. 每个非 hidden 子命令名在对应详情文本中出现（词边界）——含**嵌套
//!    子命令组递归**（depth-3+，如 `scanner clamav install` /
//!    `cluster roaming trust-add` / `forge insights promote`；目录按顶层
//!    命令单臂承载全树，BUG-20261210-023 从两层断言递归化）；
//! 4. **组块域断言**（BUG-20261210-025）：有下级的组（depth-2+），其子
//!    命令名必须出现在**本组的缩进块**里，而非详情文本任意位置——裸
//!    contains_word 会被同臂其他位置的词碰撞 vacuously 放过（`firewall
//!    add` 被 peers add 放过、`setup status` 被 ziwei 顶层 status 放过，
//!    两者都是 023 递归枚举漏网的真缺口）。
//!
//! 新增/改名命令漏更新目录时本测试红——把 mcp.rs 里「Keep data in sync」
//! 的注释自警变成机器闸。默认 feature 集 = 全量构建，本测试即覆盖全命令面。

use clap::CommandFactory;

/// 词边界包含判定（`vault` 不得被 `vaultish` 等子串假阳性命中；`-` 视为
/// 词字符——`serve` 不误命中 `mcp-serve`，`run` 不误命中 `run-time`）。
fn contains_word(haystack: &str, word: &str) -> bool {
    fn is_word_byte(b: u8) -> bool {
        b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
    }
    let hay = haystack.as_bytes();
    let needle = word.as_bytes();
    if needle.is_empty() {
        return true;
    }
    let mut from = 0;
    while let Some(rel) = haystack[from..].find(word) {
        let at = from + rel;
        let end = at + needle.len();
        let before_ok = at == 0 || !is_word_byte(hay[at - 1]);
        let after_ok = end == hay.len() || !is_word_byte(hay[end]);
        if before_ok && after_ok {
            return true;
        }
        from = at + 1;
    }
    false
}

/// 递归断言（BUG-20261210-023）：嵌套子命令组（depth-3+，如
/// `scanner clamav install` / `forge insights promote`）的每个非 hidden
/// 子命令名同样出现在根命令的 cli_detail 文本里——目录按顶层命令单臂
/// 承载全树，两层断言对三级组是盲区（015 型漂移可在深度 3 静默复发）。
///
/// 组块域断言（BUG-20261210-025）：有下级的组，子命令名不再对整个
/// `detail` 做 contains_word（会被同臂其他位置的词碰撞 vacuously 放过），
/// 而是必须落在**本组的缩进块**里。
fn assert_subcommand_word(
    detail: &str,
    root: &str,
    cmd: &clap::Command,
    problems: &mut Vec<String>,
) {
    let sub_name = cmd.get_name();
    if cmd.is_hide_set() || sub_name == "help" {
        return;
    }
    if !contains_word(detail, sub_name) {
        problems.push(format!("cli_detail[{root}] 缺子命令 `{sub_name}`"));
    }
    let children: Vec<&clap::Command> = cmd
        .get_subcommands()
        .filter(|c| !c.is_hide_set() && c.get_name() != "help")
        .collect();
    if children.is_empty() {
        return;
    }
    let blocks = group_blocks(detail, sub_name);
    if blocks.is_empty() {
        problems.push(format!(
            "cli_detail[{root}] 组 `{sub_name}` 在目录中无缩进块（组名未以行形式出现）"
        ));
        return;
    }
    let joined = blocks.join("\n");
    for child in children {
        if !contains_word(&joined, child.get_name()) {
            problems.push(format!(
                "cli_detail[{root}] 组 `{sub_name}` 缺子命令 `{}`（组块内未见）",
                child.get_name()
            ));
        }
        assert_subcommand_word(&joined, root, child, problems);
    }
}

/// 提取目录中 `group` 的缩进块：组名所在行 + 更深缩进的后续行（或同
/// 缩进、行首词仍为组名的续行——log llm/general 的多行形态）；空行或
/// 同缩进其他内容行终止。返回全部出现位置的块（组名可能在示例行再
/// 现一次——块做并集，真文档块与示例块都算在场证据）。
fn group_blocks(detail: &str, group: &str) -> Vec<String> {
    let lines: Vec<&str> = detail.lines().collect();
    fn indent_of(l: &str) -> usize {
        l.len() - l.trim_start_matches(' ').len()
    }
    fn first_word(l: &str) -> &str {
        l.trim_start_matches(' ')
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
            .next()
            .unwrap_or("")
    }
    let mut blocks = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if !contains_word(line, group) {
            continue;
        }
        let ind = indent_of(line);
        let mut block = String::from(*line);
        for l in lines.iter().skip(i + 1) {
            if l.trim().is_empty() {
                break;
            }
            let li = indent_of(l);
            if li > ind || (li == ind && first_word(l) == group) {
                block.push('\n');
                block.push_str(l);
            } else {
                break;
            }
        }
        blocks.push(block);
    }
    blocks
}

#[test]
fn contains_word_boundaries() {
    assert!(contains_word("run and run-time checks", "run"));
    assert!(contains_word("| vault |", "vault"));
    assert!(!contains_word("run-time", "run"));
    assert!(!contains_word("vaultish", "vault"));
    assert!(!contains_word("mcp-serve", "serve"));
    assert!(contains_word("mcp-serve", "mcp-serve"));
}

#[test]
fn cli_reference_catalog_covers_all_commands() {
    let cli = crate::Cli::command();
    let overview = nemesis_agent::loop_tools::cli_overview();
    let mut problems: Vec<String> = Vec::new();

    // 权威命令树打印（`-- --nocapture` 可见）：目录作者的对照源，也是
    // 失败现场的第一手证据（哪些命令/子命令在真实 CLI 里）。
    println!("=== clap CLI tree (authoritative; hidden lines skipped by assertions) ===");
    for cmd in cli.get_subcommands() {
        let name = cmd.get_name();
        let hidden = cmd.is_hide_set();
        let about = cmd.get_about().map(|a| a.to_string()).unwrap_or_default();
        let aliases: Vec<&str> = cmd.get_all_aliases().collect();
        println!(
            "CMD\t{name}\thidden={hidden}\taliases=[{}]\tabout={about}",
            aliases.join(",")
        );
        for sub in cmd.get_subcommands() {
            let sabout = sub.get_about().map(|a| a.to_string()).unwrap_or_default();
            println!(
                "  SUB\t{}\thidden={}\tabout={sabout}",
                sub.get_name(),
                sub.is_hide_set()
            );
        }
    }

    for cmd in cli.get_subcommands() {
        let name = cmd.get_name();
        if cmd.is_hide_set() || name == "help" {
            continue;
        }
        if !contains_word(&overview, name) {
            problems.push(format!("cli_overview 缺命令 `{name}`"));
        }
        match nemesis_agent::loop_tools::cli_detail(name) {
            Ok(detail) => {
                for sub in cmd.get_subcommands() {
                    assert_subcommand_word(&detail, name, sub, &mut problems);
                }
            }
            Err(_) => problems.push(format!("cli_detail 缺命令 `{name}` 的臂")),
        }
    }

    assert!(
        problems.is_empty(),
        "cli_reference 静态目录漂移（真相源=clap Cli 枚举，共 {} 处缺口）:\n  {}",
        problems.len(),
        problems.join("\n  ")
    );
}

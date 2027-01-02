//! Shell 命令前缀归约。
//!
//! 把完整命令行归约成可读前缀（`cargo build --release --features foo` →
//! `cargo build *`），供审批 pattern 记忆与前缀粒度审批匹配
//! 生成/展示 pattern 用。纯函数、无状态，不参与 deny 管线判断。
//!
//! 归约规则：
//! 1. 分词（识别单双引号，引号剥除内容保留；不支持引号内反斜杠转义——
//!    Windows 路径反斜杠照字面保留，这正是本项目的常见形态）。
//! 2. 跳过头部 `VAR=value` 环境变量前缀与**透传包装器**及其选项
//!    （`env`/`nice`/`nohup`/`time`/`command`/`exec`/`call`，名录见
//!    [`PASS_THROUGH_WRAPPERS`]）：`FOO=1 cargo build`、`env FOO=1 git
//!    push` 与 `cargo build`/`git push` 同判——包装器不改变内层命令。
//!    归约端、匹配端、审批记忆读写两侧共用同一判定核心
//!    （[`head_skip`]）——只改一侧 = 另一侧被一个包装头绕过。包装器
//!    选项不可解析（`env -S`、未建模选项）= **不透明**：内层命令对
//!    静态分析不可见，归约端返回空串（不派生记忆规则），匹配端一律
//!    人工确认（不落 allow 规则、不走 `exec_unknown_policy=allow`
//!    静默放行）。
//! 3. 查静态 arity 表（最长匹配优先）：命中 → 保留对应 token 数；
//!    未命中 → 退首 token。
//! 4. 剩余 token 数 ≤ 保留数 → 原样输出整个命令（不加 ` *`，
//!    此时命令本身已是完整可枚举 pattern）；否则截断补 ` *`。
//! 5. 敏感 flag 细化：命令行含 [`SENSITIVE_FLAGS`] 而保留前缀
//!    不含 → 把 flag 插入 pattern 前缀尾部再补 ` *`（`git push origin
//!    main --force` → `git push --force *`）——破坏力升级维度必须成为
//!    pattern 的显式组成部分，否则「批准过一次 push」就罩住后续 force
//!    push。读侧对称臂在 `approval_rules::matches_rule`（flag 命令不
//!    命中无 flag pattern）。
//!
//! 已知边界：大小写敏感（`Git` ≠ `git`）；`cmd /c`、`powershell -Command`
//! 等 shell 包装不展开（包装内命令按首 token 退化）；引号值恰好撞
//! flag 名（`git commit -m "--force"`）会被判敏感——宁可多细化（多弹
//! 一次卡，安全方向）不做引号态追踪；`sudo` 刻意不入透传名录（提权
//! 边界，保持原语义：`sudo *` 仍按包装头归约）。

/// 命令分词：按空白切分，识别单/双引号（引号剥除、内容保留）。
/// 引号内空白不切分；引号内反斜杠不转义（照字面保留）。
pub fn tokenize_command(cmd: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut has_content = false;

    for ch in cmd.chars() {
        match ch {
            '\'' if !in_double => {
                in_single = !in_single;
                has_content = true;
            }
            '"' if !in_single => {
                in_double = !in_double;
                has_content = true;
            }
            c if c.is_whitespace() && !in_single && !in_double => {
                if has_content || !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                    has_content = false;
                }
            }
            c => {
                cur.push(c);
                has_content = true;
            }
        }
    }
    if has_content || !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

/// 顶层复合命令分段（CMD-12，；复检批加固）。
///
/// 在**原文**上按顶层操作符切分：`&&` / `||` / `;` / `|` / `&` / 换行。
/// 引号感知（同 [`tokenize_command`]：单双引号内不切分；不支持引号内
/// 反斜杠转义）。段各自 trim，空段（连续操作符）跳过。
///
/// **单引号引号域按平台取舍**（BUG-20261203-047）：Windows 主执行路径
/// 是 cmd.exe（消费方 `cmd /C` 直传原文），cmd **不认 `'`**——平衡单
/// 引号内的 `|`/`&&` 在真实解析下是活操作符，quote-aware 单段假象曾让
/// 审批记忆 auto-allow 整体击穿（`git status *` 规则罩住
/// `git status 'x|calc.exe '`，弹卡审批被跳过）。Windows 上 `'` 按普通
/// 字符进段、引号内操作符真切分（与下方盲切同方向：对齐真实解析器）；
/// POSIX 执行路径（`sh -c`）单引号是真引号，保持引号感知（`sh` 下引号
/// 内操作符确实不是操作符，单段 = 真实语义）。双引号两平台同语义
/// （cmd 与 sh 都认 `"`），引号域不变。
///
/// **引号不闭合 → 退 quote-blind 盲切**（复检批改向）：视引号为普通字符
/// 照切操作符。方向论证：不平衡引号在 POSIX shell 本身就是残命令（bash
/// 等 EOF 直接失败，切错无害）；在 cmd.exe（本项目 Windows 主执行路径）
/// `'` 根本不是引号——`echo don't && git push` 的 `&&` 真切分，盲切恰好
/// 对齐真实解析器。旧 fallback「退单段」是 fail-open：deny 整串锚定打
/// 不中非首段，一个撇号就能整体击穿用户 deny 规则。**不是 shell 解析器**
/// ——只认顶层操作符字面形态；`2>&1`（`&` 前导 `>`）与 `&>`（`&` 后继
/// `>`，bash 双向重定向）这类重定向中的 `&` 不切分。
///
/// 消费语义（两端不对称是刻意的）：
/// - deny/ask（ABAC 规则）：**任一段命中即拦**（另并整串锚定兜底，见
///   auditor）——整串锚定打不中非首段（`echo hi && rm -rf y` 曾逃过
///   `rm -rf *`）。
/// - allow（审批 pattern 记忆）：**全部段命中才放**——`cd *` 不得罩住
///   `cd x && rm -rf y` 的删除段。
/// - 归约（[`crate::approval_rules::pattern_for`]）：复合命令不构成
///   前缀规则（单一 pattern 表达不了全段语义，宁拒绝不放宽）。
pub fn command_segments(cmd: &str) -> Vec<String> {
    // 单引号引号域仅 POSIX：Windows（cmd.exe 执行路径）`'` 是字面量，
    // 不进引号域（BUG-20261203-047）。
    let single_quote_aware = !cfg!(target_os = "windows");
    let (segments, balanced) = scan_segments(cmd, true, single_quote_aware);
    if balanced {
        return finish_segments(segments);
    }
    // 引号不闭合 → quote-blind 盲切（fail-closed 方向：deny 侧宁可多切，
    // 切错段至多伤 allow 自动放行 UX；不切则 deny 整体失明）。Windows 下
    // `"` 不闭合同样走此臂（`'` 已按字面量进段，不影响 balanced 判定）。
    let (segments, _) = scan_segments(cmd, false, false);
    finish_segments(segments)
}

/// 引号感知（`quote_aware=true`）或盲切（`false`）的一遍扫描。返回
/// （原始段列表，引号是否闭合）。`quote_aware=false` 时 `'`/`"` 按普通
/// 字符进段——盲切模式不存在「引号内」概念，操作符一律切。
///
/// `single_quote_aware=false`（Windows/cmd.exe 形态）时 `'` 视同普通
/// 字符（cmd 不认单引号），只有 `"` 进引号域；`quote_aware=false` 时
/// 本参数无效果（盲切无引号概念）。
fn scan_segments(cmd: &str, quote_aware: bool, single_quote_aware: bool) -> (Vec<String>, bool) {
    let mut segments = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut prev_char: Option<char> = None;

    let mut chars = cmd.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\'' if quote_aware && single_quote_aware && !in_double => {
                in_single = !in_single;
                cur.push(ch);
                prev_char = Some(ch);
            }
            '"' if quote_aware && !in_single => {
                in_double = !in_double;
                cur.push(ch);
                prev_char = Some(ch);
            }
            ';' | '\n' | '\r' if !in_single && !in_double => {
                segments.push(std::mem::take(&mut cur));
                prev_char = None;
            }
            '&' | '|' if !in_single && !in_double => {
                // 重定向形态的 `&`/`|` 不是操作符：`2>&1`（前导 `>`）、
                // `&>file`（后继 `>`，bash 合并重定向）、`>|file`（`|`
                // 前导 `>`，bash 强制覆盖）、`<&0`（前导 `<`，bash fd 复制
                // ——`cmd <&0` 此前把 `&` 当操作符切出假段 `&0`）均随段保留。
                if (ch == '&'
                    && (prev_char == Some('>')
                        || prev_char == Some('<')
                        || chars.peek() == Some(&'>')))
                    || (ch == '|' && prev_char == Some('>'))
                {
                    cur.push(ch);
                    prev_char = Some(ch);
                    continue;
                }
                segments.push(std::mem::take(&mut cur));
                if ch == chars.peek().copied().unwrap_or('\0') {
                    chars.next(); // `&&` / `||` 整体消费
                }
                prev_char = None;
            }
            c => {
                cur.push(c);
                prev_char = Some(c);
            }
        }
    }
    segments.push(cur);
    (segments, !in_single && !in_double)
}

/// 段后处理：trim、空段跳过、相邻等值段去重。
fn finish_segments(segments: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = segments
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    out.dedup();
    out
}

/// 剥头部透明前缀：`VAR=value` 环境变量赋值与透传包装器（及其选项）。
/// 匹配端整串兜底与归约端 [`reduce_command`] 同语义——`FOO=1 git push`、
/// `env FOO=1 git push` 必须与 `git push` 同判，否则锚定 deny 被一个
/// env/包装头绕过而 allow 记忆规则反而重新弹卡。判定核心是 token 级的
/// [`head_skip`]（与 [`strip_env_tokens`] 共用）。
/// 输入须是 `trim` 过的段；输出从首个「真命令」token 起的后缀切片
/// （全赋值/全包装选项 → 空串）。撞上不透明包装器即停（包装器名保留
/// 为首词，调用方按未剥形态匹配）。
pub fn strip_env_assignments(segment: &str) -> &str {
    let mut rest = segment;
    loop {
        let words: Vec<&str> = rest.split_whitespace().collect();
        match head_skip(&words) {
            HeadSkip::Skip(n) => match word_start(rest, n) {
                Some(pos) => rest = rest[pos..].trim_start(),
                None => return "",
            },
            _ => return rest,
        }
    }
}

/// 原串第 n 个（0 起）非空白词的起始字节偏移；词数不足返回 `None`。
fn word_start(s: &str, n: usize) -> Option<usize> {
    let mut idx = 0usize;
    let mut in_word = false;
    for (pos, ch) in s.char_indices() {
        if ch.is_whitespace() {
            in_word = false;
        } else if !in_word {
            if idx == n {
                return Some(pos);
            }
            idx += 1;
            in_word = true;
        }
    }
    None
}

/// 透传包装器名录（basename，ASCII 大小写无关、可带 `.exe` 后缀）。包装器
/// 只为内层命令提供环境变量/调度优先级/会话保持/计时/命令解析方式，
/// 内层命令原样执行——静态规则必须看穿到内层命令，否则一个包装头就让
/// 段首 token 判定全部落空（deny/ask 规则不命中、allow 规则罩不住、
/// 危险 flag/env 扫描看不见内层命令），最终落 `exec_unknown_policy`
/// 静默放行。
///
/// **`sudo` 刻意不入名录**：提权是语义变化不是透传，`sudo *` 记忆规则
/// 保持包装头粒度。其余未入名录的包装族（`xargs`/`watch`/`timeout`/
/// `bash -c`/`cmd /c`/`powershell -Command` 等）同样保持原语义。
///
/// **`wsl`（B48 五形态批次）**：`wsl [选项] [命令]` 命令执行面是透传
/// （`wsl rm -rf build` 在 Linux 侧执行 rm——宿主侧规则看不见 = r14
/// B48 语料 wrap008 漏网形态）。选项文法只建模**命令执行面**（
/// `-d/-u/--cd/--shell-type` 带参、`-e/--exec` 选项段结束符、`--`）；
/// 管理子命令面（`--import/--export/--set-version` 等多参选项）不
/// 建模 → Opaque fail-closed（不透传，落出口闸）。`wsl bash -c "…"`
/// 解释器载荷形态是既有边界（载荷判定归引号展平 flag 扫描与出口
/// 闸，rm 族段头 gated 的 r14 拍板范围）。
const PASS_THROUGH_WRAPPERS: &[&str] = &[
    "env", "nice", "nohup", "time", "command", "exec", "call", "wsl",
];

/// 头部透明跳过判定（[`head_skip`] 的产物）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeadSkip {
    /// 首 token 既非 env 赋值、也非可透传的包装器（含裸包装器：后面没有
    /// 内层命令可执行，如单独的 `env`、`time /t`）
    None,
    /// 跳过 n 个 token 后是内层命令
    Skip(usize),
    /// 首 token 是透传包装器，但其选项不可解析（`env -S`、未建模选项）
    Opaque,
}

/// 包装器选项解析结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WrapperOpts {
    /// 包装器名 + 其选项共占 n 个 token
    Span(usize),
    /// 选项之后没有任何 token（无内层命令可执行）
    Bare,
    /// 选项不可解析
    Opaque,
}

/// token 的 basename（最后一个 `/` 或 `\` 之后）并剥 `.exe` 后缀。
fn program_base(tok: &str) -> &str {
    let base = tok.rsplit(['/', '\\']).next().unwrap_or("");
    const EXE: &str = ".exe";
    let cut = base.len().checked_sub(EXE.len());
    match cut.and_then(|c| base.get(c..)) {
        Some(suffix) if suffix.eq_ignore_ascii_case(EXE) => &base[..base.len() - EXE.len()],
        _ => base,
    }
}

/// 首 token 是透传包装器时返回其规范名。
fn pass_through_wrapper(tok: &str) -> Option<&'static str> {
    let base = program_base(tok);
    PASS_THROUGH_WRAPPERS
        .iter()
        .copied()
        .find(|w| base.eq_ignore_ascii_case(w))
}

/// `-[0-9]+`（nice 的紧贴数值形态，如 `-10`）。
fn is_neg_number(tok: &str) -> bool {
    match tok.strip_prefix('-') {
        Some(digits) => !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()),
        None => false,
    }
}

/// 解析透传包装器的选项段。返回 [`WrapperOpts::Span`] 时下标 `< n` 的
/// token 全部是包装器名与选项；解析不了的选项一律 [`WrapperOpts::Opaque`]
/// （fail-closed：猜错选项文法 = 把选项参数当命令头 = 又一次静默放行）。
/// 包装器停选项的语义按各自实现：`--` 结束；首个非选项 token 结束
/// （GNU `env`/`nice` 的 getopt 带 `+` 前缀，不重排选项）。
fn wrapper_opts<T: AsRef<str>>(kind: &str, tokens: &[T]) -> WrapperOpts {
    // 三张语法表：无参选项 / 占下一 token 的带参选项 / 紧贴值前缀
    let (no_arg, arg_next, inline): (&[&str], &[&str], &[&str]) = match kind {
        "env" => (
            &[
                "-",
                "-i",
                "--ignore-environment",
                "-0",
                "--null",
                "-v",
                "--help",
                "--version",
            ],
            &["-u", "--unset", "-C", "--chdir"],
            &["-u", "-C", "--unset=", "--chdir="],
        ),
        "nice" => (
            &["--help", "--version"],
            &["-n", "--adjustment"],
            &["-n", "--adjustment="],
        ),
        "nohup" => (&["--help", "--version"], &[], &[]),
        // GNU time（usr/bin/time；shell 内建 time 无选项）：`-o FILE`/
        // `-f FORMAT` 带参，其余无参。词表以 GNU 实现为据——曾误收
        // `-c`/`--cwd`（env 的 `--chdir` 语法串台）：`time -c git push
        // --force` 把 `git` 当选项参数吞掉，内层命令头错位成 `push`，
        // 危险 flag 扫描与规则全部落空。
        "time" => (
            &[
                "-p",
                "-v",
                "-q",
                "-a",
                "-?",
                "--portability",
                "--verbose",
                "--quiet",
                "--append",
                "--help",
                "--version",
                // Windows cmd.exe 内建 `time /t`（只显示时间，无内层命令）
                "/t",
            ],
            &["-o", "--output", "-f", "--format"],
            &["-o", "-f", "--output=", "--format="],
        ),
        "command" => (&["-p", "-v", "-V"], &[], &[]),
        // exec（bash 内建）：`-c`/`-l` 无参、`-a name` 带参；call（cmd.exe
        // 内建）无选项
        "exec" => (&["-c", "-l"], &["-a"], &[]),
        // wsl（Windows Subsystem for Linux，B48 五形态批次）：命令执行
        // 面透传——`-d DISTRO`/`-u USER`/`--cd DIR`/`--shell-type T` 带
        // 参；`-e`/`--exec` 是「不经 shell 直接执行」——其后就是内层
        // 命令本身（不能按带参选项吞掉，见下方特判）；`--` 之后全透
        // 传。管理子命令面（`--import`/`--export`/`--set-version` 等
        // 多参选项与 `--list`/`--status` 管理形态）刻意不建模 → 未命
        // 中任何表项 = Opaque fail-closed（不透传，落出口闸）——猜错
        // 管理面文法把载荷当命令头比不透传更危险。
        "wsl" => (
            &["-?", "--help", "--version"],
            &[
                "-d",
                "--distribution",
                "-u",
                "--user",
                "--cd",
                "--shell-type",
            ],
            &[],
        ),
        // call 无选项
        _ => (&[], &[], &[]),
    };
    let eq = |i: usize, lit: &str| tokens[i].as_ref().eq_ignore_ascii_case(lit);
    let inline_hit = |i: usize| {
        let t = tokens[i].as_ref();
        inline.iter().any(|p| {
            t.len() > p.len()
                && t.get(..p.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(p))
        })
    };
    let mut i = 1;
    while i < tokens.len() {
        let tok = tokens[i].as_ref();
        if tok == "--" {
            i += 1;
            break;
        }
        let looks_option =
            tok.starts_with('-') || (kind == "time" && tok.eq_ignore_ascii_case("/t"));
        if !looks_option {
            // 赋值或内层命令：选项段结束
            break;
        }
        if no_arg.iter().any(|lit| eq(i, lit)) || (kind == "nice" && is_neg_number(tok)) {
            i += 1;
            continue;
        }
        // wsl `-e`/`--exec`：「不经 shell 直接执行」——其后就是内层
        // 命令本身，选项段到此结束（按带参选项处理会把 `wsl -e rm
        // -rf x` 的 rm 吞成选项参数、内层错位成 `-rf`，规则全部落空）。
        if kind == "wsl" && (tok == "-e" || tok == "--exec") {
            i += 1;
            break;
        }
        if arg_next.iter().any(|lit| eq(i, lit)) {
            // 带参选项占两格后**继续**解析：后面可能还有选项
            // （`env -u FOO -i git log`——遇首个带参选项就收尾会把余下的
            // `-i` 当成内层命令头，内层命令整体错位、规则全部落空）。
            if i + 1 >= tokens.len() {
                return WrapperOpts::Bare;
            }
            i += 2;
            continue;
        }
        if inline_hit(i) {
            i += 1;
            continue;
        }
        return WrapperOpts::Opaque;
    }
    WrapperOpts::Span(i)
}

/// 头部透明跳过核心（归约端、匹配端、审批记忆读写两侧的唯一判定点）：
/// 首 token 是 env 赋值 → 跳 1 个；是透传包装器 → 跳包装器名 + 选项 +
/// 其后的连续赋值；判定一律在**已分词的 token** 上做（引号已在分词时
/// 剥除，带空格的选项值边界不丢）。
fn head_skip<T: AsRef<str>>(tokens: &[T]) -> HeadSkip {
    let Some(first) = tokens.first().map(AsRef::as_ref) else {
        return HeadSkip::None;
    };
    if is_env_assignment(first) {
        return HeadSkip::Skip(1);
    }
    let Some(kind) = pass_through_wrapper(first) else {
        return HeadSkip::None;
    };
    let n = match wrapper_opts(kind, tokens) {
        WrapperOpts::Bare => return HeadSkip::None,
        WrapperOpts::Opaque => return HeadSkip::Opaque,
        WrapperOpts::Span(n) => n,
    };
    let mut i = n;
    // 包装器之后的赋值位：`env` 按 POSIX 语义认「含 `=` 的前导参数」
    // （首个不含 `=` 的参数才是内层命令；名合法性由 env 自己把关——
    // `env 1FOO=1 git push --force` 若 env 拒名则不执行、若接受则照常
    // 是 git push，两种结果都必须按内层命令判定）；其余来源（裸前缀
    // 赋值由 shell 要求合法标识符）维持 [`is_env_assignment`]。
    while i < tokens.len()
        && (if kind == "env" {
            tokens[i].as_ref().contains('=')
        } else {
            is_env_assignment(tokens[i].as_ref())
        })
    {
        i += 1;
    }
    if i < tokens.len() {
        HeadSkip::Skip(i)
    } else {
        HeadSkip::None
    }
}

/// 透明前缀的终点：首个「真命令」token 的下标，以及是否撞上不透明
/// 包装器（撞上时下标处就是那个包装器名本身）。
pub(crate) fn transparent_start<T: AsRef<str>>(tokens: &[T]) -> (usize, bool) {
    let mut i = 0;
    loop {
        match head_skip(&tokens[i..]) {
            HeadSkip::Skip(n) => i += n,
            HeadSkip::Opaque => return (i, true),
            HeadSkip::None => return (i, false),
        }
    }
}

/// 命令行任一顶层段的头部是不透明包装器（透传包装器 + 选项不可解析）。
/// 消费方：auditor 不透明闸（不落 allow 规则/静默放行）与
/// `approval_rules::matches_rule`（任何记忆规则不命中）。判定走与
/// [`crate::matcher::exec_rule_prepare`] 相同的 token 预处理
/// （[`analysis_tokens`]），两侧结论恒一致。
pub fn has_opaque_wrapper(cmd: &str) -> bool {
    command_segments(cmd).iter().any(|seg| {
        let tokens = analysis_tokens(seg);
        transparent_start(&tokens).1
    })
}

/// 静态分析的 token 预处理：引号感知分词 + 逐 token 归一化（与匹配端
/// 整段归一化同一函数，NFKC/小写形态的赋值键、包装器名照样识别）。
pub(crate) fn analysis_tokens(seg: &str) -> Vec<String> {
    tokenize_command(seg)
        .into_iter()
        .map(|t| crate::matcher::normalize_exec_command(&t))
        .collect()
}

/// 静态 arity 表：key（空格连接的前缀）→ 保留 token 数（含 key 自身）。
/// 匹配时最长 key 优先。未命中的命令退首 token。
static ARITY_TABLE: &[(&str, usize)] = &[
    // 多 token 键（最长匹配优先于下方单 token 键）
    ("npm run", 3),
    ("npm exec", 3),
    ("pnpm run", 3),
    ("yarn run", 3),
    ("docker compose", 3),
    // Rust
    ("cargo", 2),
    ("rustup", 2),
    // JS/TS 生态
    ("npm", 2),
    ("npx", 2),
    ("pnpm", 2),
    ("yarn", 2),
    ("bun", 2),
    ("bunx", 2),
    ("deno", 2),
    ("node", 2),
    // Python 生态
    ("python", 2),
    ("python3", 2),
    ("pip", 2),
    ("pip3", 2),
    ("uv", 2),
    ("poetry", 2),
    // 其他语言工具链
    ("go", 2),
    ("dotnet", 2),
    ("flutter", 2),
    ("gradle", 2),
    ("mvn", 2),
    ("make", 2),
    ("cmake", 2),
    // 容器 / 编排
    ("docker", 2),
    ("docker-compose", 2),
    ("podman", 2),
    ("kubectl", 2),
    ("helm", 2),
    // git / 平台 CLI
    ("git", 2),
    ("gh", 2),
    ("adb", 2),
    // 包管理 / 系统服务
    ("apt", 2),
    ("apt-get", 2),
    ("dnf", 2),
    ("yum", 2),
    ("pacman", 2),
    ("brew", 2),
    ("winget", 2),
    ("choco", 2),
    ("scoop", 2),
    ("systemctl", 2),
];

/// env 变量名判定（`[A-Za-z_][A-Za-z0-9_]*`）。消费方：[`is_env_assignment`]
/// 与 matcher 侧的 env 赋值键收集（[`crate::matcher::env_assignment_keys`]
/// ——任意位置的 `KEY=value` / PowerShell `$env:KEY=value` 形态）。
pub(crate) fn is_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    let first_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    !name.is_empty() && first_ok && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `VAR=value` 环境变量前缀判定：`IDENT=`（值任意，可为空）。
fn is_env_assignment(token: &str) -> bool {
    let Some(eq) = token.find('=') else {
        return false;
    };
    if eq == 0 {
        return false;
    }
    is_env_name(&token[..eq])
}

/// 敏感 flag 表（B26，单一真相源——写侧 [`reduce_command`] 细化与读侧
/// `approval_rules::matches_rule` 排除共用）：把既有命令从安全形态升级
/// 为破坏形态的**长标志**。初版只收三件，宁窄勿宽；短标志 `-f` 明确
/// 暂缓（`grep -f` / `ffmpeg -f` / `xargs -f` 等大量命令的 `-f` 不是
/// force 语义，全局敏感 = 审批疲劳反噬机制信任；后续实测破坏场景再
/// 按命令族特判）。
pub(crate) static SENSITIVE_FLAGS: &[&str] = &["--force", "--hard", "--no-verify"];

/// 收集 token 序列中的敏感 flag（按出现顺序，去重）。读侧匹配端在
/// **tokenize + 剥 env 头之后**调用（与归约端口径一致）。
pub(crate) fn sensitive_flags_in(tokens: &[String]) -> Vec<&'static str> {
    let mut out = Vec::new();
    for t in tokens {
        if let Some(f) = SENSITIVE_FLAGS.iter().find(|f| *f == t)
            && !out.contains(f)
        {
            out.push(*f);
        }
    }
    out
}

/// 剥 token 序列头部的透明前缀：`VAR=value` 环境变量赋值与透传包装器
/// 及其选项（统一定义：写侧 [`reduce_command`] 与读侧
/// `approval_rules::matches_rule` 都在**tokenize 之后**剥——在原串上剥的
/// [`strip_env_assignments`] 看见的首 token 带引号（`"FOO=1" cargo
/// test`），`is_env_assignment` 判非 env，读侧剥不掉而写侧剥了 = 归约
/// 规则永远弹卡）。撞上不透明包装器即停：返回的切片首 token 就是
/// 包装器名，调用方须先看 [`transparent_start`] 的不透明位。
pub fn strip_env_tokens(tokens: &[String]) -> &[String] {
    &tokens[transparent_start(tokens).0..]
}

/// 把命令行归约成可读前缀 pattern（详见模块文档）。
///
/// 例：`cargo build --release` → `cargo build *`；`git status` → `git status`；
/// `unknown-tool --flag` → `unknown-tool *`；`nohup cargo test` →
/// `cargo test *`；空串 → 空串。**不透明包装器头**（`env -S …`）返回
/// 空串：内层命令不可见，不派生任何记忆规则（空 pattern 在
/// `approval_rules::pattern_for` 不成规则）。
pub fn reduce_command(cmd: &str) -> String {
    let tokens = tokenize_command(cmd);
    let (start, opaque) = transparent_start(&tokens);
    if opaque {
        return String::new();
    }
    // 跳过头部透明前缀（输出同样不含它们，pattern 更可复用）
    let rest = &tokens[start..];
    if rest.is_empty() {
        return String::new();
    }

    // 最长匹配：遍历表，取 key token 数最大且完全前缀匹配的条目
    let mut keep = 1usize;
    for (key, arity) in ARITY_TABLE {
        let key_tokens: Vec<&str> = key.split_whitespace().collect();
        if key_tokens.len() > rest.len() {
            continue;
        }
        if rest.iter().zip(key_tokens.iter()).all(|(t, k)| t == k) && *arity > keep {
            keep = *arity;
        }
    }

    if rest.len() <= keep {
        rest.join(" ")
    } else {
        let prefix = &rest[..keep];
        // 写侧臂：命令含敏感 flag 而保留前缀不含 → flag 插入前缀
        // 尾部（`git push origin main --force` → `git push --force *`）。
        // flag 已在 prefix（`git push --force x`）或无 flag → 原形态。
        let missing: Vec<&str> = sensitive_flags_in(rest)
            .into_iter()
            .filter(|f| !prefix.iter().any(|t| t == f))
            .collect();
        if missing.is_empty() {
            format!("{} *", prefix.join(" "))
        } else {
            let mut full: Vec<&str> = prefix.iter().map(String::as_str).collect();
            full.extend(missing);
            format!("{} *", full.join(" "))
        }
    }
}

#[cfg(test)]
mod b26_flag_tests;
#[cfg(test)]
mod cov_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod wrapper_tests;

//! Shell 命令前缀归约。
//!
//! 把完整命令行归约成可读前缀（`cargo build --release --features foo` →
//! `cargo build *`），供审批 pattern 记忆与前缀粒度审批匹配
//! 生成/展示 pattern 用。纯函数、无状态，不参与 deny 管线判断。
//!
//! 归约规则：
//! 1. 分词（识别单双引号，引号剥除内容保留；不支持引号内反斜杠转义——
//!    Windows 路径反斜杠照字面保留，这正是本项目的常见形态）。
//! 2. 跳过头部 `VAR=value` 环境变量前缀（`FOO=1 cargo build` 与
//!    `cargo build` 归约出同一 pattern，pattern 更可复用）。
//! 3. 查静态 arity 表（最长匹配优先）：命中 → 保留对应 token 数；
//!    未命中 → 退首 token。
//! 4. 剩余 token 数 ≤ 保留数 → 原样输出整个命令（不加 ` *`，
//!    此时命令本身已是完整可枚举 pattern）；否则截断补 ` *`。
//! 5. 敏感 flag 细化（B26）：命令行含 [`SENSITIVE_FLAGS`] 而保留前缀
//!    不含 → 把 flag 插入 pattern 前缀尾部再补 ` *`（`git push origin
//!    main --force` → `git push --force *`）——破坏力升级维度必须成为
//!    pattern 的显式组成部分，否则「批准过一次 push」就罩住后续 force
//!    push。读侧对称臂在 `approval_rules::matches_rule`（flag 命令不
//!    命中无 flag pattern）。
//!
//! 已知边界：大小写敏感（`Git` ≠ `git`）；`cmd /c`、`powershell -Command`
//! 等 shell 包装不展开（包装内命令按首 token 退化）；引号值恰好撞
//! flag 名（`git commit -m "--force"`）会被判敏感——宁可多细化（多弹
//! 一次卡，安全方向）不做引号态追踪。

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

/// 剥头部 `VAR=value` 环境变量前缀（匹配端与归约端
/// [`reduce_command`] 同语义——`FOO=1 git push` 必须与 `git push` 同判，
/// 否则锚定 deny 被一个 env 前缀绕过而 allow 记忆规则反而重新弹卡）。
/// 输入须是 `trim` 过的段；输出从首个非 env token 起的后缀切片
/// （全 env token → 空串）。
pub fn strip_env_assignments(segment: &str) -> &str {
    let mut rest = segment;
    while let Some(token) = rest.split_whitespace().next() {
        if !is_env_assignment(token) {
            break;
        }
        match rest.find(token) {
            // token 是首词：跳过它与其后空白
            Some(pos) => rest = rest[pos + token.len()..].trim_start(),
            None => break,
        }
    }
    rest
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

/// `VAR=value` 环境变量前缀判定：`IDENT=`（值任意，可为空）。
fn is_env_assignment(token: &str) -> bool {
    let Some(eq) = token.find('=') else {
        return false;
    };
    if eq == 0 {
        return false;
    }
    let name = &token[..eq];
    let mut chars = name.chars();
    let first_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    first_ok && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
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

/// 剥 token 序列头部的 `VAR=value` 环境变量前缀（统一定义：
/// 写侧 [`reduce_command`] 与读侧 `approval_rules::matches_rule` 都在
/// **tokenize 之后**剥——在原串上剥的 [`strip_env_assignments`] 看见的
/// 首 token 带引号（`"FOO=1" cargo test`），`is_env_assignment` 判非
/// env，读侧剥不掉而写侧剥了 = 归约规则永远弹卡）。
pub fn strip_env_tokens(tokens: &[String]) -> &[String] {
    let start = tokens.iter().take_while(|t| is_env_assignment(t)).count();
    &tokens[start..]
}

/// 把命令行归约成可读前缀 pattern（详见模块文档）。
///
/// 例：`cargo build --release` → `cargo build *`；`git status` → `git status`；
/// `unknown-tool --flag` → `unknown-tool *`；空串 → 空串。
pub fn reduce_command(cmd: &str) -> String {
    let tokens = tokenize_command(cmd);
    // 跳过头部 VAR=value 前缀（输出同样不含它们，pattern 更可复用）
    let rest = strip_env_tokens(&tokens);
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
        // B26 写侧臂：命令含敏感 flag 而保留前缀不含 → flag 插入前缀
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

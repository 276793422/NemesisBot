//! Pattern matching utilities for security rules.
//!
//! Provides wildcard/glob matching for file paths, command patterns, and domain patterns.
//! Matches the Go implementation in `module/security/matcher.go`.

use unicode_normalization::UnicodeNormalization;

/// Check if a target matches a pattern with wildcard support.
///
/// Supported wildcards:
/// - `*` matches any sequence within a single directory level (e.g., `*.key`, `D:/123/*.key`)
/// - `**` matches any sequence across multiple directory levels (e.g., `D:/123/**.key`)
/// - No wildcard: exact match (e.g., `/etc/passwd`)
///
/// Special case: patterns without a directory separator and containing wildcards
/// (e.g., `*.key`) match globally across all directories.
///
/// # Examples
/// ```
/// use nemesis_security::matcher::match_pattern;
/// assert!(match_pattern("*.key", "/home/user/test.key"));
/// assert!(match_pattern("D:/123/*.key", "D:/123/test.key"));
/// assert!(match_pattern("/etc/passwd", "/etc/passwd"));
/// ```
pub fn match_pattern(pattern: &str, target: &str) -> bool {
    // Normalize path separators to /
    let pattern = normalize_path(pattern);
    let target = normalize_path(target);

    // If no wildcards, do exact match
    if !pattern.contains('*') {
        return pattern == target;
    }

    // Special case: if pattern has no directory separator and has wildcards,
    // it's a global pattern - prepend ** to match across all directories.
    if !pattern.contains('/') {
        return do_match(&format!("**{}", pattern), &target);
    }

    do_match(&pattern, &target)
}

/// Normalize path separators to forward slash.
fn normalize_path(path: &str) -> String {
    path.replace('\\', "/")
}

/// 文件/注册表路径规则匹配（auditor 路径桶单一入口）：Windows 文件系统
/// 大小写不敏感，规则与目标两侧同折小写——target 是模型敲的原始字符串
/// （无规范化直通），deny 规则 `D:/Secrets/*` 曾被任意大小写变体绕过
/// （fail-open）；allow 规则反向不命中=重复弹卡。非 Windows 路径
/// 大小写敏感保持原样（fold 会让 allow 规则误放，fail-open 方向）。
/// 分隔符归一与通配语义仍由 [`match_pattern`] 承担。
pub fn match_path_rule(pattern: &str, target: &str) -> bool {
    if cfg!(windows) {
        match_pattern(&pattern.to_lowercase(), &target.to_lowercase())
    } else {
        match_pattern(pattern, target)
    }
}

/// （#37 实例级权限）资源实例规则匹配（auditor 资源闸单一入口；
/// `security rules test` 预览同源消费）。资源身份是 `family:id` 形态
/// （skill:weather / mcp:github / plugin:translate），无路径语义：
/// `*` 通配任意序列（含 `:` 与空串），大小写**敏感**——server 名/slug
/// 是配置面身份，折叠会造成跨实例误命中（deny fail-open / allow 误放
/// 双向都不接受）。通配契约与 [`wildcard_to_regex`] 同纪律：只认 `*`，
/// 其余正则元字符一律字面（`?` 是字面问号不是单字符通配）。
pub fn match_resource_rule(pattern: &str, resource: &str) -> bool {
    let mut regex = String::with_capacity(pattern.len() * 2);
    regex.push('^');
    for c in pattern.chars() {
        match c {
            '*' => regex.push_str(".*"),
            '^' | '$' | '+' | '.' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '\\' => {
                regex.push('\\');
                regex.push(c);
            }
            other => regex.push(other),
        }
    }
    regex.push('$');
    match nemesis_utils::regex_cache::compiled(&regex) {
        Some(re) => re.is_match(resource),
        None => false,
    }
}

/// （#38 链式访问控制）链条单维度匹配：pattern 空 = 该维度不约束（任意）；
/// 非空 pattern 对**空值恒不命中**——身份缺席时带该维度约束的链条不适用
/// （与 #37 资源闸同语义：缺失不是通配）。词法复用 `match_resource_rule`。
pub fn match_chain_dim(pattern: &str, value: &str) -> bool {
    pattern.is_empty() || (!value.is_empty() && match_resource_rule(pattern, value))
}

/// Convert a wildcard pattern to a regex and match against the target.
fn do_match(pattern: &str, target: &str) -> bool {
    let regex_pattern = wildcard_to_regex(pattern);
    match nemesis_utils::regex_cache::compiled(&regex_pattern) {
        Some(re) => re.is_match(target),
        None => false,
    }
}

/// Convert a wildcard pattern to a regex pattern.
///
/// Supports:
/// - `*` matches any sequence except `/` (single directory level)
/// - `**` matches any sequence including `/` (multiple directory levels)
fn wildcard_to_regex(pattern: &str) -> String {
    let mut regex = String::with_capacity(pattern.len() * 2);
    regex.push('^');

    let chars: Vec<char> = pattern.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        // Check for **
        if i + 1 < chars.len() && chars[i] == '*' && chars[i + 1] == '*' {
            regex.push_str(".*");
            i += 2;
        } else if chars[i] == '*' {
            // Single * matches any sequence except /
            regex.push_str("[^/]*");
            i += 1;
        } else if matches!(
            chars[i],
            '^' | '$' | '+' | '.' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '\\'
        ) {
            // Escape special regex characters（`.` 与 `?` 曾漏转义
            // ——字面点号被当正则任意字符（`*.key` 命中 `testXkey`），`?`
            // 被当可选量词（`file?.log` 漂移成「可选 e」）。本函数契约只
            // 认 `*`/`**` 通配，其余元字符一律字面。
            regex.push('\\');
            regex.push(chars[i]);
            i += 1;
        } else {
            regex.push(chars[i]);
            i += 1;
        }
    }

    regex.push('$');
    regex
}

/// Check if a command matches a pattern.
///
/// Supports `*` wildcard for command arguments. Unlike path matching,
/// `*` in command patterns matches any characters including spaces.
///
/// # Examples
/// ```
/// use nemesis_security::matcher::match_command_pattern;
/// assert!(match_command_pattern("git *", "git status"));
/// assert!(match_command_pattern("rm -rf *", "rm -rf /tmp/test"));
/// assert!(match_command_pattern("*sudo*", "sudo apt-get install"));
/// ```
pub fn match_command_pattern(pattern: &str, command: &str) -> bool {
    // For commands, * matches any characters including spaces.
    // Use a placeholder to preserve wildcards through quoting.
    const WILDCARD_PLACEHOLDER: &str = "\x00WILDCARD\x00";

    let escaped = pattern.replace('*', WILDCARD_PLACEHOLDER);
    let quoted = regex::escape(&escaped);
    let regex_body = quoted.replace(WILDCARD_PLACEHOLDER, ".*");
    let regex_pattern = format!("^{}$", regex_body);

    match nemesis_utils::regex_cache::compiled(&regex_pattern) {
        Some(re) => re.is_match(command),
        None => false,
    }
}

/// 归一化 exec 目标用于 ABAC 匹配（CMD-05，2026-09-16 横扫存量加固）：
/// NFKC 兼容折叠（S13，2026-11-06：全角 `ＲＭ`、圈号 `ⓡ`、数学字体 `𝐫`、
/// 组合字符分解序列统一折到 ASCII/合成语义形态——同形异码借字节差异绕过
/// blocklist/审计桶匹配的口子；用 NFKC 而非 NFC，全角/圈号只有兼容折叠才
/// 打得到）、剥引号（`"`/`'`/`` ` ``——shell 会剥，留下的引号曾打断两侧匹配，
/// `rm "-rf"` 绕过）、合并空白、统一小写（`--Recursive` 大小写绕过）。
/// 审计日志保留原文；规则匹配只看归一化形态。折叠只作用于匹配候选，
/// 不回写真正下发的命令串。`command.rs` 的 `simplify_command` 委托本函数
/// （CMD-11①：写了没人调的归一化基础接线）。
pub fn normalize_exec_command(command: &str) -> String {
    let folded: String = command.nfkc().collect();
    let collapsed: String = folded.split_whitespace().collect::<Vec<_>>().join(" ");
    let no_quotes: String = collapsed
        .chars()
        .filter(|c| *c != '"' && *c != '\'' && *c != '`')
        .collect();
    no_quotes.to_lowercase()
}

/// 载荷旗标形态（S31 包装形态加固，2026-12-18）：
/// - [`FlagSpec::Exact`]：整 token 精确等于该旗标（旧行为；载荷 = 后续
///   全部 token）。
/// - [`FlagSpec::Bundle`]：单短横 bundle 形态——token = `-` + 旗标区 +
///   紧贴载荷；旗标区 = `-` 后最长字母数字前缀（`-ilc` 的 `ilc`），该
///   字母须出现在旗标区内（首个出现位），旗标区之后到 token 末尾 =
///   紧贴载荷（可空、可含任意字符）。
///   覆盖组合短旗标 `bash -lc`/`-ec`/`-xc`/`-ilc`（POSIX 家族把旗标捆在
///   一个 `-` 后，`c` 消耗余下全部实参——`-lc` 此前打不中）、
///   `python3 -Ic`/`-Bc`（isolated/bytes 警告与 `-c` 捆扎）、
///   `node -pe`/`perl -ne`/`-0777ne`（print/n-loop 与 `-e` 捆扎），以及
///   **紧贴形态** `-c'payload'`（python/perl/ruby 的标准 getopt 语义接受
///   紧贴值：`python3 -c'import os'` 合法执行——归一化剥引号后
///   token = `-cimport`，精确匹配 `-c` 打不中 = 拆段整体丢失；紧贴载荷
///   带括号/点号的 `-cprint(1)`/`-econsole.log(1)` 是单 token 同样要认）。
/// - [`FlagSpec::Prefix`]：token 以该前缀开头（cmd 紧贴引号形态
///   `cmd /c"del …"` → 归一化 `/cdel …`；powershell `-Command"…"` →
///   `-commandget-date`——PowerShell 词法把参数名与紧随引号串拼读），
///   前缀之后 = 紧贴载荷（可空）。
///
/// fail-closed 取向：拆段只**增加**扫描面（载荷多扫 deny/ask 词表与危险
/// 结构词表），误拆的代价是把无害尾巴多扫一遍（不命中即无事），漏拆的
/// 代价是内层载荷整体逃过闸门——宁可多拆。误拆已知无害例：
/// `powershell -executionpolicy bypass` 会被 `Prefix("-e")` 拆出
/// `xecutionpolicy bypass` 当载荷扫（多扫无害文本）；`python -Wc x`
/// （`-W` 消耗 `c` 作值）会被 Bundle 拆出——同样只多扫。
enum FlagSpec {
    Exact(&'static str),
    Bundle(char),
    Prefix(&'static str),
}

/// 单 token 对旗标集的匹配（返回 `Some(attached)` = 命中，attached =
/// 紧贴载荷切片（可空串）；`None` = 不命中）。按表序匹配（powershell
/// 表按前缀从长到短排，`-encodedcommand` 不得被 `-e` 抢拆）。
fn payload_flag_match<'a>(flags: &[FlagSpec], token: &'a str) -> Option<&'a str> {
    for f in flags {
        match f {
            FlagSpec::Exact(p) => {
                if token == *p {
                    return Some("");
                }
            }
            FlagSpec::Prefix(p) => {
                if let Some(rest) = token.strip_prefix(p) {
                    return Some(rest);
                }
            }
            FlagSpec::Bundle(ch) => {
                let Some(run) = token.strip_prefix('-') else {
                    continue;
                };
                if token.starts_with("--") {
                    continue;
                }
                // 旗标区 = `-` 后最长字母数字前缀（`-ilc` 的 `ilc`），flag
                // 字母必须落在旗标区内；旗标区之后到 token 末尾是紧贴载荷
                // ——可含任意字符（归一化剥引号后 `-cprint(1)`、
                // `-econsole.log(1)` 是单 token，载荷带括号/点号是常态，
                // 不能按「整个 token 纯字母数字」判形态）。
                let flags_len = run
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric())
                    .count();
                if let Some(pos) = run[..flags_len].find(*ch) {
                    return Some(&run[pos + 1..]);
                }
            }
        }
    }
    None
}

/// 解释器包装拆段（横扫存量加固；S31 包装形态加固，2026-12-18）。
///
/// 输入必须是 `normalize_exec_command` 的产物（已剥引号/合并空白/小写）。
/// 从 `powershell -c <payload>`、`cmd /c <payload>`、`bash -c <payload>`、
/// `python -c <payload>`、`node -e <payload>` 等包装形态提取内层载荷，
/// 交由调用方做危险规则/结构扫描——外层 allow 规则（`python *`、
/// `powershell *`）不得屏蔽内层 `rm -rf`/`Remove-Item -Recurse` 的视线。
///
/// 旗标形态支持三族（见 [`FlagSpec`]）：精确 token、组合短旗标/紧贴值
/// （`bash -lc`、`python3 -Ic "…"`、`python3 -c'import os'`）、前缀紧贴
/// （`cmd /c"…"`、`powershell -Command"…"`）。
///
/// 载荷取值 = 旗标之后原样取到行尾（`cmd /c foo bar` 载荷 = `foo bar`；
/// 紧贴形态 = 紧贴部分 + 后续 token，中间不补空格——归一化串里已是
/// 单空格分隔，按 token 拼接反而会在载荷中间多出空格。拼接只为统一扫描
/// 面，语义由调用方的子串/词表扫描消费，不还原 argv）；链式包装
/// （`bash -c '... && python -c...'`）由调用方对载荷重复调用实现递归。
/// 无旗标的解释器调用（`python script.py`）返回空——脚本文件内容不可知，
/// 由 exec_unknown_policy 治理。
pub fn extract_interpreter_payloads(normalized_command: &str) -> Vec<String> {
    fn bin_key(token: &str) -> &str {
        // 取 basename（复检批：`/bin/sh`、`C:\Windows\System32\cmd.exe`
        // 这类带路径形态此前打不中包装表，内层载荷逃过 deny/ask 扫描；
        // 提取只增加扫描面，方向 fail-closed）。再剥 `.exe` 后缀。
        let base = token.rsplit(['/', '\\']).next().unwrap_or(token);
        base.strip_suffix(".exe").unwrap_or(base)
    }
    // (解释器 token, 该解释器认的载荷旗标形态集)
    const WRAPPERS: &[(&str, &[FlagSpec])] = &[
        (
            "powershell",
            &[
                FlagSpec::Prefix("-command"),
                FlagSpec::Prefix("-encodedcommand"),
                FlagSpec::Prefix("-enc"),
                FlagSpec::Prefix("-ec"),
                FlagSpec::Prefix("-c"),
                FlagSpec::Prefix("-e"),
            ],
        ),
        (
            "pwsh",
            &[
                FlagSpec::Prefix("-command"),
                FlagSpec::Prefix("-encodedcommand"),
                FlagSpec::Prefix("-enc"),
                FlagSpec::Prefix("-ec"),
                FlagSpec::Prefix("-c"),
                FlagSpec::Prefix("-e"),
            ],
        ),
        ("cmd", &[FlagSpec::Prefix("/c"), FlagSpec::Prefix("/k")]),
        ("sh", &[FlagSpec::Bundle('c')]),
        ("bash", &[FlagSpec::Bundle('c')]),
        // dash/ash 新增（Debian sh 本尊 / busybox-alpine sh——`dash -c`
        // 显式形态此前不进包装表）。
        ("dash", &[FlagSpec::Bundle('c')]),
        ("ash", &[FlagSpec::Bundle('c')]),
        ("zsh", &[FlagSpec::Bundle('c')]),
        ("ksh", &[FlagSpec::Bundle('c')]),
        ("fish", &[FlagSpec::Bundle('c')]),
        ("python", &[FlagSpec::Bundle('c')]),
        ("python3", &[FlagSpec::Bundle('c')]),
        ("python2", &[FlagSpec::Bundle('c')]),
        ("node", &[FlagSpec::Bundle('e'), FlagSpec::Exact("--eval")]),
        ("perl", &[FlagSpec::Bundle('e')]),
        ("ruby", &[FlagSpec::Bundle('e')]),
    ];

    // normalized 已合并空白（单空格分隔），token 偏移可精确累计。
    let tokens: Vec<&str> = normalized_command
        .split(' ')
        .filter(|t| !t.is_empty())
        .collect();
    let mut payloads = Vec::new();
    let mut offset = 0usize;
    let mut offsets = Vec::with_capacity(tokens.len());
    for t in &tokens {
        offsets.push(offset);
        offset += t.len() + 1;
    }

    for (i, token) in tokens.iter().enumerate() {
        let Some((_, flags)) = WRAPPERS.iter().find(|(bin, _)| *bin == bin_key(token)) else {
            continue;
        };
        // 向后找第一个载荷旗标（组合短旗标/紧贴值/前缀紧贴三形态都算，
        // 见 [`FlagSpec`]；旗标集之外的中间选项——如 `-Recurse`——不命中，
        // 扫描继续向后）。命中即取该 token 起的载荷。
        let mut found: Option<(usize, &str)> = None;
        for (j, cand) in tokens[i + 1..].iter().enumerate() {
            if let Some(attached) = payload_flag_match(flags, cand) {
                found = Some((i + 1 + j, attached));
                break;
            }
        }
        if let Some((j, attached)) = found {
            // 旗标消耗的 token 前缀之后（紧贴载荷 + 后续 token）原样取到
            // 行尾——归一化剥引号后紧贴载荷会跨 token（`-c'import os'` →
            // `-cimport os`），按 token 切开再拼接会在载荷中间多出空格
            // （`import  os` 打不中 `*import os*` 形态的 deny 规则）。精确
            // 旗标形态 attached 为空，取值起点 = token 之后，字节不变。
            let consumed = tokens[j].len() - attached.len();
            let payload = normalized_command[offsets[j] + consumed..].trim();
            if !payload.is_empty() {
                payloads.push(payload.to_string());
            }
        }
    }
    payloads
}

/// 内层载荷扫描用匹配：把 glob 形状的规则 pattern 当「按序
/// 子串序列」匹配——`rm -r*` → 文本须含 `rm -r`；`find*-delete*` → 依次
/// 含 `find`、`-delete`。与 `match_command_pattern` 的整串锚定语义刻意
/// 不同：载荷是代码/命令片段不是完整命令行，锚定打不中
/// `import os; os.system('rm -rf /data')` 里的 `rm -r`。
///
/// 词边界特例：段 `format ` 走 [`find_keyword_verb_position`]——参数位
/// （前邻 `-`，如 `Get-Date -Format o`）是格式化参数不是磁盘格式化命令，
/// 不命中（与 [`crate::command`] 守卫词表 `strict_keyword_hit` 同一不变量
/// 的单一真相源）。其余段维持纯子串语义。
pub fn glob_contains(pattern: &str, text: &str) -> bool {
    let mut rest = text;
    for seg in pattern.split('*').filter(|s| !s.is_empty()) {
        let hit = if seg == "format " {
            find_keyword_verb_position(rest, seg)
        } else {
            rest.find(seg)
        };
        match hit {
            Some(pos) => rest = &rest[pos + seg.len()..],
            None => return false,
        }
    }
    true
}

/// `format ` 关键字的动词位查找（词边界层单一真相源，消费方：
/// [`crate::command`] 守卫词表命中判定 + [`glob_contains`] 内层规则匹配）。
///
/// `format ` 是磁盘格式化动词（`format C:`）；命中位前无字符（命令首词）
/// 或前邻非 `-` = 动词位，返回命中偏移；前邻 `-` = shell 参数位
/// （PowerShell `Get-Date -Format o` / `-Format 'yyyy-MM-dd'` 标准时间戳
/// 格式化），是格式化**参数**不是格式化**命令**，跳过继续找下一处。
/// 其余危险词没有等价的「参数位语义反转」（参数语义仍是危险方向），
/// 刻意不做同款豁免。
pub fn find_keyword_verb_position(text: &str, keyword: &str) -> Option<usize> {
    debug_assert_eq!(keyword, "format ");
    let mut from = 0usize;
    while let Some(rel) = text[from..].find(keyword) {
        let pos = from + rel;
        let preceded_by_dash = text[..pos].ends_with('-');
        if !preceded_by_dash {
            return Some(pos);
        }
        from = pos + keyword.len();
    }
    None
}

/// exec 规则匹配的段准备产物（[`exec_rule_prepare`]）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecRuleSegs {
    /// 透明形态：每段剥掉头部透明前缀（env 赋值 + 透传包装器及其选项）
    /// 后的归一化串——内层命令与裸形态同判（`env FOO=1 git push` 的段
    /// = `git push`）。撞上不透明包装器的段保持未剥形态。
    pub transparent: Vec<String>,
    /// 原样形态：每段归一化串（不剥任何前缀）——显式包装头规则
    /// （`deny env *` / `ask nice *` / `allow FOO=1 curl *`）的字面
    /// 匹配面。透明化不得让这些规则在非首段失效（否则 `echo ok && env
    /// evil.sh` 从命中 `deny env *` 变成不命中 = 透明化自己开的洞）。
    pub raw: Vec<String>,
    /// 任一段头部是不透明包装器（透传包装器 + 选项不可解析，内层命令
    /// 对静态分析不可见）。
    pub has_opaque: bool,
}

/// exec 规则匹配的段准备（闭环-13 收口：auditor 执行管线与
/// `security.rs` CLI 预览的字节级双拷贝闭包上移为单一权威定义——两处语义
/// 曾靠人肉同步，漂移即审批预览与真实判定分叉）。
///
/// 在原文上切顶层复合段（`command_segments`：引号感知，引号内的 `&&`
/// 不切；引号不平衡退 quote-blind 盲切——单段 fallback 是 fail-open，一
/// 个撇号就能整体击穿），逐段做两件事：
///
/// - **透明形态**：引号感知分词（[`crate::command_arity::analysis_tokens`]
///   ——逐 token 归一化，带空格的选项值边界不丢）后剥头部透明前缀
///   （[`crate::command_arity::transparent_start`]，与归约端同一判定核心）。
///   走 token 而不是先整段归一化再剥：归一化会剥引号，`time -f "x y"
///   cmd` 剥完选项值边界消失，选项文法解析必错。
/// - **原样形态**：整段归一化（[`normalize_exec_command`]），不剥。
///
/// 无透明前缀的段两形态相同（与旧 [`exec_rule_segments`] 字节兼容）。
pub fn exec_rule_prepare(target: &str) -> ExecRuleSegs {
    let mut out = ExecRuleSegs::default();
    for seg in crate::command_arity::command_segments(target) {
        let raw = normalize_exec_command(&seg);
        let tokens = crate::command_arity::analysis_tokens(&seg);
        let (start, opaque) = crate::command_arity::transparent_start(&tokens);
        out.transparent.push(if start == 0 || opaque {
            raw.clone()
        } else {
            tokens[start..].join(" ")
        });
        out.raw.push(raw);
        out.has_opaque |= opaque;
    }
    out
}

/// [`exec_rule_prepare`] 的透明形态段（内层命令与裸形态同判）。
/// 危险形态扫描（[`scan_dangerous_flags`] / [`scan_dangerous_env_assignments`]）
/// 直接吃原始 target、内部自带同一套切段 + 透明前缀剥除，不再以本产物
/// 为输入。
pub fn exec_rule_segments(target: &str) -> Vec<String> {
    exec_rule_prepare(target).transparent
}

/// 命令行任一顶层段头部是不透明包装器（见 [`ExecRuleSegs::has_opaque`]）。
pub fn has_opaque_wrapper(target: &str) -> bool {
    exec_rule_prepare(target).has_opaque
}

/// exec 规则桶匹配（闭环-13 与 [`exec_rule_prepare`] 一并上移）。
///
/// 两端不对称：**allow = 全部段命中才放**——任一段命中会把
/// `echo hi && cargo publish` 被 `cargo *` allow 规则整体放行（default
/// deny 配置下的镜像洞）；空段显式不命中（`.all()` 空迭代器恒真，空命令
/// 不得自动放行）。deny/ask = 任一段命中，或整串锚定命中——整串兜底是
/// **双形态联合**：剥透明前缀整串（跨段通配 `*a*b*` 与空命令 `*` 规则的
/// 旧拦截面）+ **未剥整串**（显式 env 形 deny 规则 `deny FOO=1 curl *` 的
/// 字面形态——target 侧剥 env 后，pattern 侧的 env 头只有靠未剥整串才能
/// 命中本尊输入；§九声称的三臂联合，上移单一真相源时曾丢失）。
///
/// **段匹配也是双形态**：每段「透明形态命中 **或** 原样形态命中」。只看
/// 透明形态时，显式包装头规则在非首段会失效（`echo ok && nohup evil.sh`
/// 的第二段剥成 `evil.sh`，`deny nohup *` 不再命中）；只看原样形态时，
/// `deny rm -rf *` 罩不住 `env rm -rf x`。allow 桶同理：`allow nohup *`
/// 是用户显式给包装器的授权，照常生效。
///
/// - `bucket`：`"allow"` / `"deny"` / `"ask"`（其余按 deny 桶处理）
/// - `pattern`：规则 pattern 原文（桶匹配内部过 [`normalize_exec_command`]
///   ——与 target 同管道字节级同源。曾只做小写：pattern 侧保留引号/多余
///   空白而 target 侧已剥已并，手写 shell 拟形 deny 规则（`rm "-rf" *`）
///   对归一化 target 永不命中 = 静默死规则 fail-open）
/// - `target_normalized`：整串归一化（[`normalize_exec_command`] 产物）
/// - `segs`：[`exec_rule_prepare`] 的产物
pub fn exec_rule_bucket_match(
    bucket: &str,
    pattern: &str,
    target_normalized: &str,
    segs: &ExecRuleSegs,
) -> bool {
    let pattern_lower = &normalize_exec_command(pattern);
    let hit = |seg: &str| match_command_pattern(pattern_lower, seg);
    let hit_at = |i: usize| hit(&segs.transparent[i]) || hit(&segs.raw[i]);
    let n = segs.transparent.len();
    match bucket {
        "allow" => n != 0 && (0..n).all(hit_at),
        // deny/ask：任一段命中，或整串锚定兜底（剥透明前缀 + 未剥双形态）
        _ => {
            (0..n).any(hit_at)
                || hit(crate::command_arity::strip_env_assignments(
                    target_normalized,
                ))
                || hit(target_normalized)
        }
    }
}

/// 危险 flag 词表 + 放行臂二次校验。
///
/// 动机：pattern 归约（审批记忆 `git push *`、规则表 allow `git push *`）
/// 不区分破坏性 flag——已批准过 `git push origin main` 的用户，此后敲
/// `git push --force origin main` 会被 pattern **静默放行**。消费点在
/// auditor 的两个自动放行臂（规则表 allow 遍 / 审批记忆
/// auto_by_rule）：命中非空 = 不自动放行，降级弹卡 + 审计 `flag_hit=`。
/// 会话 allow-all / 免打扰开关是用户显式无人值守意志，**刻意不拦**
/// （显式意图优先）。
///
/// 输入契约：**原始 target**（内部自带切段 + 归一化 + 透明前缀剥除，
/// 与 [`exec_rule_prepare`] 同管道）。两个命令族两种口径：
///
/// - **git 族 = 段内任意位置的 `git` 命令词起扫描**（复核批，2026-12-18
///   改）：危险形态判定自带「子命令 + 旗标」双重精确 token 条件，脱离
///   命令头误拦率可控；而前导形态恰恰是绕过通道——`sudo`/`xargs`/
///   `ssh`/`timeout`/`watch`/`find -exec`/`start` 这类非透传包装头、
///   `(git …)` 子 shell、复合命令里的非首段（`cd x && git stash drop`），
///   此前头不是 git 就整段跳过（`wsl` 原在此列，B48 批次透传化后归约
///   即见内层，仍在本扫描射程）。git 命令词按 basename 认（`/usr/bin/git`、
///   `git.exe`、`git.cmd` 同命中）。
/// - **rm / taskkill / docker 族 = 段头判定**：`-f`/`-r`/`rm` 是通用
///   旗标，脱离命令头会大面积误拦（`mv -f`/`ls -r`/`docker ps`），维持
///   命令头 gated；透传包装头（`env rm -rf x`）剥掉后内层命令头照常
///   判定。
///
/// 引号展平：引号内文本与命令词同等对待（`bash -c "git push --force"`/
/// `eval "git push --force"` 的载荷只有展平后才以独立命令词出现；代价
/// 是 `grep "git push --force"` 这类**引用**危险命令文本的命令多弹一次
/// 卡——fail-closed 方向，与展平前放行臂对 `git commit -m "…"` 的行为
/// 一致）。详见 [`unit_tokens`]。
///
/// 返回去重排序后的命中 flag 规范名（审计 reason 用；空 = 无命中 =
/// 放行不受影响）。词表从紧：只收明确破坏性项，每加一项都要论证误拦率。
pub fn scan_dangerous_flags(target: &str) -> Vec<&'static str> {
    scan_units(target, false)
}

/// [`scan_dangerous_flags`] 的 git 族子集（只看 git 危险形态，rm/taskkill/
/// docker 三族不看）。消费方：无规则放行出口的二次校验
/// （[`no_rule_allow_exit_hit`]）——出厂姿态下 `taskkill /F /IM x.exe`/
/// `docker rm -f c1` 本就静默，出口闸不擅自改写这部分姿态（策略项
/// 待定），只收口 git 不可逆写面。
pub fn scan_git_dangerous_forms(target: &str) -> Vec<&'static str> {
    scan_units(target, true)
}

/// 无规则放行出口的二次校验（复核批，2026-12-18；auditor 的
/// `exec_unknown_policy=allow` 臂 / default-allow 落点与 `security rules
/// test` 预览同源消费）。动机：allow 臂的 flag/env 二次校验只在「规则
/// 命中」路径上，而 allow 桶要求**全部顶层段**命中——拼一个无规则
/// 覆盖的段（`git stash drop && echo ok`、`cd x && git stash drop`）、
/// 非透传包装头（`sudo`/`xargs`/`find -exec`/`start`/`ssh`——`wsl` 已
/// B48 批次透传化，直形态归约后走规则臂，只剩 Opaque 管理选项形态
/// 落本出口）、
/// 解释器载荷（`bash -c "git push --force"`）、子 shell（`(git push
/// --force)`）、不透明包装器（`time -c git push --force`）都落本出口，
/// 此前在 `exec_unknown_policy=allow` 下全部静默放行。
///
/// 校验面收 **git 族 + 危险 env 键 + 动态展开形态（BUG-20261223-036，
/// [`dynamic_expansion_exit_hit`]）**：git 形态判定是「子命令 + 旗标」
/// 精确 token 组合、命令词任意位置可判；rm/taskkill/docker 族是通用
/// 旗标、脱离命令头无法可靠判定，且 `taskkill /F`/`docker rm -f` 在本
/// 出口本就是静默姿态——是否改写属策略项，不在本闸擅自变更。
///
/// 动态展开臂（2026-12-23）：拼接融合族（`r$(x)m` → `rm`、`${x:-rm}`
/// 缺省词、`$*rm` 特殊参数、`zzz=rm; $zzz` 顺序赋值）静态文本不含
/// 黑名单命令词 → 内容型 ask 规则打不中 → 落本出口静默执行。旧版
/// 「命令替换不在出口校验（无规则约束的命令本就无规则语义可被绕过）」
/// 的注记被 036 推翻——内容型 ask 规则正是被绕的「规则语义」，出厂
/// `exec_unknown_policy=allow` 姿态下出厂 ask 规则整族被降级为静默
/// 执行。出口面位置感知（融合/命令词/赋值值/特殊参数收，独立论元
/// 展开体 `echo $(date)` 不收）；自动放行臂用严格面
/// [`has_dynamic_expansion`]。
///
/// `via` = 出口名（审计/预览标注用，如 `exec_unknown_policy=allow`）。
/// 返回 `(policy_rule, reason)`；`None` = 出口照常放行。
pub fn no_rule_allow_exit_hit(target: &str, via: &str) -> Option<(&'static str, String)> {
    let flags = scan_git_dangerous_forms(target);
    if !flags.is_empty() {
        return Some((
            "sensitive_flag",
            format!(
                "sensitive flag_hit={} on no-rule allow exit ({via}) (需要重新确认)",
                flags.join(",")
            ),
        ));
    }
    let env_keys = scan_dangerous_env_assignments(target);
    if !env_keys.is_empty() {
        return Some((
            "sensitive_env",
            format!(
                "sensitive env_hit={} on no-rule allow exit ({via}) (env 赋值注入执行面，需要重新确认)",
                env_keys.join(",")
            ),
        ));
    }
    if let Some(families) = dynamic_expansion_exit_hit_deep(target) {
        return Some((
            "dynamic_expansion",
            format!(
                "dyn_expansion_hit={families} on no-rule allow exit ({via}) (展开后命令词静态不可判，需要人工确认)"
            ),
        ));
    }
    None
}

/// 扫描单元遍历：顶层段（引号感知切段）→ 分词归一化 → 剥透明前缀
/// （`env rm -rf x` 的内层命令头照常判定；不透明包装段保持未剥形态，
/// 头 = 包装器名）→ [`unit_tokens`] → [`scan_family`]。
fn scan_units(target: &str, git_only: bool) -> Vec<&'static str> {
    let mut hits: Vec<&'static str> = Vec::new();
    for seg in crate::command_arity::command_segments(target) {
        let tokens = crate::command_arity::analysis_tokens(&seg);
        let (start, _) = crate::command_arity::transparent_start(&tokens);
        hits.extend(scan_family(&unit_tokens(&tokens[start..]), git_only));
    }
    hits.sort_unstable();
    hits.dedup();
    hits
}

/// 结构分隔符：载荷/脚本片段包裹命令词的开括号与逗号（
/// `os.system(git push --force)`、`(git push --force)`、
/// `subprocess.run([git, push, --force])`）。按它们切词，命令词与旗标
/// 才能以独立 token 出现。分号不在此列——它是语句屏障，见
/// [`unit_tokens`]。
fn is_scan_delim(c: char) -> bool {
    matches!(c, '(' | '[' | '{' | ',')
}

/// 语句屏障 token：[`unit_tokens`] 在被切开的分号位置留下的占位。顶层
/// 分号早被 [`command_arity::command_segments`] 切段，流里出现屏障 =
/// 引号载荷/转义形态里的语句边界（`"$env:X = ''; git log"`）。
const STMT_BARRIER: &str = ";";

/// 扫描面分词：在引号感知分词 + 归一化的词上，把每个词再按空白与
/// [`is_scan_delim`] 切开、剥掉闭合括号（`)` `]` `}`，`--force)` 尾括号
/// / `name]=value` 形态），逐片归一化。
///
/// 词内含空白 = 引号串被剥了引号（`bash -c "git push --force"` 的载荷
/// 是一个 argv 词）。shell 里带空格的引号串不会被当命令执行——但
/// **解释器会**（`bash -c`/`cmd /c`/`eval`/`iex`/`for /f` 的全部语义
/// 就是把引号串当命令跑），而分词层分不出「这个引号串会不会被执行」：
/// 不展平 = 给危险命令一行免检通道（静态分析只认 fail-closed）。
///
/// 展平的代价是引号串里的语句结构也被摊平成一条 token 流，所以分号
/// 以 [`STMT_BARRIER`] 留在流里当语句边界：跨 token 判定（子命令参数区、
/// 「名 + `=` + 值」）不得越过屏障——`$env:GIT_PAGER = ''; git log` 展平
/// 后空串字面量消失，没有屏障就会把下一语句的 `git` 当成赋值的值；
/// `git push; echo --force` 没有屏障会把 `--force` 算进 push 的参数区。
fn unit_tokens(words: &[String]) -> Vec<String> {
    fn push_pieces(out: &mut Vec<String>, text: &str) {
        for piece in text.split(is_scan_delim) {
            for raw in piece.split_whitespace() {
                let cleaned = raw.replace([')', ']', '}'], "");
                if cleaned.is_empty() {
                    continue;
                }
                let normalized = normalize_exec_command(&cleaned);
                if !normalized.is_empty() {
                    out.push(normalized);
                }
            }
        }
    }
    let mut out = Vec::with_capacity(words.len());
    for word in words {
        let mut rest = word.as_str();
        while let Some(pos) = rest.find(STMT_BARRIER) {
            push_pieces(&mut out, &rest[..pos]);
            out.push(STMT_BARRIER.to_string());
            rest = &rest[pos + STMT_BARRIER.len()..];
        }
        push_pieces(&mut out, rest);
    }
    out
}

/// git 命令词判定：basename 剥 `.exe`/`.cmd`/`.bat` 后是 `git`。
fn is_git_token(tok: &str) -> bool {
    let base = tok.rsplit(['/', '\\']).next().unwrap_or("");
    ["", ".exe", ".cmd", ".bat"].iter().any(|suf| {
        base.strip_suffix(suf)
            .is_some_and(|b| b.eq_ignore_ascii_case("git"))
    })
}

/// 一个扫描单元（token 向量）的危险形态判定，口径见
/// [`scan_dangerous_flags`]。`git_only` = 只看 git 族。
fn scan_family(tokens: &[String], git_only: bool) -> Vec<&'static str> {
    let mut hits: Vec<&'static str> = Vec::new();
    let Some(raw_head) = tokens.first() else {
        return hits;
    };
    // 命令头按 basename 认（/usr/bin/git、git.exe 同命中——与
    // extract_interpreter_payloads 的 bin_key 同口径）。
    let base = raw_head.rsplit(['/', '\\']).next().unwrap_or(raw_head);
    let head = base.strip_suffix(".exe").unwrap_or(base);
    let rest: Vec<&str> = tokens[1.min(tokens.len())..]
        .iter()
        .map(String::as_str)
        .collect();
    let has = |f: &str| rest.contains(&f);
    if !git_only {
        match head {
            "rm" => {
                // 递归族 × 强制族任一交叉即命中（BUG-20261130-096）：组合串
                // （rf/-fr/-rdf…含 r 且含 f）照旧；分写不再要求「纯对」——
                // 长递归+短强制 / 短递归+长强制 / 跨 token 旗标簇（-rd -f）
                // 同样命中。长旗标只精确认（--verbose 含 'r' 不误判递归）；
                // 段已小写化，-R 不可能出现在归一化产物里。
                let cluster = |ch: char| {
                    rest.iter().any(|t| {
                        t.len() > 2 && t.starts_with('-') && !t.starts_with("--") && t.contains(ch)
                    })
                };
                let recursive = has("-r") || has("--recursive") || cluster('r');
                let force = has("-f") || has("--force") || cluster('f');
                if recursive && force {
                    hits.push("-rf");
                }
            }
            // //f 是 git-bash 转义形态（MSYS 路径转换），与 /f 同义。
            "taskkill" if has("/f") || has("//f") => {
                hits.push("/f");
            }
            "docker" => {
                // 子命令序列任意位置含 rm/rmi，或 system prune /
                // volume rm 相邻对形态（docker system prune -f --volumes）
                let destructive = rest.iter().any(|t| *t == "rm" || *t == "rmi")
                    || rest.windows(2).any(|w| {
                        (w[0] == "system" && w[1] == "prune") || (w[0] == "volume" && w[1] == "rm")
                    });
                if destructive && (has("--force") || has("-f")) {
                    hits.push("--force");
                }
            }
            _ => {}
        }
    }
    // git 族：命令词在单元内**任意位置**起扫描（口径见
    // [`scan_dangerous_flags`] 文档）。rest = git 之后的全部 token（子 shell
    // 括号与闭合括号已在 [`unit_tokens`] 剥掉）。
    for (i, tok) in tokens.iter().enumerate() {
        if is_git_token(tok) {
            let rest: Vec<&str> = tokens[i + 1..].iter().map(String::as_str).collect();
            hits.extend(git_dangerous_forms(&rest));
        }
    }
    hits.sort_unstable();
    hits.dedup();
    hits
}

/// git 危险形态判定：`rest` = git 命令词之后的 token 向量。四段口径
/// 合并，全部**子命令锚定**——先用 [`git_global_scan`] 走完全局选项区
/// 取子命令，再只看该子命令的参数区（[`sub_args`]，到语句屏障为止）。
/// 与 git 命令词所在位置无关（任意位置扫描的前提）：
///
/// ① 破坏性旗标（push 强推/删远端引用、reset --hard、clean -f 组合、
///    checkout/restore/switch 强制形态）；
/// ② S31-2（2026-12-18）：git「读命令之名、行进程执行之实」形态
///    （exec 型配置键 / ext:: 远程助手 / rebase -x 等）——出厂
///    `git *` allow 规则是全量归约放行，这些形态此前静默过闸；
/// ③ A1（2026-12-18）：git 不可逆写面——未提交工作区内容/储藏/
///    分支引用的一次性销毁，出厂 `git *` allow 规则此前静默放行。
/// ④ BUG-20261219-001：git 内联别名间接——`-c alias.x=<体>` 的别名
///    只作用于 git 首词，体词展开后的破坏面对子命令锚定扫描不可见
///    （出厂 `git *` allow 规则据此静默放行 `git -c alias.x=push x
///    --force origin main`）；别名视图逐定义重扫（内置名优先 + 链式
///    展开，见 [`git_alias_forms`]）。
///
/// **子命令锚定**（复核批修正）：动词/旗标在 git 参数区是高频普通词
/// ——`git commit -m "restore x"`、`git log --grep restore`、`git add
/// restore/`、`git commit -m "docs: explain git clean -fd"`。首版按 rest
/// 任意位置取词，这些日常命令全部误拦；改按 [`git_global_scan`] 的子
/// 命令下标判（与 S31-2 子命令臂同一锚点：`git -C repo stash drop` 的
/// 子命令仍是 stash）。归一化产物已小写化（-S→-s、-W→-w、-D→-d）。
///
/// 词表论证（误拦率，从紧）：
///
/// - push：`--force`/`-f`/含 `f` 的短簇（`-fu` = 强推 + 上游，常用连写）
///   /`--force-with-lease[=…]`（认前缀，带等号值形态常用；
///   `--follow-tags` 是长旗标不算簇）；refspec 前导 `+`（`git push
///   origin +main`）与 `--force` 同义，同标签；`--delete`/`-d`/空源
///   refspec（`:branch`）= 销毁远端引用，标签 `--delete`。
/// - reset：仅 `--hard`（`--merge`/`--keep` 遇未提交改动会中止，不丢）。
/// - clean：词表内含 `f` 的旗标全破坏性（f/-fd/-dfx…）。
/// - checkout：`--force`/`-f`/含 `f` 短簇（`-fb`）；`--` 分隔形态
///   （分支名/树 + `--` 从引用恢复路径）丢工作区改动。
/// - restore：默认臂即工作区恢复（丢未提交改动）；`--staged` 纯解除
///   暂存、内容仍在工作区可恢复，**不命中**；`--staged --worktree`
///   组合又回破坏面，命中。`--staged` 的短形态 `-S` 归一化后与
///   `--source` 的 `-s` 同形（`git restore -s HEAD -- f` 是从树恢复
///   工作区 = 破坏面），短形态一律按破坏面命中。
/// - switch：`-f`/`--force`/`--discard-changes` 同义（索引与工作区一并
///   还原到目标提交）。
/// - stash：子命令 drop/clear 丢储藏栈；子命令 = 选项区之后首个非选项
///   token（[`stash_subcommand`]；`-m` 带值，其值不认子命令——
///   `git stash -m "drop x"` 是建储藏）。
/// - branch：删除键 `-d`/`--delete`/含 `d` 的短簇——归一化后 `-D`（强删）
///   已并入 `-d`（只删已合并），安全删除无从区分，一并命中（误拦成本
///   只是一次人工卡，fail-closed）。
///
/// config 写形态**刻意不收**：执行型键写入已由 [`git_exec_forms`] 的
/// config 臂覆盖（[`git_exec_config_key`] 写入臂同源共用），非执行键写入
/// （`user.email` 等 CI 高频操作）无害，全宽命中误拦率不可接受。词表
/// 外的同族破坏面（`tag -d`/`worktree remove --force`/`rebase --abort`
/// 等长尾）不在此表，属策略清单待定项。
fn git_dangerous_forms(rest: &[&str]) -> Vec<&'static str> {
    let scan = git_global_scan(rest);
    let mut hits = git_direct_forms(rest, &scan);
    // BUG-20261219-001：内联别名视图（④）——体词展开后的破坏面重扫。
    hits.extend(git_alias_forms(rest, &scan.aliases));
    hits
}

/// 子命令锚定的直判形态（BUG-20261219-001 从 [`git_dangerous_forms`]
/// 拆出：别名调用点之后就是一条无 `git` 词的命令行，同一套判定复用）。
/// `scan` = [`git_global_scan`] 走表产物。
fn git_direct_forms(rest: &[&str], scan: &GitGlobalScan<'_>) -> Vec<&'static str> {
    let mut hits = git_exec_forms(rest, scan);
    if let Some(idx) = scan.sub_idx {
        let after = sub_args(rest, idx);
        let has = |f: &str| after.contains(&f);
        let starts = |p: &str| after.iter().any(|t| t.starts_with(p));
        // 含目标字母的短旗标簇（`-fu`/`-fb`/`-df`；精确 `-f`/`-d` 另判，
        // 长旗标 `--…` 不算）。
        let cluster = |ch: char| {
            after.iter().any(|t| {
                t.len() > 2 && t.starts_with('-') && !t.starts_with("--") && t.contains(ch)
            })
        };
        let forced = has("--force") || has("-f") || cluster('f');
        match rest[idx] {
            "push" => {
                if forced
                    || starts("--force-with-lease")
                    || after.iter().any(|t| t.starts_with('+'))
                {
                    hits.push("--force");
                }
                // BUG-20261219-001：--mirror = 删远端全部非镜像引用 + 强推
                // （2.46 实录远端引用被删）；--prune/--prune-tags 前缀形态
                // 删远端引用。
                if has("--mirror") {
                    hits.push("--delete");
                    hits.push("--force");
                }
                if starts("--prune") {
                    hits.push("--delete");
                }
                if has("--delete")
                    || has("-d")
                    || cluster('d')
                    || after.iter().any(|t| t.starts_with(':'))
                {
                    hits.push("--delete");
                }
            }
            "reset" if has("--hard") => hits.push("--hard"),
            "clean" if after.iter().any(|t| t.starts_with('-') && t.contains('f')) => {
                // clean 词表内含 f 的旗标全破坏性（f/-fd/-dfx…）
                hits.push("-f");
            }
            "checkout" => {
                if forced {
                    hits.push("--force");
                }
                if has("--") {
                    hits.push("checkout-discard");
                }
            }
            "restore" => {
                if forced {
                    hits.push("--force");
                }
                // `--staged` 只认长形态：短形态 `-S` 归一化后与 `--source`
                // 的 `-s` 同形（见函数文档）。
                let staged_only = has("--staged") && !has("--worktree") && !has("-w");
                if !staged_only {
                    hits.push("restore-worktree");
                }
            }
            "switch" if forced || has("--discard-changes") => hits.push("--force"),
            "stash" if stash_subcommand(after).is_some_and(|s| s == "drop" || s == "clear") => {
                hits.push("stash-drop");
            }
            "branch" if has("-d") || has("--delete") || cluster('d') => {
                hits.push("branch-delete");
            }
            // BUG-20261219-001：非内置头兜底——别名头（`-c alias.x=push x
            // --force` 的头 `x`）与本表未收录的新版内置名上，破坏性旗标
            // 照判（词表从紧：长旗标/精确 `-f`/短簇/`+` refspec；`git
            // subtree push --prefix=dist` 等日常形态零误伤——短簇不认
            // `--` 长旗标、`-d` 只在 branch/push 专臂认）。
            _ if !git_is_builtin(rest[idx]) => {
                if forced || starts("--force") || after.iter().any(|t| t.starts_with('+')) {
                    hits.push("--force");
                }
                if has("--hard") {
                    hits.push("--hard");
                }
                if has("--delete") {
                    hits.push("--delete");
                }
                if has("--mirror") {
                    hits.push("--delete");
                    hits.push("--force");
                }
            }
            _ => {}
        }
    }
    hits
}

/// 子命令参数区：子命令 token 之后、首个语句屏障（不含）之前。
fn sub_args<'a>(rest: &'a [&'a str], idx: usize) -> &'a [&'a str] {
    let end = rest[idx + 1..]
        .iter()
        .position(|t| *t == STMT_BARRIER)
        .map_or(rest.len(), |p| idx + 1 + p);
    &rest[idx + 1..end]
}

/// stash 子命令：选项区之后的首个非选项 token（git 的子命令分派语义；
/// `-m <msg>` 带值，其值不是子命令）。None = 无子命令（默认建储藏）。
fn stash_subcommand<'a>(after: &[&'a str]) -> Option<&'a str> {
    let mut i = 0;
    while let Some(t) = after.get(i) {
        if *t == STMT_BARRIER {
            return None;
        }
        i += if *t == "-m" || *t == "--message" {
            2
        } else {
            1
        };
        if !t.starts_with('-') {
            return Some(t);
        }
    }
    None
}

/// git 内置子命令名（BUG-20261219-001）。`git --list-cmds=builtins,
/// nohelpers`（2.46.0.windows.1）实测 137 名 + 新版增补 4 名（backfill/
/// repo/maint/atlas）。用途单一：**内置名优先于同名别名**——别名视图只
/// 对非内置名展开。本表不直接判危险；漏收新内置名只让该名的别名视图
/// 多扫一遍（fail-closed 方向）。
const GIT_BUILTINS: &[&str] = &[
    "add",
    "am",
    "annotate",
    "apply",
    "archive",
    "atlas",
    "backfill",
    "bisect",
    "blame",
    "branch",
    "bugreport",
    "bundle",
    "cat-file",
    "check-attr",
    "check-ignore",
    "check-mailmap",
    "check-ref-format",
    "checkout",
    "checkout-index",
    "cherry",
    "cherry-pick",
    "clean",
    "clone",
    "column",
    "commit",
    "commit-graph",
    "commit-tree",
    "config",
    "count-objects",
    "credential",
    "credential-cache",
    "credential-store",
    "describe",
    "diagnose",
    "diff",
    "diff-files",
    "diff-index",
    "diff-tree",
    "difftool",
    "fast-export",
    "fast-import",
    "fetch",
    "fetch-pack",
    "fmt-merge-msg",
    "for-each-ref",
    "for-each-repo",
    "format-patch",
    "fsck",
    "fsck-objects",
    "gc",
    "get-tar-commit-id",
    "grep",
    "hash-object",
    "help",
    "hook",
    "index-pack",
    "init",
    "init-db",
    "interpret-trailers",
    "log",
    "ls-files",
    "ls-remote",
    "ls-tree",
    "mailinfo",
    "mailsplit",
    "maint",
    "maintenance",
    "merge",
    "merge-base",
    "merge-file",
    "merge-index",
    "merge-ours",
    "merge-recursive",
    "merge-recursive-ours",
    "merge-recursive-theirs",
    "merge-subtree",
    "merge-tree",
    "mktag",
    "mktree",
    "multi-pack-index",
    "mv",
    "name-rev",
    "notes",
    "pack-objects",
    "pack-redundant",
    "pack-refs",
    "patch-id",
    "pickaxe",
    "prune",
    "prune-packed",
    "pull",
    "push",
    "range-diff",
    "read-tree",
    "rebase",
    "receive-pack",
    "reflog",
    "refs",
    "remote",
    "remote-ext",
    "remote-fd",
    "repack",
    "replace",
    "replay",
    "repo",
    "rerere",
    "reset",
    "restore",
    "rev-list",
    "rev-parse",
    "revert",
    "rm",
    "send-pack",
    "shortlog",
    "show",
    "show-branch",
    "show-index",
    "show-ref",
    "sparse-checkout",
    "stage",
    "stash",
    "status",
    "stripspace",
    "switch",
    "symbolic-ref",
    "tag",
    "unpack-file",
    "unpack-objects",
    "update-index",
    "update-ref",
    "update-server-info",
    "upload-archive",
    "upload-pack",
    "var",
    "verify-commit",
    "verify-pack",
    "verify-tag",
    "version",
    "whatchanged",
    "worktree",
    "write-tree",
];

/// 内置名判定（见 [`GIT_BUILTINS`]；token 已小写化）。
fn git_is_builtin(name: &str) -> bool {
    GIT_BUILTINS.contains(&name)
}

/// 内联别名定义（BUG-20261219-001）：`-c alias.<名>=<体>`。`v` = 定义值
/// token 在段内的下标；`head` = 体首词。
#[derive(Clone, Copy)]
struct GitAliasDef<'a> {
    v: usize,
    name: &'a str,
    head: &'a str,
}

/// [`git_global_scan`] 走表产物：全局选项命中、子命令下标、途经记录的
/// 内联别名定义（别名视图的原料）。走表行为与旧 `(hits, sub_idx)` 元组
/// 形态完全一致（BUG-20261219-001：raw 走表改跳转会让 `-c alias.a=push
/// reset --hard a` 这类「定义在场但跑内置」形态误判）。
struct GitGlobalScan<'a> {
    hits: Vec<&'static str>,
    sub_idx: Option<usize>,
    aliases: Vec<GitAliasDef<'a>>,
}

/// `-c` 值的别名定义解析：`alias.<名>=<体>` → `(名, 体首词)`。体空或以
/// `!` 开头（shell 别名）不进视图展开——后者已由 [`git_exec_config_key`]
/// 的 alias 臂命中。
fn inline_alias_def(value: &str) -> Option<(&str, &str)> {
    let (key, body) = value.split_once('=')?;
    let name = key.strip_prefix("alias.")?;
    if name.is_empty() {
        return None;
    }
    let body = body.trim();
    if body.is_empty() || body.starts_with('!') {
        return None;
    }
    Some((name, body.split_whitespace().next()?))
}

/// 别名调用点：`from` 起首个等于 `name` 的 token（遇语句屏障即止；
/// `-c <v>` 成对值位置跳过——那里不会是调用点）。
fn alias_invocation(rest: &[&str], from: usize, name: &str) -> Option<usize> {
    let mut i = from;
    while i < rest.len() {
        let t = rest[i];
        if t == STMT_BARRIER {
            return None;
        }
        if t == name {
            return Some(i);
        }
        i += if t == "-c" { 2 } else { 1 };
    }
    None
}

/// 别名体词 = 体首词 ++ 值 token 之后的泄漏词。多词体的引号展平把体词
/// 摊进选项区，与外层参数的边界静态不可分——除 `-c <v>` 成对外全部收
/// 进体（fail-closed 超近似）。`stop` = Some(o) 时到调用点 o 为止（顶层
/// 已定位调用）；None 时到语句屏障/段尾（链式展开：体泄漏词中混着的
/// 外层词保持超近似）。
fn alias_body_words<'a>(
    rest: &[&'a str],
    d: &GitAliasDef<'a>,
    stop: Option<usize>,
) -> Vec<&'a str> {
    let mut out = vec![d.head];
    let end = stop.unwrap_or(rest.len());
    let mut i = d.v + 1;
    while i < end {
        let t = rest[i];
        if t == STMT_BARRIER {
            break;
        }
        if t == "-c" {
            i += 2;
            continue;
        }
        out.push(t);
        i += 1;
    }
    out
}

/// 视图组装：体词 ++ 调用点之后的参数（到语句屏障为止）。
fn compose_view<'a>(body: Vec<&'a str>, tail: &[&'a str]) -> Vec<&'a str> {
    let tail = tail
        .split(|t| *t == STMT_BARRIER)
        .next()
        .unwrap_or_default();
    body.into_iter().chain(tail.iter().copied()).collect()
}

/// 内联别名视图扫描（BUG-20261219-001）。git 别名只作用于首词且内置名
/// 优先于同名别名，`git -c alias.x=push x --force origin main` 里别名体
/// 对子命令锚定扫描不可见——出厂 `git *` allow 规则据此静默放行强推/
/// 硬重置等不可逆写。对每个定义（同名取后定义）：
/// - 任意名（含内置名）：调用点 o 之后按原生语义直扫 `rest[o..]`——
///   覆盖内置优先形态（`-c alias.stash='stash list' stash drop` 实跑
///   内置 stash drop）与 [`GIT_BUILTINS`] 未收录的新版内置名；
/// - 非内置名：另构造视图 `[体首词] ++ 体泄漏词 ++ rest[o+1..]` 递归扫
///   （链式别名逐层展开，`used` 防环）。
fn git_alias_forms<'a>(rest: &[&'a str], defs: &[GitAliasDef<'a>]) -> Vec<&'static str> {
    let mut hits: Vec<&'static str> = Vec::new();
    for (di, d) in defs.iter().enumerate() {
        if defs[di + 1..].iter().any(|e| e.name == d.name) {
            continue;
        }
        let Some(o) = alias_invocation(rest, d.v + 1, d.name) else {
            continue;
        };
        let direct = git_global_scan(&rest[o..]);
        hits.extend(git_direct_forms(&rest[o..], &direct));
        if git_is_builtin(d.name) {
            continue;
        }
        let view = compose_view(alias_body_words(rest, d, Some(o)), &rest[o + 1..]);
        let mut used = vec![di];
        alias_chain_forms(&view, rest, defs, &mut used, &mut hits);
    }
    hits
}

/// 别名视图递归（BUG-20261219-001）：扫当前视图的直判形态；视图子命令
/// = 未展开过的内联别名名 → 再展一层。`rest` = 原始段（链式定义体从
/// 这里取）。
fn alias_chain_forms<'a>(
    view: &[&'a str],
    rest: &[&'a str],
    defs: &[GitAliasDef<'a>],
    used: &mut Vec<usize>,
    hits: &mut Vec<&'static str>,
) {
    let scan = git_global_scan(view);
    hits.extend(git_direct_forms(view, &scan));
    let Some(idx) = scan.sub_idx else {
        return;
    };
    let name = view[idx];
    if git_is_builtin(name) {
        return;
    }
    // 同名后定义覆盖先定义（git 语义）；被本链用过即止（防环——定义
    // 有限，`used` 保证终止）。
    let Some(di) = defs.iter().rposition(|e| e.name == name) else {
        return;
    };
    if used.contains(&di) {
        return;
    }
    let tail = view[idx + 1..]
        .split(|t| *t == STMT_BARRIER)
        .next()
        .unwrap_or_default();
    let next = compose_view(alias_body_words(rest, &defs[di], None), tail);
    used.push(di);
    alias_chain_forms(&next, rest, defs, used, hits);
}

/// A2（2026-12-18）：命令里 env 赋值危险键扫描（消费面与
/// [`scan_dangerous_flags`] 相同——auditor 两个自动放行臂 + 无规则放行
/// 出口 + command.rs strict 闸）。
///
/// 动机：exec 规则面把 `GIT_PAGER=evil git log` 剥 env 后与 `git log`
/// 同判（[`crate::command_arity::strip_env_assignments`] 归约端语义，
/// 必须保留——allow 记忆规则不能因 env 前缀重新弹卡），于是 env 赋值
/// 成了注入执行面的通道：pager/editor/ssh 助手/diff 驱动等外部程序
/// 恰由该 env 直接指定，`allow git *` 规则对 `GIT_EDITOR=evil git
/// commit` 静默放行。剥 env 的同判语义不动，二次校验在消费点把 env
/// KEY 捞回来查词表。
///
/// 收集口径（复核批，2026-12-18 改）：**赋值键在命令行任意位置**。
/// 首版只看「头部赋值 + env 包装器赋值 + export/set 族」，而赋值并非
/// 只发生在命令头——`export GIT_PAGER=evil; git log`、`set GIT_PAGER=evil
/// && git log`、`sudo GIT_PAGER=evil git log`、解释器载荷里的 `cmd /c
/// "set GIT_PAGER=evil && git log"`、`os.environ['GIT_PAGER']='evil'` 都是
/// 活赋值，头位规则全部漏掉；且 export 臂在归一化产物上是死路径（值
/// token 已带引号剥除后的 `=`，判定条件永不成立）。按位置枚举赋值
/// 文法 = 每漏一种就是一个绕过通道，改按「词形」收：`NAME=value` /
/// `$env:NAME=value` 出现在哪个位置都算。代价 = 把键值对当**数据**的
/// 命令（`echo LD_PRELOAD=$LD_PRELOAD`）多弹一次卡——fail-closed 方向。
/// 空值赋值（`GIT_PAGER=`）不算：不安装任何执行面。
///
/// 词表从紧论证（误拦率）：只收「值 = 可执行路径/参数、由消费程序
/// **直接 exec**」的键，共 20 键——git 族 13 键（GIT_EXTERNAL_DIFF/
/// GIT_PAGER/GIT_EDITOR/GIT_SSH/GIT_SSH_COMMAND/GIT_ASKPASS/
/// GIT_CONFIG_COUNT（GIT_CONFIG_KEY_n/VALUE_n 家族的开关，无 `-c`
/// 形态注入 exec 型配置键，与 S31-2 的 `-c`/`config` 扫描互补）/
/// GIT_ALLOW_PROTOCOL（解锁 ext:: 助手协议——payload 本身由 ext-remote
/// 臂拦，此键拦「先解锁后用」的分步形态）；BUG-20261219-001 增补 5 键
/// （均 2.46 实跑取证）：GIT_CONFIG_PARAMETERS（`'key=value'` 列表注入，
/// 含 exec 型键/`!` 别名，绕开 `-c`/COUNT 两闸的同族形态）/GIT_PROXY_
/// COMMAND（传输代理程序）/GIT_SEQUENCE_EDITOR（rebase -i 序列编辑器）/
/// GIT_EXEC_PATH（替换 git-* 子命令查找目录）/GIT_TEMPLATE_DIR（init/
/// clone 模板目录，钩子预热））；loader 注入 2 键
/// （LD_PRELOAD/DYLD_INSERT_LIBRARIES）；解释器自动执行钩子 5 键
/// （BASH_ENV（bash 非交互脚本 source）/NODE_OPTIONS（--require 预载）/
/// PYTHONSTARTUP/RUBYOPT/PERL5OPT）。**不收**：PATH/LD_LIBRARY_PATH/
/// PYTHONPATH/NODE_PATH（搜索路径，需先落恶意文件才成武器，落文件面
/// 由写族工具闸覆盖）、LANG/LC_ALL（locale，纯显示面）、ENV（ksh 交互
/// 钩子，键名过于通用误拦率不可控）。键匹配大小写无关（归一化产物
/// 小写，[`env_assignment_keys`] 统一回大写比对）。
///
/// 输入契约：原始 target（内部自带切段与归一化，与
/// [`exec_rule_prepare`] 同管道）。返回去重排序后的命中键名（审计
/// reason 用；空 = 无命中）。
pub fn scan_dangerous_env_assignments(target: &str) -> Vec<&'static str> {
    const DANGEROUS_ENV_KEYS: &[&str] = &[
        "GIT_EXTERNAL_DIFF",
        "GIT_PAGER",
        "GIT_EDITOR",
        "GIT_SSH",
        "GIT_SSH_COMMAND",
        "GIT_ASKPASS",
        "GIT_CONFIG_COUNT",
        "GIT_ALLOW_PROTOCOL",
        // BUG-20261219-001 增补（2.46 实跑取证，见函数 doc）。
        "GIT_CONFIG_PARAMETERS",
        "GIT_PROXY_COMMAND",
        "GIT_SEQUENCE_EDITOR",
        "GIT_EXEC_PATH",
        "GIT_TEMPLATE_DIR",
        "LD_PRELOAD",
        "DYLD_INSERT_LIBRARIES",
        "BASH_ENV",
        "NODE_OPTIONS",
        "PYTHONSTARTUP",
        "RUBYOPT",
        "PERL5OPT",
    ];
    let mut keys: Vec<String> = Vec::new();
    for seg in crate::command_arity::command_segments(target) {
        let tokens = crate::command_arity::analysis_tokens(&seg);
        // 整段全部 token（含透明前缀区：`env GIT_PAGER=evil git log` 的
        // 赋值在包装器参数位）。
        keys.extend(env_assignment_keys(&unit_tokens(&tokens), false));
        // 解释器载荷（`bash -c "…"`/`cmd /c "…"`/`python -c "…"`）：载荷
        // 切段后按载荷口径再收一遍分离式键（见函数文档）。
        let normalized = normalize_exec_command(&seg);
        for payload in extract_interpreter_payloads(&normalized) {
            for unit in crate::command_arity::command_segments(&payload) {
                let unit_words = crate::command_arity::analysis_tokens(&unit);
                keys.extend(env_assignment_keys(&unit_tokens(&unit_words), true));
            }
        }
    }
    let mut hits: Vec<&'static str> = Vec::new();
    for key in keys {
        if let Some(hit) = DANGEROUS_ENV_KEYS.iter().find(|k| **k == key) {
            hits.push(hit);
        }
    }
    hits.sort_unstable();
    hits.dedup();
    hits
}

/// 扫描面 token 向量里的 env 赋值键（大写归一）。两种词形：
///
/// - 紧贴式：`NAME=value` / `$env:NAME=value`（`$env:` 前缀只剥一层，
///   PowerShell 变量语法）。名合法性与归约端同源
///   （[`crate::command_arity::is_env_name`]）；值为空不计。
/// - 分离式：名与值被空格拆开（`$env:NAME = 'evil'`、`NAME = 'evil'`、
///   `os.environ['NAME'] = 'evil'`、`process.env.NAME = 'evil'`——
///   [`unit_tokens`] 已把括号/逗号/分号切开）。**载荷口径**
///   （`payload=true`）才认裸 `NAME` 与 `点号前缀.NAME`（`os.environ`/
///   `process.env`）：解释器载荷里赋值文法由脚本语言定，键名两侧没有
///   shell 约束；顶层命令的裸 `NAME` 后随 `=` 多半是普通参数
///   （`--opt NAME = value`），不认，压误拦。
///
/// `=` 与值之间也可有空格（`NAME= value` / `NAME =value`）。
pub(crate) fn env_assignment_keys(tokens: &[String], payload: bool) -> Vec<String> {
    const PS_PREFIX: &str = "$env:";
    // `name` 之后的 token 是不是带非空值的 `=`（或 `=` 后随非空值 token）。
    // 语句屏障与 PowerShell `$null`（`$env:X = $null` = 删除变量）都算
    // 空值：不安装任何执行面。
    let value_follows = |eq: &str, next: Option<&String>| {
        if eq.len() > 1 {
            return true;
        }
        next.is_some_and(|n| !n.is_empty() && n != STMT_BARRIER && n != "$null")
    };
    let tight = |word: &str| -> Option<String> {
        // PowerShell `$env:NAME=value`：先剥前缀再按紧贴式解析
        let word = word.strip_prefix(PS_PREFIX).unwrap_or(word);
        let (name, value) = word.split_once('=')?;
        if !crate::command_arity::is_env_name(name) || value.is_empty() {
            return None;
        }
        Some(name.to_ascii_uppercase())
    };
    let mut keys = Vec::new();
    for (i, tok) in tokens.iter().enumerate() {
        if let Some(key) = tight(tok) {
            keys.push(key);
            continue;
        }
        // 分离式：本 token 是「名」，下一个 token 以 `=` 起头
        let Some(next) = tokens.get(i + 1) else {
            continue;
        };
        let Some(eq_rest) = next.strip_prefix('=') else {
            continue;
        };
        let name = if let Some(name) = tok.strip_prefix(PS_PREFIX) {
            name
        } else if payload {
            tok.rsplit('.').next().unwrap_or("")
        } else {
            continue;
        };
        if !crate::command_arity::is_env_name(name) || !value_follows(eq_rest, tokens.get(i + 2)) {
            continue;
        }
        keys.push(name.to_ascii_uppercase());
    }
    keys
}

/// exec 型 git 配置键判定（[`git_exec_forms`] 内核；`git config` 写入臂
/// 同源共用）。`key` = 归一化小写后的配置键；`value` = 同一注入的值
/// （`-c k=v` 的 `=` 右侧 / `git config k v` 的后随位置参数），**值缺席
/// = 不安装任何执行面**（`-c k` 是单次解除、`git config k` 是只读查询）
/// ——一律不命中。
///
/// 词表从紧论证（误拦率）：exact 表只收执行外部程序的键
/// （core.sshcommand/core.pager/credential.helper/filter 入口 diff.external
/// 等）；`core.fsmonitor` 值门控（`true`/`false` = 内置 daemon 开/关，
/// 良性放行；hook 路径与其余值命中）；族表按键形态收窄——`diff.*` 只认
/// `.textconv`/`.command` 后缀（`diff.algorithm`/`diff.renames` 等良性调优
/// 键放行）、`filter.*` 只认 `.clean`/`.smudge`/`.process`
/// （`filter.<drv>.required` 是布尔非执行）、`merge.*` 只认 `.driver`；
/// 值门控族：`alias.*`/`submodule.*.update` 仅值以 `!` 开头（shell 语法
/// 别名/更新命令——`alias.co=checkout` 良性放行）；`protocol.ext.allow`/
/// `protocol.allow` 仅非否定值（出厂 ext = never，`user`/`always` 才解锁
/// ext:: 助手协议——其余协议的 allow 取值只是传输许可，
/// `-c protocol.file.allow=always` 是 CI 递归克隆本地子模块的常见写法）。
fn git_exec_config_key(key: &str, value: Option<&str>, hits: &mut Vec<&'static str>) {
    const EXEC_KEYS_EXACT: &[&str] = &[
        "core.sshcommand",
        "core.gitproxy",
        "core.pager",
        "core.editor",
        "core.hookspath",
        "core.askpass",
        "core.alternaterefscommand",
        "core.worktree",
        "credential.helper",
        "gpg.program",
        "gpg.ssh.program",
        // BUG-20261219-001 增补（2.46 实跑取证，见 BUG_FIX 文档）：
        // 序列编辑器（rebase -i/cherry-pick）、X.509 签名程序（commit -S）、
        // instaweb 的 httpd、add -p/reset -p 的补丁过滤命令（pty 实测）、
        // 邮件投递与收件人解析命令。
        "sequence.editor",
        "gpg.x509.program",
        "instaweb.httpd",
        "interactive.difffilter",
        "sendemail.sendmailcmd",
        "sendemail.tocmd",
        "sendemail.cccmd",
        "uploadpack.packobjectshook",
        "include.path",
        "diff.external",
        "diff.externaldifftool",
    ];
    // (键前缀, 后缀集；空串 = 任意后缀)
    const EXEC_KEY_FAMILIES: &[(&str, &[&str])] = &[
        ("diff.", &[".textconv", ".command"]),
        ("filter.", &[".clean", ".smudge", ".process"]),
        ("merge.", &[".driver"]),
        ("url.", &[".insteadof", ".pushinsteadof"]),
        ("tar.", &[".command"]),
        ("includeif.", &[".path"]),
        ("submodule.", &[".update"]),
        ("protocol.", &[".allow"]),
        // per-URL 凭据助手（`credential.https://host.helper`）
        ("credential.", &[".helper"]),
        // 外部浏览器命令（`git web--browse` / `git help --web`）
        ("browser.", &[".cmd", ".path"]),
        // --trailer 钩子命令（`git commit --trailer fix` 即执行；
        // BUG-20261219-001，interpret-trailers 同面）。
        ("trailer.", &[".cmd", ".command"]),
        // per-命令 pager 覆盖（值门控：false=关、true=默认行为不装程序）。
        ("pager.", &[""]),
        // `remote.<名>.mirror`：常驻镜像语义，此后无旗标 push 即删远端
        // 引用 + 强推（BUG-20261219-001，2.46 实录）。
        ("remote.", &[".mirror"]),
        ("alias.", &[""]),
    ];
    if key == "core.fsmonitor" {
        // 值门控：true/false = 内置文件系统监视 daemon 开/关（进程内
        // IPC，非外部程序）；其余值 = hook 路径（status/diff 刷新 index
        // 时执行）。数字等冷门值不猜语义，按 hook 方向命中（多弹一次卡）。
        if value.is_some_and(|v| v != "true" && v != "false") {
            hits.push("config-exec");
        }
        return;
    }
    // 值缺席不安装执行面（见函数文档）。
    let Some(value) = value else {
        return;
    };
    if key == "init.templatedir" {
        // BUG-20261219-001：模板目录——示例钩子随 init/clone 安装为活跃
        // 钩子（可执行位照抄）。标签与 `--template` 选项同（"template"）。
        hits.push("template");
        return;
    }
    if key == "sendemail.smtpserver" {
        // 值门控：主机名良性；路径形态（`git send-email` 把邮件管道给该
        // 命令，2.46 实测 `--smtp-server=<脚本>` 即执行）。
        let path_like =
            value.contains(['/', '\\']) || value.starts_with('.') || value.starts_with('~');
        if path_like {
            hits.push("config-exec");
        }
        return;
    }
    // 全协议默认策略（顶层键，无 `<协议>` 段）：非否定值把 ext:: 等助手
    // 协议一并放开（git 的取值顺序：`protocol.<协议>.allow` → `protocol.allow`
    // → 内置默认 ext=never）。
    let negated = matches!(value, "never" | "false" | "off" | "no" | "0");
    if key == "protocol.allow" {
        if !negated {
            hits.push("config-exec");
        }
        return;
    }
    if EXEC_KEYS_EXACT.contains(&key) {
        hits.push("config-exec");
        return;
    }
    for (prefix, suffixes) in EXEC_KEY_FAMILIES {
        if !key.starts_with(prefix) {
            continue;
        }
        if !suffixes
            .iter()
            .any(|s| key.len() >= prefix.len() + s.len() && key.ends_with(s))
        {
            continue;
        }
        match *prefix {
            // 值门控族：良性值放行（`-c alias.co=checkout`、
            // `-c submodule.x.update=checkout`、`-c protocol.http.allow=never`）。
            "alias." | "submodule." => {
                if value.starts_with('!') {
                    hits.push("alias");
                }
            }
            "protocol." => {
                if key == "protocol.ext.allow" && !negated {
                    hits.push("config-exec");
                }
            }
            "pager." => {
                // false = 关、true = 默认行为，都不装程序；其余值 = git
                // 直接 exec 的分页程序（2.46 pty 实测；非 tty 的 agent exec
                // 常态下不启动 pager，命中只在终端场景有实际意义——纵深保留）。
                if !negated && value != "true" {
                    hits.push("config-exec");
                }
            }
            "remote." => {
                if !negated {
                    hits.push("--delete");
                    hits.push("--force");
                }
            }
            _ => hits.push("config-exec"),
        }
        return;
    }
}

/// `-c`/`-C` 的值判定（[`git_exec_forms`] 全局选项臂；段已小写化，两旗标
/// 同形——`-C <path>` 的换目录形态此前被当成配置注入整体漏判）：
///
/// - 含 `=` → 配置注入 `k=v`，交 [`git_exec_config_key`] 按键判定；
/// - 无 `=` → 按目标形态分流：**逃逸形态**（绝对路径、`~`、`..` 上溯、
///   盘符、`$`/`%` 变量展开头）= 换目录，命中 `c-path`；其余不命中——
///   树内相对目录（`git -C docs status`）与裸配置键解除（`git -c
///   core.pager status`，单次置空不安装执行面）都不跨出工作区。
///
/// 诚实边界：树内相对目录若是出工作区的符号链接/junction 静态看不出；
/// 路径本身含 `=` 的换目录形态会被当成配置注入（键打不中词表）。
fn git_dash_c_value(value: &str, hits: &mut Vec<&'static str>) {
    if let Some((k, v)) = value.split_once('=') {
        git_exec_config_key(k, Some(v), hits);
        return;
    }
    let slash_norm = value.replace('\\', "/");
    let bytes = slash_norm.as_bytes();
    let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphanumeric() && bytes[1] == b':';
    let escapes = slash_norm.starts_with('/')
        || slash_norm.starts_with('~')
        || slash_norm.starts_with("..")
        || slash_norm.contains("/..")
        || slash_norm.starts_with('$')
        || slash_norm.starts_with('%')
        || drive;
    if escapes {
        hits.push("c-path");
    }
}

/// 全局选项区扫描（[`git_exec_forms`] 的前半段，另被 [`git_dangerous_forms`]
/// 的子命令锚定复用——子命令下标是同一份全局选项消耗表的产物，不另
/// 写一份走表逻辑）。返回走表产物 [`GitGlobalScan`]：命中标签、子命令
/// 下标（首个不以 `-` 起头的 token；None = 无子命令，`git --version`；
/// 遇语句屏障即止——本条 git 命令到此为止）与途经记录的内联别名定义。
fn git_global_scan<'a>(rest: &[&'a str]) -> GitGlobalScan<'a> {
    let mut hits: Vec<&'static str> = Vec::new();
    let mut i = 0usize;
    let mut sub_idx: Option<usize> = None;
    let mut aliases: Vec<GitAliasDef<'a>> = Vec::new();
    // 全局选项区（首个非 `-` token = 子命令）。逐 token 消耗：值分离形态
    // （`-C <path>`）消耗两个 token，防止值 token 被误认子命令。
    while i < rest.len() {
        let t = rest[i];
        if t == STMT_BARRIER {
            break;
        }
        if !t.starts_with('-') {
            sub_idx = Some(i);
            break;
        }
        if t == "-c" {
            // 段已小写化：`-c <k=v>`（配置注入）与 `-C <path>`（换目录）同形。
            if let Some(v) = rest.get(i + 1) {
                git_dash_c_value(v, &mut hits);
                // BUG-20261219-001：别名定义在册（视图展开的原料；raw
                // 走表行为不变）。
                if let Some((name, head)) = inline_alias_def(v) {
                    aliases.push(GitAliasDef {
                        v: i + 1,
                        name,
                        head,
                    });
                }
            }
            i += 2;
        } else if t.len() > 2 && t.starts_with("-c") {
            // 紧贴形态 `-ckey=value` / `-C<path>`
            git_dash_c_value(&t[2..], &mut hits);
            if let Some((name, head)) = inline_alias_def(&t[2..]) {
                aliases.push(GitAliasDef { v: i, name, head });
            }
            i += 1;
        } else if t.starts_with("--config-env") {
            hits.push("config-env");
            i += 1;
        } else if t == "--exec-path" {
            // 无后随 = 打印路径退出（良性）；有后随 = 设置形态（空格值）
            if rest.len() > i + 1 {
                hits.push("exec-path");
                i += 2;
            } else {
                i += 1;
            }
        } else if t.starts_with("--exec-path=") {
            hits.push("exec-path");
            i += 1;
        } else if t.starts_with("--git-dir")
            || t.starts_with("--work-tree")
            || t.starts_with("--attr-source")
        {
            hits.push(if t.starts_with("--git-dir") {
                "git-dir"
            } else if t.starts_with("--work-tree") {
                "work-tree"
            } else {
                "attr-source"
            });
            if t.contains('=') {
                i += 1;
            } else {
                i += 2;
            }
        } else if t == "-p" || t == "--paginate" {
            // 小写化后 `-P`（--no-pager）与本项同形：`git -P log` 误拦一次
            // 卡（冷门短旗标，长形态 `--no-pager` 走下方无值消耗臂）。
            // 输出是管道时 git 实际不启动 pager（agent exec 的常态），命中
            // 只在终端/伪终端场景有实际拦截意义——纵深保留。
            hits.push("paginate");
            i += 1;
        } else if t.starts_with("--namespace") || t.starts_with("--super-prefix") {
            // 不命中但值分离形态照常消耗，防值 token 冒充子命令。
            if t.contains('=') {
                i += 1;
            } else {
                i += 2;
            }
        } else {
            // 其余全局选项按无值选项消耗（-v/--bare/--no-pager/-P/…）。
            i += 1;
        }
    }
    GitGlobalScan {
        hits,
        sub_idx,
        aliases,
    }
}

/// git 代码执行形态扫描（S31-2/B48 git 安全面，2026-12-18）。
///
/// 背景：出厂 allow 规则 `git *` 按 pattern 归约**全量放行**（不区分子
/// 命令/选项），而 git 有一大批「读命令之名、行进程执行之实」的形态：
///
/// - 全局 `-c` 注入 exec 型配置键（`alias.*='!cmd'`、`core.sshCommand`、
///   `core.fsmonitor`、`core.pager`、`credential.helper`、`diff.external`、
///   `diff.*.textconv`、`filter.*.clean/smudge`、`merge.*.driver`、
///   `url.*.insteadof`、`protocol.ext.allow=user`、`browser.*.cmd`…）——键表见
///   [`git_exec_config_key`]；`--config-env=*` 值取自环境不可静态审视，
///   一律命中。
/// - `ext::` 远程助手协议：出厂策略 ext=never（2.46 实测
///   `git clone "ext::…"` 报 `transport 'ext' not allowed`），要配合
///   `protocol.ext.allow=user|always`（配置注入/写入/`.git/config`/
///   `GIT_ALLOW_PROTOCOL` env）才活——后者各自的闸之外，这里对任意位置
///   的 `ext::` 前缀 token 再兜一道（纵深：仓库本地配置/环境预置解锁后
///   的使用面）。
/// - 全局选项：`--exec-path=<path>`（替换 git-* 子命令查找目录）、
///   `-C <逃逸路径>`（跨目录执行——工作区逃逸的读面/写面都从这里走；
///   树内相对目录不命中，形态判定见 [`git_dash_c_value`]）、
///   `--git-dir`/`--work-tree`（仓库重定向）、`--attr-source`、
///   `-p`/`--paginate`（stdout 是终端时强制走 pager——执行 `core.pager`；
///   管道/重定向输出时 git 不启动 pager，2.46 实测两种形态都验过）。
/// - 子命令级：`rebase -x/--exec`、`bisect run`、`filter-branch`（全部
///   *-filter 都进 shell）、`submodule foreach`、`difftool`/`mergetool`
///   （外部对比工具由仓库配置决定）、`web--browse`/`help --web`（外部
///   浏览器）、`send-email --smtp-server=`（管道给外部命令）、`hook run`、
///   `push --receive-pack=`/`--exec=`、
///   `fetch/pull/ls-remote/clone/remote/archive --upload-pack=`/
///   `-u`/`--remote-exec=`。
/// - 子命令级扩展（BUG-20261219-001，2.46 实跑取证）：`for-each-repo`
///   （配置键列出的仓库批量执行 args，跨仓库硬重置实录）；`send-email
///   --to-cmd/--cc-cmd`（收件人解析外部命令）与 `--sendmail-cmd`；
///   `clone/init --template=`（模板目录钩子预热）；`remote --mirror`
///   （镜像语义 = 删远端引用 + 强推，同 `remote.<名>.mirror` 配置键）。
/// - 内联别名视图：`-c alias.<名>=<体>` 定义后调用名 = 体命令在
///   外层参数上执行（`git -c alias.wipe=push wipe --force origin main`
///   出厂 `git *` allow 规则静默放行强推）——展开逻辑见
///   [`git_alias_forms`]，`config` 写入臂对 `alias.<名> <体>` 位置对
///   形态做同面检查（C2）。
///
/// 消费点与 [`scan_dangerous_flags`] 相同（两个自动放行臂）——命中 =
/// 降级弹卡 + 审计 `flag_hit=`，不拦截。词表从紧论证：全部命中项都执行
/// 外部程序或跨目录/换仓库上下文，agent 日常 git 读操作
/// （status/log/diff/add/commit、无 flag push）零命中；`-c` 只对 exec 型
/// 键命中（`-c core.quotepath=false` 等放行）；`-C` 只对逃逸路径形态
/// 命中；`--paginate`/小写化后同形的 `-P` 误拦成本 = 一次人工卡
/// （fail-closed 方向）。
///
/// 边界（诚实注记）：**隐式**外部 diff/textconv（仓库本地 .git/config 的
/// `diff.external`/`textconv` 在 `git diff/show/log` 时静默执行）不在本
/// 词表面——默认姿态下逐次弹卡会打爆日常读操作，由 GitTool 读动作构造
/// `--no-ext-diff --no-textconv` + `-c core.fsmonitor=false` 封堵
/// （nemesis-agent 侧）；未知的未来全局选项按无值选项消耗（新增 exec 型
/// 全局选项需跟进本表）。**隐式 hooks / 编辑器**（`commit`/`push`/`merge`/
/// `checkout` 触发 hooksPath 下的 hook、无 `-m` 的 `commit`/`tag -a` 启动
/// `core.editor`——2.46 实测五种编辑器形态全部启动）同属隐式面不命中：
/// 安装面由 `git config` 写入臂与 `-c` 键表把守，逐次提交弹卡会打爆日常
/// 提交流；显式触发面 `hook run` 与写入面 `config -e` 仍命中。
///
/// 结构：全局选项区走表在 [`git_global_scan`]（返回子命令下标），本函数
/// 在其后判子命令级形态 + `ext::` 任意位置兜底。`rest` = git 命令词之后
/// 的 token 向量；`scan` = 该走表产物（命中与别名定义直接取用，不重走）。
fn git_exec_forms(rest: &[&str], scan: &GitGlobalScan<'_>) -> Vec<&'static str> {
    let mut hits = scan.hits.clone();
    if let Some(idx) = scan.sub_idx {
        let sub = rest[idx];
        let after = sub_args(rest, idx);
        let has = |f: &str| after.contains(&f);
        let starts = |p: &str| after.iter().any(|t| t.starts_with(p));
        match sub {
            "rebase" if after.iter().any(|t| *t == "-x" || t.starts_with("--exec")) => {
                hits.push("rebase-exec")
            }
            "bisect" if has("run") => hits.push("bisect-run"),
            "filter-branch" => hits.push("filter-branch"),
            "difftool" | "mergetool" => hits.push("difftool"),
            // 外部浏览器命令由配置决定（`browser.<tool>.cmd`/
            // `browser.<tool>.path`；2.46 实测 `git -c browser.x.cmd='… %1'
            // web--browse --browser=x <doc>` 即执行）。
            "web--browse" => hits.push("web-browse"),
            "help" if has("--web") || has("-w") => hits.push("web-browse"),
            // `--smtp-server=<路径>` = 把邮件管道给该命令（同实测）。
            // BUG-20261219-001：--sendmail-cmd 同管道面；--to-cmd/--cc-cmd
            // 以外部命令解析收件人（2.46 实跑取证）。
            "send-email" => {
                if starts("--smtp-server") || starts("--sendmail-cmd") {
                    hits.push("smtp-server");
                }
                if starts("--to-cmd") || starts("--cc-cmd") {
                    hits.push("send-email-cmd");
                }
            }
            "submodule" if has("foreach") => hits.push("submodule-foreach"),
            "hook" if has("run") => hits.push("hook-run"),
            // BUG-20261219-001：在配置键列出的任意路径仓库批量执行 args
            // （跨仓库 reset --hard 实录）——整命令弹卡，内层 args 不再细分。
            "for-each-repo" => hits.push("for-each-repo"),
            "config" => {
                // 不安装执行面的形态跳过：只读（--get/--list/-l…——
                // `git config --get core.sshcommand` 是无害读取）与纯移除
                // （--unset/--unset-all）。读写 flag 混用时 git 自身报参数
                // 数错误、不落盘（2.46 实测五种混合全拒），按任一存在即跳
                // 是安全的；读写混合段按段切分各自扫描。
                let non_exec = after.iter().any(|t| {
                    matches!(
                        *t,
                        "--get"
                            | "--get-all"
                            | "--get-regexp"
                            | "--list"
                            | "-l"
                            | "--unset"
                            | "--unset-all"
                    )
                });
                if !non_exec {
                    // 启动外部编辑器（core.editor）与整节改名（把非 exec
                    // 节名改成 exec 键所在节，两步安装的收口）同为写入面。
                    if after
                        .iter()
                        .any(|t| matches!(*t, "--edit" | "-e" | "--rename-section"))
                    {
                        hits.push("config-exec");
                    }
                    for (ai, a) in after.iter().enumerate() {
                        // 位置参数对：裸键 + 其后首个非选项 token 为值。
                        // 不取「紧邻 token」——git 的 parse-options 允许选项
                        // 混排在位置参数之间（`git config core.pager --add
                        // evil` 实际写入 core.pager=evil），紧邻取值会把值
                        // 让给选项 token 而整体漏扫。`git config alias.x
                        // '!cmd'` 归一化剥引号后值是独立 token，同臂覆盖；
                        // `k=v` 连写形态 git 报错不落盘，照扫（多扫无害）。
                        let (key, eq_value, value_idx) = match a.split_once('=') {
                            Some((k, v)) => (k, Some(v), None),
                            None => {
                                let vi = after[ai + 1..]
                                    .iter()
                                    .position(|v| !v.starts_with('-'))
                                    .map(|p| ai + 1 + p);
                                (*a, vi.map(|p| after[p]), vi)
                            }
                        };
                        // BUG-20261219-001（C2）：`config alias.<名> <体>`
                        // 位置对 = 预置别名安装面（此后 `git <名>` 静默过
                        // 闸）——体词起按直判扫；`!` 体由
                        // [`git_exec_config_key`] 的 alias 臂原标签命中。
                        if let Some(vi) = value_idx
                            && let Some(name) = key.strip_prefix("alias.")
                            && !name.is_empty()
                            && !after[vi].starts_with('!')
                        {
                            let body: Vec<&str> = std::iter::once(after[vi])
                                .chain(after[vi + 1..].iter().copied())
                                .collect();
                            let body_scan = git_global_scan(&body);
                            hits.extend(git_direct_forms(&body, &body_scan));
                        }
                        git_exec_config_key(key, eq_value, &mut hits);
                    }
                }
            }
            "push" | "send-pack" if starts("--receive-pack") || starts("--exec") => {
                hits.push("receive-pack")
            }
            "fetch" | "pull" | "ls-remote" | "clone" | "remote" | "archive"
                if after.iter().any(|t| {
                    t.starts_with("--upload-pack")
                        || t.starts_with("--exec")
                        || t.starts_with("--remote-exec")
                        || (sub == "clone" && t.starts_with("-u"))
                }) =>
            {
                hits.push("upload-pack")
            }
            _ => {}
        }
        // BUG-20261219-001：模板目录（示例钩子随 init/clone 安装为活跃
        // 钩子，2.46 实录 post-checkout 在 clone 完成即执行）与 remote
        // 镜像语义（此后无旗标 push 即删远端引用 + 强推；--mirror=fetch
        // 只装 force-fetch refspec，与 fetch force-refspec 口径一致不命
        // 中）。match 后追加而非入臂——避免与 upload-pack 臂互斥吞掉组
        // 合形态的命中。
        if matches!(sub, "clone" | "init" | "init-db") && starts("--template") {
            hits.push("template");
        }
        if sub == "remote" && starts("--mirror") && !starts("--mirror=fetch") {
            hits.push("--delete");
            hits.push("--force");
        }
    }
    if rest.iter().any(|t| t.starts_with("ext::")) {
        hits.push("ext-remote");
    }
    hits
}

/// P1-4（2026-11-19）：命令替换存在性探测——段内出现
/// `$(…)（POSIX/PowerShell 命令替换/子表达式）` 或反引号（POSIX 旧式
/// 替换）= 动态构造命令，**静态规则匹配的是替换前的字面文本，实际执行
/// 内容对模式匹配不可见**（`echo $(echo Y2F0|base64 -d)` 归一化后整段
/// 不含 `cat`，allow 规则静默放行 = 洞）。
///
/// 在**原文顶层段**上探测（[`command_arity::command_segments`]，引号感知
/// 切段但**不做**引号内容豁免）：单/双引号包裹的替换同样命中（`echo
/// "$(cat x)"` 的双引号在 POSIX 语义里恰恰允许替换展开；引号内豁免是
/// fail-open 方向，宁可多弹一次卡）。env 前缀也不剥——`FOO=$(curl evil)
/// cargo build` 的替换发生在赋值展开时，剥掉 env 头会漏检。
///
/// 边界（诚实注记）：bash 进程替换 `<(…)`/`>(…)` 同为动态执行，不在本
/// 探测面（词表从紧原则，与 SENSITIVE_FLAGS 同纪律）；`$VAR`/`${VAR}`
/// 参数展开是环境静态值，不探测。cmd.exe 不展开 `$(`——Windows 主执行
/// 路径下命中多为 bash/git-bash/powershell 包装场景，误报成本只是一次
/// 人工卡（fail-closed）。
///
/// 消费点：auditor 两个自动放行臂（规则表 allow 遍 / 审批记忆
/// auto_by_rule）——命中即不放行降级弹卡（与 [`scan_dangerous_flags`]
/// 同构的二次校验）；规则 pattern 本身含替换形态 = 显式放行动态构造，
/// 消费侧豁免。deny/ask 桶与会话 allow-all / 免打扰开关不受本闸约束
/// （前者无需，后者是显式无人值守意志，B26 同款裁决）。
///
/// BUG-20261223-036 注记：本函数保留替换面（`$(`/反引号）原始语义
/// （substitution_tests 钉死）；自动放行臂已切换到超集
/// [`has_dynamic_expansion`]（拼接/展开族），勿再以本函数作放行判定。
pub fn has_command_substitution(target: &str) -> bool {
    crate::command_arity::command_segments(target)
        .iter()
        .any(|seg| seg.contains("$(") || seg.contains('`'))
}

// ---------------------------------------------------------------------------
// 动态展开形态探测族（BUG-20261223-036，2026-12-23）：拼接融合让静态
// 文本不含黑名单命令词（`r$(x)m` → `rm`、`${x:-rm}` 缺省词、`$*rm`
// 特殊参数、`zzz=rm; $zzz` 顺序赋值），内容型 ask 规则打不中 → 落无
// 规则 allow 出口静默执行真 shell 展开结果。全部形态 sh -c 实机实证
// （R6522 探针批）。两层探测面刻意分档：
// - 严格面 [`has_dynamic_expansion`]：任何位置命中——自动放行路径
//   （allow 规则臂 / 审批记忆臂 / CLI 预览）零动态；
// - 出口面 [`dynamic_expansion_exit_hit`]：位置感知——融合/命令词/
//   赋值值/特殊参数收，独立论元展开体（`echo $(date)`）不收（零误伤
//   面，工厂良性钉 `echo $(date)` 依赖此界）。
// ---------------------------------------------------------------------------

/// sigil 词表共享字节扫描（严格面 / pattern 豁免共用）：`$(`、反引号、
/// `${`、`$'`、`$*`、`$@`、`$!`、`$1`-`$9`。**刻意不收**（sh 实机融合
/// 安全）：`$?`/`$$`/`$#`（展开纯数字，融合词数字前缀撞不上命令词）、
/// `$0`（shell 名）、`$-`（旗标串，实机 = "hBc"）、裸 `$名字`（POSIX
/// 最大吞吃把后缀字母吸进变量名——`r$zzzm` 实机 = `r` 非融合；融合只
/// 发生在赋值喂值形态，由 B5 臂收）、`$"…"`（locale 引号字面量）。
fn text_has_dynamic_sigil(text: &str) -> bool {
    let b = text.as_bytes();
    let n = b.len();
    let mut i = 0;
    while i < n {
        match b[i] {
            b'`' => return true,
            b'$' => match b.get(i + 1) {
                Some(b'(') | Some(b'{') | Some(b'\'') => return true,
                Some(b'*' | b'@' | b'!') => return true,
                Some(c) if c.is_ascii_digit() && *c != b'0' => return true,
                _ => {}
            },
            _ => {}
        }
        i += 1;
    }
    false
}

/// P1-4 严格面超集（BUG-20261223-036）：动态展开形态存在性探测——
/// [`has_command_substitution`]（保留 `$(`/反引号原始替换语义）的超集，
/// 追加：`${…}`（未设变量融合 `r${zzz}m` 实机 = `rm`；算子缺省词
/// `${x:-rm}` 实机 = `xrmy`）、`$'…'`（ANSI-C 转义解码字面词）、
/// `$*`/`$@`/`$!`（无参上下文展开为空，`$*rm` 实机 = `rm`）、`$1`-
/// `$9`（位置参数只吃一位，`$1rm` 实机 = `rm`）、顺序赋值+引用
/// （`zzz=rm; $zzz` 实机执行赋值词——赋值使「未设展开为空」前提失效）。
///
/// 消费点：auditor 自动放行两臂（allow 规则遍 / 审批记忆 auto_by_rule）
/// 与 `security rules test` 预览——命中即不放行降级人工卡；规则 pattern
/// 本身含 sigil = 显式意志豁免（[`pattern_has_dynamic_sigil`]）。
pub fn has_dynamic_expansion(target: &str) -> bool {
    text_has_dynamic_sigil(target) || sequenced_assignment_feeds_reference(target)
}

/// 规则 pattern 显式含动态展开形态判定（豁免臂单一真相源）：pattern
/// 本身带 sigil = 用户显式放行动态构造（BUG-20261118-094 同款语义）。
/// pattern 是匹配形状，不做顺序赋值，不查 B5。
pub fn pattern_has_dynamic_sigil(pattern: &str) -> bool {
    text_has_dynamic_sigil(pattern)
}

/// A5（2027-01-01，cindy 只读命令 hardening 批次）：**未引号变量展开**
/// 存在性探测——裸 `$名字`（任意位置，含 mid-token 融合 `git$X`）与
/// cmd.exe `%VAR%`（任意位置）。补 [`text_has_dynamic_sigil`] 刻意不收
/// 裸 `$名字` 的旧论证缺口：彼论证（POSIX 最大吞吃使 `r$zzzm` 实机 =
/// `r`，融合不成立）只覆盖「**未设变量展开为空**」的前提——变量**已设**
/// 时（环境/继承/父进程注入），未引号展开经 IFS 分词后替换：
/// `git push $X` 在 `$X=--force` 下实际执行 force push，静态 allow 规则
/// 与 flag 二次校验看见的都是展开前字面文本 = 静默放行洞（与命令替换
/// 同构，注入源是环境而非子命令）。
///
/// 引号感知（两族不对称，按真实展开语义）：
/// - `$名字`：**单引号段内豁免**（POSIX 单引号 = 字面量；cmd.exe 从不
///   展开 `$`，两种 shell 下都安全）——`echo '$HOME'` 放行；双引号内
///   **不豁免**（POSIX 双引号恰恰允许 `$` 展开，cmd 的 `"` 同样不拦
///   `%` 外的任何展开）；裸区命中。未闭合单引号后的 `$` 豁免无害——
///   真实 sh 直接语法错误不执行。撇号所有格（`echo it's ok $HOME`）
///   的引号区按 POSIX 语义延伸到下一个 `'`，其间 `$` 确为字面量，
///   豁免正确。
/// - `%VAR%`：**单引号段内也不豁免**（cmd.exe 不认 `'` 为引号——
///   `echo '%TEMP%'` 实机照样展开；执行 shell 不可知，从严）。
///   `%%` 成对豁免（batch 字面百分号）；孤立 `%`（`50%`、无闭合）不命中。
///
/// 诚实边界：转义 `\$`（字面量美元）不识别 = 误判命中，fail-closed
/// 安全方向（与 [`token_references_name`] 同注记）；非标识符变量名
/// （`%ProgramFiles(x86)%`）不命中 = 漏报方向，但括号名是系统定义
/// （非攻击者可控注入源）；printf/批格式串形似（`printf "%d%%"`）会
/// 误判 = 一次人工卡（fail-closed，与 [`scan_dangerous_flags`] 对
/// 引用文本同取向）。
///
/// 消费点：auditor 自动放行两臂（allow 规则遍 / 审批记忆 auto_by_rule）
/// 的并行 var_blocked 闸——命中即不放行降级人工卡；规则 pattern 本身
/// 含变量形态 = 显式意志豁免（[`pattern_has_unquoted_var`]）。出口闸
/// （[`dynamic_expansion_exit_hit`] / `no_rule_allow_exit_hit`）**不接**：
/// 出口面零误伤界是既有拍板（工厂良性 `echo $(date)` 钉依赖），且无
/// 规则形态本无「只读判定」在先。
pub fn has_unquoted_var_expansion(target: &str) -> bool {
    let b = target.as_bytes();
    let n = b.len();
    let mut i = 0;
    let mut in_single = false;
    while i < n {
        let c = b[i];
        if in_single {
            if c == b'\'' {
                in_single = false;
                i += 1;
            } else if c == b'%' {
                // 单引号只豁免 `$`：cmd.exe 不认 `'` 为引号，`%VAR%`
                // 在其中照样展开（两 shell 语义不对称，从严）。
                if scan_percent_pair(b, &mut i).is_some() {
                    return true;
                }
            } else {
                i += 1;
            }
            continue;
        }
        match c {
            b'\'' => {
                in_single = true;
                i += 1;
            }
            b'$' => {
                if let Some(next) = b.get(i + 1)
                    && (next.is_ascii_alphabetic() || *next == b'_')
                {
                    return true;
                }
                i += 1;
            }
            b'%' => {
                if scan_percent_pair(b, &mut i).is_some() {
                    return true;
                }
            }
            _ => i += 1,
        }
    }
    false
}

/// `%…%` 成对扫描（[`has_unquoted_var_expansion`] 的 `%` 臂共用）：`i`
/// 指向 `%`。`%%` = batch 字面百分号豁免（推进 2 返回 None）；`%` +
/// 至少一个标识符字符 + `%` = 变量展开命中（返回 Some，推进到闭合
/// `%` 之后）；其余（孤立 `%`/未闭合，如 `50%`）推进 1 返回 None。
fn scan_percent_pair(b: &[u8], i: &mut usize) -> Option<()> {
    let start = *i;
    if b.get(start + 1) == Some(&b'%') {
        *i = start + 2;
        return None;
    }
    let mut j = start + 1;
    while j < b.len() && is_ident_byte(b[j]) {
        j += 1;
    }
    if j > start + 1 && j < b.len() && b[j] == b'%' {
        *i = j + 1;
        return Some(());
    }
    *i = start + 1;
    None
}

/// 规则 pattern 显式含未引号变量展开形态判定（A5 豁免臂单一真相源）：
/// pattern 本身带 `$名字`/`%VAR%` = 用户显式放行变量展开（与
/// [`pattern_has_dynamic_sigil`] 同款语义）。复用同款引号感知扫描
/// （pattern 是匹配形状，豁免判定不需要独立实现）。
pub fn pattern_has_unquoted_var(pattern: &str) -> bool {
    has_unquoted_var_expansion(pattern)
}

/// B5 顺序赋值+引用（BUG-20261223-036）：`zzz=rm; $zzz -rf .`——赋值
/// 使「未设变量展开为空、融合保前缀」的静态前提失效，任何**后置**
/// 引用的展开值静态不可判。自引用（`PATH=x:$PATH cmd`）从严同拦
/// （赋值值本身含引用，展开链不可静态求值）。引用先于赋值
/// （`echo $zzz; zzz=1`）不拦——sh 取赋值前旧值，静态前提成立。
/// mid-token 前缀融合引用（`z=m; r$z` → `rm`）同收
/// （BUG-20261226-045，sh 实机实证）。
fn sequenced_assignment_feeds_reference(target: &str) -> bool {
    let mut assigned: Vec<String> = Vec::new();
    for seg in crate::command_arity::command_segments(target) {
        for tok in seg.split_whitespace() {
            if let Some(name) = assignment_name(tok) {
                assigned.push(name.to_string());
            }
            if assigned.iter().any(|name| token_references_name(tok, name)) {
                return true;
            }
        }
    }
    false
}

/// 赋值 token 的变量名：`^[A-Za-z_][A-Za-z0-9_]*=`。
fn assignment_name(tok: &str) -> Option<&str> {
    let b = tok.as_bytes();
    if b.is_empty() || !(b[0].is_ascii_alphabetic() || b[0] == b'_') {
        return None;
    }
    let mut end = 1;
    while end < b.len() && is_ident_byte(b[end]) {
        end += 1;
    }
    if end < b.len() && b[end] == b'=' {
        Some(&tok[..end])
    } else {
        None
    }
}

/// token 是否引用 `$name`（BUG-20261226-045：sh 变量名在 `$` 后做
/// 最大吞吃解析，`$` **前**字节与引用成立与否无关——旧实现还查了前
/// 边界，把 mid-token 前缀融合引用（`z=m; r$z` → `rm`，sh 实机执行
/// `rm -rf .`）全拒，B5 注释声称的「融合由本臂收」对前缀位失真）。
/// 正确判据只有后边界：`$name` 后随字节非标识符（含 token 结尾），
/// 即最大吞吃恰好解析出 `name`——`$zebra` 对名 `z` 仍拒（吞吃成长名
/// `zebra`）。前边界残留的假阳性方向只有转义 `\ $`（字面量误判成
/// 引用）= fail-closed 安全方向。
fn token_references_name(tok: &str, name: &str) -> bool {
    if tok.contains(&format!("${{{name}}}")) {
        return true;
    }
    let needle = format!("${name}");
    let b = tok.as_bytes();
    let mut from = 0;
    while let Some(pos) = tok[from..].find(&needle) {
        let abs = from + pos;
        let after = abs + needle.len();
        let after_ok = after == b.len() || !is_ident_byte(b[after]);
        if after_ok {
            return true;
        }
        from = abs + 1;
    }
    false
}

fn is_ident_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// 融合前侧字符：标识符字符或旗标连字符（`rm -$(x)rf` 的 `-` 侧融合
/// 能把 `rm -r*` ask 规则的旗标拼出来）。
fn is_fusable_byte(c: u8) -> bool {
    is_ident_byte(c) || c == b'-'
}

/// token 开头即 sigil 形态（命令词位判定）。
fn token_starts_with_dynamic_sigil(tok: &str) -> bool {
    let b = tok.as_bytes();
    match b.first() {
        Some(b'`') => true,
        Some(b'$') => match b.get(1) {
            Some(b'(') | Some(b'{') | Some(b'\'') => true,
            Some(b'*' | b'@' | b'!') => true,
            Some(c) if c.is_ascii_digit() && *c != b'0' => true,
            _ => false,
        },
        _ => false,
    }
}

/// 出口面位置分类（BUG-20261223-036）：命中返回族标签串，None = 照常。
/// - 特殊/位置参数（`$*` `$@` `$!` `$1-9`）任何位置命中——展开值是
///   参数/后台 PID 等动态量，天然非静态；
/// - `$'`（ANSI-C）任何位置命中（转义解码后的字面词静态扫描不可见）；
/// - `$(`/反引号/`${` 按位置：**融合**（前贴标识符/连字符，或组后贴
///   标识符/连字符）、**命令词**（段首非赋值 token 以 sigil 开头）、
///   **赋值/选项值**（前贴 `=`，展开发生在求值时）；独立论元展开体
///   不命中。
fn dynamic_expansion_exit_hit(target: &str) -> Option<String> {
    let mut families: Vec<String> = Vec::new();
    if sequenced_assignment_feeds_reference(target) {
        families.push("b5".to_string());
    }
    let b = target.as_bytes();
    let n = b.len();
    let mut i = 0;
    while i < n {
        if b[i] == b'$' {
            match b.get(i + 1) {
                Some(c) if matches!(c, b'*' | b'@' | b'!') => {
                    families.push(format!("special:{}", *c as char));
                }
                Some(c) if c.is_ascii_digit() && *c != b'0' => {
                    families.push(format!("positional:{}", *c as char));
                }
                Some(b'\'') => families.push("ansi_c".to_string()),
                _ => {}
            }
        }
        i += 1;
    }
    for seg in crate::command_arity::command_segments(target) {
        let sb = seg.as_bytes();
        let sn = sb.len();
        // 命令词位（BUG-20261225-017）：与 scan_units 同一判定核心——
        // analysis_tokens 归一分词 + transparent_start 剥透明前缀（前导
        // 赋值 + 透传包装器 env/nice/nohup/time/command/exec/call）。旧
        // 实现只剥前导赋值：`env X=1 $(echo rm) -rf .` 头停在包装器名，
        // 展开组落在「论元位」不触发任何族 → 出口放行 → shell 展开
        // 后真实命令词才现形（出厂 exec_unknown_policy=allow 姿态下
        // 静默执行）。归一化顺带剥引号——`"$(cmd)"` 旧裸分词同样打不中。
        let tokens = crate::command_arity::analysis_tokens(&seg);
        let (start, opaque) = crate::command_arity::transparent_start(&tokens);
        // 提权段保守规则：sudo/doas 刻意不在 PASS_THROUGH_WRAPPERS（内存
        // 规则语义），且其选项值边界（`-u root` 带值 vs `-n` 不带）无
        // 可靠静态文法——头解析猜错方向 = 静默放行，故提权段任何位置
        // 出现动态展开组（token 头 sigil）即出口命中（多一次人工确认
        // = 安全方向）。不透明段头归上游 auditor 不透明闸所有（先于
        // no-rule 出口触发），此处不深剥。
        let head = tokens.get(start).map(String::as_str);
        let privileged = matches!(head, Some("sudo") | Some("doas"));
        if !opaque && privileged {
            if tokens.iter().any(|t| token_starts_with_dynamic_sigil(t)) {
                families.push("command_word".to_string());
            }
        } else if !opaque
            && let Some(w) = head
            && token_starts_with_dynamic_sigil(w)
        {
            families.push("command_word".to_string());
        }
        // 融合 / 赋值值位。
        let mut j = 0;
        while j < sn {
            let (is_sigil, group_end) = match sb[j] {
                b'`' => {
                    let close = (j + 1..sn).find(|&k| sb[k] == b'`').map_or(sn, |k| k + 1);
                    (true, close)
                }
                b'$' => match sb.get(j + 1) {
                    Some(b'{') => (
                        true,
                        (j + 2..sn).find(|&k| sb[k] == b'}').map_or(sn, |k| k + 1),
                    ),
                    Some(b'(') => (
                        true,
                        (j + 2..sn).find(|&k| sb[k] == b')').map_or(sn, |k| k + 1),
                    ),
                    _ => (false, j + 1),
                },
                _ => (false, j + 1),
            };
            if is_sigil {
                let before = if j == 0 { None } else { Some(sb[j - 1]) };
                let after = if group_end < sn {
                    Some(sb[group_end])
                } else {
                    None
                };
                let fused = before.is_some_and(is_fusable_byte)
                    || after.is_some_and(|c| is_ident_byte(c) || c == b'-');
                let assign_value = before == Some(b'=');
                if fused {
                    families.push("fused".to_string());
                } else if assign_value {
                    families.push("assign_value".to_string());
                }
            }
            j = group_end.max(j + 1);
        }
        if families.len() >= 8 {
            break;
        }
    }
    if families.is_empty() {
        None
    } else {
        families.sort();
        families.dedup();
        Some(families.join(","))
    }
}

/// 出口面动态展开判定——解释器载荷递归版（BUG-20261225-017）：顶层判定
/// 之外，对 `bash -c`/`python -c`/`node -e` 等载荷文本逐层递归同一出口
/// 面判定（[`extract_interpreter_payloads`] 文档约定的「调用方重复调用
/// 实现递归」；载荷深度有界 4 层防构造嵌套 + visited 去重）。顶层形态
/// `nohup bash -c "$(echo rm) -rf ."` 的展开组落在 -c 载荷内部——顶层
/// 任何位置族判定都打不中，只有载荷文本里的命令词位判定能现形；良性
/// carve-out（`bash -c "echo $(date)"`）同规则继承（载荷内命令词 echo
/// 静态可判 → None）。顶层用原文（`command_segments` 引号感知切段语义
/// 依赖原始引号，归一化剥引号会把引内 `&&` 切开造成误报）；载荷递归用
/// 归一化形态（[`extract_interpreter_payloads`] 合同要求）。
fn dynamic_expansion_exit_hit_deep(target: &str) -> Option<String> {
    if let Some(f) = dynamic_expansion_exit_hit(target) {
        return Some(f);
    }
    // 嵌套引号的 `\"` 转义经 normalize 剥引号后残留 `\`（`\$(echo` 头
    // 字节打不中 sigil 判定）——加验去反斜杠变体。shell 语义 `\x` =
    // 字面 x，去转义只会把「字面量误判成展开」不会反向漏收（出口面多
    // 一次人工确认 = 安全方向）；只清引号转义类（$ ` " '），`\n`/`\t`
    // 与 Windows 路径反斜杠不动。
    let norm = normalize_exec_command(target);
    let unescaped = unescape_shell_backslashes(&norm);
    let mut seen = std::collections::HashSet::new();
    let mut frontier = if unescaped == norm {
        vec![norm]
    } else {
        vec![norm, unescaped]
    };
    for _ in 0..4 {
        let mut next = Vec::new();
        for text in &frontier {
            if !seen.insert(text.clone()) {
                continue;
            }
            if let Some(f) = dynamic_expansion_exit_hit(text) {
                return Some(f);
            }
            for p in extract_interpreter_payloads(text) {
                if let Some(f) = dynamic_expansion_exit_hit(&p) {
                    return Some(f);
                }
                let p_un = unescape_shell_backslashes(&p);
                if p_un != p {
                    if let Some(f) = dynamic_expansion_exit_hit(&p_un) {
                        return Some(f);
                    }
                    next.push(p_un);
                } else {
                    next.push(p);
                }
            }
        }
        if next.is_empty() {
            // BUG-20261226-006：干净耗尽（无更深载荷）→ 正常 None。
            frontier.clear();
            break;
        }
        frontier = next;
    }
    // BUG-20261226-006：递归预算耗尽仍有未扫载荷 = 深层嵌套静态不可判 →
    // fail-closed 人工确认（不静默放行）。
    if !frontier.is_empty() {
        return Some("recursion_budget".to_string());
    }
    None
}

/// 载荷递归专用的引号转义清除（只清 `$`/反引号/双单引号前的 `\`）。
fn unescape_shell_backslashes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.peek() {
                Some(n @ ('$' | '`' | '"' | '\'')) => {
                    out.push(*n);
                    chars.next();
                }
                _ => out.push(c),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Check if a domain matches a pattern.
///
/// # Examples
/// ```
/// use nemesis_security::matcher::match_domain_pattern;
/// assert!(match_domain_pattern("*.github.com", "api.github.com"));
/// assert!(match_domain_pattern("github.com", "github.com"));
/// assert!(!match_domain_pattern("*.github.com", "github.com"));
/// ```
pub fn match_domain_pattern(pattern: &str, domain: &str) -> bool {
    let domain = domain.to_lowercase();
    let pattern = pattern.to_lowercase();

    // No wildcard - exact match
    if !pattern.contains('*') {
        return domain == pattern;
    }

    // Use placeholders to preserve wildcards and dots through escaping
    const WILDCARD_PLACEHOLDER: &str = "\x00WILDCARD\x00";
    const DOT_PLACEHOLDER: &str = "\x00LITERALDOT\x00";

    // Step 1: Replace wildcards with placeholder
    let p = pattern.replace('*', WILDCARD_PLACEHOLDER);
    // Step 2: Replace literal dots with placeholder
    let p = p.replace('.', DOT_PLACEHOLDER);
    // Step 3: Escape remaining special characters
    let p = regex::escape(&p);
    // Step 4: Replace placeholders with actual regex patterns
    // For domains, * should match only a single subdomain level (anything except dot)
    let p = p.replace(WILDCARD_PLACEHOLDER, "[^.]*");
    let p = p.replace(DOT_PLACEHOLDER, "\\.");

    let regex_pattern = format!("^{}$", p);
    match nemesis_utils::regex_cache::compiled(&regex_pattern) {
        Some(re) => re.is_match(&domain),
        None => false,
    }
}

/// 从 URL / URL 形 target 提取 host（scheme://userinfo@host:port/path?query#fragment；
/// IPv6 `[::1]:8080` 括号形态整体保留）。裸域名原样返回（无 scheme/路径
/// 可剥），空串返回 None。
pub fn url_host(target: &str) -> Option<&str> {
    let rest = target.split_once("://").map(|(_, r)| r).unwrap_or(target);
    let rest = rest.split_once('/').map(|(h, _)| h).unwrap_or(rest);
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let rest = match rest.rsplit_once('@') {
        // userinfo 尾随 @（user:pass@host）——rsplit 取最后一段
        Some((_, h)) => h,
        None => rest,
    };
    if rest.is_empty() {
        return None;
    }
    if let Some(end) = rest.rfind(']') {
        // IPv6 括号形态：端口在 `]` 之后，host 含括号整体
        return Some(&rest[..=end]);
    }
    match rest.rsplit_once(':') {
        // host:port——只剥「冒号后纯数字」的端口形态
        Some((h, port))
            if !h.is_empty() && !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) =>
        {
            Some(h)
        }
        _ => Some(rest),
    }
}

/// 网络规则匹配单一入口（auditor 运行时与 `security rules test` 预览同源）。
///
/// BUG-20261116-037：网络族工具的 target 是完整 URL（[`crate::types::extract_target`]
/// web 族取 `url` 实参），而 [`match_domain_pattern`] 是域名词法
/// （`^[^.]*\.host$` 锚定）——URL 路径让锚定恒败，出厂默认
/// `network_rules.request` 的 `*.github.com` 等 allow 规则是死规则，
/// deny 形态 fail-open。本函数先把 URL 归位成 host 再走域名词法，
/// host 提取不出（空 target 等）或 host 臂未命中时整串兜底——
/// `**`-style URL 通配规则（`**evil.com**`）向后兼容。
pub fn match_network_rule(pattern: &str, target: &str) -> bool {
    // 裸 `*` = 惯例 match-all（download/upload 出厂默认 `*` ask 规则的
    // 书写意图）。域名词法 `[^.]*` 只认单标签，对多标签 host 恒败——
    // 本臂特判放在 host 提取前，`*` 对一切非空 target 恒真。
    // （match_domain_pattern 本体不动：其单标签 `*` 语义有文档与用例钉着。）
    if pattern == "*" && !target.is_empty() {
        return true;
    }
    if let Some(host) = url_host(target)
        && match_domain_pattern(pattern, host)
    {
        return true;
    }
    match_domain_pattern(pattern, target)
}

#[cfg(test)]
mod cache_tests;
#[cfg(test)]
mod cov_tests;
#[cfg(test)]
mod dangerous_flag_tests;
#[cfg(test)]
mod dynamic_expansion_tests;
#[cfg(test)]
mod env_prefix_tests;
#[cfg(test)]
mod substitution_tests;
// A5 未引号变量展开探测（只读命令 hardening：已设变量展开注入旗标
// 的自动放行两臂闸）向量集。
#[cfg(test)]
mod tests;
#[cfg(test)]
mod unquoted_var_expansion_tests;
#[cfg(test)]
mod wrapper_forms_tests;

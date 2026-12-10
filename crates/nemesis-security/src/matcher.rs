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

/// 解释器包装拆段（横扫存量加固）。
///
/// 输入必须是 `normalize_exec_command` 的产物（已剥引号/合并空白/小写）。
/// 从 `powershell -c <payload>`、`cmd /c <payload>`、`bash -c <payload>`、
/// `python -c <payload>`、`node -e <payload>` 等包装形态提取内层载荷，
/// 交由调用方做危险规则/结构扫描——外层 allow 规则（`python *`、
/// `powershell *`）不得屏蔽内层 `rm -rf`/`Remove-Item -Recurse` 的视线。
///
/// 一层拆段 + 载荷尾部并入（`cmd /c foo bar` 载荷 = `foo bar`）；链式包装
/// （`bash -c '... && python -c...'`）由调用方对载荷重复调用实现递归。
/// 无旗标的解释器调用（`python script.py`）返回空——脚本文件内容不可知，
/// 由 exec_unknown_policy治理。
pub fn extract_interpreter_payloads(normalized_command: &str) -> Vec<String> {
    fn bin_key(token: &str) -> &str {
        // 取 basename（复检批：`/bin/sh`、`C:\Windows\System32\cmd.exe`
        // 这类带路径形态此前打不中包装表，内层载荷逃过 deny/ask 扫描；
        // 提取只增加扫描面，方向 fail-closed）。再剥 `.exe` 后缀。
        let base = token.rsplit(['/', '\\']).next().unwrap_or(token);
        base.strip_suffix(".exe").unwrap_or(base)
    }
    // (解释器 token, 该解释器认的载荷旗标集)
    const WRAPPERS: &[(&str, &[&str])] = &[
        ("powershell", &["-c", "-command", "-e", "-enc"]),
        ("pwsh", &["-c", "-command", "-e", "-enc"]),
        ("cmd", &["/c", "/k"]),
        ("sh", &["-c"]),
        ("bash", &["-c"]),
        ("zsh", &["-c"]),
        ("ksh", &["-c"]),
        ("fish", &["-c"]),
        ("python", &["-c"]),
        ("python3", &["-c"]),
        ("python2", &["-c"]),
        ("node", &["-e", "--eval"]),
        ("perl", &["-e"]),
        ("ruby", &["-e"]),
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
        // 向后找第一个载荷旗标（跳过该解释器自己的中间选项，如 -Recurse
        // 之类不属于旗标集的 token 不影响——旗标集是精确匹配）。
        if let Some(j) = (i + 1..tokens.len()).find(|&j| flags.contains(&tokens[j])) {
            let payload_start = offsets[j] + tokens[j].len();
            if let Some(payload) = normalized_command.get(payload_start..) {
                let payload = payload.trim();
                if !payload.is_empty() {
                    payloads.push(payload.to_string());
                }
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

/// exec 规则匹配的段准备（闭环-13 收口：auditor 执行管线与
/// `security.rs` CLI 预览的字节级双拷贝闭包上移为单一权威定义——两处语义
/// 曾靠人肉同步，漂移即审批预览与真实判定分叉）。
///
/// 在原文上切顶层复合段（`command_segments`：引号感知，引号内的 `&&`
/// 不切；引号不平衡退 quote-blind 盲切——单段 fallback 是 fail-open，一
/// 个撇号就能整体击穿），逐段归一化 + 剥 env 前缀（与归约端同语义）。
pub fn exec_rule_segments(target: &str) -> Vec<String> {
    crate::command_arity::command_segments(target)
        .iter()
        .map(|seg| {
            crate::command_arity::strip_env_assignments(&normalize_exec_command(seg)).to_string()
        })
        .collect()
}

/// exec 规则桶匹配（闭环-13 与 [`exec_rule_segments`] 一并上移）。
///
/// 两端不对称：**allow = 全部段命中才放**——任一段命中会把
/// `echo hi && cargo publish` 被 `cargo *` allow 规则整体放行（default
/// deny 配置下的镜像洞）；空段显式不命中（`.all()` 空迭代器恒真，空命令
/// 不得自动放行）。deny/ask = 任一段命中，或整串锚定命中——整串兜底是
/// **双形态联合**：剥 env 整串（跨段通配 `*a*b*` 与空命令 `*` 规则的旧
/// 拦截面）+ **未剥整串**（显式 env 形 deny 规则 `deny FOO=1 curl *` 的
/// 字面形态——target 侧剥 env 后，pattern 侧的 env 头只有靠未剥整串才能
/// 命中本尊输入；§九声称的三臂联合，上移单一真相源时曾丢失）。
///
/// - `bucket`：`"allow"` / `"deny"` / `"ask"`（其余按 deny 桶处理）
/// - `pattern`：规则 pattern 原文（桶匹配内部过 [`normalize_exec_command`]
///   ——与 target 同管道字节级同源。曾只做小写：pattern 侧保留引号/多余
///   空白而 target 侧已剥已并，手写 shell 拟形 deny 规则（`rm "-rf" *`）
///   对归一化 target 永不命中 = 静默死规则 fail-open）
/// - `target_normalized`：整串归一化（[`normalize_exec_command`] 产物）
/// - `segs`：[`exec_rule_segments`] 的产物
pub fn exec_rule_bucket_match(
    bucket: &str,
    pattern: &str,
    target_normalized: &str,
    segs: &[String],
) -> bool {
    let pattern_lower = &normalize_exec_command(pattern);
    let hit = |seg: &str| match_command_pattern(pattern_lower, seg);
    match bucket {
        "allow" => !segs.is_empty() && segs.iter().all(|seg| hit(seg)),
        // deny/ask：任一段命中，或整串锚定兜底（剥 env + 未剥双形态）
        _ => {
            segs.iter().any(|seg| hit(seg))
                || hit(crate::command_arity::strip_env_assignments(
                    target_normalized,
                ))
                || hit(target_normalized)
        }
    }
}

/// 敏感 flag 词表 + 放行臂二次校验。
///
/// 动机：pattern 归约（审批记忆 `git push *`、规则表 allow `git push *`）
/// 不区分破坏性 flag——已批准过 `git push origin main` 的用户，此后敲
/// `git push --force origin main` 会被 pattern **静默放行**。消费点在
/// auditor 的两个自动放行臂（规则表 allow 遍 / 审批记忆
/// auto_by_rule）：命中非空 = 不自动放行，降级弹卡 + 审计 `flag_hit=`。
/// 会话 allow-all / 免打扰开关是用户显式无人值守意志，**刻意不拦**
/// （显式意图优先）。
///
/// 输入契约：[`exec_rule_segments`] 的产物（已归一化小写/剥引号/合并
/// 空白/剥 env 头）。引号内文本不判 flag 由「命令头 gated」保证——头
/// 不在词表的段（如 `echo`）整段跳过，`echo "--force"` 归一化剥引号后
/// 也不会命中。子命令按**任意位置精确 token** 认（`git -C repo push`
/// 的全局选项前置形态照常命中；代价是提交消息文本恰含词表组合的极端
/// 误拦——fail-closed 方向，只多弹一次卡）。
///
/// 返回去重后的命中 flag 规范名（审计 reason 用；空 = 无命中 = 放行
/// 不受影响）。词表从紧：只收明确破坏性项，每加一项都要论证误拦率。
pub fn scan_dangerous_flags(segs: &[String]) -> Vec<&'static str> {
    let mut hits: Vec<&'static str> = Vec::new();
    for seg in segs {
        let tokens: Vec<&str> = seg.split(' ').filter(|t| !t.is_empty()).collect();
        let Some(raw_head) = tokens.first() else {
            continue;
        };
        // 命令头按 basename 认（/usr/bin/git、git.exe 同命中——与
        // extract_interpreter_payloads 的 bin_key 同口径）。
        let base = raw_head.rsplit(['/', '\\']).next().unwrap_or(raw_head);
        let head = base.strip_suffix(".exe").unwrap_or(base);
        let rest = &tokens[1.min(tokens.len())..];
        let has = |f: &str| rest.contains(&f);
        let starts = |p: &str| rest.iter().any(|t| t.starts_with(p));
        let has_sub = |s: &str| rest.contains(&s);
        match head {
            "git" => {
                // --force-with-lease 认前缀（`--force-with-lease=main` 带
                // 等号值形态常用）；-f 精确（follow-tags 不误拦）。
                if has_sub("push") && (has("--force") || has("-f") || starts("--force-with-lease"))
                {
                    hits.push("--force");
                } else if has_sub("reset") && has("--hard") {
                    hits.push("--hard");
                } else if has_sub("clean")
                    && rest.iter().any(|t| t.starts_with('-') && t.contains('f'))
                {
                    // clean 词表内含 f 的组合全破坏性（f/-fd/-dfx…）
                    hits.push("-f");
                } else if (has_sub("checkout") || has_sub("restore"))
                    && (has("--force") || has("-f"))
                {
                    hits.push("--force");
                }
            }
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
    hits.sort_unstable();
    hits.dedup();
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
pub fn has_command_substitution(target: &str) -> bool {
    crate::command_arity::command_segments(target)
        .iter()
        .any(|seg| seg.contains("$(") || seg.contains('`'))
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
mod substitution_tests;
#[cfg(test)]
mod tests;

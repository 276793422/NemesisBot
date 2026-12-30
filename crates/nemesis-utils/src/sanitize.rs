//! Path-segment sanitization for untrusted identifiers (SAN-05 统一定义).
//!
//! Turns model/peer-influenced ids (session keys, task ids, device ids,
//! transfer ids) into safe filename/path segments. Before this module every
//! consumer had its own divergent sanitizer (bare `replace(':', "_")`,
//! assorted blacklists), so B-side composite keys containing `/` nested
//! directories under the store root (SAN-01/F-) and hostile `..` passed
//! some blacklists outright (SAN-03).

/// Sanitize an untrusted id into ONE safe path segment.
///
/// Whitelist: ASCII alphanumerics, `-`, `_`, and `.` only when it directly
/// follows an alphanumeric (so `..`, `a..`, `.x` collapse to `_`).
/// Everything else — `/`, `\`, `:`, spaces, control chars — becomes `_`.
/// A result that sanitizes to empty (or a bare dot-form) becomes `_`. A
/// result whose base name (before the first `.`) is a Windows reserved
/// device name (`con`/`nul`/… 22 名单) gets a `_` prefix — bare `nul`
/// still device-resolves on current Windows and silently discards writes.
/// The
/// result is capped at 80 chars so a hostile long id cannot blow path
/// limits — over-limit ids keep a deterministic hash suffix instead of a
/// bare truncation, which would collide (see fn doc). Ids containing
/// non-ASCII/control characters get a hash suffix too (whitelist collapse
/// would make them collide, BUG-20261205-017). Trailing `.` is
/// trimmed (Windows strips trailing dots in filenames), whether it survived
/// the guard or the cap.
///
/// Compatibility: for the chat_log id families actually produced at runtime
/// (`agent:main:session:*`, `chan:chat`, `task_*`, `bg_*`, node ids,
/// hostnames) the mapping equals chat_log's legacy `replace(':', "_")` — only
/// ids containing `/` (or `\`) map differently, which is exactly the fix (they
/// used to nest/escape); legacy nested directories are flattened by the
/// startup migration (`chat_log::migrate_nested_session_logs`).
/// D-4（复核）：该等价性**不**自动覆盖其他 consumer 的旧
/// sanitizer——如 episodic 的 9 字符 blacklist 保留空格/非 ASCII/`@`，白名单
/// 会映射成 `_`。那类 store 迁移前必须带旧名 fallback 读路径（见
/// episodic::session_file 注释），不得默认逐字节等价。
pub fn sanitize_path_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        let ok = c.is_ascii_alphanumeric()
            || c == '-'
            || c == '_'
            || (c == '.' && out.ends_with(|p: char| p.is_ascii_alphanumeric()));
        out.push(if ok { c } else { '_' });
    }
    // Guard against `.`/`..` after sanitization and empty names.
    if out.is_empty() || out == "." || out == ".." {
        out.push('_');
    }
    // Windows 保留设备名中和（BUG-20261111-083）：白名单全字母数字的
    // `con`/`nul` 等此前逐字节直通，而裸 `nul`（无扩展名）在 Win11 26200
    // 实测仍设备解析——`File::create` 报成功但文件永不落盘（快照/账本类
    // 写入静默丢数据）；旧 Windows（10/Server）全 22 名 + 扩展名形态均设
    // 备解析（创建诡误/写入设备）。skills 安装闸
    // （nemesis-skills `validate_skill_identifier`）先有保留名检查但私有
    // 于该 crate；出口单一真相源在此统一中和——前缀 `_` 断开设备名解析，
    // 保留名 ≤4 字符，+1 只可能把原 ≤80 的输入推进既有 hash 分支，输出
    // 契约与「hash 形态只出自 hash 分支」的分离不变量都不破。运行时键族
    // （`chan:*`/`agent:*`/`task_*`/uuid）恒含 `_` 或非保留词，映射不变。
    if is_windows_reserved_device_base(out.trim_end_matches('.')) {
        out.insert(0, '_');
    }
    // Cap length: a hostile very-long id should not blow path limits. BUT
    // pure truncation collides（UAT 实证：cluster 会话键
    // `cluster_rpc:{node_id}/board:{n}`——派发 chat 形态自 34a0650a 起恒为
    // 裸数字单号，`board:NB-` 从未被任何已提交代码产出，当年事故注记把
    // issue key 的 NB- 前缀误写进会话键分解式；节点 id 随主机名变长，
    // 两位数单号即可把全长推过 81 字符）——take(80) 使仅末字符不同的相
    // 邻单号双双截成同名，get_or_create 的磁盘 fallback 由此跨会话读到
    // 别人的历史——职能后缀进 system prompt 后回显串台才暴露。超限键改
    // 保区分度：头 60 字符 + `__` + FNV-1a64 hex16（纯 std、跨版本确定
    // 性），总长 78 ≤ 80；读写两侧同源同函数，形态自洽。≤80 的输入逐字
    // 节不变（存量文件名不受影响）；超限旧文件本就是碰撞脏数据，失联由
    // chat_log 重建 / TTL 自愈兜底。尾 `.` 修剪同趟进行（Windows 剥尾
    // 点；hash 后缀是 hex，永不触点）。
    let char_count = out.chars().count();
    // 尾点修剪先行（Windows 剥尾点），撞形判定看**修剪后**的形态——
    // `<60>__<16hex>.` 修剪后恰是 hash 形态，判定在修剪前会让这条 79 字
    // 符输入经直通+修剪重新抵达 hash 输出域，分离失效。
    let trimmed = out.trim_end_matches('.');
    // （第 6 轮审计）：hash 输出形态与输入域分离——
    // 78 字符且形如 `<60>__<16 hex>` 的**合法输入**逐字节直通时，与超限
    // 输入的 hash 输出无法区分：两个不同 id 产出同一文件段（直通原样 vs
    // 另一个 head60 恰好同前缀的 id 的 hash 后缀撞形），读写两侧同函数
    // 自洽掩盖了跨段串读。hash 形态输出的不变量因此收紧为「只有 hash
    // 分支产出」：撞形输入强制进 hash 分支（输出仍是 head60__hash16，
    // 但输入域里不再有第二条路抵达该形态；FNV-1a64 碰撞界 2^-64 与既有
    // 方案同量级）。
    // 非白名单塌缩区分度（BUG-20261205-017）：含非 ASCII / 控制字符的
    // 输入逐字符塌成 `_` 无区分度（「甲」「乙」同出 `___`）——集群
    // transfer_id（远端节点自报、validate 只查非空）、用户配置 session
    // key、中文主机名节点 id 均可达，跨会话/跨传输串读（legacy chat_log
    // 只 replace ':'，非 ASCII 原样保留本不碰撞——白名单化引入的回归）。
    // 此类输入恒进 hash 分支、对**原始字节**哈希（out 已塌缩无区分度）；
    // 分隔用单 `_`（总长 77 字节）避开 78 撞形判定域——撞形输出再喂会被
    // 强制改道、破坏读侧再消毒幂等（logs.rs 会话记录读面显式依赖）。
    // 纯 ASCII 路径逐字节不变（运行时键族零迁移）；ASCII 白名单外标点
    // 塌缩同形（`a:b` vs `a;b`）是 legacy 既接受语义，诚实边界不扩。
    let needs_disambiguation = raw.chars().any(|c| !c.is_ascii() || c.is_control());
    if !needs_disambiguation {
        if char_count <= 80 && !is_hash_suffix_form(trimmed) {
            return trimmed.to_string();
        }
        let head: String = out.chars().take(60).collect();
        return format!("{head}__{:016x}", fnv1a64(out.as_bytes()));
    }
    let head: String = out.chars().take(60).collect();
    format!("{head}_{:016x}", fnv1a64(raw.as_bytes()))
}

/// Agent 实体 id 消毒（路径层防线，第十一轮横扫 2026-11-27）：只保留
/// ASCII 字母数字 `_` `-`，其余替换 `_`。生产形态 agent_id 是受控生成的
/// uuid simple hex（消毒 = 恒等）；防御对象 = 外部输入解析出的 id 形态
/// （WSAPI session_key 纯字符串解析 `agents:{id}:session:{sid}` 的 id 段、
/// 远端集群元数据等）——含 `..` / 路径分隔符 / 控制字符的 id 经
/// `Path::join` 原样保留组件，可拼出 workspace 外路径（nemesis-path
/// `resolve_agent_home_in_workspace` 注释声明的「禁止用户输入直拼」前提
/// 曾只靠调用方约定，knowledge handler 实证违反——`agents:..\..\evil:
/// session:x` 可把配置写出 workspace，`write_file_atomic` 的
/// `create_dir_all` 让穿越写真实落盘）。confine 而非报错：路径层无法
/// 区分恶意与未来合法 id 字符集扩展，白名单替换把任何形态钉进
/// `<workspace>/agents/` 单段之内（先例：nemesis-sandbox
/// `sanitize_box_suffix` 同字符规则同理由）。消费方：nemesis-path 全部
/// `resolve_agent_*_in_workspace` join 点（home / memory 物理目录）。
pub fn sanitize_agent_id(agent_id: &str) -> String {
    let mut out: String = agent_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    // Windows 保留设备名中和（BUG-20261205-018）：白名单纯字母数字的
    // `nul`/`con` 等此前逐字节直通，join 进 `<ws>/agents/agent/<id>/` 中段
    // 同样设备解析（BUG-20261111-083 同理由；sibling
    // `sanitize_path_segment` 出口已同款中和，本出口漏对称）——前缀 `_`
    // 断开。生产 uuid hex 形态映射不变。
    if is_windows_reserved_device_base(&out) {
        out.insert(0, '_');
    }
    out
}

/// Validate a model identifier at every write entry point that creates a
/// `model_list` entry (CLI `model add`, WSAPI `models.add` — the only two
/// creators; `copy` reuses an existing legal string and `update_field`'s
/// whitelist does not include `model`).
///
/// 两侧入口契约**刻意不同**：CLI 历来要求 `vendor/model` 两段式（严格档）；
/// WSAPI/dashboard 既有契约接受裸名（无前缀，如 `glm-5.3-flash`——
/// `resolve_model_config` BUG-b 先例证明无前缀条目是生产支持
/// 形态，`add_persists_protocol_and_normalizes_alias` 回归钉在案）。共享的
/// 段级检查（[`validate_model_id_segments`]）两档都跑。
///
/// 段级规则（与既有的 untrusted-identifier 家族纪律对齐）：
/// - 每段不得为空、`.` 或 `..`（路径穿越形态；实机实测 CLI
///   `model add --model../../etc/passwd` 曾被 `contains('/')` 弱校验放行
///   落盘、WSAPI 则完全裸奔——出口有 `sanitize_path_segment` 白名单兜底，
///   但入口分层拒绝穿越形态与家族先例一致，如 skills installer 拒 `..`）；
/// - 每段不得含 `\` 或 ASCII 控制字符（`\` 是 Windows 路径分隔符，控制
///   字符进日志/请求体都是噪声）；
/// - 严格档要求含 `/`（嵌套 `/` 合法——业界 `vendor/org/model:variant`
///   形态，只切首段当 vendor）。
///
/// 只校验**新写入**的 identifier；读路径不校验（存量条目零迁移）。显示名
/// （`model_name` 别名）是自由文本语义，另有 `sanitize_csv` /
/// `sanitize_path_segment` 出口兜底，不在此校验（不发明新约束）。
pub fn validate_model_identifier(raw: &str) -> Result<(), String> {
    if raw.is_empty() {
        return Err("model identifier must not be empty".to_string());
    }
    if !raw.contains('/') {
        return Err(format!(
            "Invalid model identifier '{raw}'. Expected format: vendor/model\n\
             Example: openai/gpt-4o, anthropic/claude-sonnet-4"
        ));
    }
    validate_model_id_segments(raw)
}

/// Model-entry name 宽松档：裸名（无 vendor 前缀）合法——WSAPI
/// `models.add` 既有契约（dashboard 直填裸模型名；见
/// [`validate_model_identifier`] doc）。段级穿越/反斜杠/控制字符检查
/// 与严格档同源。
pub fn validate_model_entry_name(raw: &str) -> Result<(), String> {
    if raw.is_empty() {
        return Err("model identifier must not be empty".to_string());
    }
    validate_model_id_segments(raw)
}

/// 段级检查内核：`/` 切段后逐段拒空段、`.`/`..`、`\`、ASCII 控制字符。
fn validate_model_id_segments(raw: &str) -> Result<(), String> {
    for seg in raw.split('/') {
        if seg.is_empty() {
            return Err(format!(
                "Invalid model identifier '{raw}': empty path segment"
            ));
        }
        if seg == "." || seg == ".." {
            return Err(format!(
                "Invalid model identifier '{raw}': '.'/'..' segments are not allowed"
            ));
        }
        if seg.contains('\\') {
            return Err(format!(
                "Invalid model identifier '{raw}': backslash is not allowed"
            ));
        }
        if seg.chars().any(|c| c.is_ascii_control()) {
            return Err(format!(
                "Invalid model identifier '{raw}': control characters are not allowed"
            ));
        }
    }
    Ok(())
}

/// Escape one untrusted field for CSV output (RFC 4180)。
///
/// 含 `"` / `,` / `\n` / `\r` 的字段用引号包裹并把内部引号翻倍；普通字段
/// 逐字节直通（不加无谓引号）。统一定义：nemesis-security 审计链的
/// 同名函数（原地委托至此）与 board 档案 usage.csv 的 task_id/worker_id
/// 列都走这里——worker_id 是用户自设自由文本（cluster init --name /
/// node.update_identity，无字符集校验），裸拼会把逗号/换行拼进结构化
/// CSV 错位移列。比原 audit_log 版多认 `\r` 触发
/// （RFC 4180 同属须引号字符，审计链历史输出域无裸 CR，行为不变）。
pub fn sanitize_csv(s: &str) -> String {
    // 公式前缀守卫：= + - @ \t 开头的字段在 Excel/
    // WPS/LibreOffice 打开 CSV 时会被当公式求值（OWASP CSV Injection /
    // CWE-1236：=HYPERLINK 外呼、=cmd| 形态本地命令注入）。前置 `'`
    // （Excel 文本标记，显示时隐藏）消除求值；非 Excel 消费者（pandas
    // 等）读到的 ' 前缀是已知代价。守卫先行——复合形态（公式前缀且含
    // 逗号/换行）随后照常走 RFC 4180 包裹分支。
    let guarded = if s.starts_with(['=', '+', '-', '@', '\t']) {
        format!("'{s}")
    } else {
        s.to_string()
    };
    let s = guarded.as_str();
    if s.contains('"') || s.contains(',') || s.contains('\n') || s.contains('\r') {
        let escaped = s.replace('"', "\"\"");
        format!("\"{escaped}\"")
    } else {
        s.to_string()
    }
}

/// Escape one untrusted field for TSV output。
///
/// TSV 没有标准引号折叠协议（RFC 4180 只管 CSV），结构破坏字符
/// `\t` / `\n` / `\r` 用字面转义形态替换（`\t`→`\t` 两字符、`\n`→`\n`、
/// `\r`→`\r`）——信息保留、列/行结构不破。Excel/WPS/LibreOffice 打开
/// TSV 同样有公式前缀求值（OWASP CSV Injection / CWE-1236），前置 `'`
/// 守卫与 [`sanitize_csv`] 同口径。无破坏字符且非公式前缀的字段逐字节
/// 直通（不加无谓标记）。单一真相源：board 档案 `process/llm_calls/
/// INDEX.tsv` 的四个字段列都走这里（chat_id 是报文头部原样 value，
/// 外部通道轮次部分外部可控）。
pub fn sanitize_tsv(s: &str) -> String {
    // 公式前缀守卫：= + - @ \t 开头（\t 已在下方转义臂覆盖，守卫判定
    // 用原始首字符）前置 `'`（Excel 文本标记）。
    let guarded = if s.starts_with(['=', '+', '-', '@']) {
        format!("'{s}")
    } else {
        s.to_string()
    };
    if guarded.contains(['\t', '\n', '\r']) {
        guarded
            .replace('\t', "\\t")
            .replace('\r', "\\r")
            .replace('\n', "\\n")
    } else {
        guarded
    }
}

/// hash 后缀输出形态判定：78 字节 = 头 60 + `__` + 16 个小写 hex。
/// 只认 hash 分支会产出的形态（小写 hex、精确 78 字节）——直通域里的
/// 撞形输入由此识别并强制改道 hash 分支。
fn is_hash_suffix_form(out: &str) -> bool {
    out.len() == 78
        && out.as_bytes()[60..62] == *b"__"
        && out.as_bytes()[62..]
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
}

/// LIKE 通配符转义（BUG-163 口径，用户搜索词统一入口，配 SQL
/// `ESCAPE '\'` 子句使用）：`\` → `\\`、`%` → `\%`、`_` → `\_`——不转义时
/// `%`/`_` 按 LIKE 通配符解释（字面搜索错配；`\` 必须先转义防二次解义）。
/// 统一定义：nemesis-board issue/audit 搜索与本 crate usage_store
/// request_logs 过滤（model/session_key）共用；**转义必须与 `ESCAPE '\'`
/// 子句成对**——只转义不加子句会把 `\%` 解释成反斜杠+任意串。
pub fn escape_like(needle: &str) -> String {
    needle
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// Markdown 记录行单行折叠（BUG-20261230-025）：`\n`/`\r` → 空格，管道保持
/// 字面。用于非表格记录行（列表项 / 标题行 / 代码跨度内字段）——这些位置
/// 管道无结构语义、代码跨度内 `\|` 不被还原，只折行不转义；表格单元格
/// 用 [`md_table_cell`]。
pub fn md_single_line(s: &str) -> String {
    s.replace(['\r', '\n'], " ")
}

/// Markdown 表格单元格消毒（BUG-20261209-036）：`|` 破坏列对齐；`\n`/`\r`
/// 把一行拆成多行破表（CommonMark 将 `\r`、`\r\n` 与 `\n` 同视为行结尾，
/// 只处理 `\n` 会留下裸 `\r` 继续破表）。自由文本（标题/评论等 LLM/用户
/// 来源）插进 `| … |` 行前必须过这里。统一定义：nemesis-board dossier
/// README 任务树表与 wrapup 收口报告表共用（此前两处各自实现、dossier 版
/// 漏换行处理 = 同族严谨度漂移；escape_like 同款提升先例）。
pub fn md_table_cell(s: &str) -> String {
    md_single_line(&s.replace('|', "\\|"))
}

/// 闭合标签逃逸（ASCII 大小写折叠）：content 中出现 `</{tag}>`（**大小写
/// 不敏感**；标签名与 `>` 之间允许 ASCII 空白 run，如 `</{tag} >`）→ 在
/// `<` 后插 `\` 变成 `<\/{tag}>`，防外部/仓库可控内容伪造闭合标签提前逃出
/// 标记区（模型解析 HTML 形标记时大小写变体同样构成闭合——untrusted_content
/// 防御的同款结论，此处提升为跨面统一定义；BUG-20261125-007：`>` 前空白
/// 变体同理——HTML 规范中标签名与 `>` 之间的空白合法（token 仍是 end tag），
/// 宽松解析器与真实闭合无差别，只挡精确形态 = 同族严谨度缺口）。
///
/// 逐字节 ASCII 大小写折叠比对——不用 `to_lowercase()`：全 Unicode 小写
/// 映射会改变字节长度（如 İ → i̇ 展开为两字节），破坏与原串的偏移对齐。
/// 匹配起点/终点恒为 ASCII 字节（`<`/`>`/ASCII 空白），切片安全；保留原始
/// 形态（只插转义符，不改写内容本身）。已逃逸形态（`<\/{tag}>`）的 `\`
/// 使头部 `</` 不成立，双层逃逸不会叠加。
///
/// 诚实边界：`</{tag} attr>` 形态（名字与 `>` 之间夹非空白属性文本）不转义
/// ——HTML tokenzier 对带属性的 end tag 是 parse-error 但仍识别，LLM 感知
/// 则有歧义（多了可见文本，不再与真实闭合视觉无差别）；本函数只挡「与真实
/// 闭合视觉无差别」的形态（精确 + 纯空白变体）。`</ {tag}>`（`/` 与名字间
/// 空白）在 HTML 是 bogus comment 非标签，不转义。
///
/// 消费方：nemesis-agent chat_guard（`</untrusted_content>`）与
/// workspace_instructions / 合并 system-reminder 帧（`</system-reminder>`）
/// 同源共用（单一真相源，防严谨度漂移——BUG-20261123-006 口径）。
pub fn escape_closing_tag(content: &str, tag: &str) -> String {
    // 匹配头 = `</{tag}`（大小写不敏感）；命中后扫 ASCII 空白 run，必须
    // 以 `>` 收口才算闭合形态（零宽空白 = 精确形态）。
    let head = format!("</{tag}");
    let head_bytes = head.as_bytes();
    let bytes = content.as_bytes();
    let mut out = String::with_capacity(content.len());
    let mut i = 0;
    let mut copied = 0;
    while i + head_bytes.len() <= bytes.len() {
        if bytes[i..i + head_bytes.len()]
            .iter()
            .zip(head_bytes)
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
        {
            let mut j = i + head_bytes.len();
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'>' {
                out.push_str(&content[copied..i]);
                out.push_str("<\\");
                out.push_str(&content[i + 1..j + 1]);
                i = j + 1;
                copied = i;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&content[copied..]);
    out
}

/// 前缀截断后的标记闭合补齐（2026-12-18 三方巡检自查 S29）。
///
/// 场景：外层包裹文本 `{open}{content}{close}`（如 untrusted_content 标
/// 记）被**按前缀截断**（预览 take(N)、头预算）——开标签留在截断产物
/// 里、闭合标签落在被截掉的部分。截断产物带开标签而无闭合标签，其后
/// 追加的任何文本（定位符、提示、后续对话）在标记语义上都被读成「标记
/// 区内的内容」——隔离边界从截断点起失效（该结果之后整段对话都落进
/// 「外部数据」区，或反过来使标记约定失效）。
///
/// 判定（全部满足才补）：`truncated` 是 `original` 的字节前缀且严格更短；
/// `truncated` 以 `open` 开头；`truncated` 内不含 `close`（尚未闭合）；
/// `original` 在 `truncated` 之后的部分含 `close`（完整形态里闭合标签
/// 确实存在、只是被截掉）→ 返回 `truncated + close`（Owned）。其余原样
/// 返回（Borrowed——成对/无包裹/非前缀形态零分配零字节变化，既有调
/// 用方的非包裹路径输出恒定不变）。
///
/// `original` 被截部分不含 `close` 时不补——那不是「完整包裹被截」而是
/// 开标签本就无配对（内容自身以该标签开头的外部文本），补闭合等于替
/// 外部内容伪造结构。唯一例外：截断点落在闭合标签**内部**（`original`
/// 以 `close` 收尾、被截部分是 `close` 的真后缀）——产物尾部挂着标签
/// 残片（`…\n</`），剥掉残片补完整标签（Owned）。
///
/// 字节前缀判定的切片安全性：`starts_with` 为真 ⇒ `truncated.len()`
/// 是 `original` 的字符边界；`open`/`close` 是调用方字面量，`contains`
/// 纯字节子串（本函数不改写任何字节，无全 Unicode 大小写映射的长度漂
/// 移问题）。
pub fn close_tag_on_prefix_truncation<'a>(
    original: &'a str,
    truncated: &'a str,
    open: &str,
    close: &str,
) -> std::borrow::Cow<'a, str> {
    if truncated.len() >= original.len() || !original.starts_with(truncated) {
        return std::borrow::Cow::Borrowed(truncated);
    }
    if !truncated.starts_with(open) || truncated.contains(close) {
        return std::borrow::Cow::Borrowed(truncated);
    }
    let rest = &original[truncated.len()..];
    if rest.contains(close) {
        let mut out = String::with_capacity(truncated.len() + close.len());
        out.push_str(truncated);
        out.push_str(close);
        return std::borrow::Cow::Owned(out);
    }
    // 截断点落在闭合标签内部：`original` 以 `close` 收尾且 `rest` 是
    // `close` 的真后缀（`rest` 非空由上面的「严格更短」保证），产物尾部
    // 恰挂着 `close` 的前 `close.len() - rest.len()` 字节残片——剥掉补全。
    // 字节减法无下溢：rest 是 close 的真后缀 ⇒ rest.len() < close.len()；
    // 切片是字符边界：close = 残片 + rest，rest 以首字节（lead byte）起。
    if original.ends_with(close) {
        let fragment = close.len() - rest.len();
        let kept = &truncated[..truncated.len() - fragment];
        let mut out = String::with_capacity(kept.len() + close.len());
        out.push_str(kept);
        out.push_str(close);
        return std::borrow::Cow::Owned(out);
    }
    std::borrow::Cow::Borrowed(truncated)
}

/// 剥一层**包裹型** markdown 代码围栏（LLM 回复清理单一真相源，
/// BUG-20261128-022）。
///
/// 语义：trim 后以三反引号（fence）开头 → 丢首行（裸 fence 或 fence +
/// 语言标注）→ 剩余部分末尾恰为 fence 时剥外壳（`strip_suffix` 只动
/// 结尾），否则原样返回首行之后的内容。**中间内容零触碰**——正文自带
/// 的 fenced 代码块（其收尾 fence 是中间行）不受影响。
///
/// 为什么必须是「只动结尾」：skill_gate 旧实现按「首个独立 fence 行」
/// 截断，修正稿正文含 fenced 代码块时内层收尾被当外壳——其后正文静默
/// 丢失且截断稿照常过闸落盘（内容丢失无任何诊断）。三个消费点同源：
/// nemesis-forge `skill_gate`（refine 修正稿剥壳）/ nemesis-web
/// `cluster_persona_gen`（persona JSON 提取）/ nemesis-web `board plan
/// sanitize_ac_draft`（验收标准起草；旧 `trim_start_matches` 形态还会把
/// 语言标签泄漏进正文首行）。
pub fn strip_outer_code_fence(s: &str) -> String {
    let t = s.trim();
    if !t.starts_with("```") {
        return t.to_string();
    }
    let Some(i) = t.find('\n') else {
        // 裸标记（"```json" 无换行）：无内容可剥，原样返回。
        return t.to_string();
    };
    let after = t[i + 1..].trim_end();
    match after.strip_suffix("```") {
        Some(stripped) => stripped.trim().to_string(),
        None => after.to_string(),
    }
}

/// FNV-1a 64-bit（零依赖确定性哈希）。sanitize 超长段区分后缀自用；跨
/// crate 复用（forge userprofile 反思条目确定性身份证等）——新增确定性
/// 短哈希需求优先复用本函数，不要再各 crate 自抄一份。
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Windows 保留设备名（MS 经典 22 名单）：作为路径段时 Win32 目标管理器
/// 把它们解析成 DOS 设备而非文件——裸名（无扩展名）在任何 Windows 上都是
/// 设备语义（`nul` 写入静默丢弃；实测 Win11 26200 唯一存活形态）；带扩展
/// 名/目录形态在旧 Windows（10/Server）同样命中。消费方：[`sanitize_path_segment`]
/// 的出口中和与 nemesis-skills 安装闸的入口拒绝同源复用（单一真相源）。
pub const WINDOWS_RESERVED_DEVICE_NAMES: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// 保留设备名判定：取首个 `.` 前的基名，ASCII 小写不敏感比对
/// [`WINDOWS_RESERVED_DEVICE_NAMES`]（`con.txt` 在经典 Win32 路径语义里
/// 与 `con` 同样命中）。输入应是**已消毒**的段（无空白/分隔符）——入口
/// 校验场景先 trim 再传入。
pub fn is_windows_reserved_device_base(seg: &str) -> bool {
    let base = seg.split('.').next().unwrap_or("");
    WINDOWS_RESERVED_DEVICE_NAMES.contains(&base.to_ascii_lowercase().as_str())
}

/// 掩掉 URL/错误消息里以 query 参数形态出现的凭据值（`key=<redacted>`），
/// 非凭据参数原样保留诊断价值。
///
/// **单一真相源**（BUG-20261123-025）：原版住在 nemesis-channels
/// `base::redact_url_secrets`（BUG-20261109-006 同族横向修复）；本函数把
/// 该算法提升到 utils 供 channels 之外的面（security alert webhook 等）
/// 同源复用——channels 侧现为薄委托。家族纪律：凭据随 URL 进日志即泄露
/// （钉钉 `access_token=` / 飞书 ticket / Slack webhook 路径段形态另见
/// 各通道处理），webhook/外呼错误串进日志前必须过本函数。
///
/// 只匹配以 `?` 或 `&` 起头的参数名；值截至 `&`/空白/引号/`)`/串尾。
pub fn redact_url_secrets(msg: impl std::fmt::Display) -> String {
    // 前缀长的参数名在前（access_token= 先于 token=）；同名前缀残撞由
    // `?`/`&` 边界检查兜住（access_token= 中的 token= 前面是 `_`，不命中）。
    // ticket=（BUG-20261119-182）：钉钉 stream endpoint / 飞书 WS endpoint
    // 都是 `wss://…?ticket=<连接凭据>` 形态——凭据随 URL 进日志即泄露。
    const SECRET_PARAMS: [&str; 7] = [
        "access_token=",
        "webhook_key=",
        "ticket=",
        "key=",
        "token=",
        "sign=",
        "secret=",
    ];
    let mut out = msg.to_string();
    for name in SECRET_PARAMS {
        let mut result = String::with_capacity(out.len());
        let mut rest = out.as_str();
        loop {
            let Some(pos) = rest.find(name) else {
                result.push_str(rest);
                break;
            };
            if pos != 0 && !matches!(rest.as_bytes()[pos - 1], b'?' | b'&') {
                // 参数名边界不成立（子串残撞），原样带过继续找
                result.push_str(&rest[..pos + name.len()]);
                rest = &rest[pos + name.len()..];
                continue;
            }
            result.push_str(&rest[..pos]);
            result.push_str(name);
            rest = &rest[pos + name.len()..];
            let end = rest
                .find(|c: char| c == '&' || c == ')' || c.is_whitespace() || c == '"' || c == '\'')
                .unwrap_or(rest.len());
            result.push_str("<redacted>");
            rest = &rest[end..];
        }
        out = result;
    }
    out
}

/// 日志/模型安全的 URL 渲染：保留 `scheme://host[:port]/path`，userinfo
/// 整段掩为 `***`，query 任意内容收敛为 `?<redacted>`。
///
/// **单一真相源**（BUG-20261202-037）：原版住在 nemesis-mcp
/// `http_transport::sanitize_url_for_log`（MCP 端点常见 Smithery 风格
/// `?key=` 查询串凭据；reqwest 错误 Display 原样嵌完整请求 URL，不脱敏
/// 就会同时泄露进日志与模型上下文）。提升到 utils 的动因：release_fetch
/// 下载管线的三处 reqwest 错误串同族漏网（WSAPI 入参 URL 可带 userinfo
/// `user:pass@`，不在 [`redact_url_secrets`] 的 query 参数射程内）——
/// 按 006→025 家族先例收敛真相源，mcp 侧改薄委托。
pub fn sanitize_url_for_log(url: &str) -> String {
    let (base, had_query) = match url.split_once('?') {
        Some((b, _)) => (b, true),
        None => (url, false),
    };
    let sanitized = match base.split_once("://") {
        Some((scheme, rest)) => {
            // BUG-20261208-073：限定在 RFC 3986 authority 边界内查找 `@`，防路径/fragment 含 `@` 导致 userinfo 明文泄露。
            let auth_end = rest.find(['/', '#']).unwrap_or(rest.len());
            let (authority, suffix) = rest.split_at(auth_end);
            match authority.rsplit_once('@') {
                Some((_, host)) => format!("{}://***@{}{}", scheme, host, suffix),
                None => base.to_string(),
            }
        }
        None => base.to_string(),
    };
    if had_query {
        format!("{}?<redacted>", sanitized)
    } else {
        sanitized
    }
}

#[cfg(test)]
mod tests;

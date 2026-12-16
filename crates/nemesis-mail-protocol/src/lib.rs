//! 邮件协议层（单一真相源）——SMTP 出站消息编码 / RFC 5322 头解析 / TLS
//! 客户端配置 / DKIM 签名。
//!
//! **纯函数零 tokio**（`tls_client_config` 含 rustls 依赖但只装配配置无 IO；
//! `dkim` 含 rsa 依赖但只做签名运算无 IO——私钥 PEM 文本由调用方读入）。
//! 消费方两处，协议逻辑禁止在任一消费方内复制：
//! - `crates/nemesis-channels/src/email.rs`（email 通道，IMAP 轮询 + SMTP 发送）；
//! - `plugins/plugin-mail`（邮件基础设施插件 DLL，path 依赖同源、编译进产物，
//!   产物仍自包含）。
//!
//! 错误约定：本 crate 零 nemesis-* 依赖（插件 path 依赖的重量闸），错误以
//! `String` 返回（`tls_client_config`），消费方自行包装成本族错误类型
//! （email.rs → `NemesisError::Channel`）。
//!
//! 函数清单与 `email.rs` 内的注释/测试基线一一对应——搬移自 email.rs
//! （2026-11-18 邮件基础设施子系统 B1，纯搬移零行为变化，388 测试基线钉死）。

/// 出站 ASCII 安全行长预算（BUG-20261208-053）：RFC 5322 §2.1.1 头行硬限
/// 998 字符 / RFC 5321 §4.5.3.1.4 文本行硬限 1000 字节（含 CRLF）——阈值
/// 900 统一留余量（"Subject: " 头名 9 字符 + 边界余量）。≤900 原样零漂移，
/// 超限走编码/折叠。
const OUTBOUND_LINE_SAFE_MAX: usize = 900;

/// DKIM 签名（RFC 6376）——公网直投发信自证身份；见 [`dkim`] 模块文档。
pub mod dkim;

/// Extracts an email address from a From header.
/// Examples: "John Doe <john@example.com>" -> "john@example.com"
///           "john@example.com" -> "john@example.com"
///           "john@example.com (John Doe)" -> "john@example.com"
pub fn extract_email_address(from: &str) -> &str {
    let from = from.trim();

    // Try angle brackets
    if let Some(start) = from.rfind('<')
        && let Some(end) = from.rfind('>')
        && end > start
    {
        return from[start + 1..end].trim();
    }

    // No angle brackets, check if it looks like an email
    if from.contains('@') {
        // RFC 5322 §3.4 CFWS 注释剥除（BUG-20261129-036）：裸地址形态合法
        // 允许 CFWS 注释（"addr (Name)" / "(Name) addr"，可嵌套；sendmail
        // 弹回/部分 MUA 的实发形态）——注释残留即污染 chat_id（allow-list
        // 误拦）与 RCPT TO envelope（值含空格+括号 → 501 → 回信投递失败），
        // 同族后果见 BUG-20261112-111②。只剥头/尾注释组；中间注释
        // （"addr (a) x"）需完整 CFWS 解析器且实务不存在，保持原样。
        let mut s = from;
        while let Some(stripped) = strip_edge_comment(s) {
            s = stripped;
        }
        s
    } else {
        ""
    }
}

/// 剥除头/尾一层 CFWS 注释组（嵌套按深度配对），无头/尾注释或括号不配对
/// 返回 None。切点均为 ASCII 括号字节 → 字节边界安全。
fn strip_edge_comment(s: &str) -> Option<&str> {
    let b = s.as_bytes();
    if b.first() == Some(&b'(') {
        // 前沿注释：正向深度配对找闭合
        let mut depth = 0usize;
        for (i, &c) in b.iter().enumerate() {
            match c {
                b'(' => depth += 1,
                b')' => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return Some(s[i + 1..].trim_start());
                    }
                }
                _ => {}
            }
        }
        None
    } else if b.last() == Some(&b')') {
        // 尾沿注释：反向深度配对找最外层开括号
        let mut depth = 0usize;
        for i in (0..b.len()).rev() {
            match b[i] {
                b')' => depth += 1,
                b'(' => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return Some(s[..i].trim_end());
                    }
                }
                _ => {}
            }
        }
        None
    } else {
        None
    }
}

/// Generates a RFC 5322 Message-ID（`<millis.nanos@from域>`）。
///
/// 生成单一真相源：`build_smtp_message` 写头与调用方回执（plugin-mail
/// client）都必须经此函数——两处 id 一致靠「先构造后从消息里提取」达成
/// （[`extract_message_id`]），不是两次调用（两次调用值不同 = 回执造假）。
pub fn generate_message_id(from: &str) -> String {
    // 域名净化（BUG-20261120-039）：先剥显示名形态（"Name <a@b.com>" 直接
    // rsplit_once('@') 会取到 "com>" 畸形域），再剥 CR/LF（纵深防御对齐
    // `build_smtp_message` 的 header_safe 同族——Message-ID 是第四条 from
    // 衍生头输出，此前仅 From/To/Subject 三处加固，本行漏网即头断行注入
    // 面）。裸地址两步恒等（extract_email_address 原样返回；无 CR/LF 时
    // 剥除零变化）——既有裸地址测试零漂移。
    let addr = extract_email_address(from);
    let domain = addr
        .rsplit_once('@')
        .map(|(_, d)| d)
        .unwrap_or("mailbot.local");
    let domain: String = domain.chars().filter(|&c| c != '\r' && c != '\n').collect();
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    format!("<{millis}.{nanos}@{domain}>")
}

/// Extracts the Message-ID header value from a built SMTP message
///（`build_smtp_message` 产物形态已知——头区单行直查）。缺头 = 空串。
pub fn extract_message_id(message: &str) -> String {
    for line in message.split("\r\n") {
        if let Some(v) = line.strip_prefix("Message-ID: ") {
            return v.trim().to_string();
        }
    }
    String::new()
}

/// Builds a full email message for SMTP.
pub fn build_smtp_message(from: &str, to: &str, subject: &str, body: &str) -> String {
    let date = chrono::Utc::now().to_rfc2822();
    // 加固臂：RFC 5322 头部值是单行的——from/to/subject
    // 一旦混入 CR/LF 即构成头部注入（当前数据流经 IMAP 行解析不可达，
    // 但本函数是 pub 编码单一入口，纵深防御在编码点收敛；body 区由
    // SMTP dot-stuffing 负责，不受此影响）。CR/LF 直接剥除。
    let header_safe = |v: &str| {
        v.chars()
            .filter(|&c| c != '\r' && c != '\n')
            .collect::<String>()
    };
    // 非 ASCII Subject → RFC 2047 B-encoding（BUG-20261118-130：裸 8-bit
    // 头违反 RFC 5322 头 ASCII 域——未协商 SMTPUTF8 的会话严格 MTA 可
    // 拒收，收件端 MUA 按本地编码猜测乱码）。header_safe 先于编码：
    // 编码输入恒为拍平后的单行（注入面语义保持）。
    let subject = encode_rfc2047_subject(&header_safe(subject));
    // 非 ASCII 正文 → 显式 CTE: base64（RFC 2045 缺省 CTE=7bit 与实际
    // 8-bit UTF-8 不符面：严格 MTA 拒信或 8→7bit 转换损坏）；纯 ASCII
    // 正文零漂移（无 CTE 头，行为不变）。
    let (cte_line, body_out) = encode_body_mime(body);
    // Message-ID（RFC 5322 §3.6.4 SHOULD；QQ/163 等公共邮箱反垃圾评分项，
    // 缺头扣分甚至拒收）：内部生成写入头——零签名破坏（4 参签名不变，
    // email 通道白赚）；回执 id 一致性靠调用方从构造产物提取
    // （[`extract_message_id`]），不二次调用（两次调用值不同 = 回执造假）。
    let message_id = generate_message_id(from);
    format!(
        "From: {}\r\n\
         To: {}\r\n\
         Subject: {subject}\r\n\
         Date: {date}\r\n\
         Message-ID: {message_id}\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: text/plain; charset=UTF-8\r\n\
         {cte_line}\
         \r\n\
         {body_out}",
        header_safe(from),
        header_safe(to),
    )
}

/// Parses email headers from IMAP FETCH response lines.
/// Returns (from, subject, message_id, cte)。subject 过
/// [`decode_rfc2047`]（BUG-20261127-043 收件对称臂——出站
/// [`encode_rfc2047_subject`] 的 encoded-word 序列解回原文）；cte =
/// Content-Transfer-Encoding 头值（体解码由 [`parse_email_body`] 消费，
/// 头缺该字段 = 空串）。
///
/// 头槽写入 = **末写胜出**（BUG-20261204-015）：骨架直行与 literal 内容
/// 统一按到达序入流，同槽多行时最后一行生效。旧「literal 首写保留」
/// 语义下，ENVELOPE 字段 literal 内容（RFC 3501 nstring，8-bit 值强制
/// literal 形态）可携头字段形态文本混入流——message-id 是 ENVELOPE 末
/// 字段，其 literal 内容行后随 `)` 起头续行（非 WSP 起头）逃逸
/// [`unfold_header_lines`] 的合并吞噬，独立成行**先于**
/// BODY[HEADER.FIELDS] 真头到达，首写保留 = 攻击文本劫持 From 槽 →
/// 发送者身份伪造（chat_id/allow-list/回信地址全中，攻击者只控制自己
/// 邮件的 Message-ID 头值）。真头 literal 在响应序中后到，末写胜出把它
/// 压回。良性单 literal 输入每槽单行，行为与旧语义完全一致。
pub fn parse_email_headers(responses: &[String]) -> (String, String, String, String) {
    let mut from = String::new();
    let mut subject = String::new();
    let mut message_id = String::new();
    let mut cte = String::new();
    let mut header_data = String::new();

    // RFC 5322 §2.2.3 unfolding（BUG-20261129-037）：头值续行（WSP 起头）
    // 合并回上一行——不做 unfolding 时折叠 From 的值截断为首行显示名（无
    // '@' → extract_email_address 空 → 消费方发布闸丢弃且 STORE \Seen 已
    // 先行 = 静默永久丢信），折叠 Subject 截断。首行头字段名恒顶格起头
    //（首字段无「上一行」可续），literal 标记行/信封 ")" 不以 WSP 起头，
    // 合并语义对响应骨架无副作用。该合并同时是 ENVELOPE 字段 literal
    // 污染的意外吞噬网（污染内容行与后续 WSP 起头续行合并成声明行整行
    // 丢弃）——但只覆盖中间字段；末字段（message-id）后随 `)` 起头续行
    // 逃逸，仍需末写胜出兜底（BUG-20261204-015）。
    let unfolded = unfold_header_lines(responses);

    for line in &unfolded {
        // 骨架行锚定：行尾 `{N}`（N 全数字）= IMAP literal 声明（协议唯一
        // 合法形态，[`trailing_literal_size`] 单一真相源）。此前宽松
        // `contains('{')&&contains('}')` 会把头值含花括号对的行（RFC 5321
        // local-part 合法含 `{}`、Subject 常见 `{id}` 形态）误判为骨架行：
        // 该行被跳过丢弃 + in_literal 永久置位——From 行丢失即 chat_id 提取
        // 失败 → 消费方发布闸丢弃且 STORE \Seen 已先行 = 静默永久丢信
        //（unfold 注释自述同族后果）；Subject/Message-ID 丢失 = 标题空 /
        // 去重键失效每轮重处理。收紧后非行尾数字的花括号行正常进头解析。
        // BUG-20261204-019：RFC 5322 头字段形态行豁免锚定——literal 声明
        // 行在协议位置恒为响应骨架（`* N FETCH …` / tagged 行），不以头
        // 字段形态起头；而邮件真头值可合法以行尾 `{纯数字}` 结尾（模板/
        // 编号类主题 `Subject: 月报{2026}`），无豁免时该行仍被跳过 =
        // Subject 静默空（018 收紧的残余面，「宁可误保不误吞」哲学）。
        // 头形态攻击面不受影响：literal 污染行伪装 `From: attacker` 豁免
        // 后照常进流，末写胜出（BUG-20261204-015）仍由后到真头压回。
        if !is_header_field_shape(line) && trailing_literal_size(line).is_some() {
            continue;
        }

        // 骨架直行与 literal 内容统一入流（末写胜出，见函数 doc）。
        header_data.push_str(line);
        header_data.push_str("\r\n");
    }

    for hdr_line in header_data.split("\r\n") {
        apply_header_field(hdr_line, &mut from, &mut subject, &mut message_id, &mut cte);
    }

    let subject = decode_rfc2047(&subject);
    (from, subject, message_id, cte)
}

/// RFC 5322 §2.2.3 unfolding：CRLF 后紧跟的 WSP 起头行并入上一行（WSP
/// 归一为单空格——与 [`decode_rfc2047`] 相邻 encoded-word 折行空白丢弃
/// 语义衔接，解码端自行二次消费）。首条输入行 / 非 WSP 起头行原样入列。
fn unfold_header_lines(responses: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(responses.len());
    for line in responses {
        if (line.starts_with(' ') || line.starts_with('\t'))
            && let Some(prev) = out.last_mut()
        {
            prev.push(' ');
            prev.push_str(line.trim());
            continue;
        }
        out.push(line.clone());
    }
    out
}

/// 行尾 literal 尺寸标记解析：IMAP literal 形态恒为行尾 `{N}`（N 全数字，
/// RFC 3501 literal 语法），N 声明紧随 CRLF 之后的字节数。仅接受 ≤10 位
/// 纯数字（usize 解析安全）；其余形态（`{}` 空体、超长数字、行中 `{`、
/// 非行尾）= None 非 literal。
///
/// 单一真相源：消费方 email.rs 的 `send_command` / `read_lines_with_literals`
/// （literal 字节精确消费，BUG-20261113-126——毒丸行 `{tag} OK ...` 误判
/// 完成行 = 响应提前截断 + literal 残字连锁失步）与本 crate
/// [`parse_email_headers`] 的骨架行锚定同源消费——协议逻辑禁止在消费方
/// 内复制（crate 级 doc 约定）。
pub fn trailing_literal_size(line: &str) -> Option<usize> {
    if !line.ends_with('}') {
        return None;
    }
    let open = line.rfind('{')?;
    let digits = &line[open + 1..line.len() - 1];
    if digits.is_empty() || digits.len() > 10 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// RFC 5322 头字段形态识别（BUG-20261204-019 豁免判据）：首个 `:` 前为
/// 非空 field-name（1*ftext——可见 ASCII 除冒号，RFC 5322 §2.2；空格/
/// 控制字符起头的不是头字段）。literal 声明行在协议位置恒为响应骨架
///（`* N FETCH …` / tagged 行），不以头字段形态起头——parse 侧骨架行
/// 锚定据此豁免头形态行。只看首冒号前段：值区可含任意文本（含冒号）。
fn is_header_field_shape(line: &str) -> bool {
    match line.split_once(':') {
        Some((name, _)) => {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| (0x21..=0x7e).contains(&b) && b != b':')
        }
        None => false,
    }
}

/// Parses email body from IMAP FETCH BODY[TEXT] response lines.
///
/// `cte` = 邮件头 Content-Transfer-Encoding 值（[`parse_email_headers`]
/// 返回的第 4 元素）。`base64`（大小写不敏感）→ 载荷剥空白后解码为
/// UTF-8（收件对称臂，BUG-20261127-043——出站 [`encode_body_mime`] 的
/// 逆：76 字符 CRLF 折行与 IMAP 行切分都在剥空白时归一）；解码失败 →
/// 注记前缀 + 原文（诚实降级，损坏邮件不静默吞也不静默出乱码）。其他
/// CTE（7bit/8bit/quoted-printable/缺头空串）→ 原样返回（既有 ASCII
/// 路径零漂移；quoted-printable 不解 = 诚实保留原始形态，不做半吊子
/// 解码）。
pub fn parse_email_body(responses: &[String], cte: &str) -> String {
    if responses.is_empty() {
        return String::new();
    }

    let mut body_parts = Vec::new();
    for line in responses {
        if is_fetch_skeleton_line(line) {
            continue;
        }
        body_parts.push(line.clone());
    }

    // 信封终结符只剥末行（BUG-20261120-040）：literal 按声明字节精确消费
    // 后切行追加（email.rs `read_literal_lines`），正文含 ")" 独立行与
    // FETCH 响应信封 ")" 同形——anywhere 剥除会把正文行静默吞掉。终结符
    // 在响应形态中恒为末行（single UID FETCH 单 untagged 响应，literal 后
    // 独立成行），位置收紧后正文 ")" 保留、信封 ")" 照剥。
    if body_parts
        .last()
        .map(|l| l.as_str() == ")")
        .unwrap_or(false)
    {
        body_parts.pop();
    }

    let raw = body_parts.join("\n").trim().to_string();
    decode_body_cte(&raw, cte)
}

/// 按 Content-Transfer-Encoding 头值解码正文载荷（读侧出口对称臂——出站
/// [`encode_body_mime`] 的逆）。
///
/// `base64`（大小写不敏感，机制 token 取首个空白分隔词——CTE 值可携
/// CFWS，RFC 2045 机制 token 后注释合法）→ 载荷剥空白后解码为 UTF-8；
/// 解码失败 → 注记前缀 + 原文（诚实降级，损坏邮件不静默吞也不静默出
/// 乱码）。其他 CTE（7bit/8bit/quoted-printable/缺头空串）→ 原样返回
/// （quoted-printable 不解 = 诚实保留原始形态，不做半吊子解码）。
///
/// 纯函数单一真相源：[`parse_email_body`]（IMAP 路径）与 plugin-mail
/// store 读出口（maildir 路径）共用。
pub fn decode_body_cte(body: &str, cte: &str) -> String {
    let cte_token = cte.split_whitespace().next().unwrap_or("");
    if cte_token.eq_ignore_ascii_case("base64") {
        let compact: String = body.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        return match base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &compact) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(e) => format!("[邮件正文 base64 解码失败: {e}]\n{body}"),
        };
    }
    body.to_string()
}

/// RFC 3501 untagged FETCH 响应骨架行识别：`* <纯数字 seq> FETCH`（SP 单
/// 分隔，msg-SeqNo 纯数字，RFC 3501 §7.4.2 语法）。此前词面
/// `starts_with("* ") && contains("FETCH")` 过宽（BUG-20261202-018）——
/// 正文行（literal 内容区，7bit/8bit/QP 原样形态）以 `* ` 开头且含 FETCH
/// 子串（星号 bullet 列表 / 技术文档正文）被当骨架行静默吞掉，正文缺行
/// 无痕迹（BUG-20261129-037 注释自述同族后果）。收紧到语法锚定后，正文
/// 行仅在与协议行字节级同形（`* <纯数字> FETCH`）时才不可区分——行级
/// 形态判别的固有边界，实务为零；宁可误保不误吞（双空格等非语法形态
/// 骨架进正文是可见垃圾行，静默丢正文是无痕损失）。
fn is_fetch_skeleton_line(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("* ") else {
        return false;
    };
    let mut parts = rest.splitn(2, ' ');
    let seq = parts.next().unwrap_or("");
    if seq.is_empty() || !seq.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    match parts.next() {
        Some(after_seq) => after_seq == "FETCH" || after_seq.starts_with("FETCH "),
        None => false,
    }
}

/// SMTP envelope 命令值安全化（R737 协议注入面）：CR/LF 直接剥除——
/// envelope 值混入 CR/LF 即构成命令注入（DATA 前引入额外命令行）；
/// 对齐 `build_smtp_message` 的 header_safe 既有形态。
pub fn smtp_envelope_safe(v: &str) -> String {
    v.chars().filter(|&c| c != '\r' && c != '\n').collect()
}

/// RFC 2047 B-encoding（BUG-20261118-130，出站非 ASCII Subject）：RFC 5322
/// 头部值是 ASCII 域——裸 8-bit 头在未协商 SMTPUTF8 的会话可被严格 MTA
/// 拒收（554），收件端 MUA 按本地编码猜测乱码，反垃圾栈罚分。非 ASCII →
/// `=?UTF-8?B?...?=` encoded-word 序列：载荷按 48 base64 字符（=36 字节）
/// 预算切块，**切块点必须落在 UTF-8 字符边界**（BUG-20261127-043 同源臂：
/// RFC 2047 encoded-word 含完整字符——逐词独立 base64 解码的形态下，跨词
/// 劈开多字节字符 = 两词各持半截字节，任何 MUA 都渲染 replacement char；
/// 边界回退使该块变短、下一块从头计，payload 恒 4 对齐独立可解），整个
/// encoded-word ≤ 60 ≤ RFC 2047 的 75 字符 SHOULD；相邻块以 CRLF+WSP 折行
/// 衔接（RFC 5322 折行形态，行长有界不破 998 硬限）。ASCII 且长度
/// ≤[`OUTBOUND_LINE_SAFE_MAX`] 原样返回（字节不变，既有测试与 prompt 面
/// 零漂移）；**ASCII 超长也走 encoded-word 切块**（BUG-20261208-053：
/// 头行总长将破 RFC 5322 §2.1.1 998 硬限——外部来信主题经回信复用可
/// 任意长，编码点收敛；ASCII 内容以 UTF-8 charset B-encode 完全合法，
/// 解码端 from_utf8_lossy 原样还原）。
pub fn encode_rfc2047_subject(v: &str) -> String {
    if v.is_ascii() && v.len() <= OUTBOUND_LINE_SAFE_MAX {
        return v.to_string();
    }
    const MAX_BYTES: usize = 48 / 4 * 3; // 48 base64 字符 = 36 字节
    let bytes = v.as_bytes();
    let mut parts: Vec<String> = Vec::new();
    let mut start = 0usize;
    while start < bytes.len() {
        let mut end = (start + MAX_BYTES).min(bytes.len());
        if end < bytes.len() {
            // 回退到最近字符边界（UTF-8 单字符 ≤4 字节，回退量 <4，
            // 恒不退到 start——无空块无死循环）。
            while !v.is_char_boundary(end) {
                end -= 1;
            }
        }
        let b64 = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            &bytes[start..end],
        );
        parts.push(format!("=?UTF-8?B?{b64}?="));
        start = end;
    }
    parts.join("\r\n ")
}

/// RFC 2047 解码（收件对称臂，BUG-20261127-043）：[`encode_rfc2047_subject`]
/// 的逆——encoded-word 序列解回原文。契约范围（诚实边界）：
/// - 只解 B-encoding + UTF-8 charset（本 crate 编码器的自产形态；charset/
///   编码名大小写不敏感）。其他形态（Q-encoding、GBK 等 charset）**原样
///   保留**——不猜码表（引入猜测表 = 静默错译，比诚实保留原始 encoded-word
///   更糟）；
/// - RFC 2047 §2：相邻 encoded-word 之间**仅空白**（含 CRLF+WSP 折行——
///   正是编码器 48 字符切块的衔接形态）时丢弃该空白；encoded-word 与普通
///   文本之间的空白保留；
/// - 单个 encoded-word 载荷 base64 解码失败（损坏）→ 该词原样保留；
/// - 无 encoded-word 的纯文本原样返回（ASCII 路径零漂移）。
pub fn decode_rfc2047(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut rest = v;
    // 上一输出 token 是否为已解码 encoded-word（相邻空白丢弃的判定依据）。
    let mut prev_was_word = false;
    loop {
        let Some(at) = rest.find("=?") else {
            out.push_str(rest);
            break;
        };
        let text = &rest[..at];
        if !(prev_was_word && text.chars().all(char::is_whitespace)) {
            out.push_str(text);
        }
        let after_marker = &rest[at + 2..];
        // 闭合 `?=`：base64 字母表无 `?`，载荷区首个 `?=` 恒为终止符
        // （`=` padding 后紧跟终止 `?`，find 不会提前截断）。
        let Some(end) = after_marker.find("?=") else {
            out.push_str("=?");
            prev_was_word = false;
            rest = after_marker;
            continue;
        };
        let body = &after_marker[..end];
        let seg: Vec<&str> = body.split('?').collect();
        let decoded = if seg.len() == 3
            && seg[0].eq_ignore_ascii_case("utf-8")
            && seg[1].eq_ignore_ascii_case("b")
        {
            base64::Engine::decode(&base64::engine::general_purpose::STANDARD, seg[2])
                .ok()
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        } else {
            None
        };
        match decoded {
            Some(word) => {
                out.push_str(&word);
                prev_was_word = true;
            }
            None => {
                // 非 UTF-8/B 形态或载荷损坏 → 整词原样保留（诚实降级）。
                // 含 `=?` 前缀整段还原：after_marker 已跳过前缀 2 字节，
                // 从 rest 的 `at` 起取 at+end+4 才是完整 encoded-word。
                out.push_str(&rest[at..at + end + 4]);
                prev_was_word = false;
            }
        }
        rest = &after_marker[end + 2..];
    }
    out
}

/// 正文 MIME CTE 面（BUG-20261118-130）：RFC 2045 §6.1 缺省 CTE=7bit——
/// 裸 8-bit UTF-8 正文未声明即发，严格 MTA 拒信或 qmail 类 8→7bit 转换
/// 损坏。非 ASCII 正文 → 显式 `Content-Transfer-Encoding: base64` 头 +
/// base64 载荷（76 字符折行 = RFC 2045 base64 行长硬限；base64 字母表无
/// '.'，与 dot-stuffing 正交）。纯 ASCII 正文原样（无 CTE 头，行为不变），
/// 唯超长行折叠（BUG-20261208-053：RFC 5321 §4.5.3.1.4 文本行硬限 1000
/// 字节——超长单行严格服务器拒收/断连；≤[`OUTBOUND_LINE_SAFE_MAX`] 零
/// 字节漂移）。返回 (CTE 头行含自身 CRLF——空串=不加头, 编码后正文)。
pub fn encode_body_mime(body: &str) -> (String, String) {
    if body.is_ascii() {
        return (String::new(), fold_long_ascii_lines(body));
    }
    let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, body.as_bytes());
    let mut wrapped = String::with_capacity(b64.len() + b64.len() / 76 * 2 + 2);
    let mut i = 0usize;
    while i < b64.len() {
        let end = (i + 76).min(b64.len());
        if i > 0 {
            wrapped.push_str("\r\n");
        }
        wrapped.push_str(&b64[i..end]);
        i = end;
    }
    ("Content-Transfer-Encoding: base64\r\n".to_string(), wrapped)
}

/// ASCII 正文超长行折叠（BUG-20261208-053）：在 ≤预算的最后空白处折
/// （词完整优先），无空白每预算硬折；全行 ≤预算时原样返回（零漂移）。
/// 行尾 CR 保留进各段（归一由 [`prepare_smtp_payload`] 统一承担，不在此
/// 重复——单一真相源）。
fn fold_long_ascii_lines(body: &str) -> String {
    if !body.split('\n').any(|l| l.len() > OUTBOUND_LINE_SAFE_MAX) {
        return body.to_string();
    }
    let mut out: Vec<&str> = Vec::new();
    for line in body.split('\n') {
        let mut rest = line;
        while rest.len() > OUTBOUND_LINE_SAFE_MAX {
            let seg = &rest[..OUTBOUND_LINE_SAFE_MAX];
            let fold_at = seg.rfind(' ').map_or(OUTBOUND_LINE_SAFE_MAX, |p| p + 1);
            out.push(rest[..fold_at].trim_end());
            rest = &rest[fold_at..];
        }
        out.push(rest);
    }
    out.join("\n")
}

/// 传输归一（prepare_smtp_payload 第一段单一真相源拆分，BUG-20261217-007）：
/// 裸 LF/CR 归一为 CRLF。签名面（[`crate::dkim::dkim_sign`]）与载荷面
/// （[`prepare_smtp_payload`]）必须消费同一形态——签名早于载荷装配，归一
/// 拆成独立 pub 函数供签名入口先行消费，否则 bh= 盖归一前形态、真实收方
/// 按传输形态复核恒 permfail。对已归一输入幂等（零变化）。
pub fn normalize_message_for_wire(message: &str) -> String {
    message
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', "\r\n")
}

/// DATA 载荷装配（BUG-20261112-111③）：先裸 LF/CR 归一为 CRLF，再点填充。
/// RFC 5321 会话行终止恒为 CRLF，点填充只覆盖 CRLF-dot——正文中的裸 LF
/// 行首点不被填充，宽容解析裸 LF 的中继（SMTP smuggling 类）可把它当数据
/// 终止、后续字节当新命令（冒认证身份发信）。归一后点填充覆盖全部行首
/// ——包括**首行**（BUG-20261123-034）：`\r\n.` 替换只命中带前导 CRLF 的
/// 行，载荷首行恰为单独 "." 时会被服务端当作 DATA 终止符、余下载荷字节
/// 当新会话命令（最强 smuggling 形态），故首字节为点时补一个前导点。
pub fn prepare_smtp_payload(message: &str) -> String {
    let normalized = normalize_message_for_wire(message);
    let stuffed = normalized.replace("\r\n.", "\r\n..");
    if stuffed.starts_with('.') {
        format!(".{stuffed}")
    } else {
        stuffed
    }
}

/// rustls ClientConfig 装配（ring provider；显式 CA 信任根，mqtt 同模板
/// ——CA PEM 解析失败/空文件响亮拒绝，不静默降级为无信任根）。
/// 错误以 `String` 返回（crate 级 doc 错误约定：消费方包装本族错误）。
pub fn tls_client_config(ca_pem: &[u8]) -> Result<rustls::ClientConfig, String> {
    use rustls::RootCertStore;
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::PemObject;

    let mut roots = RootCertStore::empty();
    let ca_certs: Vec<CertificateDer> = CertificateDer::pem_slice_iter(ca_pem)
        .collect::<std::result::Result<_, _>>()
        .map_err(|e| format!("email CA 证书 PEM 解析失败: {e}"))?;
    if ca_certs.is_empty() {
        return Err("email CA 证书文件不含有效 PEM 证书".to_string());
    }
    for cert in ca_certs {
        roots
            .add(cert)
            .map_err(|e| format!("email CA 证书加入信任库失败: {e}"))?;
    }

    let provider = rustls::crypto::ring::default_provider();
    Ok(rustls::ClientConfig::builder_with_provider(provider.into())
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("email TLS 协议版本装配失败: {e}"))?
        .with_root_certificates(roots)
        .with_no_client_auth())
}

/// rustls ServerConfig 装配（服务端证书链 + 私钥 PEM；SMTP STARTTLS / POP3S
/// 服务端同源消费——与 [`tls_client_config`] 对称）。证书/私钥解析失败或
/// 不匹配响亮拒绝（fail-closed——调用方拒绝启动对应服务面）。
/// 错误以 `String` 返回（crate 级 doc 错误约定：消费方包装本族错误）。
pub fn tls_server_config(cert_pem: &[u8], key_pem: &[u8]) -> Result<rustls::ServerConfig, String> {
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::PrivateKeyDer;
    use rustls::pki_types::pem::PemObject;

    let certs: Vec<CertificateDer> = CertificateDer::pem_slice_iter(cert_pem)
        .collect::<std::result::Result<_, _>>()
        .map_err(|e| format!("服务端证书 PEM 解析失败: {e}"))?;
    if certs.is_empty() {
        return Err("服务端证书文件不含有效 PEM 证书".to_string());
    }
    let key = PrivateKeyDer::pem_slice_iter(key_pem)
        .next()
        .ok_or("服务端私钥文件不含有效 PEM 私钥")?
        .map_err(|e| format!("服务端私钥 PEM 解析失败: {e}"))?;
    let provider = rustls::crypto::ring::default_provider();
    rustls::ServerConfig::builder_with_provider(provider.into())
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("email TLS 协议版本装配失败: {e}"))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("服务端证书/私钥不匹配: {e}"))
}

/// 按「首个冒号」切出 RFC 5322 头字段 (小写字段名, 值)（BUG-20261112-111②）：
/// 字段名大小写不敏感（RFC 5322 §2.2），判定与截取必须同源——此前判定用
/// 小写 starts_with、截取用精确大小写 `trim_start_matches("Message-ID:")`，
/// 「Message-Id:」（实务同义拼写）命中判定后截取失败 → 值整行污染（字段
/// 名混入去重键）；小写「from:」无尖括号形态则 chat_id 被污染 →
/// allow-list 误拦 / 回信投递地址错误。
///
/// pub 面：plugin-mail MailStore 的头提取同源消费（store.rs `extract_header`）。
pub fn split_header_field(line: &str) -> Option<(String, String)> {
    let (name, value) = line.split_once(':')?;
    Some((name.trim().to_lowercase(), value.trim().to_string()))
}

/// 解析一行头字段并写入目标槽（字段名/值同源切分，message-id 额外
/// 剥尖括号与空白；同槽多行末写胜出，BUG-20261204-015——调用方
/// [`parse_email_headers`] 按到达序逐行调用，最后一行生效）。
fn apply_header_field(
    line: &str,
    from: &mut String,
    subject: &mut String,
    message_id: &mut String,
    cte: &mut String,
) {
    let Some((name, value)) = split_header_field(line) else {
        return;
    };
    match name.as_str() {
        "from" => *from = value,
        "subject" => *subject = value,
        "message-id" => {
            *message_id = value
                .trim_matches(|c| c == '<' || c == '>' || c == ' ')
                .to_string();
        }
        "content-transfer-encoding" => *cte = value,
        _ => {}
    }
}

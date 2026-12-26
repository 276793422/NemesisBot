//! DKIM 签名（RFC 6376）——公网直投发信的自证身份面。
//!
//! 直投（不经第三方 relay）发信时，接收方大厂（QQ/Gmail 等）靠 DNS 发布的
//! DKIM 公钥验证信件确实由本域授权发出。本模块生成 `DKIM-Signature` 头并
//! 把签名后的完整消息返回（头插在最前，头体内容零改动）。
//!
//! 形态（与主流 MTA 对齐）：RSA-SHA256 + relaxed/relaxed 规范化；签名头集
//! `h=from:to:subject:date:message-id`（[`build_smtp_message`] 产物恒含五头，
//! 缺头诚实报错——签名缺头=验证必败，静默降级害人）。
//!
//! 纯函数零 tokio 零文件 IO：私钥 PEM 文本由调用方读取传入（插件侧
//! 「每次发送现读」——换钥热生效 + 文件缺失在发送点诚实报错）。PKCS#8
//! （`BEGIN PRIVATE KEY`，OpenSSL 3.x genrsa 形态）与 PKCS#1（
//! `BEGIN RSA PRIVATE KEY`，OpenSSL 1.x 形态）两种 PEM 都识别。
//!
//! 另含密钥对生成 [`dkim_keygen`] 与 DNS 发布面 [`txt_record`]（公钥 TXT
//! 记录组装 + RFC 1035 ≤255 分段单一真相源）。
//!
//! b= 值按 60 字符分组空格分隔（RFC 6376 §3.5 base64 允许 FWS，验证端
//! 剥空白）；整头按 76 列 `\r\n\t` 折行（relaxed 规范化折行不敏感）。

use base64::Engine;
use rsa::Pkcs1v15Sign;
use rsa::RsaPrivateKey;
use sha2::{Digest, Sha256};

/// 签名头集（顺序即 h= 值即哈希序——build_smtp_message 产物头序与此一致）。
const SIGNED_HEADERS: [&str; 5] = ["from", "to", "subject", "date", "message-id"];

/// DKIM 签名单一入口。`message` = [`build_smtp_message`] 产物（CRLF 头体）；
/// 返回 DKIM-Signature 头前插后的完整消息（点填充由上游
/// [`prepare_smtp_payload`](crate::prepare_smtp_payload) 负责——签名在
/// 传输编码之前，收方去点填充后哈希复原）。
///
/// 入口先做传输归一（BUG-20261217-007）：bh= 必须盖**线上传输形态**正文
/// ——裸 `\n` 正文若在归一前签名，收方按 CRLF 形态复核恒 permfail。归一
/// 对已归一输入幂等（零变化）；头区无裸 LF（header_safe 剥除 + 显式
/// `\r\n` 折行），归一只作用于正文，b= 头哈希不受影响。
pub fn dkim_sign(
    message: &str,
    domain: &str,
    selector: &str,
    private_key_pem: &str,
) -> Result<String, String> {
    let message = &crate::normalize_message_for_wire(message);
    let domain = domain.trim();
    let selector = selector.trim();
    if domain.is_empty() || selector.is_empty() {
        return Err("dkim domain/selector 为空——配置不完整".to_string());
    }
    let (header_block, body) = split_message(message)?;

    // 1. 选中头规范化（缺头报错——h= 列了但消息没有 = 验证必败）。
    let mut canon_headers = String::new();
    for name in SIGNED_HEADERS {
        let canon = canonicalized_header(header_block, name)
            .ok_or_else(|| format!("DKIM 签名缺头（{name}）——build_smtp_message 产物应恒含五头"))?;
        canon_headers.push_str(&canon);
        canon_headers.push('\r');
        canon_headers.push('\n');
    }

    // 2. body hash（relaxed 正文规范化 → SHA-256 → base64）。
    let bh = base64::engine::general_purpose::STANDARD
        .encode(Sha256::digest(relaxed_body(body).as_bytes()));

    // 3. DKIM-Signature 值（b= 空参与哈希；tag 序 v,a,c,d,s,t,h,bh,b 主流形）。
    let t = chrono::Utc::now().timestamp();
    let value = |b_part: &str| {
        format!(
            "v=1; a=rsa-sha256; c=relaxed/relaxed; d={domain}; s={selector}; t={t}; \
             h={}; bh={bh}; b={b_part}",
            SIGNED_HEADERS.join(":")
        )
    };
    let value_nosig = value("");

    // 4. 哈希（选中头每头带单 CRLF + 规范化 DKIM 头本身**不带尾 CRLF**
    // ——RFC 6376 §3.7 hash step 2 第 2 点明文 "without a trailing CRLF"。
    // BUG-20261226-028：旧实现在尾追加 \r\n，自产签名对任何 RFC 合规
    // 验证器（QQ/Gmail/OpenDKIM）恒 permfail；测试自验器同约定故往返
    // 失明）→ RSA PKCS#1 v1.5 签名。
    let mut hasher_input = canon_headers;
    hasher_input.push_str("dkim-signature:");
    hasher_input.push_str(&value_nosig);
    let digest = Sha256::digest(hasher_input.as_bytes());
    let key = load_private_key(private_key_pem)?;
    let signature = key
        .sign(Pkcs1v15Sign::new::<Sha256>(), &digest)
        .map_err(|e| format!("RSA 签名运算失败：{e}"))?;

    // 5. b= 回填（60 字符分组）+ 折行 → 前插。
    let b64 = base64::engine::general_purpose::STANDARD.encode(signature);
    let chunked = chunk(&b64, 60).join(" ");
    Ok(format!(
        "{}\r\n{}",
        fold_dkim_header(&value(&chunked)),
        message
    ))
}

/// 拆头体（首个 `\r\n\r\n`）。
fn split_message(message: &str) -> Result<(&str, &str), String> {
    match message.find("\r\n\r\n") {
        Some(i) => Ok((&message[..i], &message[i + 4..])),
        None => Err("消息缺头体分隔（\\r\\n\\r\\n）——非 build_smtp_message 产物".to_string()),
    }
}

// ── 密钥生成与 DNS 发布面 ───────────────────────────────────────────

/// 一次 [`dkim_keygen`] 的产物。
#[derive(Debug, Clone)]
pub struct DkimKeypair {
    /// PKCS#8 PEM（`BEGIN PRIVATE KEY`，与 [`dkim_sign`]/主流 MTA 同源形态）。
    pub private_pem: String,
    /// 公钥 SPKI DER 的 base64（无换行）——DNS TXT `p=` 值即此段。
    pub public_spki_b64: String,
    /// 实际生成的 RSA 模长（位）。
    pub bits: u32,
}

/// 生成 DKIM RSA 密钥对（密码学随机源 OsRng）。`bits` 须在 1024..=4096
/// 且为 256 的倍数（推荐 2048——QQ/Gmail 验证线主流形态）。
pub fn dkim_keygen(bits: u32) -> Result<DkimKeypair, String> {
    if !(1024..=4096).contains(&bits) || !bits.is_multiple_of(256) {
        return Err(format!(
            "RSA 模长须为 1024..=4096 且 256 的倍数（推荐 2048），收到 {bits}"
        ));
    }
    let mut rng = rand::rngs::OsRng;
    let key = RsaPrivateKey::new(&mut rng, bits as usize)
        .map_err(|e| format!("RSA {bits} 位密钥生成失败：{e}"))?;
    use rsa::pkcs8::{EncodePrivateKey, EncodePublicKey, LineEnding};
    let private_pem = key
        .to_pkcs8_pem(LineEnding::LF)
        .map_err(|e| format!("PKCS#8 PEM 编码失败：{e}"))?
        .to_string();
    let spki = key
        .to_public_key()
        .to_public_key_der()
        .map_err(|e| format!("SPKI DER 编码失败：{e}"))?;
    let public_spki_b64 = base64::engine::general_purpose::STANDARD.encode(spki.as_bytes());
    Ok(DkimKeypair {
        private_pem,
        public_spki_b64,
        bits,
    })
}

/// DNS 发布面：`<selector>._domainkey.<domain>` TXT 记录（RFC 6376 §6.1.2
/// 消费形态）。RFC 1035 单 character-string ≤255 字节——超长按多字符串
/// 带引号形态分段（主流 DNS 控制台粘贴形态 `"seg1" "seg2" "seg3"`），
/// 每段 ≤240 留控制台裕量；单串不超限时 `segments` 即 `[value]`。
#[derive(Debug, Clone)]
pub struct DkimTxtRecord {
    /// TXT 主机名（如 `nb._domainkey.mail.example`）。
    pub host: String,
    /// 完整记录值（单串形态——支持整条 >255 的 DNS 面板直接用）。
    pub value: String,
    /// ≤255 分段（逐段带双引号；粘贴时各段并列以空格相接）。
    pub segments: Vec<String>,
}

/// 组装 DKIM 公钥 TXT 记录。`domain` 去尾点（根域书写形态归一）。
pub fn txt_record(
    domain: &str,
    selector: &str,
    public_spki_b64: &str,
) -> Result<DkimTxtRecord, String> {
    let domain = domain.trim().trim_end_matches('.');
    let selector = selector.trim();
    let p = public_spki_b64.trim();
    if domain.is_empty() || selector.is_empty() {
        return Err("DKIM domain/selector 为空——DNS 记录无从组装".to_string());
    }
    if p.is_empty() {
        return Err("公钥（p=）为空——先完成密钥生成".to_string());
    }
    const SEG_CAP: usize = 240;
    let value = format!("v=DKIM1; k=rsa; p={p}");
    let segments: Vec<String> = if value.len() <= 255 {
        vec![value.clone()]
    } else {
        chunk(&value, SEG_CAP)
            .into_iter()
            .map(|s| format!("\"{s}\""))
            .collect()
    };
    Ok(DkimTxtRecord {
        host: format!("{selector}._domainkey.{domain}"),
        value,
        segments,
    })
}

/// 私钥加载：PKCS#8 PEM 优先，PKCS#1 PEM 回落（两种 OpenSSL 世代形态都吃）。
fn load_private_key(pem: &str) -> Result<RsaPrivateKey, String> {
    use rsa::pkcs8::DecodePrivateKey;
    if let Ok(k) = RsaPrivateKey::from_pkcs8_pem(pem) {
        return Ok(k);
    }
    use rsa::pkcs1::DecodeRsaPrivateKey;
    RsaPrivateKey::from_pkcs1_pem(pem)
        .map_err(|e| format!("私钥解析失败（PKCS#8 / PKCS#1 两种 PEM 都不识别）：{e}"))
}

/// relaxed 头规范化（RFC 6376 §3.4.2）：按名查找（大小写不敏感），折行展开
/// （去 CRLF 保 WSP，折叠归一后单空格），取**最后一次出现**（RFC 规则）；
/// 返回 `小写名:压缩值` 形态（冒号两侧无空白）。pub：签发与（远期 v2）入站
/// 验签共用同一规范化实现。
pub fn canonicalized_header(header_block: &str, name: &str) -> Option<String> {
    let lines: Vec<&str> = header_block.split("\r\n").collect();
    let mut result: Option<String> = None;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.trim().is_empty() {
            i += 1;
            continue;
        }
        // 收拢折行（续行以 WSP 起头）。
        let mut raw = String::from(line);
        let mut j = i + 1;
        while j < lines.len() && (lines[j].starts_with(' ') || lines[j].starts_with('\t')) {
            raw.push(' ');
            raw.push_str(lines[j].trim());
            j += 1;
        }
        if let Some(colon) = raw.find(':') {
            let hname = raw[..colon].trim().to_ascii_lowercase();
            if hname == name {
                let value = collapse_wsp(raw[colon + 1..].trim());
                result = Some(format!("{name}:{value}"));
            }
        }
        i = j;
    }
    result
}

/// WSP 游程压单空格 + 去首尾空白（relaxed 头值/正文行共用核心）。
fn collapse_wsp(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for c in s.chars() {
        if c == ' ' || c == '\t' {
            in_ws = true;
        } else {
            if in_ws && !out.is_empty() {
                out.push(' ');
            }
            in_ws = false;
            out.push(c);
        }
    }
    out
}

/// relaxed 正文规范化（RFC 6376 §3.4.3）：逐行压缩 WSP + 剥尾随空白，删尾部
/// 空行，非空正文以 CRLF 结尾；全空正文 = 空串（零字节，RFC 明文规定）。
/// pub：签发与（远期 v2）入站验签共用同一规范化实现。
pub fn relaxed_body(body: &str) -> String {
    let mut lines: Vec<String> = body.split("\r\n").map(collapse_wsp).collect();
    while lines.last().map(|l| l.is_empty()).unwrap_or(false) {
        lines.pop();
    }
    if lines.is_empty() {
        return String::new();
    }
    let mut out = lines.join("\r\n");
    out.push_str("\r\n");
    out
}

/// 定长分组（b= 值 60 字符切——base64 允许内部 FWS，验证端剥空白）。
fn chunk(s: &str, n: usize) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = s;
    while !rest.is_empty() {
        let take = n.min(rest.len());
        out.push(&rest[..take]);
        rest = &rest[take..];
    }
    out
}

/// DKIM-Signature 头折行：首行带头名前缀，后续 `\r\n\t` 续行，76 列贪心断
/// （断点=空格；b= 已预切 60 字符 + 空格，长 token 硬断不会触发）。
fn fold_dkim_header(value: &str) -> String {
    const WIDTH: usize = 76;
    let prefix = "DKIM-Signature: ";
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut cur_len = prefix.len();
    for word in value.split(' ') {
        if !cur.is_empty() && cur_len + 1 + word.len() > WIDTH {
            lines.push(std::mem::take(&mut cur));
            cur_len = 1; // 续行以 \t 起头
        }
        if !cur.is_empty() {
            cur.push(' ');
            cur_len += 1;
        }
        cur.push_str(word);
        cur_len += word.len();
    }
    lines.push(cur);
    format!("{prefix}{}", lines.join("\r\n\t"))
}

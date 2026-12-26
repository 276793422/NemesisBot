//! DKIM 签名测试（sign→verify 往返闭环）。
//!
//! 外部锚：RFC 发布的已知答案常量（§3.4.4 空正文 relaxed 哈希）+ 规范
//! 锚定自验器（头哈希重建按 RFC §3.7 独立实现，非签发形态镜像——
//! BUG-20261226-028 教训：两侧同约定则往返对偏差失明）+ 规范化逐条
//! 边界（RFC 文字对照）+ 篡改负例。真网 DKIM=PASS 归用户域名实测。

use base64::Engine;
use nemesis_mail_protocol::build_smtp_message;
use nemesis_mail_protocol::dkim::{
    canonicalized_header, dkim_keygen, dkim_sign, relaxed_body, txt_record,
};
use nemesis_mail_protocol::prepare_smtp_payload;
use rsa::pkcs1::EncodeRsaPrivateKey;
use rsa::pkcs8::{DecodePublicKey, EncodePrivateKey, LineEnding};
use rsa::{Pkcs1v15Sign, RsaPrivateKey, RsaPublicKey};
use sha2::{Digest, Sha256};

const KEY_BITS: usize = 2048;

fn test_key() -> RsaPrivateKey {
    RsaPrivateKey::new(&mut rand::thread_rng(), KEY_BITS).expect("测试密钥生成")
}

fn pkcs8_pem(key: &RsaPrivateKey) -> String {
    key.to_pkcs8_pem(LineEnding::LF)
        .expect("pkcs8 导出")
        .to_string()
}

fn pkcs1_pem(key: &RsaPrivateKey) -> String {
    key.to_pkcs1_pem(LineEnding::LF)
        .expect("pkcs1 导出")
        .to_string()
}

fn sample_message() -> String {
    build_smtp_message(
        "bot@mail.example",
        "someone@qq.com",
        "直投自检",
        "第一行正文\r\n第二行  带双空格\r\n\r\n\r\n",
    )
}

/// 轻量验签器（测试专用）：解析 DKIM-Signature → bh 复核 → 头哈希重建
/// （b= 置空，RFC 6376 §3.7 形态——DKIM 头不带尾 CRLF）→ RSA 验签。
/// 头哈希重建独立于签发端实现（自写 relaxed 展开），是规范锚定面而非
/// 签发形态镜像——签发端哈希输入偏离 RFC 时往返即红（BUG-20261226-028
/// 此前两侧同约定，往返对该类偏差失明）。
fn dkim_verify(signed: &str, pubkey: &RsaPublicKey) -> Result<bool, String> {
    dkim_verify_with(signed, pubkey, false)
}

/// `legacy_trailing_crlf=true` = BUG-20261226-028 旧缺陷形态（哈希输入尾
/// 追加 \r\n）——仅供该 BUG 回归对照臂使用（证明偏差可检）。
fn dkim_verify_with(
    signed: &str,
    pubkey: &RsaPublicKey,
    legacy_trailing_crlf: bool,
) -> Result<bool, String> {
    let (header_block, body) = signed.split_once("\r\n\r\n").ok_or("消息缺头体分隔")?;
    let headers = unfold_headers(header_block);
    let (hname, dkim_value) = headers.first().ok_or("空头块")?;
    if hname != "dkim-signature" {
        return Err("DKIM-Signature 不在首行".into());
    }

    // 解析 tags。
    let mut d = String::new();
    let mut s = String::new();
    let mut t = String::new();
    let mut h = String::new();
    let mut bh = String::new();
    let mut b_raw = String::new();
    for tag in dkim_value.split(';') {
        let tag = tag.trim();
        if tag.is_empty() {
            continue;
        }
        let (k, v) = tag
            .split_once('=')
            .ok_or_else(|| format!("DKIM tag 无 '='：{tag:?}"))?;
        let (k, v) = (k.trim(), v.trim());
        match k {
            "d" => d = v.to_string(),
            "s" => s = v.to_string(),
            "t" => t = v.to_string(),
            "h" => h = v.to_string(),
            "bh" => bh = v.to_string(),
            "b" => b_raw = v.to_string(),
            _ => {}
        }
    }

    // bh 复核（body 篡改在此拦截）。
    let bh_calc = base64::engine::general_purpose::STANDARD
        .encode(Sha256::digest(relaxed_body(body).as_bytes()));
    if bh_calc != bh {
        return Ok(false);
    }

    // 头哈希重建：h= 顺序逐头取最后出现（RFC §3.7 step 2 第 1 点，每头带
    // 单个 CRLF），DKIM 头 b= 置空且**不带尾 CRLF**（step 2 第 2 点）。
    let nosig =
        format!("v=1; a=rsa-sha256; c=relaxed/relaxed; d={d}; s={s}; t={t}; h={h}; bh={bh}; b=");
    let mut input = String::new();
    for hn in h.split(':') {
        let cname = hn.trim().to_ascii_lowercase();
        let found = headers
            .iter()
            .rev()
            .find(|(n, _)| *n == cname)
            .map(|(_, v)| format!("{cname}:{v}"))
            .ok_or_else(|| format!("h= 列了但消息缺头（{cname}）"))?;
        input.push_str(&found);
        input.push_str("\r\n");
    }
    input.push_str(&format!("dkim-signature:{nosig}"));
    if legacy_trailing_crlf {
        input.push_str("\r\n");
    }
    let digest = Sha256::digest(input.as_bytes());

    let b_clean: String = b_raw.chars().filter(|c| !c.is_whitespace()).collect();
    let sig = base64::engine::general_purpose::STANDARD
        .decode(b_clean)
        .map_err(|e| format!("b= 解码失败：{e}"))?;
    Ok(pubkey
        .verify(Pkcs1v15Sign::new::<Sha256>(), &digest, &sig)
        .is_ok())
}

/// 头块展开为（小写名，压缩值）序列（续行 \r\n\t 归并为单空格）。
fn unfold_headers(header_block: &str) -> Vec<(String, String)> {
    let lines: Vec<&str> = header_block.split("\r\n").collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.trim().is_empty() {
            i += 1;
            continue;
        }
        let mut raw = String::from(line);
        let mut j = i + 1;
        while j < lines.len() && (lines[j].starts_with(' ') || lines[j].starts_with('\t')) {
            raw.push(' ');
            raw.push_str(lines[j].trim());
            j += 1;
        }
        if let Some(colon) = raw.find(':') {
            let name = raw[..colon].trim().to_ascii_lowercase();
            let mut value = String::new();
            let mut in_ws = false;
            for c in raw[colon + 1..].trim().chars() {
                if c == ' ' || c == '\t' {
                    in_ws = true;
                } else {
                    if in_ws && !value.is_empty() {
                        value.push(' ');
                    }
                    in_ws = false;
                    value.push(c);
                }
            }
            out.push((name, value));
        }
        i = j;
    }
    out
}

// ── 往返 ────────────────────────────────────────────────────────────

#[test]
fn roundtrip_pkcs8_pem() {
    let key = test_key();
    let pubkey = RsaPublicKey::from(&key);
    let signed =
        dkim_sign(&sample_message(), "mail.example", "nb", &pkcs8_pem(&key)).expect("签名成功");
    assert!(signed.starts_with("DKIM-Signature: "), "DKIM 头前插");
    assert!(signed.contains("\r\n\t"), "整头折行在场（76 列贪心）");
    assert_eq!(dkim_verify(&signed, &pubkey), Ok(true), "往返验签通过");
}

#[test]
fn roundtrip_pkcs1_pem() {
    let key = test_key();
    let pubkey = RsaPublicKey::from(&key);
    let signed = dkim_sign(&sample_message(), "mail.example", "nb", &pkcs1_pem(&key))
        .expect("PKCS#1 PEM 同样可签");
    assert_eq!(dkim_verify(&signed, &pubkey), Ok(true));
}

#[test]
fn roundtrip_multibyte_body_and_subject() {
    // 中文主题（RFC 2047 B 编码后）+ 中文正文（base64 CTE 后）签验不破。
    let key = test_key();
    let pubkey = RsaPublicKey::from(&key);
    let msg = build_smtp_message(
        "bot@mail.example",
        "x@qq.com",
        "测试主题——直投",
        "中文正文第一行\r\n第二行",
    );
    let signed = dkim_sign(&msg, "mail.example", "nb", &pkcs8_pem(&key)).expect("签名");
    assert_eq!(dkim_verify(&signed, &pubkey), Ok(true));
}

#[test]
fn roundtrip_empty_body() {
    // 全空正文 = relaxed 空串（零字节）——签验仍成立。
    let key = test_key();
    let pubkey = RsaPublicKey::from(&key);
    let msg = build_smtp_message("bot@mail.example", "x@qq.com", "空体", "");
    let signed = dkim_sign(&msg, "mail.example", "nb", &pkcs8_pem(&key)).expect("签名");
    assert_eq!(dkim_verify(&signed, &pubkey), Ok(true));
}

#[test]
fn roundtrip_body_hash_matches_wire_form_for_bare_lf_body() {
    // BUG-20261217-007：裸 \n 正文此前在 prepare_smtp_payload 的 \n→CRLF
    // 归一之前签名——bh= 盖的是归一前形态，真实收方按传输形态复核恒
    // permfail（本文件自验器与签发同一规范化实现，看不见该差异）。钉传输
    // 级契约：bh= 必须等于「线上载荷去点填充后正文」的 relaxed 哈希。
    let key = test_key();
    let pubkey = RsaPublicKey::from(&key);
    let msg = build_smtp_message(
        "bot@mail.example",
        "x@qq.com",
        "plain subject",
        "line one\nline two\nline three",
    );
    let signed = dkim_sign(&msg, "mail.example", "nb", &pkcs8_pem(&key)).expect("签名");
    // 自验往返（验签器 RFC §3.7 锚定——BUG-20261226-028 后不再镜像签发
    // 形态，哈希输入偏差在往返即红）。
    assert_eq!(dkim_verify(&signed, &pubkey), Ok(true));

    // 传输级：线上载荷去点填充（prepare 的逆）后的正文哈希必须与 bh= 一致。
    let payload = prepare_smtp_payload(&signed);
    let unstuffed = if payload.starts_with("..") {
        payload[1..].to_string()
    } else {
        payload
    };
    let unstuffed = unstuffed.replace("\r\n..", "\r\n.");
    let (_headers, wire_body) = unstuffed.split_once("\r\n\r\n").expect("头体分隔");
    let bh_wire = base64::engine::general_purpose::STANDARD
        .encode(Sha256::digest(relaxed_body(wire_body).as_bytes()));
    let block = signed.split_once("\r\n\r\n").expect("头体分隔").0;
    let headers = unfold_headers(block);
    let (_, dkim_value) = headers
        .iter()
        .find(|(n, _)| n == "dkim-signature")
        .expect("DKIM 头在场");
    let bh_tag = dkim_value
        .split(';')
        .find_map(|t| t.trim().strip_prefix("bh=").map(str::to_string))
        .expect("bh tag 在场");
    assert_eq!(bh_tag, bh_wire, "bh= 必须盖传输形态正文（裸 \\n 归一后）");
}

#[test]
fn rfc6376_header_hash_without_trailing_crlf() {
    // BUG-20261226-028：RFC 6376 §3.7 hash step 2 第 2 点明文 DKIM 头参与
    // 头哈希 "without a trailing CRLF"。旧实现尾追加 \r\n 且测试自验器同
    // 约定（往返失明）——自产签名对任何 RFC 合规验证器（QQ/Gmail/
    // OpenDKIM）恒 permfail。双向钉：RFC 形态验签通过 + 旧缺陷形态验签
    // 失败（偏差可检性锚——签发端一旦回退，第一断言即红）。
    let key = test_key();
    let pubkey = RsaPublicKey::from(&key);
    let signed =
        dkim_sign(&sample_message(), "mail.example", "nb", &pkcs8_pem(&key)).expect("签名");
    assert_eq!(
        dkim_verify(&signed, &pubkey),
        Ok(true),
        "RFC §3.7 形态（无尾 CRLF）验签通过"
    );
    assert_eq!(
        dkim_verify_with(&signed, &pubkey, true),
        Ok(false),
        "旧缺陷形态（尾 CRLF）必须验签失败"
    );
}

// ── 篡改负例 ────────────────────────────────────────────────────────

#[test]
fn tampered_body_fails() {
    let key = test_key();
    let pubkey = RsaPublicKey::from(&key);
    // 纯 ASCII 样本：正文不上 base64，篡改点直落线上形态。
    let ascii = build_smtp_message(
        "bot@mail.example",
        "x@qq.com",
        "hello",
        "line one\r\nline two",
    );
    let signed = dkim_sign(&ascii, "mail.example", "nb", &pkcs8_pem(&key)).expect("签名");
    let tampered = signed.replace("line two", "line CHANGED");
    assert!(tampered.contains("line CHANGED"), "篡改确实落进消息");
    assert_eq!(
        dkim_verify(&tampered, &pubkey),
        Ok(false),
        "body 篡改被 bh 拦截"
    );
}

#[test]
fn tampered_header_fails() {
    let key = test_key();
    let pubkey = RsaPublicKey::from(&key);
    // 纯 ASCII 主题不进 RFC2047 编码——篡改点直落头行。
    let ascii = build_smtp_message("bot@mail.example", "x@qq.com", "plain subject", "body");
    let signed = dkim_sign(&ascii, "mail.example", "nb", &pkcs8_pem(&key)).expect("签名");
    let tampered = signed.replace("plain subject", "changed subject");
    assert!(tampered.contains("changed subject"), "篡改确实落进头行");
    assert_eq!(
        dkim_verify(&tampered, &pubkey),
        Ok(false),
        "头篡改被头哈希拦截"
    );
}

// ── 密钥生成与 DNS 发布面 ───────────────────────────────────────────

#[test]
fn keygen_roundtrip_sign_verify() {
    // keygen 产物私钥 → dkim_sign → 产物公钥（SPKI b64 还原）验签通过。
    let kp = dkim_keygen(2048).expect("密钥生成");
    assert_eq!(kp.bits, 2048);
    assert!(
        kp.private_pem.starts_with("-----BEGIN PRIVATE KEY-----"),
        "PKCS#8 PEM 形态"
    );
    let signed = dkim_sign(&sample_message(), "mail.example", "nb", &kp.private_pem)
        .expect("keygen 产物私钥可直接签");
    let der = base64::engine::general_purpose::STANDARD
        .decode(&kp.public_spki_b64)
        .expect("SPKI b64 可解");
    let pubkey = RsaPublicKey::from_public_key_der(&der).expect("SPKI DER 可还原公钥");
    assert_eq!(dkim_verify(&signed, &pubkey), Ok(true), "自产钥自验往返");
    // 公钥横切：PKCS#8 私钥能被 load 侧（dkim_sign 内部）识别已由签名成功证明。
}

#[test]
fn keygen_rejects_bad_bits() {
    for bits in [0u32, 100, 1023, 2000, 8192] {
        let err = dkim_keygen(bits).expect_err("非法模长应报错");
        assert!(err.contains("模长"), "bits={bits} 报错点名模长：{err}");
    }
}

#[test]
fn txt_record_shapes() {
    let kp = dkim_keygen(2048).expect("密钥生成");
    let rec = txt_record("mail.example.", "nb", &kp.public_spki_b64).expect("TXT 组装");
    assert_eq!(
        rec.host, "nb._domainkey.mail.example",
        "尾点归一 + 主机名形态"
    );
    assert!(
        rec.value.starts_with("v=DKIM1; k=rsa; p="),
        "tag 序主流形态"
    );
    assert!(
        rec.value.contains(&kp.public_spki_b64),
        "p= 段与 keygen 公钥一致"
    );
    // 2048 位 value ~408 字符 > 255 → 分段形态。
    assert!(rec.value.len() > 255, "2048 位公钥必超 RFC 1035 单串上限");
    assert!(
        rec.segments.len() >= 2,
        "超限必有分段：{}",
        rec.segments.len()
    );
    for seg in &rec.segments {
        assert!(seg.len() <= 255, "每段（含引号）≤255：len={}", seg.len());
        assert!(seg.starts_with('"') && seg.ends_with('"'), "带引号形态");
    }
}

#[test]
fn txt_record_short_value_single_segment() {
    let rec = txt_record("d.example", "s1", "AAAA").expect("组装");
    assert_eq!(rec.segments, vec![rec.value.clone()], "短值 = 单段无引号");
}

#[test]
fn txt_record_rejects_empty_parts() {
    assert!(txt_record("", "nb", "AA").is_err());
    assert!(txt_record("d.example", "  ", "AA").is_err());
    assert!(txt_record("d.example", "nb", "").is_err());
}

// ── 形态与错误臂 ────────────────────────────────────────────────────

#[test]
fn missing_header_rejected() {
    let key = test_key();
    // 手造消息缺 Date 头 → 诚实报错。
    let msg = "From: a@b.example\r\nTo: c@d.example\r\nSubject: x\r\nMessage-ID: <1@b.example>\r\n\r\nbody";
    let err = dkim_sign(msg, "b.example", "nb", &pkcs8_pem(&key)).expect_err("缺 Date 应报错");
    assert!(err.contains("date"), "报错点名缺的头：{err}");
}

#[test]
fn empty_domain_or_selector_rejected() {
    let key = test_key();
    let err = dkim_sign(&sample_message(), "", "nb", &pkcs8_pem(&key)).expect_err("空 domain");
    assert!(err.contains("domain"), "{err}");
}

#[test]
fn bad_key_rejected() {
    let err =
        dkim_sign(&sample_message(), "b.example", "nb", "not a pem").expect_err("坏钥诚实报错");
    assert!(err.contains("私钥解析失败"), "{err}");
}

// ── 规范化边界（RFC 6376 §3.4 文字对照）────────────────────────────

#[test]
fn relaxed_body_edges() {
    // 尾随空白剥除 + WSP 压缩 + 尾空行删除 + CRLF 结尾。
    assert_eq!(relaxed_body("hello \t\r\n"), "hello\r\n");
    // 中部 WSP 游程压单空格。
    assert_eq!(relaxed_body("a  b\t\tc\r\n"), "a b c\r\n");
    // 尾部空行全删（"x\r\n\r\n\r\n" → "x\r\n"）。
    assert_eq!(relaxed_body("x\r\n\r\n\r\n"), "x\r\n");
    // 全空正文 = 零字节。
    assert_eq!(relaxed_body(""), "");
    assert_eq!(relaxed_body("\r\n\r\n"), "");
    // RFC 6376 §3.4.4 已知答案：空正文 relaxed SHA-256（RFC 发布常量，
    // 规范化输出与主网字节级对齐的外部锚）。
    let bh_empty = base64::engine::general_purpose::STANDARD
        .encode(Sha256::digest(relaxed_body("").as_bytes()));
    assert_eq!(
        bh_empty, "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=",
        "RFC §3.4.4 空正文 relaxed 已知答案"
    );
    // 正文无尾 CRLF（build_smtp_message 不会产生，防御形态）→ 补 CRLF。
    assert_eq!(relaxed_body("abc"), "abc\r\n");
}

#[test]
fn canonicalized_header_edges() {
    // 折行头展开 + WSP 归一 + 名小写化。
    let block = "SUBJECT:   folded\r\n part two\t\r\nX-Other: keep\r\n";
    let got = canonicalized_header(block, "subject").expect("命中");
    assert_eq!(got, "subject:folded part two");
    // 最后一次出现胜出。
    let dup = "From: a@x.example\r\nFrom: b@x.example\r\n";
    assert_eq!(
        canonicalized_header(dup, "from"),
        Some("from:b@x.example".to_string())
    );
    // 缺头 None。
    assert_eq!(canonicalized_header(block, "date"), None);
}

//! model 单元测试——实体默认分面字段 / 幂等键 / 序列化 round-trip / 缓存条目。

use super::*;

/// 分面字段默认值：face=attack / direction=web / origin_face 缺席
/// （双翼边界批次一即落位；跨面升格缝只立字段）。
#[test]
fn issue_defaults_face_direction() {
    let i = Issue::new("local", "a/b.php", "r1", "strong", "abc123", "scan-1");
    assert_eq!(i.face, face::ATTACK);
    assert_eq!(i.direction, direction::WEB);
    assert!(i.origin_face.is_none());
    assert_eq!(i.status, issue_status::PENDING);
    assert_eq!(i.hit_count, 1);
    assert_eq!(i.schema_version, SCHEMA_VERSION);
}

/// 默认目标：本机。
#[test]
fn target_local_default() {
    let t = Target::local_default();
    assert_eq!(t.target_id, "local");
    assert_eq!(t.direction, direction::WEB);
    assert_eq!(t.status, "active");
}

/// 幂等键：语料面 + 路径 + 指纹 + 规则（收口记录 #24 折入的语义锚 + 批次
/// 四 D2 语料面前置——同文件同规则在攻/防两翼各自立账）。
#[test]
fn issue_key_triplet() {
    let k1 = issue_key(face::ATTACK, issue_source::ATTACK, "a/x.php", "m1", "r1");
    let k2 = issue_key(face::ATTACK, issue_source::ATTACK, "a/x.php", "m1", "r2");
    let k3 = issue_key(face::ATTACK, issue_source::ATTACK, "a/x.php", "m2", "r1");
    let k4 = issue_key(face::ATTACK, issue_source::ATTACK, "b/x.php", "m1", "r1");
    assert_ne!(k1, k2);
    assert_ne!(k1, k3);
    assert_ne!(k1, k4);
    assert_eq!(
        k1,
        issue_key(face::ATTACK, issue_source::ATTACK, "a/x.php", "m1", "r1"),
        "同四元组同键"
    );
    // 语料面分区：同路径同指纹同规则，攻/防两翼键不同（D2——互不吞并）。
    let kd = issue_key(face::DEFENSE, issue_source::MONITOR, "a/x.php", "m1", "r1");
    assert_ne!(k1, kd, "防守语料不得吞并攻击议题幂等键");
    // 防守翼内部不同 source 也互不吞并（monitor/log/tap 各自立账）。
    let kl = issue_key(face::DEFENSE, issue_source::LOG, "a/x.php", "m1", "r1");
    assert_ne!(kd, kl);
}

/// Issue 默认面与防守构造（批次四 A——source 字段零迁移 + defense 工厂）。
#[test]
fn issue_face_and_source_defaults() {
    let base = Issue::new("local", "a.php", "r1", "strong", "m1", "s1");
    assert_eq!(base.face, face::ATTACK);
    assert_eq!(base.source, issue_source::ATTACK);
    let d = Issue::defense(
        issue_source::MONITOR,
        "r1",
        "strong",
        "a.php",
        "m1",
        "mon-1",
    );
    assert_eq!(d.face, face::DEFENSE);
    assert_eq!(d.source, issue_source::MONITOR);
    assert_eq!(d.target_id, "local", "防守议题归属恒本机");
}

/// md5 指纹抽查（RFC 1321 测试向量）。
#[test]
fn md5_known_vectors() {
    assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
    assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
}

/// 路径归一：反斜杠转正斜杠。
#[test]
fn norm_rel_forward_slashes() {
    assert_eq!(norm_rel(Path::new("a\\b\\c.php")), "a/b/c.php");
    assert_eq!(norm_rel(Path::new("a/b/c.php")), "a/b/c.php");
}

/// 九字段 + meta round-trip（serde flatten 形态落盘可读回）。
#[test]
fn nine_fields_roundtrip() {
    let rec = AnalysisRecord {
        fields: NineFields {
            issue_id: "iss-1-001".to_string(),
            core: CoreFields {
                entry: "POST /upload".to_string(),
                location: "a/b.php:12".to_string(),
                encoding: "—".to_string(),
                verdict: verdict::MALICIOUS.to_string(),
                confidence: 0.9,
                reason: "强信号命中".to_string(),
                evidence: vec![Evidence {
                    line: 12,
                    snippet: "eval($_POST['x']);".to_string(),
                }],
                suggestion: "probe".to_string(),
            },
        },
        meta: JudgeMeta {
            source: source_kind::RULE.to_string(),
            model: None,
            elapsed_ms: 0,
            cache_hit: false,
            input_tokens: 0,
            output_tokens: 0,
            rules_fp: "fp-1".to_string(),
            at_ms: 1,
            raw: None,
        },
    };
    let s = serde_json::to_string(&rec).unwrap();
    let back: AnalysisRecord = serde_json::from_str(&s).unwrap();
    assert_eq!(back, rec);
    // 九字段平铺形态：issue_id 与 core 字段同层（§3.2 表形态）。
    let v: serde_json::Value = serde_json::from_str(&s).unwrap();
    assert!(v.get("issue_id").is_some());
    assert!(v.get("verdict").is_some());
    assert!(v.get("evidence").is_some());
    // meta 是独立侧账（不在九字段平铺层）。
    assert!(v.get("meta").is_some());
}

/// verdict/confidence 越界语义由采集/解析侧钳位——此处钉词表常量完整性。
#[test]
fn vocab_tables_complete() {
    assert_eq!(
        verdict::ALL,
        ["malicious", "suspicious", "benign", "unknown"]
    );
    assert_eq!(
        feedback_kind::ALL,
        ["false_positive", "whitelist", "miss_judged"]
    );
    assert_eq!(source_kind::RULE, "rule");
    assert_eq!(source_kind::LLM, "llm");
    assert_eq!(source_kind::CACHE, "cache");
}

/// 扫描记录默认态 + 用量日合计。
#[test]
fn scan_run_and_usage() {
    let s = ScanRun::new("p1", "/tmp/root");
    assert_eq!(s.status, scan_status::RUNNING);
    assert_eq!(s.face, face::ATTACK);
    let u = UsageDay {
        input_tokens: 100,
        output_tokens: 30,
        llm_calls: 2,
    };
    assert_eq!(u.total(), 130);
    assert_eq!(UsageDay::default().total(), 0);
}

/// ID 生成：同前缀不同实例必不同（毫秒+序号）。
#[test]
fn new_id_unique() {
    let a = new_id("iss");
    let b = new_id("iss");
    assert_ne!(a, b);
    assert!(a.starts_with("iss-"));
    let c = new_id("scan");
    assert!(c.starts_with("scan-"));
}

// ---------------------------------------------------------------------------
// 得分物与提交通道（批次 D——模板渲染 / 超时档位 / 状态词表）
// ---------------------------------------------------------------------------

/// 提交通道模板渲染：{flag}/{target}/{token} 三占位符；body 字面替换，
/// url 值 percent-encoding；token 缺席 = 占位符原样保留（诚实形态——渲染
/// 不掉凭据不冒充有凭据）。
#[test]
fn submit_channel_template_rendering() {
    let mut ch = SubmitChannel::default_channel();
    ch.url = "http://10.0.0.9:8000/submit?target={target}&flag={flag}".to_string();
    ch.body_template = r#"{"flag":"{flag}","token":"{token}"}"#.to_string();
    let url = ch.render_url("flag{A1}", "web-01", Some("T0K3N"));
    assert!(url.contains("target=web-01"), "{url}");
    // URL 语境：花括号 percent-encoding（RFC 3986 非法 url 字符）。
    assert!(url.contains("flag=flag%7BA1%7D"), "{url}");
    let body = ch.render_body("flag{A1}", "web-01", Some("T0K3N"));
    assert_eq!(body, r#"{"flag":"flag{A1}","token":"T0K3N"}"#);
    // token 缺席：body 占位符保留；url 未用 token 占位符则不受影响。
    let body2 = ch.render_body("f", "t", None);
    assert!(body2.contains("{token}"), "无凭据 = 占位符原样保留");
    let url2 = ch.render_url("f", "t", None);
    assert!(!url2.contains("{token}"), "url 未用 token 占位符则不出现");
}

/// URL 值编码面：查询串保留字符（`&`/`#`/`+`/空格/`=`）全编码——字面
/// 进 url 会截断或串改查询串（提交出去的 flag 被打坏 = 平台判错）；
/// unreserved 字符与 UTF-8 多字节（中文 flag 段）按字节编码。
#[test]
fn submit_channel_url_percent_encoding() {
    let mut ch = SubmitChannel::default_channel();
    ch.url = "http://h/s?flag={flag}".to_string();
    let url = ch.render_url("a&b=c#d e+f/g", "t", None);
    assert_eq!(url, "http://h/s?flag=a%26b%3Dc%23d%20e%2Bf%2Fg");
    let url2 = ch.render_url("flag{中}", "t", None);
    assert_eq!(
        url2, "http://h/s?flag=flag%7B%E4%B8%AD%7D",
        "UTF-8 按字节编码"
    );
    // unreserved 原样。
    assert_eq!(
        ch.render_url("AZaz09-_.~", "t", None),
        "http://h/s?flag=AZaz09-_.~"
    );
}

/// 单遍渲染：替换产物不再被扫描——flag 内容（目标机不可信输入）含
/// `{token}`/`{target}` 字面不得被二次替换成凭据/目标（模板注入面）；
/// 未识别的 `{...}` 原样保留。
#[test]
fn submit_channel_single_pass_no_rescan() {
    let mut ch = SubmitChannel::default_channel();
    ch.body_template = r#"{"flag":"{flag}","token":"{token}"}"#.to_string();
    // flag 内容带 {token} 字面：渲染结果里它保持字面，凭据只出现在
    // 模板里 {token} 的位置。
    let body = ch.render_body("x{token}y{target}z", "web-01", Some("SECRET"));
    assert_eq!(body, r#"{"flag":"x{token}y{target}z","token":"SECRET"}"#);
    ch.url = "http://h/s?f={flag}&t={target}".to_string();
    let url = ch.render_url("{token}", "web-01", Some("SECRET"));
    assert_eq!(url, "http://h/s?f=%7Btoken%7D&t=web-01", "凭据不进 flag 值");
    // 平台 url 自带花括号字面：非占位符原样保留。
    ch.url = "http://h/{id}/flag={flag}".to_string();
    assert_eq!(ch.render_url("F", "t", None), "http://h/{id}/flag=F");
    // 多次出现全替换。
    ch.body_template = "{flag}-{flag}".to_string();
    assert_eq!(ch.render_body("F", "t", None), "F-F");
}

/// 提交通道超时档位：0 = 缺省、超帽钳帽、正常值直通。
#[test]
fn submit_channel_effective_timeout() {
    let mut ch = SubmitChannel::default_channel();
    assert_eq!(ch.effective_timeout_secs(), CHANNEL_TIMEOUT_SECS_DEFAULT);
    ch.timeout_secs = 30;
    assert_eq!(ch.effective_timeout_secs(), 30);
    ch.timeout_secs = CHANNEL_TIMEOUT_SECS_CAP + 120;
    assert_eq!(
        ch.effective_timeout_secs(),
        CHANNEL_TIMEOUT_SECS_CAP,
        "超帽钳帽"
    );
}

/// 得分物投影面：project 全字段在场（短串内容无脱敏面）。
#[test]
fn flag_project_shape() {
    let f = crate::model::Flag {
        schema_version: SCHEMA_VERSION,
        flag_id: "flg-1".to_string(),
        target_id: "local".to_string(),
        content: "flag{x}".to_string(),
        state: crate::model::flag_state::PENDING.to_string(),
        attempts: 1,
        last_error: Some("请求失败: 连接拒".to_string()),
        channel_at_ms: None,
        last_resp: Some("{\"status\":\"wrong\"}".to_string()),
        note: None,
        round: Some("R2".to_string()),
        first_seen_ms: 1,
        updated_ms: 2,
    };
    let v = f.project();
    assert_eq!(v["flag_id"], "flg-1");
    assert_eq!(v["content"], "flag{x}");
    assert_eq!(v["state"], "pending");
    assert_eq!(v["attempts"], 1);
    assert_eq!(v["last_error"], "请求失败: 连接拒");
    assert_eq!(v["last_resp"], "{\"status\":\"wrong\"}", "回执预览投影");
    assert_eq!(v["round"], "R2");
    assert_eq!(v["channel_at_ms"], serde_json::Value::Null);
}

/// BUG-20261216-007：多字节超长 id——长度闸（chars>128）先于词表闸，
/// 错误面预览曾直接字节切片 `&id[..8]`（byte 8 落在 3 字节 CJK 字符中间
/// = 越字符边界 panic）。修后走字符边界安全截断，诚实 Err 不 panic。
#[test]
fn check_id_multibyte_overlong_honest_err() {
    let cjk129: String = "名".repeat(129); // chars 129 > 128，byte 8 非字符边界
    let e = check_id(&cjk129, "议题").unwrap_err();
    assert!(e.contains("超长"), "{e}");
    // ASCII 超长形态照常拒（行为不漂移）。
    let e2 = check_id(&"a".repeat(129), "议题").unwrap_err();
    assert!(e2.contains("超长"), "{e2}");
}

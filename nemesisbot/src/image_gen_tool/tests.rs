//! generate_image 工具单测（集群专业职能框架）。
//!
//! 落盘链路用 wiremock 假端点跑真实 IO（临时目录）；路径 sanitization
//! 纯函数直测。注册闸（resolve_image_model）两态也在本文件。

use super::*;
use crate::agent_factory::resolve_image_model;
use nemesis_agent::context::RequestContext;
use nemesis_agent::r#loop::Tool as _;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn ctx() -> RequestContext {
    RequestContext::new("test", "chat", "tester", "sess")
}

/// 一张 1×1 红色 PNG（最小合法载荷，b64 编码）。
const TINY_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

fn tool(api_base: &str, tmp: &std::path::Path) -> GenerateImageTool {
    GenerateImageTool::new(
        api_base.to_string(),
        "sk-test".to_string(),
        "img-model".to_string(),
        30,
        // 第 5/6 参 = homes_root + 全局回退根（2026-11-12 资产区改造）：
        // ctx 的 session_key "sess" 未绑定 → 产物落回退根 images/（= 原
        // output_dir 行为）；两根同传 tmp 保持断言不变。
        tmp.to_path_buf(),
        tmp.to_path_buf(),
    )
}

#[tokio::test]
async fn generates_writes_file_and_returns_path_metadata() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/images/generations"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{"b64_json": TINY_PNG_B64}],
        })))
        .mount(&server)
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let t = tool(&format!("{}/v1", server.uri()), tmp.path());

    let out = t
        .execute(
            r#"{"prompt": "一只猫", "output": "mockups/login.png"}"#,
            &ctx(),
        )
        .await
        .expect("成功臂");
    let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
    let written = tmp.path().join("images").join("mockups").join("login.png");
    assert_eq!(parsed["path"].as_str().unwrap(), written.to_string_lossy());
    assert_eq!(parsed["model"].as_str().unwrap(), "img-model");
    let bytes = std::fs::read(&written).expect("产物落盘");
    assert_eq!(&bytes[..4], b"\x89PNG");
}

#[tokio::test]
async fn default_output_name_is_generated_under_output_dir() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{"b64_json": TINY_PNG_B64}],
        })))
        .mount(&server)
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let t = tool(&server.uri(), tmp.path());

    let out = t
        .execute(r#"{"prompt": "图"}"#, &ctx())
        .await
        .expect("成功臂");
    let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
    let p = std::path::Path::new(parsed["path"].as_str().unwrap());
    assert!(
        p.starts_with(tmp.path().join("images")),
        "产物必须在 images/ 下: {p:?}"
    );
    assert_eq!(p.extension().and_then(|e| e.to_str()), Some("png"));
}

#[tokio::test]
async fn rejects_path_traversal_and_absolute_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let t = tool("http://127.0.0.1:9", tmp.path());
    for bad in [
        "../evil.png",
        "..\\evil.png",
        "C:\\abs\\x.png",
        "/etc/x.png",
        "con.png",
        // 红证：COM1-9/LPT1-9 全段保留（微软命名规范含
        // 「紧跟扩展名的形态」），首版清单只拦 com1/lpt1。
        "com5.png",
        "com9.png",
        "lpt3.png",
        "sub/../x.png",
        "",
        "   ",
        "just-a-dir/",
        "x.png:hidden",
    ] {
        let err = t
            .execute(&format!(r#"{{"prompt": "x", "output": {bad:?}}}"#), &ctx())
            .await
            .expect_err(&format!("output={bad:?} 应被拒绝"));
        assert!(err.contains("非法 output"), "output={bad:?}: {err}");
    }
    // 拒绝发生在任何网络/落盘之前——images/ 目录不应被创建。
    assert!(!tmp.path().join("images").exists());
}

#[tokio::test]
async fn upstream_error_is_surfaced_without_file_writes() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
        .mount(&server)
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let t = tool(&server.uri(), tmp.path());

    let err = t
        .execute(r#"{"prompt": "x"}"#, &ctx())
        .await
        .expect_err("5xx → Err");
    assert!(err.contains("500"), "{err}");
    assert!(!tmp.path().join("images").exists());
}

#[tokio::test]
async fn missing_prompt_is_honest_error() {
    let tmp = tempfile::tempdir().unwrap();
    let t = tool("http://127.0.0.1:9", tmp.path());
    let err = t
        .execute(r#"{"size": "1024x1024"}"#, &ctx())
        .await
        .expect_err("缺 prompt → Err");
    assert!(err.contains("prompt"), "{err}");
}

#[test]
fn sanitize_rel_accepts_normal_relative_paths() {
    assert_eq!(
        GenerateImageTool::sanitize_rel("a/b.png"),
        Some(PathBuf::from("a/b.png"))
    );
    assert_eq!(
        GenerateImageTool::sanitize_rel(" x.png "),
        Some(PathBuf::from("x.png"))
    );
    // Windows 反斜杠习惯输入归一为分隔符后接受。
    assert_eq!(
        GenerateImageTool::sanitize_rel("mockups\\login.png"),
        Some(PathBuf::from("mockups/login.png"))
    );
    assert_eq!(GenerateImageTool::sanitize_rel("../x.png"), None);
    assert_eq!(GenerateImageTool::sanitize_rel("a/../x.png"), None);
    assert_eq!(GenerateImageTool::sanitize_rel("dir/"), None);
    assert_eq!(GenerateImageTool::sanitize_rel("."), None);
    // R841：段尾点/空格（Win32 归一族——落盘剥离后返回的 meta.path 指向
    // 盘上不存在的文件名，下游按路径取资产必失败）。整串首尾空白已由
    // trim 处理（" x.png " → "x.png" 仍放行），段尾空格只会出现在段中。
    assert_eq!(GenerateImageTool::sanitize_rel("x.png."), None);
    assert_eq!(GenerateImageTool::sanitize_rel("x.png.."), None);
    assert_eq!(GenerateImageTool::sanitize_rel("..."), None);
    assert_eq!(GenerateImageTool::sanitize_rel("a. /b.png"), None);
    assert!(
        GenerateImageTool::sanitize_rel("mockups.dir/x.png").is_some(),
        "目录段含内部点合法不受影响"
    );
    assert_eq!(
        GenerateImageTool::sanitize_rel("my.image.v2.png"),
        Some(PathBuf::from("my.image.v2.png")),
        "内部点合法不受影响"
    );
    // 保留名全段（与 connectors/manifest.rs、skills/types.rs
    // 同类清单对齐——首版漏 com2-9/lpt2-9）。
    for r in ["com2", "com5", "com9", "lpt2", "lpt7", "lpt9"] {
        assert_eq!(
            GenerateImageTool::sanitize_rel(&format!("{r}.png")),
            None,
            "保留名 {r}.png 应拒绝"
        );
    }
}

// ---------------------------------------------------------------------------
// 注册闸 resolve_image_model 两态
// ---------------------------------------------------------------------------

fn cfg_with(entries: serde_json::Value, image_gen_model: Option<&str>) -> nemesis_config::Config {
    let mut raw = serde_json::json!({
        "model_list": entries,
        "tools": { "image_gen": { "model": image_gen_model } },
    });
    if image_gen_model.is_none() {
        raw["tools"]["image_gen"] = serde_json::json!({});
    }
    serde_json::from_value(raw).expect("测试 config 反序列化")
}

#[test]
fn resolve_prefers_unique_images_openai_entry() {
    let cfg = cfg_with(
        serde_json::json!([
            {"model_name": "chat", "model": "glm-5", "api_base": "http://a", "api_key": "k"},
            {"model_name": "img", "model": "dall-e", "api_base": "http://b/v1", "api_key": "k2", "protocol": "images-openai"}
        ]),
        None,
    );
    let (base, key, model) = resolve_image_model(&cfg).expect("唯一 images-openai 条目");
    assert_eq!(base, "http://b/v1");
    assert_eq!(key, "k2");
    assert_eq!(model, "dall-e");
}

#[test]
fn resolve_alias_and_reject_arms() {
    let img = serde_json::json!([
        {"model_name": "chat", "model": "glm-5", "api_base": "http://a", "api_key": "k"},
        {"model_name": "img-a", "model": "dall-e", "api_base": "http://a/v1", "api_key": "k", "protocol": "images-openai"},
        {"model_name": "img-b", "model": "flux", "api_base": "http://b/v1", "api_key": "k", "protocol": "images-openai"}
    ]);

    // 歧义（两条 images-openai 无别名）→ 诚实报错。
    let cfg = cfg_with(img.clone(), None);
    assert!(resolve_image_model(&cfg).unwrap_err().contains("歧义"));

    // 别名命中 → 精确取该条。
    let cfg = cfg_with(img.clone(), Some("img-b"));
    assert_eq!(resolve_image_model(&cfg).unwrap().2, "flux");

    // 别名不存在 → 诚实报错。
    let cfg = cfg_with(img.clone(), Some("nope"));
    assert!(resolve_image_model(&cfg).unwrap_err().contains("不存在"));

    // 别名指向非图像协议条目 → 诚实报错（工具只说 images/generations wire）。
    let cfg = cfg_with(img.clone(), Some("chat"));
    assert!(
        resolve_image_model(&cfg)
            .unwrap_err()
            .contains("images-openai")
    );

    // 无图像条目 → 诚实报错。
    let cfg = cfg_with(
        serde_json::json!([{"model_name": "chat", "model": "glm-5", "api_base": "http://a", "api_key": "k"}]),
        None,
    );
    assert!(
        resolve_image_model(&cfg)
            .unwrap_err()
            .contains("未配置图像模型")
    );

    // 缺 api_base → 诚实报错。
    let cfg = cfg_with(
        serde_json::json!([{"model_name": "img", "model": "dall-e", "api_key": "k", "protocol": "images-openai"}]),
        None,
    );
    assert!(resolve_image_model(&cfg).unwrap_err().contains("api_base"));
}

// --- 会话资产区（2026-11-12）：绑定会话产物落 home/images ---

// Windows-form helper（singleton_test_home）在 Linux nightly 编译期消失，
// 测试同形态标记。
#[cfg(windows)]
// 持 GLOBAL_STATE_LOCK 跨 await 是刻意的测试串行化（同 agents/tests.rs
// 纪律：全局态用例与 mock server await 窗口互斥）。
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn bound_session_lands_in_home_images() {
    let _g = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let home = crate::tests::singleton_test_home();
    let workspace = home.parent().unwrap().join("ws_imggen");
    std::fs::create_dir_all(&workspace).unwrap();

    // 绑定唯一会话键（meta 落沙箱 home 的 session_logs；home 持久目录）。
    let session_key = format!(
        "agent:main:session:imggen-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    nemesis_agent::session_home::assign_session_home(&workspace, &session_key)
        .expect("assign session home");

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/images/generations"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{"b64_json": TINY_PNG_B64}],
        })))
        .mount(&server)
        .await;
    let t = GenerateImageTool::new(
        format!("{}/v1", server.uri()),
        "sk-test".to_string(),
        "img-model".to_string(),
        30,
        workspace.clone(),
        workspace.clone(),
    );
    let ctx = RequestContext::new("test", "chat", "tester", &session_key);
    let out = t
        .execute(r#"{"prompt": "一只猫"}"#, &ctx)
        .await
        .expect("成功臂");
    let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
    let home_root =
        nemesis_agent::session_home::resolve_session_home(&workspace, &session_key).expect("bound");
    let written_root = home_root.join("images");
    let path = parsed["path"].as_str().unwrap();
    assert!(
        std::path::Path::new(path).starts_with(&written_root),
        "绑定会话产物必须落 home/images: {path}"
    );
    assert!(std::path::Path::new(path).is_file(), "产物落盘");
    assert!(
        !std::path::Path::new(path).starts_with(workspace.join("images")),
        "绑定会话产物不得落全局 images"
    );
}

// ---------------------------------------------------------------------------
// 5.2e AIGC 显式标识（批 3，compliance 态专属）
// ---------------------------------------------------------------------------

#[cfg(feature = "compliance")]
mod aigc_marking {
    use super::*;
    use crate::image_gen_tool::aigc;

    fn tiny_png() -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .decode(TINY_PNG_B64)
            .unwrap()
    }

    /// 块遍历器：返回 (type, data) 序列（不含签名）。
    fn walk_chunks(png: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut pos = 8;
        let mut out = Vec::new();
        while pos + 12 <= png.len() {
            let len =
                u32::from_be_bytes([png[pos], png[pos + 1], png[pos + 2], png[pos + 3]]) as usize;
            out.push((
                png[pos + 4..pos + 8].to_vec(),
                png[pos + 8..pos + 8 + len].to_vec(),
            ));
            pos += 12 + len;
        }
        out
    }

    #[test]
    fn crc32_known_vector() {
        // CRC-32/ISO-HDLC 标准检查值。
        assert_eq!(aigc::crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(aigc::crc32(b""), 0);
    }

    #[test]
    fn inject_text_chunk_structure_and_crc_valid() {
        let png = tiny_png();
        let marked = aigc::inject_text_chunk(&png).expect("合法 PNG 注入成功");
        assert!(marked.len() > png.len());

        // 签名保持；块序列 = IHDR..(原序列)..tEXt..IEND（tEXt 在 IEND 前）。
        assert_eq!(&marked[..8], b"\x89PNG\r\n\x1a\n");
        let chunks = walk_chunks(&marked);
        let last = chunks.last().unwrap();
        assert_eq!(last.0, b"IEND", "IEND 必须仍是末块");
        assert_eq!(last.1.len(), 0, "IEND 载荷必须为空");
        let text_idx = chunks
            .iter()
            .position(|(t, _)| t == b"tEXt")
            .expect("tEXt 块在场");
        assert!(text_idx < chunks.len() - 1, "tEXt 必须在 IEND 之前");

        // 原有块序与字节内容不被注入扰动（IHDR..IDAT..原样保留）。
        let original_chunks = walk_chunks(&png);
        assert_eq!(
            &chunks[..text_idx],
            &original_chunks[..text_idx],
            "注入点之前的块字节原样"
        );

        // tEXt 载荷 = keyword + NUL + text；CRC 与块内容一致（自洽复验）。
        let data = &chunks[text_idx].1;
        // tEXt 载荷 = keyword + NUL + text（[T]::split_once 尚未稳定，手拆）。
        let nul_at = data.iter().position(|&b| b == 0).expect("NUL 分隔符在场");
        let (kw, rest) = (&data[..nul_at], &data[nul_at + 1..]);
        assert_eq!(kw, aigc::KEYWORD);
        assert_eq!(rest, aigc::TEXT);

        // 重算 CRC：需要从 marked 里定位该块的 type+data 区段。
        let mut pos = 8;
        for (t, d) in &chunks {
            let type_and_data_end = pos + 8 + d.len();
            if t == b"tEXt" {
                let crc = u32::from_be_bytes([
                    marked[type_and_data_end],
                    marked[type_and_data_end + 1],
                    marked[type_and_data_end + 2],
                    marked[type_and_data_end + 3],
                ]);
                let mut buf = Vec::with_capacity(4 + d.len());
                buf.extend_from_slice(t);
                buf.extend_from_slice(d);
                assert_eq!(aigc::crc32(&buf), crc, "tEXt 块 CRC 必须自洽");
                break;
            }
            pos = type_and_data_end + 4;
        }
    }

    #[test]
    fn inject_text_chunk_rejects_non_png_and_malformed() {
        // 非 PNG（JPEG 魔数）。
        assert_eq!(aigc::inject_text_chunk(b"\xff\xd8\xff\xe0rest"), None);
        // 空载荷 / 过短。
        assert_eq!(aigc::inject_text_chunk(b""), None);
        assert_eq!(aigc::inject_text_chunk(b"\x89PNG\r\n\x1a\n"), None);
        // 签名正确但块长度越界（截断）。
        let mut truncated = tiny_png();
        truncated.truncate(truncated.len() - 4);
        assert_eq!(aigc::inject_text_chunk(&truncated), None);
        // 无 IEND：真实 PNG 去掉末块（12 字节 IEND 块）。
        let png = tiny_png();
        let mut no_iend = png.clone();
        no_iend.truncate(no_iend.len() - 12);
        assert_eq!(aigc::inject_text_chunk(&no_iend), None);
    }

    #[test]
    fn default_filename_prefixes_aigc() {
        let name = GenerateImageTool::default_filename("测试提示词");
        assert!(
            name.starts_with("aigc_img_") && name.ends_with(".png"),
            "compliance 态默认产物名必须带 aigc_ 前缀: {name}"
        );
    }

    #[tokio::test]
    async fn execute_marks_png_with_aigc_and_reports() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{"b64_json": TINY_PNG_B64}],
            })))
            .mount(&server)
            .await;
        let tmp = tempfile::tempdir().unwrap();
        let t = tool(&server.uri(), tmp.path());

        let out = t
            .execute(r#"{"prompt": "一只猫"}"#, &ctx())
            .await
            .expect("成功臂");
        let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["aigc_marked"], serde_json::json!(true));
        assert!(
            parsed["aigc_notice"]
                .as_str()
                .unwrap_or("")
                .contains("AIGC"),
            "文字提示通道必须携带显式标识文案"
        );

        // 文件名约定：aigc_img_ 前缀；文件字节含 AIGC tEXt 标记。
        let path = parsed["path"].as_str().unwrap();
        assert!(
            std::path::Path::new(path)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("aigc_img_"),
            "默认产物名带 aigc_ 前缀: {path}"
        );
        let bytes = std::fs::read(path).expect("产物落盘");
        let chunks = walk_chunks(&bytes);
        let text = chunks
            .iter()
            .find(|(t, _)| t == b"tEXt")
            .expect("落盘产物含 tEXt 标记");
        assert!(text.1.starts_with(b"AIGC\x00"), "keyword=AIGC + NUL");
    }

    #[tokio::test]
    async fn non_png_payload_skips_injection_but_reports_filename_channel() {
        // 端点回非 PNG（假 JPEG 魔数）——元数据标记诚实跳过
        // （aigc_marked=false），文件名/文字提示两通道仍生效，落盘照常。
        let fake_jpeg =
            base64::engine::general_purpose::STANDARD.encode(b"\xff\xd8\xff\xe0fake-jpeg-bytes");
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{"b64_json": fake_jpeg}],
            })))
            .mount(&server)
            .await;
        let tmp = tempfile::tempdir().unwrap();
        let t = tool(&server.uri(), tmp.path());

        let out = t
            .execute(r#"{"prompt": "一只猫"}"#, &ctx())
            .await
            .expect("成功臂");
        let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["aigc_marked"], serde_json::json!(false));
        let path = parsed["path"].as_str().unwrap();
        assert!(
            std::path::Path::new(path)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("aigc_img_"),
            "非 PNG 载荷文件名通道仍生效: {path}"
        );
        assert!(std::path::Path::new(path).is_file(), "产物落盘");
    }
}

use super::*;

#[test]
fn test_detect_media_types() {
    assert_eq!(detect_media_type("photo.png"), "image/png");
    assert_eq!(detect_media_type("photo.jpg"), "image/jpeg");
    assert_eq!(detect_media_type("photo.JPEG"), "image/jpeg");
    assert_eq!(detect_media_type("audio.mp3"), "audio/mpeg");
    assert_eq!(detect_media_type("audio.wav"), "audio/wav");
    assert_eq!(detect_media_type("video.mp4"), "video/mp4");
    assert_eq!(detect_media_type("data.json"), "application/json");
    assert_eq!(detect_media_type("unknown.xyz"), "application/octet-stream");
}

#[test]
fn test_type_checks() {
    assert!(is_image("image/png"));
    assert!(is_audio("audio/mpeg"));
    assert!(is_video("video/mp4"));
    assert!(!is_image("audio/mpeg"));
}

#[test]
fn test_is_audio_file() {
    assert!(is_audio_file("song.mp3", ""));
    assert!(is_audio_file("", "audio/mpeg"));
    assert!(is_audio_file("rec.ogg", "application/ogg"));
    assert!(!is_audio_file("photo.png", ""));
}

#[test]
fn test_sanitize_filename() {
    // Path traversal is stripped by file_name() extraction
    assert_eq!(sanitize_filename("../../../etc/passwd"), "passwd");
    assert_eq!(sanitize_filename("normal.txt"), "normal.txt");
    assert_eq!(sanitize_filename("path/to/file.txt"), "file.txt");
}

// ============================================================
// Additional tests for missing coverage
// ============================================================

#[test]
fn test_detect_media_types_all() {
    assert_eq!(detect_media_type("photo.png"), "image/png");
    assert_eq!(detect_media_type("photo.jpg"), "image/jpeg");
    assert_eq!(detect_media_type("photo.jpeg"), "image/jpeg");
    assert_eq!(detect_media_type("photo.gif"), "image/gif");
    assert_eq!(detect_media_type("photo.webp"), "image/webp");
    assert_eq!(detect_media_type("icon.svg"), "image/svg+xml");
    assert_eq!(detect_media_type("song.mp3"), "audio/mpeg");
    assert_eq!(detect_media_type("song.wav"), "audio/wav");
    assert_eq!(detect_media_type("song.ogg"), "audio/ogg");
    assert_eq!(detect_media_type("song.m4a"), "audio/mp4");
    assert_eq!(detect_media_type("song.flac"), "audio/flac");
    assert_eq!(detect_media_type("song.aac"), "audio/aac");
    assert_eq!(detect_media_type("song.wma"), "audio/x-ms-wma");
    assert_eq!(detect_media_type("video.mp4"), "video/mp4");
    assert_eq!(detect_media_type("video.webm"), "video/webm");
    assert_eq!(detect_media_type("doc.pdf"), "application/pdf");
    assert_eq!(detect_media_type("data.json"), "application/json");
    assert_eq!(detect_media_type("unknown.xyz"), "application/octet-stream");
}

#[test]
fn test_detect_media_type_case_insensitive() {
    assert_eq!(detect_media_type("photo.PNG"), "image/png");
    assert_eq!(detect_media_type("photo.JPG"), "image/jpeg");
    assert_eq!(detect_media_type("photo.Jpeg"), "image/jpeg");
    assert_eq!(detect_media_type("song.MP3"), "audio/mpeg");
}

#[test]
fn test_is_image_various() {
    assert!(is_image("image/png"));
    assert!(is_image("image/jpeg"));
    assert!(is_image("image/gif"));
    assert!(is_image("image/webp"));
    assert!(!is_image("audio/mpeg"));
    assert!(!is_image("video/mp4"));
    assert!(!is_image("application/json"));
}

#[test]
fn test_is_audio_various() {
    assert!(is_audio("audio/mpeg"));
    assert!(is_audio("audio/wav"));
    assert!(is_audio("audio/ogg"));
    assert!(!is_audio("image/png"));
    assert!(!is_audio("video/mp4"));
}

#[test]
fn test_is_video_various() {
    assert!(is_video("video/mp4"));
    assert!(is_video("video/webm"));
    assert!(!is_video("image/png"));
    assert!(!is_video("audio/mpeg"));
}

#[test]
fn test_is_audio_file_by_extension() {
    assert!(is_audio_file("song.mp3", ""));
    assert!(is_audio_file("song.wav", ""));
    assert!(is_audio_file("song.ogg", ""));
    assert!(is_audio_file("song.m4a", ""));
    assert!(is_audio_file("song.flac", ""));
    assert!(is_audio_file("song.aac", ""));
    assert!(is_audio_file("song.wma", ""));
    assert!(!is_audio_file("photo.png", ""));
    assert!(!is_audio_file("video.mp4", ""));
    assert!(!is_audio_file("doc.pdf", ""));
}

#[test]
fn test_is_audio_file_by_content_type() {
    assert!(is_audio_file("", "audio/mpeg"));
    assert!(is_audio_file("", "audio/wav"));
    assert!(is_audio_file("", "application/ogg"));
    assert!(is_audio_file("", "application/x-ogg"));
    assert!(!is_audio_file("", "image/png"));
    assert!(!is_audio_file("", "video/mp4"));
}

#[test]
fn test_is_audio_file_case_insensitive() {
    assert!(is_audio_file("song.MP3", ""));
    assert!(is_audio_file("", "Audio/MPEG"));
}

#[test]
fn test_sanitize_filename_removes_backslash() {
    assert_eq!(sanitize_filename("path\\to\\file.txt"), "file.txt");
}

#[test]
fn test_sanitize_filename_removes_double_dot() {
    assert_eq!(sanitize_filename("file..name.txt"), "filename.txt");
}

#[test]
fn test_sanitize_filename_no_extension() {
    assert_eq!(sanitize_filename("noextension"), "noextension");
}

#[test]
fn test_sanitize_filename_simple() {
    assert_eq!(sanitize_filename("simple.txt"), "simple.txt");
}

#[test]
fn test_detect_media_type_no_extension() {
    assert_eq!(detect_media_type("noextension"), "application/octet-stream");
}

#[test]
fn test_detect_media_type_empty() {
    assert_eq!(detect_media_type(""), "application/octet-stream");
}

#[test]
fn test_download_options_default() {
    let opts = DownloadOptions::default();
    assert_eq!(opts.timeout, Duration::from_secs(60));
    assert!(opts.extra_headers.is_empty());
    assert_eq!(opts.logger_prefix, "utils");
}

#[test]
fn test_download_options_custom() {
    let mut headers = HashMap::new();
    headers.insert("Authorization".to_string(), "Bearer token".to_string());
    let opts = DownloadOptions {
        timeout: Duration::from_secs(120),
        extra_headers: headers,
        logger_prefix: "test".to_string(),
    };
    assert_eq!(opts.timeout, Duration::from_secs(120));
    assert_eq!(opts.extra_headers.len(), 1);
    assert_eq!(opts.logger_prefix, "test");
}

#[test]
fn test_sanitize_filename_with_slashes() {
    assert_eq!(sanitize_filename("dir/subdir/file.txt"), "file.txt");
    assert_eq!(sanitize_filename("a/b"), "b");
}

#[test]
fn test_sanitize_filename_with_dots() {
    // Double dots are removed after file_name extraction
    assert_eq!(sanitize_filename("file..txt"), "filetxt");
}

#[test]
fn test_sanitize_filename_complex() {
    assert_eq!(sanitize_filename("../../../shell.php"), "shell.php");
    assert_eq!(
        sanitize_filename("normal-file_v2.txt"),
        "normal-file_v2.txt"
    );
}

#[test]
fn test_detect_media_type_various_unknowns() {
    assert_eq!(detect_media_type("file.tar.gz"), "application/octet-stream");
    assert_eq!(detect_media_type("file.zip"), "application/octet-stream");
    assert_eq!(detect_media_type("file.doc"), "application/octet-stream");
}

#[test]
fn test_is_audio_file_both_extension_and_content() {
    // Both extension and content type indicate audio
    assert!(is_audio_file("song.mp3", "audio/mpeg"));
    // Extension is audio, content type is not
    assert!(is_audio_file("song.mp3", "image/png"));
    // Extension is not audio, content type is audio
    assert!(is_audio_file("file.bin", "audio/wav"));
    // Neither is audio
    assert!(!is_audio_file("file.bin", "image/png"));
}

#[test]
fn test_is_audio_file_mixed_case_extension() {
    assert!(is_audio_file("song.Mp3", ""));
    assert!(is_audio_file("song.WAV", ""));
    assert!(is_audio_file("song.Ogg", ""));
}

#[test]
fn test_is_audio_file_mixed_case_content_type() {
    assert!(is_audio_file("", "Audio/MPEG"));
    assert!(is_audio_file("", "AUDIO/WAV"));
    assert!(is_audio_file("", "Application/Ogg"));
    assert!(is_audio_file("", "application/X-Ogg"));
}

#[test]
fn test_sanitize_filename_only_dots() {
    // file_name() on ".." returns "..", then replace("..", "") -> ""
    assert_eq!(sanitize_filename(".."), "");
}

#[test]
fn test_sanitize_filename_empty() {
    assert_eq!(sanitize_filename(""), "");
}

#[test]
fn test_sanitize_filename_with_special_chars() {
    // Characters that are safe but worth testing
    assert_eq!(sanitize_filename("file (1).txt"), "file (1).txt");
    assert_eq!(sanitize_filename("file@#$.txt"), "file@#$.txt");
}

#[test]
fn test_sanitize_filename_windows_path() {
    assert_eq!(sanitize_filename("C:\\Users\\test\\file.txt"), "file.txt");
}

#[test]
fn test_sanitize_filename_unix_path() {
    assert_eq!(sanitize_filename("/home/user/file.txt"), "file.txt");
}

#[test]
fn test_download_options_zero_timeout() {
    // Test that zero timeout is handled in download_file_with_opts
    // (we just verify the struct can be created with zero timeout)
    let opts = DownloadOptions {
        timeout: Duration::from_secs(0),
        extra_headers: HashMap::new(),
        logger_prefix: String::new(),
    };
    assert!(opts.timeout.is_zero());
    assert!(opts.logger_prefix.is_empty());
}

#[test]
fn test_download_options_with_headers() {
    let mut headers = HashMap::new();
    headers.insert("Authorization".to_string(), "Bearer token123".to_string());
    headers.insert("X-Custom".to_string(), "value".to_string());
    let opts = DownloadOptions {
        timeout: Duration::from_secs(30),
        extra_headers: headers,
        logger_prefix: "media".to_string(),
    };
    assert_eq!(opts.extra_headers.len(), 2);
    assert_eq!(
        opts.extra_headers.get("Authorization").unwrap(),
        "Bearer token123"
    );
}

#[test]
fn test_detect_media_type_dot_in_name() {
    assert_eq!(detect_media_type("my.file.name.jpg"), "image/jpeg");
    assert_eq!(
        detect_media_type("archive.tar.gz"),
        "application/octet-stream"
    );
}

#[test]
fn test_all_image_types() {
    assert!(is_image("image/png"));
    assert!(is_image("image/jpeg"));
    assert!(is_image("image/gif"));
    assert!(is_image("image/webp"));
    assert!(is_image("image/svg+xml"));
    assert!(is_image("image/bmp"));
    // Empty string
    assert!(!is_image(""));
    // Just prefix is enough
    assert!(is_image("image/"));
}

#[test]
fn test_all_audio_types() {
    assert!(is_audio("audio/mpeg"));
    assert!(is_audio("audio/wav"));
    assert!(is_audio("audio/ogg"));
    assert!(is_audio("audio/mp4"));
    assert!(is_audio("audio/flac"));
    assert!(is_audio("audio/"));
    assert!(!is_audio(""));
}

#[test]
fn test_all_video_types() {
    assert!(is_video("video/mp4"));
    assert!(is_video("video/webm"));
    assert!(is_video("video/"));
    assert!(!is_video(""));
}

#[tokio::test]
async fn test_download_file_bad_url() {
    let result = download_file(
        "http://127.0.0.1:1/nonexistent.txt",
        "test.txt",
        Duration::from_millis(100),
    )
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_download_file_with_opts_bad_url() {
    let result = download_file_with_opts(
        "http://127.0.0.1:1/file.txt",
        "test.txt",
        DownloadOptions::default(),
    )
    .await;
    assert!(result.is_empty());
}

#[tokio::test]
async fn test_download_file_simple_bad_url() {
    let result = download_file_simple("http://127.0.0.1:1/file.txt", "test.txt").await;
    assert!(result.is_empty());
}

#[tokio::test]
async fn test_download_file_with_opts_zero_timeout() {
    let opts = DownloadOptions {
        timeout: Duration::from_secs(0),
        extra_headers: HashMap::new(),
        logger_prefix: "test".to_string(),
    };
    // Zero timeout should be replaced with 60s default, but bad port will fail
    let result = download_file_with_opts("http://127.0.0.1:1/file.txt", "test.txt", opts).await;
    assert!(result.is_empty());
}

#[tokio::test]
async fn test_download_file_with_opts_empty_logger_prefix() {
    let opts = DownloadOptions {
        timeout: Duration::from_millis(100),
        extra_headers: HashMap::new(),
        logger_prefix: String::new(),
    };
    let result = download_file_with_opts("http://127.0.0.1:1/file.txt", "test.txt", opts).await;
    assert!(result.is_empty());
}

#[tokio::test]
async fn test_download_file_with_opts_extra_headers() {
    let mut headers = HashMap::new();
    headers.insert("X-Test".to_string(), "value".to_string());
    let opts = DownloadOptions {
        timeout: Duration::from_millis(100),
        extra_headers: headers,
        logger_prefix: "test".to_string(),
    };
    let result = download_file_with_opts("http://127.0.0.1:1/file.txt", "test.txt", opts).await;
    assert!(result.is_empty());
}

#[test]
fn test_sanitize_filename_null_char() {
    // Null bytes in filename
    assert_eq!(sanitize_filename("file\x00name.txt"), "file\x00name.txt");
}

#[test]
fn test_detect_media_type_bmp() {
    assert_eq!(detect_media_type("icon.bmp"), "application/octet-stream");
}

#[test]
fn test_download_options_clone() {
    let opts = DownloadOptions::default();
    let cloned = opts.clone();
    assert_eq!(opts.timeout, cloned.timeout);
    assert_eq!(opts.logger_prefix, cloned.logger_prefix);
}

// --- Additional coverage tests ---

#[test]
fn test_detect_media_type_empty_string() {
    assert_eq!(detect_media_type(""), "application/octet-stream");
}

#[test]
fn test_is_image_edge_cases() {
    assert!(is_image("image/anything"));
    assert!(!is_image("application/json"));
    assert!(!is_image("text/plain"));
}

#[test]
fn test_is_audio_edge_cases() {
    assert!(is_audio("audio/anything"));
    assert!(!is_audio("image/png"));
    assert!(!is_audio("video/mp4"));
}

#[test]
fn test_is_video_edge_cases() {
    assert!(is_video("video/anything"));
    assert!(!is_video("audio/mpeg"));
    assert!(!is_video("image/png"));
}

#[test]
fn test_is_audio_file_aac_extension() {
    assert!(is_audio_file("song.aac", ""));
}

#[test]
fn test_is_audio_file_wma_extension() {
    assert!(is_audio_file("song.wma", ""));
}

#[test]
fn test_is_audio_file_m4a_extension() {
    assert!(is_audio_file("song.m4a", ""));
}

#[test]
fn test_is_audio_file_flac_extension() {
    assert!(is_audio_file("song.flac", ""));
}

#[test]
fn test_is_audio_file_content_type_x_ogg() {
    assert!(is_audio_file("", "application/x-ogg"));
}

#[test]
fn test_sanitize_filename_forward_slash() {
    assert_eq!(sanitize_filename("path/to/file.txt"), "file.txt");
}

#[test]
fn test_sanitize_filename_backward_slash() {
    assert_eq!(sanitize_filename("path\\to\\file.txt"), "file.txt");
}

#[test]
fn test_sanitize_filename_double_dot() {
    assert_eq!(sanitize_filename("file..name.txt"), "filename.txt");
}

#[tokio::test]
async fn test_download_file_with_connection_refused() {
    let result = download_file(
        "http://127.0.0.1:1/nonexistent.txt",
        "test.txt",
        Duration::from_millis(100),
    )
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_download_file_with_opts_default_timeout() {
    // Test with default options but unreachable URL
    let opts = DownloadOptions::default();
    let result = download_file_with_opts("http://127.0.0.1:1/file.txt", "test.txt", opts).await;
    assert!(result.is_empty());
}

#[test]
fn test_download_options_default_values() {
    let opts = DownloadOptions::default();
    assert_eq!(opts.timeout, Duration::from_secs(60));
    assert!(opts.extra_headers.is_empty());
    assert_eq!(opts.logger_prefix, "utils");
}

#[test]
fn test_download_options_debug_format() {
    let opts = DownloadOptions::default();
    let debug_str = format!("{:?}", opts);
    assert!(debug_str.contains("DownloadOptions"));
    assert!(debug_str.contains("utils"));
}

#[test]
fn test_detect_media_type_all_image_formats() {
    assert_eq!(detect_media_type("a.png"), "image/png");
    assert_eq!(detect_media_type("a.jpg"), "image/jpeg");
    assert_eq!(detect_media_type("a.jpeg"), "image/jpeg");
    assert_eq!(detect_media_type("a.gif"), "image/gif");
    assert_eq!(detect_media_type("a.webp"), "image/webp");
    assert_eq!(detect_media_type("a.svg"), "image/svg+xml");
}

#[test]
fn test_detect_media_type_all_audio_formats() {
    assert_eq!(detect_media_type("a.mp3"), "audio/mpeg");
    assert_eq!(detect_media_type("a.wav"), "audio/wav");
    assert_eq!(detect_media_type("a.ogg"), "audio/ogg");
    assert_eq!(detect_media_type("a.m4a"), "audio/mp4");
    assert_eq!(detect_media_type("a.flac"), "audio/flac");
    assert_eq!(detect_media_type("a.aac"), "audio/aac");
    assert_eq!(detect_media_type("a.wma"), "audio/x-ms-wma");
}

#[test]
fn test_detect_media_type_video_formats() {
    assert_eq!(detect_media_type("a.mp4"), "video/mp4");
    assert_eq!(detect_media_type("a.webm"), "video/webm");
}

#[test]
fn test_detect_media_type_document_formats() {
    assert_eq!(detect_media_type("a.pdf"), "application/pdf");
    assert_eq!(detect_media_type("a.json"), "application/json");
}

#[test]
fn test_is_audio_file_by_extension_all() {
    assert!(is_audio_file("a.mp3", ""));
    assert!(is_audio_file("a.wav", ""));
    assert!(is_audio_file("a.ogg", ""));
    assert!(is_audio_file("a.m4a", ""));
    assert!(is_audio_file("a.flac", ""));
    assert!(is_audio_file("a.aac", ""));
    assert!(is_audio_file("a.wma", ""));
}

#[test]
fn test_is_audio_file_by_content_type_all() {
    assert!(is_audio_file("", "audio/mpeg"));
    assert!(is_audio_file("", "audio/wav"));
    assert!(is_audio_file("", "audio/ogg"));
    assert!(is_audio_file("", "application/ogg"));
    assert!(is_audio_file("", "application/x-ogg"));
}

#[test]
fn test_sanitize_filename_various_paths() {
    assert_eq!(sanitize_filename("/tmp/test.txt"), "test.txt");
    assert_eq!(sanitize_filename("C:\\Users\\test.txt"), "test.txt");
    assert_eq!(sanitize_filename("../secret.txt"), "secret.txt");
    assert_eq!(sanitize_filename("normal.txt"), "normal.txt");
}

#[tokio::test]
async fn test_download_file_invalid_url() {
    let result = download_file("not_a_url", "test.txt", Duration::from_secs(5)).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_download_file_simple_invalid_url() {
    let result = download_file_simple("http://127.0.0.1:1/nonexistent", "test.txt").await;
    assert!(result.is_empty());
}

#[tokio::test]
async fn test_download_file_with_opts_zero_timeout_custom_prefix() {
    let opts = DownloadOptions {
        timeout: Duration::ZERO,
        extra_headers: HashMap::new(),
        logger_prefix: "test".to_string(),
    };
    // Should use default 60s timeout
    let result = download_file_with_opts("http://127.0.0.1:1/file", "test.txt", opts).await;
    assert!(result.is_empty());
}

#[test]
fn test_download_options_with_custom_headers() {
    let mut headers = HashMap::new();
    headers.insert("Authorization".to_string(), "Bearer test".to_string());
    headers.insert("X-Custom".to_string(), "value".to_string());
    let opts = DownloadOptions {
        timeout: Duration::from_secs(30),
        extra_headers: headers,
        logger_prefix: "custom".to_string(),
    };
    assert_eq!(opts.extra_headers.len(), 2);
    assert_eq!(opts.logger_prefix, "custom");
}

// ---------------------------------------------------------------------------
// download_file / download_file_with_opts 网络路径（wiremock + 手搓假服务器）
// ---------------------------------------------------------------------------

use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// 启一个 wiremock 服务器，GET <uri>/file.bin 返回 200 + body。
/// 返回 server 句柄（保持存活）+ URL；wiremock 的 server 随句柄 drop 关闭。
async fn serve_ok_download(body: &'static str) -> (MockServer, String) {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/file.bin"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(&server)
        .await;
    let url = format!("{}/file.bin", server.uri());
    (server, url)
}

/// 手搓一次性 HTTP 服务器：声明 Content-Length: 100 但只发少量 body 字节
/// 就关闭连接 → 客户端 resp.bytes() 解码 body 时确定性报错。
async fn spawn_truncated_body_server() -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = vec![0u8; 2048];
            // 读一次请求（客户端立即发送；超时兜底防挂死）
            let _ = tokio::time::timeout(Duration::from_secs(5), sock.read(&mut buf)).await;
            let resp = "HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\nshort";
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });
    format!("http://{}/file.bin", addr)
}

#[tokio::test]
async fn test_download_file_success_writes_local_file() {
    let (_server, url) = serve_ok_download("payload-bytes").await;
    let local = download_file(&url, "hello bin.txt", Duration::from_secs(10))
        .await
        .unwrap();
    assert!(local.ends_with("hello bin.txt"), "path: {local}");
    let content = std::fs::read_to_string(&local).unwrap();
    assert_eq!(content, "payload-bytes");
}

#[tokio::test]
async fn test_download_file_http_error_status() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/missing"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let err = download_file(
        &format!("{}/missing", server.uri()),
        "f.txt",
        Duration::from_secs(10),
    )
    .await
    .unwrap_err();
    assert!(err.contains("HTTP 404"), "{err}");
}

#[tokio::test]
async fn test_download_file_truncated_body_errors() {
    let url = spawn_truncated_body_server().await;
    let err = download_file(&url, "t.bin", Duration::from_secs(10))
        .await
        .unwrap_err();
    assert!(err.contains("read body"), "{err}");
}

#[tokio::test]
async fn test_download_file_with_opts_success_applies_headers_and_prefix() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl.bin"))
        .and(header("Authorization", "Bearer tok123"))
        .respond_with(ResponseTemplate::new(200).set_body_string("opt-body"))
        .mount(&server)
        .await;

    let mut headers = HashMap::new();
    headers.insert("Authorization".to_string(), "Bearer tok123".to_string());
    let opts = DownloadOptions {
        timeout: Duration::from_secs(10),
        extra_headers: headers,
        logger_prefix: "media-test".to_string(),
    };
    let local = download_file_with_opts(&format!("{}/dl.bin", server.uri()), "opt.txt", opts).await;
    assert!(!local.is_empty(), "download should succeed");
    assert_eq!(std::fs::read_to_string(&local).unwrap(), "opt-body");
    // 带 header 匹配器的 mock 确实被命中（证明 extra_headers 已随请求发送）
    server.verify().await;
}

#[tokio::test]
async fn test_download_file_with_opts_http_error_status_returns_empty() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/denied"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;
    let local = download_file_with_opts(
        &format!("{}/denied", server.uri()),
        "d.txt",
        DownloadOptions::default(),
    )
    .await;
    assert!(local.is_empty());
}

#[tokio::test]
async fn test_download_file_with_opts_truncated_body_returns_empty() {
    let url = spawn_truncated_body_server().await;
    let local = download_file_with_opts(&url, "t.bin", DownloadOptions::default()).await;
    assert!(local.is_empty());
}

// ---------------------------------------------------------------------------
// coverage batch: download_file_with_opts error arms
// (non-200 lazy `status` field at 204, media-dir mkdir failure at 221-222,
// write failure at 230-231). The tracing field arguments only evaluate under
// an enabled subscriber, hence the thread-local sink subscriber.
// ---------------------------------------------------------------------------

fn s1_subscriber() -> impl tracing::Subscriber + Send + Sync + 'static {
    // TRACE sink to /dev/null: only exists to make tracing evaluate event
    // field arguments. Thread-local via with_default, no global state.
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(std::io::sink)
        .finish()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_s1_download_with_opts_non_200_status_field() {
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
        .mount(&server)
        .await;

    let handle = tokio::runtime::Handle::current();
    let url = format!("{}/file.txt", server.uri());
    let out = tokio::task::block_in_place(|| {
        tracing::subscriber::with_default(s1_subscriber(), || {
            handle.block_on(download_file_with_opts(
                &url,
                "a.txt",
                DownloadOptions {
                    timeout: Duration::from_secs(5),
                    ..Default::default()
                },
            ))
        })
    });
    assert_eq!(out, "");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_s1_download_with_opts_mkdir_failure() {
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("payload"))
        .mount(&server)
        .await;

    // mkdir 失败路径：传入的落盘目录路径本身被 FILE 占用 →
    // create_dir_all EEXIST → tracing::error! + return ""。经
    // download_file_with_opts_in 显式传目录，不再改进程级 TMP/TEMP/
    // TMPDIR——env 变更是进程全局，libtest 进程内并行下其他线程读
    // temp_dir() 会拼出撞车路径（CI coverage 腿实录：
    // test_download_under_cap_success_writes_body 撞
    // "mkdir: File exists (os error 17)"）。
    let tmp = tempfile::tempdir().unwrap();
    let media_dir = tmp.path().join("media_target");
    std::fs::write(&media_dir, b"not a dir").unwrap();

    let handle = tokio::runtime::Handle::current();
    let url = format!("{}/file.txt", server.uri());
    let out = tokio::task::block_in_place(|| {
        tracing::subscriber::with_default(s1_subscriber(), || {
            handle.block_on(download_file_with_opts_in(
                &url,
                "a.txt",
                DownloadOptions {
                    timeout: Duration::from_secs(5),
                    ..Default::default()
                },
                &media_dir,
            ))
        })
    });

    assert_eq!(out, "");
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_s1_download_with_opts_write_failure_nul_filename() {
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("payload"))
        .mount(&server)
        .await;

    // sanitize_filename keeps the NUL byte (see test_sanitize_filename_null_char),
    // so the sanitized local path contains \x00 → fs::write fails with an
    // invalid-input error on every platform (lines 230-231).
    let handle = tokio::runtime::Handle::current();
    let url = format!("{}/file.txt", server.uri());
    let out = tokio::task::block_in_place(|| {
        tracing::subscriber::with_default(s1_subscriber(), || {
            handle.block_on(download_file_with_opts(
                &url,
                "bad\0name.txt",
                DownloadOptions {
                    timeout: Duration::from_secs(5),
                    ..Default::default()
                },
            ))
        })
    });
    assert_eq!(out, "");
}

// ============================================================
// BUG-20261128-030 回归锁：下载内核带帽读体 + 不跨主机跟随重定向
// （经 download_file_inner 测试缝直测：max_bytes 显式传入，小帽实跑
// 帽闸，避免 300MB 流量测试；公开入口恒 MAX_MEDIA_DOWNLOAD_BYTES）
// ============================================================

#[tokio::test]
async fn test_download_over_cap_fails_midread_with_limit_error() {
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let big = "x".repeat(100_000);
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string(big))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let err = download_file_inner(
        &format!("{}/f.bin", server.uri()),
        "f.bin",
        Duration::from_secs(5),
        &HashMap::new(),
        1024, // 测试缝小帽
        dir.path(),
    )
    .await
    .expect_err("超帽必须中途断开报错（旧实现 resp.bytes() 无帽全量读入）");
    assert!(
        err.contains("exceeds limit"),
        "错误必须是读体帽形态（http_cap 单一真相源消息），实际: {err}"
    );
}

#[tokio::test]
async fn test_download_under_cap_success_writes_body() {
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("media-bytes"))
        .mount(&server)
        .await;

    // 显式独立目录：不读进程 env（曾有并行测试改 TMPDIR 的窗口撞
    // "mkdir: File exists" —— EEXIST 实录后统一收口显式传目录）。
    let dir = tempfile::tempdir().unwrap();
    let path = download_file_inner(
        &format!("{}/f.bin", server.uri()),
        "f.bin",
        Duration::from_secs(5),
        &HashMap::new(),
        MAX_MEDIA_DOWNLOAD_BYTES,
        dir.path(),
    )
    .await
    .expect("帽内正常下载应成功");
    let content = std::fs::read_to_string(&path).expect("落盘文件可读");
    assert_eq!(content, "media-bytes");
}

#[tokio::test]
async fn test_download_cross_host_redirect_is_stopped_not_followed() {
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    // 两台独立 MockServer = 两个 origin（host 同、端口不同——origin 键含
    // 端口，跨端口即跨源）。目标主机若被跟随会拿到 200/leaked，旧实现
    // （reqwest 默认策略，跨主机只剥标准四头，Authorization 类自定义凭据
    // 头原样随 302 流出）此处会成功——Err("HTTP 302") 即判别性断言。
    let target = MockServer::start().await;
    Mock::given(path("/stolen"))
        .respond_with(ResponseTemplate::new(200).set_body_string("leaked"))
        .mount(&target)
        .await;

    let origin = MockServer::start().await;
    Mock::given(path("/f"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("Location", format!("{}/stolen", target.uri())),
        )
        .mount(&origin)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let err = download_file_inner(
        &format!("{}/f", origin.uri()),
        "f.bin",
        Duration::from_secs(5),
        &HashMap::new(),
        MAX_MEDIA_DOWNLOAD_BYTES,
        dir.path(),
    )
    .await
    .expect_err("跨主机 302 必须终停（凭据头不流向第三方主机）");
    // stop() 透传：302 即最终响应 → 非 2xx → Err("HTTP 302 ...")。
    assert!(err.contains("HTTP 302"), "实际: {err}");
}

#[tokio::test]
async fn test_download_same_host_redirect_still_follows() {
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    // 同源重定向保留（CDN/网关合规场景不断链）。
    let origin = MockServer::start().await;
    Mock::given(path("/a"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("Location", format!("{}/b", origin.uri())),
        )
        .mount(&origin)
        .await;
    Mock::given(path("/b"))
        .respond_with(ResponseTemplate::new(200).set_body_string("final"))
        .mount(&origin)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let path = download_file_inner(
        &format!("{}/a", origin.uri()),
        "f.bin",
        Duration::from_secs(5),
        &HashMap::new(),
        MAX_MEDIA_DOWNLOAD_BYTES,
        dir.path(),
    )
    .await
    .expect("同源 302 应跟随到最终 200");
    let content = std::fs::read_to_string(&path).expect("落盘文件可读");
    assert_eq!(content, "final");
}

/// BUG-20261212-068：文件名 Windows 落盘口径对齐——尾随空格/点被 Win32
/// 落盘静默剥除（返回路径带幻影尾字符 → 消费方 ENOENT）；`:` 中和（NTFS
/// 写成 ADS 主流不可见 / FAT 与网络共享直接拒绝）。正常名逐字节不变。
#[test]
fn sanitize_filename_windows_disk_alignment() {
    // 尾随空格/点修剪
    assert_eq!(sanitize_filename("report.pdf "), "report.pdf");
    assert_eq!(sanitize_filename("report.pdf.."), "report.pdf");
    // 冒号中和（ADS 面）
    assert_eq!(sanitize_filename("x.txt:stream"), "x.txt_stream");
    // 路径穿越与斜杠既有语义不回退
    assert_eq!(sanitize_filename("a/b.txt"), "b.txt"); // file_name 末段提取
    assert_eq!(sanitize_filename("../../evil.txt"), "evil.txt");
    // 正常名逐字节不变
    assert_eq!(
        sanitize_filename("voice-sample-01.mp3"),
        "voice-sample-01.mp3"
    );
    // 冒号+点混合形态修剪后非空（下游可安全落盘；纯破坏字符退化形态
    // 如 ".." / "" 维持既有空串契约，见 test_sanitize_filename_*）
    assert!(!sanitize_filename("..:..").is_empty());
}

//! Tests for `model`（覆盖率冲刺，2026-08-26）。
//!
//! 覆盖面：
//! - `ensure_*_model` 五个函数的本地命中 / auto_download 关 / 无 source 三分支
//!   （temp 目录造文件布局夹具，不碰网络）。
//! - `check_model_files` / `build_url` 纯函数。
//! - 下载机械（`download_model_files` / `download_file_resume` / `stream_to_file` /
//!   `get_remote_size`）—— 用本地 wiremock 假镜像（127.0.0.1，非真网络）：
//!   全量下载 / 已存在跳过 / 续传完整直接改名 / Range 206 续传 / 服务端不支持
//!   Range 回退全量 / HTTP 错误 bail / direct URL 覆盖 / 子目录文件建父目录 /
//!   进度回调（thread-local，必须在下载线程上 set）。
//!
//! 两个工程约束：
//! 1. reqwest::blocking 不能进 tokio 上下文 → 下载放独立 std 线程，结果经
//!    tokio oneshot 送回；等待用 `.await`（不能用 rx.recv 阻塞——那会卡死
//!    current_thread runtime，wiremock server 就没人驱动了）。
//! 2. 测试手动建 current_thread runtime 挂 block_on，server 与 await 同一驱动。

use super::*;
use crate::config::{ModelFile, ModelSource};
use std::sync::{Arc, Mutex};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

fn source_with(category: &str, name: &str, repo: &str, locals: &[&str]) -> ModelSource {
    ModelSource {
        name: name.to_string(),
        category: category.to_string(),
        repo: repo.to_string(),
        description: String::new(),
        files: locals
            .iter()
            .map(|l| ModelFile {
                local: l.to_string(),
                remote: l.to_string(),
                url: String::new(),
            })
            .collect(),
    }
}

fn cfg_with_model_dir(tmp: &Path, sources: Vec<ModelSource>) -> AppConfig {
    let mut cfg = AppConfig::default();
    cfg.base_dir = tmp.to_path_buf();
    cfg.models.dir = "./data".to_string();
    cfg.models.sources = sources;
    cfg
}

/// 在独立 std 线程上执行阻塞下载（reqwest::blocking 不能进 tokio 上下文），
/// 结果经 oneshot 回送；调用侧 `.await`（保持 runtime 被驱动，wiremock 才能响应）。
async fn run_blocking<T, F>(f: F) -> T
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    match rx.await {
        Ok(v) => v,
        Err(_) => panic!("download thread panicked before sending result"),
    }
}

fn files(local: &str, remote: &str) -> Vec<ModelFile> {
    vec![ModelFile {
        local: local.to_string(),
        remote: remote.to_string(),
        url: String::new(),
    }]
}

/// 多文件变体（install-by-name 测试用：单文件列表验不出半截下载）
fn files2(a: &str, b: &str) -> Vec<ModelFile> {
    vec![
        ModelFile {
            local: a.to_string(),
            remote: a.to_string(),
            url: String::new(),
        },
        ModelFile {
            local: b.to_string(),
            remote: b.to_string(),
            url: String::new(),
        },
    ]
}

/// 手动 current_thread runtime 上跑整个 async 测试体。
fn with_runtime<F, Fut>(f: F)
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    rt.block_on(f());
}

// ---------------------------------------------------------------------------
// check_model_files / build_url 纯函数
// ---------------------------------------------------------------------------

#[test]
fn check_model_files_missing_dir_is_false() {
    assert!(!check_model_files(
        Path::new("Z:/definitely/not/here"),
        &[("a.onnx", "a.onnx")]
    ));
}

#[test]
fn check_model_files_partial_files_is_false_all_required() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.onnx"), b"x").unwrap();
    // b.onnx 缺失 → all() = false
    assert!(!check_model_files(
        tmp.path(),
        &[("a.onnx", "a.onnx"), ("b.onnx", "b.onnx")]
    ));
}

#[test]
fn check_model_files_all_present_is_true() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.onnx"), b"x").unwrap();
    std::fs::create_dir_all(tmp.path().join("sub")).unwrap();
    std::fs::write(tmp.path().join("sub").join("b.onnx"), b"y").unwrap();
    assert!(check_model_files(
        tmp.path(),
        &[("a.onnx", "a.onnx"), ("sub/b.onnx", "b.onnx")]
    ));
}

#[test]
fn check_model_files_empty_list_on_existing_dir_is_true() {
    // 空期望列表 vacuously true（调用方先判 is_empty，这里钉语义）
    let tmp = tempfile::tempdir().unwrap();
    assert!(check_model_files(tmp.path(), &[]));
}

#[test]
fn build_url_trims_trailing_slash_and_joins() {
    assert_eq!(
        build_url("https://hf-mirror.com/", "user/repo", "model.onnx"),
        "https://hf-mirror.com/user/repo/resolve/main/model.onnx"
    );
    assert_eq!(
        build_url("https://hf-mirror.com//", "r", "f"),
        "https://hf-mirror.com/r/resolve/main/f"
    );
}

// ---------------------------------------------------------------------------
// ensure_stt_model / ensure_vad_model / ensure_tts_model / ensure_punct_model /
// ensure_speaker_model —— 三分支（本地命中 / 禁下载 / 无 source）
// ---------------------------------------------------------------------------

#[test]
fn ensure_stt_model_local_files_hit_returns_dir_without_network() {
    crate::test_util::ensure_global_subscriber();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("data").join("stt").join("sensevoice-small");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("model_sherpa.onnx"), b"m").unwrap();
    std::fs::write(dir.join("tokens.txt"), b"t").unwrap();

    let cfg = cfg_with_model_dir(
        tmp.path(),
        vec![source_with(
            "stt",
            "sensevoice-small",
            "user/sv",
            &["model_sherpa.onnx", "tokens.txt"],
        )],
    );
    let got = ensure_stt_model(&cfg).unwrap();
    assert_eq!(got, dir);
}

#[test]
fn ensure_stt_model_auto_download_disabled_bails() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = cfg_with_model_dir(
        tmp.path(),
        vec![source_with(
            "stt",
            "sensevoice-small",
            "user/sv",
            &["model_sherpa.onnx"],
        )],
    );
    cfg.models.auto_download = false;

    let err = format!("{:#}", ensure_stt_model(&cfg).unwrap_err());
    assert!(err.contains("auto_download is disabled"), "{err}");
    assert!(err.contains("sensevoice-small"), "{err}");
}

#[test]
fn ensure_stt_model_no_source_bails_even_with_autodownload() {
    let tmp = tempfile::tempdir().unwrap();
    // sources 为空 → files 为空 → check 不通过 → context 失败
    let cfg = cfg_with_model_dir(tmp.path(), vec![]);
    let err = format!("{:#}", ensure_stt_model(&cfg).unwrap_err());
    assert!(
        err.contains("not found in config [models.sources]"),
        "{err}"
    );
}

#[test]
fn ensure_vad_model_local_files_hit_returns_first_file_path() {
    crate::test_util::ensure_global_subscriber(); // 122 行 info! 参数求值需 subscriber
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("data").join("vad").join("silero_vad");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("silero_vad.onnx"), b"v").unwrap();

    let cfg = cfg_with_model_dir(
        tmp.path(),
        vec![source_with(
            "vad",
            "silero_vad",
            "user/vad",
            &["silero_vad.onnx"],
        )],
    );
    let got = ensure_vad_model(&cfg).unwrap();
    // VAD 返回的是模型**文件**路径（不是目录）
    assert_eq!(got, dir.join("silero_vad.onnx"));
}

#[test]
fn ensure_vad_model_auto_download_disabled_bails() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = cfg_with_model_dir(tmp.path(), vec![]);
    cfg.models.auto_download = false;
    let err = format!("{:#}", ensure_vad_model(&cfg).unwrap_err());
    assert!(err.contains("auto_download is disabled"), "{err}");
}

#[test]
fn ensure_vad_model_empty_files_source_bails_not_panics() {
    // `files = []` 是合法 TOML（serde 不拒），本地命中检查
    // 被跳过、auto_download 开启时走到下载后的 `source.files[0]` 裸索引 ——
    // 修复前 panic（index out of bounds）。同文件 `model_source_installed`
    // 对空 files 判「未安装」，此处应诚实 bail 而非 panic。
    crate::test_util::ensure_global_subscriber();
    let tmp = tempfile::tempdir().unwrap();
    let cfg = cfg_with_model_dir(
        tmp.path(),
        vec![source_with("vad", "silero_vad", "user/vad", &[])],
    );
    let err = format!("{:#}", ensure_vad_model(&cfg).unwrap_err());
    assert!(err.contains("no files"), "{err}");
}

/// `files = []` 源在 auto_download 开启时零跑下载后无条件
/// `Ok(dir)`——Ready 假成功（目录恒空，下游装载必炸且伪装成已就绪）。五个
/// ensure 兄弟（stt/tts/punct/speaker/stt_stream）统一诚实 bail，判据对齐
/// `model_source_installed`（空 files = 无法验证 = 未安装）。修复前这些测试
/// 走到 `unwrap_err()` 即 panic（Ok(..) unwrap_err）。
macro_rules! empty_files_bail_test {
    ($fn_name:ident, $ensure:expr, $category:expr, $model_name:expr) => {
        #[test]
        fn $fn_name() {
            let tmp = tempfile::tempdir().unwrap();
            let mut cfg = cfg_with_model_dir(tmp.path(), vec![]);
            let name = $model_name(&cfg).to_string();
            cfg.models.sources = vec![source_with($category, &name, "user/model", &[])];
            let err = format!("{:#}", ($ensure)(&cfg).unwrap_err());
            assert!(err.contains("no files"), "{err}");
        }
    };
}
empty_files_bail_test!(
    ensure_stt_model_empty_files_source_bails,
    ensure_stt_model,
    "stt",
    |c: &AppConfig| c.stt.model_name.clone()
);
empty_files_bail_test!(
    ensure_tts_model_empty_files_source_bails,
    ensure_tts_model,
    "tts",
    |c: &AppConfig| c.tts.model_name.clone()
);
empty_files_bail_test!(
    ensure_punct_model_empty_files_source_bails,
    ensure_punct_model,
    "punct",
    |c: &AppConfig| c.punct.model_name.clone()
);
empty_files_bail_test!(
    ensure_speaker_model_empty_files_source_bails,
    ensure_speaker_model,
    "speaker",
    |c: &AppConfig| c.speaker.model_name.clone()
);
empty_files_bail_test!(
    ensure_stt_stream_model_empty_files_source_bails,
    ensure_stt_stream_model,
    "stt_stream",
    |c: &AppConfig| c.stt_stream.model_name.clone()
);

#[test]
fn ensure_tts_model_local_files_hit_returns_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("data").join("tts").join("kokoro");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("model.onnx"), b"m").unwrap();

    let mut cfg = cfg_with_model_dir(
        tmp.path(),
        vec![source_with("tts", "kokoro", "user/k", &["model.onnx"])],
    );
    cfg.tts.model_name = "kokoro".to_string();
    assert_eq!(ensure_tts_model(&cfg).unwrap(), dir);
}

#[test]
fn ensure_tts_model_auto_download_disabled_bails() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = cfg_with_model_dir(tmp.path(), vec![]);
    cfg.models.auto_download = false;
    let err = format!("{:#}", ensure_tts_model(&cfg).unwrap_err());
    assert!(err.contains("auto_download is disabled"), "{err}");
}

#[test]
fn ensure_punct_model_local_files_hit_returns_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp
        .path()
        .join("data")
        .join("punct")
        .join("ct-transformer-zh-en");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("model.onnx"), b"p").unwrap();

    let cfg = cfg_with_model_dir(
        tmp.path(),
        vec![source_with(
            "punct",
            "ct-transformer-zh-en",
            "user/p",
            &["model.onnx"],
        )],
    );
    assert_eq!(ensure_punct_model(&cfg).unwrap(), dir);
}

#[test]
fn ensure_punct_model_no_source_bails() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = cfg_with_model_dir(tmp.path(), vec![]);
    let err = format!("{:#}", ensure_punct_model(&cfg).unwrap_err());
    assert!(
        err.contains("not found in config [models.sources]"),
        "{err}"
    );
}

#[test]
fn ensure_speaker_model_local_files_hit_returns_dir() {
    crate::test_util::ensure_global_subscriber(); // 259 行 info! 参数求值需 subscriber
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("data").join("speaker").join("3dspeaker");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("campplus.onnx"), b"s").unwrap();

    let mut cfg = cfg_with_model_dir(
        tmp.path(),
        vec![source_with(
            "speaker",
            "3dspeaker",
            "user/sp",
            &["campplus.onnx"],
        )],
    );
    cfg.speaker.model_name = "3dspeaker".to_string();
    assert_eq!(ensure_speaker_model(&cfg).unwrap(), dir);
}

#[test]
fn ensure_speaker_model_auto_download_disabled_bails() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = cfg_with_model_dir(tmp.path(), vec![]);
    cfg.models.auto_download = false;
    let err = format!("{:#}", ensure_speaker_model(&cfg).unwrap_err());
    assert!(err.contains("auto_download is disabled"), "{err}");
}

#[test]
fn ensure_speaker_model_no_source_bails_even_with_autodownload() {
    // 274 行：sources 为空（auto_download 开着）→ context bail
    let tmp = tempfile::tempdir().unwrap();
    let cfg = cfg_with_model_dir(tmp.path(), vec![]);
    let err = format!("{:#}", ensure_speaker_model(&cfg).unwrap_err());
    assert!(
        err.contains("not found in config [models.sources]"),
        "{err}"
    );
}

// ---------------------------------------------------------------------------
// 下载机械 —— wiremock 本地假镜像（127.0.0.1，非真网络）
// ---------------------------------------------------------------------------

#[test]
fn download_model_files_full_download_writes_final_file_and_clears_part() {
    with_runtime(|| async {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/repo/resolve/main/model.onnx"))
            .respond_with(ResponseTemplate::new(200).set_body_string("MODEL-BYTES"))
            .mount(&server)
            .await;
        // HEAD 未匹配 → 404 → get_remote_size = None（走无 total 的进度分支）

        let server_uri = server.uri();
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("stt").join("m");
        let target_check = target.clone();
        let f = files("model.onnx", "model.onnx");
        run_blocking(move || download_model_files(&server_uri, "m", "repo", &f, &target, ""))
            .await
            .unwrap();

        let final_file = target_check.join("model.onnx");
        assert_eq!(std::fs::read(&final_file).unwrap(), b"MODEL-BYTES");
        // .part 成功后必须改名清掉
        assert!(!target_check.join("model.onnx.part").exists());
    });
}

#[test]
fn download_model_files_existing_nonempty_final_file_is_skipped_without_http() {
    with_runtime(|| async {
        // 不挂任何 mock：若代码发请求 → 404 → 下载失败 → 测试失败
        let server = MockServer::start().await;
        let server_uri = server.uri();

        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("stt").join("m");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("model.onnx"), b"ALREADY-THERE").unwrap();
        let target_check = target.clone();

        let f = files("model.onnx", "model.onnx");
        run_blocking(move || download_model_files(&server_uri, "m", "repo", &f, &target, ""))
            .await
            .unwrap();

        assert_eq!(
            std::fs::read(target_check.join("model.onnx")).unwrap(),
            b"ALREADY-THERE"
        );
    });
}

#[test]
fn download_model_files_creates_parent_dirs_for_subdir_files() {
    with_runtime(|| async {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/repo/resolve/main/dict/a.txt"))
            .respond_with(ResponseTemplate::new(200).set_body_string("DICT-A"))
            .mount(&server)
            .await;

        let server_uri = server.uri();
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("stt").join("m");
        let target_check = target.clone();
        let f = files("dict/a.txt", "dict/a.txt");
        run_blocking(move || download_model_files(&server_uri, "m", "repo", &f, &target, ""))
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(target_check.join("dict").join("a.txt")).unwrap(),
            b"DICT-A"
        );
    });
}

#[test]
fn download_model_files_http_error_bails_with_status() {
    with_runtime(|| async {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/repo/resolve/main/missing.onnx"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        let server_uri = server.uri();
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("stt").join("m");
        let f = files("missing.onnx", "missing.onnx");
        let res =
            run_blocking(move || download_model_files(&server_uri, "m", "repo", &f, &target, ""))
                .await;
        let err = format!("{:#}", res.unwrap_err());
        assert!(err.contains("HTTP 404"), "{err}");
    });
}

#[test]
fn download_model_files_direct_url_overrides_mirror() {
    with_runtime(|| async {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/direct/absolute/model.onnx"))
            .respond_with(ResponseTemplate::new(200).set_body_string("DIRECT"))
            .mount(&server)
            .await;

        let server_uri = server.uri();
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("stt").join("m");
        let url = format!("{server_uri}/direct/absolute/model.onnx");
        let target_check = target.clone();
        run_blocking(move || {
            let f = vec![ModelFile {
                local: "model.onnx".to_string(),
                remote: "unused-remote.onnx".to_string(),
                url,
            }];
            // repo 留空 → source 标签走 "direct URL" 分支
            download_model_files(&server_uri, "m", "", &f, &target, "")
        })
        .await
        .unwrap();
        assert_eq!(
            std::fs::read(target_check.join("model.onnx")).unwrap(),
            b"DIRECT"
        );
    });
}

#[test]
fn download_file_resume_complete_part_is_renamed_without_get() {
    with_runtime(|| async {
        let server = MockServer::start().await;
        Mock::given(method("HEAD"))
            .and(path("/repo/resolve/main/model.onnx"))
            .respond_with(ResponseTemplate::new(200).insert_header("content-length", "4"))
            .mount(&server)
            .await;
        // 不挂 GET mock：若走了 GET → 404 → bail → 测试失败

        let server_uri = server.uri();
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("final.onnx");
        let part = tmp.path().join("final.onnx.part");
        std::fs::write(&part, b"ABCD").unwrap(); // 与远端等长 → 已完整
        let target_check = target.clone();
        let part_check = part.clone();

        run_blocking(move || {
            let client = reqwest::blocking::Client::new();
            download_file_resume(
                &client,
                &format!("{server_uri}/repo/resolve/main/model.onnx"),
                &target,
                &part,
                "final.onnx",
            )
        })
        .await
        .unwrap();
        assert_eq!(std::fs::read(&target_check).unwrap(), b"ABCD");
        assert!(!part_check.exists());
    });
}

#[test]
fn download_file_resume_partial_gets_206_and_appends() {
    with_runtime(|| async {
        let server = MockServer::start().await;
        Mock::given(method("HEAD"))
            .and(path("/repo/resolve/main/model.onnx"))
            .respond_with(ResponseTemplate::new(200).insert_header("content-length", "4"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/repo/resolve/main/model.onnx"))
            .and(wiremock::matchers::header("Range", "bytes=2-"))
            .respond_with(ResponseTemplate::new(206).set_body_string("CD"))
            .mount(&server)
            .await;

        let server_uri = server.uri();
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("final.onnx");
        let part = tmp.path().join("final.onnx.part");
        std::fs::write(&part, b"AB").unwrap(); // 已有 2 字节
        let target_check = target.clone();

        crate::test_util::ensure_global_subscriber(); // 433 行续传 info! 参数求值
        run_blocking(move || {
            let client = reqwest::blocking::Client::new();
            download_file_resume(
                &client,
                &format!("{server_uri}/repo/resolve/main/model.onnx"),
                &target,
                &part,
                "final.onnx",
            )
        })
        .await
        .unwrap();
        assert_eq!(std::fs::read(&target_check).unwrap(), b"ABCD");
    });
}

#[test]
fn download_file_resume_server_ignores_range_falls_back_to_full() {
    with_runtime(|| async {
        let server = MockServer::start().await;
        // HEAD 404 → total None；GET（带不带 Range 都 200 全量）→ 非 206 → 全量重下
        Mock::given(method("GET"))
            .and(path("/repo/resolve/main/model.onnx"))
            .respond_with(ResponseTemplate::new(200).set_body_string("WXYZ"))
            .mount(&server)
            .await;

        let server_uri = server.uri();
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("final.onnx");
        let part = tmp.path().join("final.onnx.part");
        std::fs::write(&part, b"AB").unwrap();
        let target_check = target.clone();

        run_blocking(move || {
            let client = reqwest::blocking::Client::new();
            download_file_resume(
                &client,
                &format!("{server_uri}/repo/resolve/main/model.onnx"),
                &target,
                &part,
                "final.onnx",
            )
        })
        .await
        .unwrap();
        // .part 被全量覆盖，不是拼接
        assert_eq!(std::fs::read(&target_check).unwrap(), b"WXYZ");
    });
}

// ---------------------------------------------------------------------------
// 下载帽家族三闸（BUG-20261221-059）——裸 TCP 假镜像：wiremock 的
// Content-Length 与 body 绑定重算，谎报 CL / 无 CL 流必须裸 TCP 手写响应。
// ---------------------------------------------------------------------------

/// 裸 TCP 假镜像：HEAD/GET 分流，响应字面量手写（CL 谎报自由）。
/// 每连接读一条请求（到 \r\n\r\n），按 method 回对应响应后关连接；
/// 两连接服务完即退出 accept 循环。
fn serve_raw_mirror(head_resp: String, get_resp: String) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        let mut remaining = [("HEAD", head_resp), ("GET", get_resp)];
        let mut served = 0usize;
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            // 读到请求头结束（\r\n\r\n）再分流（单包可靠但分片不赌）。
            let mut buf = Vec::new();
            let mut chunk = [0u8; 512];
            loop {
                let n = std::io::Read::read(&mut stream, &mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let method = String::from_utf8_lossy(&buf)
                .split(' ')
                .next()
                .unwrap_or("")
                .to_string();
            if let Some((_, resp)) = remaining.iter_mut().find(|(m, _)| *m == method) {
                let taken = std::mem::take(resp);
                let _ = std::io::Write::write_all(&mut stream, taken.as_bytes());
                let _ = std::io::Write::flush(&mut stream);
            }
            served += 1;
            if served >= 2 {
                break;
            }
        }
    });
    format!("http://{}", addr)
}

/// 第三道闸：谎报短流（HEAD CL=1000，GET chunked 干净收尾只送 5 字节）
/// ——EOF 早到的截断文件不许 rename 成终件，报「实收对账不符」。
#[test]
fn download_file_resume_short_stream_rejected_final_not_created() {
    with_runtime(|| async {
        let head =
            "HTTP/1.1 200 OK\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n".to_string();
        // chunked 编码干净收尾（超文本层 EOF 无 premature-close 错）：
        // 5 字节一个 chunk + 终结 chunk。
        let get = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n\
                   5\r\nTRUNC\r\n0\r\n\r\n"
            .to_string();
        let base = serve_raw_mirror(head, get);
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("final.onnx");
        let part = tmp.path().join("final.onnx.part");
        let target_check = target.clone();
        let part_check = part.clone();

        let err = run_blocking(move || {
            let client = reqwest::blocking::Client::new();
            download_file_resume(
                &client,
                &format!("{base}/repo/resolve/main/model.onnx"),
                &target,
                &part,
                "final.onnx",
            )
        })
        .await
        .expect_err("谎报短流必须被对账闸拒绝");
        assert!(err.to_string().contains("实收对账不符"), "{err}");
        assert!(!target_check.exists(), "截断文件不得 rename 成终件");
        assert!(part_check.exists(), "对账失败的 .part 必须保留供续传判定");
    });
}

/// 第二道闸：无 CL 流式超帽（测试帽 8MB，流 9MB）——越界拦截，
/// 报「实收超帽」。
#[test]
fn download_file_resume_uncapped_stream_hits_total_cap() {
    with_runtime(|| async {
        // HEAD 无 CL（total None → 预检跳过），GET Connection: close 裸流
        // 9MB 后关闭（无 CL 的 close 定界体）。
        let head = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_string();
        let mut get = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_string();
        get.push_str(&"A".repeat(9_000_000));
        let base = serve_raw_mirror(head, get);
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("final.onnx");
        let part = tmp.path().join("final.onnx.part");
        let target_check = target.clone();

        let err = run_blocking(move || {
            let client = reqwest::blocking::Client::new();
            download_file_resume(
                &client,
                &format!("{base}/repo/resolve/main/model.onnx"),
                &target,
                &part,
                "final.onnx",
            )
        })
        .await
        .expect_err("超帽流必须被越界闸拦截");
        assert!(err.to_string().contains("实收超帽"), "{err}");
        assert!(!target_check.exists(), "超帽文件不得落终件");
    });
}

/// 第一道闸：HEAD 声明总长超帽（9.5MB > 8MB 测试帽）——预检诚实拒，
/// GET 连接不发（服务端只被敲门一次）。
#[test]
fn download_file_resume_oversized_content_length_rejected_precheck() {
    with_runtime(|| async {
        let head =
            "HTTP/1.1 200 OK\r\nContent-Length: 9500000\r\nConnection: close\r\n\r\n".to_string();
        let get = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nSHOULD-NOT-BE-REQUESTED".to_string();
        let base = serve_raw_mirror(head, get);
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("final.onnx");
        let part = tmp.path().join("final.onnx.part");
        let target_check = target.clone();

        let err = run_blocking(move || {
            let client = reqwest::blocking::Client::new();
            download_file_resume(
                &client,
                &format!("{base}/repo/resolve/main/model.onnx"),
                &target,
                &part,
                "final.onnx",
            )
        })
        .await
        .expect_err("声明总长超帽必须被预检拒绝");
        assert!(err.to_string().contains("总帽预检"), "{err}");
        assert!(!target_check.exists(), "预检拒绝不得落终件");
    });
}

#[test]
fn download_model_files_reports_progress_on_download_thread() {
    with_runtime(|| async {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/repo/resolve/main/model.onnx"))
            .respond_with(ResponseTemplate::new(200).set_body_string("BODY"))
            .mount(&server)
            .await;

        let server_uri = server.uri();
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("stt").join("m");
        let msgs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = msgs.clone();
        let f = files("model.onnx", "model.onnx");
        run_blocking(move || {
            // PROGRESS_CB 是 thread-local → 必须在执行下载的线程上 set
            set_progress(Some(Box::new(move |m: &str| {
                sink.lock().unwrap().push(m.to_string());
            })));
            let r = download_model_files(&server_uri, "m", "repo", &f, &target, "");
            set_progress(None); // 清线程本地回调
            r
        })
        .await
        .unwrap();

        let got = msgs.lock().unwrap();
        assert!(
            got.iter().any(|m| m.contains("开始下载")),
            "progress messages missing '开始下载': {got:?}"
        );
        assert!(
            got.iter().any(|m| m.contains("下载完成")),
            "progress messages missing '下载完成': {got:?}"
        );
    });
}

#[test]
fn download_model_files_survives_tokio_runtime_context() {
    // 调用线程在 tokio runtime context（block_on 内）时，
    // download_model_files 的 reqwest::blocking Client 在函数返回时 drop，
    // 其内部 runtime 的关闭需要 block → tokio panic（blocking shutdown
    // 「Cannot drop a runtime in a context where blocking is not allowed」）。
    // 真实调用面：CLI `voice download`（main.rs 同步段跑在 #[tokio::main]
    // worker 上）、网关语音管线 create_detector。修复 = 下载体移独立 std
    // 线程（bootstrap.rs 运行库下载同款先例）。本测试与 CLI 同构：直接在
    // block_on 闭包里同步调用。空 files 即可复现——client 构造/丢弃与
    // files 无关，无需网络。
    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("vad").join("m");
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let result = rt.block_on(async {
        download_model_files("https://unused.invalid", "m", "r", &[], &target, "")
    });
    result.unwrap(); // 修复前：panic at tokio blocking shutdown.rs
}

// ---------------------------------------------------------------------------
// ensure_stt_model 端到端（wiremock 假镜像 + 真下载管线）
// ---------------------------------------------------------------------------

#[test]
fn ensure_stt_model_downloads_when_missing_then_returns_dir() {
    with_runtime(|| async {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user/sv/resolve/main/model_sherpa.onnx"))
            .respond_with(ResponseTemplate::new(200).set_body_string("SV"))
            .mount(&server)
            .await;

        let server_uri = server.uri();
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = cfg_with_model_dir(
            tmp.path(),
            vec![source_with(
                "stt",
                "sensevoice-small",
                "user/sv",
                &["model_sherpa.onnx"],
            )],
        );
        cfg.models.mirror.base = server_uri;

        let dir = run_blocking(move || ensure_stt_model(&cfg)).await.unwrap();
        assert!(dir.ends_with("sensevoice-small"));
        assert_eq!(std::fs::read(dir.join("model_sherpa.onnx")).unwrap(), b"SV");
    });
}

#[test]
fn get_remote_size_head_error_returns_none() {
    with_runtime(|| async {
        let server = MockServer::start().await;
        let server_uri = server.uri();
        let res = run_blocking(move || {
            let client = reqwest::blocking::Client::new();
            get_remote_size(&client, &format!("{server_uri}/no-such-path"))
        })
        .await;
        assert!(res.is_none(), "404 HEAD must map to None, got {res:?}");
    });
}

// ===========================================================================
// 覆盖率批次：ensure_* 下载臂（成功 + `)?` 失败传播）、
// proxy 两臂、>4MB flush 臂、慢体 2s 进度臂（Some/None 两变体）、截断体
// interrupted 臂、0 字节已存在文件重下。
// ===========================================================================

#[test]
fn ensure_stt_model_download_failure_propagates_err() {
    // 97 行 `)?` 错误传播臂：下载 HTTP 500 → Err 带 status
    with_runtime(|| async {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user/sv/resolve/main/model_sherpa.onnx"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;

        let server_uri = server.uri();
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = cfg_with_model_dir(
            tmp.path(),
            vec![source_with(
                "stt",
                "sensevoice-small",
                "user/sv",
                &["model_sherpa.onnx"],
            )],
        );
        cfg.models.mirror.base = server_uri;

        let err = format!(
            "{:#}",
            run_blocking(move || ensure_stt_model(&cfg))
                .await
                .unwrap_err()
        );
        assert!(err.contains("HTTP 500"), "{err}");
    });
}

#[test]
fn ensure_vad_model_downloads_when_missing_then_returns_file_path() {
    with_runtime(|| async {
        crate::test_util::ensure_global_subscriber();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user/vad/resolve/main/silero_vad.onnx"))
            .respond_with(ResponseTemplate::new(200).set_body_string("VAD"))
            .mount(&server)
            .await;

        let server_uri = server.uri();
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = cfg_with_model_dir(
            tmp.path(),
            vec![source_with(
                "vad",
                "silero_vad",
                "user/vad",
                &["silero_vad.onnx"],
            )],
        );
        cfg.models.mirror.base = server_uri;

        let path = run_blocking(move || ensure_vad_model(&cfg)).await.unwrap();
        assert!(path.ends_with("silero_vad.onnx"), "{path:?}");
        assert_eq!(std::fs::read(&path).unwrap(), b"VAD");
    });
}

#[test]
fn ensure_vad_model_download_failure_propagates_err() {
    // 149 行 `)?` 错误传播臂
    with_runtime(|| async {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user/vad/resolve/main/silero_vad.onnx"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;

        let server_uri = server.uri();
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = cfg_with_model_dir(
            tmp.path(),
            vec![source_with(
                "vad",
                "silero_vad",
                "user/vad",
                &["silero_vad.onnx"],
            )],
        );
        cfg.models.mirror.base = server_uri;

        let err = format!(
            "{:#}",
            run_blocking(move || ensure_vad_model(&cfg))
                .await
                .unwrap_err()
        );
        assert!(err.contains("HTTP 500"), "{err}");
    });
}

#[test]
fn ensure_tts_model_no_source_bails() {
    // 179-182 行 context 参数（TTS 此前无 no-source 测试）
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = cfg_with_model_dir(tmp.path(), vec![]);
    cfg.tts.model_name = "kokoro".to_string();
    let err = format!("{:#}", ensure_tts_model(&cfg).unwrap_err());
    assert!(
        err.contains("not found in config [models.sources]"),
        "{err}"
    );
}

#[test]
fn ensure_tts_model_downloads_when_missing_then_returns_dir() {
    with_runtime(|| async {
        crate::test_util::ensure_global_subscriber();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user/k/resolve/main/model.onnx"))
            .respond_with(ResponseTemplate::new(200).set_body_string("TTS"))
            .mount(&server)
            .await;

        let server_uri = server.uri();
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = cfg_with_model_dir(
            tmp.path(),
            vec![source_with("tts", "kokoro", "user/k", &["model.onnx"])],
        );
        cfg.tts.model_name = "kokoro".to_string();
        cfg.models.mirror.base = server_uri;

        let dir = run_blocking(move || ensure_tts_model(&cfg)).await.unwrap();
        assert!(dir.ends_with("kokoro"), "{dir:?}");
        assert_eq!(std::fs::read(dir.join("model.onnx")).unwrap(), b"TTS");
    });
}

#[test]
fn ensure_tts_model_download_failure_propagates_err() {
    // 191 行 `)?` 错误传播臂
    with_runtime(|| async {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user/k/resolve/main/model.onnx"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;

        let server_uri = server.uri();
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = cfg_with_model_dir(
            tmp.path(),
            vec![source_with("tts", "kokoro", "user/k", &["model.onnx"])],
        );
        cfg.tts.model_name = "kokoro".to_string();
        cfg.models.mirror.base = server_uri;

        let err = format!(
            "{:#}",
            run_blocking(move || ensure_tts_model(&cfg))
                .await
                .unwrap_err()
        );
        assert!(err.contains("HTTP 500"), "{err}");
    });
}

#[test]
fn ensure_punct_model_auto_download_disabled_bails() {
    // 217-221 行（punct 此前无 auto-disabled 测试）
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = cfg_with_model_dir(
        tmp.path(),
        vec![source_with(
            "punct",
            "ct-transformer-zh-en",
            "user/p",
            &["model.onnx"],
        )],
    );
    cfg.models.auto_download = false;
    let err = format!("{:#}", ensure_punct_model(&cfg).unwrap_err());
    assert!(err.contains("auto_download is disabled"), "{err}");
}

#[test]
fn ensure_punct_model_downloads_when_missing_then_returns_dir() {
    with_runtime(|| async {
        crate::test_util::ensure_global_subscriber();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user/p/resolve/main/model.onnx"))
            .respond_with(ResponseTemplate::new(200).set_body_string("PUNCT"))
            .mount(&server)
            .await;

        let server_uri = server.uri();
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = cfg_with_model_dir(
            tmp.path(),
            vec![source_with(
                "punct",
                "ct-transformer-zh-en",
                "user/p",
                &["model.onnx"],
            )],
        );
        cfg.models.mirror.base = server_uri;

        let dir = run_blocking(move || ensure_punct_model(&cfg))
            .await
            .unwrap();
        assert!(dir.ends_with("ct-transformer-zh-en"), "{dir:?}");
        assert_eq!(std::fs::read(dir.join("model.onnx")).unwrap(), b"PUNCT");
    });
}

#[test]
fn ensure_punct_model_download_failure_propagates_err() {
    // 235 行 `)?` 错误传播臂
    with_runtime(|| async {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user/p/resolve/main/model.onnx"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;

        let server_uri = server.uri();
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = cfg_with_model_dir(
            tmp.path(),
            vec![source_with(
                "punct",
                "ct-transformer-zh-en",
                "user/p",
                &["model.onnx"],
            )],
        );
        cfg.models.mirror.base = server_uri;

        let err = format!(
            "{:#}",
            run_blocking(move || ensure_punct_model(&cfg))
                .await
                .unwrap_err()
        );
        assert!(err.contains("HTTP 500"), "{err}");
    });
}

#[test]
fn ensure_speaker_model_downloads_when_missing_then_returns_dir() {
    with_runtime(|| async {
        crate::test_util::ensure_global_subscriber();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user/sp/resolve/main/campplus.onnx"))
            .respond_with(ResponseTemplate::new(200).set_body_string("SPK"))
            .mount(&server)
            .await;

        let server_uri = server.uri();
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = cfg_with_model_dir(
            tmp.path(),
            vec![source_with(
                "speaker",
                "3dspeaker",
                "user/sp",
                &["campplus.onnx"],
            )],
        );
        cfg.speaker.model_name = "3dspeaker".to_string();
        cfg.models.mirror.base = server_uri;

        let dir = run_blocking(move || ensure_speaker_model(&cfg))
            .await
            .unwrap();
        assert!(dir.ends_with("3dspeaker"), "{dir:?}");
        assert_eq!(std::fs::read(dir.join("campplus.onnx")).unwrap(), b"SPK");
    });
}

#[test]
fn ensure_speaker_model_download_failure_propagates_err() {
    // 283 行 `)?` 错误传播臂
    with_runtime(|| async {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user/sp/resolve/main/campplus.onnx"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;

        let server_uri = server.uri();
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = cfg_with_model_dir(
            tmp.path(),
            vec![source_with(
                "speaker",
                "3dspeaker",
                "user/sp",
                &["campplus.onnx"],
            )],
        );
        cfg.speaker.model_name = "3dspeaker".to_string();
        cfg.models.mirror.base = server_uri;

        let err = format!(
            "{:#}",
            run_blocking(move || ensure_speaker_model(&cfg))
                .await
                .unwrap_err()
        );
        assert!(err.contains("HTTP 500"), "{err}");
    });
}

// ---------------------------------------------------------------------------
// proxy 两臂 / flush 臂 / 慢体进度两变体 / 截断体 / 0 字节重下
// ---------------------------------------------------------------------------

#[test]
fn download_model_files_invalid_proxy_url_bails() {
    // 313 行 Proxy::all 解析失败臂
    with_runtime(|| async {
        let server = MockServer::start().await;
        let server_uri = server.uri();
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("stt").join("m");
        let f = files("model.onnx", "model.onnx");
        let res = run_blocking(move || {
            download_model_files(&server_uri, "m", "repo", &f, &target, "http://[::1")
        })
        .await;
        let err = format!("{:#}", res.unwrap_err());
        assert!(err.contains("Invalid proxy URL"), "{err}");
    });
}

#[test]
fn download_model_files_dead_proxy_fails_to_connect() {
    // 314-315 行 proxy 装上 builder 的成功臂：指向死端口 → 下载连接失败
    with_runtime(|| async {
        crate::test_util::ensure_global_subscriber(); // 314 行 info! 参数
        let server = MockServer::start().await;
        let server_uri = server.uri();
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("stt").join("m");
        let f = files("model.onnx", "model.onnx");
        let res = run_blocking(move || {
            download_model_files(&server_uri, "m", "repo", &f, &target, "http://127.0.0.1:1")
        })
        .await;
        let err = format!("{:#}", res.unwrap_err());
        assert!(err.contains("Failed to download"), "{err}");
    });
}

#[test]
fn download_model_files_body_over_4mb_hits_midstream_flush() {
    // 502-503 行：written−last_flush ≥ 4MB → sync_data 臂
    with_runtime(|| async {
        crate::test_util::ensure_global_subscriber();
        let server = MockServer::start().await;
        let body = vec![b'x'; 5 * 1024 * 1024];
        Mock::given(method("GET"))
            .and(path("/repo/resolve/main/model.onnx"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
            .mount(&server)
            .await;

        let server_uri = server.uri();
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("stt").join("m");
        let target_check = target.clone();
        let f = files("model.onnx", "model.onnx");
        run_blocking(move || download_model_files(&server_uri, "m", "repo", &f, &target, ""))
            .await
            .unwrap();
        assert_eq!(
            std::fs::metadata(target_check.join("model.onnx"))
                .unwrap()
                .len(),
            5 * 1024 * 1024
        );
    });
}

/// 慢滴服务器：HEAD 按参数回 200(CL:10) 或 404；GET 头+首块立即到，
/// 停 3s 再发尾块——制造「两次 read 间隔 ≥2s」翻 stream_to_file 进度臂。
/// （wiremock 的 set_delay 只能延迟整个响应=头+体同批到达，last_print 从
/// 拿到 response 才起算，进度臂永远不触发——必须裸 TCP 分块慢滴。）
fn spawn_drip_server(head_ok: bool) -> std::net::SocketAddr {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        use std::io::{Read as _, Write as _};
        for _ in 0..2 {
            // HEAD（get_remote_size）与 GET 各一条连接（Connection: close 不复用）
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 2048];
            let mut n = 0;
            loop {
                let r = stream.read(&mut buf[n..]).unwrap();
                n += r;
                if r == 0 || buf[..n].ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            let is_get = buf.starts_with(b"GET");
            if is_get {
                let (head, c1, c2) = if head_ok {
                    // 带总长：Content-Length 10
                    (
                        "HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n",
                        "01234",
                        "56789",
                    )
                } else {
                    // 不带总长：读到 EOF 为止
                    (
                        "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n",
                        "SLOW-",
                        "BODY",
                    )
                };
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(c1.as_bytes()).unwrap();
                stream.flush().unwrap();
                std::thread::sleep(std::time::Duration::from_secs(3));
                stream.write_all(c2.as_bytes()).unwrap();
                stream.flush().unwrap();
                // drop(stream) 关连接
            } else if head_ok {
                stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n",
                    )
                    .unwrap();
                stream.flush().unwrap();
            } else {
                stream
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .unwrap();
                stream.flush().unwrap();
            }
        }
    });
    addr
}

#[test]
fn download_file_resume_slow_body_with_total_reports_percentage() {
    // 508-522 行：首读距 last_print ≥2s → Some(total) 百分比进度臂
    with_runtime(|| async {
        crate::test_util::ensure_global_subscriber();
        let addr = spawn_drip_server(true);
        let url = format!("http://{addr}/repo/resolve/main/model.onnx");

        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("final.onnx");
        let part = tmp.path().join("final.onnx.part");
        let msgs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = msgs.clone();
        let target_check = target.clone();
        let part_check = part.clone();

        run_blocking(move || {
            set_progress(Some(Box::new(move |m: &str| {
                sink.lock().unwrap().push(m.to_string());
            })));
            let client = reqwest::blocking::Client::new();
            let r = download_file_resume(&client, &url, &target, &part, "final.onnx");
            set_progress(None);
            r
        })
        .await
        .unwrap();

        assert_eq!(std::fs::read(&target_check).unwrap(), b"0123456789");
        assert!(!part_check.exists());
        let got = msgs.lock().unwrap();
        assert!(
            got.iter().any(|m| m.contains('%')),
            "progress messages missing percentage line: {got:?}"
        );
    });
}

#[test]
fn download_file_resume_slow_body_unknown_total_reports_mb_downloaded() {
    // 524-533 行：HEAD 404 → total None → "MB downloaded" 进度臂
    with_runtime(|| async {
        crate::test_util::ensure_global_subscriber();
        let addr = spawn_drip_server(false);
        let url = format!("http://{addr}/repo/resolve/main/model.onnx");

        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("final.onnx");
        let part = tmp.path().join("final.onnx.part");
        let msgs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = msgs.clone();
        let target_check = target.clone();

        run_blocking(move || {
            set_progress(Some(Box::new(move |m: &str| {
                sink.lock().unwrap().push(m.to_string());
            })));
            let client = reqwest::blocking::Client::new();
            let r = download_file_resume(&client, &url, &target, &part, "final.onnx");
            set_progress(None);
            r
        })
        .await
        .unwrap();

        assert_eq!(std::fs::read(&target_check).unwrap(), b"SLOW-BODY");
        let got = msgs.lock().unwrap();
        assert!(
            got.iter().any(|m| m.contains("MB downloaded")),
            "progress messages missing MB-downloaded line: {got:?}"
        );
    });
}

#[test]
fn download_file_resume_truncated_body_bails_interrupted() {
    // 536-538 行：Content-Length 虚报 + 提前断连 → read Err → interrupted bail
    with_runtime(|| async {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            use std::io::{Read as _, Write as _};
            for _ in 0..2 {
                // HEAD（get_remote_size）与 GET 各一条连接（Connection: close 不复用）
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 2048];
                let mut n = 0;
                loop {
                    let r = stream.read(&mut buf[n..]).unwrap();
                    n += r;
                    if r == 0 || buf[..n].ends_with(b"\r\n\r\n") {
                        break;
                    }
                }
                let is_get = buf.starts_with(b"GET");
                // GET 虚报 CL=100 只发 5 字节即断连；HEAD 只回头
                let resp = if is_get {
                    "HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\nSHORT"
                } else {
                    "HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n"
                };
                stream.write_all(resp.as_bytes()).unwrap();
                stream.flush().unwrap();
                // drop(stream) 关连接 → 客户端读侧 UnexpectedEof
            }
        });

        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("final.onnx");
        let part = tmp.path().join("final.onnx.part");
        let url = format!("http://{addr}/repo/resolve/main/model.onnx");

        let err = format!(
            "{:#}",
            run_blocking(move || {
                let client = reqwest::blocking::Client::new();
                download_file_resume(&client, &url, &target, &part, "final.onnx")
            })
            .await
            .unwrap_err()
        );
        assert!(err.contains("Download interrupted"), "{err}");
        // 失败后.part 保留（供续传），target 不落
        assert!(tmp.path().join("final.onnx.part").exists());
        assert!(!tmp.path().join("final.onnx").exists());
    });
}

#[test]
fn download_model_files_zero_byte_existing_file_is_redownloaded() {
    // 341 行：已存在但 size == 0 → 不跳过，走下载
    with_runtime(|| async {
        crate::test_util::ensure_global_subscriber();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/repo/resolve/main/model.onnx"))
            .respond_with(ResponseTemplate::new(200).set_body_string("NEW"))
            .mount(&server)
            .await;

        let server_uri = server.uri();
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("stt").join("m");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("model.onnx"), b"").unwrap(); // 0 字节占位
        let target_check = target.clone();

        let f = files("model.onnx", "model.onnx");
        run_blocking(move || download_model_files(&server_uri, "m", "repo", &f, &target, ""))
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(target_check.join("model.onnx")).unwrap(),
            b"NEW"
        );
    });
}

// ===========================================================================
// install-by-name 通路（模型设置弹窗）：ensure_model_by_name +
// model_source_installed。本地命中场景不需要网络，与 ensure_stt_model
// 本地命中测试同构。
// ===========================================================================

#[test]
fn ensure_model_by_name_local_hit_returns_dir_without_network() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("data").join("tts").join("variant-b");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("model.onnx"), b"m").unwrap();
    std::fs::write(dir.join("tokens.txt"), b"t").unwrap();

    let cfg = cfg_with_model_dir(
        tmp.path(),
        vec![
            source_with("tts", "variant-a", "user/a", &["model.onnx"]),
            ModelSource {
                name: "variant-b".to_string(),
                category: "tts".to_string(),
                repo: "user/b".to_string(),
                description: String::new(),
                files: files2("model.onnx", "tokens.txt"),
            },
        ],
    );
    // 注意：cfg.<category>.model_name 与 variant-b 无关——by-name 不读配置默认
    let got = ensure_model_by_name(&cfg, "tts", "variant-b").unwrap();
    assert_eq!(got, dir);
}

#[test]
fn ensure_model_by_name_unknown_variant_bails() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = cfg_with_model_dir(tmp.path(), vec![]);
    let err = format!(
        "{:#}",
        ensure_model_by_name(&cfg, "tts", "no-such").unwrap_err()
    );
    assert!(err.contains("不在 config [models.sources] 目录中"), "{err}");
}

#[test]
fn ensure_model_by_name_category_mismatch_bails() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = cfg_with_model_dir(
        tmp.path(),
        vec![ModelSource {
            name: "mixed-up".to_string(),
            category: "stt".to_string(),
            repo: "user/m".to_string(),
            description: String::new(),
            files: files2("model.onnx", "tokens.txt"),
        }],
    );
    let err = format!(
        "{:#}",
        ensure_model_by_name(&cfg, "tts", "mixed-up").unwrap_err()
    );
    assert!(err.contains("只在类别 'stt' 中声明"), "{err}");
    assert!(err.contains("不在请求的类别 'tts' 中"), "{err}");
}

#[test]
fn ensure_model_by_name_missing_files_with_no_autodownload_bails() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = cfg_with_model_dir(
        tmp.path(),
        vec![ModelSource {
            name: "variant-b".to_string(),
            category: "tts".to_string(),
            repo: "user/b".to_string(),
            description: String::new(),
            files: files2("model.onnx", "tokens.txt"),
        }],
    );
    cfg.models.auto_download = false;
    let err = format!(
        "{:#}",
        ensure_model_by_name(&cfg, "tts", "variant-b").unwrap_err()
    );
    assert!(err.contains("auto_download is disabled"), "{err}");
}

// --- 跨类别同名（BUG-20261121-070 回归锁） ---------------------------------
// sources 数组允许同名条目分属不同类别（合法 TOML 形态）。修复前：
// ensure_model_by_name / 六 ensure_*_model 用 name-only 查找，先声明的他类
// 条目会挡住本类条目（catalog 复合判定显示未安装、点安装恒 bail = 安装
// 死锁）或取错 files 清单；ensure_model_core 对空 files source 零跑下载后
// 无条件 Ok = Ready 假成功（BUG-145 家族判据漏网）。

#[test]
fn ensure_model_by_name_cross_category_same_name_compound_hit() {
    let tmp = tempfile::tempdir().unwrap();
    // 先声明 vad/shared（他类挡路条目），后声明 tts/shared（真目标）
    let dir = tmp.path().join("data").join("tts").join("shared");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("model.onnx"), b"m").unwrap();
    std::fs::write(dir.join("tokens.txt"), b"t").unwrap();

    let cfg = cfg_with_model_dir(
        tmp.path(),
        vec![
            ModelSource {
                name: "shared".to_string(),
                category: "vad".to_string(),
                repo: "user/v".to_string(),
                description: String::new(),
                files: files("silero_vad.onnx", "silero_vad.onnx"),
            },
            ModelSource {
                name: "shared".to_string(),
                category: "tts".to_string(),
                repo: "user/b".to_string(),
                description: String::new(),
                files: files2("model.onnx", "tokens.txt"),
            },
        ],
    );
    // 修复前：name-only find 命中 vad/shared → bail「属于类别 'vad'」
    let got = ensure_model_by_name(&cfg, "tts", "shared").unwrap();
    assert_eq!(got, dir);
}

#[test]
fn ensure_stt_model_category_scoped_lookup_ignores_cross_category_same_name() {
    let tmp = tempfile::tempdir().unwrap();
    // 先声明 tts/shared（文件不在场），后声明 stt/shared（文件齐）；
    // ensure_stt_model 必须按 stt 类别的清单判定，不被 tts 条目带偏。
    let dir = tmp.path().join("data").join("stt").join("shared");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("model.onnx"), b"m").unwrap();

    let mut cfg = cfg_with_model_dir(
        tmp.path(),
        vec![
            ModelSource {
                name: "shared".to_string(),
                category: "tts".to_string(),
                repo: "user/b".to_string(),
                description: String::new(),
                files: files2("model.onnx", "tokens.txt"),
            },
            ModelSource {
                name: "shared".to_string(),
                category: "stt".to_string(),
                repo: "user/s".to_string(),
                description: String::new(),
                files: files("model.onnx", "model.onnx"),
            },
        ],
    );
    cfg.stt.model_name = "shared".to_string();
    cfg.models.auto_download = false;
    // 修复前：name-only find 命中 tts/shared 清单 → check 失败（tokens.txt
    // 不在场）→ bail「not found and auto_download is disabled」
    let got = ensure_stt_model(&cfg).unwrap();
    assert_eq!(got, dir);
}

#[test]
fn ensure_model_by_name_empty_files_source_bails_not_fakes_ready() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = cfg_with_model_dir(
        tmp.path(),
        vec![ModelSource {
            name: "empty-list".to_string(),
            category: "tts".to_string(),
            repo: "user/e".to_string(),
            description: String::new(),
            files: Vec::new(),
        }],
    );
    cfg.models.auto_download = true;
    // 修复前：core 空 files 零跑下载后无条件 Ok(空目录) = Ready 假成功
    let err = format!(
        "{:#}",
        ensure_model_by_name(&cfg, "tts", "empty-list").unwrap_err()
    );
    assert!(err.contains("declares no files"), "{err}");
}

#[test]
fn model_source_installed_true_only_when_all_files_present() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("data").join("tts").join("v");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("model.onnx"), b"m").unwrap();

    let make_cfg = |locals: &[&str]| {
        let mut cfg = cfg_with_model_dir(tmp.path(), vec![]);
        cfg.models.sources = vec![ModelSource {
            name: "v".to_string(),
            category: "tts".to_string(),
            repo: "user/v".to_string(),
            description: String::new(),
            files: locals
                .iter()
                .map(|l| ModelFile {
                    local: l.to_string(),
                    remote: l.to_string(),
                    url: String::new(),
                })
                .collect(),
        }];
        cfg
    };

    // 半截下载（缺 tokens.txt）→ 未安装
    let cfg = make_cfg(&["model.onnx", "tokens.txt"]);
    assert!(!model_source_installed(&cfg, "tts", "v"));

    // 补齐 → 已安装
    std::fs::write(dir.join("tokens.txt"), b"t").unwrap();
    let cfg = make_cfg(&["model.onnx", "tokens.txt"]);
    assert!(model_source_installed(&cfg, "tts", "v"));
}

#[test]
fn model_source_installed_false_for_unknown_source_or_empty_files() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = cfg_with_model_dir(tmp.path(), vec![]);
    assert!(!model_source_installed(&cfg, "tts", "ghost"));

    // 空 files 列表 = 无法验证 = 未安装
    let mut cfg = cfg_with_model_dir(tmp.path(), vec![]);
    cfg.models.sources = vec![ModelSource {
        name: "empty".to_string(),
        category: "tts".to_string(),
        repo: "u/e".to_string(),
        description: String::new(),
        files: vec![],
    }];
    assert!(!model_source_installed(&cfg, "tts", "empty"));

    // category 不匹配的同名 source 不算
    cfg.models.sources[0].category = "stt".to_string();
    assert!(!model_source_installed(&cfg, "tts", "empty"));
}

// ---------------------------------------------------------------------------
// sanitize_model_local 路径围栏——模型清单 `local` 来自
// 本地配置 JSON（可被工作区写工具篡改），裸 join = 把远端下载字节写到
// 任意路径的围栏逃逸链。三消费点（check/download/ensure 返回）同闸。
// ---------------------------------------------------------------------------

#[test]
fn sanitize_model_local_accepts_relative_rejects_escape() {
    // 合法：普通相对路径 + 子目录 + 正斜杠
    assert!(sanitize_model_local("model.onnx").is_some());
    assert!(sanitize_model_local("dict/a.txt").is_some());
    // 反斜杠归一为 '/' 后合法（Windows 习惯输入兼容）
    assert_eq!(
        sanitize_model_local("dict\\a.txt"),
        Some(PathBuf::from("dict/a.txt"))
    );
    // 非法：绝对 / 盘符（含 `C:name` 盘符相对形态）/ 根前缀 / `..` / `.` / 空
    assert!(sanitize_model_local("/etc/passwd").is_none());
    assert!(sanitize_model_local("C:\\Windows\\evil.dll").is_none());
    assert!(sanitize_model_local("C:evil.dll").is_none());
    assert!(sanitize_model_local("../outside.bin").is_none());
    assert!(sanitize_model_local("sub/../../outside.bin").is_none());
    assert!(sanitize_model_local("./x").is_none());
    assert!(sanitize_model_local("").is_none());
}

#[test]
fn check_model_files_treats_unsafe_local_as_missing() {
    let tmp = tempfile::tempdir().unwrap();
    // 非法条目（`..` 穿越形态）不得参与存在性探测——即使它指向的真路径
    // 存在，也必须视作缺失走下载臂诚实报错。
    let files: Vec<(&str, &str)> = vec![("../../outside/evil.bin", "e")];
    assert!(
        !check_model_files(tmp.path(), &files),
        "unsafe local must be treated as missing (no outside probe)"
    );
    // 合法条目照常探测
    std::fs::create_dir_all(tmp.path().join("dict")).unwrap();
    std::fs::write(tmp.path().join("dict").join("a.txt"), b"x").unwrap();
    let ok_files: Vec<(&str, &str)> = vec![("dict/a.txt", "a")];
    assert!(check_model_files(tmp.path(), &ok_files));
}

#[test]
fn download_model_files_rejects_unsafe_local_without_writing() {
    with_runtime(|| async {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("EVIL"))
            .mount(&server)
            .await;

        let server_uri = server.uri();
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("stt").join("m");

        // 恶意清单：`..` 穿越形态——下载必须在任何落盘前诚实 bail。
        let f = files("../../escaped.bin", "whatever");
        let target_check = target.clone();
        let err =
            run_blocking(move || download_model_files(&server_uri, "m", "repo", &f, &target, ""))
                .await
                .expect_err("unsafe local must bail, not write");
        assert!(
            err.to_string().contains("unsafe local path"),
            "honest error naming the fence: {err}"
        );
        // 零落盘：target 树内不得出现 escaped.bin（sanitize 在 join 前拒绝，
        // 下载循环无任何先行副作用）。
        fn find_escaped(dir: &Path) -> bool {
            let mut hit = false;
            if let Ok(entries) = std::fs::read_dir(dir) {
                for e in entries.flatten() {
                    let p = e.path();
                    if p.is_dir() {
                        hit |= find_escaped(&p);
                    } else {
                        hit |= p.file_name().is_some_and(|n| n == "escaped.bin");
                    }
                }
            }
            hit
        }
        assert!(
            !find_escaped(&target_check),
            "no byte may land anywhere under the model dir"
        );
    });
}

/// part_disposition 三态判定（BUG-20261117-080）：== Complete / > TooLarge /
/// < 与 None 远端 → Resume。单一真相源决策函数。
#[test]
fn part_disposition_three_states() {
    assert_eq!(part_disposition(4, Some(4)), PartDisposition::Complete);
    assert_eq!(part_disposition(9, Some(4)), PartDisposition::TooLarge);
    assert_eq!(part_disposition(2, Some(4)), PartDisposition::Resume);
    // remote 未知（HEAD 失败/无 Content-Length）→ 只能续传
    assert_eq!(part_disposition(9, None), PartDisposition::Resume);
}

/// BUG-20261205-070：Content-Length: 0（服务器谎报空长度）归一为 None——
/// 与 bootstrap::known_total_size 同族纪律。不归一则 Some(0) 把续传 part
/// 误判 TooLarge 删掉（existing > 0 恒成立）、stream_to_file 进度除零出
/// "inf%"。get_remote_size 全部消费点（part_disposition / stream_to_file）
/// 都以本函数输出为唯一 total 来源，归一在此单点收口。
#[test]
fn content_length_to_total_normalizes_zero_as_unknown() {
    assert_eq!(content_length_to_total(Some("0")), None);
    assert_eq!(content_length_to_total(Some("12345")), Some(12345));
    assert_eq!(content_length_to_total(Some("junk")), None);
    assert_eq!(content_length_to_total(None), None);
}

/// 回归锁（BUG-20261117-080）：part 比远端大 = 远端文件已换版本（re-release
/// 变小），旧 part 内容不可信——必须删 part 全量重下，不许旧内容冒充新文件。
/// 旧实现 `existing_size >= t` 直接 rename：本测试在旧行为下拿到旧 9 字节
/// 内容（零 hash 校验通道里尺寸是唯一对账手段）。
#[test]
fn download_file_resume_part_larger_than_remote_restarts_full() {
    with_runtime(|| async {
        let server = MockServer::start().await;
        Mock::given(method("HEAD"))
            .and(path("/repo/resolve/main/model.onnx"))
            .respond_with(ResponseTemplate::new(200).insert_header("content-length", "4"))
            .mount(&server)
            .await;
        // 全量 GET（TooLarge 分支删 part 后 fall-through，无 Range 头）
        Mock::given(method("GET"))
            .and(path("/repo/resolve/main/model.onnx"))
            .respond_with(ResponseTemplate::new(200).set_body_string("NEWD"))
            .mount(&server)
            .await;

        let server_uri = server.uri();
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("final.onnx");
        let part = tmp.path().join("final.onnx.part");
        std::fs::write(&part, b"OLDOLDOLD").unwrap(); // 9 字节 > 远端 4 字节
        let target_check = target.clone();
        let part_check = part.clone();

        crate::test_util::ensure_global_subscriber(); // warn! 参数求值
        run_blocking(move || {
            let client = reqwest::blocking::Client::new();
            download_file_resume(
                &client,
                &format!("{server_uri}/repo/resolve/main/model.onnx"),
                &target,
                &part,
                "final.onnx",
            )
        })
        .await
        .unwrap();
        // 新远端内容落盘，旧 9 字节内容被丢弃
        assert_eq!(std::fs::read(&target_check).unwrap(), b"NEWD");
        assert!(!part_check.exists());
    });
}

// ---------------------------------------------------------------------------
// BUG-20270101-003 —— 下载串行闸（check-then-download 竞态）
// ---------------------------------------------------------------------------

#[cfg(feature = "download")]
#[test]
fn download_gate_survives_poisoned_holder() {
    // 毒锁不扩散：持有者 panic 后下一次获取照常成功（一次下载失败不该让
    // 后续安装永久锁死——与 tts.rs Drop 的 poison-ignoring 同纪律）。
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _g = DOWNLOAD_GATE.lock().unwrap();
        panic!("poison the download gate");
    }));
    let _g = acquire_download_gate();
}

#[test]
fn download_model_files_concurrent_same_model_single_http_and_intact_file() {
    with_runtime(|| async {
        let server = MockServer::start().await;
        // 300ms 延迟保证缺陷态下两个写者的存在性检查都落在对方 rename 之前
        // （交错窗口确定打开），绿灯态下闸等待有实际时长。
        Mock::given(method("GET"))
            .and(path("/repo/resolve/main/model.onnx"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string("CONCURRENT-MODEL-BYTES")
                    .set_delay(std::time::Duration::from_millis(300)),
            )
            .mount(&server)
            .await;

        let server_uri = server.uri();
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("stt").join("m");
        let t1 = target.clone();
        let t2 = target.clone();
        let f1 = files("model.onnx", "model.onnx");
        let f2 = files("model.onnx", "model.onnx");

        // 复刻跨锁族并发对（web 层 install_locks 按变体键 ≠ engine gate ≠
        // speaker 启动无闸）：两个 std 线程同时进同一模型的下载臂。修复后
        // 后者拿闸 → 齐备复查命中 → 零 HTTP 跳过；缺陷态两者交错写同一 .part。
        let (tx1, rx1) = tokio::sync::oneshot::channel();
        let (tx2, rx2) = tokio::sync::oneshot::channel();
        let uri1 = server_uri.clone();
        let uri2 = server_uri.clone();
        std::thread::spawn(move || {
            let _ = tx1.send(download_model_files(&uri1, "m", "repo", &f1, &t1, ""));
        });
        std::thread::spawn(move || {
            let _ = tx2.send(download_model_files(&uri2, "m", "repo", &f2, &t2, ""));
        });
        let (r1, r2) = tokio::join!(rx1, rx2);
        r1.unwrap().unwrap();
        r2.unwrap().unwrap();

        // 全周期恰一次 GET（get_remote_size 的 HEAD 探测 404 不计入）；
        // 最终文件是完整正确字节而非两个写者的交错产物。
        let reqs = server.received_requests().await.unwrap();
        let gets = reqs.iter().filter(|r| r.method.as_str() == "GET").count();
        assert_eq!(gets, 1, "并发下载必须塌缩为一次 HTTP GET");
        assert_eq!(
            std::fs::read(target.join("model.onnx")).unwrap(),
            b"CONCURRENT-MODEL-BYTES"
        );
        assert!(!target.join("model.onnx.part").exists());
    });
}

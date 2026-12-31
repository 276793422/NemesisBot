//! Bootstrap module — auto-setup on first run
//!
//! On first launch:
//!   1. Creates default config.toml next to exe (if missing)
//!   2. Downloads sherpa-onnx runtime shared libraries from GitHub releases
//!   3. Extracts needed libraries to exe directory
//!
//! Then calls sherpa::init() to load the library at runtime.
//!
//! Voice pipeline (TTS/STT) is only supported on Windows.

#[cfg(target_os = "windows")]
use anyhow::Context;
use anyhow::{Result, bail};
#[cfg(target_os = "windows")]
use std::fs;
use std::path::Path;
#[cfg(target_os = "windows")]
use std::path::PathBuf;
#[cfg(target_os = "windows")]
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Windows-only constants
// ---------------------------------------------------------------------------

#[cfg(target_os = "windows")]
const SHERPA_VERSION: &str = "1.13.2";

#[cfg(target_os = "windows")]
const SHERPA_RELEASE_NAME: &str = "sherpa-onnx-v1.13.2-win-x64-shared-MD-Release";

/// 下载体硬上限（BUG-20261123-026 同族横扫）：sherpa/AEC 运行库压缩包
/// 实际 ~5-100MB，512MB 超足余量。下载源无哈希锚定（GitHub 官方 +
/// hf-mirror 第三方镜像回落），镜像被劫持的「无限流」会在
/// `.part` 文件上灌满整盘——超限即断流并清理（家族纪律：
/// 网络来源必须有界，在撑爆磁盘之前拒绝；Content-Length 可缺席/撒谎，
/// 不作为闸门依据）。外部 `tar -xjf` 解包段与 sandbox 7z 同为外部工具
/// 面，不在此闸内（既有取舍）。
#[cfg(target_os = "windows")]
pub(crate) const DOWNLOAD_ARCHIVE_MAX_BYTES: u64 = 512 * 1024 * 1024;

/// 下载超限判定（测试缝：sherpa 与 AEC 两处下载循环共用同一判定，
/// BUG-20261123-026 同族横扫）。
#[cfg(target_os = "windows")]
pub(crate) fn over_download_cap(downloaded: u64, chunk_len: usize) -> bool {
    downloaded.saturating_add(chunk_len as u64) > DOWNLOAD_ARCHIVE_MAX_BYTES
}

/// Content-Length 归一：`Some(0)`（服务器谎报空长度）视作未知大小——
/// 零分母百分比不可计算（`downloaded/0` = +inf，进度文案出「inf%」噪声），
/// 诚实落「未知大小」展示臂（BUG-20261123-032；sherpa 与 AEC 两处下载
/// 循环共用，over_download_cap 同款测试缝纪律）。
#[cfg(all(target_os = "windows", feature = "download"))]
pub(crate) fn known_total_size(content_length: Option<u64>) -> Option<u64> {
    content_length.filter(|t| *t > 0)
}

#[cfg(target_os = "windows")]
const REQUIRED_LIBS: &[&str] = &[
    "sherpa-onnx-c-api.dll",
    "onnxruntime.dll",
    "onnxruntime_providers_shared.dll",
];

/// AEC 后端版本（thewh1teagle/aec release tag）。
#[cfg(target_os = "windows")]
const AEC_VERSION: &str = "1.0.0";
/// Windows x86_64 预编译包文件名（zip，含 aec.dll + aec.lib + libaec.h）。
#[cfg(target_os = "windows")]
const AEC_WIN_ARTIFACT: &str = "libaec-win-x86-64.zip";
/// 解压后实际要落盘的共享库文件名（Windows）。
#[cfg(target_os = "windows")]
const AEC_LIB_FILENAME: &str = "aec.dll";

#[cfg(target_os = "windows")]
const DEFAULT_CONFIG: &str = include_str!("../config.toml");

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Returns the list of required shared library names for the current platform.
/// Returns an empty slice on non-Windows platforms.
pub fn required_lib_names() -> &'static [&'static str] {
    #[cfg(target_os = "windows")]
    {
        REQUIRED_LIBS
    }
    #[cfg(not(target_os = "windows"))]
    {
        &[]
    }
}

/// Returns the default config.toml content.
#[cfg(target_os = "windows")]
pub fn default_config_toml() -> &'static str {
    DEFAULT_CONFIG
}

/// 解析内嵌默认模板为 AppConfig（`voice.model_catalog` 在 config.toml 缺席时
/// 的目录数据源：用户没初始化语音环境也能浏览可装模型目录）。
#[cfg(target_os = "windows")]
pub fn default_app_config() -> crate::AppConfig {
    toml::from_str(DEFAULT_CONFIG).expect("embedded default config.toml must parse")
}

/// Full auto-setup: config + libraries. Libraries placed next to exe.
#[cfg(target_os = "windows")]
pub fn run(config_path: &Path) -> Result<bool> {
    let dir = exe_dir()?;
    run_in_dir(config_path, &dir)
}

/// Load sherpa-onnx runtime library. Call this before using any engine.
#[cfg(target_os = "windows")]
pub fn init_sherpa(lib_dir: &Path) -> Result<()> {
    let main_lib = lib_dir.join(REQUIRED_LIBS[0]);
    if !main_lib.exists() {
        bail!(
            "Voice runtime not found at {}. Run: nemesisbot voice setup",
            lib_dir.display()
        );
    }
    crate::sherpa::init(&main_lib)
}

/// Non-Windows stub.
#[cfg(not(target_os = "windows"))]
pub fn init_sherpa(_lib_dir: &Path) -> Result<()> {
    bail!("Voice pipeline is only supported on Windows")
}

/// Non-Windows stub.
#[cfg(not(target_os = "windows"))]
pub fn run(_config_path: &Path) -> Result<bool> {
    bail!("Voice pipeline is only supported on Windows")
}

/// 运行库安装进度事件（本地模型页进度条）：下载/解压阶段经回调
/// 上抛，调用方（voice.rs install_runtime）桥到 SSE `voice-setup` progress 事件。
/// pct=None = 总长未知（content_length 缺席），前端退化为不确定条+文本。
#[derive(Debug, Clone)]
pub struct RuntimeProgress {
    /// 阶段：download / extract / load
    pub stage: &'static str,
    /// 0-100；总长未知时 None
    pub pct: Option<f64>,
    /// 人读文本（下载含已收/总量/速度）
    pub message: String,
}

/// 进度回调（跨线程：下载跑在专用 std::thread，闭包需 Send + Sync）。
pub type ProgressSink = Arc<dyn Fn(RuntimeProgress) + Send + Sync>;

/// 无操作进度槽（`run_in_dir` 旧签名共用一条执行路径，调用点零迁移）。
#[cfg(target_os = "windows")]
fn noop_progress() -> ProgressSink {
    Arc::new(|_| {})
}

/// Full auto-setup with explicit library directory.
#[cfg(target_os = "windows")]
pub fn run_in_dir(config_path: &Path, lib_dir: &Path) -> Result<bool> {
    run_in_dir_with_progress(config_path, lib_dir, noop_progress())
}

/// 带进度回调的完整装配（下载百分比/解压/加载阶段全部上抛）。
#[cfg(target_os = "windows")]
pub fn run_in_dir_with_progress(
    config_path: &Path,
    lib_dir: &Path,
    progress: ProgressSink,
) -> Result<bool> {
    if !config_path.exists() {
        tracing::info!("[setup] Creating default config: {}", config_path.display());
        fs::create_dir_all(lib_dir)?;
        fs::write(config_path, DEFAULT_CONFIG)
            .with_context(|| format!("Failed to write config to {}", config_path.display()))?;
    }

    // Read proxy from config
    let proxy_url = crate::config::AppConfig::load_or_default(config_path)
        .models
        .proxy
        .url
        .clone();

    let all_present = REQUIRED_LIBS.iter().all(|lib| lib_dir.join(lib).exists());

    if all_present {
        tracing::info!("[setup] Runtime libraries found.");
        progress(RuntimeProgress {
            stage: "load",
            pct: None,
            message: "运行库已就绪，加载引擎...".to_string(),
        });
    } else {
        // download feature 关：无下载能力，诚实 bail（2 参 stub），不静默。
        #[cfg(feature = "download")]
        {
            tracing::info!(
                "[setup] Downloading sherpa-onnx v{} runtime ...",
                SHERPA_VERSION
            );
            download_runtime_libs(lib_dir, &proxy_url, &sherpa_staging_dir(), &progress)?;
            tracing::info!("[setup] Runtime libraries ready.");
        }
        #[cfg(not(feature = "download"))]
        {
            download_runtime_libs(lib_dir, &proxy_url)?;
        }
    }

    let main_lib = lib_dir.join(REQUIRED_LIBS[0]);
    crate::sherpa::init(&main_lib)?;
    tracing::info!("[setup] sherpa-onnx v{} loaded.", SHERPA_VERSION);

    Ok(!all_present)
}

/// Non-Windows stub.
#[cfg(not(target_os = "windows"))]
pub fn run_in_dir(_config_path: &Path, _lib_dir: &Path) -> Result<bool> {
    bail!("Voice pipeline is only supported on Windows")
}

// ---------------------------------------------------------------------------
// Download & extract (Windows only) — uses async reqwest to avoid
// reqwest::blocking stack overflow (it creates a tokio runtime on the
// calling thread, exhausting the default 2 MB stack).
// ---------------------------------------------------------------------------

/// sherpa 运行时下载暂存目录（归档/.part/解压中间态）。固定全局路径是刻意的：
/// 归档跨进程启动缓存复用。参数化（staging_dir）只服务测试注入——nextest 每测试
/// 独立进程，固定目录会被并行测试互踩（见 bootstrap/tests.rs 的 pid 派生说明）。
#[cfg(all(target_os = "windows", feature = "download"))]
fn sherpa_staging_dir() -> PathBuf {
    std::env::temp_dir().join("nemesis-voice-setup")
}

/// AEC 归档下载暂存目录（独立于 sherpa，同为跨启动缓存复用的固定路径）。
/// pub：生产调用方（voice handler）组装 `download_aec_lib` 第三参用。
/// cfg 只挂 windows 不挂 download：与 `download_aec_lib` 的两 feature 形态
/// 对齐（无 download 时 stub 也收这个参数，引用点不能缺符号）。
#[cfg(target_os = "windows")]
pub fn aec_staging_dir() -> PathBuf {
    std::env::temp_dir().join("nemesis-voice-aec-setup")
}

#[cfg(all(target_os = "windows", feature = "download"))]
fn download_runtime_libs(
    exe_dir: &Path,
    proxy_url: &str,
    staging_dir: &Path,
    progress: &ProgressSink,
) -> Result<()> {
    // BUG-20270101-003：同族串行闸 + 齐备复查——调用方（run_in_dir_with_progress
    // 的 all_present 检查）与本次下载之间无原子性，不同模型变体的安装并发各过
    // 各的 install_locks 键都汇到本叶子；后者拿闸时前者多半已解压完毕，复查
    // 命中即零 HTTP 跳过（闸机制详见 model.rs DOWNLOAD_GATE 注释）。
    let _gate = crate::model::acquire_download_gate();
    if REQUIRED_LIBS.iter().all(|lib| exe_dir.join(lib).exists()) {
        tracing::info!(
            "[setup] Runtime libraries completed by concurrent installer, skipping download."
        );
        return Ok(());
    }
    let exe_dir = exe_dir.to_path_buf();
    let proxy_url = proxy_url.to_string();
    let staging_dir = staging_dir.to_path_buf();
    let progress = progress.clone();
    // Spawn a standalone thread to avoid "Cannot start a runtime from within a runtime"
    // (the caller may already be inside a tokio runtime) and to avoid reqwest::blocking
    // stack overflow (async reqwest + our own runtime is much lighter on stack).
    let handle = std::thread::spawn(move || -> Result<()> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .context("Failed to create tokio runtime")?;

        let urls = [
            format!(
                "https://github.com/k2-fsa/sherpa-onnx/releases/download/v{0}/{1}.tar.bz2",
                SHERPA_VERSION, SHERPA_RELEASE_NAME
            ),
            format!(
                "https://hf-mirror.com/datasets/csukuangfj/sherpa-onnx/resolve/main/{0}.tar.bz2",
                SHERPA_RELEASE_NAME
            ),
        ];

        let mut last_error = None;
        for (idx, url) in urls.iter().enumerate() {
            tracing::info!("Trying: {}", url);
            progress(RuntimeProgress {
                stage: "download",
                pct: Some(0.0),
                message: format!("下载运行库（源 {}/{}）...", idx + 1, urls.len()),
            });
            match rt.block_on(try_download_and_extract(
                url,
                &exe_dir,
                &proxy_url,
                &staging_dir,
                &progress,
            )) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    tracing::warn!("Failed: {}", e);
                    last_error = Some(e);
                }
            }
        }

        bail!(
            "All download sources failed. Last error: {}. \
             Please download sherpa-onnx v{} manually and extract these libraries next to the exe: {}",
            last_error.unwrap_or_else(|| anyhow::anyhow!("unknown error")),
            SHERPA_VERSION,
            REQUIRED_LIBS.join(", ")
        )
    });

    handle
        .join()
        .map_err(|_| anyhow::anyhow!("Download thread panicked"))?
}

#[cfg(all(target_os = "windows", not(feature = "download")))]
fn download_runtime_libs(_exe_dir: &Path, _proxy_url: &str) -> Result<()> {
    bail!(
        "Runtime libraries not found. Build with 'download' feature (default) \
         for automatic download, or copy these libraries next to the exe: {}",
        REQUIRED_LIBS.join(", ")
    )
}

#[cfg(all(target_os = "windows", feature = "download"))]
fn format_speed(bytes_per_sec: f64) -> String {
    if bytes_per_sec >= 1024.0 * 1024.0 {
        format!("{:.1} MB", bytes_per_sec / (1024.0 * 1024.0))
    } else if bytes_per_sec >= 1024.0 {
        format!("{:.0} KB", bytes_per_sec / 1024.0)
    } else {
        format!("{:.0} B", bytes_per_sec)
    }
}

/// 清空并重建解压目录。上一次运行的残留（先前清理被 AV/索引器瞬时句柄
/// 打败而遗留）会让 tar 增量解压出「新旧混合」的库目录——清理必须成功
/// 才能继续。
#[cfg(all(target_os = "windows", feature = "download"))]
fn prepare_extract_dir(dir: &Path) -> Result<()> {
    // 韧性删除（退避重试）+ loud 失败：带着残留目录继续解压 = 新旧混合库，
    // 比中止更糟。NotFound 视为成功（首次下载）。
    nemesis_utils::fsutil::remove_dir_all_retry(dir)
        .with_context(|| format!("清理解压目录失败: {}", dir.display()))?;
    fs::create_dir_all(dir).with_context(|| "创建解压目录失败")?;
    Ok(())
}

/// 代理 URL 日志脱敏（SEC-002 口径）：代理 URL 可携带 userinfo 凭据
///（http://user:pass@host:port），日志/错误上下文只落 scheme 不落完整
/// URL——含 with_context 错误链面（anyhow Display 会把 context 一并打进
/// 日志）。005 期（BUG-20261115-005）为 crate 本地同形态实现，现已收口
/// 到 nemesis_utils::proxy_redact 单一真相源（BUG-20261120-018）；本
/// 包装保留 download 门与 crate 内调用点形态。
#[cfg(feature = "download")]
pub(crate) fn redact_proxy_for_log(proxy_url: &str) -> String {
    nemesis_utils::proxy_redact::redact_proxy_for_log(proxy_url)
}

#[cfg(all(target_os = "windows", feature = "download"))]
async fn try_download_and_extract(
    url: &str,
    exe_dir: &Path,
    proxy_url: &str,
    staging_dir: &Path,
    progress: &ProgressSink,
) -> Result<()> {
    let temp_dir = staging_dir.to_path_buf();
    fs::create_dir_all(&temp_dir)?;

    let archive_name = format!("{}.tar.bz2", SHERPA_RELEASE_NAME);
    let archive_path = temp_dir.join(&archive_name);
    let part_path = temp_dir.join(format!("{}.part", archive_name));

    // Use.part file for download; only promote to final name on success
    let need_download =
        !archive_path.exists() || fs::metadata(&archive_path).map(|m| m.len()).unwrap_or(0) == 0;

    if need_download {
        tracing::info!("Downloading {} ...", archive_name);

        let mut client_builder = reqwest::Client::builder()
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/148.0.0.0 Safari/537.36 Edg/148.0.0.0")
            .timeout(std::time::Duration::from_secs(1800))
            .connect_timeout(std::time::Duration::from_secs(30));

        if !proxy_url.trim().is_empty() {
            let proxy = reqwest::Proxy::all(proxy_url).with_context(|| {
                format!("Invalid proxy URL: {}", redact_proxy_for_log(proxy_url))
            })?;
            tracing::info!("Using proxy: {}", redact_proxy_for_log(proxy_url));
            client_builder = client_builder.proxy(proxy);
        }

        let client = client_builder
            .build()
            .context("Failed to create HTTP client")?;

        let response = client
            .get(url)
            .header("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8,application/signed-exchange;v=b3;q=0.7")
            .header("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8,en-GB;q=0.7,en-US;q=0.6")
            .header("Accept-Encoding", "gzip, deflate, br, zstd")
            .header("Sec-Ch-Ua", r#""Chromium";v="148", "Microsoft Edge";v="148", "Not/A)Brand";v="99""#)
            .header("Sec-Ch-Ua-Mobile", "?0")
            .header("Sec-Ch-Ua-Platform", r#""Windows""#)
            .header("Sec-Fetch-Site", "none")
            .header("Sec-Fetch-Mode", "navigate")
            .header("Sec-Fetch-User", "?1")
            .header("Sec-Fetch-Dest", "document")
            .header("Upgrade-Insecure-Requests", "1")
            .send()
            .await
            .with_context(|| format!("Download failed: {}", url))?;

        if !response.status().is_success() {
            bail!("HTTP {}", response.status());
        }

        let total_size = known_total_size(response.content_length());
        let mut file = fs::File::create(&part_path)
            .with_context(|| format!("Failed to create temp file: {}", part_path.display()))?;
        let mut downloaded: u64 = 0;
        let mut last_report = std::time::Instant::now();
        let mut last_progress = std::time::Instant::now();
        let mut last_downloaded: u64 = 0;

        use std::io::Write;
        let mut stream = response.bytes_stream();
        use futures::StreamExt;

        while let Some(chunk) = stream.next().await {
            let chunk = chunk.context("Failed to read download chunk")?;
            if over_download_cap(downloaded, chunk.len()) {
                drop(file);
                let _ = fs::remove_file(&part_path);
                bail!(
                    "download exceeds size limit (>{} bytes): 拒绝无界下载（镜像载荷异常，已清理残留）",
                    DOWNLOAD_ARCHIVE_MAX_BYTES
                );
            }
            file.write_all(&chunk)?;
            downloaded += chunk.len() as u64;

            // SSE 进度回调：1s 节流（日志保持 5s 稀疏）。
            if last_progress.elapsed() >= std::time::Duration::from_secs(1) {
                let elapsed = last_progress.elapsed().as_secs_f64();
                let speed = (downloaded - last_downloaded) as f64 / elapsed.max(0.001);
                progress(RuntimeProgress {
                    stage: "download",
                    pct: total_size.map(|t| downloaded as f64 / t as f64 * 100.0),
                    message: match total_size {
                        Some(total) => format!(
                            "下载运行库 {:.1} / {:.1} MB（{:.0}%）· {}/s",
                            downloaded as f64 / (1024.0 * 1024.0),
                            total as f64 / (1024.0 * 1024.0),
                            downloaded as f64 / total as f64 * 100.0,
                            format_speed(speed)
                        ),
                        None => format!(
                            "下载运行库 {:.1} MB · {}/s",
                            downloaded as f64 / (1024.0 * 1024.0),
                            format_speed(speed)
                        ),
                    },
                });
                last_progress = std::time::Instant::now();
                last_downloaded = downloaded;
            }

            if last_report.elapsed() >= std::time::Duration::from_secs(5) {
                let elapsed = last_report.elapsed().as_secs_f64();
                let chunk_bytes = downloaded - last_downloaded;
                let speed = if elapsed > 0.0 {
                    chunk_bytes as f64 / elapsed
                } else {
                    0.0
                };
                let speed_str = format_speed(speed);
                if let Some(total) = total_size {
                    let pct = downloaded as f64 / total as f64 * 100.0;
                    tracing::info!(
                        "{:.1} / {:.1} MB ({: >3.0}%)  {}/s",
                        downloaded as f64 / (1024.0 * 1024.0),
                        total as f64 / (1024.0 * 1024.0),
                        pct,
                        speed_str
                    );
                } else {
                    tracing::info!(
                        "{:.1} MB downloaded  {}/s",
                        downloaded as f64 / (1024.0 * 1024.0),
                        speed_str
                    );
                }
                last_report = std::time::Instant::now();
                last_downloaded = downloaded;
            }
        }
        tracing::info!(
            "Download complete: {:.0} MB",
            downloaded as f64 / (1024.0 * 1024.0)
        );

        // Promote.part → final name only after successful download
        nemesis_utils::fsutil::remove_file_retry(&archive_path)?;
        fs::rename(&part_path, &archive_path)
            .with_context(|| "Failed to rename downloaded file")?;
    } else {
        let size = fs::metadata(&archive_path)?.len();
        tracing::info!(
            "Using cached archive: {:.0} MB",
            size as f64 / (1024.0 * 1024.0)
        );
    }

    tracing::info!("Extracting libraries ...");
    progress(RuntimeProgress {
        stage: "extract",
        pct: None,
        message: "下载完成，解压运行库...".to_string(),
    });
    let extract_dir = temp_dir.join("extracted");
    prepare_extract_dir(&extract_dir)?;

    let status = {
        // CREATE_NO_WINDOW：gateway 托盘/无控制台运行（release windows 子
        // 系统）时，console 子进程 tar 会各自弹新控制台（输出
        // 经.output() 收集，不受影响）。
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            std::process::Command::new("tar")
                .args([
                    "-xjf",
                    &archive_path.to_string_lossy(),
                    "-C",
                    &extract_dir.to_string_lossy(),
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .context("Failed to run tar command")?
        }
        #[cfg(not(target_os = "windows"))]
        {
            std::process::Command::new("tar")
                .args([
                    "-xjf",
                    &archive_path.to_string_lossy(),
                    "-C",
                    &extract_dir.to_string_lossy(),
                ])
                .output()
                .context("Failed to run tar command")?
        }
    };

    if !status.status.success() {
        let stderr = nemesis_utils::child_decode::decode_child_output(&status.stderr);
        let _ = nemesis_utils::fsutil::remove_file_retry(&archive_path);
        let _ = nemesis_utils::fsutil::remove_file_retry(&part_path);
        bail!("tar extraction failed: {}", stderr.trim());
    }

    let lib_dir = find_lib_dir(&extract_dir)?;
    copy_libs_from(&lib_dir, exe_dir)?;

    let _ = nemesis_utils::fsutil::remove_dir_all_resilient(&extract_dir);

    Ok(())
}

// ---------------------------------------------------------------------------
// AEC 库下载（Windows only）—— 与 sherpa 运行时独立。
// 从 thewh1teagle/aec 的 GitHub release 下预编译包，解压**只取 aec.dll**
// （丢弃 13MB 的静态.lib）。
// ---------------------------------------------------------------------------

/// 下载 AEC 共享库到 `dst_dir`，返回解压后的 `aec.dll` 路径。
/// 幂等：lib 已存在则跳过。
///
/// `dst_dir` 一般是 `{workspace}/tools/voice/aec/`（与 sherpa 运行时分开，
/// 这样 AEC 模块可独立删除而不影响语音通道）。
///
/// `staging_dir` 归档下载暂存目录（.part/成品归档缓存）：生产传
/// [`aec_staging_dir`]（跨启动缓存复用），测试传 pid 派生目录做隔离
/// （与 `download_runtime_libs` 的 staging 透传同模式——曾因内部硬编码
/// 生产目录，本机真实下载的缓存归档让「不可达代理」测试 0.09s 假成功，
///
#[cfg(all(target_os = "windows", feature = "download"))]
pub fn download_aec_lib(dst_dir: &Path, proxy_url: &str, staging_dir: &Path) -> Result<PathBuf> {
    // BUG-20270101-003：同族串行闸 + 齐备复查。cmd_install_aec（web 层）无任
    // 何闸，双击/多标签并发直通本叶子；原存在性检查从下载线程内上移到拿闸后
    // （单一谓词、时机提前到写路径之前，语义不变）。闸机制详见 model.rs
    // DOWNLOAD_GATE 注释。
    let _gate = crate::model::acquire_download_gate();
    let lib_path = dst_dir.join(AEC_LIB_FILENAME);
    if lib_path.exists() {
        tracing::info!(
            "[aec] {} already present, skipping download.",
            AEC_LIB_FILENAME
        );
        return Ok(lib_path);
    }
    let dst_dir = dst_dir.to_path_buf();
    let proxy_url = proxy_url.to_string();
    let staging_dir = staging_dir.to_path_buf();
    let handle = std::thread::spawn(move || -> Result<PathBuf> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .context("Failed to create tokio runtime")?;

        fs::create_dir_all(&dst_dir)?;

        let urls = [format!(
            "https://github.com/thewh1teagle/aec/releases/download/v{}/{}",
            AEC_VERSION, AEC_WIN_ARTIFACT
        )];

        let mut last_error = None;
        for url in &urls {
            tracing::info!("[aec] Trying: {}", url);
            match rt.block_on(try_download_aec(url, &dst_dir, &proxy_url, &staging_dir)) {
                Ok(p) => return Ok(p),
                Err(e) => {
                    tracing::warn!("[aec] Failed: {}", e);
                    last_error = Some(e);
                }
            }
        }
        bail!(
            "[aec] All download sources failed. Last error: {}. \
             Download {} manually from https://github.com/thewh1teagle/aec/releases \
             and place {} in {}",
            last_error.unwrap_or_else(|| anyhow::anyhow!("unknown error")),
            AEC_WIN_ARTIFACT,
            AEC_LIB_FILENAME,
            dst_dir.display()
        )
    });
    handle
        .join()
        .map_err(|_| anyhow::anyhow!("[aec] Download thread panicked"))?
}

#[cfg(all(target_os = "windows", not(feature = "download")))]
pub fn download_aec_lib(_dst_dir: &Path, _proxy_url: &str, _staging_dir: &Path) -> Result<PathBuf> {
    bail!(
        "AEC lib not found. Build with 'download' feature (default) for automatic \
         download, or copy {} manually next to the exe.",
        AEC_LIB_FILENAME
    )
}

#[cfg(all(target_os = "windows", feature = "download"))]
async fn try_download_aec(
    url: &str,
    dst_dir: &Path,
    proxy_url: &str,
    staging_dir: &Path,
) -> Result<PathBuf> {
    let temp_dir = staging_dir.to_path_buf();
    fs::create_dir_all(&temp_dir)?;

    let archive_path = temp_dir.join(AEC_WIN_ARTIFACT);
    let need_download =
        !archive_path.exists() || fs::metadata(&archive_path).map(|m| m.len()).unwrap_or(0) == 0;
    if need_download {
        download_to(url, &archive_path, proxy_url, AEC_WIN_ARTIFACT).await?;
    } else {
        let size = fs::metadata(&archive_path)?.len();
        tracing::info!("[aec] Using cached archive: {:.0} KB", size as f64 / 1024.0);
    }

    // 解压（zip —— Windows 10+ 的 bsdtar 用 `tar -xf` 可直接解 zip）
    tracing::info!("[aec] Extracting ...");
    let extract_dir = temp_dir.join("extracted");
    prepare_extract_dir(&extract_dir)?;
    let status = {
        // 同上：压掉 console 子进程 tar 的弹窗。
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            std::process::Command::new("tar")
                .args([
                    "-xf",
                    &archive_path.to_string_lossy(),
                    "-C",
                    &extract_dir.to_string_lossy(),
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .context("Failed to run tar command")?
        }
        #[cfg(not(target_os = "windows"))]
        {
            std::process::Command::new("tar")
                .args([
                    "-xf",
                    &archive_path.to_string_lossy(),
                    "-C",
                    &extract_dir.to_string_lossy(),
                ])
                .output()
                .context("Failed to run tar command")?
        }
    };
    if !status.status.success() {
        let stderr = nemesis_utils::child_decode::decode_child_output(&status.stderr);
        let _ = nemesis_utils::fsutil::remove_file_retry(&archive_path);
        bail!("[aec] extraction failed: {}", stderr.trim());
    }

    // 在解压结果里找 aec.dll（包内是 libaec-win-x86-64/aec.dll）
    let dll_src = find_file(&extract_dir, AEC_LIB_FILENAME)?
        .with_context(|| format!("{} not found in extracted archive", AEC_LIB_FILENAME))?;
    fs::create_dir_all(dst_dir)?;
    let dst = dst_dir.join(AEC_LIB_FILENAME);
    fs::copy(&dll_src, &dst)
        .with_context(|| format!("Failed to copy {} to {}", dll_src.display(), dst.display()))?;
    tracing::info!(
        "[aec] installed {} ({:.0} KB)",
        AEC_LIB_FILENAME,
        fs::metadata(&dst)?.len() as f64 / 1024.0
    );
    let _ = nemesis_utils::fsutil::remove_dir_all_resilient(&extract_dir);
    Ok(dst)
}

/// 流式下载 `url` 到 `archive_path`（先写 `.part` 临时文件，成功后再改名）。
#[cfg(all(target_os = "windows", feature = "download"))]
async fn download_to(url: &str, archive_path: &Path, proxy_url: &str, label: &str) -> Result<()> {
    let part_path = archive_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!(
            "{}.part",
            archive_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("download")
        ));

    tracing::info!("[aec] Downloading {} ...", label);

    let mut client_builder = reqwest::Client::builder()
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/148.0.0.0 Safari/537.36 Edg/148.0.0.0")
        .timeout(std::time::Duration::from_secs(1800))
        .connect_timeout(std::time::Duration::from_secs(30));
    if !proxy_url.trim().is_empty() {
        let proxy = reqwest::Proxy::all(proxy_url)
            .with_context(|| format!("Invalid proxy URL: {}", redact_proxy_for_log(proxy_url)))?;
        tracing::info!("[aec] Using proxy: {}", redact_proxy_for_log(proxy_url));
        client_builder = client_builder.proxy(proxy);
    }
    let client = client_builder
        .build()
        .context("Failed to create HTTP client")?;

    let response = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("Download failed: {}", url))?;
    if !response.status().is_success() {
        bail!("HTTP {}", response.status());
    }

    let total_size = known_total_size(response.content_length());
    let mut file = fs::File::create(&part_path)
        .with_context(|| format!("Failed to create temp file: {}", part_path.display()))?;
    let mut downloaded: u64 = 0;
    let mut last_report = std::time::Instant::now();
    let mut last_downloaded: u64 = 0;

    use futures::StreamExt;
    use std::io::Write;
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("Failed to read download chunk")?;
        if over_download_cap(downloaded, chunk.len()) {
            drop(file);
            let _ = fs::remove_file(&part_path);
            bail!(
                "download exceeds size limit (>{} bytes): 拒绝无界下载（镜像载荷异常，已清理残留）",
                DOWNLOAD_ARCHIVE_MAX_BYTES
            );
        }
        file.write_all(&chunk)?;
        downloaded += chunk.len() as u64;

        if last_report.elapsed() >= std::time::Duration::from_secs(5) {
            let elapsed = last_report.elapsed().as_secs_f64();
            let chunk_bytes = downloaded - last_downloaded;
            let speed = if elapsed > 0.0 {
                chunk_bytes as f64 / elapsed
            } else {
                0.0
            };
            let speed_str = format_speed(speed);
            if let Some(total) = total_size {
                let pct = downloaded as f64 / total as f64 * 100.0;
                tracing::info!(
                    "{:.1} / {:.1} MB ({: >3.0}%)  {}/s",
                    downloaded as f64 / (1024.0 * 1024.0),
                    total as f64 / (1024.0 * 1024.0),
                    pct,
                    speed_str
                );
            } else {
                tracing::info!(
                    "[aec] {:.1} MB downloaded  {}/s",
                    downloaded as f64 / (1024.0 * 1024.0),
                    speed_str
                );
            }
            last_report = std::time::Instant::now();
            last_downloaded = downloaded;
        }
    }
    tracing::info!(
        "[aec] Download complete: {:.0} KB",
        downloaded as f64 / 1024.0
    );
    drop(file); // Windows 上 rename 前关掉句柄

    nemesis_utils::fsutil::remove_file_retry(archive_path)?;
    fs::rename(&part_path, archive_path).with_context(|| "Failed to rename downloaded file")?;
    Ok(())
}

/// 在 `root` 下递归找第一个名为 `name` 的文件。
#[cfg(target_os = "windows")]
fn find_file(root: &Path, name: &str) -> Result<Option<PathBuf>> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            // 链接条目不入栈（BUG-20261110-059 同族）：Path::is_dir() 跟随
            // 链接，解压目录内链接环下 stack 无限增长死循环。
            if entry.file_type().map(|t| t.is_symlink()).unwrap_or(true) {
                continue;
            }
            if path.is_dir() {
                stack.push(path);
            } else if path.file_name().and_then(|n| n.to_str()) == Some(name) {
                return Ok(Some(path));
            }
        }
    }
    Ok(None)
}

#[cfg(target_os = "windows")]
fn find_lib_dir(extract_dir: &Path) -> Result<PathBuf> {
    let primary = extract_dir.join(SHERPA_RELEASE_NAME).join("lib");
    if primary.is_dir() {
        return Ok(primary);
    }

    let secondary = extract_dir.join("lib");
    if secondary.is_dir() {
        return Ok(secondary);
    }

    if let Ok(entries) = fs::read_dir(extract_dir) {
        for entry in entries.flatten() {
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                let candidate = entry.path().join("lib");
                if candidate.is_dir() && dir_has_any_target_lib(&candidate) {
                    return Ok(candidate);
                }
                if let Ok(sub_entries) = fs::read_dir(entry.path()) {
                    for sub in sub_entries.flatten() {
                        if sub.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                            let sub_lib = sub.path().join("lib");
                            if sub_lib.is_dir() && dir_has_any_target_lib(&sub_lib) {
                                return Ok(sub_lib);
                            }
                        }
                    }
                }
            }
        }
    }

    bail!(
        "Could not find lib/ directory in extracted archive at {}",
        extract_dir.display()
    )
}

#[cfg(target_os = "windows")]
fn dir_has_any_target_lib(dir: &Path) -> bool {
    REQUIRED_LIBS.iter().any(|lib| dir.join(lib).exists())
}

#[cfg(target_os = "windows")]
fn copy_libs_from(src_dir: &Path, dst_dir: &Path) -> Result<()> {
    for lib in REQUIRED_LIBS {
        let src = src_dir.join(lib);
        let dst = dst_dir.join(lib);
        if src.exists() {
            fs::copy(&src, &dst).with_context(|| {
                format!("Failed to copy {} to {}", src.display(), dst.display())
            })?;
            let size = fs::metadata(&dst)?.len();
            tracing::info!("{} ({:.1} MB)", lib, size as f64 / (1024.0 * 1024.0));
        } else {
            bail!("Required library not found in archive: {}", lib);
        }
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn exe_dir() -> Result<PathBuf> {
    std::env::current_exe()
        .context("Failed to get exe path")?
        .parent()
        .map(|p| p.to_path_buf())
        .context("Failed to get exe directory")
}

#[cfg(test)]
mod tests;

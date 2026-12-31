//! Model download and path management
//!
//! Reads model sources from config.toml, downloads from configured mirror on first use.
//! Models stored in {data_dir}/{category}/{model_name}/

use anyhow::{Context, Result};
use std::cell::RefCell;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::config::{AppConfig, ModelSource};

/// 下载落盘总帽（下载帽家族对齐：vm/install `MAX_DOWNLOAD_BYTES` /
/// bootstrap `DOWNLOAD_ARCHIVE_MAX_BYTES` 同款双缝形态——家族纪律 =
/// Content-Length 谎报/缺席的响应不许无限落盘）。合法最大语音模型条目
/// GB 量级，4GiB 覆盖合法矩阵裕量充分。
#[cfg(not(test))]
const MAX_MODEL_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
// 测试帽 8MB：帽闸测试用 >8MB 流；既有 4MB midstream-flush 测试必须在帽内。
#[cfg(test)]
const MAX_MODEL_FILE_BYTES: u64 = 8 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Progress reporting — thread-local callback for UI progress updates
// ---------------------------------------------------------------------------

thread_local! {
    static PROGRESS_CB: RefCell<Option<Box<dyn Fn(&str) + Send + 'static>>> = RefCell::new(None);
}

/// Set a progress callback for the current thread's download operations.
/// Called with messages like "model.onnx... 70% (217.4/310.5 MB, 7066 KB/s)".
pub fn set_progress(cb: Option<Box<dyn Fn(&str) + Send + 'static>>) {
    PROGRESS_CB.with(|p| *p.borrow_mut() = cb);
}

fn report_progress(msg: &str) {
    PROGRESS_CB.with(|p| {
        if let Some(ref cb) = *p.borrow() {
            cb(msg);
        }
    });
}

/// 把模型清单的 `local` 字段钉死在模型目录内。
///
/// 拒绝：空 / 绝对路径 / 盘符或冒号 / 根前缀 / 任何非 Normal 组件
/// （`..`、`.`）；反斜杠先归一为 `/`。同族位点全部有闸（image_gen
/// sanitize_rel / cluster safe_relative_path / forge slugify_skill_name /
/// guest bulk safe_entry_rel），模型清单此前是唯一漏网——`local` 来自
/// 本地配置 JSON（可被工作区写工具篡改），裸 join = 把远端下载字节写到
/// 任意路径的围栏逃逸链。返回 None = 非法（调用方诚实报错，不猜）。
fn sanitize_model_local(local: &str) -> Option<PathBuf> {
    let norm = local.replace('\\', "/");
    if norm.is_empty() || norm.starts_with('/') || norm.contains(':') {
        return None;
    }
    let p = PathBuf::from(&norm);
    if p.is_absolute()
        || p.components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return None;
    }
    Some(p)
}

/// Check if a model directory has at least the expected files.
fn check_model_files(dir: &Path, expected_files: &[(&str, &str)]) -> bool {
    if !dir.exists() {
        return false;
    }
    expected_files.iter().all(|(local, _)| {
        // 非法 local 视为缺失 → 走下载臂诚实报错，而非拿穿越路径探测
        // 工作区外文件存在性。
        match sanitize_model_local(local) {
            Some(rel) => dir.join(rel).exists(),
            None => false,
        }
    })
}

/// Build download URL from mirror base + repo + filename
fn build_url(mirror_base: &str, repo: &str, filename: &str) -> String {
    format!(
        "{}/{}/resolve/main/{}",
        mirror_base.trim_end_matches('/'),
        repo,
        filename
    )
}

/// Ensure STT model is ready. Returns the model directory path.
pub fn ensure_stt_model(cfg: &AppConfig) -> Result<PathBuf> {
    let model_name = &cfg.stt.model_name;
    let dir = cfg.model_dir().join("stt").join(model_name);

    // 类别内复合查找（跨类别同名条目不串扰，与 model_source_installed 同判据）
    let source = cfg.find_model_source_in("stt", model_name);
    let files: Vec<(&str, &str)> = source
        .map(|s| {
            s.files
                .iter()
                .map(|f| (f.local.as_str(), f.remote.as_str()))
                .collect()
        })
        .unwrap_or_default();

    if !files.is_empty() && check_model_files(&dir, &files) {
        tracing::info!("[STT] Model '{}' found at {}", model_name, dir.display());
        return Ok(dir);
    }

    if !cfg.models.auto_download {
        anyhow::bail!(
            "STT model '{}' not found at {} and auto_download is disabled",
            model_name,
            dir.display()
        );
    }

    let source = source.context(format!(
        "STT model '{}' not found in config [models.sources]. Add it to config.toml.",
        model_name
    ))?;
    if source.files.is_empty() {
        // `files = []` 是合法 TOML（serde 不拒），此前零跑
        // 下载后无条件 Ok(dir)——Ready 假成功（目录恒空，下游装载必炸且伪装成
        // 已就绪）。与 ensure_vad_model及
        // model_source_installed「空 files = 无法验证 = 未安装」判据对齐。
        anyhow::bail!(
            "STT model source '{}' declares no files in config [models.sources]; add the file list",
            model_name
        );
    }

    download_model_files(
        &cfg.models.mirror.base,
        &source.name,
        &source.repo,
        &source.files,
        &dir,
        &cfg.models.proxy.url,
    )?;

    Ok(dir)
}

/// Ensure streaming STT model is ready (realtime). Returns the model directory.
pub fn ensure_stt_stream_model(cfg: &AppConfig) -> Result<PathBuf> {
    let model_name = &cfg.stt_stream.model_name;
    let dir = cfg.model_dir().join("stt_stream").join(model_name);

    // 类别内复合查找（同 ensure_stt_model）
    let source = cfg.find_model_source_in("stt_stream", model_name);
    let files: Vec<(&str, &str)> = source
        .map(|s| {
            s.files
                .iter()
                .map(|f| (f.local.as_str(), f.remote.as_str()))
                .collect()
        })
        .unwrap_or_default();

    if !files.is_empty() && check_model_files(&dir, &files) {
        tracing::info!(
            "[STT-STREAM] Model '{}' found at {}",
            model_name,
            dir.display()
        );
        return Ok(dir);
    }

    if !cfg.models.auto_download {
        anyhow::bail!(
            "Streaming STT model '{}' not found at {} and auto_download is disabled",
            model_name,
            dir.display()
        );
    }

    let source = source.context(format!(
        "Streaming STT model '{}' not found in config [models.sources]. Add it to config.toml.",
        model_name
    ))?;
    if source.files.is_empty() {
        // 同 ensure_stt_model——空 files 零跑下载后
        // 无条件 Ok(dir) = Ready 假成功；诚实 bail 对齐 VAD（BUG-145）判据。
        anyhow::bail!(
            "Streaming STT model source '{}' declares no files in config [models.sources]; add the file list",
            model_name
        );
    }

    download_model_files(
        &cfg.models.mirror.base,
        &source.name,
        &source.repo,
        &source.files,
        &dir,
        &cfg.models.proxy.url,
    )?;

    Ok(dir)
}

/// 只探测不下载：流式 STT 模型四件套齐才返回目录（realtime 管线启动用）。
/// 缺件 = None——管线侧 warn 降级为仅离线识别，**绝不在这里触发下载**
/// （60s 级下载阻塞采集线程；安装走 install_model 的显式入口）。
pub fn probe_stt_stream_model(cfg: &AppConfig) -> Option<PathBuf> {
    let dir = cfg
        .model_dir()
        .join("stt_stream")
        .join(&cfg.stt_stream.model_name);
    let ready = [
        crate::stt_stream::STREAM_ENCODER_FILE,
        crate::stt_stream::STREAM_DECODER_FILE,
        crate::stt_stream::STREAM_JOINER_FILE,
        crate::stt_stream::STREAM_TOKENS_FILE,
    ]
    .iter()
    .all(|f| dir.join(f).exists());
    ready.then_some(dir)
}

/// Ensure VAD model is ready. Returns the model file path (not directory).
pub fn ensure_vad_model(cfg: &AppConfig) -> Result<PathBuf> {
    let model_name = &cfg.vad.model_name;
    let dir = cfg.model_dir().join("vad").join(model_name);

    // 类别内复合查找（同 ensure_stt_model）
    let source = cfg.find_model_source_in("vad", model_name);
    let files: Vec<(&str, &str)> = source
        .map(|s| {
            s.files
                .iter()
                .map(|f| (f.local.as_str(), f.remote.as_str()))
                .collect()
        })
        .unwrap_or_default();

    if !files.is_empty() && check_model_files(&dir, &files) {
        let model_file = dir.join(files[0].0);
        tracing::info!(
            "[VAD] Model '{}' found at {}",
            model_name,
            model_file.display()
        );
        return Ok(model_file);
    }

    if !cfg.models.auto_download {
        anyhow::bail!(
            "VAD model '{}' not found and auto_download is disabled",
            model_name
        );
    }

    let source = source.context(format!(
        "VAD model '{}' not found in config [models.sources]. Add it to config.toml.",
        model_name
    ))?;
    if source.files.is_empty() {
        // `files = []` 是合法 TOML 值（serde 不拒），此处
        // 裸索引 files[0] 曾在下载空跑后 panic（index out of bounds），报错
        // 零引导性。诚实 bail 指向 config 修复路径；与 model_source_installed
        // 「空 files = 无法验证 = 未安装」的判据一致。
        anyhow::bail!(
            "VAD model source '{}' declares no files in config [models.sources]; add the file list",
            model_name
        );
    }

    download_model_files(
        &cfg.models.mirror.base,
        &source.name,
        &source.repo,
        &source.files,
        &dir,
        &cfg.models.proxy.url,
    )?;

    // Return the first file (the model itself)——同一净化闸（消费点与
    // check/download 同源，防「检查侧合法、返回侧穿越」错位）。
    let rel = sanitize_model_local(&source.files[0].local)
        .ok_or_else(|| anyhow::anyhow!("unsafe local path in model manifest entry"))?;
    Ok(dir.join(rel))
}

/// Ensure TTS model is ready. Returns the model directory path.
pub fn ensure_tts_model(cfg: &AppConfig) -> Result<PathBuf> {
    let model_name = &cfg.tts.model_name;
    let dir = cfg.model_dir().join("tts").join(model_name);

    // 类别内复合查找（同 ensure_stt_model）
    let source = cfg.find_model_source_in("tts", model_name);
    let files: Vec<(&str, &str)> = source
        .map(|s| {
            s.files
                .iter()
                .map(|f| (f.local.as_str(), f.remote.as_str()))
                .collect()
        })
        .unwrap_or_default();

    if !files.is_empty() && check_model_files(&dir, &files) {
        tracing::info!("[TTS] Model '{}' found at {}", model_name, dir.display());
        return Ok(dir);
    }

    if !cfg.models.auto_download {
        anyhow::bail!(
            "TTS model '{}' not found and auto_download is disabled",
            model_name
        );
    }

    let source = source.context(format!(
        "TTS model '{}' not found in config [models.sources]. Add it to config.toml.",
        model_name
    ))?;
    if source.files.is_empty() {
        // 同 ensure_stt_model——空 files 零跑下载后
        // 无条件 Ok(dir) = Ready 假成功；诚实 bail 对齐 VAD（BUG-145）判据。
        anyhow::bail!(
            "TTS model source '{}' declares no files in config [models.sources]; add the file list",
            model_name
        );
    }

    download_model_files(
        &cfg.models.mirror.base,
        &source.name,
        &source.repo,
        &source.files,
        &dir,
        &cfg.models.proxy.url,
    )?;

    Ok(dir)
}

/// Ensure punctuation model is ready. Returns the model directory path.
pub fn ensure_punct_model(cfg: &AppConfig) -> Result<PathBuf> {
    let model_name = &cfg.punct.model_name;
    let dir = cfg.model_dir().join("punct").join(model_name);

    // 类别内复合查找（同 ensure_stt_model）
    let source = cfg.find_model_source_in("punct", model_name);
    let files: Vec<(&str, &str)> = source
        .map(|s| {
            s.files
                .iter()
                .map(|f| (f.local.as_str(), f.remote.as_str()))
                .collect()
        })
        .unwrap_or_default();

    if !files.is_empty() && check_model_files(&dir, &files) {
        tracing::info!("[Punct] Model '{}' found at {}", model_name, dir.display());
        return Ok(dir);
    }

    if !cfg.models.auto_download {
        anyhow::bail!(
            "Punctuation model '{}' not found and auto_download is disabled",
            model_name
        );
    }

    let source = source.context(format!(
        "Punctuation model '{}' not found in config [models.sources]. Add it to config.toml.",
        model_name
    ))?;
    if source.files.is_empty() {
        // 同 ensure_stt_model——空 files 零跑下载后
        // 无条件 Ok(dir) = Ready 假成功；诚实 bail 对齐 VAD（BUG-145）判据。
        anyhow::bail!(
            "Punctuation model source '{}' declares no files in config [models.sources]; add the file list",
            model_name
        );
    }

    download_model_files(
        &cfg.models.mirror.base,
        &source.name,
        &source.repo,
        &source.files,
        &dir,
        &cfg.models.proxy.url,
    )?;

    Ok(dir)
}

/// Ensure speaker embedding model is ready. Returns the model directory path.
pub fn ensure_speaker_model(cfg: &AppConfig) -> Result<PathBuf> {
    let model_name = &cfg.speaker.model_name;
    let dir = cfg.model_dir().join("speaker").join(model_name);

    // 类别内复合查找（同 ensure_stt_model）
    let source = cfg.find_model_source_in("speaker", model_name);
    let files: Vec<(&str, &str)> = source
        .map(|s| {
            s.files
                .iter()
                .map(|f| (f.local.as_str(), f.remote.as_str()))
                .collect()
        })
        .unwrap_or_default();

    if !files.is_empty() && check_model_files(&dir, &files) {
        tracing::info!(
            "[Speaker] Model '{}' found at {}",
            model_name,
            dir.display()
        );
        return Ok(dir);
    }

    if !cfg.models.auto_download {
        anyhow::bail!(
            "Speaker model '{}' not found and auto_download is disabled",
            model_name
        );
    }

    let source = source.context(format!(
        "Speaker model '{}' not found in config [models.sources]. Add it to config.toml.",
        model_name
    ))?;
    if source.files.is_empty() {
        // 同 ensure_stt_model——空 files 零跑下载后
        // 无条件 Ok(dir) = Ready 假成功；诚实 bail 对齐 VAD（BUG-145）判据。
        anyhow::bail!(
            "Speaker model source '{}' declares no files in config [models.sources]; add the file list",
            model_name
        );
    }

    download_model_files(
        &cfg.models.mirror.base,
        &source.name,
        &source.repo,
        &source.files,
        &dir,
        &cfg.models.proxy.url,
    )?;

    Ok(dir)
}

// ---------------------------------------------------------------------------
// Install-by-name 通路（模型设置弹窗）
// ---------------------------------------------------------------------------

/// Per-source 安装态判定（`voice.model_catalog` / `voice.set_model` 的统一定义）：
/// 该 (category, name) source 声明的全部文件都已落地且非空目录布局成立——与
/// `ensure_model_core` 的本地命中同判（弱于「任一.onnx 在场」的子目录扫描，
/// 半截下载不会误报已安装）。空 files 列表 = 无法验证 = 未安装。
pub fn model_source_installed(cfg: &AppConfig, category: &str, name: &str) -> bool {
    let Some(source) = cfg
        .models
        .sources
        .iter()
        .find(|s| s.name == name && s.category == category)
    else {
        return false;
    };
    if source.files.is_empty() {
        return false;
    }
    let dir = cfg.model_dir().join(category).join(name);
    let files: Vec<(&str, &str)> = source
        .files
        .iter()
        .map(|f| (f.local.as_str(), f.remote.as_str()))
        .collect();
    check_model_files(&dir, &files)
}

/// 按 (category, name) 安装指定模型变体（install-by-name）。**不改**
/// `cfg.<category>.model_name`——装好 ≠ 启用，设为当前是 `voice.set_model`
/// 的职责（两步解耦，与现有六个 `ensure_*_model`「装配置默认变体」并存）。
pub fn ensure_model_by_name(cfg: &AppConfig, category: &str, name: &str) -> Result<PathBuf> {
    // 复合键 (category, name) 精确命中——与 model_source_installed 同判据。
    // 旧形态 name-only 查找在跨类别同名配置（sources 数组合法形态）下会被
    // 先声明的他类条目挡住：catalog 显示未安装（复合判定正确）而点安装恒
    // bail，合法条目安装死锁。fallback 文案保留「同名只在他类」的引导信息。
    let source = cfg
        .models
        .sources
        .iter()
        .find(|s| s.name == name && s.category == category)
        .with_context(
            || match cfg.models.sources.iter().find(|s| s.name == name) {
                Some(other) => format!(
                    "模型 '{name}' 只在类别 '{}' 中声明，不在请求的类别 '{category}' 中",
                    other.category
                ),
                None => format!("模型 '{name}' 不在 config [models.sources] 目录中"),
            },
        )?;
    ensure_model_core(cfg, source)
}

/// ensure_*_model 共享内核（`ensure_model_by_name` 专用，避免第七份复制）：
/// 本地命中短路 → auto_download 门 → 下载。接收入口已复合键验证的 source，
/// 不再内部二次 find（旧形态 name-only 二次查找在跨类别同名配置下会取错
/// files/repo，把别的类别的文件清单装进本类别目录）。现有六个
/// `ensure_*_model` 保持原样不动（错误文案 / 日志前缀各自定制，VAD 还返回
/// 文件路径而非目录），不为去重而动已验证代码。
fn ensure_model_core(cfg: &AppConfig, source: &ModelSource) -> Result<PathBuf> {
    let category = source.category.as_str();
    let model_name = source.name.as_str();
    let dir = cfg.model_dir().join(category).join(model_name);

    // 空 files = 无法验证 = 未安装（BUG-145 家族判据，与六个 ensure_*_model
    // 及 model_source_installed 对齐）：不拦则零跑下载后无条件 Ok 空目录，
    // Ready 假成功（下游装载必炸且伪装成已就绪）。
    if source.files.is_empty() {
        anyhow::bail!(
            "Model '{}' (category '{}') declares no files in config [models.sources]; add the file list",
            model_name,
            category
        );
    }

    let files: Vec<(&str, &str)> = source
        .files
        .iter()
        .map(|f| (f.local.as_str(), f.remote.as_str()))
        .collect();

    if check_model_files(&dir, &files) {
        tracing::info!(
            "[{}] Model '{}' found at {}",
            category,
            model_name,
            dir.display()
        );
        return Ok(dir);
    }

    if !cfg.models.auto_download {
        anyhow::bail!(
            "Model '{}' (category '{}') not found and auto_download is disabled",
            model_name,
            category
        );
    }

    download_model_files(
        &cfg.models.mirror.base,
        &source.name,
        &source.repo,
        &source.files,
        &dir,
        &cfg.models.proxy.url,
    )?;

    Ok(dir)
}

/// BUG-20270101-003：模型/运行库/AEC 三类下载的进程内全局串行闸。三个下载
/// 叶子（`download_model_files` / `bootstrap::download_runtime_libs` /
/// `bootstrap::download_aec_lib`）都是无原子性的 check-then-download，而调用
/// 方分属 web 层互不覆盖的锁族（install_locks 按模型变体键 / stt/tts engine
/// gate / speaker 启动无闸 / install_aec 无闸）：同进程并发对（设置页安装 ∥
/// 语音管线首启、双击安装）会同时进下载臂——两个写者交错写同一 `.part`
/// （append 模式各自推进文件指针），每写者的字节对账各自通过，rename 改名
/// 成功（std 打开带 FILE_SHARE_DELETE）→ 交错产物以正确字节数落为最终文件，
/// 而齐备判据（check_model_files / lib exists）是存在性检查 → 垃圾文件被
/// 永久缓存为「已安装」。拿闸后先做齐备复查（double-check）：并发后者拿到
/// 闸时前者多半已 rename 完毕 → 零 HTTP 跳过；确实都缺再顺序下载。跨进程
/// （CLI voice setup ∥ gateway）不在此闸内，属残余面（需工作区级文件锁，
/// 未做，如实注记）。
#[cfg(feature = "download")]
static DOWNLOAD_GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 取下载串行闸（毒锁不扩散：持有者 panic 后照常取内值——一次下载失败不该
/// 让后续安装永久锁死，与 tts.rs Drop 的 poison-ignoring 同纪律）。
#[cfg(feature = "download")]
pub(crate) fn acquire_download_gate() -> std::sync::MutexGuard<'static, ()> {
    DOWNLOAD_GATE.lock().unwrap_or_else(|p| p.into_inner())
}

/// Download all files for a model from the configured mirror with resume support.
/// Downloads to `.part` temp files, renames to final name on completion.
///
/// 整个下载体在独立 std 线程上执行：reqwest::blocking 的 Client 在函数返回时
/// drop，其内部 runtime 的关闭需要 block——调用线程若在 tokio runtime context
/// （CLI `voice download` 的 main.rs 同步段、网关语音管线 create_detector），
/// drop 即 panic（bootstrap.rs 运行库下载有同坑的独立线程
/// 先例）。thread_local 进度回调 take-and-move 进下载线程（Box 装回新线程的
/// thread_local），调用方 set_progress 的 SSE 进度链路保持不变。
#[cfg(feature = "download")]
fn download_model_files(
    mirror_base: &str,
    model_name: &str,
    repo: &str,
    files: &[crate::config::ModelFile],
    target_dir: &Path,
    proxy_url: &str,
) -> Result<()> {
    // BUG-20270101-003：串行闸 + 拿闸后齐备复查——等待期间并发安装可能已把
    // 同一模型装好（跨锁族并发对，见 DOWNLOAD_GATE 注释），命中即零 HTTP
    // 跳过；部分齐备（缺个别文件）不命中，照常进下载体按文件跳过续装。
    // 谓词刻意不用 check_model_files（存在性检查，会把零字节占位当齐备）而
    // 与下载体的逐文件判定精确同源：exists + size > 0（零字节 = 缺失重下，
    // 见下方下载体与 zero_byte 既有测试）——复查弱于执行体就会把占位文件
    // 短路成假成功。
    let _gate = acquire_download_gate();
    let all_ready = files.iter().all(|f| {
        let Some(rel) = sanitize_model_local(&f.local) else {
            return false;
        };
        let p = target_dir.join(rel);
        p.is_file() && std::fs::metadata(&p).map(|m| m.len() > 0).unwrap_or(false)
    });
    if all_ready {
        let msg = format!("{} 已由并行安装完成，跳过下载", model_name);
        tracing::info!("[{}] {}", model_name, msg);
        report_progress(&msg);
        return Ok(());
    }

    let progress_cb = PROGRESS_CB.with(|p| p.borrow_mut().take());
    let mirror_base = mirror_base.to_string();
    let model_name = model_name.to_string();
    let repo = repo.to_string();
    let files = files.to_vec();
    let target_dir = target_dir.to_path_buf();
    let proxy_url = proxy_url.to_string();

    let handle = std::thread::spawn(move || {
        PROGRESS_CB.with(|p| *p.borrow_mut() = progress_cb);
        download_model_files_inner(
            &mirror_base,
            &model_name,
            &repo,
            &files,
            &target_dir,
            &proxy_url,
        )
    });
    handle
        .join()
        .map_err(|_| anyhow::anyhow!("Model download thread panicked"))?
}

/// 下载主体（[`download_model_files`] 的独立线程执行体，参数已 owned 化）。
#[cfg(feature = "download")]
fn download_model_files_inner(
    mirror_base: &str,
    model_name: &str,
    repo: &str,
    files: &[crate::config::ModelFile],
    target_dir: &Path,
    proxy_url: &str,
) -> Result<()> {
    fs::create_dir_all(target_dir)
        .with_context(|| format!("Failed to create directory: {}", target_dir.display()))?;

    let source = if repo.is_empty() { "direct URL" } else { repo };
    tracing::info!("[{}] Downloading from {} ...", model_name, source);
    report_progress(&format!("开始下载 {} ...", model_name));

    let mut client_builder = reqwest::blocking::Client::builder()
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/148.0.0.0 Safari/537.36 Edg/148.0.0.0")
        .timeout(std::time::Duration::from_secs(600))
        .connect_timeout(std::time::Duration::from_secs(30));

    if !proxy_url.trim().is_empty() {
        let proxy = reqwest::Proxy::all(proxy_url).with_context(|| {
            format!(
                "Invalid proxy URL: {}",
                crate::bootstrap::redact_proxy_for_log(proxy_url)
            )
        })?;
        tracing::info!(
            "Using proxy: {}",
            crate::bootstrap::redact_proxy_for_log(proxy_url)
        );
        client_builder = client_builder.proxy(proxy);
    }

    let client = client_builder
        .build()
        .context("Failed to create HTTP client")?;

    for file in files {
        let rel = sanitize_model_local(&file.local).ok_or_else(|| {
            anyhow::anyhow!(
                "model manifest entry has unsafe local path: {:?} (must be a relative path \
                 without drive/root/'..'/'.')",
                file.local
            )
        })?;
        let target_file = target_dir.join(&rel);
        // Create parent directories for files in subdirectories (e.g., dict/file)
        if let Some(parent) = target_file.parent() {
            let _ = fs::create_dir_all(parent);
        }

        // Final file exists = fully downloaded before, skip
        if target_file.exists() {
            let size = fs::metadata(&target_file)?.len();
            if size > 0 {
                let msg = format!(
                    "{} (已存在, {:.1} MB)",
                    file.local,
                    size as f64 / (1024.0 * 1024.0)
                );
                tracing::info!("{}", msg);
                report_progress(&msg);
                continue;
            }
        }

        let url = if !file.url.is_empty() {
            file.url.clone()
        } else {
            build_url(mirror_base, repo, &file.remote)
        };

        let part_file = {
            let mut p = target_file.as_os_str().to_owned();
            p.push(".part");
            PathBuf::from(p)
        };

        download_file_resume(&client, &url, &target_file, &part_file, &file.local)?;
    }

    tracing::info!("[{}] Download complete.", model_name);
    report_progress(&format!("{} 下载完成", model_name));
    Ok(())
}

/// Get remote file size via HEAD request. Returns None if not available.
#[cfg(feature = "download")]
fn get_remote_size(client: &reqwest::blocking::Client, url: &str) -> Option<u64> {
    let resp = client.head(url).send().ok()?;
    if !resp.status().is_success() {
        return None;
    }
    content_length_to_total(
        resp.headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()),
    )
}

/// 解析 Content-Length 为总大小，Some(0) 归一为 None（BUG-20261205-070：
/// 服务器谎报空长度视作未知——Some(0) 会让 part_disposition 误判 TooLarge
/// 删掉合法续传 part、stream_to_file 进度除零出 inf%；与
/// bootstrap::known_total_size 同族纪律）。
#[cfg(feature = "download")]
fn content_length_to_total(raw: Option<&str>) -> Option<u64> {
    raw.and_then(|v| v.parse().ok()).filter(|t| *t > 0)
}

/// Existing `.part` file disposition relative to the remote file (纯函数，
/// 单测钉死——BUG-20261117-080 三态决策)。
#[cfg(feature = "download")]
#[derive(Debug, PartialEq, Eq)]
enum PartDisposition {
    /// existing == remote：part 完整，直接 rename 收尾。
    Complete,
    /// existing > remote：远端文件已换版本（re-release 变小），旧内容
    /// 不可信，删 part 全量重下（本通道零 hash 校验，尺寸是唯一对账手段）。
    TooLarge,
    /// existing < remote 或 remote 未知：Range 续传。
    Resume,
}

/// BUG-20261117-080：part 文件处置决策（单一真相源，调用方与测试同源）。
#[cfg(feature = "download")]
fn part_disposition(existing: u64, remote: Option<u64>) -> PartDisposition {
    match remote {
        Some(t) if existing == t => PartDisposition::Complete,
        Some(t) if existing > t => PartDisposition::TooLarge,
        _ => PartDisposition::Resume,
    }
}

/// Download a single file with resume support.
/// Downloads to `part_file`, renames to `target_file` on completion.
/// If `part_file` exists, resumes from its current size using HTTP Range.
#[cfg(feature = "download")]
fn download_file_resume(
    client: &reqwest::blocking::Client,
    url: &str,
    target_file: &Path,
    part_file: &Path,
    display_name: &str,
) -> Result<()> {
    let existing_size = if part_file.exists() {
        fs::metadata(part_file).map(|m| m.len()).unwrap_or(0)
    } else {
        0
    };

    let total_size = get_remote_size(client, url);

    // 总帽预检（第一道闸）：声明总长超帽诚实拒，不进下载循环
    // （vm/install 同族形态；帽 = MAX_MODEL_FILE_BYTES）。
    if let Some(t) = total_size
        && t > MAX_MODEL_FILE_BYTES
    {
        anyhow::bail!(
            "下载总帽预检：{} 声明 {} 字节 > 帽 {} 字节",
            display_name,
            t,
            MAX_MODEL_FILE_BYTES
        );
    }

    // Try resuming if we have a partial file
    if existing_size > 0 {
        match part_disposition(existing_size, total_size) {
            // Check if already complete
            PartDisposition::Complete => {
                fs::rename(part_file, target_file)
                    .with_context(|| format!("Failed to rename {}", display_name))?;
                let msg = format!(
                    "{} (完整, {:.1} MB)",
                    display_name,
                    existing_size as f64 / (1024.0 * 1024.0)
                );
                tracing::info!("{}", msg);
                report_progress(&msg);
                return Ok(());
            }
            // BUG-20261117-080：part 比远端还大 = 远端文件已换版本（re-release
            // 变小），旧 part 内容不可信——本通道下载零 hash 校验，旧实现
            // `>=` 直接 rename 会拿旧版本文件冒充新远端文件落盘。删 part
            // fall-through 全量重下。
            PartDisposition::TooLarge => {
                tracing::warn!(
                    "{} part file {:.1} MB larger than remote {:.1} MB — remote file changed, restarting download",
                    display_name,
                    existing_size as f64 / (1024.0 * 1024.0),
                    total_size.map_or(0.0, |t| t as f64 / (1024.0 * 1024.0))
                );
                let _ = fs::remove_file(part_file);
            }
            // existing < remote（或 remote 未知）：Range 续传。
            PartDisposition::Resume => {
                let range_header = format!("bytes={}-", existing_size);
                let resp = client
                    .get(url)
                    .header(reqwest::header::RANGE, &range_header)
                    .send()
                    .with_context(|| format!("Failed to download: {}", url))?;

                if resp.status() == reqwest::StatusCode::PARTIAL_CONTENT {
                    let remaining = total_size.map_or("?".to_string(), |t| {
                        format!("{:.1} MB", (t - existing_size) as f64 / (1024.0 * 1024.0))
                    });
                    let msg = format!(
                        "{} (续传 {:.1} MB, 剩余 {})",
                        display_name,
                        existing_size as f64 / (1024.0 * 1024.0),
                        remaining
                    );
                    tracing::info!(
                        "{} <- {} (resuming from {:.1} MB, {} remaining)",
                        display_name,
                        url,
                        existing_size as f64 / (1024.0 * 1024.0),
                        remaining
                    );
                    report_progress(&msg);

                    let mut file = fs::OpenOptions::new()
                        .append(true)
                        .open(part_file)
                        .with_context(|| {
                            format!("Failed to open for append: {}", part_file.display())
                        })?;

                    stream_to_file(&mut file, resp, existing_size, total_size, display_name)?;

                    fs::rename(part_file, target_file)
                        .with_context(|| format!("Failed to rename {}", display_name))?;
                    return Ok(());
                }
                // Server didn't support Range — fall through to full download,
                // overwrite.part
            }
        }
    }

    // Full download
    tracing::info!("{} <- {}", display_name, url);
    report_progress(&format!("{} 开始下载...", display_name));

    let resp = client
        .get(url)
        .send()
        .with_context(|| format!("Failed to download: {}", url))?;

    if !resp.status().is_success() {
        anyhow::bail!("Download failed (HTTP {}): {}", resp.status(), url);
    }

    let mut file = fs::File::create(part_file)
        .with_context(|| format!("Failed to create: {}", part_file.display()))?;

    stream_to_file(&mut file, resp, 0, total_size, display_name)?;

    fs::rename(part_file, target_file)
        .with_context(|| format!("Failed to rename {}", display_name))?;

    Ok(())
}

/// Stream HTTP response to file with periodic flush and progress display.
#[cfg(feature = "download")]
fn stream_to_file(
    file: &mut fs::File,
    mut response: reqwest::blocking::Response,
    start_offset: u64,
    total_size: Option<u64>,
    display_name: &str,
) -> Result<()> {
    let start = Instant::now();
    let mut written: u64 = 0;
    let mut buf = [0u8; 64 * 1024];
    let mut last_flush: u64 = 0;
    const FLUSH_INTERVAL: u64 = 4 * 1024 * 1024; // flush every 4 MB
    let mut last_print = Instant::now();

    loop {
        match response.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                // 实收超帽拦截（第二道闸）：声明总长谎报/缺席时本闸兜底，
                // 不许无限落盘（下载帽家族纪律）。
                if start_offset
                    .saturating_add(written)
                    .saturating_add(n as u64)
                    > MAX_MODEL_FILE_BYTES
                {
                    anyhow::bail!(
                        "下载实收超帽（限 {} 字节，越界拦截）：{}",
                        MAX_MODEL_FILE_BYTES,
                        display_name
                    );
                }
                file.write_all(&buf[..n])
                    .with_context(|| format!("Write failed for {}", display_name))?;
                written += n as u64;

                // Periodic flush to disk so data survives a crash
                if written - last_flush >= FLUSH_INTERVAL {
                    let _ = file.sync_data();
                    last_flush = written;
                }

                let now = Instant::now();
                if now.duration_since(last_print).as_secs() >= 2 {
                    let elapsed = now.duration_since(start).as_secs_f64();
                    let downloaded = start_offset + written;
                    let speed_kbs = written as f64 / elapsed / 1024.0;
                    if let Some(total) = total_size {
                        let pct = downloaded as f64 / total as f64 * 100.0;
                        let msg = format!(
                            "{} ... {:.0}% ({:.1}/{:.1} MB, {:.0} KB/s)",
                            display_name,
                            pct,
                            downloaded as f64 / (1024.0 * 1024.0),
                            total as f64 / (1024.0 * 1024.0),
                            speed_kbs
                        );
                        tracing::info!("{}", msg);
                        report_progress(&msg);
                    } else {
                        let msg = format!(
                            "{} ... {:.1} MB downloaded ({:.0} KB/s)",
                            display_name,
                            downloaded as f64 / (1024.0 * 1024.0),
                            speed_kbs
                        );
                        tracing::info!("{}", msg);
                        report_progress(&msg);
                    }
                    last_print = now;
                }
            }
            Err(e) => {
                let _ = file.sync_data();
                anyhow::bail!(
                    "Download interrupted for {}: {}. Re-run to resume.",
                    display_name,
                    e
                );
            }
        }
    }

    let _ = file.sync_data();

    // 实收对账（第三道闸）：声明总长在场时实收必须精确相等——谎报短流
    // （EOF 早到）的截断文件不许当完整收货（旧形态 rename 成终件后，
    // 下次启动「final exists → skip」把坏模型永久短路成合法）。
    if let Some(t) = total_size {
        let actual = start_offset.saturating_add(written);
        if actual != t {
            anyhow::bail!(
                "下载实收对账不符（声明 {} 字节，实收 {} 字节）：{}",
                t,
                actual,
                display_name
            );
        }
    }

    let elapsed = start.elapsed().as_secs_f64();
    let total_downloaded = start_offset + written;
    let speed_kbs = if elapsed > 0.0 {
        written as f64 / elapsed / 1024.0
    } else {
        0.0
    };
    let msg = format!(
        "{} 下载完成 ({:.1} MB, {:.0} KB/s)",
        display_name,
        total_downloaded as f64 / (1024.0 * 1024.0),
        speed_kbs
    );
    tracing::info!("{}", msg);
    report_progress(&msg);

    Ok(())
}

#[cfg(not(feature = "download"))]
fn download_model_files(
    _mirror_base: &str,
    _model_name: &str,
    _repo: &str,
    _files: &[crate::config::ModelFile],
    _target_dir: &Path,
    _proxy_url: &str,
) -> Result<()> {
    anyhow::bail!("Model download requires 'download' feature (enabled by default)");
}

#[cfg(test)]
mod tests;

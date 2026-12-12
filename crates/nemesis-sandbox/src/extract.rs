//! Extract the NSIS-built Sandboxie installer with 7-Zip.
//!
//! 7-Zip is **not bundled** (keeps the binary ~2.4MB smaller). Instead,
//! [`resolve_seven_zip`] looks for a local 7z first — a previously-downloaded
//! copy in `runtime/7z/`, then a system install in PATH / `Program Files` — and
//! only downloads `7z.zip` (7z.exe + 7z.dll + LICENSE, LGPL) from the project's
//! GitHub when neither is present. This keeps the binary lean while letting any
//! user enable the sandbox later without re-downloading the binary: just run
//! `sandbox install`, which fetches 7z + Sandboxie on the spot.
//!
//! The public Classic `.exe` is pure NSIS (`SandboxieVS.nsi:5` SetCompressor
//! lzma), so `7z x` extracts it cleanly. Files MUST be extracted verbatim —
//! modifying a byte breaks both the OS Authenticode signature (driver won't
//! load) and the Sandboxie ECC `.sig` (SbieSvc rejects the client).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

/// Where we fetch 7z.zip (7z.exe + 7z.dll + LICENSE.txt, LGPL) when no local
/// 7-Zip is found. Hosted in the project repo so it's under our control.
const SEVEN_ZIP_ZIP_URL: &str =
    "https://raw.githubusercontent.com/276793422/NemesisBot/refs/heads/main/test-tools/bins/7z.zip";

/// Archive fetch response-body cap (BUG-20261116-027 下载加固横扫补位)：裸
/// `response.bytes()` 无上限，timeout 只约束墙钟不约束体积，失控端点可把
/// GB 级响应灌满进程内存。7z.zip ~1.5MB、Sandboxie installer ~5MB，取 64MB
/// 与家族帽值一致（nemesis-skills / pricing_sync / providers 同量级）；
/// 超限在读入中途断开（nemesis_utils::http_cap 单一真相源），内存峰值 =
/// 已到达前缀。
const MAX_ARCHIVE_FETCH_BYTES: u64 = 64 * 1024 * 1024;

/// Resolve a usable 7z.exe: (1) a previously-downloaded copy in
/// `runtime/7z/7z.exe`, (2) a system 7-Zip in PATH / common install dirs,
/// (3) download `7z.zip` from GitHub + unzip into `runtime/7z/`. Returns the
/// 7z.exe path.
pub async fn resolve_seven_zip(runtime_dir: &Path) -> Result<PathBuf> {
    let bundled_exe = runtime_dir.join("7z").join("7z.exe");
    // 1. Previously downloaded.
    if bundled_exe.exists() {
        tracing::debug!("[sandbox] using cached 7z at {}", bundled_exe.display());
        return Ok(bundled_exe);
    }
    // 2. System 7-Zip (user already has 7-Zip installed).
    // BUG-20261207-007:`where` 子进程同步等待,守卫 offload。
    if let Some(p) = nemesis_utils::blocking::run_off_worker(find_system_7z) {
        tracing::info!(
            "[sandbox] using system 7-Zip at {} (no download needed)",
            p.display()
        );
        return Ok(p);
    }
    // 3. Download + unzip.
    tracing::info!("[sandbox] no local 7-Zip; downloading from {SEVEN_ZIP_ZIP_URL}");
    download_and_unzip_7z(runtime_dir).await?;
    if bundled_exe.exists() {
        Ok(bundled_exe)
    } else {
        bail!(
            "7z download/extract finished but 7z.exe not at {} (unexpected 7z.zip layout)",
            bundled_exe.display()
        );
    }
}

/// Fetch `url` with 3-attempt retry + honest HTTP status gating.
///
/// 此前不查状态码——GitHub 404/403 的 HTML 错误页被当
/// zip 字节落盘，由下游 SHA-256 校验拦下但诊断成 hash mismatch 而非真实
/// HTTP 错误，且三次重试全打在同一错误页上。error_for_status 让错误状态
/// 与网络错误同走重试链，错误消息诚实带状态码。
async fn fetch_zip_bytes_with_retry(url: &str) -> Result<bytes::Bytes> {
    fetch_zip_bytes_with_retry_capped(url, MAX_ARCHIVE_FETCH_BYTES).await
}

/// [`fetch_zip_bytes_with_retry`] 的参数化形态（测试缝：小帽值真实行为测试）。
async fn fetch_zip_bytes_with_retry_capped(url: &str, cap: u64) -> Result<bytes::Bytes> {
    // 下载客户端 = connect 30s + read stall 60s（BUG-20261213-009，同 crate
    // download.rs 单一真相源 + 测试缝自动共享）：旧形态总超时 60s 在
    // GitHub 直链 ~10KB/s 慢速网络上 7z.zip（~1.5MB）永远下不完——三次重试
    // 全撞同一堵墙（同 download.rs 278 修复明文理由；278 四安装链清单漏了
    // 本链）。stall 式只惩罚分片间隔超窗，慢速合法流放行；体积失控由
    // http_cap 字节帽兜底。
    let client = reqwest::Client::builder()
        .connect_timeout(crate::download::DOWNLOAD_CONNECT_TIMEOUT)
        .read_timeout(crate::download::DOWNLOAD_READ_TIMEOUT)
        .build()
        .context("build http client")?;
    let mut last: Option<anyhow::Error> = None;
    let mut got: Option<bytes::Bytes> = None;
    for attempt in 1..=3u32 {
        match client.get(url).send().await {
            Ok(resp) => match resp.error_for_status() {
                // 有帽读取（BUG-20261116-027）：超限在读入中途断开，
                // Err 消息带 exceeds limit 锚（nemesis_utils::http_cap 单一真相源）。
                Ok(r) => match nemesis_utils::http_cap::read_body_capped(r, cap).await {
                    Ok(b) => {
                        got = Some(bytes::Bytes::from(b));
                        break;
                    }
                    Err(e) => last = Some(anyhow::anyhow!("read body (attempt {attempt}): {e}")),
                },
                Err(e) => last = Some(anyhow::anyhow!("HTTP status (attempt {attempt}): {e}")),
            },
            Err(e) => last = Some(anyhow::anyhow!("GET (attempt {attempt}): {e}")),
        }
        tracing::warn!(
            "[sandbox] 7z.zip download attempt {attempt} failed: {:?}; retrying",
            last.as_ref().map(|e| e.to_string())
        );
        if attempt < 3 {
            tokio::time::sleep(std::time::Duration::from_millis(500 * attempt as u64)).await;
        }
    }
    match got {
        Some(b) => Ok(b),
        None => Err(last.context("fetch 7z.zip (3 attempts)")?),
    }
}

/// Download `7z.zip` + unzip into `runtime_dir` (preserves the archive's `7z/`
/// subdir → `runtime_dir/7z/7z.exe`). Logs the SHA-256 for audit; integrity is
/// backstopped by Sandboxie's own signature check on the files it later extracts.
async fn download_and_unzip_7z(runtime_dir: &Path) -> Result<()> {
    tokio::fs::create_dir_all(runtime_dir)
        .await
        .with_context(|| format!("create runtime dir {}", runtime_dir.display()))?;

    let bytes = fetch_zip_bytes_with_retry(SEVEN_ZIP_ZIP_URL).await?;
    {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(&bytes);
        tracing::info!(
            "[sandbox] downloaded 7z.zip ({} bytes, sha256={:x})",
            bytes.len(),
            h.finalize()
        );
    }
    let zip_path = runtime_dir.join("7z.zip");
    tokio::fs::write(&zip_path, &bytes)
        .await
        .with_context(|| format!("write {}", zip_path.display()))?;

    // Unzip (sync file I/O → spawn_blocking so we don't stall the async runtime).
    // Clone zip_path into the closure; the original is reused for cleanup below.
    let dest = runtime_dir.to_path_buf();
    let zip_for_closure = zip_path.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let file = std::fs::File::open(&zip_for_closure)
            .with_context(|| format!("open {}", zip_for_closure.display()))?;
        let mut archive = zip::ZipArchive::new(file).context("open zip archive")?;
        archive
            .extract(&dest)
            .with_context(|| format!("extract zip -> {}", dest.display()))?;
        Ok(())
    })
    .await
    .context("unzip task join")??;

    // Keep runtime/ clean — the zip has served its purpose.
    let _ = nemesis_utils::fsutil::remove_file_resilient_async(&zip_path).await;
    Ok(())
}

/// Probe 7z availability WITHOUT downloading: cached `runtime/7z/7z.exe`, then a
/// system 7z in PATH / common install dirs. Returns (available, source).
pub fn seven_zip_status(runtime_dir: &Path) -> (bool, &'static str) {
    if runtime_dir.join("7z").join("7z.exe").exists() {
        return (true, "cached");
    }
    if find_system_7z().is_some() {
        return (true, "system");
    }
    (false, "none")
}

/// Search PATH + common install dirs for a system 7z.exe (used only when no
/// cached/downloaded copy exists yet).
fn find_system_7z() -> Option<PathBuf> {
    let mut c = std::process::Command::new("where");
    c.arg("7z.exe");
    crate::suppress_console(&mut c);
    if let Ok(out) = c.output()
        && out.status.success()
        && let Some(line) = nemesis_utils::child_decode::decode_child_output(&out.stdout)
            .lines()
            .next()
    {
        let p = PathBuf::from(line.trim());
        if p.exists() {
            return Some(p);
        }
    }
    for candidate in [
        r"C:\Program Files\7-Zip\7z.exe",
        r"C:\Program Files (x86)\7-Zip\7z.exe",
    ] {
        let p = PathBuf::from(candidate);
        if p.exists() {
            return Some(p);
        }
    }
    None
}

/// Extract `installer` into `runtime_dir` using `seven_zip`. Overwrites existing.
pub fn extract(installer: &Path, runtime_dir: &Path, seven_zip: &Path) -> Result<()> {
    // `7z x <installer> -o<dir> -y` — extract with full paths, yes to all.
    let mut c = std::process::Command::new(seven_zip);
    c.arg("x")
        .arg(installer)
        .arg(format!("-o{}", runtime_dir.display()))
        .arg("-y");
    crate::suppress_console(&mut c);
    let output = c
        .output()
        .with_context(|| format!("spawn 7z at {}", seven_zip.display()))?;
    if !output.status.success() {
        let stderr = nemesis_utils::child_decode::decode_child_output(&output.stderr);
        let stdout = nemesis_utils::child_decode::decode_child_output(&output.stdout);
        bail!(
            "7z extraction failed (status {}): stderr={stderr}; stdout={stdout}",
            output.status
        );
    }
    tracing::info!(
        "[sandbox] extracted {} -> {}",
        installer.display(),
        runtime_dir.display()
    );
    Ok(())
}

/// Convenience: resolve 7z (local-first, download if needed) + extract the
/// Sandboxie installer in one call.
pub async fn extract_release(installer: &Path, runtime_dir: &Path) -> Result<()> {
    let seven_zip = resolve_seven_zip(runtime_dir).await?;
    // BUG-20261207-007:7z 子进程同步等待(NSIS 解包秒级),async 上下文
    // 直调阻塞 worker;守卫 offload(同仓先例:vm/install.rs 同款 extract
    // 走 spawn_blocking)。
    nemesis_utils::blocking::run_off_worker(|| extract(installer, runtime_dir, &seven_zip))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod cov_tests;

// Wave6B 覆盖率收尾：seven_zip_status 无缓存探测（system/none 两态）+
// find_system_7z 候选目录全链。
#[cfg(test)]
mod cov_wave6b_tests;

//! install 模块单测——纯函数（分块调度/sidecar 解析/目录定位/哈希）钉死；
//! 下载器行为面（range 探测失败回落等）不起真实网络。

use super::*;
// ---------------------------------------------------------------------------
// plan_chunks：分块调度（覆盖恰为 total_len；余数摊前块）
// ---------------------------------------------------------------------------

#[test]
fn chunks_exact_division() {
    let chunks = plan_chunks(1200, 12);
    assert_eq!(chunks.len(), 12);
    assert_eq!(chunks[0], (0, 100));
    assert_eq!(chunks[11], (1100, 100));
    assert_eq!(chunks.iter().map(|(_, l)| l).sum::<u64>(), 1200);
}

#[test]
fn chunks_remainder_to_front() {
    // 1000 / 12 = 83 余 4 → 前 4 块 84，后 8 块 83。
    let chunks = plan_chunks(1000, 12);
    assert_eq!(chunks.len(), 12);
    assert_eq!(chunks[0], (0, 84));
    assert_eq!(chunks[3], (252, 84));
    assert_eq!(chunks[4], (336, 83));
    assert_eq!(chunks[11], (917, 83));
    let total: u64 = chunks.iter().map(|(_, l)| l).sum();
    assert_eq!(total, 1000);
    // 相邻块无缝（start 连续）。
    for w in chunks.windows(2) {
        assert_eq!(w[0].0 + w[0].1, w[1].0);
    }
}

#[test]
fn chunks_single_and_tiny() {
    assert_eq!(plan_chunks(500, 1), vec![(0, 500)]);
    assert_eq!(plan_chunks(500, 0), vec![(0, 500)]); // 0 = 单线兜底
    assert_eq!(plan_chunks(3, 12).len(), 3); // 块数收窄到总长
    assert_eq!(plan_chunks(0, 12), vec![(0, 0)]);
    let one = plan_chunks(1, 12);
    assert_eq!(one, vec![(0, 1)]);
}

// ---------------------------------------------------------------------------
// parse_sha512_sidecar：上游 sidecar 格式（`<hex> <filename>`）
// ---------------------------------------------------------------------------

const KNOWN_SHA512: &str = "5bcf9eed634e8575a37b74f445af41a2fe4106da512d0c30c368301d4c105037fdfab40a5287367a28a957624cddebbc8c07e16c88ab6634f554cdf3d16bf543";

#[test]
fn sidecar_parse_weilnetz_format() {
    let body = format!("{KNOWN_SHA512}  qemu-w64-setup-20260811.exe\n");
    assert_eq!(parse_sha512_sidecar(&body).as_deref(), Some(KNOWN_SHA512));
    // 无尾换行 / 多空格 / 大写 hex 归一。
    assert_eq!(
        parse_sha512_sidecar(KNOWN_SHA512).as_deref(),
        Some(KNOWN_SHA512)
    );
    let upper = KNOWN_SHA512.to_uppercase();
    assert_eq!(parse_sha512_sidecar(&upper).as_deref(), Some(KNOWN_SHA512));
}

#[test]
fn sidecar_parse_rejects_malformed() {
    assert!(parse_sha512_sidecar("").is_none());
    assert!(parse_sha512_sidecar("abc").is_none());
    assert!(parse_sha512_sidecar(&"g".repeat(128)).is_none()); // 非 hex
    assert!(parse_sha512_sidecar(&"a".repeat(127)).is_none()); // 短
}

// ---------------------------------------------------------------------------
// locate_dir_containing：NSIS 布局漂移鲁棒（根 / qemu/ 子目录两形态）
// ---------------------------------------------------------------------------

#[test]
fn locate_finds_nested_qemu_root() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    std::fs::create_dir_all(root.join("qemu")).expect("mkdir");
    std::fs::write(root.join("qemu").join("qemu-system-x86_64.exe"), b"x").expect("write");
    std::fs::write(root.join("unins000.exe"), b"n").expect("write noise");
    let found = locate_dir_containing(root, "qemu-system-x86_64.exe").expect("locate");
    assert_eq!(found, root.join("qemu"));
}

#[test]
fn locate_finds_at_root_and_skips_noise_dirs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    std::fs::write(root.join("qemu-system-x86_64.exe"), b"x").expect("write");
    // 噪音目录里也有一份——最浅命中优先（root 层）。
    std::fs::create_dir_all(root.join("$PLUGINSDIR")).expect("mkdir");
    std::fs::write(
        root.join("$PLUGINSDIR").join("qemu-system-x86_64.exe"),
        b"y",
    )
    .expect("write");
    let found = locate_dir_containing(root, "qemu-system-x86_64.exe").expect("locate");
    assert_eq!(found, root);
}

#[test]
fn locate_absent_is_error() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let err =
        locate_dir_containing(tmp.path(), "qemu-system-x86_64.exe").expect_err("should not find");
    assert!(err.to_string().contains("未找到"));
}

#[cfg(target_os = "windows")]
#[test]
fn locate_accepts_windows_names() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    std::fs::create_dir_all(root.join("a").join("b")).expect("mkdir");
    std::fs::write(root.join("a").join("b").join("qemu-img.exe"), b"x").expect("write");
    let found = locate_dir_containing(root, "qemu-img.exe").expect("locate");
    assert_eq!(found, root.join("a").join("b"));
}

// ---------------------------------------------------------------------------
// 哈希：空文件 SHA-512/SHA-256 已知向量（FIPS 180-4）
// ---------------------------------------------------------------------------

#[test]
fn sha512_empty_file_known_vector() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let p = tmp.path().join("empty.bin");
    std::fs::write(&p, b"").expect("write");
    let got = sha512_hex_file(&p).expect("hash");
    assert_eq!(
        got,
        "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e"
    );
}

#[test]
fn sha256_empty_file_known_vector() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let p = tmp.path().join("empty.bin");
    std::fs::write(&p, b"").expect("write");
    let got = sha256_hex_file(&p).expect("hash");
    assert_eq!(
        got,
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
}

// ---------------------------------------------------------------------------
// verify_installer：钉值不符的诊断分支（sidecar 可达性不影响错误定性）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn verify_installer_empty_file_fails_with_pin() {
    // 空文件 vs 钉值 → 必败；sidecar 分支内含网络调用（失败容忍），只断言
    // 错误定性（「SHA-512」字样在消息里）。
    let tmp = tempfile::tempdir().expect("tempdir");
    let p = tmp.path().join("f.bin");
    std::fs::write(&p, b"").expect("write");
    let opts_expected = Some(KNOWN_SHA512.to_string());
    let err = verify_installer(&p, &opts_expected, "https://invalid.invalid/x.exe")
        .await
        .expect_err("must fail");
    assert!(err.to_string().contains("SHA-512"), "err: {err}");
}

// ---------------------------------------------------------------------------
// QemuInstallDirs 默认值（相对布局 + 12 路并行——CLI/WSAPI 拼装同源消费）
// ---------------------------------------------------------------------------

#[test]
fn dirs_default_pins_parallel_and_relative_layout() {
    let d = QemuInstallDirs::default();
    assert_eq!(d.install_dir, PathBuf::from("qemu"));
    assert_eq!(d.work_dir, PathBuf::from("install-work"));
    assert_eq!(d.seven_zip_dir, PathBuf::from("runtime"));
    assert_eq!(d.parallel, DEFAULT_PARALLEL);
}

// ---------------------------------------------------------------------------
// DISM 状态解析 / CPU vendor / 引导命令构造（纯函数，不真跑 sudo/DISM）
// ---------------------------------------------------------------------------

#[test]
fn dism_state_parse_all_shapes() {
    use DismFeatureState as S;
    assert_eq!(
        parse_dism_feature_state("State : Enabled"),
        Some(S::Enabled)
    );
    // 启用+禁用挂起（罕见态）按 Enabled 走——DLL 缺席时仍归 BIOS 臂。
    assert_eq!(
        parse_dism_feature_state("State : Enabled with Disable Pending"),
        Some(S::Enabled)
    );
    assert_eq!(
        parse_dism_feature_state("State : Enable Pending"),
        Some(S::EnablePending)
    );
    assert_eq!(
        parse_dism_feature_state("State : Disabled"),
        Some(S::Disabled)
    );
    // 本地化 Windows / 缺 State 行 = None（分类器诚实回落）。
    assert_eq!(parse_dism_feature_state("状态 : 已启用"), None);
    assert_eq!(parse_dism_feature_state(""), None);
    assert_eq!(
        parse_dism_feature_state("FeatureName: HypervisorPlatform\nno state line"),
        None
    );
}

#[test]
fn dism_args_shapes_pinned() {
    let enable = dism_enable_whpx_args();
    assert!(enable.contains(&"/Online".to_string()));
    assert!(enable.contains(&"/NoRestart".to_string()));
    assert!(enable.contains(&"/Enable-Feature".to_string()));
    assert!(enable.contains(&format!("/FeatureName:{DISM_WHPX_FEATURE}")));
    let query = dism_query_state_args();
    assert!(query.contains(&"/Get-FeatureInfo".to_string()));
    assert!(query.contains(&format!("/FeatureName:{DISM_WHPX_FEATURE}")));
    assert!(!query.iter().any(|a| a == "/NoRestart"), "查询不写系统态");
}

#[test]
fn cpu_vendor_parse_and_kvm_module_map() {
    use CpuVendor as V;
    let intel = "processor : 0\nvendor_id\t: GenuineIntel\nflags: fpu vmx";
    assert_eq!(parse_cpu_vendor(intel), Some(V::Intel));
    let amd = "vendor_id\t: AuthenticAMD\nflags: fpu svm";
    assert_eq!(parse_cpu_vendor(amd), Some(V::Amd));
    assert_eq!(parse_cpu_vendor("no vendor line"), None);
    assert_eq!(kvm_module_for_vendor(V::Intel), "kvm_intel");
    assert_eq!(kvm_module_for_vendor(V::Amd), "kvm_amd");
}

#[test]
fn pm_install_command_shapes_pinned() {
    use LinuxPm as P;
    let apt = pm_install_command(P::Apt, "qemu-system-x86 qemu-utils").unwrap();
    assert!(
        // env 中转形式（终端必行；`sudo VAR=val` 前缀被默认 sudoers env_reset 拒）。
        apt.contains("sudo env DEBIAN_FRONTEND=noninteractive apt-get install -y")
            && apt.contains("qemu-system-x86 qemu-utils"),
        "{apt}"
    );
    let dnf = pm_install_command(P::Dnf, "qemu-kvm qemu-img").unwrap();
    assert!(dnf.contains("dnf install -y qemu-kvm qemu-img"), "{dnf}");
    assert_eq!(pm_install_command(P::Unknown, "x"), None);
    assert_eq!(modprobe_kvm_command("kvm_intel"), "sudo modprobe kvm_intel");
    assert_eq!(usermod_kvm_command("zoo"), "sudo usermod -aG kvm zoo");
}

/// 二进制名单单一真相源（矩阵化）：宿主条目 binaries 前两项 = (system, img)，
/// 与平台形态一致（Windows 带.exe）。
#[test]
fn required_binaries_names_match_host_matrix_entry() {
    use crate::vm::qemu_config;
    let m = qemu_config::embedded_matrix();
    let key = qemu_config::host_key();
    let e = qemu_config::host_entry(m).unwrap_or_else(|| panic!("宿主键 {key} 必须命中默认矩阵"));
    let (sys, img) = qemu_config::required_binaries_for(e).expect("binaries 对");
    assert_ne!(sys, img);
    if cfg!(target_os = "windows") {
        // windows 键（任一 arch）带.exe 后缀。
        assert!(
            sys.ends_with(".exe") && img.ends_with(".exe"),
            "{sys} / {img}"
        );
    } else {
        assert!(!sys.ends_with(".exe"), "{sys}");
    }
}

/// Linux 包管理器探测：本机形态断言（测试跑在哪就钉哪——探测函数本身
/// 的真值只有真实宿主能裁）。
#[cfg(target_os = "linux")]
#[test]
fn detect_linux_pm_matches_host_shape() {
    let pm = detect_linux_pm();
    // 任何真实 Linux 宿主至少应识别出三种形态之一，且与 /usr/bin/apt-get
    // 或 dnf 的在场一致（zoo 机 = apt）。
    let has_apt = Path::new("/usr/bin/apt-get").exists();
    let has_dnf = Path::new("/usr/bin/dnf").exists() || Path::new("/usr/bin/yum").exists();
    match pm {
        LinuxPm::Apt => assert!(has_apt, "探测为 Apt 但 apt-get 不在场"),
        LinuxPm::Dnf => assert!(has_dnf, "探测为 Dnf 但 dnf/yum 不在场"),
        LinuxPm::Unknown => {
            assert!(!has_apt && !has_dnf, "apt/dnf 在场却探测为 Unknown");
        }
    }
}

// ---------------------------------------------------------------------------
// 零超时下载在半死上游上永久挂死——read_timeout 回归测试。
// 头等待（HEAD 探测）原完全无保护，body 间隔靠 120s tokio 超时（测试等不
// 起）；客户端层 read_timeout（测试态 400ms）两种形态都秒级兜住。经真实
// ranged_download 跑，等待必须秒级以内。
// ---------------------------------------------------------------------------

/// 半死上游①：接受连接、收走请求、永不回响应头（连接保持打开）。
async fn serve_head_stall() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                return;
            };
            let mut buf = vec![0u8; 4096];
            let _ = s.read(&mut buf).await;
            // s 刻意不 drop 不 write——客户端等响应头，直到 read_timeout 触发。
            std::future::pending::<()>().await;
        }
    });
    format!("http://{addr}")
}

/// 半死上游②：对每个请求回完整响应头 + 半截 body 后断流（Content-Length
/// 说谎、无 Accept-Ranges 头 → 单线回落路径，body 断流由 read_timeout 兜）。
async fn serve_body_stall() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                return;
            };
            let mut buf = vec![0u8; 4096];
            let _ = s.read(&mut buf).await;
            let head = b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 100\r\nConnection: close\r\n\r\n";
            let _ = s.write_all(head).await;
            let _ = s.write_all(&[0xABu8; 10]).await;
            std::future::pending::<()>().await;
        }
    });
    format!("http://{addr}")
}

fn assert_stall_timeouts(err: anyhow::Error, elapsed: std::time::Duration) {
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "必须在 read_timeout 窗内失败，实际耗时 {:?}",
        elapsed
    );
    // reqwest 0.12 Display 不含 cause 链（超时细节在 source() 里），定性靠
    // 「非成功形态」+ 耗时上界；传输层错误文案带 "error sending request"。
    let msg = format!("{err:#}");
    assert!(
        msg.contains("error sending request") || msg.contains("timed out") || msg.contains("error"),
        "须是传输层错误而非其它: {msg}"
    );
}

#[tokio::test]
async fn ranged_download_errors_on_head_stall_instead_of_hanging() {
    let base = serve_head_stall().await;
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("qemu.7z");
    let url = format!("{base}/qemu.7z");
    let started = std::time::Instant::now();
    let err = ranged_download(&url, &dest, 12)
        .await
        .expect_err("半死上游必须报错而非永久挂起");
    assert_stall_timeouts(err, started.elapsed());
}

#[tokio::test]
async fn ranged_download_errors_on_body_stall_instead_of_hanging() {
    let base = serve_body_stall().await;
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("qemu.7z");
    let url = format!("{base}/qemu.7z");
    let started = std::time::Instant::now();
    let err = ranged_download(&url, &dest, 12)
        .await
        .expect_err("body 断流必须报错而非永久挂起");
    assert_stall_timeouts(err, started.elapsed());
}

// ---------------------------------------------------------------------------
// BUG-20261219-004 横向同族：实收兜底帽 / 分块实收超发拦截。
// 修复前两路都只靠事后对账。桩形态注记：Content-Length 分帧下超发对客户端
// 不可见（hyper 按声明长度截断）——敌意超发必须走无长度声明形态
// （Transfer-Encoding: chunked）才能把超限字节送进读循环。
// ---------------------------------------------------------------------------

/// HEAD 诚实（Content-Length 1024、无 Accept-Ranges → 单线回落），GET 用
/// chunked 无长度声明实发 64KiB（> 测试帽）——HEAD 声明与 GET 实发分裂的
/// 说谎形态。
async fn serve_over_cap() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let _ = s.read(&mut buf).await;
                let req = String::from_utf8_lossy(&buf);
                if req.starts_with("HEAD") {
                    let head =
                        b"HTTP/1.1 200 OK\r\nContent-Length: 1024\r\nConnection: close\r\n\r\n";
                    let _ = s.write_all(head).await;
                    return;
                }
                // GET：chunked 两个 32KiB 块 + 终止块（首块即越过 16KiB 帽）。
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n").await;
                for _ in 0..2 {
                    let _ = s.write_all(b"8000\r\n").await;
                    let _ = s.write_all(&[0xABu8; 32768]).await;
                    let _ = s.write_all(b"\r\n").await;
                }
                let _ = s.write_all(b"0\r\n\r\n").await;
            });
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn single_line_download_over_cap_intercepted() {
    let base = serve_over_cap().await;
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("qemu.7z");
    let url = format!("{base}/qemu.7z");
    let err = ranged_download_capped(&url, &dest, 1, 16 * 1024)
        .await
        .expect_err("实收超帽必须拦截而非全量落盘后事后对账");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("实收超帽"),
        "须是实收兜底帽拦截而非其它: {msg}"
    );
}

/// HEAD 诚实（Content-Length 4096 + Accept-Ranges: bytes → 并行路径），分块
/// GET 回 206 + chunked（无 Content-Length）实发 2×want（超发现场）。
async fn serve_chunk_over_delivery() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let _ = s.read(&mut buf).await;
                let req = String::from_utf8_lossy(&buf);
                if req.starts_with("HEAD") {
                    let head = b"HTTP/1.1 200 OK\r\nContent-Length: 4096\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n";
                    let _ = s.write_all(head).await;
                    return;
                }
                let range = req
                    .lines()
                    .find(|l| l.to_lowercase().starts_with("range:"))
                    .and_then(|l| l.split(':').nth(1))
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string();
                let spec = range.strip_prefix("bytes=").unwrap_or("");
                let Some((a, b)) = spec.split_once('-') else {
                    return;
                };
                let start: u64 = a.trim().parse().unwrap_or(0);
                let end: u64 = b.trim().parse().unwrap_or(0);
                let want = (end - start + 1) as usize;
                let over = want * 2;
                let head = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/4096\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
                );
                if s.write_all(head.as_bytes()).await.is_err() {
                    return;
                }
                let chunk_head = format!("{over:x}\r\n");
                let _ = s.write_all(chunk_head.as_bytes()).await;
                let _ = s.write_all(&vec![0xCDu8; over]).await;
                let _ = s.write_all(b"\r\n0\r\n\r\n").await;
            });
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn chunk_over_delivery_intercepted() {
    let base = serve_chunk_over_delivery().await;
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("qemu.7z");
    let url = format!("{base}/qemu.7z");
    let err = ranged_download_capped(&url, &dest, 2, 64 * 1024)
        .await
        .expect_err("分块实收超发必须越界拦截而非全量落盘后事后对账");
    let msg = format!("{err:#}");
    assert!(msg.contains("实收超发"), "须是分块超发拦截而非其它: {msg}");
}

// ---：钉值诊断预览必须字符安全 ---

#[test]
fn bug280_pin_preview_multibyte_safe() {
    // 修复前：&want_lc[..16] 字节直切——钉值来自用户可编辑的
    // config.vm_qemu.json，validate 不校验格式，非 ASCII 钉值 panic。
    let hex = "a".repeat(128);
    assert_eq!(super::pin_preview(&hex), "a".repeat(16));

    // 短钉值原样返回。
    assert_eq!(super::pin_preview("abc"), "abc");

    // 非 ASCII 钉值：get 非边界回落全串，不 panic。
    let chinese = "中".repeat(10); // 30 字节，第 16 字节在「中」的中间
    assert_eq!(super::pin_preview(&chinese), chinese);
}

// ---：BUG-20261115-025 sidecar 体有帽读取（超帽读入中途断开）---

#[tokio::test]
async fn bug_20261115_025_sidecar_over_cap_aborts() {
    use std::io::{Read, Write};

    // reqwest Client 无读超时 → 灌出 1MB+1 后错误必来自帽而非超时；
    // 服务器端写失败返回 = 客户端在超帽点断开 = 预期路径。
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().unwrap();
    let total: u64 = 1024 * 1024 + 1;
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf);
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
        );
        if stream.write_all(head.as_bytes()).is_err() {
            return;
        }
        let chunk = [b'a'; 65536];
        let mut sent: u64 = 0;
        while sent < total {
            if stream.write_all(&chunk).is_err() {
                return;
            }
            sent += chunk.len() as u64;
        }
    });

    let err = fetch_sha512_sidecar(&format!("http://{addr}/qemu.iso"))
        .await
        .expect_err("超帽必须 Err");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("read sidecar body"),
        "错误链须带读取现场（实际: {msg}）"
    );
    assert!(
        msg.contains("exceeds limit"),
        "错误必须来自帽（实际: {msg}）"
    );
}

// ---：BUG-20261115-026 坏包清场（`.partN` 残片被续传语义整批复用 =
//      同一坏包现场死循环；修复 = 哈希失败路径删包 + 清全部残片）---

#[test]
fn bug_20261115_026_purge_bad_installer_clears_fragments() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let work = tmp.path();
    let installer = work.join("qemu-installer.bin");
    std::fs::write(&installer, b"bad-bytes").expect("write installer");
    for name in [
        "qemu-installer.part0",
        "qemu-installer.part1",
        "qemu-installer.part11",
        "qemu-installer.part.concat",
    ] {
        std::fs::write(work.join(name), b"frag").expect("write frag");
    }
    // 异名产物必须留存（unpack 解包目录 / 其它文件）。
    std::fs::create_dir_all(work.join("unpack")).expect("mkdir");
    std::fs::write(work.join("unpack").join("keep.txt"), b"k").expect("write");
    std::fs::write(work.join("unrelated.log"), b"u").expect("write");

    let removed = purge_bad_installer(work, &installer).expect("purge ok");
    assert_eq!(removed, 5, "installer + 4 残件（实际 {removed}）");
    assert!(!installer.exists(), "坏安装包必须删除");
    for name in [
        "qemu-installer.part0",
        "qemu-installer.part1",
        "qemu-installer.part11",
        "qemu-installer.part.concat",
    ] {
        assert!(
            !work.join(name).exists(),
            "{name} 必须删除（残留=续传语义整批复用=同一坏包死循环）"
        );
    }
    assert!(
        work.join("unpack").join("keep.txt").exists(),
        "解包目录不误伤"
    );
    assert!(work.join("unrelated.log").exists(), "异名文件不误伤");
}

#[test]
fn bug_20261115_026_purge_idempotent_on_missing_files() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let work = tmp.path();
    let installer = work.join("qemu-installer.bin"); // 从不存在
    let removed = purge_bad_installer(work, &installer).expect("purge ok");
    assert_eq!(removed, 0, "空场清场 = 0 且不报错");
}

// ---：BUG-20261223-052 清场枚举不可信 = Err（截断清单照常报「已清场」
//      = 调用方误信分片已净，续传复用残片重撞同一坏包现场）---

/// 从真目录条目构造排序流，可在 `fault_index` 处注入中途 Err（None = 健康对照）。
fn entries_with_fault_at(
    dir: &std::path::Path,
    fault_index: Option<usize>,
) -> Vec<std::io::Result<std::fs::DirEntry>> {
    let mut list: Vec<std::io::Result<std::fs::DirEntry>> = std::fs::read_dir(dir)
        .expect("read_dir fixture")
        .map(|e| e.map_err(|err| std::io::Error::new(err.kind(), err.to_string())))
        .collect();
    list.sort_by_key(|e| e.as_ref().map(|d| d.file_name()).ok());
    if let Some(i) = fault_index {
        list.insert(
            i,
            Err(std::io::Error::other("injected mid-iteration fault")),
        );
    }
    list
}

#[test]
fn purge_shards_in_fault_is_wholesale_error() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let work = tmp.path();
    for name in ["qemu-installer.part0", "qemu-installer.part1", "other.log"] {
        std::fs::write(work.join(name), b"x").expect("write fixture");
    }
    let prefix = "qemu-installer.";
    // 健康对照：只清分片族，异名留存。
    let removed =
        purge_shards_in(entries_with_fault_at(work, None).into_iter(), prefix).expect("healthy");
    assert_eq!(removed, 2);
    assert!(work.join("other.log").exists(), "异名不误伤");

    // 重建夹具 + 中途 Err：整体 Err，绝不能静默当「已清场」。
    std::fs::write(work.join("qemu-installer.part0"), b"x").expect("rewrite frag");
    std::fs::write(work.join("qemu-installer.part1"), b"x").expect("rewrite frag");
    let err = purge_shards_in(entries_with_fault_at(work, Some(1)).into_iter(), prefix)
        .expect_err("truncated listing must be Err");
    assert!(
        err.to_string().contains("清单不可信"),
        "错误须明示清单不可信：{err}"
    );
}

// ---：BUG-20261115-027 幂等闸齐套判据（img 缺席 = 半安装态非已就绪）---

#[test]
fn bug_20261115_027_install_dir_complete_requires_both_binaries() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    assert!(
        !install_dir_complete(dir, "qemu-system-x86_64.exe", "qemu-img.exe"),
        "空目录不算已安装"
    );
    std::fs::write(dir.join("qemu-system-x86_64.exe"), b"x").expect("write system");
    assert!(
        !install_dir_complete(dir, "qemu-system-x86_64.exe", "qemu-img.exe"),
        "只有 system = 半安装态（修复前幂等闸误判已就绪并报幻影 qemu_img）"
    );
    std::fs::write(dir.join("qemu-img.exe"), b"x").expect("write img");
    assert!(
        install_dir_complete(dir, "qemu-system-x86_64.exe", "qemu-img.exe"),
        "齐套 = 已安装"
    );
}

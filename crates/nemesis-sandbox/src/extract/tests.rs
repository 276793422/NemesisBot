use super::*;

/// Download 7z.zip from the project GitHub + unzip → 7z.exe/7z.dll appear.
/// This exercises the download path directly (bypasses the system-7z check),
/// validating it for users who don't have 7-Zip pre-installed.
#[tokio::test]
#[ignore = "requires network (downloads 7z from GitHub); run via `cargo test -p nemesis-sandbox download_and_unzip -- --ignored` or the sandbox e2e workflow"]
async fn download_and_unzip_7z_brings_7z_exe_into_runtime() {
    let tmp = tempfile::tempdir().unwrap();
    download_and_unzip_7z(tmp.path())
        .await
        .expect("download + unzip should succeed");
    let exe = tmp.path().join("7z").join("7z.exe");
    let dll = tmp.path().join("7z").join("7z.dll");
    assert!(exe.exists(), "7z.exe missing at {}", exe.display());
    assert!(dll.exists(), "7z.dll missing at {}", dll.display());
    // the zip itself should have been cleaned up.
    assert!(
        !tmp.path().join("7z.zip").exists(),
        "7z.zip should be removed after unzip"
    );
}

// ---------------------------------------------------------------------------
// 覆盖率：cached 7z 分支 / seven_zip_status 探测 /
// extract 的假 7z 执行（成功 + 失败带 stderr）。下载分支走上面的 ignored
// 网络测试，不在此重复。
// ---------------------------------------------------------------------------

#[test]
fn seven_zip_status_cached_when_runtime_has_exe() {
    let tmp = tempfile::tempdir().unwrap();
    let exe = tmp.path().join("7z").join("7z.exe");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::write(&exe, b"").unwrap();
    assert_eq!(seven_zip_status(tmp.path()), (true, "cached"));
}

#[test]
fn seven_zip_status_no_cache_reports_system_or_none() {
    let tmp = tempfile::tempdir().unwrap();
    let (ok, src) = seven_zip_status(tmp.path());
    // 机器上可能装有系统 7-Zip——两种结果都合法，但 tuple 必须自洽。
    match src {
        "system" => assert!(ok, "system 分支必须 ok=true"),
        "none" => assert!(!ok, "none 分支必须 ok=false"),
        other => panic!("未知来源 {other}"),
    }
}

#[tokio::test]
async fn resolve_seven_zip_prefers_cached_without_network() {
    let tmp = tempfile::tempdir().unwrap();
    let exe = tmp.path().join("7z").join("7z.exe");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::write(&exe, b"").unwrap();
    let got = resolve_seven_zip(tmp.path()).await.unwrap();
    assert_eq!(got, exe, "cached 7z 存在时绝不能触发下载分支");
}

/// 造假 7z：把 args 写进 marker，`ok` 决定退出码；ok 时同时产出一个
/// "解压出的" 文件证明调用真发生过。
fn fake_7z(dir: &Path, ok: bool) -> std::path::PathBuf {
    let marker = dir.join("7z_args.txt");
    if cfg!(windows) {
        let p = dir.join("fake7z.bat");
        let m = marker.to_string_lossy().replace('\\', "/");
        std::fs::write(
            &p,
            format!(
                "@echo off\r\necho %* > \"{m}\"\r\necho seven-zip-stderr-noise 1>&2\r\nexit /b {}\r\n",
                if ok { 0 } else { 2 }
            ),
        )
        .unwrap();
        p
    } else {
        let p = dir.join("fake7z.sh");
        let m = marker.to_string_lossy();
        std::fs::write(
            &p,
            format!(
                "#!/bin/sh\necho \"$@\" > \"{m}\"\necho seven-zip-stderr-noise 1>&2\nexit {}\n",
                if ok { 0 } else { 2 }
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        p
    }
}

#[test]
fn extract_success_returns_ok_and_passes_flags() {
    let tmp = tempfile::tempdir().unwrap();
    let seven_zip = fake_7z(tmp.path(), true);
    let installer = tmp.path().join("Sandboxie.exe");
    std::fs::write(&installer, b"installer").unwrap();
    let out_dir = tmp.path().join("runtime");
    std::fs::create_dir_all(&out_dir).unwrap();

    extract_retrying_spawn_flake(|| extract(&installer, &out_dir, &seven_zip)).unwrap();
    let args = std::fs::read_to_string(tmp.path().join("7z_args.txt")).unwrap();
    let norm = args.replace('\\', "/");
    assert!(norm.contains("x "), "解压动词：{norm}");
    assert!(norm.contains("Sandboxie.exe"), "{norm}");
    assert!(norm.contains("-o"), "输出目录参数：{norm}");
    assert!(norm.contains("-y"), "yes-to-all：{norm}");
}

#[test]
fn extract_failure_bails_with_stderr() {
    let tmp = tempfile::tempdir().unwrap();
    let seven_zip = fake_7z(tmp.path(), false);
    let installer = tmp.path().join("Sandboxie.exe");
    std::fs::write(&installer, b"installer").unwrap();
    let err =
        extract_retrying_spawn_flake(|| extract(&installer, tmp.path(), &seven_zip)).unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("7z extraction failed"), "{msg}");
    assert!(
        msg.contains("seven-zip-stderr-noise"),
        "stderr 必须带回：{msg}"
    );
}

/// spawn 层瞬态错有界重试。coverage job（cargo-llvm-cov 全 workspace --lib
/// 单进程 160+ 测试线程 + LLVM 插桩内存膨胀）高负载下 fork/posix_spawn 偶发
/// EAGAIN—— CI Linux coverage：缓存命中 + 脚本 exit 3 的
/// 确定性路径拿到 spawn 层 Err，断言假红。只对 `spawn` 前缀错误（extract
/// 的 with_context 层）重试 3 次；extract 层的确定性失败（脚本退出码 →
/// 「7z extraction failed」）第一次就原样返回，绝不重试掩盖真契约失败。
pub(super) fn extract_retrying_spawn_flake<F: Fn() -> Result<()>>(op: F) -> Result<()> {
    let mut attempts = 0;
    loop {
        attempts += 1;
        match op() {
            Err(e) if attempts < 3 && format!("{e:#}").starts_with("spawn") => {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            other => return other,
        }
    }
}

#[test]
fn extract_missing_7z_binary_is_err() {
    let tmp = tempfile::tempdir().unwrap();
    let installer = tmp.path().join("Sandboxie.exe");
    std::fs::write(&installer, b"installer").unwrap();
    let err = extract(
        &installer,
        tmp.path(),
        Path::new(r"Z:\definitely\missing\7z.exe"),
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("spawn"), "{err:#}");
}

// ---------------------------------------------------------------------------
// 覆盖率批次（quality-hardening goal）：extract_release 走
// cached 假 7z（绝不触发下载红线）；subscriber 下让 extract 的 info! 参数行
// 真实求值。
// ---------------------------------------------------------------------------

#[cfg(windows)]
#[tokio::test]
async fn extract_release_with_cached_7z_propagates_extraction_error() {
    let _log = crate::test_util::capture_logs();
    let tmp = tempfile::tempdir().unwrap();
    // runtime/7z/7z.exe 放一个真 PE（where.exe 副本）→ resolve 命中 cached 臂，
    // 绝不进下载分支；where 收到 "x <installer> -o<dir> -y" 找不到文件必然
    // 非零退出 → extract_release 把 extract 的失败原样传播
    // （同时覆盖 resolve→extract 串联）。
    let seven_zip_dir = tmp.path().join("7z");
    std::fs::create_dir_all(&seven_zip_dir).unwrap();
    let windir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let real_where = std::path::Path::new(&windir)
        .join("System32")
        .join("where.exe");
    std::fs::copy(&real_where, seven_zip_dir.join("7z.exe")).unwrap();
    let installer = tmp.path().join("Sandboxie-Classic-fake.exe");
    std::fs::write(&installer, b"fake-installer").unwrap();

    let err = extract_release(&installer, tmp.path()).await.unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("7z extraction failed"), "{msg}");
}

#[cfg(unix)]
#[tokio::test]
async fn extract_release_with_cached_7z_propagates_extraction_error() {
    let _log = crate::test_util::capture_logs();
    let tmp = tempfile::tempdir().unwrap();
    let seven_zip_dir = tmp.path().join("7z");
    std::fs::create_dir_all(&seven_zip_dir).unwrap();
    std::fs::write(seven_zip_dir.join("7z.exe"), "#!/bin/sh\nexit 3\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            seven_zip_dir.join("7z.exe"),
            // `Permissions` struct lives in std::fs; `from_mode` comes from
            // the PermissionsExt trait imported above. (The re-export under
            // std::os:unix::fs is private — on Linux.)
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    let installer = tmp.path().join("Sandboxie-Classic-fake.exe");
    std::fs::write(&installer, b"fake-installer").unwrap();

    // spawn 层瞬态错（coverage 单进程高并发 fork EAGAIN 家族，见
    // extract_retrying_spawn_flake 注释）有界重试；其余错误立即采纳。
    let mut attempts = 0;
    let err = loop {
        attempts += 1;
        match extract_release(&installer, tmp.path()).await {
            Err(e) if attempts < 3 && format!("{e:#}").starts_with("spawn 7z at ") => {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            other => break other.unwrap_err(),
        }
    };
    let msg = format!("{err:#}");
    assert!(msg.contains("7z extraction failed"), "actual err: {msg}");
}

// ---------------------------------------------------------------------------
// 覆盖率批次：resolve_seven_zip 的 system 臂（机器依赖
// 守卫：本机装有系统 7-Zip 才测；干净机器会走网络下载分支，本测试绝不
// 联网）。cached 臂已由上面 prefers_cached 测试钉住。
// ---------------------------------------------------------------------------

#[test]
fn resolve_seven_zip_uses_system_7z_when_no_cache() {
    // PATH 读取串行（本地 cargo test 单进程并行下的实证竞态）：find_system_7z
    // 走 `where`（读进程全局 PATH），并行 PATH 注入用例（本文件 probe +
    // cov_wave6b_tests）会临时前插 fakebin——本测试曾无锁并发时把「系统
    // 7z」解析到别用例的假路径、对方 tempdir 删除后 exists() 假红（CI
    // nextest 每测试独立进程不受影响，仅本地形态暴露）。锁必须横跨
    // resolve_seven_zip 的 await，而 clippy 禁止 async 内持 std 锁跨
    // await——故同 resolve_and_status_hit_system_branch_via_path_probe
    // 形态：同步测试 + 自建 runtime block_on。PATH_LOCK 是 cfg(windows)
    //（7z.exe 是 Windows 可执行，注入用例全在 Windows 形态）——Linux 无
    // 注入用例，语句级 cfg 免锁直跑。
    #[cfg(windows)]
    let _path_guard = super::cov_tests::PATH_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let (ok, src) = seven_zip_status(tmp.path());
    if src != "system" {
        eprintln!("skip: 本机无系统 7z（ok={ok}, src={src}），system 臂不可离线测");
        return;
    }
    let p = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(resolve_seven_zip(tmp.path()))
        .unwrap();
    assert_ne!(
        p,
        tmp.path().join("7z").join("7z.exe"),
        "无缓存必不返回 cached 路径"
    );
    assert!(p.exists(), "系统 7z 路径必须真实存在: {}", p.display());
}

// ---------------------------------------------------------------------------
// AGT 覆盖率批次：find_system_7z 的 `where` 命中臂 +
// resolve/status 的 system 分支。PATH 前插一个含假 7z.exe 的目录确定性
// 触发（where 按当前目录 + PATH 顺序搜索，前插必命中），绝不进网络下载
// 分支。前插只是超集、不破坏并行测试的工具解析；退出前恢复原 PATH。
// ---------------------------------------------------------------------------

#[cfg(windows)]
#[test]
fn resolve_and_status_hit_system_branch_via_path_probe() {
    // PATH 注入与 cov_wave6b_tests 的另两个 PATH 用例共用一把锁串行——
    // 进程全局环境无法隔离，只能靠互斥消除用例间竞态。
    // 锁必须横跨 resolve_seven_zip 的 await，而 clippy 禁止 async 内持
    // std 锁跨 await——故用同步测试 + 自建 runtime block_on。
    let _path_guard = super::cov_tests::PATH_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let fake_dir = tmp.path().join("fakebin");
    std::fs::create_dir_all(&fake_dir).unwrap();
    let fake_7z = fake_dir.join("7z.exe");
    std::fs::write(&fake_7z, b"not-a-pe").unwrap();

    let old = std::env::var("PATH").unwrap_or_default();
    // edition 2024：set_var 是 unsafe（进程全局副作用）。
    // SAFETY: 测试进程内临时前插 PATH；恢复在下方，且泄漏也只是超集。
    unsafe {
        std::env::set_var("PATH", format!("{};{}", fake_dir.display(), old));
    }

    // seven_zip_status：无缓存目录 → find_system_7z 命中 system 分支
    let no_cache = tmp.path().join("no_cache_dir");
    assert_eq!(
        seven_zip_status(&no_cache),
        (true, "system"),
        "PATH 前插假 7z.exe 必报 system"
    );

    // resolve_seven_zip：无缓存 → system 臂（info! + 返回），不触发下载
    let rt = tmp.path().join("rt");
    std::fs::create_dir_all(&rt).unwrap();
    let got = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(resolve_seven_zip(&rt))
        .unwrap();
    // 断言走 canonicalize_for_compare：tempfile 在 8.3 短名启用的卷上给
    // 短名（LOCALA~1），where.exe 输出长名（localadmin）——语义同路径，
    // 文字比较会机器相关假红（远端 zoo 用户名无 8.3 缩短所以不显）。
    assert_eq!(
        nemesis_path::paths::canonicalize_for_compare(&got),
        nemesis_path::paths::canonicalize_for_compare(&fake_7z),
        "必须返回 where 找到的假 system 7z"
    );

    // SAFETY: 恢复原 PATH。
    unsafe {
        std::env::set_var("PATH", old);
    }
}

// ---------------------------------------------------------------------------
// BUG-20261207-007 回归锁：extract_release 的守卫 offload 在多线程 runtime
//（block_in_place 臂）下同样保持错误传播。既有 propagation 测试跑在
// #[tokio::test]（current_thread → run_off_worker 内联臂），此测试补
// block_in_place 臂（BUG-172 家族修复的守卫双路覆盖）。
// ---------------------------------------------------------------------------

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn extract_release_propagates_error_on_multithread_runtime() {
    let _log = crate::test_util::capture_logs();
    let tmp = tempfile::tempdir().unwrap();
    // cached 假 7z（where.exe 副本）→ resolve 命中 cached 臂绝不下载；
    // 假 installer 必然非零退出 → 错误经 offload 包装原样传播。
    let seven_zip_dir = tmp.path().join("7z");
    std::fs::create_dir_all(&seven_zip_dir).unwrap();
    let windir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let real_where = std::path::Path::new(&windir)
        .join("System32")
        .join("where.exe");
    std::fs::copy(&real_where, seven_zip_dir.join("7z.exe")).unwrap();
    let installer = tmp.path().join("Sandboxie-Classic-fake.exe");
    std::fs::write(&installer, b"fake-installer").unwrap();

    let err = extract_release(&installer, tmp.path()).await.unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("7z extraction failed"), "{msg}");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn extract_release_propagates_error_on_multithread_runtime() {
    let _log = crate::test_util::capture_logs();
    let tmp = tempfile::tempdir().unwrap();
    let seven_zip_dir = tmp.path().join("7z");
    std::fs::create_dir_all(&seven_zip_dir).unwrap();
    std::fs::write(seven_zip_dir.join("7z.exe"), "#!/bin/sh\nexit 3\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            seven_zip_dir.join("7z.exe"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    let installer = tmp.path().join("Sandboxie-Classic-fake.exe");
    std::fs::write(&installer, b"fake-installer").unwrap();

    // spawn 层瞬态错有界重试（fork EAGAIN 家族，见既有 unix propagation 测试）。
    let mut attempts = 0;
    let err = loop {
        attempts += 1;
        match extract_release(&installer, tmp.path()).await {
            Err(e) if attempts < 3 && format!("{e:#}").starts_with("spawn 7z at ") => {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            other => break other.unwrap_err(),
        }
    };
    let msg = format!("{err:#}");
    assert!(msg.contains("7z extraction failed"), "actual err: {msg}");
}

// ---------------------------------------------------------------------------
// BUG-20261213-009：7z.zip 下载链 stall 客户端回归。
// 旧形态 reqwest 总超时 60s 在慢速网络（GitHub 直链 ~10KB/s，download.rs
// 278 修复注释实测值）下 1.5MB 归档永远下不完；改 stall 式（connect 30s +
// read_timeout，与 download.rs 共用常量与 400ms 测试缝）后，半死上游的
// 失败必须秒级返回且仍是 timeout 错误。
// ---------------------------------------------------------------------------

/// 半死上游：回完整响应头 + 半截 body 后断流（Content-Length 说谎）。
async fn serve_body_stall_7z() -> String {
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

#[tokio::test]
async fn fetch_7z_zip_body_stall_fails_fast_with_timeout() {
    let url = serve_body_stall_7z().await;
    let started = std::time::Instant::now();
    let err = fetch_zip_bytes_with_retry_capped(&url, 1024)
        .await
        .expect_err("stall source must fail");
    // 三次重试 × 400ms read stall + 退避（0.5s+1s）≈ 3.7s；给宽裕上限。
    // 旧总超时形态同一场景要 ~180s——本断言是形态回归锁。
    assert!(
        started.elapsed() < std::time::Duration::from_secs(15),
        "stall 失败必须秒级返回（stall 客户端形态），took {:?}",
        started.elapsed()
    );
    // 每次尝试的读体失败都带 attempt 锚（重试链走读体错误臂）。
    let msg = format!("{err:#}");
    assert!(msg.contains("attempt"), "必须走重试链: {msg}");
}

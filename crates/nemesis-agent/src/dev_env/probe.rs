//! 本机开发工具链跨平台并发探测器（29 项，按 OS 过滤）。
//!
//! 探测纪律：
//! - 所有子进程恒设 `Stdio::null()` stdin + Windows `CREATE_NO_WINDOW` + 明确超时（普通 2s / `vswhere` 5s）。
//! - 严禁依赖外部网络，绝不触发包管理器自动下载。
//! - 任何 `read_dir` 枚举结果必须显式排序，消除 NTFS 与 ext4 遍历顺序差异。
//! - Python 探测显式排除 `WindowsApps` 空壳 Store 存根。

use futures::future::join_all;
use nemesis_config::dev_env::{DetectedInstance, DetectedTool, builtin_catalog_for_current_os};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

const CMD_TIMEOUT: Duration = Duration::from_secs(2);
const VSWHERE_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 运行单条子进程并捕获 stdout/stderr（带超时与无窗旗标）。
async fn run_cmd_capture(
    program: &Path,
    args: &[&str],
    timeout: Duration,
) -> Option<(String, String)> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let child = cmd.spawn().ok()?;
    let output = tokio::time::timeout(timeout, child.wait_with_output())
        .await
        .ok()?
        .ok()?;
    // 某些工具（如 java -version）把版本写到 stderr，或返回非 0 但仍输出有效版本，
    // 因此只要进程正常结束且有输出即返回供调用方解析。
    let stdout = decode_console_bytes(&output.stdout);
    let stderr = decode_console_bytes(&output.stderr);
    if !output.status.success() && stdout.trim().is_empty() && stderr.trim().is_empty() {
        return None;
    }
    Some((stdout, stderr))
}

/// 兼容 Windows UTF-16LE（如 `wsl -l -q`）与常规 UTF-8 输出解码。
pub(crate) fn decode_console_bytes(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    // 识别 UTF-16LE（带 BOM 或偶数长度且 NUL 字节占比高）
    let is_utf16le = bytes.starts_with(&[0xFF, 0xFE])
        || (bytes.len() >= 4
            && bytes.len().is_multiple_of(2)
            && bytes.iter().skip(1).step_by(2).filter(|&&b| b == 0).count() * 2 >= bytes.len() / 2);
    if is_utf16le {
        let slice = if bytes.starts_with(&[0xFF, 0xFE]) {
            &bytes[2..]
        } else {
            bytes
        };
        let u16s: Vec<u16> = slice
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s).replace('\0', "");
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// 取输出首个非空行并裁剪到合适长度。
pub(crate) fn first_nonempty_line(s: &str) -> Option<String> {
    s.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| truncate_chars(l, 120))
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

/// 判断路径是否为 Windows Store `WindowsApps` 下的空壳 Python 跳转存根。
pub(crate) fn is_windows_apps_python_stub(path: &Path) -> bool {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    lower.contains("\\microsoft\\windowsapps\\python")
        || lower.contains("/microsoft/windowsapps/python")
}

/// 判断路径是否在 PATH 中通过 `which` 可直接命中（排除 Python stub）。
fn which_first(name: &str, skip_python_stub: bool) -> Option<PathBuf> {
    let all = which::which_all(name).ok()?;
    for p in all {
        if skip_python_stub && is_windows_apps_python_stub(&p) {
            continue;
        }
        if p.exists() {
            return Some(p);
        }
    }
    None
}

/// 返回按名称排序的目录直系子条目路径列表（规避跨平台 read_dir 顺序不确定）。
fn sorted_dir_entries(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    entries
}

/// 按数值段比较版本号（用于挑选最新 SDK / NDK / MSVC 工具集版本）。
pub(crate) fn parse_version_key(name: &str) -> Vec<u64> {
    name.split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<u64>().unwrap_or(0))
        .collect()
}

fn pick_existing(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates.iter().find(|p| p.exists()).cloned()
}

fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

/// 并发探测当前 OS 适用的全部内置工具链。
pub async fn probe_all_current_os() -> BTreeMap<String, DetectedTool> {
    let specs = builtin_catalog_for_current_os();
    let futs = specs.into_iter().map(|spec| async move {
        let detected = probe_single_builtin(spec.id).await;
        (spec.id.to_string(), detected)
    });
    join_all(futs).await.into_iter().collect()
}

/// 按内置工具 id 定向探测单个工具（供启动自检单点修正与并发全扫复用）。
pub async fn probe_single_builtin(id: &str) -> DetectedTool {
    match id {
        "msvc" => probe_msvc().await,
        "windows_sdk" => probe_windows_sdk().await,
        "mingw" => probe_mingw().await,
        "gcc" => probe_gcc().await,
        "llvm" => probe_llvm().await,
        "xcode_clt" => probe_xcode_clt().await,
        "cmake" => probe_cmake().await,
        "ninja" => probe_ninja().await,
        "make" => probe_make().await,
        "msbuild" => probe_msbuild().await,
        "vcpkg" => probe_vcpkg().await,
        "conan" => probe_simple_cli("conan", &["--version"], &[]).await,
        "pkg_config" => probe_simple_cli("pkg-config", &["--version"], &[]).await,
        "rust" => probe_rust().await,
        "go" => probe_go().await,
        "node" => probe_node().await,
        "python" => probe_python().await,
        "java" => probe_java().await,
        "dotnet" => probe_dotnet().await,
        "android_sdk" => probe_android_sdk().await,
        "android_ndk" => probe_android_ndk().await,
        "flutter" => probe_flutter().await,
        "windbg" => probe_windbg().await,
        "gdb_lldb" => probe_gdb_lldb().await,
        "git" => probe_git().await,
        "docker" => probe_docker().await,
        "seven_zip" => probe_seven_zip().await,
        "pwsh" => probe_pwsh().await,
        "wsl" => probe_wsl().await,
        "curl_ssh" => probe_curl_ssh().await,
        _ => DetectedTool::missing(),
    }
}

/// 按可执行文件名尝试 `which` 补救自定义失效路径（排除 WindowsApps Python stub）。
pub fn rescue_custom_path_by_which(old_path: &str) -> Option<String> {
    let fname = Path::new(old_path.trim()).file_name()?.to_str()?;
    if fname.is_empty() {
        return None;
    }
    let lower = fname.to_ascii_lowercase();
    let skip_stub = lower.starts_with("python");
    let found = which_first(fname, skip_stub)?;
    let s = found.to_string_lossy().into_owned();
    if s.eq_ignore_ascii_case(old_path.trim()) {
        return None;
    }
    Some(s)
}

async fn probe_simple_cli(bin: &str, version_args: &[&str], fallbacks: &[PathBuf]) -> DetectedTool {
    let (path, in_path) = if let Some(p) = which_first(bin, false) {
        (p, true)
    } else if let Some(p) = pick_existing(fallbacks) {
        (p, false)
    } else {
        return DetectedTool::missing();
    };
    let version = run_cmd_capture(&path, version_args, CMD_TIMEOUT)
        .await
        .and_then(|(out, err)| first_nonempty_line(&out).or_else(|| first_nonempty_line(&err)));
    let p_str = path.to_string_lossy().into_owned();
    DetectedTool {
        found: true,
        path: Some(p_str.clone()),
        anchor_path: Some(p_str),
        version,
        in_path,
        ..Default::default()
    }
}

// =========================================================================
// 1. C/C++ 与原生工具链
// =========================================================================

#[derive(serde::Deserialize)]
struct VsWhereEntry {
    #[serde(rename = "instanceId", default)]
    instance_id: String,
    #[serde(rename = "displayName", default)]
    display_name: String,
    #[serde(rename = "installationPath", default)]
    installation_path: String,
    #[serde(rename = "installationVersion", default)]
    installation_version: String,
    #[serde(rename = "productId", default)]
    product_id: String,
}

/// 纯函数：解析 `vswhere -all -products * -format json` 输出并组装实例信息。
pub(crate) fn parse_vswhere_json(raw: &str) -> Vec<DetectedInstance> {
    let Ok(entries) = serde_json::from_str::<Vec<VsWhereEntry>>(raw) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in entries {
        if e.installation_path.trim().is_empty() {
            continue;
        }
        let root = PathBuf::from(&e.installation_path);
        let inst = inspect_vs_installation(
            if e.instance_id.is_empty() {
                format!("vs-{}", out.len())
            } else {
                e.instance_id
            },
            if e.display_name.is_empty() {
                e.product_id.clone()
            } else {
                e.display_name
            },
            (!e.installation_version.is_empty()).then_some(e.installation_version),
            &root,
        );
        out.push(inst);
    }
    sort_vs_instances(&mut out);
    out
}

fn inspect_vs_installation(
    instance_id: String,
    label: String,
    version: Option<String>,
    root: &Path,
) -> DetectedInstance {
    let vcvars64 = root.join(r"VC\Auxiliary\Build\vcvars64.bat");
    let vcvarsall = root.join(r"VC\Auxiliary\Build\vcvarsall.bat");
    let vsdevcmd = root.join(r"Common7\Tools\VsDevCmd.bat");
    let init_script = if vcvars64.exists() {
        Some(vcvars64)
    } else if vcvarsall.exists() {
        Some(vcvarsall)
    } else if vsdevcmd.exists() {
        Some(vsdevcmd)
    } else {
        None
    };

    let msvc_dir = root.join(r"VC\Tools\MSVC");
    let mut msvc_versions: Vec<String> = sorted_dir_entries(&msvc_dir)
        .into_iter()
        .filter(|p| p.is_dir())
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    msvc_versions.sort_by_key(|b| std::cmp::Reverse(parse_version_key(b)));

    let has_cpp_tools = msvc_versions.iter().any(|v| {
        msvc_dir.join(v).join(r"bin\Hostx64\x64\cl.exe").exists()
            || msvc_dir.join(v).join(r"bin\Hostx86\x64\cl.exe").exists()
            || msvc_dir.join(v).join(r"bin\Hostx86\x86\cl.exe").exists()
    });

    let mut workloads = Vec::new();
    if let Some(latest_vc) = msvc_versions.first()
        && has_cpp_tools
    {
        workloads.push(format!("MSVC {latest_vc}"));
    }
    if root.join(r"MSBuild\Current\Bin\MSBuild.exe").exists() {
        workloads.push("MSBuild".to_string());
    }
    if root
        .join(r"Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin\cmake.exe")
        .exists()
    {
        workloads.push("CMake".to_string());
    }

    let anchor_path = init_script
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.to_string_lossy().into_owned());

    DetectedInstance {
        instance_id,
        label,
        version,
        install_path: root.to_string_lossy().into_owned(),
        init_script: init_script.map(|p| p.to_string_lossy().into_owned()),
        anchor_path: Some(anchor_path),
        has_cpp_tools,
        workloads,
    }
}

fn sort_vs_instances(instances: &mut [DetectedInstance]) {
    instances.sort_by(|a, b| {
        b.has_cpp_tools
            .cmp(&a.has_cpp_tools)
            .then_with(|| {
                parse_version_key(b.version.as_deref().unwrap_or(""))
                    .cmp(&parse_version_key(a.version.as_deref().unwrap_or("")))
            })
            .then_with(|| a.instance_id.cmp(&b.instance_id))
    });
}

fn find_vs_fallback_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for base in [
        r"C:\Program Files\Microsoft Visual Studio",
        r"C:\Program Files (x86)\Microsoft Visual Studio",
    ] {
        let base_p = Path::new(base);
        if !base_p.exists() {
            continue;
        }
        for year_dir in sorted_dir_entries(base_p) {
            if !year_dir.is_dir() {
                continue;
            }
            for edition_dir in sorted_dir_entries(&year_dir) {
                if edition_dir.is_dir()
                    && (edition_dir.join(r"VC\Auxiliary\Build").exists()
                        || edition_dir.join(r"Common7\Tools\VsDevCmd.bat").exists())
                {
                    roots.push(edition_dir);
                }
            }
        }
    }
    roots
}

async fn probe_msvc() -> DetectedTool {
    if !cfg!(windows) {
        return DetectedTool::missing();
    }
    let vswhere_candidates = [
        PathBuf::from(r"C:\Program Files (x86)\Microsoft Visual Studio\Installer\vswhere.exe"),
        PathBuf::from(r"C:\Program Files\Microsoft Visual Studio\Installer\vswhere.exe"),
    ];
    let mut instances = Vec::new();
    if let Some(vswhere) = pick_existing(&vswhere_candidates)
        && let Some((stdout, _)) = run_cmd_capture(
            &vswhere,
            &["-all", "-products", "*", "-format", "json"],
            VSWHERE_TIMEOUT,
        )
        .await
    {
        instances = parse_vswhere_json(&stdout);
    }
    if instances.is_empty() {
        for root in find_vs_fallback_roots() {
            let label = root
                .parent()
                .and_then(|p| p.file_name())
                .zip(root.file_name())
                .map(|(y, e)| {
                    format!(
                        "Visual Studio {} {}",
                        y.to_string_lossy(),
                        e.to_string_lossy()
                    )
                })
                .unwrap_or_else(|| "Visual Studio".to_string());
            let id = label.to_ascii_lowercase().replace(' ', "-");
            instances.push(inspect_vs_installation(id, label, None, &root));
        }
        sort_vs_instances(&mut instances);
    }

    let Some(primary) = instances.first() else {
        return DetectedTool::missing();
    };
    DetectedTool {
        found: true,
        path: Some(primary.install_path.clone()),
        anchor_path: primary.anchor_path.clone(),
        version: primary.version.clone(),
        in_path: which_first("cl", false).is_some(),
        init_script: primary.init_script.clone(),
        extra_info: Some(if primary.workloads.is_empty() {
            primary.label.clone()
        } else {
            format!("{} · {}", primary.label, primary.workloads.join(", "))
        }),
        instances,
    }
}

#[cfg(windows)]
fn read_windows_kits_root_from_reg() -> Option<PathBuf> {
    use winreg::RegKey;
    use winreg::enums::HKEY_LOCAL_MACHINE;

    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    for sub in [
        r"SOFTWARE\Microsoft\Windows Kits\Installed Roots",
        r"SOFTWARE\WOW6432Node\Microsoft\Windows Kits\Installed Roots",
    ] {
        if let Ok(key) = hklm.open_subkey(sub)
            && let Ok(val) = key.get_value::<String, _>("KitsRoot10")
        {
            let p = PathBuf::from(val.trim_end_matches(['\\', '/']));
            if p.exists() {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(not(windows))]
fn read_windows_kits_root_from_reg() -> Option<PathBuf> {
    None
}

async fn probe_windows_sdk() -> DetectedTool {
    if !cfg!(windows) {
        return DetectedTool::missing();
    }
    let root = read_windows_kits_root_from_reg().or_else(|| {
        pick_existing(&[
            PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10"),
            PathBuf::from(r"C:\Program Files\Windows Kits\10"),
        ])
    });
    let Some(root) = root else {
        return DetectedTool::missing();
    };
    let include_dir = root.join("Include");
    let mut versions: Vec<String> = sorted_dir_entries(&include_dir)
        .into_iter()
        .filter(|p| p.is_dir())
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .filter(|n| n.starts_with("10."))
        .collect();
    versions.sort_by_key(|b| std::cmp::Reverse(parse_version_key(b)));
    if versions.is_empty() {
        return DetectedTool::missing();
    }
    let latest = versions[0].clone();
    let anchor = include_dir.join(&latest).join("um").join("Windows.h");
    let anchor_str = if anchor.exists() {
        anchor.to_string_lossy().into_owned()
    } else {
        include_dir.join(&latest).to_string_lossy().into_owned()
    };
    let extra = if versions.len() > 1 {
        let shown: Vec<&str> = versions.iter().take(4).map(String::as_str).collect();
        Some(format!("已装版本: {}", shown.join(", ")))
    } else {
        None
    };
    DetectedTool {
        found: true,
        path: Some(root.to_string_lossy().into_owned()),
        anchor_path: Some(anchor_str),
        version: Some(latest),
        in_path: false,
        init_script: None,
        extra_info: extra,
        instances: Vec::new(),
    }
}

async fn probe_mingw() -> DetectedTool {
    if !cfg!(windows) {
        return DetectedTool::missing();
    }
    let fallbacks = vec![
        PathBuf::from(r"C:\msys64\ucrt64\bin\gcc.exe"),
        PathBuf::from(r"C:\msys64\mingw64\bin\gcc.exe"),
        PathBuf::from(r"C:\msys64\clang64\bin\gcc.exe"),
        PathBuf::from(r"D:\msys64\ucrt64\bin\gcc.exe"),
        PathBuf::from(r"D:\msys64\mingw64\bin\gcc.exe"),
        PathBuf::from(r"C:\mingw64\bin\gcc.exe"),
        PathBuf::from(r"C:\MinGW\bin\gcc.exe"),
    ];
    probe_simple_cli("gcc", &["--version"], &fallbacks).await
}

async fn probe_gcc() -> DetectedTool {
    if cfg!(windows) {
        return DetectedTool::missing();
    }
    probe_simple_cli("gcc", &["--version"], &[PathBuf::from("/usr/bin/gcc")]).await
}

async fn probe_llvm() -> DetectedTool {
    let mut fallbacks = Vec::new();
    if cfg!(windows) {
        fallbacks.push(PathBuf::from(r"C:\Program Files\LLVM\bin\clang.exe"));
        fallbacks.push(PathBuf::from(r"C:\msys64\clang64\bin\clang.exe"));
    } else if cfg!(target_os = "macos") {
        fallbacks.push(PathBuf::from("/opt/homebrew/opt/llvm/bin/clang"));
        fallbacks.push(PathBuf::from("/usr/local/opt/llvm/bin/clang"));
    } else {
        fallbacks.push(PathBuf::from("/usr/bin/clang"));
    }
    probe_simple_cli("clang", &["--version"], &fallbacks).await
}

async fn probe_xcode_clt() -> DetectedTool {
    if !cfg!(target_os = "macos") {
        return DetectedTool::missing();
    }
    let Some((out, _)) = run_cmd_capture(Path::new("xcode-select"), &["-p"], CMD_TIMEOUT).await
    else {
        return DetectedTool::missing();
    };
    let dev_dir = out.trim();
    if dev_dir.is_empty() || !Path::new(dev_dir).exists() {
        return DetectedTool::missing();
    }
    let version = run_cmd_capture(Path::new("/usr/bin/clang"), &["--version"], CMD_TIMEOUT)
        .await
        .and_then(|(o, _)| first_nonempty_line(&o));
    DetectedTool {
        found: true,
        path: Some(dev_dir.to_string()),
        anchor_path: Some(dev_dir.to_string()),
        version,
        in_path: true,
        ..Default::default()
    }
}

// =========================================================================
// 2. 构建与包管理
// =========================================================================

async fn probe_cmake() -> DetectedTool {
    let mut fallbacks = Vec::new();
    if cfg!(windows) {
        fallbacks.push(PathBuf::from(r"C:\Program Files\CMake\bin\cmake.exe"));
        for vs in find_vs_fallback_roots() {
            fallbacks
                .push(vs.join(r"Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin\cmake.exe"));
        }
    }
    probe_simple_cli("cmake", &["--version"], &fallbacks).await
}

async fn probe_ninja() -> DetectedTool {
    let mut fallbacks = Vec::new();
    if cfg!(windows) {
        for vs in find_vs_fallback_roots() {
            fallbacks
                .push(vs.join(r"Common7\IDE\CommonExtensions\Microsoft\CMake\Ninja\ninja.exe"));
        }
    }
    probe_simple_cli("ninja", &["--version"], &fallbacks).await
}

async fn probe_make() -> DetectedTool {
    for bin in ["make", "mingw32-make", "gmake", "nmake"] {
        if let Some(p) = which_first(bin, false) {
            let args: &[&str] = if bin == "nmake" {
                &["/?"]
            } else {
                &["--version"]
            };
            let version = run_cmd_capture(&p, args, CMD_TIMEOUT)
                .await
                .and_then(|(o, e)| first_nonempty_line(&o).or_else(|| first_nonempty_line(&e)));
            let ps = p.to_string_lossy().into_owned();
            return DetectedTool {
                found: true,
                path: Some(ps.clone()),
                anchor_path: Some(ps),
                version,
                in_path: true,
                ..Default::default()
            };
        }
    }
    DetectedTool::missing()
}

async fn probe_msbuild() -> DetectedTool {
    if !cfg!(windows) {
        return DetectedTool::missing();
    }
    let mut fallbacks: Vec<PathBuf> = find_vs_fallback_roots()
        .into_iter()
        .map(|vs| vs.join(r"MSBuild\Current\Bin\MSBuild.exe"))
        .collect();
    fallbacks.push(PathBuf::from(
        r"C:\Windows\Microsoft.NET\Framework64\v4.0.30319\MSBuild.exe",
    ));
    probe_simple_cli("MSBuild", &["-version", "-nologo"], &fallbacks).await
}

async fn probe_vcpkg() -> DetectedTool {
    let mut candidates = Vec::new();
    if let Ok(root) = std::env::var("VCPKG_ROOT")
        && !root.trim().is_empty()
    {
        let r = PathBuf::from(root.trim());
        candidates.push(r.join(if cfg!(windows) { "vcpkg.exe" } else { "vcpkg" }));
    }
    let mut in_path = false;
    let bin = if let Some(p) = which_first("vcpkg", false) {
        in_path = true;
        Some(p)
    } else {
        if cfg!(windows) {
            candidates.push(PathBuf::from(r"C:\vcpkg\vcpkg.exe"));
            candidates.push(PathBuf::from(r"D:\vcpkg\vcpkg.exe"));
        }
        if let Some(home) = user_home_dir() {
            candidates.push(home.join("vcpkg").join(if cfg!(windows) {
                "vcpkg.exe"
            } else {
                "vcpkg"
            }));
        }
        pick_existing(&candidates)
    };
    let Some(path) = bin else {
        return DetectedTool::missing();
    };
    let version = run_cmd_capture(&path, &["version"], CMD_TIMEOUT)
        .await
        .and_then(|(o, _)| first_nonempty_line(&o));
    let toolchain = path
        .parent()
        .map(|p| p.join("scripts/buildsystems/vcpkg.cmake"))
        .filter(|p| p.exists())
        .map(|p| format!("CMake toolchain: {}", p.display()));
    let ps = path.to_string_lossy().into_owned();
    DetectedTool {
        found: true,
        path: Some(ps.clone()),
        anchor_path: Some(ps),
        version,
        in_path,
        extra_info: toolchain,
        ..Default::default()
    }
}

// =========================================================================
// 3. 编程语言运行时
// =========================================================================

async fn probe_rust() -> DetectedTool {
    let mut fallbacks = Vec::new();
    if let Some(home) = user_home_dir() {
        fallbacks.push(home.join(".cargo").join("bin").join(if cfg!(windows) {
            "rustc.exe"
        } else {
            "rustc"
        }));
    }
    let mut tool = probe_simple_cli("rustc", &["--version"], &fallbacks).await;
    if !tool.found {
        return tool;
    }
    // 顺带查 rustup 已装交叉编译 targets
    let rustup_bin = which_first("rustup", false).or_else(|| {
        user_home_dir().map(|h| {
            h.join(".cargo").join("bin").join(if cfg!(windows) {
                "rustup.exe"
            } else {
                "rustup"
            })
        })
    });
    if let Some(rustup) = rustup_bin.filter(|p| p.exists())
        && let Some((out, _)) =
            run_cmd_capture(&rustup, &["target", "list", "--installed"], CMD_TIMEOUT).await
    {
        let targets: Vec<&str> = out
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if !targets.is_empty() {
            let shown: Vec<&str> = targets.iter().take(6).copied().collect();
            let suffix = if targets.len() > 6 {
                format!(" (+{} 个)", targets.len() - 6)
            } else {
                String::new()
            };
            tool.extra_info = Some(format!("targets: {}{suffix}", shown.join(", ")));
        }
    }
    tool
}

async fn probe_go() -> DetectedTool {
    let mut fallbacks = Vec::new();
    if cfg!(windows) {
        fallbacks.push(PathBuf::from(r"C:\Program Files\Go\bin\go.exe"));
    } else {
        fallbacks.push(PathBuf::from("/usr/local/go/bin/go"));
    }
    probe_simple_cli("go", &["version"], &fallbacks).await
}

async fn probe_node() -> DetectedTool {
    let mut fallbacks = Vec::new();
    if cfg!(windows) {
        fallbacks.push(PathBuf::from(r"C:\Program Files\nodejs\node.exe"));
    }
    let mut tool = probe_simple_cli("node", &["--version"], &fallbacks).await;
    if !tool.found {
        return tool;
    }
    let mut extras = Vec::new();
    if which_first("npm", false).is_some() {
        extras.push("npm");
    }
    if which_first("pnpm", false).is_some() {
        extras.push("pnpm");
    }
    if which_first("yarn", false).is_some() {
        extras.push("yarn");
    }
    if !extras.is_empty() {
        tool.extra_info = Some(format!("包管理: {}", extras.join(", ")));
    }
    tool
}

async fn probe_python() -> DetectedTool {
    // 先查 PATH 中非 WindowsApps stub 的 python3 / python
    let mut found_path: Option<(PathBuf, bool)> = None;
    for bin in ["python3", "python"] {
        if let Some(p) = which_first(bin, true) {
            found_path = Some((p, true));
            break;
        }
    }
    // Windows 兜底：通过 py -0p 查找真实安装
    if found_path.is_none()
        && cfg!(windows)
        && let Some(py_launcher) = which_first("py", false)
        && let Some((out, _)) = run_cmd_capture(&py_launcher, &["-0p"], CMD_TIMEOUT).await
    {
        for line in out.lines() {
            // 形态: " -V:3.12 *        C:\Python312\python.exe"
            if let Some(idx) = line.find(":\\") {
                let candidate = PathBuf::from(line[idx.saturating_sub(1)..].trim());
                if candidate.exists() && !is_windows_apps_python_stub(&candidate) {
                    found_path = Some((candidate, false));
                    break;
                }
            }
        }
    }
    let Some((path, in_path)) = found_path else {
        return DetectedTool::missing();
    };
    let version = run_cmd_capture(&path, &["--version"], CMD_TIMEOUT)
        .await
        .and_then(|(o, e)| first_nonempty_line(&o).or_else(|| first_nonempty_line(&e)));
    let ps = path.to_string_lossy().into_owned();
    DetectedTool {
        found: true,
        path: Some(ps.clone()),
        anchor_path: Some(ps),
        version,
        in_path,
        ..Default::default()
    }
}

async fn probe_java() -> DetectedTool {
    let mut candidates = Vec::new();
    if let Ok(jh) = std::env::var("JAVA_HOME")
        && !jh.trim().is_empty()
    {
        let bin = PathBuf::from(jh.trim()).join("bin");
        candidates.push(bin.join(if cfg!(windows) { "javac.exe" } else { "javac" }));
        candidates.push(bin.join(if cfg!(windows) { "java.exe" } else { "java" }));
    }
    let (path, in_path) = if let Some(p) = pick_existing(&candidates) {
        (
            p,
            which_first("javac", false).is_some() || which_first("java", false).is_some(),
        )
    } else if let Some(p) = which_first("javac", false).or_else(|| which_first("java", false)) {
        (p, true)
    } else {
        return DetectedTool::missing();
    };
    let version = run_cmd_capture(&path, &["-version"], CMD_TIMEOUT)
        .await
        .and_then(|(o, e)| first_nonempty_line(&o).or_else(|| first_nonempty_line(&e)));
    let ps = path.to_string_lossy().into_owned();
    DetectedTool {
        found: true,
        path: Some(ps.clone()),
        anchor_path: Some(ps),
        version,
        in_path,
        ..Default::default()
    }
}

async fn probe_dotnet() -> DetectedTool {
    let mut fallbacks = Vec::new();
    if cfg!(windows) {
        fallbacks.push(PathBuf::from(r"C:\Program Files\dotnet\dotnet.exe"));
    }
    probe_simple_cli("dotnet", &["--version"], &fallbacks).await
}

// =========================================================================
// 4. 移动与跨端 SDK
// =========================================================================

fn find_android_sdk_root() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    for env_key in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Ok(v) = std::env::var(env_key)
            && !v.trim().is_empty()
        {
            candidates.push(PathBuf::from(v.trim()));
        }
    }
    if cfg!(windows) {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            candidates.push(PathBuf::from(local).join("Android").join("Sdk"));
        }
    } else if cfg!(target_os = "macos") {
        if let Some(home) = user_home_dir() {
            candidates.push(home.join("Library/Android/sdk"));
        }
    } else if let Some(home) = user_home_dir() {
        candidates.push(home.join("Android/Sdk"));
    }
    candidates
        .into_iter()
        .find(|p| p.is_dir() && (p.join("platform-tools").exists() || p.join("platforms").exists()))
}

async fn probe_android_sdk() -> DetectedTool {
    let Some(root) = find_android_sdk_root() else {
        return DetectedTool::missing();
    };
    let adb = root
        .join("platform-tools")
        .join(if cfg!(windows) { "adb.exe" } else { "adb" });
    let anchor = if adb.exists() {
        adb.to_string_lossy().into_owned()
    } else {
        root.to_string_lossy().into_owned()
    };
    let mut platforms: Vec<String> = sorted_dir_entries(&root.join("platforms"))
        .into_iter()
        .filter(|p| p.is_dir())
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    platforms.sort_by_key(|b| std::cmp::Reverse(parse_version_key(b)));
    let version = platforms.first().cloned();
    let extra = if !platforms.is_empty() {
        let shown: Vec<&str> = platforms.iter().take(4).map(String::as_str).collect();
        Some(format!("platforms: {}", shown.join(", ")))
    } else {
        None
    };
    DetectedTool {
        found: true,
        path: Some(root.to_string_lossy().into_owned()),
        anchor_path: Some(anchor),
        version,
        in_path: which_first("adb", false).is_some(),
        extra_info: extra,
        ..Default::default()
    }
}

async fn probe_android_ndk() -> DetectedTool {
    for env_key in ["ANDROID_NDK_HOME", "ANDROID_NDK_ROOT"] {
        if let Ok(v) = std::env::var(env_key) {
            let p = PathBuf::from(v.trim());
            if p.is_dir() {
                let ver = p.file_name().map(|n| n.to_string_lossy().into_owned());
                let ps = p.to_string_lossy().into_owned();
                return DetectedTool {
                    found: true,
                    path: Some(ps.clone()),
                    anchor_path: Some(ps),
                    version: ver,
                    in_path: false,
                    ..Default::default()
                };
            }
        }
    }
    if let Some(sdk) = find_android_sdk_root() {
        let ndk_parent = sdk.join("ndk");
        let mut vers: Vec<PathBuf> = sorted_dir_entries(&ndk_parent)
            .into_iter()
            .filter(|p| p.is_dir())
            .collect();
        vers.sort_by(|a, b| {
            let an = a
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let bn = b
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            parse_version_key(&bn).cmp(&parse_version_key(&an))
        });
        if let Some(latest) = vers.first() {
            let ver = latest.file_name().map(|n| n.to_string_lossy().into_owned());
            let ps = latest.to_string_lossy().into_owned();
            return DetectedTool {
                found: true,
                path: Some(ps.clone()),
                anchor_path: Some(ps),
                version: ver,
                in_path: false,
                ..Default::default()
            };
        }
    }
    DetectedTool::missing()
}

async fn probe_flutter() -> DetectedTool {
    let mut fallbacks = Vec::new();
    if let Ok(fr) = std::env::var("FLUTTER_ROOT")
        && !fr.trim().is_empty()
    {
        fallbacks.push(PathBuf::from(fr.trim()).join("bin").join(if cfg!(windows) {
            "flutter.bat"
        } else {
            "flutter"
        }));
    }
    let (path, in_path) = if let Some(p) = which_first("flutter", false) {
        (p, true)
    } else if let Some(p) = pick_existing(&fallbacks) {
        (p, false)
    } else {
        return DetectedTool::missing();
    };
    // 优先读取 <flutter_root>/version 文件，避免 `flutter --version` 触发网络检查超时
    let version = path
        .parent()
        .and_then(|bin| bin.parent())
        .and_then(|root| std::fs::read_to_string(root.join("version")).ok())
        .and_then(|s| first_nonempty_line(&s));
    let ps = path.to_string_lossy().into_owned();
    DetectedTool {
        found: true,
        path: Some(ps.clone()),
        anchor_path: Some(ps),
        version,
        in_path,
        ..Default::default()
    }
}

// =========================================================================
// 5. 调试与系统工具
// =========================================================================

async fn probe_windbg() -> DetectedTool {
    if !cfg!(windows) {
        return DetectedTool::missing();
    }
    let mut candidates = Vec::new();
    if let Some(kits) = read_windows_kits_root_from_reg() {
        candidates.push(kits.join(r"Debuggers\x64\cdb.exe"));
        candidates.push(kits.join(r"Debuggers\arm64\cdb.exe"));
        candidates.push(kits.join(r"Debuggers\x86\cdb.exe"));
    }
    candidates.push(PathBuf::from(
        r"C:\Program Files (x86)\Windows Kits\10\Debuggers\x64\cdb.exe",
    ));
    candidates.push(PathBuf::from(
        r"C:\Program Files\Windows Kits\10\Debuggers\x64\cdb.exe",
    ));

    let (path, in_path, is_cdb) = if let Some(p) = which_first("cdb", false) {
        (p, true, true)
    } else if let Some(p) = pick_existing(&candidates) {
        (p, false, true)
    } else if let Some(p) = which_first("windbgx", false) {
        (p, true, false)
    } else {
        return DetectedTool::missing();
    };

    let version = if is_cdb {
        run_cmd_capture(&path, &["-version"], CMD_TIMEOUT)
            .await
            .and_then(|(o, _)| first_nonempty_line(&o))
    } else {
        None
    };
    let ps = path.to_string_lossy().into_owned();
    DetectedTool {
        found: true,
        path: Some(ps.clone()),
        anchor_path: Some(ps),
        version,
        in_path,
        extra_info: Some(if is_cdb {
            "命令行调试器 cdb.exe（适用于崩溃 Dump 自动化分析）".to_string()
        } else {
            "WinDbgX GUI".to_string()
        }),
        ..Default::default()
    }
}

async fn probe_gdb_lldb() -> DetectedTool {
    let mut found = Vec::new();
    let mut primary: Option<(PathBuf, Option<String>)> = None;
    for bin in ["gdb", "lldb"] {
        if let Some(p) = which_first(bin, false) {
            let ver = run_cmd_capture(&p, &["--version"], CMD_TIMEOUT)
                .await
                .and_then(|(o, _)| first_nonempty_line(&o));
            found.push(format!("{bin}={}", p.display()));
            if primary.is_none() {
                primary = Some((p, ver));
            }
        }
    }
    let Some((path, version)) = primary else {
        return DetectedTool::missing();
    };
    let ps = path.to_string_lossy().into_owned();
    DetectedTool {
        found: true,
        path: Some(ps.clone()),
        anchor_path: Some(ps),
        version,
        in_path: true,
        extra_info: (found.len() > 1).then(|| found.join(" | ")),
        ..Default::default()
    }
}

async fn probe_git() -> DetectedTool {
    let mut fallbacks = Vec::new();
    if cfg!(windows) {
        fallbacks.push(PathBuf::from(r"C:\Program Files\Git\cmd\git.exe"));
    }
    probe_simple_cli("git", &["--version"], &fallbacks).await
}

async fn probe_docker() -> DetectedTool {
    for bin in ["docker", "podman"] {
        if let Some(p) = which_first(bin, false) {
            let version = run_cmd_capture(&p, &["--version"], CMD_TIMEOUT)
                .await
                .and_then(|(o, _)| first_nonempty_line(&o));
            let ps = p.to_string_lossy().into_owned();
            return DetectedTool {
                found: true,
                path: Some(ps.clone()),
                anchor_path: Some(ps),
                version,
                in_path: true,
                ..Default::default()
            };
        }
    }
    DetectedTool::missing()
}

async fn probe_seven_zip() -> DetectedTool {
    if !cfg!(windows) {
        return DetectedTool::missing();
    }
    let fallbacks = vec![
        PathBuf::from(r"C:\Program Files\7-Zip\7z.exe"),
        PathBuf::from(r"C:\Program Files (x86)\7-Zip\7z.exe"),
    ];
    probe_simple_cli("7z", &["i"], &fallbacks).await
}

async fn probe_pwsh() -> DetectedTool {
    let mut fallbacks = Vec::new();
    if cfg!(windows) {
        fallbacks.push(PathBuf::from(r"C:\Program Files\PowerShell\7\pwsh.exe"));
    }
    probe_simple_cli("pwsh", &["--version"], &fallbacks).await
}

async fn probe_wsl() -> DetectedTool {
    if !cfg!(windows) {
        return DetectedTool::missing();
    }
    let fallbacks = vec![PathBuf::from(r"C:\Windows\System32\wsl.exe")];
    let (path, in_path) = if let Some(p) = which_first("wsl", false) {
        (p, true)
    } else if let Some(p) = pick_existing(&fallbacks) {
        (p, false)
    } else {
        return DetectedTool::missing();
    };
    let distros = run_cmd_capture(&path, &["-l", "-q"], CMD_TIMEOUT)
        .await
        .map(|(o, _)| {
            o.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(ToOwned::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let extra = if !distros.is_empty() {
        Some(format!("发行版: {}", distros.join(", ")))
    } else {
        None
    };
    let ps = path.to_string_lossy().into_owned();
    DetectedTool {
        found: true,
        path: Some(ps.clone()),
        anchor_path: Some(ps),
        version: None,
        in_path,
        extra_info: extra,
        ..Default::default()
    }
}

async fn probe_curl_ssh() -> DetectedTool {
    let curl_name = if cfg!(windows) { "curl.exe" } else { "curl" };
    let curl = which_first(curl_name, false);
    let ssh = which_first("ssh", false);
    let primary = curl.clone().or_else(|| ssh.clone());
    let Some(path) = primary else {
        return DetectedTool::missing();
    };
    let mut parts = Vec::new();
    if let Some(ref c) = curl {
        parts.push(format!("curl={}", c.display()));
    }
    if let Some(ref s) = ssh {
        parts.push(format!("ssh={}", s.display()));
    }
    let ps = path.to_string_lossy().into_owned();
    DetectedTool {
        found: true,
        path: Some(ps.clone()),
        anchor_path: Some(ps),
        version: None,
        in_path: true,
        extra_info: Some(parts.join(" | ")),
        ..Default::default()
    }
}

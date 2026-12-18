//! Zip extraction and creation utilities.
//!
//! Provides safe ZIP file extraction with zip-slip protection and directory
//! creation, as well as recursive directory-to-ZIP creation.

use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use zip::ZipArchive;

/// Extract a ZIP file to the specified directory.
///
/// Creates all necessary directories. Validates each entry's destination path
/// to prevent zip-slip (path traversal) attacks.
///
/// # Errors
/// Returns an error string describing what went wrong.
pub fn extract_zip(zip_path: &str, dest_dir: &str) -> Result<(), String> {
    let zip_path = Path::new(zip_path);
    let dest_dir = Path::new(dest_dir);

    let file = File::open(zip_path)
        .map_err(|e| format!("failed to open zip file {}: {}", zip_path.display(), e))?;

    let reader = BufReader::new(file);
    let mut archive =
        ZipArchive::new(reader).map_err(|e| format!("failed to read zip archive: {}", e))?;

    // Ensure destination directory exists
    fs::create_dir_all(dest_dir)
        .map_err(|e| format!("failed to create destination directory: {}", e))?;

    let dest_dir_abs = dest_dir
        .canonicalize()
        .map_err(|e| format!("failed to canonicalize dest dir: {}", e))?;

    for idx in 0..archive.len() {
        let mut entry = archive
            .by_index(idx)
            .map_err(|e| format!("failed to read zip entry {}: {}", idx, e))?;

        // zip 9：name() 解码可失败（非 UTF-8/未知编码条目名）——诚实报错拒绝
        // 整个解压（安全敏感提取器，畸形名字不允许静默转写）。
        let entry_name = entry
            .name()
            .map_err(|e| format!("failed to decode zip entry {} name: {}", idx, e))?
            .to_string();
        let entry_path = dest_dir.join(&entry_name);

        // Security check: ensure the resolved path is within the destination directory.
        // We canonicalize the parent (which must exist since we created dest_dir) and
        // then check if it's within the destination.
        if let Some(parent) = entry_path.parent()
            && let Ok(parent_canonical) = parent.canonicalize()
            && !parent_canonical.starts_with(&dest_dir_abs)
        {
            return Err(format!(
                "invalid file path: {} (zip slip detected)",
                entry_name
            ));
        }

        // 词法闸（统一定义 [`is_unsafe_rel_path`]）：不依赖文件系统状态。
        // 上方 canonicalize 型检查在父目录不存在时被静默跳过，而新装目录的
        // 常态恰是父目录缺席——`..`/盘符穿越必须由词法闸兜死。
        if is_unsafe_rel_path(&entry_name) {
            return Err(format!(
                "invalid file path: {} (zip slip detected)",
                entry_name
            ));
        }

        if entry.is_dir() {
            fs::create_dir_all(&entry_path).map_err(|e| {
                format!("failed to create directory {}: {}", entry_path.display(), e)
            })?;
        } else {
            // Create parent directory if needed
            if let Some(parent) = entry_path.parent() {
                fs::create_dir_all(parent).map_err(|e| {
                    format!(
                        "failed to create parent directory {}: {}",
                        parent.display(),
                        e
                    )
                })?;
            }

            let mut out_file = File::create(&entry_path)
                .map_err(|e| format!("failed to create file {}: {}", entry_path.display(), e))?;

            let mut buf = [0u8; 8192];
            loop {
                let n = entry
                    .read(&mut buf)
                    .map_err(|e| format!("failed to read zip entry {}: {}", entry_name, e))?;
                if n == 0 {
                    break;
                }
                out_file
                    .write_all(&buf[..n])
                    .map_err(|e| format!("failed to write file {}: {}", entry_path.display(), e))?;
            }
        }
    }

    Ok(())
}

/// 有界读入内存（横扫角度 B：zip 条目解压无界入内存的
/// 单一真相源修复）。
///
/// 不信任 zip/tar 条目头声明的 size 做预分配（撒谎 size = 上限外预分配，
/// 1 MB 压缩体可声明并撑出 GB 级内存），16 KB 分块流式读，累计超 `cap`
/// 立即报错——解压炸弹在撑爆内存**之前**被拒绝，而不是读完全量再截断。
///
/// 所有「zip/tar 条目 → `Vec<u8>` 进内存」的路径都应走这里，不要裸
/// `read_to_end`：显示层截断发生在读完之后，防不了读入过程本身。
pub fn read_entry_capped<R: std::io::Read>(reader: &mut R, cap: usize) -> Result<Vec<u8>, String> {
    const CHUNK: usize = 16 * 1024;
    let mut buf = Vec::new();
    let mut chunk = [0u8; CHUNK];
    loop {
        let n = reader
            .read(&mut chunk)
            .map_err(|e| format!("读取失败：{e}"))?;
        if n == 0 {
            return Ok(buf);
        }
        if buf.len() + n > cap {
            return Err(format!(
                "数据超过上限（>{cap} 字节）：疑似解压炸弹或损坏条目，已拒绝"
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

/// 词法级相对路径安全闸（zip-slip / 归档穿越判定的统一定义）。
///
/// canonicalize 型检查（父目录规范化后 `starts_with` 目标目录）在**父目录
/// 尚不存在**时会被静默跳过——而新装目录的常态恰是父目录缺席，穿越路径
/// 只要经过一个不存在的中间目录即可绕过（`newdir/../../../evil`）。词法
/// 闸不依赖文件系统状态：拒绝绝对路径（含 Windows 盘符前缀——`C:/x` 在
/// Unix 解析为普通组件，按字节显式识别）与一切非 Normal 组件（`..`、根
/// 分隔符、`.` 自引用）。合法名字如 `a..b.txt` 不误伤（按组件而非子串）。
///
/// 判定前先做反斜杠归一：`\` 在 Unix 是合法文件名字符，Path 组件解析不切
/// 分，`foo\..\..\bar.txt` 会整体落成单个 Normal 组件而漏放（Linux CI 实
/// 证）。归一只会更严不更松，Windows/POSIX 形态同判。
pub fn is_unsafe_rel_path(rel: &str) -> bool {
    let normalized = rel.replace('\\', "/");
    let p = Path::new(&normalized);
    if p.is_absolute() {
        return true;
    }
    let b = normalized.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return true; // Windows 盘符前缀（"C:/x"、"C:\x"），跨平台一致拒绝
    }
    p.components().any(|c| match c {
        std::path::Component::Normal(os) => {
            let s = os.to_string_lossy();
            // BUG-20261124-001：Windows 文件名怪癖也是 Normal 组件，
            // 上面的组件检查放行——必须显式拒。rustc 实证（Win11
            // 26300，`std::fs` 直通 CreateFileW）：
            // - 条目名含冒号 → 写进 NTFS 备用数据流（`a.txt:ads`
            //   写「成功」且回读 PAYLOAD，主流 `a.txt` 长度 0，正常
            //   枚举不可见）；
            // - 保留设备名 `NUL` → 写「成功」但不产生真实文件
            //   （静默缺件）；`CON`/`COM1` 在 Win11 落成真实文件
            //   （老设备劫持不可达，保留名拒绝对齐
            //   `sanitize_path_segment` 同仓先例，Linux 合法名在
            //   跨平台归档里本就必坏——拒绝是诚实形态）；
            // - BUG-20261218-017：Win32 先剥组件尾随点/空格再解析——
            //   `NUL `/`NUL .` 实为 NUL 设备；`SKILL.md.` 与 `SKILL.md`
            //   同名（别名互覆）。尾随族与保留名主干（含尾随空格形态）
            //   经 [`is_windows_unsafe_component`] 一并拒。
            s.contains(':') || is_windows_unsafe_component(&s)
        }
        _ => true,
    })
}

/// Windows 保留设备名主干判定（首 `.` 前的 stem，大小写不敏感）。
/// 单一真相源：[`is_unsafe_rel_path`] / [`sanitize_windows_entry_name`] 共用；
/// pub 供自建解压闸位点直接复用（BUG-20261208-058：tiangong 恢复 /
/// config 导入 / selfupdate 包条目 / 皮肤 id 四处自建闸同缺保留名拒绝）。
pub fn is_windows_reserved_stem(comp: &str) -> bool {
    // BUG-20261218-017：Win32 先剥尾随点/空格再比对设备名——`NUL `/`NUL .`
    // 即 NUL 设备，主干尾随空格同命中（首 `.` 前只可能带尾随空格）。
    let stem = comp
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// 组件是否以 `.`/空格结尾——Win32 路径归一化怪癖族（尾随点/空格在解析
/// 时被剥除：`SKILL.md.`/`SKILL.md ` 与 `SKILL.md` 同名，后写者胜）。
pub fn has_windows_trailing_dot_or_space(seg: &str) -> bool {
    seg.ends_with(['.', ' '])
}

/// 单组件 Windows 名字怪癖判定（自建解压闸位点统一复用）：
/// 尾随 `.`/空格，或保留设备名主干（含主干带尾随空格的设备名形态）。
/// 不含冒号判定（ADS 语法）——冒号按位点自判。
pub fn is_windows_unsafe_component(seg: &str) -> bool {
    has_windows_trailing_dot_or_space(seg) || is_windows_reserved_stem(seg)
}

/// 组件是否含 Windows 文件名非法字符（`< > " | ? *` 与 U+0000-U+001F）——
/// 这类名字上 `std::fs::write` 必败（os error 123），落不了盘。
pub fn has_windows_invalid_filename_char(seg: &str) -> bool {
    seg.chars()
        .any(|c| matches!(c, '<' | '>' | '"' | '|' | '?' | '*') || (c as u32) < 0x20)
}

/// 组件是否是 8.3 短名形态——`BASE~D[.EXT]`：BASE 非空、不含 `.`，加 `~`
/// 与 1-4 位数字合计 ≤8 字符；EXT 为空或 ≤3 个 ASCII 字符。开启 8.3 名生成
/// 的卷上它是既有长名文件的**别名**（按短名写入落到长名文件，Win11 26300
/// 实测）；形态判定不查卷设置（宁拒勿别名）。
pub fn is_windows_short_name_form(seg: &str) -> bool {
    let (base, ext) = match seg.rsplit_once('.') {
        Some((b, e)) if !b.is_empty() => (b, e),
        _ => (seg, ""),
    };
    if ext.len() > 3 || !ext.is_ascii() {
        return false;
    }
    matches!(
        base.rsplit_once('~'),
        Some((head, tail))
            if !head.is_empty()
                && !head.contains('.')
                && (1..=4).contains(&tail.len())
                && tail.bytes().all(|b| b.is_ascii_digit())
                && head.chars().count() + 1 + tail.len() <= 8
    )
}

/// 相对路径（`/` 分隔）在**宿主**文件系统上能否按名诚实落盘——来端
/// （VM / 对端）条目名落宿主前的统一判定（BUG-20261218-018）。拒：空串、
/// 含反斜杠（`Path` 语义下是分隔符，落盘名被改写）；Windows 宿主另拒：
/// 冒号（ADS）、尾随点/空格与保留设备名形态、非法字符、8.3 短名形态。
/// 刻意不并 [`is_unsafe_rel_path`]——绝对/`.`/`..` 等结构形态仍归调用方的
/// fail-closed 闸（全平台一致），本函数只管名字层面的可表示性。
pub fn is_host_unrepresentable_rel(rel: &str) -> bool {
    fn bad(seg: &str) -> bool {
        if seg == "." || seg == ".." {
            return false;
        }
        cfg!(windows)
            && (seg.contains(':')
                || is_windows_unsafe_component(seg)
                || has_windows_invalid_filename_char(seg)
                || is_windows_short_name_form(seg))
    }
    rel.is_empty() || rel.contains('\\') || rel.split('/').any(bad)
}

/// [`is_unsafe_rel_path`] 所拒形态的**净化版**（`:` → `_`，保留设备名
/// 前缀 `_`），供「内容必须照收不能拒绝」的位点（scanner 扫描提取）
/// 使用：拒绝/跳过会给恶意归档留「坏名字条目逃过扫描」的口子，净化
/// 落盘名则内容照扫、不进 ADS、不静默缺件。
///
/// SAN-05 豁免（行内锚 `SAN-05-EXEMPT`，登记于
/// `scripts/check-sanitize-discipline.sh` 头部）：本函数是净化器本体，
/// 黑名单制映射系**有意分歧**——只 `:`→`_`、保留非 ASCII/空格；真相源
/// `sanitize_path_segment` 白名单制会把非 ASCII 条目名整体映射成 `_`，
/// 破坏「内容照收照扫」契约（与 D-5 episodic blacklist 形态同类）。
pub fn sanitize_windows_entry_name(rel: &Path) -> PathBuf {
    rel.components()
        .map(|c| match c {
            std::path::Component::Normal(os) => {
                let s = os.to_string_lossy().replace(':', "_"); // SAN-05-EXEMPT
                // BUG-20261218-017：保留名先按原名判（`NUL .` 主干 `NUL `），
                // 尾随 `.`/空格再逐字符换 `_`——去尾名别名互覆、内容仍照收。
                let reserved = is_windows_reserved_stem(&s);
                let s = if has_windows_trailing_dot_or_space(&s) {
                    let keep = s.trim_end_matches(['.', ' ']).len();
                    format!("{}{}", &s[..keep], "_".repeat(s.len() - keep))
                } else {
                    s
                };
                if reserved {
                    PathBuf::from(format!("_{s}"))
                } else {
                    PathBuf::from(s)
                }
            }
            other => PathBuf::from(other.as_os_str()),
        })
        .collect()
}

/// Create a ZIP file from all files in a source directory.
///
/// Walks the source directory recursively and adds every file to the ZIP
/// archive, preserving the relative directory structure.
///
/// # Errors
/// Returns an error string describing what went wrong.
pub fn create_zip(source_dir: &str, zip_path: &str) -> Result<(), String> {
    let source_dir = Path::new(source_dir);
    let zip_path = Path::new(zip_path);

    if !source_dir.is_dir() {
        return Err(format!(
            "source directory does not exist: {}",
            source_dir.display()
        ));
    }

    // Ensure parent directory of the zip file exists
    if let Some(parent) = zip_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create parent directory: {}", e))?;
    }

    let file = File::create(zip_path)
        .map_err(|e| format!("failed to create zip file {}: {}", zip_path.display(), e))?;

    let writer = BufWriter::new(file);
    let mut zip_writer = zip::ZipWriter::new(writer);

    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    recursively_add_directory(&mut zip_writer, source_dir, source_dir, &options)?;

    // finish returns the inner BufWriter — dropping it as a temporary would
    // silently swallow the final flush error (≤8KiB tail), reporting success
    // while the zip may be truncated. Flush explicitly so errors surface.
    let inner = zip_writer
        .finish()
        .map_err(|e| format!("failed to finalize zip archive: {}", e))?;
    inner
        .into_inner()
        .map_err(|e| format!("failed to flush zip archive: {}", e.into_error()))?;

    Ok(())
}

/// Recursively add all files in `current_dir` to the zip writer, using
/// `base_dir` to compute the relative path stored inside the archive.
fn recursively_add_directory<W: Write + std::io::Seek>(
    zip_writer: &mut zip::ZipWriter<W>,
    base_dir: &Path,
    current_dir: &Path,
    options: &zip::write::SimpleFileOptions,
) -> Result<(), String> {
    let entries = fs::read_dir(current_dir)
        .map_err(|e| format!("failed to read directory {}: {}", current_dir.display(), e))?;

    for entry in entries {
        let entry = entry.map_err(|e| format!("failed to read dir entry: {}", e))?;
        let path = entry.path();

        // 链接条目（symlink/junction）不跟进（BUG-20261110-059 同族）：
        // Path::is_dir() 跟随链接，源目录内链接环下无限递归。
        if entry.file_type().map(|t| t.is_symlink()).unwrap_or(true) {
            continue;
        }

        let relative = path
            .strip_prefix(base_dir)
            .map_err(|e| format!("failed to compute relative path: {}", e))?;

        // Use forward slashes for ZIP compatibility
        let relative_str = relative.to_string_lossy().replace('\\', "/");

        if path.is_dir() {
            // Add directory entry
            zip_writer
                .add_directory(format!("{}/", relative_str), *options)
                .map_err(|e| format!("failed to add directory {} to zip: {}", relative_str, e))?;

            // Recurse
            recursively_add_directory(zip_writer, base_dir, &path, options)?;
        } else {
            // Add file entry
            zip_writer
                .start_file(&relative_str, *options)
                .map_err(|e| format!("failed to start file {} in zip: {}", relative_str, e))?;

            let mut file = File::open(&path)
                .map_err(|e| format!("failed to open file {}: {}", path.display(), e))?;

            let mut buf = [0u8; 8192];
            loop {
                let n = file
                    .read(&mut buf)
                    .map_err(|e| format!("failed to read file {}: {}", path.display(), e))?;
                if n == 0 {
                    break;
                }
                zip_writer
                    .write_all(&buf[..n])
                    .map_err(|e| format!("failed to write file data to zip: {}", e))?;
            }
        }
    }

    Ok(())
}

/// Check whether `path` is within `base_dir` (zip-slip prevention).
///
/// If both paths exist, they are canonicalized for reliable comparison.
/// If either path does not exist, a string-based prefix check is used instead.
pub fn is_path_within_dir(path: &Path, base_dir: &Path) -> bool {
    // Try canonicalize first (most reliable)
    let abs_path = path.canonicalize().ok();
    let abs_base = base_dir.canonicalize().ok();

    match (abs_path, abs_base) {
        (Some(ap), Some(ab)) => {
            // Both exist: use proper prefix check
            ap.starts_with(&ab)
        }
        _ => {
            // At least one doesn't exist yet; use string-based comparison.
            // Normalize both to absolute paths for comparison.
            let path_abs = if path.is_absolute() {
                path.to_path_buf()
            } else {
                std::env::current_dir().unwrap_or_default().join(path)
            };
            let base_abs = if base_dir.is_absolute() {
                base_dir.to_path_buf()
            } else {
                std::env::current_dir().unwrap_or_default().join(base_dir)
            };

            let path_str = normalize_path_str(&path_abs);
            let base_str = normalize_path_str(&base_abs);

            // normalize_path_str 已给 base 补尾分隔符——前缀
            // 匹配天然排除 `/tmp/base-other` 部分名碰撞，嵌套路径（rest =
            // "sub/f.txt/" 形态）也必须判内。旧 rest 判定（空或以分隔符开头）
            // 在尾分隔符归一后对一切嵌套形态恒 false，回退分支退化为「仅精确
            // 相等返回 true」。`..` 词法逃逸（`base/../evil` 的前缀仍命中）
            // 必须显式拒绝：canonicalize 失败场景无从实解，按 fail-closed
            // 处理——与同文件 [`is_unsafe_rel_path`] 的词法闸同一哲学。
            path_str.starts_with(&base_str)
                && !path_abs
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
        }
    }
}

/// Normalize a path to a string with consistent separators.
fn normalize_path_str(path: &Path) -> String {
    let mut s = path.to_string_lossy().to_string();
    // Ensure trailing separator for directory comparison
    s = s.replace('\\', "/");
    if !s.ends_with('/') {
        s.push('/');
    }
    s
}

#[cfg(test)]
mod tests;

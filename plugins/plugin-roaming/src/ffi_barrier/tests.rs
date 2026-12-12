//! [`super`] 单测：核心与宿主真相源字节对齐、留痕通道韧性、导出清单完备性
//! （crate 内每个导出的函数体必须只是一条屏障语句——新增导出漏包即红）。

use super::*;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

fn normalize(s: &str) -> String {
    s.replace("\r\n", "\n")
}

/// 摘取顶层 `fn <name>(…) { … }` 全文（`fn` 起到配对花括号块尾，行尾归一
/// LF）。两核心函数体内无含花括号的字面量，朴素配对即准。
fn fn_text(src: &str, name: &str) -> String {
    let src = &normalize(src);
    let start = ["\nfn ", "\npub fn "]
        .iter()
        .find_map(|m| src.find(&format!("{m}{name}")))
        .unwrap_or_else(|| panic!("缺函数 {name}"))
        + 1;
    let name_pos = src[start..].find(name).expect("名字必在");
    let after = &src[start + name_pos + name.len()..];
    assert!(
        after.starts_with('(') || after.starts_with('<'),
        "{name} 之后应为参数列表"
    );
    let mut depth = 0usize;
    for (i, b) in src[start..].bytes().enumerate() {
        match b {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return src[start..start + i + 1].to_string();
                }
            }
            _ => {}
        }
    }
    panic!("{name} 函数块未闭合");
}

/// 核心两函数（payload 摘要 + 屏障本体）与宿主真相源逐字节相等——副本
/// 各自演化（如把按值收 Box 改回引用形参）在此红出来。
#[test]
fn core_matches_host_truth_source() {
    let mine = include_str!("../ffi_barrier.rs");
    let host = include_str!("../../../../crates/nemesis-plugin/src/ffi_barrier.rs");
    for name in ["panic_detail", "barrier"] {
        assert_eq!(
            fn_text(mine, name),
            fn_text(host, name),
            "{name} 与宿主 nemesis_plugin::ffi_barrier 漂移——修改必须双侧同步"
        );
    }
}

/// 屏障本体冒烟：正常值放行、panic → None（留痕走插件主日志面）。
#[test]
fn barrier_passes_ok_value_and_maps_panic_to_none() {
    assert_eq!(barrier("probe", || 7i32), Some(7));
    assert_eq!(barrier("probe", || -> i32 { panic!("boom") }), None);
}

/// 留痕行带位点与 panic 原文（吞的是 unwind 不是可观测性）。
#[test]
fn report_routes_site_and_detail_to_sink() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink_seen = Arc::clone(&seen);
    let payload = catch_unwind(|| panic!("boom {}", 7)).unwrap_err();
    report_via("site-a", payload, move |line| {
        sink_seen.lock().unwrap().push(line.to_string());
    });
    let lines = seen.lock().unwrap().clone();
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].contains("[site-a]") && lines[0].contains("boom 7"),
        "{}",
        lines[0]
    );
}

/// 留痕通道自身 panic（宿主日志回调内部坏状态）不得把兜底路径变成二次
/// panic——那会重新穿 FFI 边界，屏障等于没装。
#[test]
fn report_survives_panicking_sink_without_leaking_unwind() {
    let payload = catch_unwind(|| panic!("sink boom")).unwrap_err();
    let got = catch_unwind(AssertUnwindSafe(|| {
        report_via("site-b", payload, |_| panic!("sink exploded"));
    }));
    assert!(got.is_ok(), "留痕侧 panic 不得外泄 unwind");
}

// ---- 导出清单完备性 ---------------------------------------------------------

/// 签名行起始的导出名（`[pub ]extern "C"|"system" [unsafe ]fn name(`）。
/// 续行里的函数指针类型片段（`extern "C" fn(` 无名字）不算导出。
fn export_name(line: &str) -> Option<&str> {
    const PREFIXES: [&str; 6] = [
        "extern \"C\" fn ",
        "extern \"C\" unsafe fn ",
        "unsafe extern \"C\" fn ",
        "extern \"system\" fn ",
        "extern \"system\" unsafe fn ",
        "unsafe extern \"system\" fn ",
    ];
    let t = line.trim_start();
    let t = t.strip_prefix("pub ").unwrap_or(t);
    let rest = PREFIXES.iter().find_map(|p| t.strip_prefix(p))?;
    let name = rest.split('(').next()?.trim();
    (!name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .then_some(name)
}

/// 签名内首个括号深度归零处的 `{`（函数体开头）。
fn body_open(sig: &str) -> Option<usize> {
    let mut depth = 0i32;
    sig.char_indices()
        .find(|(_, c)| match c {
            '(' => {
                depth += 1;
                false
            }
            ')' => {
                depth -= 1;
                false
            }
            '{' => depth == 0,
            _ => false,
        })
        .map(|(i, _)| i)
}

/// 源文件内全部导出 → (名, 去注释后的函数体代码)。签名与函数体均可跨行；
/// 花括号按朴素配对截取（导出壳体内无含花括号的字面量）。
fn exports(src: &str) -> Vec<(String, String)> {
    let src = &normalize(src);
    let lines: Vec<&str> = src.lines().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let Some(name) = export_name(lines[i]) else {
            i += 1;
            continue;
        };
        let mut sig = String::new();
        while i < lines.len() {
            sig.push_str(lines[i]);
            sig.push(' ');
            i += 1;
            if body_open(&sig).is_some() {
                break;
            }
        }
        let open = body_open(&sig).unwrap_or_else(|| panic!("{name} 签名未闭合"));
        let mut block = String::new();
        let mut depth = 0i32;
        let mut chunk = &sig[open..];
        loop {
            for b in chunk.bytes() {
                match b {
                    b'{' => depth += 1,
                    b'}' => depth -= 1,
                    _ => {}
                }
            }
            block.push_str(chunk);
            block.push('\n');
            if depth == 0 {
                break;
            }
            chunk = lines
                .get(i)
                .unwrap_or_else(|| panic!("{name} 函数体块未闭合"));
            i += 1;
        }
        let block = block.trim_end();
        out.push((name.to_string(), code_of(&block[1..block.len() - 1])));
    }
    out
}

/// 去掉行注释（跳过字符串字面量内的 `//`）。
fn strip_line_comment(line: &str) -> &str {
    let (mut in_str, mut escaped) = (false, false);
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if escaped {
            escaped = false;
        } else if in_str && bytes[i] == b'\\' {
            escaped = true;
        } else if bytes[i] == b'"' {
            in_str = !in_str;
        } else if !in_str && bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            return &line[..i];
        }
        i += 1;
    }
    line
}

/// 函数体去注释/空行后的代码。
fn code_of(body: &str) -> String {
    body.lines()
        .map(strip_line_comment)
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// 在首个括号深度归零的 `;` 处切出首条语句与其后剩余。
fn split_stmt(code: &str) -> (&str, &str) {
    let mut depth = 0i32;
    for (i, c) in code.char_indices() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ';' if depth == 0 => return (&code[..i], &code[i + 1..]),
            _ => {}
        }
    }
    (code, "")
}

/// `src/` 下参与库编译的源文件 → (相对路径, 源文本)。递归；测试文件/测试目录不参与。
fn crate_sources() -> Vec<(String, String)> {
    fn is_test_path(p: &Path) -> bool {
        let in_test_dir = p.components().any(|c| {
            matches!(
                c.as_os_str().to_string_lossy().as_ref(),
                "tests" | "benches" | "examples"
            )
        });
        let stem = p
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        in_test_dir || stem == "tests" || stem.ends_with("_tests")
    }
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
            .expect("src 目录必须可读")
            .map(|e| e.expect("目录项必须可读").path())
            .collect();
        // read_dir 顺序是平台实现细节（NTFS 字典序 vs ext4 哈希序）——显式排序。
        entries.sort();
        for p in entries {
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|e| e == "rs") {
                out.push(p);
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    walk(&root, &mut files);
    files
        .into_iter()
        .filter(|p| !is_test_path(p))
        .map(|p| {
            let rel = p
                .strip_prefix(&root)
                .expect("必在 src 下")
                .to_string_lossy()
                .replace('\\', "/");
            let text = std::fs::read_to_string(&p).expect("源文件必须可读");
            (rel, text)
        })
        .collect()
}

/// crate 内全部导出 = 精确清单（阳性对照）；非豁免导出的函数体必须只有一条
/// `barrier("<自身名>"…)` 语句且不带可 panic 的收尾（屏障返回 None 后再
/// unwrap = panic 回到边界外）；豁免项必须是纯字面量/常量名函数体。
fn assert_exports_behind_barrier(expected: &[(&str, &str)], exempt: &[(&str, &str)]) {
    let mut found: Vec<(String, String, String)> = Vec::new();
    for (file, text) in crate_sources() {
        for (name, code) in exports(&text) {
            found.push((file.clone(), name, code));
        }
    }
    let key = |f: &str, n: &str| format!("{f}::{n}");
    let mut want: Vec<String> = expected
        .iter()
        .chain(exempt)
        .map(|(f, n)| key(f, n))
        .collect();
    want.sort();
    let mut got: Vec<String> = found.iter().map(|(f, n, _)| key(f, n)).collect();
    got.sort();
    assert_eq!(
        got, want,
        "导出清单漂移：新增导出必须包屏障并登记，删除导出同步销项"
    );
    for (file, name, code) in found {
        if exempt.contains(&(file.as_str(), name.as_str())) {
            assert!(
                !code.is_empty() && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
                "豁免导出 {file}::{name} 必须是纯字面量/常量名函数体，实得：{code}"
            );
            continue;
        }
        let (stmt, rest) = split_stmt(&code);
        // fmt 可能把长名调用展开成多行——去全部空白后比对首调用形态与
        // 危险收尾（`barrier("<自身名>"` 前缀与 hazard 子串均无空白，扁平化无损）。
        let flat: String = stmt.split_whitespace().collect();
        assert!(
            flat.starts_with(&format!("barrier(\"{name}\"")),
            "导出 {file}::{name} 函数体首语句必须是屏障调用，实得：{code}"
        );
        const HAZARDS: [&str; 5] = [
            ".unwrap()",
            ".expect(",
            "panic!",
            "unreachable!",
            "unimplemented!",
        ];
        assert!(
            !HAZARDS.iter().any(|h| flat.contains(h)),
            "导出 {file}::{name} 的屏障语句不得带可 panic 的收尾，实得：{code}"
        );
        assert!(
            rest.trim().is_empty(),
            "导出 {file}::{name} 函数体必须只有一条屏障语句，实得：{code}"
        );
    }
}

#[test]
fn every_export_is_behind_panic_barrier() {
    // 精确清单 = 扫描器的阳性对照（扫描器空转时此处先红，不会假绿）。
    assert_exports_behind_barrier(
        &[
            ("lib.rs", "roaming_close_conn"),
            ("lib.rs", "roaming_dial"),
            ("lib.rs", "roaming_endpoint_start"),
            ("lib.rs", "roaming_endpoint_stop"),
            ("lib.rs", "roaming_get_iroh_id"),
            ("lib.rs", "roaming_identity_keygen"),
            ("lib.rs", "roaming_identity_load"),
            ("lib.rs", "roaming_identity_set"),
            ("lib.rs", "roaming_init"),
            ("lib.rs", "roaming_registry_start"),
            ("lib.rs", "roaming_registry_stop"),
            ("lib.rs", "roaming_shutdown"),
            ("lib.rs", "roaming_start"),
            ("lib.rs", "roaming_status"),
            ("lib.rs", "roaming_stop"),
            ("lib.rs", "roaming_trust_list"),
            ("lib.rs", "roaming_trust_revoke"),
            ("lib.rs", "roaming_trust_trust"),
            ("lib.rs", "roaming_trust_unrevoke"),
        ],
        &[("lib.rs", "roaming_abi_version")],
    );
}

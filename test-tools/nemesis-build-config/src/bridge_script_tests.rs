//! Bridge-script content locks（BUG-20261213-021）。
//!
//! `scripts/customize.bat` 把配置器的两个导出值（features / profile）喂给
//! cargo 调用。cmd 的 `for /f` **丢弃内层命令退码**——捕获臂导出失败曾
//! 产出空 FEATS，`cargo … --features ""` 静默构建出错形二进制（bash 孪生
//! 版由 `set -e` 天然致命；bat 版 frontend-env 臂已有 BUG-20261130-101
//! 的防御，本臂缺位）。bat 脚本没有 CI 失败注入通道，以下内容钉锁住
//! 「每个导出捕获都走验退码路径」这一不变量。

fn repo_root() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

fn customize_bat() -> String {
    let p = repo_root().join("scripts").join("customize.bat");
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

/// 任何导出都不得经 `for /f` 捕获（退码在那里被丢弃）。注释行豁免
/// （REM 文本可提及 `for /f` 以说明本约束）。
#[test]
fn customize_bat_never_captures_exports_via_for_f() {
    let bat = customize_bat();
    for (i, line) in bat.lines().enumerate() {
        let t = line.trim_start();
        let l = t.to_ascii_lowercase();
        if l.starts_with("rem ") {
            continue;
        }
        assert!(
            !(l.contains("for /f") && l.contains("export")),
            "customize.bat:{} 经 for /f 捕获导出（退码被丢弃）: {line}",
            i + 1
        );
    }
}

/// cargo 调用臂的两个导出都走验退码捕获子程序，且紧跟致命检查。
#[test]
fn customize_bat_cargo_exports_are_exit_code_checked() {
    let bat = customize_bat();
    let lines: Vec<&str> = bat.lines().map(str::trim).collect();
    for (target, mode) in [("FEATS", "--features"), ("PROFILE", "--profile")] {
        let call = format!("call :capture_export {target} {mode}");
        let idx = lines
            .iter()
            .position(|l| l.eq_ignore_ascii_case(&call))
            .unwrap_or_else(|| panic!("customize.bat 缺 `{call}`"));
        let next = lines
            .get(idx + 1)
            .map(|l| l.to_ascii_lowercase())
            .unwrap_or_default();
        assert!(
            next.starts_with("if errorlevel 1"),
            "customize.bat `{call}` 之后必须紧跟致命检查，实得: {next}"
        );
    }
    // 捕获子程序本体：导出重定向到临时文件后**立即**验退码。
    let def = lines
        .iter()
        .position(|l| l.eq_ignore_ascii_case(":capture_export"))
        .expect("customize.bat 缺 :capture_export 子程序");
    let body = lines[def..(def + 4).min(lines.len())].join("\n");
    let export_line = body
        .lines()
        .find(|l| l.contains("export %2"))
        .unwrap_or_else(|| panic!("子程序缺导出行:\n{body}"));
    let check_line = body
        .lines()
        .find(|l| l.starts_with("if errorlevel 1"))
        .unwrap_or_else(|| panic!("子程序缺退码检查:\n{body}"));
    let (e, c) = (
        body.find(export_line).unwrap(),
        body.find(check_line).unwrap(),
    );
    assert!(
        e < c && check_line.contains("exit /b 1"),
        "子程序必须在导出后立即验退码并致命退出:\n{body}"
    );
}

/// bash 孪生版同臂：`set -e` + 命令替换（导出失败即中止）——钉住两种
/// 桥接脚本的同契约，防哪一侧回归成「吞导出失败」。
#[test]
fn customize_sh_captures_exports_under_set_e() {
    let p = repo_root().join("scripts").join("customize.sh");
    let sh = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
    assert!(
        sh.lines().any(|l| l.trim() == "set -euo pipefail"),
        "customize.sh 必须保持 set -euo pipefail（导出失败致命的落实位）"
    );
    for mode in ["--features", "--profile"] {
        // 命令替换捕获形态：`VAR=$("$CFG" … export <mode>)`。
        assert!(
            sh.contains(&format!("export {mode})")),
            "customize.sh 缺 `export {mode}` 的命令替换捕获"
        );
    }
}

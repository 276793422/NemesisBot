//! Windows 树杀护栏守卫（BUG-20261223-026）——跨 crate 文本级机器闸。
//!
//! 背景：`taskkill /T /F /PID` 的实现是「先枚举整棵进程树、枚举完才收尾
//! 下杀」，枚举时长 T 随树规模与 CPU 负载增长（实测本机 12 逻辑核：空载
//! ~0.3s，+600 进程 ~0.7s，12 烧 CPU + 24 ping 对 ~1.3-1.8s，48 烧 CPU +
//! 600 ping 对 ~5.6-10.2s）。若调用方用短护栏（如 2s）包住树杀指令，护栏
//! 中止 = 枚举未完成时整棵树的杀被丢弃——只剩调用方紧随的直杀兜底（只
//! 覆盖直接子进程），孙进程及更深后代存活（实跑证据：2s 护栏 + 负载下
//! 6 次里 2 次 taskkill 报 `ERROR: The process "N" not found.`（rc=128）
//! 且子进程存活；10s 对照 0/6）。全仓树杀护栏因此统一 20s（≥2× 最坏实
//! 测），本闸防回归：
//!
//! 不变量（生产源码 = `crates/**` + `nemesisbot/src/**` + `installer/**` +
//! `plugins/**`；纯文本扫描，全平台同判——位点在源码里 cfg 分叉，文本在
//! 任何平台都完整在场）：
//! 1. 每个「taskkill 树杀位点」——窗口同时含 `taskkill` 与树杀旗标 `/T`
//!    的 `Command::new(` / `run_hidden("taskkill…` / 命令串形态行；窗口 =
//!    函数体近似（回溯最近顶层 fn/const/static 行，前进到首个列 0 `}`，
//!    各封顶 120 行），覆盖 wrapper 形态（`Command::new("powershell")` 内
//!    嵌 `taskkill /T`）——所在文件必须登记在 [`GUARDED`]（文件声明或使
//!    用 `TREE_KILL_GUARD`）或 [`UNBOUNDED`]（无界等待 = 指令自然跑完，
//!    不存在「护栏中止丢树杀」面），位点数与登记一致；
//! 2. [`GUARDED`] 文件里「自包含形态」位点（窗口内已有等待构造
//!    `try_wait`/`timeout(`/`.status()`/`.wait()`/`.output()`）的窗口必须
//!    引用 `TREE_KILL_GUARD` 且不含秒级数字字面量（`from_secs(N)`/
//!    `secs(N)`/`seconds(N)` 全收、`from_millis(N)` 只收 N≥1000）——拆分
//!    形态（指令构造与等待分属两函数，如 anchor/package 的
//!    `tree_kill_command` + `kill_tree_bounded`）窗口内无等待构造，豁免
//!    窗口级检查，由规则 1 的文件级声明 + 规则 3 的下限约束；
//! 3. 生产源码任何 `const TREE_KILL_GUARD` 声明必须解析出
//!    `Duration::from_secs(N)` 且 `N ≥ 20`（跨行声明看起 3 行）。
//!
//! 不在闸内（诚实边界）：单 PID 直杀（无 `/T` 枚举段，如 middleware
//! `kill()`/`terminate()`、vm_runtime `kill_pid`、browser `kill_process`）；
//! test-tools/ 测试基建；非 taskkill 树杀原语（pkill -9 组杀、Stop-Process、
//! Job Object 等——确定性树杀原语是挂账后续项）；raw string 内 `//` 与
//! char 字面量 `'"'` 不识别、`taskkill` 匹配限定小写、fmt 折行把
//! `Command::new(` 与程序名拆两行则不识别（现网位点全部单行，dump 工具
//! 可随时复核）。

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::commands::console_spawn_drift_tests::code_part;

/// 护栏秒数下限：最坏实测 ~10.2s × ≥2 余量 → 20s。降此值须先复测负载谱。
const GUARD_FLOOR_SECS: u64 = 20;

/// 窗口回溯/前进封顶（行）。
const BACK_CAP: usize = 120;
const FWD_CAP: usize = 120;

/// 护栏位点清单：文件 → 期望树杀位点数。同窗口多臂（taskkill + kill
/// + wrapper 各占一行位点）按实扫计数登记。新位点：先给护栏再登记。
const GUARDED: &[(&str, usize)] = &[
    ("crates/nemesis-agent/src/background_registry.rs", 2),
    ("crates/nemesis-board/src/anchor.rs", 2),
    ("crates/nemesis-channels/src/external.rs", 2),
    ("crates/nemesis-guest/src/tools.rs", 2),
    ("crates/nemesis-security/src/middleware.rs", 2),
    ("crates/nemesis-tools/src/shell.rs", 2),
    (
        "nemesisbot/src/board/orchestration/requirement_dev/package.rs",
        2,
    ),
];

/// 无界豁免清单：文件 →（期望位点数，理由）。等待无界 = 树杀指令自然跑
/// 完，不存在「护栏中止丢树杀」面；指令自身挂死属另一问题域（监督面）。
const UNBOUNDED: &[(&str, usize, &str)] = &[
    (
        "crates/nemesis-browser/src/session.rs",
        2,
        "kill_profile_tree 收尸兜底：PowerShell CIM 全表枚举 + taskkill /F /T /PID，.output() 无界（spawn_blocking 下沉阻塞池）",
    ),
    (
        "crates/nemesis-lsp/src/manager.rs",
        1,
        "LSP 服务器进程树清理：.status().await 无界等待",
    ),
    (
        "nemesisbot/src/commands/channel.rs",
        2,
        "kill_probe_tree 通道探针收尸：.output() 无界（BUG-20261229-010 探针 spawn 并入 build_channel_probe，位点 4→2）",
    ),
    (
        "nemesisbot/src/commands/sandbox.rs",
        3,
        "sandbox status：tk.status() 无界 + Start.exe 启动臂（同窗口）",
    ),
    (
        "installer/windows/src/ops.rs",
        1,
        "安装器停机 kill_bot_pids：run_hidden（.output()）无界",
    ),
];

#[derive(Debug)]
struct TreeSite {
    file: String,
    line: usize,
    /// 窗口内已有等待构造（自包含形态）。
    has_wait: bool,
    /// 窗口引用 TREE_KILL_GUARD。
    uses_guard: bool,
    /// 窗口内秒级数字字面量（见模块文档规则 2）。
    literal_secs: Vec<u64>,
    /// 展示用：位点行空白归一截断。
    snippet: String,
}

#[derive(Debug)]
struct GuardDecl {
    file: String,
    line: usize,
    /// `from_secs(N)` 解析结果；None = 起三行内解析不到。
    secs: Option<u64>,
}

/// 顶层项起点（窗口回溯的界）：首个字符非空白且非 `})]/`，trim 后以
/// fn/const/static 开头，或前 80 字符含 ` fn `（pub/pub(crate)/async
/// 前缀形态）。文档注释以 `/` 开头已被首字符过滤。
fn is_item_start(line: &str) -> bool {
    let Some(c) = line.chars().next() else {
        return false;
    };
    if c.is_whitespace() || matches!(c, '}' | ')' | ']' | '/') {
        return false;
    }
    let t = line.trim_start();
    let probe: String = t.chars().take(80).collect();
    t.starts_with("fn ")
        || t.starts_with("const ")
        || t.starts_with("static ")
        || probe.contains(" fn ")
}

/// 文本是否含树杀旗标：连续 `/` 后跟 `T`/`t`，且其后不是标识符字符
/// （`C:/Temp` 的 `T` 后跟字母 → 否）。
fn has_tree_flag(text: &str) -> bool {
    let b = text.as_bytes();
    let n = b.len();
    let mut i = 0;
    while i < n {
        if b[i] == b'/' {
            let mut j = i;
            while j < n && b[j] == b'/' {
                j += 1;
            }
            if j < n && (b[j] == b'T' || b[j] == b't') {
                let k = j + 1;
                let ident_follow = k < n && (b[k].is_ascii_alphanumeric() || b[k] == b'_');
                if !ident_follow {
                    return true;
                }
            }
            i = j;
        } else {
            i += 1;
        }
    }
    false
}

/// 位点行判定（代码部分，空白剥除后匹配）：
/// - 任何 `Command::new(` 行都是候选（wrapper 形态的 taskkill 不在本行，
///   树杀判定在窗口层做）；
/// - 或 taskkill 直呼形态：`run_hidden("taskkill…` / 字面量以 `taskkill`
///   开头紧跟旗标（`format!("taskkill /F /PID {}")` 命令串）。
fn is_site_line(code: &str) -> bool {
    let sq: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    if sq.contains("Command::new(") {
        return true;
    }
    let low = sq.to_lowercase();
    low.contains("taskkill")
        && (low.contains("run_hidden(\"taskkill")
            || low.contains("\"taskkill/")
            || low.contains("\"taskkill.exe"))
}

/// 窗口 = [回溯到最近顶层项起点, 前进到首个列 0 `}`)，各封顶 120 行。
fn fn_window(lines: &[Cow<'_, str>], site: usize) -> (usize, usize) {
    let mut b = site;
    while b > 0 && site - b < BACK_CAP && !is_item_start(&lines[b - 1]) {
        b -= 1;
    }
    let mut f = site;
    while f < lines.len() && f - site < FWD_CAP && lines[f].as_ref() != "}" {
        f += 1;
    }
    (b, f)
}

/// 窗口内秒级数字字面量（`from_secs(N)`/`secs(N)`/`seconds(N)` 数字实参
/// 全收；`from_millis(N)` 只收 N≥1000——毫秒级轮询步长不算秒级字面量）。
fn numeric_secs(text: &str) -> Vec<u64> {
    let mut hits = Vec::new();
    for needle in ["from_secs(", "secs(", "seconds("] {
        let mut from = 0;
        while let Some(k) = text[from..].find(needle) {
            let start = from + k + needle.len();
            let Some(end) = text[start..].find(')') else {
                break;
            };
            let arg = text[start..start + end].trim().replace('_', "");
            if let Ok(v) = arg.parse::<u64>() {
                hits.push(v);
            }
            from = start + end;
        }
    }
    let mut from = 0;
    while let Some(k) = text[from..].find("from_millis(") {
        let start = from + k + "from_millis(".len();
        let Some(end) = text[start..].find(')') else {
            break;
        };
        let arg = text[start..start + end].trim().replace('_', "");
        if let Ok(v) = arg.parse::<u64>()
            && v >= 1000
        {
            hits.push(v);
        }
        from = start + end;
    }
    hits
}

/// 扫描一份源码：树杀位点 + TREE_KILL_GUARD 声明（声明解析看起 3 行，
/// 兼容 fmt 折行）。
fn scan_file(src: &str, rel: &str) -> (Vec<TreeSite>, Vec<GuardDecl>) {
    let mut in_block = false;
    let lines: Vec<Cow<'_, str>> = src.lines().map(|l| code_part(l, &mut in_block)).collect();
    let mut sites = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        if !is_site_line(l) {
            continue;
        }
        let (b, f) = fn_window(&lines, i);
        let window = lines[b..f].join("\n");
        if !(window.to_lowercase().contains("taskkill") && has_tree_flag(&window)) {
            continue;
        }
        sites.push(TreeSite {
            file: rel.to_string(),
            line: i + 1,
            has_wait: ["try_wait", "timeout(", ".status()", ".wait()", ".output()"]
                .iter()
                .any(|k| window.contains(k)),
            uses_guard: window.contains("TREE_KILL_GUARD"),
            literal_secs: numeric_secs(&window),
            snippet: l
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(110)
                .collect(),
        });
    }
    let mut decls = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        if !l.contains("const TREE_KILL_GUARD") {
            continue;
        }
        let joined = lines[i..(i + 3).min(lines.len())].join(" ");
        let secs = joined.find("from_secs(").and_then(|k| {
            let start = k + "from_secs(".len();
            let end = joined[start..].find(')')?;
            joined[start..start + end]
                .replace('_', "")
                .parse::<u64>()
                .ok()
        });
        decls.push(GuardDecl {
            file: rel.to_string(),
            line: i + 1,
            secs,
        });
    }
    (sites, decls)
}

/// 生产源码枚举（read_dir 结果显式排序——目录序是平台实现细节）：跳过
/// `tests/` 目录、`*tests.rs` 文件（测试不在闸内）与 `target`/
/// `node_modules`/`.git`（构建产物/依赖）。
fn production_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.map(|e| e.expect("dir entry").path()).collect();
    paths.sort();
    for path in paths {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        if path.is_dir() {
            if !matches!(name.as_str(), "tests" | "target" | "node_modules" | ".git") {
                production_sources(&path, out);
            }
        } else if name.ends_with(".rs") && !name.ends_with("tests.rs") {
            out.push(path);
        }
    }
}

/// 扫描生产源码四目录。
fn scan_root(root: &Path) -> (Vec<TreeSite>, Vec<GuardDecl>) {
    let mut files = Vec::new();
    for d in ["crates", "nemesisbot/src", "installer", "plugins"] {
        production_sources(&root.join(d), &mut files);
    }
    let mut sites = Vec::new();
    let mut decls = Vec::new();
    for path in files {
        let src = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        if !(src.contains("taskkill")
            || src.contains("Taskkill")
            || src.contains("TASKKILL")
            || src.contains("TREE_KILL_GUARD"))
        {
            continue;
        }
        let rel = path
            .strip_prefix(root)
            .expect("strip repo root")
            .display()
            .to_string()
            .replace('\\', "/");
        let (s, d) = scan_file(&src, &rel);
        sites.extend(s);
        decls.extend(d);
    }
    (sites, decls)
}

/// 手动审计入口（`#[ignore]`，`cargo test -p nemesisbot dump_tree_site
/// -- --ignored`）：panic 携带全部实扫位点 + 声明，供登记表校准与横向
/// 排查。panic = 输出可见，不依赖 --nocapture。
#[test]
#[ignore = "手动审计：panic 携带实扫报告"]
fn dump_tree_site_audit_report() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root");
    let (sites, decls) = scan_root(root);
    let mut out = format!("=== taskkill 树杀位点实扫 {} 个 ===\n", sites.len());
    for s in &sites {
        out.push_str(&format!(
            "{}:{} wait={} guard={} lits={:?}  | {}\n",
            s.file, s.line, s.has_wait, s.uses_guard, s.literal_secs, s.snippet
        ));
    }
    out.push_str(&format!(
        "=== TREE_KILL_GUARD 声明 {} 个 ===\n",
        decls.len()
    ));
    for d in &decls {
        out.push_str(&format!("{}:{} secs={:?}\n", d.file, d.line, d.secs));
    }
    panic!("{out}");
}

/// 主闸：生产源码每个 taskkill 树杀位点必须登记（护栏 / 无界豁免）且
/// 登记与实现一致、护栏声明下限达标。
#[test]
fn production_tree_kills_are_guarded_or_allowlisted() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root");
    let (sites, decls) = scan_root(root);
    let mut by_file: BTreeMap<&str, Vec<&TreeSite>> = BTreeMap::new();
    for s in &sites {
        by_file.entry(s.file.as_str()).or_default().push(s);
    }
    let mut problems: Vec<String> = Vec::new();

    for (file, list) in &by_file {
        let n = list.len();
        let guarded = GUARDED.iter().find(|(f, _)| f == file);
        let unbounded = UNBOUNDED.iter().find(|(f, _, _)| f == file);
        let lines = |v: &[&TreeSite]| v.iter().map(|s| s.line).collect::<Vec<_>>();
        match (guarded, unbounded) {
            (Some(_), Some(_)) => {
                problems.push(format!(
                    "文件 {file} 同时登记 GUARDED 与 UNBOUNDED（表互相斥）"
                ));
            }
            (None, None) => problems.push(format!(
                "文件 {file} 有 {n} 个未登记的 taskkill 树杀位点（行 {:?}）：必须经 \
                 TREE_KILL_GUARD 有界等待（Duration::from_secs ≥ {GUARD_FLOOR_SECS}）并登记 \
                 GUARDED 表，或登记 UNBOUNDED 表并注明理由",
                lines(list)
            )),
            (Some((_, want)), None) => {
                if n != *want {
                    problems.push(format!(
                        "GUARDED 登记 {file} 期望 {want} 个位点，实扫 {n} 个（行 {:?}）——\
                         新增位点必须带 TREE_KILL_GUARD 护栏，删除位点须同步登记表",
                        lines(list)
                    ));
                }
                for s in list.iter().filter(|s| s.has_wait) {
                    if !s.uses_guard || !s.literal_secs.is_empty() {
                        problems.push(format!(
                            "{}:{} 自包含树杀窗口必须引用 TREE_KILL_GUARD 且不含秒级数字字面量 \
                             （uses_guard={} literals={:?}）",
                            file, s.line, s.uses_guard, s.literal_secs
                        ));
                    }
                }
            }
            (None, Some((_, want, _))) => {
                if n != *want {
                    problems.push(format!(
                        "UNBOUNDED 登记 {file} 期望 {want} 个位点，实扫 {n} 个（行 {:?}）\
                         ——位点增删须同步登记表",
                        lines(list)
                    ));
                }
            }
        }
    }
    // 陈旧登记：登记表里有、实扫为零。
    for (f, _) in GUARDED {
        if !by_file.contains_key(f) {
            problems.push(format!(
                "GUARDED 陈旧登记 {f}：实扫 0 个树杀位点（位点已删？同步登记表）"
            ));
        }
    }
    for (f, _, _) in UNBOUNDED {
        if !by_file.contains_key(f) {
            problems.push(format!(
                "UNBOUNDED 陈旧登记 {f}：实扫 0 个树杀位点（位点已删？同步登记表）"
            ));
        }
    }
    // 声明下限：任何生产文件的 TREE_KILL_GUARD 声明 ≥ 下限。
    if decls.is_empty() {
        problems
            .push("生产源码零 TREE_KILL_GUARD 声明：GUARDED 表与实现脱节（护栏声明消失）".into());
    }
    for d in &decls {
        match d.secs {
            Some(secs) if secs >= GUARD_FLOOR_SECS => {}
            other => problems.push(format!(
                "{}:{} TREE_KILL_GUARD 声明必须 Duration::from_secs(N) 且 N ≥ {}（实测 {}）",
                d.file,
                d.line,
                GUARD_FLOOR_SECS,
                other.map_or_else(|| "解析失败".to_string(), |s| s.to_string())
            )),
        }
    }
    assert!(
        problems.is_empty(),
        "树杀护栏闸 {} 项问题：\n{}",
        problems.len(),
        problems.join("\n")
    );
}

/// 扫描规则对照（阳性/阴性 corpus 钉语义，防扫描器自身漂移）。
#[test]
fn scan_rules_controls() {
    // 阳性：直接 taskkill /T 位点，自包含护栏形态。
    let guarded = r#"
fn tree_kill(pid: u32) {
    let mut c = tokio::process::Command::new("taskkill");
    c.args(["/T", "/F", "/PID", &pid.to_string()]);
    if tokio::time::timeout(TREE_KILL_GUARD, c.output()).await.is_err() {
        tracing::warn!("tree kill over guard");
    }
}
const TREE_KILL_GUARD: Duration = Duration::from_secs(20);
"#;
    let (sites, decls) = scan_file(guarded, "x.rs");
    assert_eq!(sites.len(), 1, "直接形态位点");
    assert!(sites[0].has_wait && sites[0].uses_guard && sites[0].literal_secs.is_empty());
    assert_eq!(decls.len(), 1);
    assert_eq!(decls[0].secs, Some(20));

    // 阳性变体：护栏被换成秒级字面量 → literal_secs 命中、uses_guard 落空。
    let literal = guarded.replace(
        "TREE_KILL_GUARD, c.output()",
        "Duration::from_secs(2), c.output()",
    );
    let (sites, _) = scan_file(&literal, "x.rs");
    assert_eq!(sites.len(), 1);
    assert!(!sites[0].uses_guard && sites[0].literal_secs.contains(&2));

    // 阳性：powershell 包装形态（脚本串内 taskkill /T）。
    let wrapper = r#"
fn kill_profile_tree(dir: &Path) {
    let _ = std::process::Command::new("powershell")
        .args(["-Command", "Get-CimInstance Win32_Process | ForEach-Object { taskkill /F /T /PID $_.ProcessId }"])
        .output();
}
"#;
    let (sites, _) = scan_file(wrapper, "x.rs");
    assert_eq!(sites.len(), 1, "wrapper 形态位点");
    assert!(sites[0].has_wait, "wrapper 窗口自带 .output() = 自包含形态");

    // 阴性：注释 / 文档注释里的 taskkill /T 不是位点。
    let commented = "// taskkill /T /F /PID 42\n/// 文档提及 taskkill /T 也不算\nfn f() {}\n";
    let (sites, _) = scan_file(commented, "x.rs");
    assert!(sites.is_empty(), "注释形态");

    // 阴性：裸名表项与 match 臂（非调用形态）。
    let bare = "const TOOLS: &[&str] = &[\"taskkill\", \"pkill\"];\nfn g(v: &str) { match v { \"taskkill\" if v.contains(\"/f\") => {} _ => {} } }\n";
    let (sites, _) = scan_file(bare, "x.rs");
    assert!(sites.is_empty(), "裸名/匹配臂形态");

    // 阴性：单 PID（无 /T）不是树杀位点。
    let single = r#"
fn kill(pid: u32) {
    let _ = std::process::Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .output();
}
"#;
    let (sites, _) = scan_file(single, "x.rs");
    assert!(sites.is_empty(), "单 PID 形态");

    // 阴性：窗口边界—— neighbouring fn 的 taskkill /T 文本不越界污染；
    // 字符串变量赋值形态（非调用）不算位点。
    let boundary = "fn a() {\n    let s = \"see taskkill /T docs\";\n}\nfn b() {\n    let _ = std::process::Command::new(\"notepad\");\n}\n";
    let (sites, _) = scan_file(boundary, "x.rs");
    assert!(sites.is_empty(), "窗口边界 + 非调用文本");

    // has_tree_flag 单元：路径形态不误报。
    assert!(has_tree_flag("taskkill /T /F /PID"));
    assert!(has_tree_flag("taskkill //T //F //PID"));
    assert!(!has_tree_flag("C:/Temp/x"));
    assert!(!has_tree_flag("/PID"));

    // 声明解析：2s 声明可解析（主闸 floor 拒绝它）。
    let (_, decls) = scan_file(
        "const TREE_KILL_GUARD: Duration = Duration::from_secs(2);",
        "x.rs",
    );
    assert_eq!(decls[0].secs, Some(2));
}

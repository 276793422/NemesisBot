//! Manager unit tests (pure helpers) + the live rust-analyzer acceptance
//! test (/ 验收 ① and ③). Live tests skip with a stderr note when
//! rust-analyzer is not installed — the skip itself mirrors the
//! registration semantics (no server ⇒ no capability).

// 刻意设计：本文件测试用进程级串行锁（GLOBAL_STATE_LOCK 等 env/资源互斥锁）
// 保护环境操作，guard 必须跨 async 测试体的 await 持有；#[tokio::test] 每个
// 测试独立 current_thread runtime，持锁方在自己线程上恢复运行，不会死锁。
// 测试域统一豁免（逐处 allow ~200 个不现实）。
#![allow(clippy::await_holding_lock)]

use super::*;
use crate::registry::Lang;

// ---------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------

#[test]
fn lsp_op_parse_and_method() {
    assert_eq!(LspOp::parse("definition"), Some(LspOp::Definition));
    assert_eq!(LspOp::parse("references"), Some(LspOp::References));
    assert_eq!(LspOp::parse("implementation"), Some(LspOp::Implementation));
    assert_eq!(LspOp::parse("hover"), Some(LspOp::Hover));
    // 写型/列表型 op 纳入解析表（此前 rename 显式不在表内——只读时代的
    // 断言，写型落地后翻转）。
    assert_eq!(LspOp::parse("rename"), Some(LspOp::Rename));
    assert_eq!(LspOp::parse("code_action"), Some(LspOp::CodeAction));
    assert_eq!(LspOp::Rename.method(), "textDocument/rename");
    assert_eq!(LspOp::CodeAction.method(), "textDocument/codeAction");
    assert_eq!(LspOp::Definition.method(), "textDocument/definition");
    assert_eq!(LspOp::References.method(), "textDocument/references");
}

#[test]
fn transport_error_detection() {
    assert!(is_transport_error("server closed the stream"));
    assert!(is_transport_error(
        "write to server stdin failed: broken pipe"
    ));
    assert!(is_transport_error("read header line failed: eof"));
    assert!(!is_transport_error(
        "server error on textDocument/definition: {code:-32601}"
    ));
    assert!(!is_transport_error(
        "LSP request textDocument/hover timed out after 120s"
    ));
}

/// timeout / frame-desync errors leave the session
/// untrustworthy (possible half-consumed BufReader bytes or a still-wedged
/// server) — each must be classified as session poisoning so the session
/// gets evicted, while well-formed LSP errors and transport-death strings
/// must NOT match (death has its own respawn-once arm).
#[test]
fn session_poisoning_detection() {
    assert!(is_session_poisoning(
        "LSP request textDocument/hover timed out after 1s"
    ));
    assert!(is_session_poisoning(
        "message without Content-Length header"
    ));
    assert!(is_session_poisoning(
        "bad JSON body: expected value at line 1"
    ));
    assert!(is_session_poisoning(
        "Content-Length 99999999 exceeds cap 67108864"
    ));
    // 头行超限与 body 超限同族——读过未知量
    // 字节、会话不可信，必须驱逐。
    assert!(is_session_poisoning(
        "header line 131072 bytes exceeds cap 65536"
    ));
    // Content-Length 值 parse 失败（非数字）同族——
    // 头块已被消费、body 边界未知，会话不可信（此前漏出词表：裸 Err
    // 返回、session 滞留表里直到 idle reap）。
    assert!(is_session_poisoning(
        "bad Content-Length \"abc\": invalid digit found in string"
    ));
    // Well-formed LSP error: session stays.
    assert!(!is_session_poisoning(
        "server error on textDocument/definition: {code:-32601}"
    ));
    // Transport death: handled by the respawn-once arm, not this one.
    assert!(!is_session_poisoning("server closed the stream"));
}

#[test]
fn find_root_walks_to_marker_then_falls_back() {
    let tmp = tempfile::tempdir().unwrap();
    // Marker dir: nested file resolves to the marker dir.
    let proj = tmp.path().join("proj");
    std::fs::create_dir_all(proj.join("src/inner")).unwrap();
    std::fs::write(proj.join("Cargo.toml"), "[package]\nname=\"x\"\n").unwrap();
    let lib = proj.join("src/inner/mod.rs");
    std::fs::write(&lib, "// x\n").unwrap();
    assert_eq!(find_root(&lib), proj);

    // No marker anywhere: falls back to the file's own directory — assert
    // strictly only when no marker lurks somewhere above the temp tree
    // (machine-dependent: a stray.git/Cargo.toml in an ancestor would
    // legitimately win).
    let bare = tmp.path().join("loose.py");
    std::fs::write(&bare, "x = 1\n").unwrap();
    let marker_above = bare.parent().unwrap().ancestors().skip(1).any(|d| {
        [
            ".git",
            "Cargo.toml",
            "package.json",
            "pyproject.toml",
            "go.mod",
        ]
        .iter()
        .any(|m| d.join(m).exists())
    });
    if !marker_above {
        assert_eq!(find_root(&bare), bare.parent().unwrap());
    }
}

#[test]
fn format_result_renders_locations_and_hover() {
    let def = serde_json::json!([{
        "uri": "file:///a/b.rs",
        "range": {"start": {"line": 4, "character": 7}, "end": {"line": 4, "character": 9}}
    }]);
    let out = format_result(LspOp::Definition, &def);
    assert!(out.contains("1 definitions"), "{out}");
    assert!(out.contains("/a/b.rs:4:7"), "{out}");

    let empty = format_result(LspOp::References, &serde_json::Value::Null);
    assert!(empty.contains("no references found"), "{empty}");

    let hover = format_result(
        LspOp::Hover,
        &serde_json::json!({"contents": {"kind": "markdown", "value": "docs here"}}),
    );
    assert_eq!(hover, "docs here");
    assert_eq!(
        format_result(LspOp::Hover, &serde_json::Value::Null),
        "(no hover information at this position)"
    );
}

// ---------------------------------------------------------------------------
// Live acceptance (rust-analyzer required; skips otherwise)
// ---------------------------------------------------------------------------

/// Fixture crate for the live test. Layout + exact line/col anchors:
///
/// ```text
/// 0: pub fn fixture_answer() -> u32 { 42 }
/// 1:
/// 2: pub trait Greeter { fn greet(&self) -> String; }
/// 3:
/// 4: pub struct English;
/// 5: impl Greeter for English {
/// 6:     fn greet(&self) -> String { "hello".to_string() }
/// 7: }
/// 8:
/// 9: pub fn caller() -> u32 {
/// 10:     let v = fixture_answer();
/// 11:     let g = English;
/// 12:     let _s = g.greet();
/// 13:     v
/// 14: }
/// ```
const FIXTURE_LIB_RS: &str = "\
pub fn fixture_answer() -> u32 { 42 }

pub trait Greeter { fn greet(&self) -> String; }

pub struct English;
impl Greeter for English {
    fn greet(&self) -> String { \"hello\".to_string() }
}

pub fn caller() -> u32 {
    let v = fixture_answer();
    let g = English;
    let _s = g.greet();
    v
}
";

/// fixture 仓库根（迁址）：**不用 %TEMP%，也不用 target/**。
/// ① CI Windows runner 实证存在未知外部清扫者会删 %TEMP% 下的 fixture
/// 目录（三起一现象：four_ops is_file 假 / canonicalize 设立期失败 /
/// idle_sessions 中途 metadata code 3 目录整个消失——诊断插桩
/// 查询路径与父目录全路径 NotFound）。② 本机实测 fixture 放
/// `target/` 下时 rust-analyzer 对在盘文件回 "file not found"（canonicalize
/// 成功、文件存在）——RA 的 VFS 默认排除路径中含 target 组件的目录。
/// ③ 不能放仓库树内：RA 会从 fixture 向上摸到真实 workspace（数百 crate
/// 全量分析）。故落 `%USERPROFILE%\.lsp-fixture\<pid>-<nanos>`：home 下、
/// 仓库外、无短名组件、无人清扫、RA 不排除。lsp 实弹测试因重试窗持有
/// fixture 30-90s，是全仓唯一长持 fixture 的用例族。pid+纳秒唯一不互踩
/// （nextest 每 test 一进程 & cargo test 同进程并发都安全）；进程硬崩
/// 残留一个孤儿目录，量级可接受（Drop 自清正常路径零残留）。
struct FixtureRepo {
    path: PathBuf,
}

impl FixtureRepo {
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for FixtureRepo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn fixture_repo() -> FixtureRepo {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir());
    let root = home.join(".lsp-fixture").join(format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"lsp_fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(root.join("src/lib.rs"), FIXTURE_LIB_RS).unwrap();
    FixtureRepo { path: root }
}

/// Windows 上 TEMP 可能是 8.3 短名形式（如 `RUNNER~1`）：rust-analyzer
/// 会把 workspace root 规范化为长名，查询路径若停留在短名形式，在其 VFS
/// 中找不到对应文件（"file does not exist"）。canonicalize 拿真实长名
/// （带 `\\?\` verbatim 前缀），盘符路径剥掉前缀还原常规形态（UNC 形态
/// 保留）；canonicalize 失败时原样返回（调用方照常走既有错误路径）。
fn long_path(p: &Path) -> PathBuf {
    match std::fs::canonicalize(p) {
        Ok(canon) => {
            let s = canon.as_os_str().to_string_lossy();
            if let Some(rest) = s.strip_prefix(r#"\\?\"#) {
                let bytes = rest.as_bytes();
                if bytes.len() >= 2 && bytes[1] == b':' {
                    return PathBuf::from(rest.to_string());
                }
            }
            canon
        }
        Err(_) => p.to_path_buf(),
    }
}

/// Err 臂现场采样（CI 之谜：「file does not exist」在
/// canonicalize 刚成功之后持续 30s+，armchair 排查全部排除——真红时把原始
/// OS 错误码与父目录现场打出来一次定位）。仅 existence 类错误打印，正常
/// 重试不刷屏。
fn dump_existence_diag(path: &Path) {
    match std::fs::metadata(path) {
        Ok(md) => eprintln!(
            "[lsp-diag] metadata NOW ok (is_file={}, 瞬态): {}",
            md.is_file(),
            path.display()
        ),
        Err(e) => {
            eprintln!(
                "[lsp-diag] metadata err = {e:?}; temp_dir = {}",
                std::env::temp_dir().display()
            );
            if let Some(parent) = path.parent() {
                match std::fs::read_dir(parent) {
                    Ok(entries) => {
                        let names: Vec<String> = entries
                            .take(12)
                            .filter_map(|d| {
                                d.ok().map(|d| d.file_name().to_string_lossy().into_owned())
                            })
                            .collect();
                        eprintln!(
                            "[lsp-diag] parent = {} (前 {} 项): {names:?}",
                            parent.display(),
                            names.len()
                        );
                    }
                    Err(e) => eprintln!("[lsp-diag] parent read_dir err = {e:?}"),
                }
            }
        }
    }
}

/// rust-analyzer answers definition queries with null until indexing
/// finishes — retry until a deadline instead of treating the cold-start
/// null as "no definition". 90s deadline：本机首跑案例冷启动 >30s 才答出
/// 首个 definition，CI 2 核 runner 只会更慢。
async fn query_until(
    mgr: &LspManager,
    op: LspOp,
    path: &Path,
    line: u32,
    character: u32,
    want_nonempty: bool,
) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    let mut last;
    let mut attempt = 0usize;
    loop {
        attempt += 1;
        match mgr.query(op, path, line, character).await {
            Ok(res) => {
                let empty = res.starts_with("no ") || res.starts_with("(no ");
                if !want_nonempty || !empty {
                    return res;
                }
                last = res;
            }
            Err(e) => {
                if e.starts_with("file does not exist") {
                    eprintln!("[lsp-diag] attempt {attempt}: {e}");
                    dump_existence_diag(path);
                }
                last = format!("ERR: {e}");
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return last;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Serialize the two live rust-analyzer tests: each spawns a real server
/// + cargo metadata; in parallel (default test threads) they contend for
///   CPU and stretch cold-start past any sane retry window. (tokio's Mutex
///   isn't const-constructible, hence the OnceLock.)
static LIVE_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();

async fn live_lock() -> tokio::sync::MutexGuard<'static, ()> {
    LIVE_LOCK
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

/// 环境不可用判定：PATH 上有 rust-analyzer（server_available 命中）但真实
/// spawn 后进程立即退出（runner 镜像的组件错位/损坏等环境噪音，查询持续
/// 返回 "server closed the stream"）。按机器依赖测试惯例 SKIP，不算 FAIL；
/// 逻辑性失败（位置错/空结果）不在此列，照常 assert。
// 下方 live 测试跨平台编译（裸 #[tokio::test]），helper 同样跨平台；
// 无 cfg 门控（门了会在 Linux 上，也不构成 dead_code）。
fn server_env_unusable(last: &str) -> bool {
    last.starts_with("ERR:") && last.contains("server closed")
}

///  验收 ①: four read-only operations produce correct results on a
/// real (tiny) cargo repo with real symbols, through a real rust-analyzer
/// process. 验收 ③ (lifecycle) is asserted at the tail.
#[tokio::test]
async fn rust_analyzer_four_ops_on_real_repo() {
    if !registry::server_available(Lang::Rust) {
        eprintln!("SKIP: rust-analyzer not installed — live LSP acceptance not run");
        return;
    }
    let _live = live_lock().await;
    let dir = fixture_repo();
    let raw_lib = dir.path().join("src/lib.rs");
    let lib = long_path(&raw_lib);
    eprintln!(
        "[four_ops] raw={} canon={}",
        raw_lib.display(),
        lib.display()
    );

    let mgr = LspManager::new(
        Some(Duration::from_secs(60)),
        Some(Duration::from_secs(600)),
    );

    // definition: use site (line 10, col of `fixture_answer`) → def line 0.
    let def = query_until(&mgr, LspOp::Definition, &lib, 10, 13, true).await;
    if server_env_unusable(&def) {
        eprintln!("SKIP: rust-analyzer spawned but unusable on this machine ({def})");
        return;
    }
    assert!(
        def.contains("lib.rs:0:"),
        "definition should land on the fn at line 0, got: {def}"
    );

    // references: fn def (line 0, col 8) → at least the def + the call.
    let refs = query_until(&mgr, LspOp::References, &lib, 0, 8, true).await;
    assert!(
        refs.contains("lib.rs:10:"),
        "references should include the call site, got: {refs}"
    );
    assert!(
        refs.contains("lib.rs:0:"),
        "references should include the declaration, got: {refs}"
    );

    // implementation: trait method decl (line 2, col 23 `greet`) → impl line 6.
    let impls = query_until(&mgr, LspOp::Implementation, &lib, 2, 23, true).await;
    assert!(
        impls.contains("lib.rs:6:"),
        "implementation should land on the impl at line 6, got: {impls}"
    );

    // hover: fn def → signature text mentions the fn name.
    let hover = query_until(&mgr, LspOp::Hover, &lib, 0, 8, true).await;
    assert!(
        hover.contains("fixture_answer"),
        "hover should name the function, got: {hover}"
    );

    // Lifecycle (验收 ③): one cached session; shutdown_all closes it.
    assert_eq!(mgr.session_count().await, 1);
    assert_eq!(mgr.shutdown_all().await, 1);
    assert_eq!(mgr.session_count().await, 0);
}

///  验收 ③: idle sessions are reaped lazily, and a reaped session
/// transparently respawns on the next query.
///
/// Determinism notes: the retry cadence (500ms) sits well under the idle
/// threshold (10s) so the warm-up session survives indexing retries even
/// on a loaded machine; expiry is forced by back-dating `last_used`
/// (child-module access) instead of real sleeping — the reap mechanics
/// are what's under test, not the clock.
#[tokio::test]
async fn idle_sessions_are_reaped_and_respawn() {
    if !registry::server_available(Lang::Rust) {
        eprintln!("SKIP: rust-analyzer not installed — live LSP reaper test not run");
        return;
    }
    let _live = live_lock().await;
    let dir = fixture_repo();
    let raw_lib = dir.path().join("src/lib.rs");
    let lib = long_path(&raw_lib);
    eprintln!(
        "[idle_sessions] raw={} canon={}",
        raw_lib.display(),
        lib.display()
    );
    let mgr = LspManager::new(Some(Duration::from_secs(60)), Some(Duration::from_secs(10)));

    let hover = query_until_fast(&mgr, LspOp::Hover, &lib, 0, 8).await;
    if server_env_unusable(&hover) {
        eprintln!("SKIP: rust-analyzer spawned but unusable on this machine ({hover})");
        return;
    }
    assert!(
        hover.contains("fixture_answer"),
        "warm-up query should work: {hover}"
    );
    assert_eq!(mgr.session_count().await, 1);

    // Back-date last_used past the threshold (10s) → the lazy sweep must
    // reap it. checked_sub 而非裸减：`Instant` 自系统启动起算，uptime 小于
    // 回拨量时下溢 panic（新开机的 runner 上会炸）；逐级降级到仍越过阈值
    // 的量，再小就无法构造 idle 会话 → 诚实 SKIP。
    let backdated = {
        let now = Instant::now();
        now.checked_sub(Duration::from_secs(60))
            .or_else(|| now.checked_sub(Duration::from_secs(15)))
    };
    let Some(backdated) = backdated else {
        eprintln!("SKIP: system uptime under 15s — cannot back-date an idle session");
        return;
    };
    {
        let sessions = mgr.sessions.lock().await;
        for s in sessions.values() {
            *s.last_used.lock().unwrap() = backdated;
        }
    }
    assert_eq!(mgr.reap_idle().await, 1, "idle session should be reaped");
    assert_eq!(mgr.session_count().await, 0);

    // Re-query: fresh session spawns transparently and still answers.
    let again = query_until_fast(&mgr, LspOp::Hover, &lib, 0, 8).await;
    assert!(
        again.contains("fixture_answer"),
        "respawned session should answer: {again}"
    );
    assert_eq!(mgr.session_count().await, 1);
    assert_eq!(mgr.shutdown_all().await, 1);
}

/// query_until variant with a fast cadence for short-idle managers: 500ms
/// sleeps keep the session under its idle threshold while waiting for a
/// cold server to finish loading.
async fn query_until_fast(
    mgr: &LspManager,
    op: LspOp,
    path: &Path,
    line: u32,
    character: u32,
) -> String {
    let mut last;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        match mgr.query(op, path, line, character).await {
            Ok(res) => {
                let empty = res.starts_with("no ") || res.starts_with("(no ");
                if !empty {
                    return res;
                }
                last = res;
            }
            Err(e) => {
                if e.starts_with("file does not exist") {
                    eprintln!("[lsp-diag] fast attempt: {e}");
                    dump_existence_diag(path);
                }
                last = format!("ERR: {e}");
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Per-language availability errors are clear, not panics — the
/// registered-tool-but-this-language's-server-missing path.
#[tokio::test]
async fn unsupported_file_and_missing_file_errors() {
    let mgr = LspManager::new(None, None);
    let err = mgr
        .query(LspOp::Definition, Path::new("/definitely/nope.md"), 0, 0)
        .await
        .unwrap_err();
    assert!(err.contains("unsupported file type"), "{err}");

    let err = mgr
        .query(LspOp::Definition, Path::new("/definitely/missing.rs"), 0, 0)
        .await
        .unwrap_err();
    assert!(err.contains("file does not exist"), "{err}");
}

// ---------------------------------------------------------------------------
// Deterministic fake-server tests (补测): a python LSP server answering
// framed JSON-RPC over stdio, planted on PATH as a `gopls` shim. This pins
// the `Session::request` retry loop (transient -32800), the per-request
// timeout, and the mid-request-death respawn — behaviors the live
// rust-analyzer tests can only exercise nondeterministically.
// ---------------------------------------------------------------------------

/// Process-global env writers must share one lock (env-test-race-lock-pattern).
static FAKE_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Holds the env lock and restores PATH on drop (even on assertion failure).
/// The lock must live for the whole test: the PATH mutation outlives the
/// helper that made it, so the helper's own scope is not enough.
struct PathRestore {
    _lock: std::sync::MutexGuard<'static, ()>,
    orig: String,
}
impl Drop for PathRestore {
    fn drop(&mut self) {
        unsafe {
            std::env::set_var("PATH", &self.orig);
        }
    }
}

const FAKE_SERVER_PY: &str = r#"
import sys, os, json, time, threading

MODE = "default"
for a in sys.argv[1:]:
    if a.startswith("--mode="):
        MODE = a.split("=", 1)[1]

def here(name):
    return os.path.join(os.path.dirname(os.path.abspath(__file__)), name)

send_lock = threading.Lock()

def read_msg():
    length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        line = line.strip()
        if not line:
            break
        if line.lower().startswith(b"content-length:"):
            length = int(line.split(b":", 1)[1].strip())
    if length is None:
        return None
    return json.loads(sys.stdin.buffer.read(length))

def send(obj):
    body = json.dumps(obj).encode()
    # C2：diag-repeat 模式下推送线程与主线程并发写 stdout，加锁防帧交错
    # （其余模式单线程，锁无副作用）。
    with send_lock:
        if MODE == "extra-header":
            # S1: one extra header with a colon (ignored) and one bare line with
            # no colon (skipped entirely) — the client must tolerate both.
            sys.stdout.buffer.write(b"Content-Type: application/vscode-jsonrpc; charset=utf-8\r\n")
            sys.stdout.buffer.write(b"X-S1-Bare-Line-No-Colon\r\n")
        sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body))
        sys.stdout.buffer.write(body)
        sys.stdout.buffer.flush()

cancels_seen = 0
nf_seen = [0]
last_doc_uri = [None]
diag_counter = [0]

def push_diag(uri):
    """C2：向 uri 推一条 publishDiagnostics（编号自增，测试据此分辨第几推）。"""
    if uri is None:
        return
    diag_counter[0] += 1
    send({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics",
          "params": {"uri": uri, "diagnostics": [
              {"range": {"start": {"line": 1, "character": 0},
                         "end": {"line": 1, "character": 5}},
               "severity": 1, "source": "fake",
               "message": "diag push #%d" % diag_counter[0]}]}})

def push_empty(uri):
    """C3：推一条**空数组** publishDiagnostics（rust-analyzer 清屏语义）。"""
    if uri is None:
        return
    send({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics",
          "params": {"uri": uri, "diagnostics": []}})

def answer_hover(mid):
    global cancels_seen
    if MODE == "hang":
        # Long enough to outlive the 1s request timeout + 5s shutdown
        # budget, short enough that the orphaned grandchild (kill() only
        # reaps the cmd shim, not python) exits on its own and lets the
        # test process terminate.
        time.sleep(20)
    if MODE in ("hang-once", "die-then-hang"):
        # Only the FIRST process hangs on hover; every later process (the
        # fresh session after eviction) answers normally. The marker is
        # created by the first process at hover time — before any respawn
        # can exist, since respawning requires this hover to time out first.
        if not os.path.exists(here("hung_once.marker")):
            open(here("hung_once.marker"), "w").write("1")
            time.sleep(20)
    if MODE == "null-error":
        # S1: the error field is present but JSON-null — must NOT be treated
        # as an error; the client falls through to the result.
        send({"jsonrpc": "2.0", "id": mid, "error": None, "result": {"contents": {"kind": "markdown", "value": "null_error_hover"}}})
        return
    if MODE == "cancel-always":
        send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32800, "message": "RequestCancelled"}})
        return
    if MODE == "cancel-then-ok":
        cancels_seen += 1
        if cancels_seen <= 2:
            send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32800, "message": "RequestCancelled"}})
            return
    send({"jsonrpc": "2.0", "id": mid, "result": {"contents": {"kind": "markdown", "value": "fake_hover_value"}}})

def handle(msg):
    method = msg.get("method")
    mid = msg.get("id")
    if method == "initialize":
        # Server->client request the client must answer while waiting for
        # its own initialize response (never-ignore policy).
        send({"jsonrpc": "2.0", "id": 9001, "method": "workspace/configuration", "params": {"items": []}})
        if MODE == "echo-init":
            # 批次 4（LSP 多根）：把 initialize params 落盘供测试断言
            # ——workspaceFolders 全量下发 / workspace.configuration /
            # workspaceFolders 声明形态（Rust=布尔，其余=规范对象）。
            with open(here("init_seen.jsonl"), "a") as f:
                f.write(json.dumps({"params": msg.get("params", {})}) + "\n")
        send({"jsonrpc": "2.0", "id": mid, "result": {"capabilities": {}}})
        return
    if method == "workspace/didChangeWorkspaceFolders":
        if MODE == "folders-log":
            # 批次 4：活会话动态补根的通知落盘（ensure_folder_for 的
            # didChangeWorkspaceFolders add 事件）。
            with open(here("folders_seen.jsonl"), "a") as f:
                f.write(json.dumps(msg.get("params", {})) + "\n")
        return
    if method == "initialized" or method == "$/setTrace":
        return
    if method == "shutdown":
        open(here("shutdown_seen.marker"), "w").write("seen")
        send({"jsonrpc": "2.0", "id": mid, "result": None})
        return
    if method == "exit":
        sys.exit(0)
    if method == "textDocument/hover":
        if MODE == "needs-open" and last_doc_uri[0] is None:
            # 批次 4（H-OPEN 根修测试钩子）：未 didOpen 的文档 hover 必须
            # 报错。查询路径的 ensure_open 前置让本臂永不可达 = 绿证；旧
            # 实现（查询无 didOpen）此臂常驻 = 红证。
            send({"jsonrpc": "2.0", "id": mid,
                  "error": {"code": -32603, "message": "doc never opened"}})
            return
        if MODE == "giant-header":
            # R205：崩溃/被替换的服务器输出无换行长流——头行超限必须被
            # cap 拒绝并按 poisoning 驱逐。131072 > 客户端 64KiB 头行 cap；
            # 发完即止（不发正常帧），客户端读到超限错误就断流。
            with send_lock:
                sys.stdout.buffer.write(b"X" * 131072 + b"\r\n")
                sys.stdout.buffer.flush()
            return
        if MODE == "bad-clength":
            # BUG-20261102-311：Content-Length 值非数字（parse 失败形态）
            # ——头块已被客户端消费、body 边界未知（读过未知量字节），
            # 会话中毒必须按 poisoning 驱逐（与 without Content-Length /
            # exceeds cap 同族）。发完坏头块再续一点垃圾字节（模拟被替换
            # 服务器的错位输出），进程保持存活。
            with send_lock:
                sys.stdout.buffer.write(b"Content-Length: abc\r\n\r\n{\"jsonrpc\":")
                sys.stdout.buffer.flush()
            return
        if MODE == "diag-on-hover":
            # C2：在响应前先推一条诊断——request() 读循环的 Notification
            # 臂必须把它缓存住（而非只等自己的响应）。
            push_diag(last_doc_uri[0])
        answer_hover(mid)
        return
    if method in ("textDocument/definition", "textDocument/references", "textDocument/implementation"):
        if MODE == "notfound-once":
            # BUG-20261217-005：首个 location 请求回 RA 同款 file not
            # found（VFS 未就绪）——客户端应有界重试，第二次成功。
            nf_seen[0] += 1
            if nf_seen[0] == 1:
                send({"jsonrpc": "2.0", "id": mid,
                      "error": {"code": -32603, "message": "file not found: fake"}})
                return
        if MODE == "notfound-always":
            # 永久失败形态：耗尽重试预算 + didOpen 兜底仍败 = 诚实报错。
            send({"jsonrpc": "2.0", "id": mid,
                  "error": {"code": -32603, "message": "file not found: fake"}})
            return
        send({"jsonrpc": "2.0", "id": mid, "result": [{
            "uri": "file:///fake/a.go",
            "range": {"start": {"line": 3, "character": 4}, "end": {"line": 3, "character": 8}},
        }]})
        return
    if method == "textDocument/rename":
        if MODE == "rename-bigfile":
            # BUG-20261114-047：canned WorkspaceEdit——主文档一处（磁盘
            # 真实可应用）+ 一处指向主文档旁的 <uri>.big（测试在磁盘放置
            # 21MiB 同名文件，验证超帽文件逐文件进 errors、不读入）。
            uri = msg.get("params", {}).get("textDocument", {}).get("uri")
            edit = {"range": {"start": {"line": 0, "character": 0},
                              "end": {"line": 0, "character": 2}},
                    "newText": "zz"}
            send({"jsonrpc": "2.0", "id": mid, "result": {"changes": {
                uri: [edit],
                uri + ".big": [dict(edit)],
            }}})
            return
        # C7：canned WorkspaceEdit——主文档两处（磁盘文件真实可应用）+ 一处
        # 指向不存在的 other.go（供 errors 路径断言）。键用服务器记住的
        # uri（测试先 didOpen）。
        uri = last_doc_uri[0] or "file:///fake/main.go"
        send({"jsonrpc": "2.0", "id": mid, "result": {"changes": {
            uri: [
                {"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 2}}, "newText": "zz"},
                {"range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 2}}, "newText": "zz"},
            ],
            "file:///fake/other.go": [
                {"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 2}}, "newText": "zz"},
            ],
        }}})
        return
    if method == "textDocument/codeAction":
        # C7：canned quickfix 列表（只列表不执行）。
        send({"jsonrpc": "2.0", "id": mid, "result": [
            {"title": "fake fix", "kind": "quickfix", "isPreferred": True, "edit": {"changes": {}}},
            {"title": "no-edit command", "kind": "quickfix"},
        ]})
        return
    if method in ("textDocument/didOpen", "textDocument/didChange"):
        # C1 补测：把文档同步通知记到 jsonl（一拍一行），测试轮询读取。
        params = msg.get("params", {})
        td = params.get("textDocument", {})
        entry = {"method": method, "uri": td.get("uri")}
        if method == "textDocument/didOpen":
            entry["languageId"] = td.get("languageId")
            entry["version"] = td.get("version")
            entry["text"] = td.get("text")
        else:
            entry["version"] = td.get("version")
            changes = params.get("contentChanges", [])
            entry["text"] = changes[0].get("text") if changes else None
        with open(here("docs_seen.jsonl"), "a") as f:
            f.write(json.dumps(entry) + "\n")
        # C2：记住文档 uri（推送回显它），diag-quiet 推一条后安静。
        last_doc_uri[0] = td.get("uri")
        if MODE == "diag-quiet":
            push_diag(last_doc_uri[0])
        if MODE == "cold-slow":
            # C3 实机验证回归：冷启动服务器首推慢（0.6s >> quiet 150ms）
            # ——drain_pushes 首推前不得按 quiet 收敛提前返回。
            time.sleep(0.6)
            push_diag(last_doc_uri[0])
        if MODE == "clear-only":
            # C3 回归：rust-analyzer 形态——工作区就绪先推空数组（清屏），
            # 随后沉默。空推送不得解锁 quiet 收敛（否则真诊断前提前返回）。
            push_empty(last_doc_uri[0])
        if MODE == "wedged-after-open":
            # R337：记录后**活着但停止消费 stdin**（长 sleep，不退出也不
            # 继续读）——模拟语言服务器僵死。后续超管道缓冲的大 didChange
            # 写会塞满管道缓冲、永久阻塞写方（无超时包裹时测试进程挂死）。
            time.sleep(60)
            return
        if MODE == "drain-garbage":
            # drain 驱逐纪律回归（request 路径 BUG-20261027-93 同族）：
            # didOpen 后立刻向 stdout 写**坏头块**（Content-Length 值非
            # 数字）——drain_pushes 的读必须失败并以 StreamUnusable 上抛、
            # wait_for_diagnostics 驱逐会话（下次查询透明重生），而非吞错
            # 把毒化会话留在表里（下一次查询响亮失败一次后才自愈）。
            # 发完即睡保活（杀不净会挂测试进程，同 hang 模式考量）。
            with send_lock:
                sys.stdout.buffer.write(b"Content-Length: abc\r\n\r\n")
                sys.stdout.buffer.flush()
            time.sleep(60)
            return
        if MODE == "drain-partial":
            # BUG-20261213-018：didOpen 后写**半帧**——头块声明 400 字节
            # body，只发前 60 字节后沉默（活着但不再写）。drain 的 quiet 窗
            # 超时落在读 body 中途：已消费的 60 字节随被取消的读 future
            # 丢弃=流失步，必须按 StreamUnusable 驱逐（不得 Converged 留表）。
            # 半帧毒化只发**一次**（marker 门控，同 hung_once 模式）：查询
            # 路径现在会先 didOpen（H-OPEN 根修），驱逐后的重生会话也要
            # didOpen——无门控会把 fresh 服务器也毒哑，透明重生断言超时。
            if not os.path.exists(here("drain_partial.marker")):
                open(here("drain_partial.marker"), "w").write("1")
                with send_lock:
                    sys.stdout.buffer.write(b"Content-Length: 400\r\n\r\n" + b"x" * 60)
                    sys.stdout.buffer.flush()
                time.sleep(60)
                return
        if MODE == "uri-normalize":
            # C3 回归（2026-09-05 实机根修）：服务器按 WHATWG 规范化回显
            # URI——rust-analyzer 真机实锤：Windows 盘符 `C:` → `c:`。
            # 这里做同一变换（POSIX 无盘符=恒等回显，该测试在 Windows 上
            # 复现 miss、POSIX 上 vacuous 绿；盘符归一本身由 proto/tests
            # 的 uri_key 单测跨平台钉住）。record/lookup 必须按规范化键
            # 匹配，字面不同也能对上。
            u = last_doc_uri[0] or ""
            if len(u) > 9 and u[8].isalpha() and u[9] == ":":
                u = u[:8] + u[8].lower() + u[9:]
            push_diag(u)
        return
    if mid is not None:
        send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "method not found"}})

if MODE in ("die-once", "die-then-hang"):
    # Only the FIRST process dies right after initialize; every later
    # process (the respawned session) behaves normally — except that in
    # die-then-hang the respawned process hangs on hover once (see
    # answer_hover), so the respawn-retry request times out.
    died = os.path.exists(here("died_once.marker"))
    while True:
        m = read_msg()
        if m is None:
            break
        if died:
            handle(m)
            continue
        if m.get("method") == "initialize" and "id" in m:
            send({"jsonrpc": "2.0", "id": m["id"], "result": {"capabilities": {}}})
            open(here("died_once.marker"), "w").write("1")
            sys.exit(0)
else:
    # C2：diag-repeat 模式在文档打开后持续推诊断（60ms 一条，永不安静）
    # ——wait_for_diagnostics 必须 quiet 不满足、被 max 兜底。
    if MODE == "diag-repeat":
        def repeat_loop():
            while True:
                time.sleep(0.06)
                push_diag(last_doc_uri[0])
        threading.Thread(target=repeat_loop, daemon=True).start()
    while True:
        m = read_msg()
        if m is None:
            break
        handle(m)
"#;

/// Plant `fake_lsp_server.py` + a `gopls` shim (mode baked in) in a fresh
/// temp dir, and prepend that dir to PATH for the test's duration.
/// `gopls` is chosen because the machine running tests has no real gopls
/// on PATH (verified); even if one existed, the prepended dir
/// wins resolution order.
fn plant_fake_gopls(mode: &str) -> (tempfile::TempDir, PathRestore) {
    let lock = FAKE_ENV_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("fake_lsp_server.py"), FAKE_SERVER_PY).unwrap();

    let py = dir
        .path()
        .join("fake_lsp_server.py")
        .to_string_lossy()
        .to_string();
    #[cfg(windows)]
    std::fs::write(
        dir.path().join("gopls.cmd"),
        format!("@python \"{py}\" --mode={mode}\r\n"),
    )
    .unwrap();
    #[cfg(not(windows))]
    {
        std::fs::write(
            dir.path().join("gopls"),
            format!("#!/bin/sh\nexec python3 \"{py}\" --mode={mode}\n"),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            dir.path().join("gopls"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }

    // go.mod marker makes find_root resolve to the temp dir deterministically.
    std::fs::write(dir.path().join("go.mod"), "module faketest\n\ngo 1.25\n").unwrap();
    std::fs::write(
        dir.path().join("main.go"),
        "package main\n\nfunc main() {}\n",
    )
    .unwrap();

    let orig = std::env::var("PATH").unwrap_or_default();
    let new_path = std::env::join_paths(
        std::iter::once(dir.path().to_path_buf()).chain(std::env::split_paths(&orig)),
    )
    .unwrap()
    .to_string_lossy()
    .to_string();
    unsafe {
        std::env::set_var("PATH", &new_path);
    }
    (dir, PathRestore { _lock: lock, orig })
}

/// Happy path through the full `query` chain: initialize handshake (with a
/// server→client request answered mid-handshake), hover, a location op,
/// and the graceful shutdown handshake (marker proves the server saw it).
#[tokio::test]
async fn fake_server_full_query_chain_and_shutdown_handshake() {
    let (dir, _path) = plant_fake_gopls("default");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let go = dir.path().join("main.go");

    let hover = mgr.query(LspOp::Hover, &go, 0, 0).await.unwrap();
    assert!(hover.contains("fake_hover_value"), "{hover}");

    let def = mgr.query(LspOp::Definition, &go, 0, 9).await.unwrap();
    assert!(def.contains("1 definitions"), "{def}");
    assert!(def.contains("/fake/a.go:3:4"), "{def}");

    assert_eq!(
        mgr.session_count().await,
        1,
        "same root must reuse one session"
    );
    assert_eq!(mgr.shutdown_all().await, 1);
    assert!(
        dir.path().join("shutdown_seen.marker").exists(),
        "server should have received the shutdown request"
    );
}

/// -32800 on every attempt: exactly TRANSIENT_RETRIES retries, then the
/// explicit "kept cancelling" error (not a transport error, not a hang).
#[tokio::test]
async fn fake_server_transient_cancel_exhausts_retries() {
    let (dir, _path) = plant_fake_gopls("cancel-always");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let err = mgr
        .query(LspOp::Hover, &dir.path().join("main.go"), 0, 0)
        .await
        .unwrap_err();
    assert!(err.contains("kept cancelling"), "{err}");
    assert!(
        err.contains("5 retries"),
        "error should state the retry budget: {err}"
    );
    let _ = mgr.shutdown_all().await;
}

/// Transient cancels followed by success: the in-place retry recovers the
/// query — the caller never sees the cancellation.
#[tokio::test]
async fn fake_server_transient_cancel_then_retry_succeeds() {
    let (dir, _path) = plant_fake_gopls("cancel-then-ok");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let hover = mgr
        .query(LspOp::Hover, &dir.path().join("main.go"), 0, 0)
        .await
        .unwrap();
    assert!(hover.contains("fake_hover_value"), "{hover}");
    let _ = mgr.shutdown_all().await;
}

/// BUG-20261217-005：VFS 未就绪的 file not found（RA 首装 metadata 数秒
/// 窗口）——原地有界重试后装载完成，查询成功，调用方无感。
#[tokio::test]
async fn fake_server_file_not_found_cold_start_recovers_in_place() {
    let (dir, _path) = plant_fake_gopls("notfound-once");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let def = mgr
        .query(LspOp::Definition, &dir.path().join("main.go"), 0, 9)
        .await
        .unwrap();
    assert!(def.contains("/fake/a.go:3:4"), "{def}");
    let _ = mgr.shutdown_all().await;
}

/// 永久失败形态：重试预算耗尽 + didOpen 兜底仍败 = 诚实报错（不假绿、
/// 不挂死——有界墙钟）。
#[tokio::test]
async fn fake_server_file_not_found_permanent_fails_honestly() {
    let (dir, _path) = plant_fake_gopls("notfound-always");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let err = mgr
        .query(LspOp::Definition, &dir.path().join("main.go"), 0, 9)
        .await
        .unwrap_err();
    assert!(err.contains("file not found"), "{err}");
    let _ = mgr.shutdown_all().await;
}

/// A server that never replies trips the per-request timeout (not a hang
/// past the budget). The server sleeps 20s — long enough to outlive both
/// the 1s request timeout and the 5s shutdown budget; `kill_tree` must
/// take the shim-wrapped python down with its cmd shim, or this test
/// (and any host process doing the same) stalls until the sleep expires.
#[tokio::test]
async fn fake_server_unresponsive_times_out() {
    let (dir, _path) = plant_fake_gopls("hang");
    let mgr = LspManager::new(Some(Duration::from_secs(1)), None);
    let err = mgr
        .query(LspOp::Hover, &dir.path().join("main.go"), 0, 0)
        .await
        .unwrap_err();
    assert!(err.contains("timed out"), "{err}");
    let _ = mgr.shutdown_all().await;
}

/// red→green: a query that TIMES OUT (wedged server) must
/// evict + tree-kill the session so the NEXT query recovers on a fresh
/// server — not stay cached on a session that is (a) likely still wedged
/// and (b) possibly holding half-consumed bytes in its BufReader (frame
/// desync poisons every later request). Before the fix the second query
/// re-enters the same wedged session and times out again; after the fix it
/// lands on the respawned healthy session and succeeds.
#[tokio::test]
async fn fake_server_timeout_evicts_session_next_query_recovers() {
    let (dir, _path) = plant_fake_gopls("hang-once");
    let mgr = LspManager::new(Some(Duration::from_secs(1)), None);
    // Query 1: wedged first session → honest timeout error surfaces.
    let err = mgr
        .query(LspOp::Hover, &dir.path().join("main.go"), 0, 0)
        .await
        .unwrap_err();
    assert!(err.contains("timed out"), "{err}");
    assert!(
        dir.path().join("hung_once.marker").exists(),
        "first session must actually have hung (proves the wedged path ran)"
    );
    // Query 2: must land on a FRESH session and succeed.
    let hover = mgr
        .query(LspOp::Hover, &dir.path().join("main.go"), 0, 0)
        .await
        .unwrap();
    assert!(hover.contains("fake_hover_value"), "{hover}");
    let _ = mgr.shutdown_all().await;
}

/// Server dies right after initialize: the first query hits a broken
/// transport, is detected as such, evicted, and retried once on a fresh
/// (healthy) session — the query still succeeds.
#[tokio::test]
async fn fake_server_death_mid_request_respawns_once() {
    let (dir, _path) = plant_fake_gopls("die-once");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let hover = mgr
        .query(LspOp::Hover, &dir.path().join("main.go"), 0, 0)
        .await
        .unwrap();
    assert!(hover.contains("fake_hover_value"), "{hover}");
    assert!(
        dir.path().join("died_once.marker").exists(),
        "first session must actually have died (proves the respawn path ran)"
    );
    assert_eq!(mgr.session_count().await, 1);
    let _ = mgr.shutdown_all().await;
}

/// BUG-20261129-011 红先（respawn 重试臂的毒化驱逐缺口，BUG-20261027-93
/// 纪律同族）：第一进程 initialize 后即死 → transport 臂驱逐+重生；重生
/// 会话的请求**超时中毒**（超时 future 可能已在中途消费 BufReader 字节
/// = 帧失步）。主路径的 poisoning 臂会驱逐毒化会话（下一条查询全新
/// 开始），respawn 臂此前把 fresh 请求结果直接返回、毒化会话滞留表——
/// 下一次查询撞上半消费流响亮失败一整轮预算后才被主路径臂自愈。
/// 修复前：错误返回但 session_count == 1（毒化会话滞留）、第二次查询
/// 重新超时；修复后：毒化即驱逐（count == 0）、第二次查询落在全新健康
/// 会话上成功。
#[tokio::test]
async fn fake_server_respawn_retry_poisoning_evicts_fresh_session() {
    let (dir, _path) = plant_fake_gopls("die-then-hang");
    let mgr = LspManager::new(Some(Duration::from_secs(1)), None);
    // Query 1: process 1 dies post-initialize (transport death → respawn
    // arm); process 2 hangs on hover → the fresh session's request times
    // out (poisoning). The error surfaces honestly.
    let err = mgr
        .query(LspOp::Hover, &dir.path().join("main.go"), 0, 0)
        .await
        .unwrap_err();
    assert!(err.contains("timed out"), "{err}");
    assert!(
        dir.path().join("died_once.marker").exists(),
        "first session must actually have died (proves the respawn arm ran)"
    );
    assert!(
        dir.path().join("hung_once.marker").exists(),
        "respawned session must actually have hung (proves the poisoning ran on the fresh session)"
    );
    // The poisoned fresh session must be evicted, not left cached.
    assert_eq!(
        mgr.session_count().await,
        0,
        "poisoned respawned session must be evicted — leaving it cached costs the next query a full failed budget before the primary poisoning arm heals it"
    );
    // Query 2: must land on a fresh healthy session and succeed.
    let hover = mgr
        .query(LspOp::Hover, &dir.path().join("main.go"), 0, 0)
        .await
        .unwrap();
    assert!(hover.contains("fake_hover_value"), "{hover}");
    let _ = mgr.shutdown_all().await;
}

// ---------------------------------------------------------------------------
// 补测：null-error 字段回退 / 额外头行容错 / PATH 无服务器
// ---------------------------------------------------------------------------

/// `"error": null` in a response: the field is present but JSON-null — the
/// client must fall through to the result instead of treating it as an error.
#[tokio::test]
async fn s1_fake_server_null_error_field_falls_through_to_result() {
    let (dir, _path) = plant_fake_gopls("null-error");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let hover = mgr
        .query(LspOp::Hover, &dir.path().join("main.go"), 0, 0)
        .await
        .unwrap();
    assert!(hover.contains("null_error_hover"), "{hover}");
    let _ = mgr.shutdown_all().await;
}

/// A server that prefixes every frame with an extra `Content-Type:` header
/// (has a colon, not Content-Length) and a bare header line (no colon at
/// all): the reader must skip both without derailing the framing.
#[tokio::test]
async fn s1_fake_server_extra_headers_are_skipped() {
    let (dir, _path) = plant_fake_gopls("extra-header");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let hover = mgr
        .query(LspOp::Hover, &dir.path().join("main.go"), 0, 0)
        .await
        .unwrap();
    assert!(hover.contains("fake_hover_value"), "{hover}");
    let _ = mgr.shutdown_all().await;
}

/// 崩溃/被替换的语言服务器输出无换行长流——
/// 头行超限必须被 cap 拒绝并按 poisoning 驱逐，而不是无上界累积进
/// String（gateway OOM 面）。修复前 `read_line` 无上界：超长行被照常
/// 吞下、随后 EOF → transport 族 → respawn 一次 → 新会话同样死 → 报
/// "server closed the stream"（不含 exceeds cap），且 respawn 出的新
/// 会话残留在表里（count==1）——两个断言在修复前都红。
#[tokio::test]
async fn fake_server_giant_header_line_is_capped_and_poisons_session() {
    let (dir, _path) = plant_fake_gopls("giant-header");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let err = mgr
        .query(LspOp::Hover, &dir.path().join("main.go"), 0, 0)
        .await
        .unwrap_err();
    assert!(err.contains("exceeds cap"), "{err}");
    assert_eq!(
        mgr.session_count().await,
        0,
        "poisoned session must be evicted"
    );
    let _ = mgr.shutdown_all().await;
}

/// Content-Length 值 parse 失败（`Content-Length: abc`）
/// ——头块已被消费、body 边界未知（BUG-93/ 钦定的「读过未知量字节」
/// 同族），会话中毒必须驱逐。修复前该形态漏出 is_session_poisoning 词表：
/// 裸 Err 返回、session 滞留表里（count==1，直到 idle reap 才清），后续
/// 请求在错位字节流上连环 desync。
#[tokio::test]
async fn fake_server_bad_content_length_poisons_session() {
    let (dir, _path) = plant_fake_gopls("bad-clength");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let err = mgr
        .query(LspOp::Hover, &dir.path().join("main.go"), 0, 0)
        .await
        .unwrap_err();
    assert!(err.contains("bad Content-Length"), "{err}");
    assert_eq!(
        mgr.session_count().await,
        0,
        "poisoned session must be evicted"
    );
    let _ = mgr.shutdown_all().await;
}
/// actionable "not installed" error instead of attempting a session spawn.
#[tokio::test]
async fn s1_missing_server_on_path_yields_not_installed_error() {
    let _lock = FAKE_ENV_LOCK.lock().unwrap();
    let orig = std::env::var("PATH").unwrap_or_default();
    // Keep every PATH entry that does not itself provide a gopls executable
    // (rust-analyzer and everything else stay resolvable for parallel tests).
    let filtered: Vec<_> = std::env::split_paths(&orig)
        .filter(|p| {
            ["gopls", "gopls.exe", "gopls.cmd", "gopls.bat", "gopls.com"]
                .iter()
                .all(|n| !p.join(n).exists())
        })
        .collect();
    unsafe {
        std::env::set_var(
            "PATH",
            std::env::join_paths(filtered)
                .unwrap()
                .to_string_lossy()
                .to_string(),
        );
    }

    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("go.mod"), "module s1miss\n\ngo 1.25\n").unwrap();
    let go = tmp.path().join("main.go");
    std::fs::write(&go, "package main\n\nfunc main() {}\n").unwrap();

    let mgr = LspManager::new(Some(Duration::from_secs(5)), None);
    let err = mgr.query(LspOp::Definition, &go, 0, 0).await.unwrap_err();
    assert!(err.contains("is not installed"), "{err}");
    assert!(err.contains("gopls"), "{err}");

    unsafe {
        std::env::set_var("PATH", &orig);
    }
}

// ---------------------------------------------------------------------------
// 补测（devtool-upgrade）：didOpen/didChange 文档同步
// ---------------------------------------------------------------------------

/// 读 fake server 记录的文档同步通知（docs_seen.jsonl，无文件=空）。
fn read_docs_seen(dir: &Path) -> Vec<serde_json::Value> {
    let Ok(c) = std::fs::read_to_string(dir.join("docs_seen.jsonl")) else {
        return vec![];
    };
    c.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("fake server writes one JSON object per line"))
        .collect()
}

/// 轮询等 fake server 落盘 N 条记录（touch 返回只保证 stdin flush，服务
/// 进程的 jsonl append 是异步的）。
async fn wait_docs_seen(dir: &Path, want: usize) -> Vec<serde_json::Value> {
    for _ in 0..50 {
        let seen = read_docs_seen(dir);
        if seen.len() >= want {
            return seen;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    read_docs_seen(dir)
}

/// 首次 touch → didOpen（languageId/version/text 齐全）；再次 touch 同一
/// 会话 → didChange（version 递增，full 文本）。
#[tokio::test]
async fn c1_touch_file_did_open_then_did_change() {
    let (dir, _path) = plant_fake_gopls("default");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let go = dir.path().join("main.go");
    let file_text = "package main\n\nfunc main() {}\n";

    mgr.touch_file(&go).await.unwrap();
    let seen = wait_docs_seen(dir.path(), 1).await;
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0]["method"], "textDocument/didOpen");
    assert_eq!(seen[0]["languageId"], "go", "LSP languageId 不是展示 label");
    assert_eq!(seen[0]["version"], 1);
    assert_eq!(seen[0]["text"], file_text);
    assert!(
        seen[0]["uri"].as_str().unwrap().ends_with("main.go"),
        "{seen:?}"
    );

    mgr.touch_file(&go).await.unwrap();
    let seen = wait_docs_seen(dir.path(), 2).await;
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert_eq!(seen[1]["method"], "textDocument/didChange", "{seen:?}");
    assert_eq!(seen[1]["version"], 2, "didChange version 单调递增");
    assert_eq!(seen[1]["text"], file_text, "didChange 是 full 文本同步");

    assert_eq!(mgr.shutdown_all().await, 1);
}

/// notify_change：文本来自参数（工具刚写完的内容），didChange 直达。
#[tokio::test]
async fn c1_notify_change_sends_written_text() {
    let (dir, _path) = plant_fake_gopls("default");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let go = dir.path().join("main.go");

    mgr.touch_file(&go).await.unwrap();
    let new_text = "package main\n\nfunc main() { println(\"new\") }\n";
    mgr.notify_change(&go, new_text).await.unwrap();

    let seen = wait_docs_seen(dir.path(), 2).await;
    assert_eq!(seen[1]["method"], "textDocument/didChange", "{seen:?}");
    assert_eq!(seen[1]["text"], new_text);
    let _ = mgr.shutdown_all().await;
}

/// 不支持的文件类型：静默 Ok，不 spawn 会话、无通知。
#[tokio::test]
async fn c1_unsupported_file_is_silent_ok() {
    let (dir, _path) = plant_fake_gopls("default");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let md = dir.path().join("notes.md");
    std::fs::write(&md, "# hello\n").unwrap();

    mgr.touch_file(&md).await.unwrap();
    assert_eq!(mgr.session_count().await, 0, "不支持类型绝不 spawn");
    assert!(read_docs_seen(dir.path()).is_empty());
    let _ = mgr.shutdown_all().await;
}

/// 服务器不在 PATH：静默 Ok（诊断闭环尽力而为，不拖垮编辑路径）。
#[tokio::test]
async fn c1_missing_server_is_silent_ok() {
    let _lock = FAKE_ENV_LOCK.lock().unwrap();
    let orig = std::env::var("PATH").unwrap_or_default();
    let filtered: Vec<_> = std::env::split_paths(&orig)
        .filter(|p| {
            ["gopls", "gopls.exe", "gopls.cmd", "gopls.bat", "gopls.com"]
                .iter()
                .all(|n| !p.join(n).exists())
        })
        .collect();
    unsafe {
        std::env::set_var(
            "PATH",
            std::env::join_paths(filtered)
                .unwrap()
                .to_string_lossy()
                .to_string(),
        );
    }

    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("go.mod"), "module c1miss\n\ngo 1.25\n").unwrap();
    let go = tmp.path().join("main.go");
    std::fs::write(&go, "package main\n\nfunc main() {}\n").unwrap();

    let mgr = LspManager::new(Some(Duration::from_secs(5)), None);
    mgr.touch_file(&go).await.unwrap();
    assert_eq!(mgr.session_count().await, 0);

    unsafe {
        std::env::set_var("PATH", &orig);
    }
}

// ---------------------------------------------------------------------------
// 补测（devtool-upgrade）：publishDiagnostics 消费
// ---------------------------------------------------------------------------

/// 推完一条即安静：wait_for_diagnostics 在 quiet 窗口收敛后返回（远早于
/// max 兜底），快照与 diagnostics_for 一致；无会话时等待/查询都诚实空。
#[tokio::test]
async fn c2_wait_for_diagnostics_quiet_returns_pushes() {
    let (dir, _path) = plant_fake_gopls("diag-quiet");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let go = dir.path().join("main.go");

    // 无会话：不 spawn，诚实空（等待语义只对服务器已见过的文档成立）。
    assert!(mgr.diagnostics_for(&go).await.is_empty());
    assert!(mgr.wait_for_diagnostics(&go, 50, 200).await.is_empty());
    assert_eq!(mgr.session_count().await, 0, "无会话路径绝不 spawn");

    mgr.touch_file(&go).await.unwrap();
    let t0 = std::time::Instant::now();
    let diags = mgr.wait_for_diagnostics(&go, 300, 5_000).await;
    let elapsed = t0.elapsed();
    assert!(!diags.is_empty(), "编辑后应等到推送的诊断");
    assert!(
        elapsed < Duration::from_millis(3_000),
        "推送安静后应远早于 max=5s 返回（quiet=300ms），实际 {elapsed:?}"
    );
    assert_eq!(diags[0].severity, 1);
    assert_eq!(diags[0].source.as_deref(), Some("fake"));
    assert_eq!(diags[0].range_start, (1, 0));
    assert!(diags[0].message.starts_with("diag push #"), "{diags:?}");

    // 快照读取与等待结果一致（无新推送）。
    assert_eq!(mgr.diagnostics_for(&go).await, diags);
    let _ = mgr.shutdown_all().await;
}

/// 实机验证回归：冷启动服务器首推慢于 quiet 窗口
/// （600ms >> 150ms）时，drain_pushes 必须跨过静默窗等到首推——首条
/// publishDiagnostics 到达前 quiet 收敛不生效（max 兜底），不得把
/// 「还没推」当「已收敛」返回空。真 rust-analyzer（首析秒级）在门 2
/// 实机验证里实锤过这个缺口。
#[tokio::test]
async fn c3_cold_slow_first_push_still_caught() {
    let (dir, _path) = plant_fake_gopls("cold-slow");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let go = dir.path().join("main.go");

    mgr.touch_file(&go).await.unwrap();
    let diags = mgr.wait_for_diagnostics(&go, 150, 5_000).await;
    assert_eq!(diags.len(), 1, "冷启动首推必须被等到: {diags:?}");
    assert_eq!(diags[0].severity, 1);
    let _ = mgr.shutdown_all().await;
}

/// 回归（实机暴露的第二个缺口）：**空数组推送（清屏语义）
/// 不解锁 quiet 收敛**——rust-analyzer 工作区就绪先推 `n=0` 空推送、
/// 随后沉默，若空推送也算「见过诊断」，一个 quiet 间隙就会在真诊断前
/// 提前返回空。锁死新语义：只推空 → 等满 max 兜底（时长上界证明未提前
/// 收敛），返回空（无错可报，等价结果）。
#[tokio::test]
async fn c3_empty_clear_push_does_not_converge_early() {
    let (dir, _path) = plant_fake_gopls("clear-only");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let go = dir.path().join("main.go");

    mgr.touch_file(&go).await.unwrap();
    let t0 = std::time::Instant::now();
    let diags = mgr.wait_for_diagnostics(&go, 150, 1_000).await;
    let elapsed = t0.elapsed();
    assert!(diags.is_empty(), "只推空数组 → 快照空: {diags:?}");
    assert!(
        elapsed >= Duration::from_millis(900),
        "必须等满 max 兜底（而非空推送后 150ms 提前收敛），实际 {elapsed:?}"
    );
    let _ = mgr.shutdown_all().await;
}

/// red→green（drain 驱逐纪律，request 路径 BUG-20261027-93 同族）：
/// drain_pushes 读到破坏流（坏 Content-Length 头块）——读错误必须以
/// StreamUnusable 上抛并由 wait_for_diagnostics 驱逐会话（树杀 + 出表，
/// 下次查询透明重生）。旧实现吞错直接返回，毒化会话滞留表里——下一
/// 次查询撞同一流垃圾按 poisoning 响亮失败一次后才自愈。
#[tokio::test]
async fn c4_drain_broken_stream_evicts_session() {
    let (dir, _path) = plant_fake_gopls("drain-garbage");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let go = dir.path().join("main.go");

    mgr.touch_file(&go).await.unwrap();
    assert_eq!(mgr.session_count().await, 1);
    // drain 首读即撞垃圾 → 读错误 → 驱逐。等待本身立即返回（不等满
    // max 兜底）。
    let t0 = std::time::Instant::now();
    let _ = mgr.wait_for_diagnostics(&go, 100, 5_000).await;
    assert!(
        t0.elapsed() < Duration::from_millis(2_000),
        "读错误必须立即返回而非等满 max，实际 {:?}",
        t0.elapsed()
    );
    assert_eq!(
        mgr.session_count().await,
        0,
        "drain 撞破坏流必须驱逐会话（request 路径 poisoning 同纪律）"
    );
    let _ = mgr.shutdown_all().await;
}

/// red→green（BUG-20261213-018，drain 驱逐纪律的漏网臂）：drain 的 quiet
/// 窗超时落在读消息**中途**（头块已读完、半 body 已离开 BufReader 随被
/// 取消的读 future 丢弃）——流边界同样不可信，必须按 StreamUnusable
/// 驱逐。旧实现只认读错误臂（Ok(Err)），超时臂一律按「继续等/已收敛」
/// 处理，把毒化会话以 Converged 留在表里——下一次查询撞流失步按
/// poisoning 响亮失败一次后才自愈。
#[tokio::test]
async fn drain_timeout_mid_read_evicts_session() {
    let (dir, _path) = plant_fake_gopls("drain-partial");
    let mgr = LspManager::new(Some(Duration::from_secs(3)), None);
    let go = dir.path().join("main.go");

    mgr.touch_file(&go).await.unwrap();
    assert_eq!(mgr.session_count().await, 1);
    // 首个 quiet 窗（100ms）即超时在半 body 上 → 立即驱逐返回（不等满
    // max 5s 兜底）。
    let t0 = std::time::Instant::now();
    let _ = mgr.wait_for_diagnostics(&go, 100, 5_000).await;
    assert!(
        t0.elapsed() < Duration::from_millis(2_000),
        "半帧中断必须立即驱逐返回，而非等满 max，实际 {:?}",
        t0.elapsed()
    );
    assert_eq!(
        mgr.session_count().await,
        0,
        "窗口超时打断读中途的会话必须驱逐（流失步=毒化）"
    );
    // 驱逐后下一次查询透明重生（不得撞毒化流响亮失败一次）。
    let out = mgr.query(LspOp::Hover, &go, 0, 0).await.unwrap();
    assert!(out.contains("fake_hover_value"), "hover: {out}");
    let _ = mgr.shutdown_all().await;
}

/// 回归（实机根修）：服务器按 WHATWG 规范化回显 URI
/// （rust-analyzer 真机：Windows 盘符 `C:` → `c:`；fake 这里模拟编码
/// 归一 `.` → `%2E`）——诊断 record/lookup 必须按规范化键匹配。旧实现
/// 字面精确匹配，真机永远 miss（快照恒空、闭环静默失效）。
#[tokio::test]
async fn c3_normalized_uri_echo_still_matches() {
    let (dir, _path) = plant_fake_gopls("uri-normalize");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let go = dir.path().join("main.go");

    mgr.touch_file(&go).await.unwrap();
    let diags = mgr.wait_for_diagnostics(&go, 150, 5_000).await;
    assert_eq!(diags.len(), 1, "规范化回显的诊断必须被匹配到: {diags:?}");
    assert_eq!(diags[0].severity, 1);
    // 被动快照同键可读。
    assert_eq!(mgr.diagnostics_for(&go).await.len(), 1);
    let _ = mgr.shutdown_all().await;
}

// ===========================================================================
// 通知写无界挂死 → 超时预算 + 中毒驱逐
// ===========================================================================

/// red→green：server **活着但停止消费 stdin**（僵死）时，
/// didOpen/didChange 带文件全文的通知写会塞满管道缓冲并永久阻塞——request
/// 路径的写有外层 timeout 包裹，通知路径（touch_file/notify_change →
/// sync_doc）此前裸写，agent 工具会卡满 executor 看门狗（默认 1800s）。
/// 修复前本测试挂死（外部 timeout 强杀 = 红证）；修复后 notify_change
/// 在 request_timeout 预算内诚实报错，wedged 会话被驱逐（session_count
/// 归零），下一次 touch 自愈到新会话。
#[tokio::test]
async fn r337_notify_change_on_wedged_server_times_out_and_evicts() {
    let (dir, _path) = plant_fake_gopls("wedged-after-open");
    // request_timeout 兼任通知写预算（2s 足以区分「缓冲写入立即完成」与
    // 「阻塞等待 server 消费」——前者毫秒级，后者撞预算）。
    let mgr = LspManager::new(Some(Duration::from_secs(2)), None);
    let go = dir.path().join("main.go");

    // didOpen 是小消息（28 字节文件全文）：写入进缓冲即完成，server 还在
    // 读，消费成功（jsonl 记录在 wedged sleep 之前落盘）。
    mgr.touch_file(&go).await.unwrap();
    wait_docs_seen(dir.path(), 1).await;
    assert_eq!(mgr.session_count().await, 1);

    // didChange 带超管道缓冲（Windows ~4KB / Linux 64KB）的大全文：server
    // 已 wedged，缓冲写满后阻塞等消费。
    let big = format!("package main\n\n{}", "x".repeat(512 * 1024));
    let t0 = std::time::Instant::now();
    let err = mgr.notify_change(&go, &big).await.unwrap_err();
    let elapsed = t0.elapsed();
    assert!(
        err.contains("timed out"),
        "写超时必须诚实报错而非永久挂死: {err}"
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "必须在 request_timeout 预算量级返回（2s 预算），实际 {elapsed:?}"
    );
    // 写超时 = 会话中毒（同 "timed out" 的 poisoning 语义）：wedged 会话
    // 被驱逐，而非滞留表里让后续同步每次都卡满预算。
    assert_eq!(
        mgr.session_count().await,
        0,
        "wedged 会话必须被驱逐（下次同步/查询自愈新会话）"
    );

    // 下一次 touch 自愈：spawn 新会话（wedged-after-open 对新进程同样生效
    // ——didOpen 小消息消费成功后再次 wedged，但小消息写总能完成）。
    mgr.touch_file(&go).await.unwrap();
    wait_docs_seen(dir.path(), 2).await;
    assert_eq!(mgr.session_count().await, 1, "下一次同步应自愈到新会话");
    let _ = mgr.shutdown_all().await;
}

/// 持续推送（60ms 一条、永不安静）：quiet 永不满足 → max 兜底返回；推送
/// 编号 > 1 证明持续读取并整表覆盖（不是拿到第一条就收工）。
#[tokio::test]
async fn c2_wait_for_diagnostics_max_caps_endless_pusher() {
    let (dir, _path) = plant_fake_gopls("diag-repeat");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let go = dir.path().join("main.go");

    mgr.touch_file(&go).await.unwrap();
    let t0 = std::time::Instant::now();
    let diags = mgr.wait_for_diagnostics(&go, 150, 800).await;
    let elapsed = t0.elapsed();
    assert!(!diags.is_empty());
    let n: u32 = diags[0]
        .message
        .trim_start_matches("diag push #")
        .parse()
        .unwrap();
    assert!(
        n >= 3,
        "应读到多条推送的末条（整表覆盖语义），got #{n} (elapsed {elapsed:?})"
    );
    // max 兜底：持续推送下不会因安静提前结束（下限留足调度裕量）。
    assert!(
        elapsed >= Duration::from_millis(200),
        "持续推送下应被 max=800ms 兜底而非提前返回，实际 {elapsed:?}"
    );
    let _ = mgr.shutdown_all().await;
}

/// 请求途中（响应之前）到达的推送也被缓存——request() 读循环的
/// Notification 臂，不经过 wait_for_diagnostics 就能查到。
/// fake 服务器覆盖 rename + code_actions 全链路（无 rust-analyzer 的
/// 环境/CI 也能跑）：WorkspaceEdit 解析 → 磁盘应用 → errors 路径（canned
/// 响应里第二个文件不存在）→ 磁盘未动；codeAction 列表解析。
#[tokio::test]
async fn c7_fake_server_rename_and_code_action() {
    let (dir, _path) = plant_fake_gopls("rename-fix");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let main = dir.path().join("main.go");
    std::fs::write(&main, "ab cd\nef\n").unwrap();
    // 先 didOpen（fake 服务器靠它记住 uri 作为 changes 键）。
    mgr.touch_file(&main).await.unwrap();

    let outcome = mgr.rename(&main, 0, 0, "zz").await.unwrap();
    assert_eq!(outcome.files.len(), 1, "{:?}", outcome.errors);
    assert_eq!(outcome.files[0].edit_count, 2);
    assert_eq!(outcome.files[0].new_text, "zz cd\nzz\n");
    // canned 响应里的 other.go 不在磁盘 → errors 如实上报，不拖垮主文件。
    assert_eq!(outcome.errors.len(), 1);
    assert!(
        outcome.errors[0].contains("other.go"),
        "{:?}",
        outcome.errors
    );
    // manager::rename 不落盘。
    assert_eq!(std::fs::read_to_string(&main).unwrap(), "ab cd\nef\n");

    let actions = mgr.code_actions(&main, 0, 0).await.unwrap();
    assert_eq!(actions.len(), 2);
    assert_eq!(actions[0].title, "fake fix");
    assert!(actions[0].is_preferred);
    assert!(actions[0].has_edit);
    assert_eq!(actions[1].title, "no-edit command");
    assert!(!actions[1].has_edit);
    let _ = mgr.shutdown_all().await;
}

#[tokio::test]
async fn c2_pushes_during_requests_are_cached_too() {
    let (dir, _path) = plant_fake_gopls("diag-on-hover");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let go = dir.path().join("main.go");

    // 先 touch 让服务器知道文档（推送回显真实 uri）。
    mgr.touch_file(&go).await.unwrap();
    let hover = mgr.query(LspOp::Hover, &go, 0, 0).await.unwrap();
    assert!(hover.contains("fake_hover_value"), "{hover}");

    let diags = mgr.diagnostics_for(&go).await;
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert!(diags[0].message.starts_with("diag push #"), "{diags:?}");
    let _ = mgr.shutdown_all().await;
}

// ===========================================================================
// 补测（devtool-upgrade）：写型 op 入口守卫 + 活体 rename
// ===========================================================================

/// query() 的写型守卫：Rename/CodeAction 必须走专用入口，不许从格式化
/// 捷径溜过去。守卫在任何 spawn/IO 之前——无需服务器即可测。
#[tokio::test]
async fn c7_query_rejects_write_ops() {
    let mgr = LspManager::new(None, None);
    let err = mgr
        .query(LspOp::Rename, Path::new("whatever.rs"), 0, 0)
        .await
        .unwrap_err();
    assert!(err.contains("dedicated manager entry"), "{err}");
    let err = mgr
        .query(LspOp::CodeAction, Path::new("whatever.rs"), 0, 0)
        .await
        .unwrap_err();
    assert!(err.contains("dedicated manager entry"), "{err}");
}

/// rename 的空名守卫在任何服务器交互之前。
#[tokio::test]
async fn c7_rename_rejects_empty_name_before_server() {
    let mgr = LspManager::new(None, None);
    let err = mgr
        .rename(Path::new("whatever.rs"), 0, 0, "   ")
        .await
        .unwrap_err();
    assert!(err.contains("empty"), "{err}");
}

/// 活体验收：真实 rust-analyzer 对 fixture 符号 rename → WorkspaceEdit
/// 解析 → 逐位置应用后新全文恰好两处改名（定义 + 引用），且**不落盘**
/// （manager 只算不写，落盘是 lsp_tool 过安全闸后的职责）。
#[tokio::test]
async fn rust_analyzer_rename_computes_new_text_without_writing() {
    if !registry::server_available(Lang::Rust) {
        eprintln!("SKIP: rust-analyzer not installed — live LSP rename acceptance not run");
        return;
    }
    let _live = live_lock().await;
    let dir = fixture_repo();
    let lib = dir.path().join("src/lib.rs");
    let before = std::fs::read_to_string(&lib).unwrap();

    let mgr = LspManager::new(
        Some(Duration::from_secs(60)),
        Some(Duration::from_secs(600)),
    );

    // 冷启动 retry：索引完成前 rename 返回 null（我们的 "no edits" 错误）
    // 或瞬态取消；transport 死亡同样重试。其余错误直接失败。
    let mut outcome: Result<RenameOutcome, String> = Err("retry loop did not run".into());
    for _ in 0..30 {
        match mgr.rename(&lib, 10, 13, "fixture_answer_renamed").await {
            Ok(o) => {
                outcome = Ok(o);
                break;
            }
            Err(e) => {
                // 冷启动瞬态家族：VFS 未装载 fixture（"file not found"，
                // -32603）；索引未完成时位置未解析（"No references found
                // at position"，-32602）。
                let retryable = e.contains("no edits")
                    || e.contains("closed")
                    || e.contains("kept cancelling")
                    || e.contains("file not found")
                    || e.contains("No references found at position");
                outcome = Err(e);
                if !retryable {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
    let outcome = match outcome {
        Ok(o) => o,
        Err(e) if server_env_unusable(&format!("ERR: {e}")) => {
            eprintln!("SKIP: rust-analyzer spawned but unusable on this machine ({e})");
            let _ = mgr.shutdown_all().await;
            return;
        }
        Err(e) => panic!("rename failed: {e}"),
    };

    assert_eq!(outcome.errors.len(), 0, "{:?}", outcome.errors);
    assert_eq!(outcome.files.len(), 1, "single fixture file expected");
    let f = &outcome.files[0];
    assert!(f.path.ends_with("lib.rs"), "{}", f.path);
    assert_eq!(f.edit_count, 2, "definition + call site");
    assert_eq!(
        f.new_text.matches("fixture_answer_renamed").count(),
        2,
        "both occurrences renamed: {}",
        f.new_text
    );
    assert!(
        !f.new_text.contains("fn fixture_answer()"),
        "old definition must be gone"
    );
    // manager 不落盘（安全闸在更上层）。
    assert_eq!(
        std::fs::read_to_string(&lib).unwrap(),
        before,
        "manager::rename must not write to disk"
    );
    let _ = mgr.shutdown_all().await;
}

// ---------------------------------------------------------------------------
// BUG-20261114-047：文档同步出站体积闸（didOpen/didChange/rename 防巨型
// 文件灌出——读入 + JSON Value + encode 约 3-4× 文件体积的瞬时 RSS 倍增，
// 与入站 MAX_LSP_MESSAGE_BYTES 同族的不对称面）。
// ---------------------------------------------------------------------------

/// touch_file 指向超帽文件（21MiB > 20MB 帽）：读盘前 metadata 闸诚实 Err，
/// 绝不 spawn 会话。旧码会把 21MiB 读入并下发 didOpen（红证）。
#[tokio::test]
async fn bug_20261114_047_touch_file_over_cap_skips_without_spawn() {
    let (dir, _path) = plant_fake_gopls("default");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let big = dir.path().join("big.go");
    std::fs::write(&big, vec![b'a'; 21 * 1024 * 1024]).unwrap();

    let err = mgr.touch_file(&big).await.unwrap_err();
    assert!(err.contains("exceeds LSP doc sync cap"), "{err}");
    assert_eq!(
        mgr.session_count().await,
        0,
        "超帽文件必须在 spawn 之前被拒绝"
    );
    assert!(read_docs_seen(dir.path()).is_empty(), "无 didOpen 下发");
    let _ = mgr.shutdown_all().await;
}

/// notify_change 直传超帽文本：诚实 Err、不 spawn、不下发（text_override
/// 路径兜底闸——rename 链上游已逐文件闸过，此处防未来调用方绕行）。
#[tokio::test]
async fn bug_20261114_047_notify_change_over_cap_honest_error() {
    let (dir, _path) = plant_fake_gopls("default");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let go = dir.path().join("main.go");

    let huge = "a".repeat(21 * 1024 * 1024);
    let err = mgr.notify_change(&go, &huge).await.unwrap_err();
    assert!(err.contains("exceeds LSP doc sync cap"), "{err}");
    assert_eq!(mgr.session_count().await, 0);
    assert!(read_docs_seen(dir.path()).is_empty());
    let _ = mgr.shutdown_all().await;
}

/// rename 返回的 WorkspaceEdit 含超帽文件：该文件诚实进 errors（不读入），
/// 其余文件照常应用。旧码会把 21MiB 全量读入内存（红证）。
#[tokio::test]
async fn bug_20261114_047_rename_over_cap_file_goes_to_errors() {
    let (dir, _path) = plant_fake_gopls("rename-bigfile");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let go = dir.path().join("main.go");
    std::fs::write(&go, "ab main\n\nfunc main() {}\n").unwrap();
    let big = dir.path().join("main.go.big");
    std::fs::write(&big, vec![b'a'; 21 * 1024 * 1024]).unwrap();

    let outcome = mgr.rename(&go, 0, 0, "zz").await.unwrap();
    assert_eq!(outcome.errors.len(), 1, "{:?}", outcome.errors);
    assert!(
        outcome.errors[0].contains("exceeds LSP doc sync cap"),
        "{:?}",
        outcome.errors
    );
    assert!(
        outcome.errors[0].contains("main.go.big"),
        "{:?}",
        outcome.errors
    );
    assert_eq!(
        outcome.files.len(),
        1,
        "小文件照常应用: {:?}",
        outcome.files
    );
    assert!(
        outcome.files[0].path.ends_with("main.go"),
        "{}",
        outcome.files[0].path
    );
    assert_eq!(outcome.files[0].new_text, "zz main\n\nfunc main() {}\n");
    let _ = mgr.shutdown_all().await;
}

// ---------------------------------------------------------------------------
// BUG-20261211-013：shutdown_all 撞上 in-flight request（inner 锁被占）时，
// close_session 的 try_lock 失败臂不得只依赖 kill_on_drop——它只回收直接
// 子进程（cmd shim），shim-wrapped 服务器（python 孙进程）会孤儿化持有宿
// 主管道（同文件 kill_tree 文档注释自述的失败模式；recovery 路径 4 处都
// 强制 tree-kill，本臂是漏网站点）。修复 = 失败臂 spawn detached task 等
// 锁后 tree-kill。红：guard 释放后 python 孤儿存活；绿：树杀收网。
// Windows 形态测试（.cmd shim 结构 + PID 存在性断言）；POSIX shim 用 exec
// 同 PID 无孙进程面，本臂修复代码跨平台无害。
// ---------------------------------------------------------------------------

/// 查某 PID 的直接子进程 PID（Get-CimInstance；握手已完成必然已起）。
#[cfg(windows)]
fn windows_child_pid(parent: u32) -> Option<u32> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            &format!(
                "(Get-CimInstance Win32_Process -Filter 'ParentProcessId={parent}').ProcessId"
            ),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()?
        .trim()
        .parse()
        .ok()
}

/// 轮询等待某 PID 消失（tasklist /FI 精确过滤；查询失败保守视为仍在）。
/// async sleep 让出调度——同步 sleep 会把 current_thread runtime 饿死，
/// detached tree-kill task 永远得不到执行窗口（首版实测踩中）。
#[cfg(windows)]
async fn wait_pid_gone(pid: u32, budget: Duration) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let start = std::time::Instant::now();
    while start.elapsed() < budget {
        let alive = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map(|o| {
                let s = String::from_utf8_lossy(&o.stdout);
                // CSV 形态 "python.exe","12345",...；INFO 头 = PID 不存在。
                s.contains(&format!("\"{pid}\""))
            })
            .unwrap_or(true);
        if !alive {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    false
}

// multi_thread 双 worker：detached tree-kill task 必须与测试轮询并行调度
// （current_thread 下两者串行互等）。
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_all_during_inflight_request_still_tree_kills_grandchild() {
    let (dir, _path) = plant_fake_gopls("default");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let go = dir.path().join("main.go");
    mgr.query(LspOp::Hover, &go, 0, 0).await.unwrap();

    let session = mgr.sessions.lock().await.values().next().unwrap().clone();
    let shim_pid = session.inner.lock().await.child.id().expect("shim pid");
    let py_pid = windows_child_pid(shim_pid).expect("python grandchild pid");

    // 占住 inner 锁 = 模拟 in-flight request（真实场景：agent loop 查询
    // 在飞时 gateway teardown 调 shutdown_all）。
    let guard = session.inner.lock().await;
    // close_session：shutdown request 排队 5s 超时（拿不到锁）→ try_lock
    // 失败 → 修复臂 detached task 入场。
    let closed = mgr.shutdown_all().await;
    assert_eq!(closed, 1);
    assert_eq!(
        mgr.session_count().await,
        0,
        "session must be evicted from the table"
    );
    drop(guard); // 释放锁 → detached task 拿锁 tree-kill

    assert!(
        wait_pid_gone(py_pid, Duration::from_secs(10)).await,
        "grandchild python (pid {py_pid}) must be tree-killed after the in-flight guard drops"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261227-060：kill_tree_or_defer 两态回归锁——快路（无争用）立即树
// 杀；争用面（in-flight request 持 inner 锁）调用立即返回且延迟臂在放锁
// 后收网。旧形态（恢复路径 4 处裸 try_lock 争用静默跳过）在放锁后永不杀
// ——最后一段断言对其翻红。Windows 形态测试（.cmd shim 结构 + 孙进程
// PID 存在性断言）；POSIX shim 用 exec 同 PID 无孙进程面，修复代码跨平台
// 无害（kill_tree 注释自述 process group 使直接杀足够）。
// ---------------------------------------------------------------------------

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kill_tree_or_defer_fast_path_and_contended_deferred_both_tree_kill() {
    // —— 状态 1：快路（无争用）→ 立即树杀，孙进程收网 ——
    let (dir, _path) = plant_fake_gopls("default");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let go = dir.path().join("main.go");
    mgr.query(LspOp::Hover, &go, 0, 0).await.unwrap();
    let s1 = mgr.sessions.lock().await.values().next().unwrap().clone();
    let shim1 = s1.inner.lock().await.child.id().expect("shim pid");
    let py1 = windows_child_pid(shim1).expect("python grandchild pid");
    kill_tree_or_defer(&s1).await;
    assert!(
        wait_pid_gone(py1, Duration::from_secs(10)).await,
        "fast path must tree-kill immediately (grandchild {py1})"
    );

    // —— 状态 2：争用面（BUG-20261227-060 本体）——
    // guard 持锁 = 模拟 in-flight request。争用调用必须不阻塞（延迟臂入
    // 场即返回），且持锁窗口内树必须仍活（延迟臂没抢跑）。
    let mgr2 = LspManager::new(Some(Duration::from_secs(30)), None);
    mgr2.query(LspOp::Hover, &go, 0, 0).await.unwrap();
    let s2 = mgr2.sessions.lock().await.values().next().unwrap().clone();
    let shim2 = s2.inner.lock().await.child.id().expect("shim pid");
    let py2 = windows_child_pid(shim2).expect("python grandchild pid");
    let guard = s2.inner.lock().await;
    kill_tree_or_defer(&s2).await;
    assert!(
        !wait_pid_gone(py2, Duration::from_millis(400)).await,
        "contended call must defer: the tree stays alive while the guard is held"
    );
    drop(guard); // 放锁 → 延迟臂拿锁 tree-kill
    assert!(
        wait_pid_gone(py2, Duration::from_secs(10)).await,
        "deferred arm must tree-kill after the guard drops (grandchild {py2})"
    );

    let _ = mgr.shutdown_all().await;
    let _ = mgr2.shutdown_all().await;
}

// ===========================================================================
// 批次 4（统一围栏 / LSP 多根）：查询前 didOpen（H-OPEN 根修）+ 多根单
// 会话 + folder 注册表（去重 / 动态补发 / 声明形态按服务器分化）
// ===========================================================================

/// 两个 sibling 项目根的测试布局：`<dir>/a`、`<dir>/b` 各自带 go.mod +
/// main.go（find_root 命中各自子目录，互不覆盖）。
fn plant_two_roots(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let a = dir.join("a");
    let b = dir.join("b");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(a.join("go.mod"), "module fa\n\ngo 1.25\n").unwrap();
    std::fs::write(a.join("main.go"), "package a\n\nfunc main() {}\n").unwrap();
    std::fs::write(b.join("go.mod"), "module fb\n\ngo 1.25\n").unwrap();
    std::fs::write(b.join("main.go"), "package b\n\nfunc main() {}\n").unwrap();
    (a, b)
}

/// 读 fake server 记录的 initialize params（echo-init 模式）。
fn read_init_seen(dir: &Path) -> Vec<serde_json::Value> {
    let Ok(c) = std::fs::read_to_string(dir.join("init_seen.jsonl")) else {
        return vec![];
    };
    c.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("fake server writes one JSON object per line"))
        .collect()
}

/// 读 fake server 收到的 didChangeWorkspaceFolders 通知（folders-log 模式）。
fn read_folders_seen(dir: &Path) -> Vec<serde_json::Value> {
    let Ok(c) = std::fs::read_to_string(dir.join("folders_seen.jsonl")) else {
        return vec![];
    };
    c.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("fake server writes one JSON object per line"))
        .collect()
}

/// H-OPEN 根修：查询路径必须先 didOpen。needs-open fake 模式对未打开
/// 文档的 hover 报 "doc never opened"——ensure_open 前置让查询直接成功；
/// 旧实现（查询无 didOpen）此测试红。空注册集回落（ensure_folder_for
/// 现场注册 find_root 结果）同链覆盖。
#[tokio::test]
async fn query_path_opens_doc_before_hover() {
    let (dir, _path) = plant_fake_gopls("needs-open");
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    let go = dir.path().join("main.go");
    let out = mgr.query(LspOp::Hover, &go, 0, 0).await.unwrap();
    assert!(out.contains("fake_hover_value"), "hover: {out}");
    let seen = wait_docs_seen(dir.path(), 1).await;
    assert_eq!(seen[0]["method"], "textDocument/didOpen", "{seen:?}");
    let _ = mgr.shutdown_all().await;
}

/// echo-init：多根注册下 initialize 必须全量下发 workspaceFolders +
/// workspace.configuration + 规范对象形态（Go=gopls 非 Rust 臂）。
#[tokio::test]
async fn init_caps_echo_multi_folder_object_form() {
    let (dir, _path) = plant_fake_gopls("echo-init");
    let (a, b) = plant_two_roots(dir.path());
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    mgr.register_folders(&[a.clone(), b.clone()]);
    mgr.query(LspOp::Hover, &a.join("main.go"), 0, 0)
        .await
        .unwrap();
    let lines = read_init_seen(dir.path());
    assert_eq!(lines.len(), 1, "{lines:?}");
    let p = &lines[0]["params"];
    let folders = p["workspaceFolders"]
        .as_array()
        .expect("workspaceFolders array");
    assert_eq!(folders.len(), 2, "workspaceFolders 必须全量下发: {p}");
    assert_eq!(
        p["rootUri"],
        serde_json::Value::String(proto::path_to_uri(&a)),
        "rootUri=注册集首根: {p}"
    );
    assert_eq!(
        p["capabilities"]["workspace"]["configuration"],
        serde_json::Value::Bool(true),
        "必须声明 workspace.configuration: {p}"
    );
    assert_eq!(
        p["capabilities"]["workspace"]["workspaceFolders"]["supported"],
        serde_json::Value::Bool(true),
        "非 Rust 臂 = 规范对象形态: {p}"
    );
    let uris: Vec<&str> = folders
        .iter()
        .map(|v| v["uri"].as_str().expect("uri string"))
        .collect();
    assert!(
        uris.contains(&proto::path_to_uri(&a).as_str())
            && uris.contains(&proto::path_to_uri(&b).as_str()),
        "两根 uri 都必须在场: {uris:?}"
    );
    let _ = mgr.shutdown_all().await;
}

/// init params 形态单测（[`super::build_init_params`] 纯函数）：Rust =
/// workspaceFolders **布尔**形态（本机 RA 1.95.0 实证：规范对象 initialize
/// 即炸）；Go = 规范对象形态。多根全量下发 + rootUri=首根 + configuration
/// 声明同点覆盖。假服务器方案已废弃——fake RA 的 PATH 植入会与真 RA 测试
/// （four_ops/idle/rename/live）并发撞车（实录：真 RA 测试解析到 fake 的
/// canned 响应假红）。
#[test]
fn init_params_rust_declares_bool_workspace_folders_go_declares_object() {
    let a = std::path::PathBuf::from("Z:/iroot-a");
    let b = std::path::PathBuf::from("Z:/iroot-b");
    let ra = super::build_init_params(Lang::Rust, &[a.clone(), b.clone()]);
    assert_eq!(
        ra["capabilities"]["workspace"]["workspaceFolders"],
        serde_json::Value::Bool(true),
        "Rust 臂 = 布尔形态（RA 反序列化实证）"
    );
    let go = super::build_init_params(Lang::Go, &[a.clone(), b.clone()]);
    assert_eq!(
        go["capabilities"]["workspace"]["workspaceFolders"]["supported"],
        serde_json::Value::Bool(true),
        "Go 臂 = 规范对象形态"
    );
    for p in [&ra, &go] {
        assert_eq!(
            p["capabilities"]["workspace"]["configuration"],
            serde_json::Value::Bool(true),
            "必须声明 workspace.configuration: {p}"
        );
        let folders = p["workspaceFolders"]
            .as_array()
            .expect("workspaceFolders array");
        assert_eq!(folders.len(), 2, "workspaceFolders 全量下发: {p}");
        assert_eq!(
            p["rootUri"],
            serde_json::Value::String(proto::path_to_uri(&a)),
            "rootUri=注册集首根: {p}"
        );
    }
}

/// 多根单会话：同语言两根两文件 → session_count==1（旧 (Lang,root) 键
/// 形态下=2，重构红转绿）。
#[tokio::test]
async fn same_lang_two_roots_share_single_session() {
    let (dir, _path) = plant_fake_gopls("default");
    let (a, b) = plant_two_roots(dir.path());
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    mgr.register_folders(&[a.clone(), b.clone()]);
    mgr.query(LspOp::Hover, &a.join("main.go"), 0, 0)
        .await
        .unwrap();
    mgr.query(LspOp::Hover, &b.join("main.go"), 0, 0)
        .await
        .unwrap();
    assert_eq!(mgr.session_count().await, 1, "跨根同语言共享单会话");
    let _ = mgr.shutdown_all().await;
}

/// 动态补根：活会话查询到注册集未覆盖的新根 → 注册 + 向活会话补发
/// didChangeWorkspaceFolders add（folders_seen.jsonl 断言）。
#[tokio::test]
async fn dynamic_folder_add_reaches_live_session() {
    let (dir, _path) = plant_fake_gopls("folders-log");
    let (a, b) = plant_two_roots(dir.path());
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    // 首查：注册集空 → find_root 现场注册 a → spawn（空注册集回落同链）。
    mgr.query(LspOp::Hover, &a.join("main.go"), 0, 0)
        .await
        .unwrap();
    assert_eq!(mgr.session_count().await, 1);
    // 次查新根 b：未覆盖 → 注册 + 活会话补发 add。
    mgr.query(LspOp::Hover, &b.join("main.go"), 0, 0)
        .await
        .unwrap();
    for _ in 0..50 {
        if !read_folders_seen(dir.path()).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let seen = read_folders_seen(dir.path());
    assert_eq!(seen.len(), 1, "恰一次 add 补发: {seen:?}");
    assert_eq!(
        seen[0]["event"]["added"][0]["uri"],
        serde_json::Value::String(proto::path_to_uri(&b)),
        "补发的就是新根 b: {seen:?}"
    );
    assert_eq!(mgr.session_count().await, 1, "补根不换会话");
    let _ = mgr.shutdown_all().await;
}

/// register_folders 去重保序：重复根只注册一次，先到先序；返回值 =
/// **本次新增**根（重复跳过）。
#[test]
fn register_folders_dedupes_and_preserves_order() {
    let mgr = LspManager::new(Some(Duration::from_secs(5)), Some(Duration::from_secs(60)));
    let x = std::path::PathBuf::from("Z:/dedup-x");
    let y = std::path::PathBuf::from("Z:/dedup-y");
    let added = mgr.register_folders(&[x.clone(), y.clone(), x.clone()]);
    assert_eq!(added, vec![x.clone(), y.clone()], "返回本次新增根");
    assert_eq!(mgr.registered_folders(), vec![x.clone(), y.clone()]);
    let again = mgr.register_folders(&[x.clone(), y.clone()]);
    assert!(again.is_empty(), "已注册根不重复返回: {again:?}");
}

/// 装配臂补发（2026-12-25 补发缺口修复）：会话已活后 register_folders
/// 新增根 + notify_folders_added → 活会话收到 add。此前纯注册表操作，
/// 装配期新增根（运行中 projects.create → 项目 loop 注册项目根）永远不
/// 送达，根敏感服务器（RA/gopls）按未知根降级作答。
#[tokio::test]
async fn assembly_register_after_live_session_notifies() {
    let (dir, _path) = plant_fake_gopls("folders-log");
    let (a, b) = plant_two_roots(dir.path());
    let mgr = LspManager::new(Some(Duration::from_secs(30)), None);
    // 首查：注册集空 → ensure_folder_for 现场注册 a → spawn（会话已活）。
    mgr.query(LspOp::Hover, &a.join("main.go"), 0, 0)
        .await
        .unwrap();
    assert_eq!(mgr.session_count().await, 1);
    // 装配臂：会话已活后新增根 b（模拟运行中建项目 loop 的注册时序）。
    let added = mgr.register_folders(std::slice::from_ref(&b));
    assert_eq!(added, vec![b.clone()], "返回本次新增根");
    mgr.notify_folders_added(&added).await;
    for _ in 0..50 {
        if !read_folders_seen(dir.path()).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let seen = read_folders_seen(dir.path());
    assert_eq!(seen.len(), 1, "恰一次 add 补发: {seen:?}");
    assert_eq!(
        seen[0]["event"]["added"][0]["uri"],
        serde_json::Value::String(proto::path_to_uri(&b)),
        "补发的就是装配新增根 b: {seen:?}"
    );
    // 幂等：重复注册同根 → added 空 → 补发空转（不发第二帧）。
    let again = mgr.register_folders(std::slice::from_ref(&b));
    assert!(again.is_empty(), "已注册根不重复返回: {again:?}");
    mgr.notify_folders_added(&again).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(read_folders_seen(dir.path()).len(), 1, "幂等空转不发帧");
    assert_eq!(mgr.session_count().await, 1);
    let _ = mgr.shutdown_all().await;
}

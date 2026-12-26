//! LSP session management: one session per language (multi-root workspace
//! folders), lazy idle reap, graceful shutdown.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

use crate::proto;
use crate::registry::{self, Lang};

/// 单条 LSP 消息 body 上限（read_message 的 `vec![0u8; len]` 直分配闸）。
/// Content-Length 来自子进程 stdout——崩溃/被替换的语言服务器宣告巨型
/// 长度会让分配直接失败 abort 进程。64 MiB 锚定 LSP 消息合理量级
/// （hover/completion/diagnostics 实测 KB~MB 级），超限按会话致命错误走
/// 既有 Err 链收口（读循环把 Err 视为会话结束）。
const MAX_LSP_MESSAGE_BYTES: usize = 64 * 1024 * 1024;

/// 单条 LSP 头行上限（read_message 头部循环的读闸）。与 body 侧
/// MAX_LSP_MESSAGE_BYTES 同一威胁模型：崩溃/被替换的语言服务器输出
/// 无换行/超长行时，无上界的行读会把字节无限累积进 String（gateway
/// OOM 面）。64 KiB 远大于任何合法头行（Content-Length/Content-Type
/// 均在百字节级）。
const MAX_LSP_HEADER_LINE_BYTES: usize = 64 * 1024;

/// 文档同步出站体积闸（BUG-20261114-047）：didOpen/didChange 把整个文件
/// 文本装进一帧下发——`read_to_string`(N) → json! Value(N) →
/// serde_json::to_vec(N) → encode 再拼一次，约 3-4× 文件体积的瞬时 RSS。
/// 诊断闭环/编辑路径可把 LSP 指向意外巨型文件（误配 dist bundle / 生成物
/// / 带源码扩展名的数据文件），无闸即 gateway OOM 面——与入站侧
/// MAX_LSP_MESSAGE_BYTES（64 MiB，防服务器灌入）同族，本闸防客户端灌出。
/// 帽值对齐 agent 工具面读侧内存闸家族（loop_tools `READ_FILE_MAX_BYTES`
/// = 20_000_000，BUG-20261110-041 先修：read_file/edit_file/multiedit/
/// grep 同语义全用此值）——本位点是该家族的漏网站点（工具面已全帽，
/// LSP 出站面漏帽）。20MB 锚定合法源文件量级的数十倍裕量，且低于入站
/// 64 MiB（方向自洽）。超限按各调用面既有语义诚实降级：sync_doc = Err
/// （诊断循环 best-effort 剔除该文件，编辑路径不受阻）；rename = 逐文件
/// errors 列表（其余文件照常）。
const MAX_LSP_DOC_SYNC_BYTES: u64 = 20_000_000;

/// The operations this crate exposes. Four are read-only queries; adds
/// the write-capable pair — `Rename` produces file edits that the CALLER
/// (the agent tool) must push through the security pipeline before any
/// disk write, and `CodeAction` lists quickfixes (apply stays out of
/// scope for now).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LspOp {
    Definition,
    References,
    Implementation,
    Hover,
    Rename,
    CodeAction,
}

impl LspOp {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "definition" => Some(LspOp::Definition),
            "references" => Some(LspOp::References),
            "implementation" => Some(LspOp::Implementation),
            "hover" => Some(LspOp::Hover),
            "rename" => Some(LspOp::Rename),
            "code_action" => Some(LspOp::CodeAction),
            _ => None,
        }
    }

    pub fn method(self) -> &'static str {
        match self {
            LspOp::Definition => "textDocument/definition",
            LspOp::References => "textDocument/references",
            LspOp::Implementation => "textDocument/implementation",
            LspOp::Hover => "textDocument/hover",
            LspOp::Rename => "textDocument/rename",
            LspOp::CodeAction => "textDocument/codeAction",
        }
    }
}

/// Owns one live server session. `Inner` is behind an async mutex so
/// requests to the same session serialize (LSP stdio is inherently
/// sequential from one client).
struct Session {
    /// Updated on every query; read by the idle sweep (std mutex — only
    /// ever held for a nanosecond copy).
    last_used: std::sync::Mutex<Instant>,
    inner: Mutex<Inner>,
    /// `textDocument/publishDiagnostics` 推送缓存（uri → 最近一次推送
    /// 的完整列表）。诊断是推送语义且每次推送都带该 uri 的**全量**列表，所以
    /// 直接整表替换。std Mutex（纳秒级 insert/remove，同 last_used 惯例）。
    diagnostics: std::sync::Mutex<HashMap<String, Vec<proto::Diagnostic>>>,
}

struct Inner {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
    /// 已 `didOpen` 的文档 uri → 已发送的最新 version。会话死亡/被
    /// reap 时随 Inner 一起消失——新会话对空集合，下一个 touch 自然重发
    /// didOpen（服务器状态与新会话一致）。
    open_docs: HashMap<String, i64>,
    /// 本会话累计从 stdout **消费**（离开 BufReader 缓冲、进入读 future
    /// 局部缓冲）的字节数——BUG-20261213-018：取消中断读的半消费检测锚
    /// （读 future 被超时取消时，其局部缓冲里的半行/半 body 随之丢弃）。
    consumed: u64,
}

/// [`Session::drain_pushes`] 的结束原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DrainEnd {
    /// quiet 窗静默收敛 / max 兜底——流边界完好，诊断快照照常可用。
    Converged,
    /// 读流出错（EOF=服务器死了 / 帧解析失败=流形态破坏，含读 future
    /// 被窗口超时取消留下的半消费字节族）——帧边界不可信。调用方必须
    /// 驱逐会话：与 request 路径的 [`is_session_poisoning`] 驱逐纪律同源
    /// （drain 路径此前漏了这一臂——毒化会话滞留表里，下一次查询撞上
    /// 流垃圾按 poisoning 响亮失败一次后才被那道臂自愈）。
    StreamUnusable,
}

impl Session {
    /// 把一次 publishDiagnostics 推送写入缓存（整表覆盖该 uri）。
    /// 键用 [`proto::uri_key`] 规范化——服务器回显的是它自己规范化后的
    /// URI 形态（rust-analyzer 的 url crate 会把 Windows 盘符小写），与
    /// 我们 didOpen 发射的字符串可能字面不同；双端都落 WHATWG 规范键后
    /// 精确匹配才成立（实机闭环验证根修）。
    fn record_diagnostics(&self, uri: &str, diags: Vec<proto::Diagnostic>) {
        let key = proto::uri_key(uri);
        self.diagnostics.lock().unwrap().insert(key, diags);
    }

    /// 某 uri 的当前诊断快照（无推送过 = 空）。查找键同
    /// [`Self::record_diagnostics`] 规范化。
    fn diagnostics_for_uri(&self, uri: &str) -> Vec<proto::Diagnostic> {
        let key = proto::uri_key(uri);
        self.diagnostics
            .lock()
            .unwrap()
            .get(&key)
            .cloned()
            .unwrap_or_default()
    }

    /// Send one request and wait for its response, answering server→client
    /// requests along the way (never-ignore policy — some servers block on
    /// `workspace/configuration`). Transient server-side invalidations
    /// (LSP -32800 RequestCancelled / -32801 ContentModified — e.g.
    /// rust-analyzer dropping in-flight queries when its VFS changes) are
    /// retried in place with a small backoff: the spec marks them safe to
    /// retry, and failing the query would just push the burden onto every
    /// caller.
    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        const TRANSIENT_RETRIES: usize = 5;
        let fut = async {
            for attempt in 0..=TRANSIENT_RETRIES {
                if attempt > 0 {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                let mut inner = self.inner.lock().await;
                let id = inner.next_id;
                inner.next_id += 1;
                let msg = proto::request(id, method, params.clone());
                write_message(&mut inner, &msg).await?;
                loop {
                    let incoming = read_message(&mut inner).await?;
                    match proto::classify(&incoming, id) {
                        proto::Incoming::Response(resp) => {
                            if let Some(err) = resp.get("error")
                                && !err.is_null()
                            {
                                if proto::is_transient_error(err) {
                                    // Re-send with a fresh id; on the
                                    // last attempt the `break` falls out
                                    // of the for-loop to the descriptive
                                    // "kept cancelling" error below (a
                                    // bare -32800 would tell the model
                                    // nothing about the retry budget).
                                    break;
                                }
                                return Err(format!("server error on {method}: {err}"));
                            }
                            return Ok(resp.get("result").cloned().unwrap_or(Value::Null));
                        }
                        proto::Incoming::ServerRequest { id, method } => {
                            let reply = proto::response_ok(
                                id,
                                proto::default_server_response(
                                    &method,
                                    incoming.get("params").unwrap_or(&Value::Null),
                                ),
                            );
                            write_message(&mut inner, &reply).await?;
                            // keep waiting for our own response
                        }
                        proto::Incoming::Notification { method } => {
                            // publishDiagnostics 推送进缓存（诊断是推送
                            // 语义，只有我们读 stdout 时才被消费）；其余
                            // progress/log 噪音照旧跳过。
                            if method == "textDocument/publishDiagnostics"
                                && let Some((uri, diags)) = proto::parse_publish_diagnostics(
                                    incoming.get("params").unwrap_or(&Value::Null),
                                )
                            {
                                self.record_diagnostics(&uri, diags);
                            }
                        }
                    }
                }
            }
            Err(format!(
                "server kept cancelling {method} (RequestCancelled/ContentModified) after {TRANSIENT_RETRIES} retries"
            ))
        };
        tokio::time::timeout(timeout, fut)
            .await
            .map_err(|_| format!("LSP request {method} timed out after {timeout:?}"))?
    }

    /// 不发送任何请求，纯读服务器主动推送。publishDiagnostics 是推送
    /// 语义——只有当我们读 stdout 时才会被消费；编辑后服务器异步推（可能
    /// 连推多轮增量收敛），这里读到一条消息就把 quiet 窗口重新计时，连续
    /// `quiet` 无消息（≈ 编辑器的 debounce 收敛）或总时长到 `max` 兜底即
    /// 返回。途中的 server→client 请求照 never-ignore 政策回应（有的服务
    /// 器会阻塞等回复）；读流出错（服务器死了）同样终止——不会再有推送，
    /// 且以 [`DrainEnd::StreamUnusable`] 上抛由调用方驱逐会话。
    ///
    /// 实机验证修出的冷启动缺口：**首条非空
    /// publishDiagnostics 到达前** quiet 收敛不生效——（a）冷启动服务器
    /// （rust-analyzer 首析秒级）在 quiet 窗口内推不出任何东西，旧的
    /// 「单窗零消息即返回」把首推判成「已收敛」漏掉；（b）rust-analyzer
    /// 工作区加载完成时**先推一条空数组**（清屏语义），随后几秒才推真
    /// 诊断——若空推送也算「见过」，一个 progress 间隙的 150ms 静默就
    /// 会在真诊断之前提前返回空。故只有**非空**推送解锁 quiet 收敛：
    /// 错误文件（热服务器）非空推送毫秒级到达照常快收敛；干净文件/
    /// 清屏推送等满 `max` 兜底返回空——等价结果（无错可报），代价是
    /// `max` 时长的等待税（默认 2000ms，可配）。LSP 规范要求服务器
    /// 分析完推送（哪怕空数组），等待始终有界。
    async fn drain_pushes(&self, quiet: Duration, max: Duration) -> DrainEnd {
        let start = Instant::now();
        let mut saw_nonempty_push = false;
        loop {
            if start.elapsed() >= max {
                return DrainEnd::Converged;
            }
            let remaining = max.saturating_sub(start.elapsed());
            let window = quiet.min(remaining);
            // BUG-20261213-018：窗口超时可能落在读消息**中途**——头行半截/
            // 半 body 已离开 BufReader、随被取消的读 future 一起丢弃，流
            // 边界同样不可信。以 consumed 前后差检测：读被打断时只要有
            // 字节被消费 = 失步（完整消息读完后的解析是同步段，不会挂起
            // 在 Pending 上）。
            let (got, partial) = {
                let mut inner = self.inner.lock().await;
                let before = inner.consumed;
                let got = tokio::time::timeout(window, read_message(&mut inner)).await;
                (got, inner.consumed != before)
            };
            match got {
                Ok(Ok(msg)) => match proto::classify(&msg, -1) {
                    proto::Incoming::ServerRequest { id, method } => {
                        let mut inner = self.inner.lock().await;
                        let _ = write_message(
                            &mut inner,
                            &proto::response_ok(
                                id,
                                proto::default_server_response(
                                    &method,
                                    msg.get("params").unwrap_or(&Value::Null),
                                ),
                            ),
                        )
                        .await;
                    }
                    proto::Incoming::Notification { method } => {
                        if method == "textDocument/publishDiagnostics"
                            && let Some((uri, diags)) = proto::parse_publish_diagnostics(
                                msg.get("params").unwrap_or(&Value::Null),
                            )
                        {
                            // 空推送=清屏语义，不解锁收敛（见函数注释 b）。
                            let nonempty = !diags.is_empty();
                            self.record_diagnostics(&uri, diags);
                            if nonempty {
                                saw_nonempty_push = true;
                            }
                        }
                    }
                    // 别的（陈旧 id 的响应）——忽略。
                    proto::Incoming::Response(_) => {}
                },
                // 读流出错（EOF / 帧解析失败，含半消费字节族）——帧边界
                // 不可信，按 [`DrainEnd::StreamUnusable`] 上抛由调用方
                // 驱逐（与 request 路径 poisoning 臂同纪律）。
                Ok(Err(_)) => return DrainEnd::StreamUnusable,
                // BUG-20261213-018：超时打断在读中途（有字节已被消费后
                // 丢弃）= 失步，同 StreamUnusable 纪律驱逐。
                Err(_) if partial => return DrainEnd::StreamUnusable,
                // 非空推送未到 → 继续等（冷启动/清屏后待真诊断，max 兜底；
                // timeout 已耗掉整窗，continue 无自旋）。
                Err(_) if !saw_nonempty_push => {}
                // quiet 窗口内没有消息（已收敛）。
                Err(_) => return DrainEnd::Converged,
            }
        }
    }
}

async fn write_message(inner: &mut Inner, msg: &Value) -> Result<(), String> {
    inner
        .stdin
        .write_all(&proto::encode(msg))
        .await
        .map_err(|e| format!("write to server stdin failed: {e}"))?;
    inner
        .stdin
        .flush()
        .await
        .map_err(|e| format!("flush to server stdin failed: {e}"))
}

/// Read one `\n`-terminated header line with a hard cap on its length.
/// `read_line` can't be capped — it accumulates unboundedly before
/// returning — so this scans the BufReader manually via `fill_buf`.
/// Return shape matches `read_line`: the full line including `\n`
/// (callers trim `\r\n` themselves). EOF with nothing buffered is a clean
/// end-of-stream; EOF mid-line is the same transport family (the stream
/// ended before the header block did). `consumed` 累加本次离开 BufReader
/// 的字节数（取消中断检测锚，见 [`Inner::consumed`]）。
async fn read_header_line(
    reader: &mut BufReader<ChildStdout>,
    consumed: &mut u64,
) -> Result<String, String> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let available = reader
            .fill_buf()
            .await
            .map_err(|e| format!("read header line failed: {e}"))?;
        if available.is_empty() {
            return if buf.is_empty() {
                Err("server closed the stream".to_string())
            } else {
                Err("server closed the stream mid-header-line".to_string())
            };
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            buf.extend_from_slice(&available[..=pos]);
            let len = buf.len();
            reader.consume(pos + 1);
            *consumed += (pos + 1) as u64;
            if len > MAX_LSP_HEADER_LINE_BYTES {
                return Err(format!(
                    "header line {len} bytes exceeds cap {MAX_LSP_HEADER_LINE_BYTES}"
                ));
            }
            return Ok(String::from_utf8_lossy(&buf).into_owned());
        }
        let n = available.len();
        buf.extend_from_slice(available);
        reader.consume(n);
        *consumed += n as u64;
        if buf.len() > MAX_LSP_HEADER_LINE_BYTES {
            return Err(format!(
                "header line {} bytes exceeds cap {MAX_LSP_HEADER_LINE_BYTES} (no newline)",
                buf.len()
            ));
        }
    }
}

/// Read one framed message straight off the BufReader (line-oriented
/// headers then an exact-length body).
async fn read_message(inner: &mut Inner) -> Result<Value, String> {
    // Headers.
    let mut content_length: Option<usize> = None;
    loop {
        let line = read_header_line(&mut inner.stdout, &mut inner.consumed).await?;
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break; // end of headers
        }
        if let Some((name, value)) = trimmed.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            content_length = Some(
                value
                    .trim()
                    .parse::<usize>()
                    .map_err(|e| format!("bad Content-Length {value:?}: {e}"))?,
            );
        }
    }
    let len = content_length.ok_or("message without Content-Length header")?;
    if len > MAX_LSP_MESSAGE_BYTES {
        return Err(format!(
            "Content-Length {len} exceeds cap {MAX_LSP_MESSAGE_BYTES}"
        ));
    }
    // 分块读 + 逐块记入 consumed（不用 read_exact：它被取消时局部 body
    // 缓冲里的已读字节随 future 丢弃而外部无从得知——BUG-20261213-018
    // 的半消费检测需要精确进度）。
    let mut body = vec![0u8; len];
    let mut filled = 0usize;
    while filled < len {
        let n = inner
            .stdout
            .read(&mut body[filled..])
            .await
            .map_err(|e| format!("read body failed: {e}"))?;
        if n == 0 {
            return Err(format!(
                "read body failed: server closed the stream mid-body ({filled}/{len} bytes)"
            ));
        }
        filled += n;
        inner.consumed += n as u64;
    }
    serde_json::from_slice(&body).map_err(|e| format!("bad JSON body: {e}"))
}

/// The public entry point. One instance per process is intended (the agent
/// tool holds one). Sessions are per language (2026-12-25 多根单会话化：
/// 键从 (lang, root) 收窄为 lang——跨 loop/跨项目共享一台服务器进程，跨
/// 根语义由 workspaceFolders 承载；爆炸半径从单根变单语言是刻意取舍，
/// poisoning 驱逐 + respawn 自愈纪律不变）。
pub struct LspManager {
    sessions: Mutex<HashMap<Lang, Arc<Session>>>,
    /// 工作区文件夹注册表（用户根供给面）：spawn 时全量下发为
    /// workspaceFolders（rootUri=首根、cwd=首根）；查询文件的项目根不在
    /// 集内时经 [`Self::ensure_folder_for`] 动态追加（didChangeWorkspace
    /// Folders，只加不减 v1）。装配期经 [`Self::register_folders`] 注入
    /// 用户根（主工作区/项目根 + workspace_extra_dirs 同源——不用
    /// WorkspaceBoundary::extra_roots，混 Bot 域内部根）。空集回落
    /// find_root（测试/独立 runner 形态）。
    folders: std::sync::RwLock<Vec<PathBuf>>,
    request_timeout: Duration,
    idle_after: Duration,
}

impl LspManager {
    /// `request_timeout`: per LSP request budget (default 120s — a first
    /// query on a big repo waits behind server indexing).
    /// `idle_after`: session idle threshold for the lazy sweep (default
    /// 600s).
    pub fn new(request_timeout: Option<Duration>, idle_after: Option<Duration>) -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            folders: std::sync::RwLock::new(Vec::new()),
            request_timeout: request_timeout.unwrap_or(Duration::from_secs(120)),
            idle_after: idle_after.unwrap_or(Duration::from_secs(600)),
        }
    }

    /// 装配期注册工作区文件夹（用户根供给面）：主 loop=主工作区根；项目
    /// loop=项目根 + 用户 extra_dirs。去重保序；返回**本次新增**根（空 =
    /// 全部已注册过，如项目 loop 重建重注册）。
    ///
    /// 新增根对活会话的可见性由调用方决定（本函数纯注册表操作零 IO）：
    /// 异步上下文用 [`Self::notify_folders_added`] 补发（2026-12-25 补发
    /// 缺口修复——此前「运行期新根走 ensure_folder_for 动态臂补发」的承诺
    /// 只覆盖动态新增臂，装配期 register_folders 在会话已活时新增的根
    /// （运行中 projects.create → 项目 loop 注册项目根）永远不送达，根敏
    /// 感服务器（RA/gopls）按未知根降级作答）；同步装配上下文（spec
    /// 工厂）spawn 派发。无活会话 = 补发空转（spawn 时全量下发注册集）。
    pub fn register_folders(&self, roots: &[PathBuf]) -> Vec<PathBuf> {
        let mut folders = self.folders.write().unwrap();
        let mut added: Vec<PathBuf> = Vec::new();
        for r in roots {
            if !folders.iter().any(|f| f == r) {
                folders.push(r.clone());
                added.push(r.clone());
            }
        }
        added
    }

    /// 对**全部活会话**补发 didChangeWorkspaceFolders add（best-effort：
    /// 不支持该事件的服务器自然忽略——ts-ls 单根/clangd，didOpen 前置已
    /// 保证可查性；写失败同样忽略——会话健康面由查询路径的 transport/
    /// poison 纪律兜底）。folder 注册表是 manager 级全局，任何语言都可能
    /// 查到新根下的文件——补发不分语言（此前 ensure_folder_for 动态臂只
    /// 发给当前查询语言的会话，A 语言触发的新根对 B 语言活会话不可见，
    /// 同批收口）。pub：装配点（gateway init_agent / spec 工厂）在
    /// register_folders 后调用。
    pub async fn notify_folders_added(&self, added: &[PathBuf]) {
        if added.is_empty() {
            return;
        }
        let sessions: Vec<std::sync::Arc<Session>> = {
            let sessions = self.sessions.lock().await;
            sessions.values().cloned().collect()
        };
        if sessions.is_empty() {
            return;
        }
        let params = json!({
            "event": {
                "added": added
                    .iter()
                    .map(|f| {
                        json!({
                            "uri": proto::path_to_uri(f),
                            "name": f.display().to_string(),
                        })
                    })
                    .collect::<Vec<_>>(),
                "removed": [],
            },
        });
        for session in sessions {
            let _ = session
                .request_no_wait("workspace/didChangeWorkspaceFolders", params.clone())
                .await;
        }
    }

    /// 当前 folder 注册集快照（装配面测试断言 / 诊断可见性用；返回克隆，
    /// 不持锁）。
    pub fn registered_folders(&self) -> Vec<PathBuf> {
        self.folders.read().unwrap().clone()
    }

    /// Run one semantic query. Returns a human/model-readable result string;
    /// `Err` carries actionable messages (unsupported file type, server not
    /// installed, transport failure).
    pub async fn query(
        &self,
        op: LspOp,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<String, String> {
        if matches!(op, LspOp::Rename | LspOp::CodeAction) {
            // 写型/列表型走专用入口（rename 的结果要过安全闸后落盘，
            // codeAction 带诊断上下文）——不许从这条格式化捷径溜过去。
            return Err(format!(
                "op {:?} must go through the dedicated manager entry point",
                op
            ));
        }
        let mut params = json!({
            "textDocument": {"uri": proto::path_to_uri(path)},
            "position": {"line": line, "character": character},
        });
        if op == LspOp::References {
            params["context"] = json!({"includeDeclaration": true});
        }
        let result = self.request_with_recovery(op, path, params).await?;
        Ok(format_result(op, &result))
    }

    /// Preamble + request shared by `query` / `rename` / `code_actions`:
    /// resolve language → spec → file existence → server on PATH → project
    /// root, reap idle sessions, get-or-spawn, then send the request with
    /// the respawn-once recovery for mid-request transport death. Returns
    /// the raw JSON result.
    async fn request_with_recovery(
        &self,
        op: LspOp,
        path: &Path,
        params: Value,
    ) -> Result<Value, String> {
        let Some(lang) = registry::lang_for_path(path) else {
            let supported: Vec<&str> = registry::SERVERS.iter().map(|s| s.lang.label()).collect();
            return Err(format!(
                "unsupported file type: {} (supported languages: {})",
                path.display(),
                supported.join(", ")
            ));
        };
        let Some(spec) = registry::spec_for(lang) else {
            return Err(format!(
                "no language server configured for {}",
                lang.label()
            ));
        };
        if !path.is_file() {
            return Err(format!("file does not exist: {}", path.display()));
        }
        // Fresh per-call probe (not the registration-time cache): a server
        // installed since registration works without a restart.
        let server_path = registry::find_command(spec.command).ok_or_else(|| {
            format!(
                "language server for {} is not installed: `{}` not found on PATH — install it, then retry",
                lang.label(),
                spec.command
            )
        })?;

        let spawn_root = self.ensure_folder_for(path).await;
        self.reap_idle().await;

        let session = self.get_or_spawn(lang, &server_path).await?;
        *session.last_used.lock().unwrap() = Instant::now();
        // BUG（H-OPEN）：查询前不 didOpen = ts-ls 全部位置查询假阴性
        // （2026-12-25 探针实证：闸门是 didOpen 不是根归属）。尽力而为：
        // 装载失败 warn 后继续原查询——rust-analyzer 类磁盘装载服务器没
        // didOpen 也能答，ts-ls 类降级回打开前行为（不更差）。
        if let Err(e) = self.ensure_open(&session, path, lang).await {
            tracing::warn!(
                "[LSP] pre-query doc sync for {} skipped: {e} — querying anyway",
                path.display()
            );
        }
        match session
            .request(op.method(), params.clone(), self.request_timeout)
            .await
        {
            Ok(v) => Ok(v),
            // Session died mid-request (server crash/exit): evict and retry
            // once on a fresh session rather than failing the query.
            Err(e) if is_transport_error(&e) => {
                tracing::warn!(
                    "[LSP] {} session (spawn root {}) died mid-request ({e}); respawning once",
                    lang.label(),
                    spawn_root.display()
                );
                self.sessions.lock().await.remove(&lang);
                // Tree-kill the dead session's child now instead of waiting
                // for the Arc drop: kill_on_drop only reaps the direct child
                // (the shim), and a shim-wrapped server would leak the real
                // server process as an orphan holding our pipes. Contended
                // (in-flight request still holds the lock) → the kill is
                // deferred instead of silently skipped
                // (BUG-20261227-060: a bare try_lock here skipped it).
                kill_tree_or_defer(&session).await;
                let fresh = self.get_or_spawn(lang, &server_path).await?;
                *fresh.last_used.lock().unwrap() = Instant::now();
                // 新会话 open_docs 为空：重查前补 didOpen（否则 ts-ls 类
                // 服务器对未打开文件假阴性，与主路径同一纪律）。
                if let Err(e) = self.ensure_open(&fresh, path, lang).await {
                    tracing::warn!(
                        "[LSP] post-respawn doc sync for {} skipped: {e}",
                        path.display()
                    );
                }
                let retry = fresh
                    .request(op.method(), params, self.request_timeout)
                    .await;
                // BUG-20261129-011（BUG-20261027-93 纪律同族横向补齐）：
                // respawn 重试臂的新会话请求落**毒化**错误（超时/帧失步/
                // 坏帧）时同样驱逐——超时 future 可能已在中途消费 BufReader
                // 字节，毒化会话滞留表让下一次查询响亮失败一整轮预算后才
                // 被主路径 poisoning 臂自愈。主路径臂早有此驱逐，本臂此前
                // 把 fresh 结果直接返回、漏了同一纪律。transport 错误不驱
                // 逐：死会话滞留表的代价是下次查询瞬时 write 失败走同一
                // transport 臂自愈（设计语义），与毒化的整预算失败不同类。
                if let Err(ref retry_err) = retry
                    && is_session_poisoning(retry_err)
                {
                    tracing::warn!(
                        "[LSP] {} respawned session poisoned on retry ({retry_err}); evicting so the next query respawns",
                        lang.label(),
                    );
                    self.sessions.lock().await.remove(&lang);
                    kill_tree_or_defer(&fresh).await;
                }
                retry
            }
            // Timeout / frame-desync: the session is untrustworthy but NOT
            // provably dead — the timeout future may have been dropped
            // mid-read leaving half-consumed bytes in the BufReader (frame
            // desync poisons every later request on this session), and a
            // server that just ate the full timeout is likely still wedged.
            // Evict + tree-kill so the NEXT query starts fresh, but surface
            // the error instead of retrying in-call: a cold respawn here
            // would double this query's worst-case wall clock.
            Err(e) if is_session_poisoning(&e) => {
                tracing::warn!(
                    "[LSP] {} session unusable ({e}); evicting so the next query respawns",
                    lang.label()
                );
                self.sessions.lock().await.remove(&lang);
                kill_tree_or_defer(&session).await;
                Err(e)
            }
            // 冷启动窗口收敛（BUG-20261217-005）：文件存在（上方 is_file
            // 闸已过）但服务器报 file not found = 其 workspace/VFS 尚未
            // 装载到该文件（rust-analyzer 首装 metadata 数秒），不是路径
            // 错误。原地有界重试等装载完成；终局 didOpen 兜底（编辑器
            // 同款语义——open 过的文件即使工作区加载失败也进 VFS，查询
            // 以降级语义诚实返回而非假失败）。
            Err(e) if e.contains("file not found") => {
                for wait_ms in [1000u64, 1500, 2500] {
                    tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                    match session
                        .request(op.method(), params.clone(), self.request_timeout)
                        .await
                    {
                        Ok(v) => return Ok(v),
                        Err(e2) if e2.contains("file not found") => continue,
                        Err(e2) => return Err(e2),
                    }
                }
                let _ = self.sync_doc(path, None).await;
                session
                    .request(op.method(), params, self.request_timeout)
                    .await
            }
            Err(e) => Err(e),
        }
    }

    /// （devtool-upgrade）：`textDocument/rename` → 解析
    /// WorkspaceEdit → 逐文件读盘应用 TextEdit。**本方法不写盘**——返回
    /// 每个文件的新全文，由调用方（lsp_tool）统一过安全 8 层审批后再落盘
    /// （两阶段：先全部过闸、再全部写入，避免半改名状态落到磁盘）。
    pub async fn rename(
        &self,
        path: &Path,
        line: u32,
        character: u32,
        new_name: &str,
    ) -> Result<RenameOutcome, String> {
        if new_name.trim().is_empty() {
            return Err("new_name is empty".to_string());
        }
        let params = json!({
            "textDocument": {"uri": proto::path_to_uri(path)},
            "position": {"line": line, "character": character},
            "newName": new_name,
        });
        let result = self
            .request_with_recovery(LspOp::Rename, path, params)
            .await?;
        let file_edits = proto::parse_workspace_edit(&result);
        if file_edits.is_empty() {
            // null/空 WorkspaceEdit = 服务器判定该位置不可改名（或改名无
            // 任何效果）——诚实报错而非空成功。
            return Err(
                "server returned no edits for this rename (symbol may not be renameable at this position)"
                    .to_string(),
            );
        }
        let mut files = Vec::new();
        let mut errors = Vec::new();
        for fe in file_edits {
            // BUG-20261114-047：读盘前体积闸——超限文件诚实进 errors（不读
            // 入，防内存倍增），其余文件照常（既有逐文件降级语义）。
            // metadata 失败 → 0 → 落到下方 read_to_string 原样诚实报错。
            if std::fs::metadata(&fe.path).map(|m| m.len()).unwrap_or(0) > MAX_LSP_DOC_SYNC_BYTES {
                errors.push(format!(
                    "{}: exceeds LSP doc sync cap {MAX_LSP_DOC_SYNC_BYTES} — skipped",
                    fe.path
                ));
                continue;
            }
            // read_to_string：非 UTF-8 文件诚实进 errors（不静默跳过）。
            let content = match std::fs::read_to_string(&fe.path) {
                Ok(c) => c,
                Err(e) => {
                    errors.push(format!("{}: read failed: {e}", fe.path));
                    continue;
                }
            };
            match proto::apply_text_edits(&content, &fe.edits) {
                Ok(new_text) => files.push(AppliedFileEdit {
                    path: fe.path,
                    new_text,
                    edit_count: fe.edits.len(),
                }),
                Err(e) => errors.push(format!("{}: {e}", fe.path)),
            }
        }
        if files.is_empty() && !errors.is_empty() {
            return Err(errors.join("; "));
        }
        Ok(RenameOutcome { files, errors })
    }

    /// `textDocument/codeAction` — 列出当前位置的 quickfix。上下文
    /// 带该文件当前诊断缓存，让服务器给出针对性的修复动作。只列
    /// 表不执行（apply 后置，见计划规格）。
    pub async fn code_actions(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<proto::CodeActionInfo>, String> {
        let diagnostics = self.diagnostics_for(path).await;
        // LSP CodeActionParams 必填 { textDocument, range, context }：单点
        // 位置 → 零宽 range（LSP 惯例）。此前发 "position" 是 RenameParams/
        // HoverParams 形态，规范服务器（rust-analyzer 等 serde 严格反序列化）
        // 每次必回 -32602 missing field `range`，能力完全不可用。
        let params = json!({
            "textDocument": {"uri": proto::path_to_uri(path)},
            "range": {
                "start": {"line": line, "character": character},
                "end": {"line": line, "character": character},
            },
            "context": {
                "diagnostics": diagnostics
                    .iter()
                    .map(|d| d.to_json())
                    .collect::<Vec<_>>(),
                "only": ["quickfix"],
            },
        });
        let result = self
            .request_with_recovery(LspOp::CodeAction, path, params)
            .await?;
        Ok(proto::parse_code_actions(&result))
    }

    /// Get the cached session for `lang` or spawn+initialize a new one (and
    /// cache it). The lock is held THROUGH initialize on purpose: concurrent
    /// queries for the same language must not double-spawn the server (cost:
    /// cross-language queries serialize for the handshake). workspaceFolders
    /// come from the folder registry — `ensure_folder_for` guarantees
    /// non-empty before this is reached.
    async fn get_or_spawn(&self, lang: Lang, server_path: &Path) -> Result<Arc<Session>, String> {
        let mut sessions = self.sessions.lock().await;
        if let Some(s) = sessions.get(&lang) {
            return Ok(Arc::clone(s));
        }
        let Some(spec) = registry::spec_for(lang) else {
            return Err(format!(
                "no language server configured for {}",
                lang.label()
            ));
        };
        let folders = self.folders.read().unwrap().clone();
        let s = Arc::new(spawn_session(lang, spec, &folders, server_path).await?);
        sessions.insert(lang, Arc::clone(&s));
        Ok(s)
    }

    /// Lazily shut down sessions idle longer than `idle_after`. Returns the
    /// number reaped. Called before every query — no background thread, so
    /// lifecycle behavior is deterministic and testable.
    pub async fn reap_idle(&self) -> usize {
        let now = Instant::now();
        let mut stale: Vec<Lang> = Vec::new();
        {
            let sessions = self.sessions.lock().await;
            for (key, s) in sessions.iter() {
                if now.duration_since(*s.last_used.lock().unwrap()) >= self.idle_after {
                    stale.push(*key);
                }
            }
        }
        let mut reaped = 0usize;
        for key in &stale {
            if self.close_session(key).await {
                reaped += 1;
            }
        }
        reaped
    }

    /// Gracefully close every session (shutdown → exit → kill). Returns the
    /// number closed. Intended for process teardown and tests.
    pub async fn shutdown_all(&self) -> usize {
        let keys: Vec<Lang> = self.sessions.lock().await.keys().copied().collect();
        let mut closed = 0usize;
        for key in &keys {
            if self.close_session(key).await {
                closed += 1;
            }
        }
        closed
    }

    /// Live session count (diagnostics/tests).
    pub async fn session_count(&self) -> usize {
        self.sessions.lock().await.len()
    }

    async fn close_session(&self, key: &Lang) -> bool {
        let session = {
            let mut sessions = self.sessions.lock().await;
            sessions.remove(key)
        };
        let Some(session) = session else {
            return false;
        };
        // Best-effort graceful shutdown; the hard kill below is the safety
        // net either way (BUG-20261211-013 + BUG-20261227-060: kill_on_drop
        // only reaps the direct child — the shim — and a shim-wrapped server
        // would leak the real server as an orphan holding our pipes; the
        // kill goes through kill_tree_or_defer so a contended lock defers
        // the tree-kill instead of skipping it — the recovery paths share
        // this single helper).
        let _ = session
            .request("shutdown", Value::Null, Duration::from_secs(5))
            .await;
        kill_tree_or_defer(&session).await;
        true
    }
}

/// Kill the child AND its descendants. LSP servers on Windows are routinely
/// shim-wrapped (`.cmd`/npm shims): TerminateProcess on the shim orphans
/// the grandchild, and a surviving grandchild holds the host's pipes
/// hostage — the host process then refuses to exit until the orphan dies
/// on its own (observed with the fake-server tests: a hung shim-wrapped
/// python kept the whole test process alive past its own sleep). Same
/// lesson as the CLI-delegation layer's tree-kill.
/// `pub(crate)`：install.rs 的超时分支同款消费（BUG-20261213-019）。
pub(crate) async fn kill_tree(child: &mut Child) {
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        let mut c = tokio::process::Command::new("taskkill");
        c.args(["/T", "/F", "/PID", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            // Never open a console window (project background-process rule).
            .creation_flags(0x0800_0000);
        let _ = c.status().await;
    }
    // Non-Windows: process groups make the direct kill sufficient (and
    // kill_on_drop remains the backstop on every platform).
    let _ = child.kill().await;
}

/// Evict/close-time tree-kill with a contention-safe fallback
/// (BUG-20261227-060). Fast path: best-effort `exit` notification, then
/// tree-kill. Contended path: a request holds `inner` across its read — a
/// bare `try_lock` skip here would leave the tree alive and, once the Arc
/// drops, kill_on_drop would reap only the shim while a shim-wrapped server
/// leaks as an orphan holding our pipes. So the kill is deferred to a
/// detached task that waits for the guard and then tree-kills; the wait is
/// bounded because every request future carries its own timeout.
/// 单一真相源：close_session 与全部驱逐/恢复路径共用（BUG-20261211-013 只
/// 修了 close_session 的失败臂，恢复路径 4 处仍是裸 try_lock 争用静默跳过
/// ——同文件形态断档根修）。
async fn kill_tree_or_defer(session: &Arc<Session>) {
    if let Ok(mut inner) = session.inner.try_lock() {
        let exit = proto::notification("exit", Value::Null);
        let _ = inner.stdin.write_all(&proto::encode(&exit)).await;
        let _ = inner.stdin.flush().await;
        kill_tree(&mut inner.child).await;
    } else {
        let session = Arc::clone(session);
        tokio::spawn(async move {
            let mut inner = session.inner.lock().await;
            kill_tree(&mut inner.child).await;
        });
    }
}

async fn spawn_session(
    lang: Lang,
    spec: &registry::ServerSpec,
    folders: &[PathBuf],
    server_path: &Path,
) -> Result<Session, String> {
    // 首根 = cwd/rootUri（注册表空集时 get_or_spawn 侧的 ensure_folder_for
    // 已兜底注入，此处按不变量断言性防御）。
    let primary = folders
        .first()
        .ok_or_else(|| "no workspace folders registered for LSP session".to_string())?;
    let mut cmd = Command::new(server_path);
    cmd.args(spec.args)
        .current_dir(primary)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        // stderr dropped: progress/status spam (rust-analyzer is chatty);
        // piping it without reading risks a full-pipe deadlock, and read-only
        // queries don't need it.
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        // Never open a console window (project background-process rule).
        // tokio's Command has an inherent `creation_flags` on Windows.
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    // env 窄版闸（家族闸纪律：三方进程 spawn 点显式接闸——
    // BUG-20261123-012 横向修齐）：语言服务器不继承 bot 内部命名空间
    // 变量（NEMESISBOT_VAULT_PASSPHRASE 主口令通道等）。窄剥不碰
    // PATH/HOME/CARGO_HOME 等服务器运行底座（关键词黑名单不适用）。
    let _stripped_env = nemesis_utils::env_sanitize::sanitize_tokio_command_narrow(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn {}: {e}", spec.command))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "no stdin pipe".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "no stdout pipe".to_string())?;

    let session = Session {
        last_used: std::sync::Mutex::new(Instant::now()),
        inner: Mutex::new(Inner {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
            open_docs: HashMap::new(),
            consumed: 0,
        }),
        diagnostics: std::sync::Mutex::new(HashMap::new()),
    };

    // Initialize handshake. Capabilities 按真实消费面声明（BUG：空
    // `capabilities: {}` 时 ts-ls 视客户端不支持 publishDiagnostics 就
    // 永远不推送——诊断闭环每次白等满预算；pyright 也因此不注册动态根）。
    // 不声明 window.workDoneProgress：rust-analyzer 无它也照常工作（进度
    // 通知只是不可用），声明了反而要应答 window/workDoneProgress/create。
    // workspaceFolders 全量下发（多根单会话化：跨根语义由服务器在此
    // 承载——RA/gopls 原生多根已探针实证）；rootUri=首根（ts-ls 等单根
    // 服务器的唯一工作区）。形态断言可单测（纯函数）。
    let init_params = build_init_params(lang, folders);
    if let Err(e) = session
        .request("initialize", init_params, Duration::from_secs(60))
        .await
    {
        // Handshake failed: tree-kill explicitly. kill_on_drop only reaps
        // the direct child (the shim); a shim-wrapped server would leak as
        // an orphan holding our pipes. Bare try_lock is honest here (not
        // the BUG-20261227-060 helper): the session has not been published
        // to the table yet, so nothing else can hold the lock — contention
        // is unreachable, and the session is still a local `Session` (no
        // Arc to defer against).
        if let Ok(mut inner) = session.inner.try_lock() {
            kill_tree(&mut inner.child).await;
        }
        return Err(e);
    }
    let _ = session.request_no_wait("initialized", json!({})).await;
    Ok(session)
}

/// initialize params 构造（单一真相源，纯函数无 IO）：capability 按真实
/// 消费面声明 + folder 注册集全量下发（rootUri=首根）。形态单测钉住
/// [`Lang`] 分化——尤其 workspaceFolders 声明形态：本机 rust-analyzer
/// 1.95.0 探针实证只接受**布尔**（规范对象 `{supported, changeNotifications}`
/// 在 initialize 反序列化即炸："invalid type: map, expected a boolean"，
/// 服务器退场，死因只在 stderr）；其余服务器（gopls 等 x/tools 家族
/// 严格按规范对象消费，布尔同样会反序列化失败）按规范对象形态。语义
/// 等价：true = supported + changeNotifications。
fn build_init_params(lang: Lang, folders: &[PathBuf]) -> Value {
    let primary = folders
        .first()
        .expect("folder registry must be non-empty before initialize");
    let root_uri = proto::path_to_uri(primary);
    let folder_list: Vec<Value> = folders
        .iter()
        .map(|f| {
            json!({
                "uri": proto::path_to_uri(f),
                "name": f.display().to_string(),
            })
        })
        .collect();
    let workspace_folders_cap = if lang == Lang::Rust {
        serde_json::Value::Bool(true)
    } else {
        json!({"supported": true, "changeNotifications": true})
    };
    json!({
        "processId": Value::Null,
        "rootUri": root_uri,
        "capabilities": {
            "textDocument": {
                "synchronization": {"didOpen": true, "didChange": true},
                "publishDiagnostics": {"relatedInformation": true},
                "hover": {"contentFormat": ["markdown", "plaintext"]},
                "definition": {"linkSupport": true},
                "references": {},
                "rename": {},
            },
            "workspace": {
                "configuration": true,
                "workspaceFolders": workspace_folders_cap,
            },
        },
        "workspaceFolders": folder_list,
    })
}

impl Session {
    /// Fire a notification (no response expected).
    async fn request_no_wait(&self, method: &str, params: Value) -> Result<(), String> {
        let mut inner = self.inner.lock().await;
        write_message(&mut inner, &proto::notification(method, params)).await
    }
}

impl LspManager {
    /// （devtool-upgrade）：把磁盘上的文件全文同步给语言服务器
    /// ——未 open 过则 `textDocument/didOpen`，已 open 则 `textDocument/didChange`
    /// （full 同步）。编辑后诊断回灌的入口之一。
    pub async fn touch_file(&self, path: &Path) -> Result<(), String> {
        self.sync_doc(path, None).await
    }

    /// 工具刚写完的内容直接同步（文本来自参数，免重读磁盘）。
    pub async fn notify_change(&self, path: &Path, new_text: &str) -> Result<(), String> {
        self.sync_doc(path, Some(new_text)).await
    }

    /// didOpen/didChange 共同实现（诊断闭环/编辑钩子入口）。尽力而为语义：
    /// 文件类型不支持、该语言没配服务器、服务器不在 PATH —— 三者都静默
    /// `Ok()`（诊断闭环是优化不是依赖，语言服务器缺席绝不能拖垮编辑路径）；
    /// 装载失败/会话 spawn 失败/写管道失败/写超时（server 僵死不消费
    /// stdin）仍返回 Err（调用方记日志决定后续）。
    async fn sync_doc(&self, path: &Path, text_override: Option<&str>) -> Result<(), String> {
        let Some(lang) = registry::lang_for_path(path) else {
            return Ok(());
        };
        let Some(spec) = registry::spec_for(lang) else {
            return Ok(());
        };
        let Some(server_path) = registry::find_command(spec.command) else {
            return Ok(());
        };
        let text = load_doc_text(path, text_override)?;
        self.reap_idle().await;
        self.ensure_folder_for(path).await;
        let session = self.get_or_spawn(lang, &server_path).await?;
        *session.last_used.lock().unwrap() = Instant::now();
        self.sync_doc_frame(lang, &session, path, text).await
    }

    /// 查询路径的 didOpen/didChange 前置（2026-12-25 H-OPEN 根修）：位置
    /// 查询前把磁盘文本同步给服务器——ts-ls 的查询闸门是 didOpen 不是根
    /// 归属（探针实证：未打开文件 definition/hover 全部假阴性，didOpen 后
    /// 全通）。与 [`Self::sync_doc`] 共用 [`load_doc_text`]（体积闸）与
    /// [`Self::sync_doc_frame`]（版本管理 + 写超时驱逐）。查询调用方对
    /// Err 只 warn 不挡查询——rust-analyzer 类磁盘装载服务器没 didOpen
    /// 也能答，ts-ls 类降级回打开前行为（不更差）。
    async fn ensure_open(
        &self,
        session: &Arc<Session>,
        path: &Path,
        lang: Lang,
    ) -> Result<(), String> {
        let text = load_doc_text(path, None)?;
        self.sync_doc_frame(lang, session, path, text).await
    }

    /// 单帧下发（didOpen 或 didChange full，按 `open_docs` 状态分派）+
    /// 写超时驱逐。`sync_doc` / `ensure_open` 共用。
    async fn sync_doc_frame(
        &self,
        lang: Lang,
        session: &Arc<Session>,
        path: &Path,
        text: String,
    ) -> Result<(), String> {
        let uri = proto::path_to_uri(path);
        let mut inner = session.inner.lock().await;
        let note = match inner.open_docs.get_mut(&uri) {
            None => {
                // didOpen：version 从 1 起（LSP 惯例）。
                inner.open_docs.insert(uri.clone(), 1);
                proto::notification(
                    "textDocument/didOpen",
                    json!({
                        "textDocument": {
                            "uri": uri,
                            "languageId": lang.lsp_language_id(),
                            "version": 1,
                            "text": text,
                        },
                    }),
                )
            }
            Some(version) => {
                // didChange：full 文本同步 + version 单调递增（服务器据此
                // 丢弃乱序通知）。
                *version += 1;
                proto::notification(
                    "textDocument/didChange",
                    json!({
                        "textDocument": {"uri": uri, "version": *version},
                        "contentChanges": [{"text": text}],
                    }),
                )
            }
        };
        // 通知写包 `request_timeout` 预算。request 路径
        // 的写有外层 timeout 包裹（`Session::request` 的 fut 整体在预算
        // 内），通知路径（touch_file/notify_change → 本函数）此前裸写——
        // server 活着但停止消费 stdin（僵死）时，超管道缓冲的大全文写
        // （didOpen/didChange 携带整个文件）会永久阻塞，agent 工具卡满
        // executor 看门狗（默认 1800s）。超时 = 会话中毒（与
        // `is_session_poisoning` 的 "timed out" 语义同族）：写 future 已
        // 被取消、锁在手上——直接 tree-kill 并把 wedged 会话逐出表，下次
        // 查询/同步自愈新会话。
        match tokio::time::timeout(self.request_timeout, write_message(&mut inner, &note)).await {
            Ok(res) => res,
            Err(_) => {
                kill_tree(&mut inner.child).await;
                drop(inner);
                self.sessions.lock().await.remove(&lang);
                Err(format!(
                    "LSP doc sync for {} timed out after {:?} — server is alive but stopped consuming stdin; session evicted",
                    path.display(),
                    self.request_timeout
                ))
            }
        }
    }

    /// 查询文件的项目根不在文件夹注册集内 → 注册表追加 + 对**全部**活会
    /// 话补发 didChangeWorkspaceFolders add（支持该事件的服务器即席扩根
    /// ——RA/gopls/pyright；不支持的自然忽略——ts-ls 单根/clangd，didOpen
    /// 前置已保证可查性）。返回生效 spawn 根（注册集首根；注册集空时即
    /// 本次 find_root 结果——测试/独立 runner 形态的兜底注入点）。只加不
    /// 减（v1，根生命周期 = manager 生命周期；长会话大量无关目录会累积，
    /// 诚实边界见 PLAN）。词法 starts_with 判覆盖（组件级；不 canonicalize
    /// ——Windows 大小写/形态漂移可能重复注册同根，v1 接受）。
    async fn ensure_folder_for(&self, path: &Path) -> PathBuf {
        let project_root = find_root(path);
        let covered_first = {
            let folders = self.folders.read().unwrap();
            let covered = folders.iter().any(|f| project_root.starts_with(f));
            covered.then(|| folders.first().cloned()).flatten()
        };
        if let Some(first) = covered_first {
            return first;
        }
        let added = {
            let mut folders = self.folders.write().unwrap();
            // 写锁下复查（并发查询同时发现同根只注册一次）。
            if folders.iter().any(|f| project_root.starts_with(f)) {
                None
            } else {
                folders.push(project_root.clone());
                Some(project_root.clone())
            }
        };
        if let Some(new_root) = added {
            // 补发不分语言（见 notify_folders_added）：A 语言查询触发的
            // 新根，B 语言活会话同样要知情。
            self.notify_folders_added(std::slice::from_ref(&new_root))
                .await;
        }
        let spawn_root = self.folders.read().unwrap().first().cloned();
        spawn_root.unwrap_or(project_root)
    }

    /// 某文件的当前诊断快照（被动读缓存；无会话/不支持类型 = 空）。
    /// 诊断按 uri 匹配——双端都过 [`proto::uri_key`] WHATWG 规范化：
    /// 服务器（rust-analyzer 等 url-crate 系）回显的是它规范化后的形态
    /// （Windows 盘符小写），与本端发射字符串字面不同也能对上
    /// （实机闭环验证根修）。
    pub async fn diagnostics_for(&self, path: &Path) -> Vec<proto::Diagnostic> {
        let Some(lang) = registry::lang_for_path(path) else {
            return vec![];
        };
        let session = {
            let sessions = self.sessions.lock().await;
            sessions.get(&lang).cloned()
        };
        match session {
            Some(s) => s.diagnostics_for_uri(&proto::path_to_uri(path)),
            None => vec![],
        }
    }

    /// 等待并收集某文件的诊断。无会话（文档从未 touch/notify 同步过）
    /// 诚实返回空——不 spawn，等待语义只对服务器已见过的文档成立；
    /// 调用序是编辑 → notify_change → wait，会话必然已存在。
    pub async fn wait_for_diagnostics(
        &self,
        path: &Path,
        quiet_ms: u64,
        max_ms: u64,
    ) -> Vec<proto::Diagnostic> {
        let Some(lang) = registry::lang_for_path(path) else {
            return vec![];
        };
        let session = {
            let sessions = self.sessions.lock().await;
            sessions.get(&lang).cloned()
        };
        let Some(session) = session else {
            return vec![];
        };
        *session.last_used.lock().unwrap() = Instant::now();
        let outcome = session
            .drain_pushes(
                Duration::from_millis(quiet_ms),
                Duration::from_millis(max_ms),
            )
            .await;
        if outcome == DrainEnd::StreamUnusable {
            // drain 撞上破坏流（EOF 或帧垃圾）：会话不可信，立即驱逐
            // （树杀 + 出表）——与 request 路径的 poisoning 臂同纪律。
            // 不驱逐的话毒化会话滞留表里，下一次查询读到流垃圾按
            // poisoning 响亮失败一次后才自愈。
            tracing::warn!(
                "[LSP] diagnostics drain hit a broken stream (server died or frame desync); evicting the session so the next query respawns"
            );
            self.sessions.lock().await.remove(&lang);
            kill_tree_or_defer(&session).await;
        }
        session.diagnostics_for_uri(&proto::path_to_uri(path))
    }
}

/// Whether an error smells like the transport itself broke (dead child)
/// versus a well-formed LSP error.
fn is_transport_error(e: &str) -> bool {
    e.contains("closed the stream")
        || e.contains("stdin failed")
        || e.contains("read header")
        || e.contains("read body")
}

/// Whether an error leaves the session cached but untrustworthy (BUG-
/// 20261027-93): a timed-out request's future may have been dropped
/// mid-read leaving half-consumed bytes in the BufReader (every later
/// request on this session then reads desynced frames), a `without
/// Content-Length`/`bad Content-Length`/`exceeds cap` reader consumed an
/// unknown amount of the stream (the parse-failure form
/// was missing from this list — same "unknown amount consumed" family as
/// 's header cap), and `bad JSON body` means the server's
/// framing can't be trusted either. Unlike transport death these don't
/// respawn in-call (retrying into a cold server doubles the wall clock) —
/// the session is evicted so the NEXT query starts fresh.
fn is_session_poisoning(e: &str) -> bool {
    e.contains("timed out")
        || e.contains("without Content-Length")
        || e.contains("bad Content-Length")
        || e.contains("bad JSON body")
        || e.contains("exceeds cap")
}

/// 装载下发文本（didOpen/didChange 共用）。`text_override`（编辑刚写入的
/// 内容，免重读磁盘）与磁盘读两臂同受体积闸。
fn load_doc_text(path: &Path, text_override: Option<&str>) -> Result<String, String> {
    match text_override {
        Some(t) => {
            // BUG-20261114-047：直传文本同受闸（rename→notify 链上游已
            // 逐文件闸过，此处兜底防新增调用方绕行）。
            if t.len() as u64 > MAX_LSP_DOC_SYNC_BYTES {
                return Err(format!(
                    "text ({} bytes) exceeds LSP doc sync cap {MAX_LSP_DOC_SYNC_BYTES} — skipped",
                    t.len()
                ));
            }
            Ok(t.to_string())
        }
        None => {
            // BUG-20261114-047：读盘前 metadata 体积闸——超限文件不读入
            // （防 didOpen 帧 3-4× 文件体积的瞬时 RSS 倍增）。
            let meta =
                std::fs::metadata(path).map_err(|e| format!("stat for LSP sync failed: {e}"))?;
            if meta.len() > MAX_LSP_DOC_SYNC_BYTES {
                return Err(format!(
                    "file {} ({} bytes) exceeds LSP doc sync cap {MAX_LSP_DOC_SYNC_BYTES} — skipped",
                    path.display(),
                    meta.len()
                ));
            }
            std::fs::read_to_string(path).map_err(|e| format!("read for LSP sync failed: {e}"))
        }
    }
}

/// Find the project root for a file: walk up until a directory containing
/// a project marker (`.git`, `Cargo.toml`, `package.json`, `pyproject.toml`,
/// `go.mod`), falling back to the file's own directory. Language servers
/// discover their workspace from this root (they walk up further on their
/// own when needed, e.g. cargo workspace parents).
fn find_root(path: &Path) -> PathBuf {
    const MARKERS: [&str; 5] = [
        ".git",
        "Cargo.toml",
        "package.json",
        "pyproject.toml",
        "go.mod",
    ];
    let start = path
        .parent()
        .map(|p| p.to_path_buf())
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    let mut dir = start.clone();
    loop {
        if MARKERS.iter().any(|m| dir.join(m).exists()) {
            return dir;
        }
        match dir.parent() {
            Some(parent) if parent != dir => dir = parent.to_path_buf(),
            _ => break,
        }
    }
    // No marker anywhere up the tree — the file's directory is the best
    // root we can offer.
    start
}

/// Render a result for the model: hover as text, location ops as a
/// `path:line:character` list (0-based, matching the input convention).
fn format_result(op: LspOp, result: &Value) -> String {
    if op == LspOp::Hover {
        let text = proto::parse_hover(result);
        if text.trim().is_empty() {
            return "(no hover information at this position)".to_string();
        }
        return text;
    }
    let locs = proto::parse_locations(result);
    if locs.is_empty() {
        return format!("no {} found at this position", method_noun(op));
    }
    let mut out = format!(
        "{} {} (path:line:character, 0-based):\n",
        locs.len(),
        method_noun(op)
    );
    for (i, loc) in locs.iter().enumerate() {
        out.push_str(&format!(
            "{}. {}:{}:{}\n",
            i + 1,
            loc.path,
            loc.line,
            loc.character
        ));
    }
    out
}

fn method_noun(op: LspOp) -> &'static str {
    match op {
        LspOp::Definition => "definitions",
        LspOp::References => "references",
        LspOp::Implementation => "implementations",
        LspOp::Hover => "hover",
        // query()/format_result 不接这两个 op（走 rename()/code_actions()
        // 专用入口，query 里有显式守卫）；分支只为穷尽性存在。
        LspOp::Rename => "renames",
        LspOp::CodeAction => "code actions",
    }
}

/// 单文件改名应用结果——新全文已按 TextEdit 算好，**尚未写盘**。
#[derive(Debug, Clone)]
pub struct AppliedFileEdit {
    pub path: String,
    pub new_text: String,
    pub edit_count: usize,
}

/// rename 全量结果。`files` 是成功应用的文件（待调用方过闸+落盘）；
/// `errors` 是读盘/应用失败的文件（不整体失败——一个文件坏不该挡住其余
/// 文件的审批，但两个列表都必须如实上报，调用方决定取舍）。
#[derive(Debug, Clone)]
pub struct RenameOutcome {
    pub files: Vec<AppliedFileEdit>,
    pub errors: Vec<String>,
}

#[cfg(test)]
mod cov_tests;
#[cfg(test)]
mod tests;

// Wave6B 覆盖率收尾：见 cov_wave6b_tests.rs 头注释。
#[cfg(test)]
mod cov_wave6b_tests;

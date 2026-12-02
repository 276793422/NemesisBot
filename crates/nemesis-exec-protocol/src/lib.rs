//! Executor wire 协议薄 crate（底座，2026-10-17）。
//!
//! 「gateway ↔ executor 子进程」之间一行一 JSON 的 wire 协议（v1/v2 双形态
//! 与 call_id 回显）、传输抽象（`ExecutorStream` trait）与交换原语的
//! **单一真相源**。原实现住在 `nemesis-agent/src/executor_transport.rs`
//! 桌面级 VM 需要第三个消费方——guest agent（VM 内执行体）
//! ——而 guest crate 不可能依赖 nemesis-agent（整包依赖图太重），所以协议
//! 本体抽薄到这里（零 nemesis 依赖），两侧同源消费，防两端口径漂移。
//!
//! 消费方：
//! - `nemesis-agent::executor_transport`：re-export 本 crate（现有调用点
//!   零改动），并继续持有 stdio/persistent 会话等宿主侧载体。
//! - `nemesis-guest`：guest agent 的协议循环（musl 静态二进制 +
//!   宿主双栖直跑）。
//!
//! 协议版本纪律（与 一致）：
//! - **v1**（现状）：`{tool,args,context}` → `{ok,result,error}`。per-call
//!   路径继续产出 v1 字节（request 不带 `call_id`/`v` 键——serde skip），
//!   现有测试与外部断言零迁移。
//! - **v2**：`{v:2, call_id, tool, args, context}` →
//!   `{v:2, call_id, ok, result, error}`。persistent 会话与 VM 通道恒走
//!   v2；`call_id` 是在途调用幂等（journal replay）与响应匹配的键。
//! - 子进程侧双解析：v1/v2 同循环接受（同一二进制自 spawn 自，不存在
//!   生产混布；双解析是为了测试与逐批演进的平滑性）。

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt};

/// v2 协议版本号（request/response 的 `v` 字段值；v1 不写该键，反序列化
/// 缺省 0）。
pub const PROTOCOL_V2: u32 = 2;

// ---------------------------------------------------------------------------
// Wire structs（两侧统一定义）
// ---------------------------------------------------------------------------

/// Gateway → executor 请求（序列化形态，借用字段）。
///
/// `v` / `call_id` 在空值时**不写键**（`skip_serializing_if`）：per-call
/// 路径产出与历史逐字节一致的 v1 线形态；persistent 路径填 v2 值。
#[derive(Serialize)]
pub struct ExecutorRequestRef<'a> {
    #[serde(skip_serializing_if = "is_zero")]
    pub v: u32,
    #[serde(skip_serializing_if = "str::is_empty")]
    pub call_id: &'a str,
    pub tool: &'a str,
    /// 原始 tool-args JSON 串——LLM 产出的原文，本地 `Tool::execute` 的
    /// `args: &str` 原样接收。
    pub args: &'a str,
    /// 序列化后的 gateway 请求上下文（`async_callback` 经 `#[serde(skip)]`
    /// 丢弃）。
    pub context: serde_json::Value,
}

/// Gateway → executor 请求（反序列化形态，子进程侧用；两侧共用字段名防
/// 镜像漂移）。
#[derive(Deserialize)]
pub struct ExecutorRequestOwned {
    #[serde(default)]
    pub v: u32,
    #[serde(default)]
    pub call_id: String,
    pub tool: String,
    pub args: String,
    pub context: serde_json::Value,
}

/// Executor → gateway 响应。v1 形态不带 `v`/`call_id`（反序列化缺省）；
/// v2 恒带。序列化侧同样空 `call_id` 不写键（per-call 响应字节不变）。
#[derive(Serialize, Deserialize, Default, Debug)]
pub struct ExecutorResponseWire {
    #[serde(default, skip_serializing_if = "is_zero")]
    pub v: u32,
    #[serde(default, skip_serializing_if = "str::is_empty")]
    pub call_id: String,
    pub ok: bool,
    #[serde(default)]
    pub result: String,
    #[serde(default)]
    pub error: String,
}

impl ExecutorResponseWire {
    /// 纯错误响应（engage 失败 / 解析失败等工具循环外的失败臂）。
    pub fn error(error: &str) -> Self {
        Self {
            ok: false,
            error: error.to_string(),
            ..Default::default()
        }
    }

    /// 是否 v2 请求（`v` 字段钉 2 且 call_id 非空——两条件都满足才走
    /// 幂等账路径，防半填形态误入）。
    pub fn is_v2(&self) -> bool {
        self.v == PROTOCOL_V2 && !self.call_id.is_empty()
    }
}

fn is_zero(v: &u32) -> bool {
    *v == 0
}

// ---------------------------------------------------------------------------
// call_id 生成（gateway 侧；journal 是**跨进程重启持久的文件账本**
// （<workspace>/.runtime/journal.jsonl，崩溃重建窗口的 replay 锚），
// 新调用撞上盘上历史 call_id = serve_line replay 命中把陈旧结果当新
// 调用的应答回给模型——静默错账。唯一性三成分：seq 进程内单调 +
// millis 跨重启区分度 + pid 进程实例熵（闭锁「时钟回拨 + 重启后
// millis/seq 全同」窗口——BUG-20261126-116 同族同缓解，pid 复用且
// 恰回原毫秒的残余熵 = pid 循环周期量级）。
// ---------------------------------------------------------------------------

static CALL_ID_SEQ: AtomicU64 = AtomicU64::new(1);

/// 生成新 call_id：`c-{millis}-{seq}-p{pid}`。
pub fn new_call_id() -> String {
    let seq = CALL_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("c-{millis}-{seq}-p{}", std::process::id())
}

// ---------------------------------------------------------------------------
// v2 请求行构造（supervisor / guest 测试 / VM 通道共用）
// ---------------------------------------------------------------------------

/// 构造 v2 请求行（含尾部换行）。supervisor 日常调用/replay 与 VM 通道
/// 共用——统一定义。
pub fn build_v2_request_line(
    tool: &str,
    args: &str,
    context: &serde_json::Value,
    call_id: &str,
) -> Result<String, String> {
    let request = ExecutorRequestRef {
        v: PROTOCOL_V2,
        call_id,
        tool,
        args,
        context: context.clone(),
    };
    let mut line =
        serde_json::to_string(&request).map_err(|e| format!("serialize executor request: {e}"))?;
    line.push('\n');
    Ok(line)
}

// ---------------------------------------------------------------------------
// Transport trait（stdio / 具名管道 / vsock / NAT-TCP 统一接口）
// ---------------------------------------------------------------------------

/// executor 字节传输的最小接口。任何 `AsyncRead + AsyncWrite + Unpin +
/// Send` 的对象自动实现（blanket impl）——stdio 双工、Windows 具名管道
/// （tokio `NamedPipeServer/Client` 原生满足）、 的 TCP/vsock 流同理。
pub trait ExecutorStream: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T> ExecutorStream for T where T: AsyncRead + AsyncWrite + Unpin + Send {}

/// 拆分后的读写半（persistent 会话同时持有：BufReader 跨请求保留缓冲，
/// 写半独立 flush——单对象双工必须先 split 才能同时读写）。
pub type BoxStreamRead = Box<dyn AsyncRead + Unpin + Send>;
pub type BoxStreamWrite = Box<dyn AsyncWrite + Unpin + Send>;

/// 把双工流拆成 owned 读写半。
pub fn split_duplex<S: ExecutorStream + 'static>(stream: S) -> (BoxStreamRead, BoxStreamWrite) {
    let (r, w) = tokio::io::split(stream);
    (Box::new(r), Box::new(w))
}

// ---------------------------------------------------------------------------
// TransportError
// ---------------------------------------------------------------------------

/// 传输层错误（persistent 会话面）。超时与 EOF 分列——EOF = 子进程退出
/// （supervisor 的崩溃重建/回退判定依据），Timeout = 子进程活着但没回话。
#[derive(Debug)]
pub enum TransportError {
    Timeout,
    /// 流关闭（子进程退出/管道断开），无响应。
    Eof,
    Io(std::io::Error),
    /// 线格式/协议违规（坏 JSON、call_id 不匹配等）。
    Protocol(String),
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Timeout => write!(f, "executor transport timed out"),
            Self::Eof => write!(f, "executor transport closed without a response"),
            Self::Io(e) => write!(f, "executor transport io error: {e}"),
            Self::Protocol(m) => write!(f, "executor transport protocol error: {m}"),
        }
    }
}

impl std::error::Error for TransportError {}

// ---------------------------------------------------------------------------
// 交换原语（一行请求 → 一行响应；per-call / persistent / VM 通道共用）
// ---------------------------------------------------------------------------

/// 序列化请求并写一行（含换行 + flush）。
pub async fn send_request_line(
    writer: &mut (dyn AsyncWrite + Unpin + Send),
    request_line: &str,
) -> Result<(), TransportError> {
    writer
        .write_all(request_line.as_bytes())
        .await
        .map_err(TransportError::Io)?;
    writer.flush().await.map_err(TransportError::Io)
}

/// 单帧字节上限（行协议读侧统一闸；`read_line_bounded` 消费）。
///
/// 量纲依据：合法巨帧下界 = bulk_write 单块 raw 8MiB
/// （`nemesis-guest` `bulk::BULK_CHUNK_MAX_BYTES`）base64 进 JSON 行 ≈
/// 10.7MiB；hash_tree 全树指纹响应随条目数线性（40 万条目量级）。64MiB
/// 对 bulk 最坏情形留 ~6x 余量；超限 = 帧已越出协议契约（对端失控 /
/// 换行丢失 / 攻击面——被攻陷 guest 灌 gateway 读侧正是执行体隔离要防
/// 的对手），诚实报错而不是无界 `read_line` 把对端内存读爆。
pub const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

/// [`read_line_bounded`] 的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundedLine {
    /// 一行就绪（换行终止，或 EOF 收尾的部分行；尾部 `\n`/`\r` 已剥——
    /// 与旧 `read_line` + `trim_end_matches(['\n','\r'])` 语义对齐）。
    Line(String),
    /// 零字节 EOF（对端收尾，无事可读）。
    Eof,
    /// 帧超过 [`MAX_FRAME_BYTES`]。**不 drain**——帧已失步，继续读只会
    /// 给对端白嫖带宽；调用方应回一行错误（可选）后收尾连接。
    Overflow,
}

/// 有界行读（行协议读侧单点：宿主 `read_response` 与 guest 协议循环
/// 同源消费，防两端口径漂移）。
///
/// 语义对齐旧 `read_line` + trim：换行分帧、CRLF 容错、EOF 部分行仍
/// 返回；非 UTF-8 与旧 `read_line` 一致报 InvalidData。唯一增量是
/// [`MAX_FRAME_BYTES`] 闸——超限返回 [`BoundedLine::Overflow`]，不吞掉
/// 也不无界累积。
pub async fn read_line_bounded<R>(reader: &mut R) -> std::io::Result<BoundedLine>
where
    R: tokio::io::AsyncBufRead + Unpin + Send,
{
    let mut buf: Vec<u8> = Vec::new();
    loop {
        if buf.len() > MAX_FRAME_BYTES {
            return Ok(BoundedLine::Overflow);
        }
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            break; // EOF
        }
        let newline = available.iter().position(|&b| b == b'\n');
        let take = newline.unwrap_or(available.len());
        buf.extend_from_slice(&available[..take]);
        reader.consume(take + usize::from(newline.is_some()));
        if newline.is_some() {
            // BUG-20261202-038：换行收尾路径同样过闸——修复前仅循环顶检查，
            // 末 chunk 恰含换行时超限 MAX+一个 chunk 的帧穿透为 Line。
            // 此路径整行（含换行）已消费、流仍同步，但契约「超限=Overflow、
            // 调用方收尾」不变。
            if buf.len() > MAX_FRAME_BYTES {
                return Ok(BoundedLine::Overflow);
            }
            while buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return String::from_utf8(buf)
                .map(BoundedLine::Line)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e));
        }
    }
    if buf.is_empty() {
        return Ok(BoundedLine::Eof);
    }
    // EOF 收尾的部分行（旧 read_line 同语义：仍返回给上层解析）。
    while buf.last() == Some(&b'\r') {
        buf.pop();
    }
    String::from_utf8(buf)
        .map(BoundedLine::Line)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// 读一行响应（带超时）并解析。`expected_call_id` 非空时校验响应的
/// `call_id` 匹配（journal replay 后乱序/串话防线——虽然 persistent 会话
/// 内严格逐请求应答，校验是把契约钉进代码而不是钉进注释）。
pub async fn read_response<R>(
    reader: &mut R,
    timeout: Duration,
    expected_call_id: Option<&str>,
) -> Result<ExecutorResponseWire, TransportError>
where
    R: tokio::io::AsyncBufRead + Unpin + Send,
{
    let line = match tokio::time::timeout(timeout, read_line_bounded(reader)).await {
        Err(_) => return Err(TransportError::Timeout),
        Ok(Err(e)) => return Err(TransportError::Io(e)),
        Ok(Ok(BoundedLine::Eof)) => return Err(TransportError::Eof),
        Ok(Ok(BoundedLine::Overflow)) => {
            return Err(TransportError::Protocol(format!(
                "frame exceeds MAX_FRAME_BYTES ({MAX_FRAME_BYTES}); line protocol desynced, closing"
            )));
        }
        Ok(Ok(BoundedLine::Line(line))) => line,
    };
    let resp: ExecutorResponseWire = serde_json::from_str(&line)
        .map_err(|e| TransportError::Protocol(format!("bad response line: {e}")))?;
    if let Some(expected) = expected_call_id
        && !expected.is_empty()
        && resp.call_id != expected
    {
        // carve-out：空 call_id + ok=false = 子进程在任何
        // 请求读取前失败的会话级全局错误（`emit_error_response`——如
        // strict 拒绝 engage），不是错位的请求应答。透传拒绝原因原文，不再
        // 泛化成 mismatch（「让模型/用户看到拒绝原因」的意图在
        // persistent 路径同样成立）。非空 call_id 失配（含 ok=false 的错位
        // 错误应答）行为不变——串话 / journal replay 防线不削弱。
        if resp.call_id.is_empty() && !resp.ok && !resp.error.is_empty() {
            return Err(TransportError::Protocol(format!(
                "executor failed before first request: {}",
                resp.error
            )));
        }
        return Err(TransportError::Protocol(format!(
            "response call_id mismatch: expected {expected}, got {}",
            resp.call_id
        )));
    }
    Ok(resp)
}

/// 会话内一次调用的传输原语（无 Child 依赖——duplex 可测）。
pub async fn call_over_halves(
    writer: &mut (dyn AsyncWrite + Unpin + Send),
    reader: &mut tokio::io::BufReader<BoxStreamRead>,
    request_line: &str,
    expected_call_id: Option<&str>,
    timeout: Duration,
) -> Result<ExecutorResponseWire, TransportError> {
    send_request_line(writer, request_line).await?;
    read_response(reader, timeout, expected_call_id).await
}

#[cfg(test)]
mod tests;

// ---------------------------------------------------------------------------

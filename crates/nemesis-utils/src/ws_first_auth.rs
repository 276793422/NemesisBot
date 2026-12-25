//! WS 首帧认证协议核心（S26：凭据迁出 URL）。
//!
//! 背景：token 走 URL query 会落进代理/访问日志（S26，autogpt #17288
//! 同域）。本模块是**首帧认证 wire 协议的单一真相源**（时限/失败上限/
//! 帧格式/解析/失败计数——全部传输无关），五类 WS 升级面共用：
//!
//! - nemesis-web 三条 axum 面（/ws 主、/ws/pty、/ws/vm-display）：
//!   [`crate`] 只含 axum `WebSocket` 的读循环包装（`ws_auth`）；
//! - nemesis-channels WebSocketChannel（tokio-tungstenite 自建 listener）：
//!   用同一协议实现各自传输层的读循环。
//! - SSE 面走 HTTP 头（Authorization: Bearer），不在此协议内。
//!
//! **wire 协议**：连接建立后客户端必须先发一条文本帧
//! `{"type":"auth","token":"..."}`（凭据在帧体，不进 URL），服务端校验
//! 通过回 `{"type":"auth_ok"}` 后业务会话才开始；校验失败回
//! `{"type":"auth_err","message":"authentication failed"}`（统一文案防
//! 探测）并计数，连续 [`AUTH_MAX_FAILURES`] 次失败断开；限时
//! [`AUTH_TIMEOUT_SECS`] 未认证断开。
//!
//! - 主 `/ws`：dashboard token / workflow-chat pwd / 消费方 role+token 三
//!   凭据形态（AuthMethod 裁决在 nemesis-web 层——session 创建推迟到认证
//!   成功后；role 臂查 nemesis-web 消费方注册表，注册表缺席 = 该形态
//!   诚实拒绝）。
//! - `/ws/pty`、`/ws/vm-display`：dashboard token 单形态（role/workflow
//!   字段被端点裁决忽略——dashboard 臂只认 token）。PTY 协议
//!   Text=control JSON、noVNC 由前端先自连完成 auth 再移交 socket——
//!   文本 JSON auth 帧与两个下游协议均无字节冲突（noVNC 是数据驱动的：
//!   拿到 socket 后等服务端先说话，auth_ok 之后的字节流才是 RFB）。
//! - WebSocketChannel：dashboard token 单形态（通道自有 token 语义），
//!   引导态（空 token）任意/缺失 token 放行。
//!
//! drive-by 闸（[`crate::ws_origin`]，Origin×Host）仍在 HTTP upgrade 层
//! 先于本协议——引导凭据态下恶意网页连 auth 帧的发送机会都没有。

/// 连接建立到 auth 帧到达的墙钟上限。超时 = 未认证连接，断开（不给
/// 慢速探测留长窗口）。
pub const AUTH_TIMEOUT_SECS: u64 = 10;

/// 单连接 auth 最大失败次数（超过即断开）。失败即回 err 帧 + 计数，
/// 3 次耗尽断开——暴力猜测只能靠不断重建连接进行，每次重建都重新吃
/// drive-by 闸与握手成本。
pub const AUTH_MAX_FAILURES: u32 = 3;

/// WS 单条消息字节上限（升级面共用）。认证态机对入站帧是**全量缓冲读 +
/// 解析**——不设上限时，未认证连接即可推一条 64MiB 级消息（axum/tungstenite
/// 默认）在组装阶段吃满内存再谈认证，N 并发 = N×64MiB 瞬时放大（OOM 面）。
/// 主 `/ws` 2026-09 硬化取 4MB/1MB（合法 chat 帧远低于此）；BUG-20261203-039
/// 起提升为**升级面共用单一真相源**（/ws、/ws/pty、/ws/vm-display、
/// channels websocket、desktop 子窗口 server——前四者审计直修，desktop 为
/// 横向排查同族实锤一并收口）。relay bridge 的 MAX_BRIDGE_UP_BUF 自带
/// 64MiB 锚定注释（已声明决策，设备帧可能 MB 级，不在本常量收窄范围）。
pub const WS_MAX_MESSAGE_SIZE: usize = 4 * 1024 * 1024;

/// WS 单帧字节上限（分片场景下每片上限；见 [`WS_MAX_MESSAGE_SIZE`]）。
pub const WS_MAX_FRAME_SIZE: usize = 1024 * 1024;

/// 首帧 auth 载荷（serde 解析形态）。四字段全部 optional：
/// - dashboard 形态：`{"type":"auth","token":"..."}`（引导态 token 可缺省）
/// - workflow-chat 形态：`{"type":"auth","workflow_chat":"<index>","pwd":"..."}`
///   （仅主 `/ws` 消费；其余端点忽略这两个字段）
/// - 消费方形态：`{"type":"auth","role":"<consumer-role>","token":"..."}`——
///   `role` 声明连接要交给哪个已注册 WS 消费方（如桌宠 `desktoppet`），
///   凭据校验由该消费方自己的 authenticator 承担（各消费方各管各的
///   校验源，宿主只做注册表路由）。缺省（无 role 字段）= dashboard
///   既有语义，旧客户端零迁移。
///
/// 未知字段忽略（对齐 args_validator 宽容口径）；`type` 字段由
/// [`parse_auth_frame`] 先行判定（本结构只描述 auth 帧的载荷部分）。
#[derive(serde::Deserialize, Default, PartialEq)]
pub struct AuthFrame {
    /// Dashboard token（引导态可缺省/空）。
    #[serde(default)]
    pub token: Option<String>,
    /// Workflow-chat index（standalone `/workflow/chat/<index>` 页）。
    #[serde(default)]
    pub workflow_chat: Option<String>,
    /// Workflow-chat password（与 workflow_chat 配对）。
    #[serde(default)]
    pub pwd: Option<String>,
    /// 消费方角色声明（连接级分发——鉴权通过后帧移交该消费方）。
    /// None = dashboard 既有语义。
    #[serde(default)]
    pub role: Option<String>,
}

// SEC-002（BUG-20261124-008）：token/pwd 凭据字段不得 derive(Debug)——
// 手写脱敏形态，`{:?}` 只见字段在否与长度，不见值。
impl std::fmt::Debug for AuthFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let len = |v: &Option<String>| v.as_ref().map(|s| s.len()).unwrap_or(0);
        f.debug_struct("AuthFrame")
            .field(
                "token",
                &format_args!("Option<String>(len={})", len(&self.token)),
            )
            .field("workflow_chat", &self.workflow_chat)
            .field(
                "pwd",
                &format_args!("Option<String>(len={})", len(&self.pwd)),
            )
            .finish()
    }
}

/// auth_ok 帧 wire 文本（认证通过；此后连接进入业务会话）。
pub const AUTH_OK_TEXT: &str = r#"{"type":"auth_ok"}"#;

/// auth_err 帧 wire 文本（认证失败；`message` 面向客户端日志，不含凭据
/// 细节——统一 "authentication failed" 形态，不给探测者区分「token 错」
/// 与「格式错」的信号）。
pub const AUTH_ERR_TEXT: &str = r#"{"type":"auth_err","message":"authentication failed"}"#;

/// 从一条 WS 文本帧提取 auth 载荷。返回 `None` = 不是合法 auth 帧
/// （JSON 解析失败 / type 不是 "auth" / 载荷结构不符）——调用方按失败
/// 计数处理。
pub fn parse_auth_frame(text: &str) -> Option<AuthFrame> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    if v.get("type")?.as_str()? != "auth" {
        return None;
    }
    // 载荷部分再走强类型解析（token/pwd/workflow_chat/role 任意形态都可
    // 缺席；四键之外的未知字段在此层被剥掉）。
    let payload = serde_json::json!({
        "token": v.get("token"),
        "workflow_chat": v.get("workflow_chat"),
        "pwd": v.get("pwd"),
        "role": v.get("role"),
    });
    serde_json::from_value(payload).ok()
}

/// 首帧认证态机（per-connection 状态，传输无关）。
///
/// 用法：连接建立后循环「读帧 → 校验 → [`Self::offer`]」，`offer` 返回
/// `AuthAccepted` 即进入业务会话；`Rejected` = 立即断开；`Pending` =
/// 继续读（调用方自行回 auth_err 帧文本 [`AUTH_ERR_TEXT`]）。墙钟超时由
/// 调用方在读循环外套 `tokio::time::timeout` 承担（各传输层帧循环结构
/// 不同，统一由 deadline 检查点约束而非 helper 内嵌 timer）。
pub struct AuthGate {
    failures: u32,
}

/// [`AuthGate::offer`] 的三态结论。
pub enum AuthVerdict {
    /// 认证通过，携带端点裁决的会话身份。
    Accepted,
    /// 失败但未耗尽次数（调用方回 auth_err 帧后继续读）。
    Pending,
    /// 失败且耗尽次数（调用方回 auth_err 帧后断开）。
    Rejected,
}

impl Default for AuthGate {
    fn default() -> Self {
        Self::new()
    }
}

impl AuthGate {
    pub fn new() -> Self {
        Self { failures: 0 }
    }

    /// 送入一次认证尝试。`ok = true`（凭据校验通过）→ Accepted；
    /// `ok = false` → 失败计数 +1，未耗尽 = Pending、耗尽 = Rejected。
    pub fn offer(&mut self, ok: bool) -> AuthVerdict {
        if ok {
            return AuthVerdict::Accepted;
        }
        self.failures += 1;
        if self.failures >= AUTH_MAX_FAILURES {
            AuthVerdict::Rejected
        } else {
            AuthVerdict::Pending
        }
    }
}

#[cfg(test)]
mod tests;

//! MCP Streamable HTTP transport.
//!
//! Implements the `Transport` trait for HTTP-based MCP servers using the
//! Streamable HTTP protocol (POST JSON-RPC requests, receive JSON or SSE
//! responses).

use async_trait::async_trait;
use std::sync::Arc;
use tokio::time::Duration;

use crate::transport::{
    InboundReply, InboundRequestHandler, MAX_INBOUND_WAIT_EXTENSION, Transport, TransportError,
    TransportRequest, TransportResponse, inbound_reply_envelope, rebate_wait,
};

// ---------------------------------------------------------------------------
// HttpTransport
// ---------------------------------------------------------------------------

/// HTTP-based MCP transport using the Streamable HTTP protocol.
///
/// Each `send()` call issues a POST request to the configured URL.
/// The server may respond with either a direct JSON-RPC response
/// (Content-Type: application/json) or an SSE stream
/// (Content-Type: text/event-stream).
///
/// Session ID handling: if the server returns a `Mcp-Session-Id` header,
/// it is stored and included in subsequent requests.
///
/// Configured headers（收官批 B 段消费化）: `McpServerConfig.headers`
/// 的 `"KEY: VALUE"` 行在 `connect()` 时解析并现查（值支持 `vault:` / `env:` /
/// `yaml:` 引用，语义同 stdio env——每次现查无缓存）；非法行 loud WARN 跳过。
/// 解析后的值只进 HTTP 请求，Debug 掩码（不进日志）。
pub struct HttpTransport {
    /// The MCP server endpoint URL (e.g. `http://localhost:8080/mcp`).
    url: String,
    /// Reusable HTTP client (connection pooling).
    client: reqwest::Client,
    /// Session ID assigned by the server during initialize.
    session_id: Option<String>,
    /// Whether the transport is logically connected.
    connected: bool,
    /// 配置的头行原文（"KEY: VALUE"；值可含 vault:/env:/yaml: 引用）。
    header_lines: Vec<String>,
    /// connect() 时解析好的头（send() 应用；close() 清空——会话级现查）。
    resolved_headers: Vec<(String, String)>,
    /// B70：服务器工具目录变更旗标。响应 SSE 流里扫到
    /// `notifications/tools/list_changed` 通知事件置位；client 每请求
    /// 往返后经 `take_tools_changed` 取走清零（语义与 stdio 同源，见
    /// Transport trait 默认方法注释）。
    tools_changed: std::sync::atomic::AtomicBool,
    /// server→client 请求的入站处理器（client 经
    /// [`Transport::set_inbound_handler`] 装入；None = SSE 流里扫到 server
    /// 请求一律走默认处置，既有行为零变化）。
    inbound: Option<Arc<dyn InboundRequestHandler>>,
    /// 握手协商出的协议版本（client 经 [`Transport::set_protocol_version`]
    /// 记录；设置后随每个请求发 `MCP-Protocol-Version` 头——MCP 规范：
    /// 2025-06-18 起后续请求须声明协商版本，server 据此提示重握手）。
    protocol_version: Option<String>,
}

impl HttpTransport {
    /// Create a new HTTP transport targeting the given URL.
    pub fn new(url: impl Into<String>) -> Result<Self, TransportError> {
        Self::with_headers(url, Vec::new())
    }

    /// Create with configured header lines（"KEY: VALUE"，值可含秘密引用）。
    /// 解析在 `connect()` 现查——同一 transport 重连会拿到轮换后的新值。
    ///
    /// 构建失败 fail-closed（BUG-20261123-028）：不再 `unwrap_or_default()`
    /// 静默回落默认 client——那会把本构造要挂的跨源重定向防线原样重新
    /// 打开（配置头可含鉴权/秘密，reqwest 默认策略对跨主机 30x 只剥标准
    /// 鉴权头，`X-Api-Key` 等自定义头原样带去目标主机）。构建失败不是纯
    /// 理论形态（rustls CryptoProvider 歧义等，见 BUG-20261114-037/040
    /// 同族实录；oauth.rs 先例：fail-closed 诚实报错）。
    pub fn with_headers(
        url: impl Into<String>,
        header_lines: Vec<String>,
    ) -> Result<Self, TransportError> {
        let client = reqwest::Client::builder()
            // 配置头可含鉴权/秘密（vault 引用现查）——默认跟随重定向会把它
            // 们带去跨主机目标（reqwest 只剥标准四头）。同源跟随/跨源终停
            // （nemesis-utils::http_redirect 单一真相源）。
            .redirect(nemesis_utils::http_redirect::no_cross_host_redirect_policy())
            .build()
            .map_err(|e| {
                TransportError::send_failed(format!(
                    "MCP HTTP client build failed (refusing default client without \
                     cross-host redirect guard — configured auth headers would \
                     follow 30x redirects to other hosts): {}",
                    e
                ))
            })?;
        Ok(Self {
            url: url.into(),
            client,
            session_id: None,
            connected: false,
            header_lines,
            resolved_headers: Vec::new(),
            tools_changed: std::sync::atomic::AtomicBool::new(false),
            inbound: None,
            protocol_version: None,
        })
    }
}

/// 解析 "KEY: VALUE" 头行 → (name, resolved_value)。
///
/// 语法规则单一权威 = `nemesis_config::validate_mcp_header_line`（CLI
/// `mcp add`、Dashboard server.add/update 写入面同源）：缺冒号 / 头名空 /
/// 头名含空白控制字符 / `Mcp-Session-Id` 保留头 / 整值引用名空或带首尾
/// 空格——非法行 loud WARN + 跳过（原文不落日志）。值经
/// `nemesis_config::resolve_secret_field` 现查（vault:/env:/yaml: 引用 +
/// 字面量原样），解析失败 WARN + 跳过该行（不毒化其余行）；同名头（大小
/// 写不敏感）**后行胜**：reqwest `.header()` 是追加语义，鉴权头出现两行
/// 必坏——先在列表里归一。
pub(crate) fn resolved_header_pairs(lines: &[String]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in lines {
        if let Err(reason) = nemesis_config::validate_mcp_header_line(line) {
            tracing::warn!("[mcp.http] 头行非法，跳过（{reason}；原文不落日志）");
            continue;
        }
        let Some((raw_name, raw_value)) = line.split_once(':') else {
            continue; // 校验已保证有冒号；防御臂
        };
        let name = raw_name.trim();
        let field = format!("mcp.headers.{name}");
        match nemesis_config::resolve_secret_field(raw_value.trim(), &field) {
            Ok(value) => {
                // Zeroizing 在此边界解包（本 crate 无 zeroize 直依赖；副本
                // 释放时点由 nemesisbot 侧 secure-alloc 全局分配器兜底擦零）。
                let value = value.as_str().to_string();
                // BUG-20261123-013：解析后真值补校验——validate_mcp_header_line
                // 只验行语法（头名/引用名形态），env:/vault:/yaml: 解析出的
                // 真值（含字面量转义换行）可携带控制字符：原样注入会在每请求
                // 报不点名的 builder error，server 表现为「整 server 挂但看
                // 不出为什么」。与上方「失败行 WARN 跳过不毒化」同哲学：非法
                // 对 WARN 跳过（头名落日志；reason 文案按 SEC-002 不含值）。
                if let Err(reason) = nemesis_utils::header_guard::validate_header_pair(name, &value)
                {
                    tracing::warn!("[mcp.http] 头 {name}: 解析后值非法，跳过（{reason}）");
                    continue;
                }
                if let Some(slot) = out.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
                    slot.1 = value;
                } else {
                    out.push((name.to_string(), value));
                }
            }
            Err(e) => {
                tracing::warn!("[mcp.http] 头 {name}: 值解析失败: {e}（头未注入）");
            }
        }
    }
    out
}

/// 掩码 Debug：头的值永不进 Debug/日志（秘密引用解析后的真值只进 HTTP 请求）。
impl std::fmt::Debug for HttpTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let masked: Vec<(String, String)> = self
            .resolved_headers
            .iter()
            .map(|(n, v)| (n.clone(), format!("<redacted:{} bytes>", v.len())))
            .collect();
        f.debug_struct("HttpTransport")
            .field("url", &self.url)
            .field("session_id", &self.session_id)
            .field("connected", &self.connected)
            .field("header_lines", &self.header_lines.len())
            .field("resolved_headers", &masked)
            .field("protocol_version", &self.protocol_version)
            .finish()
    }
}

#[async_trait]
impl Transport for HttpTransport {
    async fn connect(&mut self) -> Result<(), TransportError> {
        // HTTP is stateless — just mark as connected. 头行现查解析（值可含
        // vault:/env: 引用，每次连接取最新值；失败行 WARN 跳过不毒化）。
        self.resolved_headers = resolved_header_pairs(&self.header_lines);
        self.connected = true;
        Ok(())
    }

    async fn close(&mut self) -> Result<(), TransportError> {
        self.connected = false;
        self.session_id = None;
        // 解析值（可能含凭据真值）随手清空，不挂在长命 transport 上。
        self.resolved_headers.clear();
        Ok(())
    }

    async fn send(
        &mut self,
        request: &TransportRequest,
        timeout_ms: u64,
    ) -> Result<TransportResponse, TransportError> {
        if !self.connected {
            return Err(TransportError::not_connected());
        }

        let effective_timeout = if timeout_ms == 0 {
            30_000u64
        } else {
            timeout_ms
        };
        let timeout_dur = Duration::from_millis(effective_timeout);
        let inbound = self.inbound.clone();
        // B63/B68：装了入站处理器时改手动 deadline——响应流里扫到
        // server→client 请求（如 `elicitation/create`）要等处理器（等用户
        // 在问题卡上作答），reqwest 的整请求超时会在等待中途把响应流掐断
        // （用户还没答，调用先超时失败）。手动 deadline 在等完处理器后外推
        // （封顶 MAX_INBOUND_WAIT_EXTENSION）。未装处理器 = 既有 reqwest
        // 超时路径，行为零变化。
        let deadline = (inbound.is_some()).then(|| tokio::time::Instant::now() + timeout_dur);

        let mut req = self
            .client
            .post(&self.url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            // reqwest 整请求超时：未装处理器 = 既有时间闸；装了处理器则放宽到
            // 「预算 + 回补上限」当硬兜底（真正的时间闸是上方手动 deadline）。
            .timeout(match inbound.as_ref() {
                Some(_) => timeout_dur + MAX_INBOUND_WAIT_EXTENSION,
                None => timeout_dur,
            });

        // 配置头（connect() 已解析现查；同名头已在解析期归一为后行胜，
        // reqwest 的追加语义不会产出重复鉴权头）。
        for (name, value) in &self.resolved_headers {
            req = req.header(name.as_str(), value.as_str());
        }

        // 会话 ID 最后设——server 指派的会话身份不可被配置头覆盖。
        if let Some(ref sid) = self.session_id {
            req = req.header("Mcp-Session-Id", sid);
        }
        // 协议版本头：仅握手协商后被记录才发（MCP 规范 2025-06-18 起的
        // 后续请求要求；未记录 = 旧行为不发）。
        if let Some(ref version) = self.protocol_version {
            req = req.header("MCP-Protocol-Version", version);
        }

        let sending = req.json(request).send();
        let response = match deadline {
            Some(d) => tokio::time::timeout_at(d, sending)
                .await
                .map_err(|_| TransportError::timeout())?,
            None => sending.await,
        }
        .map_err(|e| {
            // BUG-20261202-037：收敛 workspace 真相源（错误串内嵌 URL
            // query 凭据脱敏；补的是实际请求 URL 的脱敏形态）。
            TransportError::send_failed(format!(
                "HTTP request failed: {}",
                nemesis_utils::http_redact::reqwest_error_for_log(&e)
            ))
        })?;

        let status = response.status();
        // Store session ID from response headers——只在成功态捕获
        // （BUG-20261123-028 附带面）：此前在状态判定前无条件覆盖，错误
        // 响应头里若混入 Mcp-Session-Id（反代噪声/重试风暴时 server 回退
        // 头）会顶掉当前活会话 id，后续请求全部 404 触发无谓重握手；且
        // 「带会话 id 的 404 = 过期」分支语义变成先存后清（顺序矛盾）。
        // 会话指派按规范只发生在成功响应（initialize 200）。
        if status.is_success()
            && let Some(sid) = response.headers().get("mcp-session-id")
            && let Ok(s) = sid.to_str()
        {
            self.session_id = Some(s.to_string());
        }
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_lowercase();

        // 202 Accepted — MCP Streamable HTTP 规范保留给通知（无 id 请求）：
        // server 收下消息且**永不会回响应**。带 id 请求收到 202 = 规范违例
        // ——合成空成功会静默吞掉调用（tools/call → 空 CallToolResult 且
        // is_error=false 直喂模型；BUG-20261118-163 已在 client 解析层封住
        // 同形态静默空表，本臂是 transport 层的同纪律收口）。
        if status.as_u16() == 202 {
            if request.id.is_some() {
                return Err(TransportError::send_failed(format!(
                    "MCP protocol violation: HTTP 202 for id-bearing request '{}' \
                     (202 is reserved for notifications; no response will arrive)",
                    request.method
                )));
            }
            let id = request.id.clone().unwrap_or(serde_json::Value::Null);
            return Ok(TransportResponse {
                jsonrpc: "2.0".to_string(),
                id,
                result: Some(serde_json::json!({})),
                error: None,
            });
        }

        if !status.is_success() {
            // R845：错误体**有界摄取**。`response.text()` 无上界——坏服务器
            // /反代的超大错误体（HTML 错误页/垃圾填充）会整包进内存并全量
            // 进错误串；错误串直达日志**与模型上下文**（transport 错误经
            // mcp_discover 原文回给 LLM）。stdio 侧单行响应有 16MB 帽，此
            // 处无帽是摄取不对称面。读帽 256KB（超帽停读——错误路径响应读
            // 完即弃，无背压消费义务），进错误串再 prefix 截 8KB（定性信
            // 息在头部：状态短语/简短 reason；char 边界安全）。
            let body = with_deadline(deadline, capped_error_body(response)).await?;
            // MCP Streamable HTTP 会话生命周期：server 终止会话（重启/过期）
            // 后，对携带 Mcp-Session-Id 的请求按规范回 404。识别「带会话 id
            // 的 404」= 会话过期（无会话 id 的 404 = 端点/路径错，保持旧错误
            // 形态）：清掉本地残留会话 id + 报 session_expired，client 层据此
            // 重握手建新会话。无此识别时已挂载工具在 server 重启后对每个调用
            // 永久 404（无任何层会重握手/重挂载）。
            if status.as_u16() == 404 && self.session_id.is_some() {
                self.session_id = None;
                return Err(TransportError::session_expired());
            }
            return Err(TransportError::send_failed(format!(
                "HTTP {} from MCP server: {}",
                status,
                body.trim()
            )));
        }

        if content_type.contains("text/event-stream") {
            // B68：server→client 请求的回执上下文（best-effort）。
            let replier = SseReplyContext {
                client: &self.client,
                url: &self.url,
                session_id: self.session_id.as_deref(),
                headers: &self.resolved_headers,
                protocol_version: self.protocol_version.as_deref(),
                inbound: inbound.as_ref(),
                deadline,
            };
            // B70：目录变更旗标直通解析层（通知事件在流内被扫到即置位）。
            parse_sse_response(response, Some(&replier), Some(&self.tools_changed)).await
        } else {
            // BUG-20261114-046：成功路径响应体有帽读入——此前 `text()`
            // 整包无界（时间有界但字节无界，快管道超时窗口内 GB 级灌内存）。
            let body = match with_deadline(deadline, capped_response_body(response)).await {
                Ok(Ok(body)) => body,
                Ok(Err(e)) | Err(e) => return Err(e),
            };
            let trimmed = body.trim();
            if trimmed.is_empty() {
                // 同 202 臂：空体成功只对通知（无 id）可容忍（部分 server
                // 对通知回 200 空体而非 202）；带 id 请求 200 却不带
                // JSON-RPC 响应 = 规范违例——合成空成功静默吞调用。
                if request.id.is_some() {
                    return Err(TransportError::send_failed(format!(
                        "MCP protocol violation: empty response body for id-bearing \
                         request '{}' (HTTP 200 must carry a JSON-RPC response)",
                        request.method
                    )));
                }
                let id = request.id.clone().unwrap_or(serde_json::Value::Null);
                return Ok(TransportResponse {
                    jsonrpc: "2.0".to_string(),
                    id,
                    result: Some(serde_json::json!({})),
                    error: None,
                });
            }
            serde_json::from_str(trimmed).map_err(|e| {
                TransportError::send_failed(format!("Failed to parse JSON response: {}", e))
            })
        }
    }

    fn is_connected(&self) -> bool {
        self.connected
    }

    fn take_tools_changed(&self) -> bool {
        self.tools_changed
            .swap(false, std::sync::atomic::Ordering::Relaxed)
    }

    fn set_inbound_handler(&mut self, handler: Option<Arc<dyn InboundRequestHandler>>) -> bool {
        self.inbound = handler;
        true
    }

    fn set_protocol_version(&mut self, version: Option<String>) {
        self.protocol_version = version;
    }

    fn name(&self) -> &str {
        "http"
    }
}

/// Log/model-safe URL rendering: keeps `scheme://host[:port]/path`, masks
/// userinfo, and collapses any query string to `?<redacted>`.
///
/// MCP endpoints routinely carry auth keys in the query (Smithery-style
/// `?key=...`), and reqwest error `Display` embeds the full request URL —
/// without this a failed send leaks the key into error strings that reach
/// BOTH the logs AND the model (transport errors are returned to the LLM
/// verbatim via mcp_discover). 自查 #1 根修.
///
/// 算法已提升 nemesis-utils 真相源（BUG-20261202-037：release_fetch
/// 同族漏网按 006→025 先例收敛），本函数保留签名薄委托。
pub(crate) fn sanitize_url_for_log(url: &str) -> String {
    nemesis_utils::sanitize::sanitize_url_for_log(url)
}

// ---------------------------------------------------------------------------
// 错误体有界摄取（R845）
// ---------------------------------------------------------------------------

/// 错误体读取帽（内存闸；超帽停止消费——错误路径的响应读完即弃，无背压
/// 排干义务）。
const MAX_ERROR_BODY_READ_BYTES: usize = 256 * 1024;
/// 错误体进错误串的上限（错误串直达日志与模型上下文；定性信息在头部）。
const MAX_ERROR_BODY_MESSAGE_BYTES: usize = 8 * 1024;

/// 成功路径响应体帽（BUG-20261114-046）：JSON body 整包 + SSE 未终结事件
/// 缓冲共用。与 stdio 侧 `MAX_RESPONSE_LINE_BYTES`（16MB，单条 JSON-RPC
/// 响应同语义载荷）对称——大工具结果也远低于此，超帽即服务器输出不可信。
/// R845 只收口了错误臂（256KB capped_error_body），成功臂 `text()` 与 SSE
/// `buffer` 此前仍字节无界（reqwest 请求总超时只约束时间，不约束体积——
/// 崩溃/被替换的 MCP 服务器在超时窗口内可把 GB 级 body 灌进网关内存，
/// 与 stdio 16MB 帽注释同款威胁模型）。
const MAX_RESPONSE_BODY_BYTES: usize = 16 * 1024 * 1024;

/// 响应体读取错误映射（SSE chunk / JSON body 共用单一真相源）：reqwest
/// 整请求超时在读体途中到点 → `is_timeout()` 成立 → 诚实 `timeout`（-3，
/// 与 stdio 读循环同形态）；其余读错误 → `send_failed`（-2），串经
/// `reqwest_error_for_log` 脱敏。
///
/// B63 复查修：此前读体错误一律 `send_failed`——流已建立（通知/保活先到）
/// 后整请求超时到点被报成 "SSE read error: error decoding response body"，
/// 超时伪装成解码错误，对模型/用户不可辨。
fn body_read_error(e: reqwest::Error, label: &str) -> TransportError {
    if e.is_timeout() {
        return TransportError::timeout();
    }
    TransportError::send_failed(format!(
        "{label}: {}",
        nemesis_utils::http_redact::reqwest_error_for_log(&e)
    ))
}

/// 手动 deadline 包装（仅装了入站处理器的请求启用：那时 reqwest 整请求
/// 超时已放宽为硬兜底，真正的时间闸在这里——到点 = `TransportError::timeout`，
/// 与 stdio 读循环同形态；`None` = 原样等待，既有 reqwest 超时路径）。
async fn with_deadline<T>(
    deadline: Option<tokio::time::Instant>,
    fut: impl std::future::Future<Output = T>,
) -> Result<T, TransportError> {
    match deadline {
        Some(d) => tokio::time::timeout_at(d, fut)
            .await
            .map_err(|_| TransportError::timeout()),
        None => Ok(fut.await),
    }
}

/// chunk 循环读到 EOF 或读帽（超帽停止消费），prefix 截到消息帽（char 边
/// 界安全，`truncate_bytes_at_boundary` 单一真相源），超帽时尾部加诚实截
/// 断注记。
async fn capped_error_body(mut response: reqwest::Response) -> String {
    let mut bytes: Vec<u8> = Vec::new();
    let mut capped = false;
    while let Ok(Some(chunk)) = response.chunk().await {
        if bytes.len() + chunk.len() > MAX_ERROR_BODY_READ_BYTES {
            let take = MAX_ERROR_BODY_READ_BYTES - bytes.len();
            bytes.extend_from_slice(&chunk[..take]);
            capped = true;
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    let body = String::from_utf8_lossy(&bytes).into_owned();
    let mut body = nemesis_utils::string_utils::truncate_bytes_at_boundary(
        &body,
        MAX_ERROR_BODY_MESSAGE_BYTES,
    )
    .to_string();
    if capped {
        body.push_str("\n…[error body truncated]");
    }
    body
}

/// 成功路径响应体有帽读取（BUG-20261114-046）。超帽 = 诚实 hard error——
/// 成功路径**不得**截断（截断的 JSON 是毒载荷，与错误路径「截断加注记」
/// 的语义分工同 nemesis-utils::http_cap read_error_body/read_body_capped
/// 的既定分层）。
///
/// 不消费 `http_cap::read_body_capped` 的原因：其错误串内嵌 reqwest 原始
/// URL——本文件纪律是所有 reqwest 错误进消息前必须过
/// `nemesis_utils::http_redact::reqwest_error_for_log` 真相源脱敏
/// （BUG-20261202-037；Smithery 风格 `?key=` 查询串密钥不得进日志/模型
/// 上下文，自查 #1）。
async fn capped_response_body(mut response: reqwest::Response) -> Result<String, TransportError> {
    let mut bytes: Vec<u8> = Vec::new();
    loop {
        let chunk = response
            .chunk()
            .await
            .map_err(|e| body_read_error(e, "Failed to read response"))?;
        let Some(chunk) = chunk else { break };
        if bytes.len() + chunk.len() > MAX_RESPONSE_BODY_BYTES {
            return Err(TransportError::send_failed(format!(
                "response body exceeds {} byte cap (server output untrusted)",
                MAX_RESPONSE_BODY_BYTES
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

// ---------------------------------------------------------------------------
// SSE parsing
// ---------------------------------------------------------------------------

/// SSE 流内 server→client 请求的回执上下文（B68）。
///
/// MCP Streamable HTTP：server→client 请求（ping / sampling/roots/
/// elicitation）搭载在本次 POST 的 SSE 响应流里；回执 = 对 endpoint
/// **再 POST** 一条 JSON-RPC 响应（规范允许客户端经 HTTP POST 回应
/// server 发起的请求；内容单一真相源 =
/// [`inbound_reply_envelope`]：装了入站处理器交其处置，否则 `ping` 回空
/// result、其余能力类请求回 `-32601` 错误响应）。携带回 POST 所需的
/// 最小面（client/endpoint/会话与鉴权头/协议版本），`parse_sse_response`
/// 是自由函数拿不到 `self`——经本上下文传入。
struct SseReplyContext<'a> {
    client: &'a reqwest::Client,
    url: &'a str,
    session_id: Option<&'a str>,
    headers: &'a [(String, String)],
    /// 握手协商出的协议版本（回执 POST 同样带 `MCP-Protocol-Version`）。
    protocol_version: Option<&'a str>,
    /// 入站处理器（None = 默认处置）。
    inbound: Option<&'a Arc<dyn InboundRequestHandler>>,
    /// 手动 deadline（装了入站处理器时启用；None = reqwest 整请求超时管
    /// 时间）。
    deadline: Option<tokio::time::Instant>,
}

impl SseReplyContext<'_> {
    /// 对 server→client 请求回执。装了入站处理器 = 先同步 await 其处置
    /// （可以等很久——等用户作答），再按结局 POST；未装 = 默认处置
    /// （`ping` = 空 result；其余 = `-32601 Method not found`，能力未声明）。
    ///
    /// 返回 = 入站处理器的等待时长（未装处理器 = None），调用方据此回补
    /// 读流 deadline（用户没答完不能先超时）。
    ///
    /// 回执 **best-effort**：任何失败只 warn 不上抛——回执失败不该杀正在
    /// 读的响应流（server 可能马上就要吐本次调用的真响应；连接状态交既有
    /// 断链/重握手纪律管）。短超时（5s）防 server 不排 POST 时挂住读流。
    /// 回执 POST 的非 2xx 状态记 warn（可观测：server 拒收回执）。
    async fn reply_to_server_request(
        &self,
        id: &serde_json::Value,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> Option<Duration> {
        let handled = match self.inbound {
            Some(handler) => {
                let started = tokio::time::Instant::now();
                let reply = handler.handle_inbound(method, params).await;
                Some((reply, started.elapsed()))
            }
            None => None,
        };
        let reply = match &handled {
            Some((reply, _)) => reply.clone(),
            None => InboundReply::Default,
        };
        let body = inbound_reply_envelope(id, method, reply);
        let mut req = self.client.post(self.url).json(&body);
        for (name, value) in self.headers {
            req = req.header(name.as_str(), value.as_str());
        }
        if let Some(sid) = self.session_id {
            req = req.header("Mcp-Session-Id", sid);
        }
        if let Some(version) = self.protocol_version {
            req = req.header("MCP-Protocol-Version", version);
        }
        match tokio::time::timeout(Duration::from_secs(5), req.send()).await {
            Ok(Ok(resp)) if !resp.status().is_success() => tracing::warn!(
                method = %method,
                status = %resp.status(),
                "[mcp.http] server rejected reply to server-to-client request (best-effort, continuing)"
            ),
            Ok(Ok(_)) => tracing::debug!(
                method = %method,
                "[mcp.http] replied to server-to-client request"
            ),
            Ok(Err(e)) => tracing::warn!(
                method = %method,
                error = %nemesis_utils::http_redact::reqwest_error_for_log(&e),
                "[mcp.http] failed to POST reply to server-to-client request (best-effort, continuing)"
            ),
            Err(_) => tracing::warn!(
                method = %method,
                "[mcp.http] reply to server-to-client request POST timed out (best-effort, continuing)"
            ),
        }
        handled.map(|(_, waited)| waited)
    }
}

/// Read SSE events from an HTTP response and extract the first JSON-RPC
/// data payload.
///
/// 复查加固：① 事件边界同时识别 `\n\n` 与 `\r\n\r\n`
/// （SSE 规范允许两种行尾；此前只认前者，CRLF 服务器的完成事件永远匹配
/// 不中——响应提取拖到流 EOF，保活型长连接直接撞总超时假死）；② 无
/// `data:` 的事件（keepalive 注释等）跳过继续读，不再硬报错——此前流里
/// 先到一条注释事件就整体失败。
///
/// 加固：③ JSON-RPC **通知**事件（无 `id` 字段——
/// `notifications/progress`、`notifications/message` 等，服务器响应前先推
/// 进度/日志是 MCP 标准行为）跳过继续读。此前对首个 data 载荷直接
/// `from_str:<TransportResponse>`：`id` 是必填字段，通知事件反序列化必炸
/// "missing field `id`"，整个请求硬失败——stdio 侧分类器
/// （`classify_line`）已修的同类问题，HTTP SSE 路径漏配。
async fn parse_sse_response(
    mut response: reqwest::Response,
    replier: Option<&SseReplyContext<'_>>,
    tools_changed: Option<&std::sync::atomic::AtomicBool>,
) -> Result<TransportResponse, TransportError> {
    let mut buffer = String::new();
    // 增量 UTF-8 解码残尾（chunk 边界劈开的多字节字符；BUG-20261109-007：
    // 此前逐 chunk from_utf8_lossy——CJK/emoji 劈在 TCP 分片边界即 U+FFFD，
    // R38 在 nemesis-providers 修过的同族缺陷；判定单一真相源
    // nemesis_utils::sse::push_chunk_incremental）。
    let mut utf8_pending: Vec<u8> = Vec::new();
    // 手动 deadline（装了入站处理器时启用）与等待回补额度：等处理器的
    // 时长外推 deadline，封顶 MAX_INBOUND_WAIT_EXTENSION。
    let mut deadline = replier.and_then(|r| r.deadline);
    let mut wait_budget = MAX_INBOUND_WAIT_EXTENSION;

    loop {
        if let Some((event_text, rest)) = take_complete_event(&buffer) {
            if let Some(json_str) = sse_data_payload(&event_text) {
                match response_payload(&json_str)? {
                    SsePayload::Response(resp) => return Ok(resp),
                    SsePayload::ServerRequest { id, method, params } => {
                        // server→client 请求（B68）：best-effort 回执后继续
                        // 读流——server 立刻降级，不再干等到自己超时。
                        // 装了入站处理器时回执内容 = 其处置结局（如
                        // elicitation 应答），等待时长回补 deadline。
                        if let Some(ctx) = replier {
                            let waited = ctx.reply_to_server_request(&id, &method, params).await;
                            if let (Some(d), Some(waited)) = (deadline.as_mut(), waited) {
                                *d += rebate_wait(waited, &mut wait_budget);
                            }
                        }
                        buffer = rest;
                        continue;
                    }
                    SsePayload::ListChanged => {
                        // B70：目录变更通知——置旗后照常跳过继续读流
                        //（旗标由 client 在本请求往返后取走传播）。
                        if let Some(flag) = tools_changed {
                            flag.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                        tracing::debug!(
                            "[mcp.http] server tool catalog changed notification received"
                        );
                        buffer = rest;
                        continue;
                    }
                    SsePayload::Skipped => {
                        // 通知/垃圾事件：跳过，继续读下一事件。
                        buffer = rest;
                        continue;
                    }
                }
            }
            // 无 data 的事件（keepalive 注释等）：跳过，继续读下一事件。
            buffer = rest;
            continue;
        }

        let chunk = with_deadline(deadline, response.chunk())
            .await?
            .map_err(|e| body_read_error(e, "SSE read error"))?;

        match chunk {
            Some(bytes) => {
                nemesis_utils::sse::push_chunk_incremental(&mut buffer, &mut utf8_pending, &bytes);
                // BUG-20261114-046：未终结事件缓冲同受 16MB 帽——正常流每
                // 个完整事件即被消费排干，buffer 只持有未消费尾；涨破帽 =
                // 单事件迟迟不带终结符（服务器输出不可信），诚实报错。
                if buffer.len() > MAX_RESPONSE_BODY_BYTES {
                    return Err(TransportError::send_failed(format!(
                        "SSE event exceeds {} byte cap without terminator (server output untrusted)",
                        MAX_RESPONSE_BODY_BYTES
                    )));
                }
            }
            None => {
                // EOF：解码残尾（若有）按 lossy 落盘——流已断，尾随不完整
                // 字符不可能再补全，宽容语义与旧实现一致。
                if !utf8_pending.is_empty() {
                    buffer.push_str(&String::from_utf8_lossy(&utf8_pending));
                    utf8_pending.clear();
                }
                // EOF：残留内容按完整事件尽力提取（服务器最后事件不带空行
                // 结尾的宽容路径）。残留是通知/垃圾/无 data = 流已结束且
                // 没有响应——诚实报结束，不再把通知硬解析成
                // "missing field `id`" 的伪失败。
                let trimmed = buffer.trim();
                if !trimmed.is_empty()
                    && let Some(json_str) = sse_data_payload(trimmed)
                {
                    match response_payload(&json_str)? {
                        SsePayload::Response(resp) => return Ok(resp),
                        // EOF 尾 extraction 命中 server→client 请求 = 流已
                        // 断后到达的迟到请求——回执 POST 仍可送达，但流断
                        // 通常意味着会话异常（连接层自有断链/重握手纪律），
                        // 不在此追发。跳过。
                        SsePayload::ServerRequest { .. } => {}
                        // 目录变更通知 / 其余通知：流已结束，旗标置位仍有
                        // 意义（下次请求往返后被取走），但无响应可等——
                        // 落到下方统一的「流结束无数据」错误。
                        SsePayload::ListChanged => {
                            if let Some(flag) = tools_changed {
                                flag.store(true, std::sync::atomic::Ordering::Relaxed);
                            }
                        }
                        SsePayload::Skipped => {}
                    }
                }
                return Err(TransportError::send_failed("SSE stream ended without data"));
            }
        }
    }
}

/// SSE `data:` 载荷的判定结果。
#[derive(Debug)]
enum SsePayload {
    /// 带 `id` 的 JSON-RPC 响应（含错误响应）。
    Response(TransportResponse),
    /// server→client 请求（B68）：携带 id + method + params，由调用方
    /// best-effort 回执（装了入站处理器 = 其处置结局；否则 `ping` 空
    /// result / 其余 `-32601`）后继续读流（回执通道 = 向 endpoint 再
    /// POST 响应）。
    ServerRequest {
        id: serde_json::Value,
        method: String,
        params: Option<serde_json::Value>,
    },
    /// JSON-RPC 通知（无 `id`）或非 JSON 垃圾载荷——跳过（trace 已记）。
    Skipped,
    /// `notifications/tools/list_changed` 通知（B70）：解析层单独分类，
    /// 由调用方置「工具目录变更」旗标后照常跳过（`response_payload` 是
    /// 自由函数拿不到 transport 旗标字段，方法名信息经变体带出）。
    ListChanged,
}

/// 判定 SSE `data:` 载荷类别：无 `id` 字段 = 通知，跳过；
/// `id` + `method` 并存 = server→client 请求（JSON-RPC
/// 响应永不携带 `method`，此前误归响应形态，id 撞车即被吞成空成功）——
/// B68 起抽出 id/method/params 交调用方回执（`ping` 空 result / 其余
/// -32601；此前静默跳过，server 干等到自己超时）；非 JSON = 垃圾，跳过
/// （与 stdio Notification/ServerRequest/Garbage 分类同语义）；带 `id`
/// 无 `method` 但形状非法 = 协议违例，硬报错（保留旧失败面）。
fn response_payload(json_str: &str) -> Result<SsePayload, TransportError> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json_str) else {
        tracing::trace!("[mcp.http] SSE data 非 JSON，跳过");
        return Ok(SsePayload::Skipped);
    };
    if value.get("id").is_none() {
        let method = value
            .get("method")
            .and_then(|m| m.as_str())
            .unwrap_or("unknown");
        // B70：目录变更通知单独分类（旗标由调用方置——本函数是自由函数，
        // 拿不到 transport 字段）；其余通知照旧 trace 跳过。
        if method == "notifications/tools/list_changed" {
            return Ok(SsePayload::ListChanged);
        }
        tracing::trace!(method = %method, "[mcp.http] SSE JSON-RPC notification skipped");
        return Ok(SsePayload::Skipped);
    }
    if let Some(method) = value.get("method").and_then(|m| m.as_str()) {
        return Ok(SsePayload::ServerRequest {
            id: value.get("id").cloned().unwrap_or(serde_json::Value::Null),
            method: method.to_string(),
            params: value.get("params").filter(|p| !p.is_null()).cloned(),
        });
    }
    serde_json::from_value(value)
        .map(SsePayload::Response)
        .map_err(|e| TransportError::send_failed(format!("Failed to parse SSE data: {}", e)))
}

/// Take one complete event from the head of the buffer (returns the event
/// text and the remaining buffer); None when no complete event exists.
///
/// 边界判定单一真相源在 `nemesis_utils::sse::next_event_boundary`
/// （规范行终止 LF/CR/CRLF 三态逐行独立；本处旧内联只认 `\n\n` 与
/// `\r\n\r\n` 两形态，CR-only/混合行尾的 MCP server 零事件解析）。
fn take_complete_event(buffer: &str) -> Option<(String, String)> {
    nemesis_utils::sse::next_event_boundary(buffer)
        .map(|(pos, sep)| (buffer[..pos].to_string(), buffer[pos + sep..].to_string()))
}

/// Join an SSE event's `data:` fields (multi-line concatenated with `\n`);
/// None = the event contains no data field.
fn sse_data_payload(event_text: &str) -> Option<String> {
    let mut data_lines: Vec<&str> = Vec::new();
    for line in event_text.lines() {
        let line = line.trim();
        if let Some(data) = line.strip_prefix("data:") {
            let data = data.trim();
            if !data.is_empty() {
                data_lines.push(data);
            }
        }
        // Silently ignore event:/id:/retry:/comment lines.
    }
    if data_lines.is_empty() {
        None
    } else {
        Some(data_lines.join("\n"))
    }
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests;

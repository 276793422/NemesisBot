//! 统一图片附加（goal T5，真相源 §2 P2.2 + P2.3）。
//!
//! 轮次摄取时两条来源统一处理：
//! 1. `InboundMessage.media` 引用（Telegram 照片 / Web 上传落盘路径；URL 场景 T9 接入）
//! 2. T4 文本提取路径（主场景：用户在提示词里写本地图片路径）
//!
//! **附加 = 一次程序化 file_read 走安全管线**：构造 `read_file` invocation 交
//! `SecurityPlugin::execute`（8 层全跑：注入 → ABAC file_rules → 凭据 → DLP →
//! SSRF → 病毒扫描 → 审计链），允许后读文件算 sha256 并向审计链追加一条
//! path+hash 事件。工作区边界语义：聊天用户点名路径 = 主体意志，附加**不走**
//! 文件工具的 restrict_to_workspace 校验（该开关继续管 agent 自主工具调用，
//! 三态见 tests.rs）；收紧走 file_rules（管线 Layer 3 照常拦截）。
//!
//! 字节水合不在附加时做：附加只产出**路径引用**（历史持久化同 T6 存引用），
//! build_messages 每轮按引用重读文件 → base64（[`hydrate_image_refs`]）。
//! 文件已删/不可读 → 降级占位文本，不静默。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::image_downscale;
use crate::image_path_detector::{self, CandidateStatus, ImagePathCandidate};

/// 水合后的单张图片（build_messages 产出；ProviderAdapter 转 provider
/// ContentPart：文本 part → `[图片: <path>]` 标注 part → 图片 part）。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LlmImage {
    /// 模型可见的标注路径（`[图片: <path>]`）。
    pub path: String,
    /// MIME 类型（image/png 等，由扩展名映射）。
    pub media_type: String,
    /// base64 编码的文件字节。
    pub data: String,
}

/// 成功附加的图片（路径引用形态；base64 水合在 build_messages）。
#[derive(Debug, Clone, PartialEq)]
pub struct AttachedImage {
    /// 用户原始字面量 / media 引用原文。
    pub raw: String,
    /// 解析后的绝对路径（水合按此读取；历史持久化同款字符串）。
    pub resolved: PathBuf,
}

/// 轮次摄取统一附加结果。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AttachOutcome {
    /// 成功附加（去重后；顺序 = 文本出现序 + media 追加序）。
    pub attached: Vec<AttachedImage>,
    /// 失败注记（诚实注明原因；空 = 全部成功）。
    pub notes: Vec<String>,
}

impl AttachOutcome {
    /// 把失败注记合并进轮次文本（诚实注明；全成功时原样返回）。
    pub fn merge_into_text(&self, mut text: String) -> String {
        if self.notes.is_empty() {
            return text;
        }
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        for note in &self.notes {
            text.push_str(note);
            text.push('\n');
        }
        // 去掉末尾多余换行（逐 note 追加产生的最后一个）。
        while text.ends_with('\n') {
            text.pop();
        }
        text
    }

    /// 附加路径引用（进 ConversationTurn.image_refs / StoredMessage.image_refs）。
    pub fn ref_strings(&self) -> Vec<String> {
        self.attached
            .iter()
            .map(|a| a.resolved.to_string_lossy().into_owned())
            .collect()
    }
}

/// 从候选状态提取诚实注记（复用 T4 的 failure_reason 语义）。
fn candidate_note(c: &ImagePathCandidate) -> Option<String> {
    c.failure_reason()
        .map(|reason| format!("[图片未附加: {}]", reason))
}

/// 单路径安全闸 + hash 审计（附加 = 一次程序化 file_read 走管线）。
///
/// - `security`：生产传 SecurityPlugin（feature=security）；None = 管线未挂
///   （security.enabled=false 或 feature 裁剪），闸门直通（与工具调用同语义）。
/// - 允许 → 读文件算 sha256 并向审计链追加 path+hash 事件，返回 Ok(hash)。
/// - 拒绝 → Err(原因)（调用方诚实注明）。
#[cfg(feature = "security")]
fn gate_and_hash(
    security: Option<&nemesis_security::pipeline::SecurityPlugin>,
    path: &Path,
    channel: &str,
) -> Result<String, String> {
    let path_str = path.to_string_lossy().into_owned();
    if let Some(sec) = security {
        let invocation = nemesis_security::types::ToolInvocation {
            tool_name: "read_file".to_string(),
            args: serde_json::json!({ "path": path_str }),
            user: String::new(),
            source: channel.to_string(),
            metadata: std::collections::HashMap::new(),
        };
        let (allowed, deny) = sec.execute(&invocation);
        if !allowed {
            // DenyInfo 结构化回执 → 错误串带 layer 前缀（summary 原文）。
            let msg = match deny {
                Some(info) => {
                    format!("[layer:{}] {}", info.layer, info.summary)
                }
                None => "operation denied by security policy".to_string(),
            };
            return Err(msg);
        }
    }
    // 读文件 + sha256（审计记 hash 不记像素；P4.2 盲区边界同款语义）。
    let bytes = std::fs::read(path).map_err(|e| format!("文件无法读取: {} ({})", path_str, e))?;
    let hash = {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        format!("{:x}", hasher.finalize())
    };
    if let Some(sec) = security
        && let Some(chain) = sec.audit_chain()
    {
        chain.append_observed(
            "image_attach",
            "read_file",
            "",
            channel,
            &path_str,
            "allowed",
            &format!("media attached; sha256={}", hash),
        );
    }
    Ok(hash)
}

/// 非 security 构建的同形闸门（管线整体裁剪 = 闸门直通，仍算 hash 保行为一致）。
#[cfg(not(feature = "security"))]
fn gate_and_hash(_security: Option<()>, path: &Path, _channel: &str) -> Result<String, String> {
    let bytes =
        std::fs::read(path).map_err(|e| format!("文件无法读取: {} ({})", path.display(), e))?;
    let _ = bytes; // 无审计链可记，hash 仅用于统一失败面
    Ok(String::new())
}

/// URL scheme 前缀判定（RFC 3986 §3.1：scheme 大小写不敏感——`HTTP://`
/// 与 `http://` 等价）。字节级前缀比较会把大写形态误判成本地路径引用，
/// 下游假报「文件不存在」（BUG-20261106-034）。
/// 前缀截取走 `str::get`（BUG-20261110-046）：裸 `&url[..scheme.len()]`
/// 在偏移落在多字节字符内部时直接 panic（media.url 用户可控，一条构造
/// 消息即可打崩消息接纳任务）；`get` 返回 None = 非 char 边界 = 不可能
/// 是 ASCII scheme 前缀，false 与语义精确一致。
fn url_has_scheme(url: &str, scheme: &str) -> bool {
    match url.get(..scheme.len()) {
        Some(prefix) => prefix.eq_ignore_ascii_case(scheme),
        None => false,
    }
}

fn is_http_url(url: &str) -> bool {
    url_has_scheme(url, "http://") || url_has_scheme(url, "https://")
}

fn is_data_url(url: &str) -> bool {
    url_has_scheme(url, "data:")
}

/// RFC 3986 §3.1 scheme 语法判定（`ALPHA *( ALPHA / DIGIT / "+" / "-" / "." )
/// "://"`）：带合法 scheme 的引用是 URL 而非本地路径——ftp://、file:// 等非
/// http(s)/data 形态必须按 URL 定性诚实注明（BUG-20261229-017，034 家族
/// 横向补齐：此前静默 kept 当本地路径，下游假报「文件不存在」）。
/// Windows 盘符 `C:\x` 无 `://` 不误伤；`ab中图://x` scheme 段含非 ASCII
/// 字符同样 false（维持本地路径定性，与 046 测试钉行为一致）。
fn has_url_scheme(url: &str) -> bool {
    let Some(idx) = url.find("://") else {
        return false;
    };
    let mut chars = url[..idx].chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// 构建不跟随重定向的下载 client（2026-09-03 二次回归 A1 引入；J2a
/// 2026-09-04 泛化为参数化构建器供 web_fetch 重定向循环复用同一语义）：
/// 共享池默认策略跟随至多 10 跳重定向——SSRF 闸只校验**首跳** URL，
/// `302 → 内网地址` 会绕过闸直接打内网。所有拉取外部 URL 的 client 一律
/// 用 Policy::none（重定向响应走 error_for_status 或由上层循环手动逐跳
/// 复查），不静默放行内网。
///
/// 构建失败 fail-closed（BUG-20261123-028 横向扫）：不再
/// `unwrap_or_default()` 静默回落默认 client——那会把本函数存在的理由
/// （Policy::none = SSRF 首跳语义）连同双超时一起原样丢掉，302 绕闸
/// 打内网的旧洞重新打开。构建失败不是纯理论形态（rustls CryptoProvider
/// 歧义，BUG-20261114-037/040 同族实录；相邻
/// `build_pinned_no_redirect_client` 同为失败返回 None 的 fail-closed 形态）。
pub(crate) fn build_no_redirect_client(
    user_agent: &str,
    connect_timeout: std::time::Duration,
    total_timeout: std::time::Duration,
) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(connect_timeout)
        .timeout(total_timeout)
        .user_agent(user_agent)
        .build()
        .map_err(|e| {
            format!(
                "no-redirect HTTP client build failed (refusing default client \
                 without redirect guard): {e}"
            )
        })
}

/// 不跟随重定向的下载 client（图片预取专用：静态缓存 + 专属 UA/超时）。
/// 构建失败诚实上抛（fail-closed，BUG-20261123-028 横向扫），调用方按
/// 单图失败注记处理，不静默降级为可跟随重定向的默认 client。
fn no_redirect_client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: std::sync::OnceLock<Result<reqwest::Client, String>> =
        std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            build_no_redirect_client(
                "nemesisbot-image-fetch",
                std::time::Duration::from_secs(10),
                std::time::Duration::from_secs(30),
            )
        })
        .as_ref()
        .map_err(std::clone::Clone::clone)
}

/// 按 SSRF 闸验证过的 IP 集**钉死 DNS** 的下载 client 构建器（2026-09-04
/// 四轮盲审 S2；J2a 2026-09-04 参数化供 web_fetch 复用）：闸解析验证过 ≠
/// reqwest 实际连接用的 IP——两次独立解析之间，rebinding 域名（攻击者控
/// DNS、TTL 0）可先答公网 IP 过闸、再答内网/元数据 IP 收连接。
/// `resolve(host, addr)` 把该 host 的全部连接钉在已验证 IP 上，reqwest 不再
/// 发起第二次解析，TOCTOU 关闭。TLS SNI/证书校验仍按原 host（仅钉解析）。
///
/// 构建失败返回 None，调用方回退 [`build_no_redirect_client`]（Policy::none
/// 语义不丢；**绝不**回退到 reqwest 默认 client——默认会跟随重定向，A1 就
/// 回来了）。
// 唯一调用点在 security 布防分支（S2 钉死路径）；feature 裁掉 security 时
// 本函数随之裁掉，不留 dead-code 警告。
#[cfg(feature = "security")]
/// 构造「DNS 钉死 + 禁重定向」的 reqwest client（SSRF 防 rebinding TOCTOU
/// 的另一半——校验过的 IP 直接做 resolve，后续连接不再走 DNS）。
///
/// 行动代理 P0（2026-10-14）起 `pub`：connector_invoke 的 http 绑定是第二
/// 消费点（nemesisbot/connector_tools.rs）——同源实现不复制。
pub fn build_pinned_no_redirect_client(
    url: &str,
    ips: &[std::net::IpAddr],
    user_agent: &str,
    connect_timeout: std::time::Duration,
    total_timeout: std::time::Duration,
) -> Option<reqwest::Client> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_string();
    let port = parsed
        .port_or_known_default()
        .unwrap_or(if parsed.scheme() == "https" { 443 } else { 80 });
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(connect_timeout)
        .timeout(total_timeout)
        .user_agent(user_agent);
    for ip in ips {
        builder = builder.resolve(&host, std::net::SocketAddr::new(*ip, port));
    }
    builder.build().ok()
}

/// 图片预取专用的钉死 DNS client（静态 UA/超时的薄包装）。
#[cfg(feature = "security")]
fn pinned_no_redirect_client(url: &str, ips: &[std::net::IpAddr]) -> Option<reqwest::Client> {
    build_pinned_no_redirect_client(
        url,
        ips,
        "nemesisbot-image-fetch",
        std::time::Duration::from_secs(10),
        std::time::Duration::from_secs(30),
    )
}

/// BUG-20261204-014：重定向注记构造（双侧脱敏）——Location 是服务端控制
/// 内容（签名重定向 `Location: https://cdn/…?token=…` 的 query 凭据与 url
/// 同罪；图片管线无任意外部文本通道，本注记是唯一入口）。
fn redirect_note(url: &str, location: &str) -> String {
    format!(
        "[图片未附加: URL 重定向未跟随（防 SSRF 绕过）{} → {}]",
        nemesis_utils::sanitize::sanitize_url_for_log(url),
        nemesis_utils::sanitize::sanitize_url_for_log(location),
    )
}

/// （多模态 goal 2026-09-03） URL media 预取——把 http(s) 引用改为本地
/// 路径引用，随后统一走同步附加链（验真/安全闸/hash 审计/去重/历史持久化
/// 全复用，URL 项不新增旁路）。
///
/// 每条 URL 依次过：
/// 1. **SSRF 闸**（安全管线 Layer 6 同一真相源 `ssrf::Guard`——DNS 解析后
///    校验回环/内网/链路本地/元数据端点；guard=None（feature 裁剪 / 插件未
///    挂 / ssrf 层配置关闭）直通，与 [`gate_and_hash`] 的三态语义一致）；
///    2026-09-04 四轮盲审 S2：验证过的 IP 集会**钉死**到下载 client（防
///    rebinding 域名在闸解析与实际连接之间换答案）；
/// 2. **下载**（不跟随重定向的专用 client：30s 请求超时 + UA；S1：流式
///    读取 + 25MB 硬上限，不再整包进内存）；
/// 3. **验真**：非空、magic byte（与落盘图片同一张签名表）。
///
/// 通过 → 落 `uploads_dir/url_{hash8}_{millis}.{ext}` 并改写为路径引用；
/// 失败 → 诚实注明 `[图片未附加: ...]` 并从 media 中移除（调用方合并注记）。
/// 同批同 URL 只拉一次（复用同一落盘路径，附加层照常跨来源去重）。
/// BUG-20261204-014：全部失败注记与成功日志的 URL 显示形态过脱敏
/// （046 同罪横扫收尾，逻辑判定仍用原始 url）。
pub async fn fetch_url_media(
    media: &[nemesis_types::channel::MediaAttachment],
    uploads_dir: &Path,
    #[cfg(feature = "security")] ssrf_guard: Option<&nemesis_security::ssrf::Guard>,
    #[cfg(not(feature = "security"))] ssrf_guard: Option<()>,
) -> (Vec<nemesis_types::channel::MediaAttachment>, Vec<String>) {
    use nemesis_types::channel::MediaAttachment;

    let _ = ssrf_guard;
    let mut kept = Vec::new();
    let mut notes = Vec::new();
    // 同批 URL 去重：同 URL 只拉一次，复用同一落盘路径。
    let mut fetched: std::collections::HashMap<String, PathBuf> = std::collections::HashMap::new();
    let mut dir_ready = false;

    // F-K（2026-09-04 四轮盲审）：每消息张数上限必须在**下载前**生效——
    // 先全量下载落盘再被 D6 丢弃 = 磁盘/带宽白烧（API 调用方可发任意长的
    // media 数组，前端 8 张上限只管 UI）。溢出聚合一条诚实注记（与 D6
    // 先到先得同语义）。
    let mut media: Vec<MediaAttachment> = media.to_vec();
    if media.len() > image_path_detector::MAX_IMAGES_PER_MESSAGE {
        let max = image_path_detector::MAX_IMAGES_PER_MESSAGE;
        let dropped = media.len() - max;
        media.truncate(max);
        notes.push(format!(
            "[图片未附加: 媒体引用数量超过每消息上限 {max}，仅处理前 {max} 条（弃 {dropped} 条）]"
        ));
    }

    for m in &media {
        let url = m.url.trim();
        // （2026-09-04 四轮盲审） 内联 base64（MediaAttachment.data）与
        // data: URI 不在设计面内（media 形态 = {id}|{path}|http(s) URL），
        // 诚实注明而非静默丢/当路径误报文件不存在。
        if url.is_empty() || is_data_url(url) {
            if m.data.is_some() || is_data_url(url) {
                notes.push(
                    "[图片未附加: 暂不支持内联 data 图片引用（请改用文件路径、上传或 URL）]"
                        .to_string(),
                );
            }
            continue;
        }
        if !is_http_url(url) {
            if has_url_scheme(url) {
                // BUG-20261229-017（034 定性纪律同族）：ftp://、file:// 等带
                // scheme 引用是 URL 不是本地路径——诚实注明不支持，不静默
                // kept 让下游假报「文件不存在」（路径定性）。
                notes.push(format!(
                    "[图片未附加: 暂不支持该 URL scheme: {}]",
                    nemesis_utils::sanitize::sanitize_url_for_log(url)
                ));
                continue;
            }
            // 本地路径引用（落盘产物 / 用户点名路径）原样保留。
            kept.push(m.clone());
            continue;
        }
        if let Some(path) = fetched.get(url) {
            kept.push(MediaAttachment {
                media_type: "image".to_string(),
                url: path.to_string_lossy().into_owned(),
                data: None,
            });
            continue;
        }
        // BUG-20261204-014：全部失败注记的 URL 显示形态统一过脱敏（046 只
        // 收敛了 send/status 两臂；注记进模型上下文+会话日志，URL query
        // 凭据不进注记，与 046 同罪同治）。逻辑判定仍用原始 url。
        let url_disp = nemesis_utils::sanitize::sanitize_url_for_log(url);

        // 1) SSRF 闸（Layer 6 同源 Guard；None = 直通，同管线三态语义）。
        //    S2（2026-09-04 四轮盲审）：验证过的 IP 取回并钉死到下载
        //    client（防 DNS rebinding TOCTOU——见 pinned_no_redirect_client
        //    文档）。Ok(空)=闸关/白名单直通（共享 client 正常解析）。
        #[cfg(feature = "security")]
        let pinned_client: Option<reqwest::Client> = if let Some(guard) = ssrf_guard {
            match guard.resolve_and_validate_collect(url) {
                Ok(ips) if ips.is_empty() => None,
                Ok(ips) => pinned_no_redirect_client(url, &ips),
                Err(e) => {
                    notes.push(format!("[图片未附加: SSRF 拦截 {} ({})]", url_disp, e));
                    continue;
                }
            }
        } else {
            None
        };
        #[cfg(not(feature = "security"))]
        let pinned_client: Option<reqwest::Client> = None;
        let client = match &pinned_client {
            Some(c) => c,
            // None 两臂语义（勿再写成 fail-closed——真实形态见
            // build_pinned_no_redirect_client 契约「构建失败返回 None，
            // 调用方回退 build_no_redirect_client」）：
            // ① 闸关/白名单直通（Ok 空 ips）→ 共享 client 正常解析，正确；
            // ② pinned 构建失败（Ok 非空 ips）→ 同样落到本臂 = 回退
            //    **未钉死** no-redirect client：Policy::none 语义保留
            //    （302 绕闸防线在），但钉死丢失 = 该罕见分支 rebinding
            //    TOCTOU 窗口重开（共享契约刻意的可用性权衡，web.rs
            //    hop_client unwrap_or_else(plain) 同形）；
            // ③ 共享 client 也构建失败 → 本图诚实注记跳过（这才是不跟随
            //    可跟随重定向默认 client 的 fail-closed，BUG-20261123-028）。
            None => match no_redirect_client() {
                Ok(c) => c,
                Err(e) => {
                    notes.push(format!(
                        "[图片未附加: 下载 client 构建失败 {} ({})]",
                        url_disp, e
                    ));
                    continue;
                }
            },
        };

        // 2) 下载（不跟随重定向的专用 client：30s 超时兜底 + SSRF 首跳语义
        // 不被 302 绕过，见 no_redirect_client 文档）。
        let resp = match client.get(url).send().await {
            Ok(r) => r,
            Err(e) => {
                // BUG-20261202-046：注记 URL+reqwest 错误串过脱敏（预签名
                // URL query 凭据不进模型上下文/审计）。
                notes.push(format!(
                    "[图片未附加: URL 拉取失败 {} ({})]",
                    nemesis_utils::sanitize::sanitize_url_for_log(url),
                    nemesis_utils::http_redact::reqwest_error_for_log(&e)
                ));
                continue;
            }
        };
        let mut resp = match resp.error_for_status() {
            Ok(r) => r,
            Err(e) => {
                notes.push(format!(
                    "[图片未附加: URL 拉取失败 {} ({})]",
                    nemesis_utils::sanitize::sanitize_url_for_log(url),
                    nemesis_utils::http_redact::reqwest_error_for_log(&e)
                ));
                continue;
            }
        };
        // A1（2026-09-03 二次回归）：重定向不跟随——client 已设 Policy::none()
        //（SSRF 闸只校验首跳 URL，302 → 内网地址会绕过闸直打内网；且
        // error_for_status 只拒 4xx/5xx，3xx 会漏过）。重定向响应在此显式
        // 诚实注明失败，不读其 body、不放行。
        if resp.status().is_redirection() {
            let location = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("?");
            notes.push(redirect_note(url, location));
            continue;
        }
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();

        // S1（2026-09-04 四轮盲审）：流式读取 + 硬上限——旧实现 `resp.bytes()`
        // 先把整个 body 读进内存再看大小，远程可借大 body（30s 窗口内 GB 级）
        // 撑爆网关内存。现在：Content-Length 预检（超限未下载即拒）→ 分块
        // 累计（累计超限立即中止），内存占用恒 ≤ 25MB + 单块。
        if let Some(len) = resp
            .content_length()
            .filter(|&len| len > image_path_detector::MAX_IMAGE_BYTES)
        {
            notes.push(format!(
                "[图片未附加: 图片超过 25MB 上限 (Content-Length {len} 字节): {}]",
                url_disp
            ));
            continue;
        }
        let mut bytes: Vec<u8> = Vec::new();
        let mut read_err: Option<reqwest::Error> = None;
        let mut overflow = false;
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    if bytes.len() as u64 + chunk.len() as u64
                        > image_path_detector::MAX_IMAGE_BYTES
                    {
                        overflow = true;
                        break;
                    }
                    bytes.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(e) => {
                    read_err = Some(e);
                    break;
                }
            }
        }
        if let Some(e) = read_err {
            // BUG-20261204-014：读体错误串同样嵌 URL（046 同罪），过真相源。
            notes.push(format!(
                "[图片未附加: URL 响应读取失败 {} ({})]",
                url_disp,
                nemesis_utils::http_redact::reqwest_error_for_log(&e)
            ));
            continue;
        }
        if overflow {
            notes.push(format!(
                "[图片未附加: 图片超过 25MB 上限（流式读取中止）: {}]",
                url_disp
            ));
            continue;
        }

        // 3) 验真：非空 + magic（与落盘图片同一张签名表）。
        //    （大小上限已由上方流式读取保证恒 ≤ 25MB，不再重复检查。）
        if bytes.is_empty() {
            notes.push(format!("[图片未附加: URL 响应为空 {}]", url_disp));
            continue;
        }
        if !image_path_detector::sniff_magic(&bytes) {
            notes.push(format!("[图片未附加: URL 内容不是图片 {}]", url_disp));
            continue;
        }

        // 4) 落盘：url_{hash8(url)}_{millis}.{ext}（hash8 防碰撞可读前缀）。
        // 扩展名（2026-09-03 二次回归 C3）：magic 已验真 → 优先按内容签名表
        // 定扩展名（Content-Type 可伪造/缺失、URL 后缀可说谎）；URL 后缀只作
        // 兜底可读性（理论上 magic 过了而签名表没匹配上的形态不存在，
        // ext_from_magic 与 sniff_magic 同表——防御式兜底）。
        let ext = image_path_detector::ext_from_magic(&bytes)
            .map(str::to_string)
            .unwrap_or_else(|| pick_url_ext(url, &content_type));
        let hash8: String = {
            use sha2::{Digest, Sha256};
            let mut h = Sha256::new();
            h.update(url.as_bytes());
            format!("{:x}", h.finalize())[..8].to_string()
        };
        let dest = uploads_dir.join(format!(
            "url_{}_{}.{}",
            hash8,
            chrono::Utc::now().timestamp_millis(),
            ext
        ));
        if !dir_ready {
            if let Err(e) = std::fs::create_dir_all(uploads_dir) {
                notes.push(format!(
                    "[图片未附加: 创建 uploads 目录失败: {} ({})]",
                    e, url_disp
                ));
                continue;
            }
            dir_ready = true;
        }
        if let Err(e) = std::fs::write(&dest, &bytes) {
            notes.push(format!("[图片未附加: 落盘失败 {} ({})]", url_disp, e));
            continue;
        }
        tracing::info!(
            // BUG-20261204-014：info 级落日志文件，URL query 凭据不进日志。
            url = %url_disp,
            file = %dest.display(),
            "[ImageAttach] URL image fetched"
        );

        let path = dest;
        fetched.insert(url.to_string(), path.clone());
        kept.push(MediaAttachment {
            media_type: "image".to_string(),
            url: path.to_string_lossy().into_owned(),
            data: None,
        });
    }

    (kept, notes)
}

/// URL 图片的扩展名推断：URL 路径扩展名（白名单内优先）→ Content-Type 映射
/// → 兜底 jpg（magic 嗅探已在前，扩展名只影响落盘可读性）。
fn pick_url_ext(url: &str, content_type: &str) -> String {
    let whitelist = ["png", "jpg", "jpeg", "webp", "gif"];
    if let Some(name) = url.split(['/', '?']).rev().find(|s| s.contains('.')) {
        let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        if whitelist.contains(&ext.as_str()) {
            return ext;
        }
    }
    for (ct, ext) in [
        ("image/png", "png"),
        ("image/jpeg", "jpg"),
        ("image/webp", "webp"),
        ("image/gif", "gif"),
    ] {
        if content_type.contains(ct) {
            return ext.to_string();
        }
    }
    "jpg".to_string()
}

/// 轮次摄取统一附加入口（loop.rs process_admitted / steer 路径调用）。
///
/// 来源 1：文本提取路径（检测器，验真已含存在性/大小/magic/去重）。
/// 来源 2：`media` 引用——本地路径（T7 Telegram / T8 Web 上传 / T9 URL 预取
///         落盘产物；URL 须先经 [`fetch_url_media`] 预取，本同步入口不拉
///         网络，直接收到 URL 属调用方误用，诚实注明）。
/// 两来源统一过安全闸 + 跨来源去重（解析路径大小写不敏感）。
/// 张数上限：两来源合计 ≤[`image_path_detector::MAX_IMAGES_PER_MESSAGE`]，
/// 超出部分不附加、聚合成一条诚实注记（先到先得：文本出现序 → media 追加序）。
///
/// （devtool-upgrade 阶段 6） `downscale_uploads = Some(uploads 目录)` 时，
/// 超限候选（>25MB 或最长边 >8000px）先过降采样闸（[`image_downscale`]），
/// 产物（uploads 内容寻址 `down_*.jpg`）替代原图走后续同一验真/闸门链；
/// `None`（`agents.image_downscale` 关）= 原 25MB 硬拒绝行为，零变化。
pub fn attach_turn_images(
    text: &str,
    media: &[nemesis_types::channel::MediaAttachment],
    workspace_dir: Option<&Path>,
    downscale_uploads: Option<&Path>,
    channel: &str,
    #[cfg(feature = "security")] security: Option<&nemesis_security::pipeline::SecurityPlugin>,
    #[cfg(not(feature = "security"))] security: Option<()>,
) -> AttachOutcome {
    let mut outcome = AttachOutcome::default();
    let mut seen: HashSet<String> = HashSet::new();
    let mut overflow: Vec<String> = Vec::new();

    // 来源 1：文本提取路径。非 Ok 候选按 failure_reason 诚实注明。
    for candidate in image_path_detector::detect_image_paths(text, workspace_dir) {
        // R841（J6 次序副作用根修）：降采样闸只在**验真链会放行或需要它
        // 救回**的候选上先行（Ok / TooLarge）。NotFound / NotImage /
        // Unreadable 直走 canonical 诚实注记——降采样闸的错误文案（元数
        // 据读取/格式嗅探）不得顶替验真链诊断：同一失败面的注记词表不随
        // `agents.image_downscale` 开关翻转（默认开 = 生产常态，J6 引入
        // 后所有NotFound候选的「文件不存在」都被顶替成元数据错误文案）。
        let gate_eligible = candidate.is_attachable()
            || matches!(candidate.status, CandidateStatus::TooLarge { .. });
        let mut resolved = candidate.resolved.clone();
        if gate_eligible {
            match image_downscale::downscale_gate(&candidate.resolved, downscale_uploads) {
                Ok(image_downscale::GateVerdict::Replaced {
                    path,
                    from_bytes,
                    to_bytes,
                    longest_side,
                }) => {
                    outcome.notes.push(format!(
                        "[图片已降采样: {} ({}→{} 字节, 最长边 {}px)]",
                        candidate.resolved.display(),
                        from_bytes,
                        to_bytes,
                        longest_side
                    ));
                    resolved = path;
                }
                Ok(image_downscale::GateVerdict::Keep) => {}
                Err(reason) => {
                    outcome
                        .notes
                        .push(format!("[图片未附加: {}: {}]", reason, candidate.raw));
                    continue;
                }
            }
        }
        // 降采样产物本身合法（闸内产出 ≤8MB JPEG）→ 跳过原图 attachable 判定。
        let downsampled = resolved != candidate.resolved;
        if !downsampled && !candidate.is_attachable() {
            if let Some(note) = candidate_note(&candidate) {
                outcome.notes.push(note);
            }
            continue;
        }
        let key = image_path_detector::dedup_key(&resolved);
        if !seen.insert(key) {
            continue;
        }
        if outcome.attached.len() >= image_path_detector::MAX_IMAGES_PER_MESSAGE {
            overflow.push(candidate.raw);
            continue;
        }
        match gate_and_hash(security, &resolved, channel) {
            Ok(_) => outcome.attached.push(AttachedImage {
                raw: candidate.raw,
                resolved,
            }),
            Err(reason) => outcome.notes.push(format!("[图片未附加: {}]", reason)),
        }
    }

    // 来源 2：media 引用。
    for m in media {
        let url = m.url.trim();
        if url.is_empty() {
            continue;
        }
        if is_http_url(url) {
            // 防御分支：生产路径（loop.rs）已先经 fetch_url_media 预取，
            // 这里收到 URL 属调用方误用（本同步入口不拉网络），诚实注明。
            // 注记 URL 过脱敏（BUG-20261229-017，014 同罪对齐：注记进模型
            // 上下文+会话日志，query/userinfo 凭据不进注记）。
            outcome.notes.push(format!(
                "[图片未附加: URL 引用未经 fetch_url_media 预取 ({})]",
                nemesis_utils::sanitize::sanitize_url_for_log(url)
            ));
            continue;
        }
        if is_data_url(url) {
            // 与 fetch_url_media 的 data 臂同分类面（BUG-20261106-034
            // 横向补齐）：直投 attach 的 data URI 同样诚实注明，不落
            // 「文件不存在」路径定性假报。
            outcome.notes.push(
                "[图片未附加: 暂不支持内联 data 图片引用（请改用文件路径、上传或 URL）]"
                    .to_string(),
            );
            continue;
        }
        if has_url_scheme(url) {
            // BUG-20261229-017（034 家族同族位点）：ftp://、file:// 等带
            // scheme 引用按 URL 定性诚实注明，不得落「文件不存在」路径定性。
            outcome.notes.push(format!(
                "[图片未附加: 暂不支持该 URL scheme: {}]",
                nemesis_utils::sanitize::sanitize_url_for_log(url)
            ));
            continue;
        }
        // 本地路径引用（落盘产物）：与文本候选同一验真 + 闸门链。
        // R841：验真**先行**（canonical 注记不顶替，同文本来源），降采样
        // 闸只对 Ok / TooLarge 候选接入——J6 闸先行的次序副作用同根修。
        let path = PathBuf::from(url);
        let mut status = image_path_detector::verify(&path);
        let mut attached_path = path.clone();
        if matches!(
            status,
            CandidateStatus::Ok { .. } | CandidateStatus::TooLarge { .. }
        ) {
            match image_downscale::downscale_gate(&path, downscale_uploads) {
                Ok(image_downscale::GateVerdict::Replaced {
                    path: product,
                    from_bytes,
                    to_bytes,
                    longest_side,
                }) => {
                    outcome.notes.push(format!(
                        "[图片已降采样: {} ({}→{} 字节, 最长边 {}px)]",
                        path.display(),
                        from_bytes,
                        to_bytes,
                        longest_side
                    ));
                    attached_path = product;
                    // 产物由闸产出（合法 ≤8MB JPEG），以 best-effort 尺寸的
                    // Ok 状态替代原图 verify 状态走下方 match。
                    status = CandidateStatus::Ok {
                        size: std::fs::metadata(&attached_path)
                            .map(|m| m.len())
                            .unwrap_or(0),
                    };
                }
                Ok(image_downscale::GateVerdict::Keep) => {}
                Err(reason) => {
                    outcome
                        .notes
                        .push(format!("[图片未附加: {}: {}]", reason, url));
                    continue;
                }
            }
        }
        match status {
            CandidateStatus::Ok { .. } => {
                let key = image_path_detector::dedup_key(&attached_path);
                if !seen.insert(key) {
                    continue;
                }
                if outcome.attached.len() >= image_path_detector::MAX_IMAGES_PER_MESSAGE {
                    overflow.push(url.to_string());
                    continue;
                }
                match gate_and_hash(security, &attached_path, channel) {
                    Ok(_) => outcome.attached.push(AttachedImage {
                        raw: url.to_string(),
                        resolved: attached_path,
                    }),
                    Err(reason) => outcome.notes.push(format!("[图片未附加: {}]", reason)),
                }
            }
            other => {
                let reason = match other {
                    CandidateStatus::NotFound => "文件不存在".to_string(),
                    CandidateStatus::TooLarge { size } => {
                        format!("图片超过 25MB 上限 ({} 字节)", size)
                    }
                    CandidateStatus::NotImage { magic_hex } => {
                        format!("文件内容不是图片（文件头 {}）", magic_hex)
                    }
                    _ => "文件无法读取".to_string(),
                };
                outcome
                    .notes
                    .push(format!("[图片未附加: {}: {}]", reason, url));
            }
        }
    }

    // 张数上限溢出：聚合成一条诚实注记（列表 = 被忽略的原文，按忽略序）。
    if !overflow.is_empty() {
        outcome.notes.push(format!(
            "[图片未附加: 超过每消息 {} 张上限，已忽略 {} 张: {}]",
            image_path_detector::MAX_IMAGES_PER_MESSAGE,
            overflow.len(),
            overflow.join(", ")
        ));
    }

    outcome
}

/// 水合：路径引用 → base64 图片（build_messages 每轮重建时调用，T6 语义）。
///
/// 每个引用重验真（存在/≤25MB/magic）后读取 → base64；失败引用降级为占位
/// 文本行 `[图片已失效: <path>]`（调用方追加进消息文本），不静默、不炸。
/// 返回 (成功水合的图片, 失效占位行)。
pub fn hydrate_image_refs(refs: &[String]) -> (Vec<LlmImage>, Vec<String>) {
    hydrate_image_refs_in(refs, None)
}

/// 带会话 home 回退查找的水合（⑥ 会话资产区，2026-11-12）。
///
/// `fallback_home` = 自会话资产区 home（build_messages 按 session_key 解析
/// 注入）：字面路径**不存在**（`NotFound`）时在 home 下找同名相对文件命中
/// 即改用——fork copy-on-fork 语义：分叉点前的资产已整树复制进新 home，
/// 源路径失效（TTL 清扫/删除）后自 home 副本命中，历史图片不假死。
/// 命中条限定两类会话资产目录（uploads/images 段）；其余失败形态（超大/
/// 非图/不可读）不兜底——fork 是字节复制，同形副本结果一致，兜底只换
/// 查询开销。`None` / 无候选 / 候选验真不过 → 现有占位降级，行为零变化。
///
/// `LlmImage.path` 恒记**原引用**（不记候选路径）：快照派生与后续轮字节
/// 稳定不受 fallback 物理文件切换扰动（同 fork 字节副本，水合产物一致）。
pub fn hydrate_image_refs_in(
    refs: &[String],
    fallback_home: Option<&Path>,
) -> (Vec<LlmImage>, Vec<String>) {
    let mut images = Vec::new();
    let mut placeholders = Vec::new();
    for raw in refs {
        let path = PathBuf::from(raw);
        let fail = || format!("[图片已失效: {}]", raw);
        let mut status = image_path_detector::verify(&path);
        let mut effective = path;
        if let CandidateStatus::NotFound = status
            && let Some(cand) =
                fallback_home.and_then(|home| home_fallback_candidate(home, &effective))
        {
            status = image_path_detector::verify(&cand);
            effective = cand;
        }
        match status {
            CandidateStatus::Ok { .. } => {
                let Some(media_type) = image_path_detector::media_type_for_path(&effective) else {
                    placeholders.push(fail());
                    continue;
                };
                match std::fs::read(&effective) {
                    Ok(bytes) => {
                        use base64::Engine as _;
                        images.push(LlmImage {
                            path: raw.clone(),
                            media_type: media_type.to_string(),
                            data: base64::engine::general_purpose::STANDARD.encode(&bytes),
                        });
                    }
                    Err(_) => placeholders.push(fail()),
                }
            }
            _ => placeholders.push(fail()),
        }
    }
    (images, placeholders)
}

/// home 回退候选定位：在原路径组件中找 `uploads` / `images` 资产段，取该
/// 段起的相对形态拼到 session home 下（`…/uploads/x.png` →
/// `<home>/uploads/x.png`）。两段都出现时取**最后**一段（更深的段更贴近
/// home 内真实位置）。无资产段 = None。
fn home_fallback_candidate(home: &Path, raw: &Path) -> Option<PathBuf> {
    let comps: Vec<_> = raw.components().collect();
    let idx = comps
        .iter()
        .rposition(|c| matches!(c.as_os_str().to_str(), Some("uploads" | "images")))?;
    Some(
        home.join(
            comps[idx..]
                .iter()
                .map(|c| c.as_os_str())
                .collect::<PathBuf>(),
        ),
    )
}

#[cfg(test)]
mod tests;

// 覆盖率补充测试（URL 预取失败面 / 钉死 client / 降采样接入）。
#[cfg(test)]
mod cov_tests;

// Wave6B 覆盖率收尾批次（SSRF Guard 三态接入 / pick_url_ext 决策表 /
// 降采样错误注记 / media 闸拒绝与不可读）。
#[cfg(test)]
mod cov2_tests;

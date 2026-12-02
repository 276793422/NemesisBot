//! 出站 HTTP 代理（deny-by-default）。
//!
//! 安全形态（对齐宿主 SSRF 闸精神）：
//! - manifest `permissions.egress` 无 allowlist → 能力整体关闭（no-permission）；
//! - allowlist **精确域名匹配**（大小写不敏感；`host:port` 形态钉端口，
//!   无端口 = 任意端口；不做子域名泛化——通配必须显式逐条列出。IPv6 条目
//!   用 bracketed 形态 `[:1]:8080` 钉端口、裸 `[:1]` / `2001:db8:9`
//!   任意端口—— 修复前钉端口条目对 IPv6 主机永不命中）；
//! - `allow-private` 默认 false：解析出的 IP 落私网/回环/链路本地/ULA → 拒绝；
//! - **DNS 钉地址**：解析一次，reqwest `.resolve()` 钉死——请求期 DNS 重绑
//!   （rebinding）不成立；重定向 `Policy::none()`（跟重定向绕 allowlist 不成立）；
//! - 响应体超限（默认 1MB）截断丢弃（status/headers 照常回传 + budget-exceeded
//!   语义留待 v2 结构化；v1 截断即截断，诚实无注记通道——body 是字节面）。

use crate::limits::PluginLimits;

/// 出站请求（crate 内中立形态；两 world bindgen record 互转）。
#[derive(Debug, Clone)]
pub struct EgressRequest {
    /// HTTP 方法（GET/POST/…；非法值拒绝）。
    pub method: String,
    /// 绝对 URL（http/https）。
    pub url: String,
    /// 请求头（宿主追加 User-Agent；Authorization 里的 vault 值由 guest 负责）。
    pub headers: Vec<(String, String)>,
    /// 请求体。
    pub body: Option<Vec<u8>>,
}

/// 出站响应（中立形态）。
#[derive(Debug, Clone)]
pub struct EgressResponse {
    /// 状态码。
    pub status: u16,
    /// 响应头。
    pub headers: Vec<(String, String)>,
    /// 响应体（超限已截断丢弃 → 空体；status 照常）。
    pub body: Vec<u8>,
}

/// 出站策略（从 manifest permissions 物化；proxy 由实例配置 `proxy` 键
/// 注入——registry build_frame 每帧现读）。
#[derive(Debug, Clone, Default)]
pub struct EgressPolicy {
    /// 能力总开关（allowlist 非空才开）。
    pub enabled: bool,
    /// 精确域名/域名:端口 allowlist。
    pub allowlist: Vec<String>,
    /// 允许私网/回环目标（默认 false；测试场景对 127.0.0.1 显式开）。
    pub allow_private: bool,
    /// 出站代理 URL（`http://`/`socks5h://`；None = 直连现行为）。配置
    /// 在场 = DNS 解析/私网闸/钉地址整体移交代理侧（socks5h 语义——企业
    /// 内网域名本机不可解析正是代理存在的理由；allowlist 仍钉真实目标
    /// base_url，代理隧道内的可达性是操作员配置代理时的信任决策）。
    pub proxy: Option<String>,
}

impl EgressPolicy {
    /// 从 manifest permissions 构建（allowlist 空 = enabled=false）。
    #[must_use]
    pub fn from_permissions(allowlist: Vec<String>, allow_private: bool) -> Self {
        let enabled = !allowlist.is_empty();
        Self {
            enabled,
            allowlist: allowlist.into_iter().map(|s| s.to_lowercase()).collect(),
            allow_private,
            proxy: None,
        }
    }
}

/// egress allowlist 中的 `{{config.<key>}}` 整条目 token 渲染（
/// 自持写通道批）：实例配置（schema 缺省值 ∪ 操作员覆盖）解析出真实
/// host/host:port，配置缺席 = 该条目丢弃（deny-by-default 不破——allowlist
/// 空 = 能力整体关闭）。字面条目原样保留；`{{` 混入非整条目 token 形态的
/// 字符串在此兜底丢弃（manifest validate 已 loud 拒，这里是防御性静默）。
///
/// 解析出的值允许完整 URL 形态（自持故事操作员贴的自然是
/// `http://host:port`——demo 实证：scheme 前缀混进 host 段会让
/// [`allowlisted`] 永不匹配）：提取 host[:port] 进 allowlist——显式端口
/// → `host:port` 条目，scheme 默认端口（URL 无显式端口）→ 裸 host 条目
/// （裸 host 条目全端口匹配是既有条目语法；钉端口语义由操作员在 URL
/// 里带显式端口表达）。畸形 URL / 无 host / IPv6 带显式端口（host 含
/// `:`，[`allowlisted`] 的端口臂与精确臂都接不住——条目语法无法表达，
/// 丢弃从严）= 条目丢弃。
#[must_use]
pub fn render_egress_tokens(
    allowlist: &[String],
    config: &std::collections::BTreeMap<String, String>,
) -> Vec<String> {
    allowlist
        .iter()
        .filter_map(|entry| {
            if !entry.contains("{{") {
                return Some(entry.clone());
            }
            let inner = entry
                .strip_prefix("{{")
                .and_then(|r| r.strip_suffix("}}"))
                .map(str::trim)?;
            let key = inner.strip_prefix("config.")?;
            let value = config.get(key)?;
            if value.trim().is_empty() {
                return None; // 空值 = 未配置语义，同缺席丢弃。
            }
            if value.contains("://") {
                normalize_url_egress_entry(value)
            } else {
                Some(value.trim().to_string())
            }
        })
        .collect()
}

/// URL 形态配置值 → host[:port] allowlist 条目（与请求侧同源形态：
/// [`proxy_request_inner`] 用 `host_str` 去括号 + `port_or_known_default`
/// ——裸 host 条目经 [`allowlisted`] 精确臂全端口命中，`host:port` 条目
/// 钉显式端口）。解析失败 / 无 host / IPv6 带显式端口 = None = 条目丢弃
/// （deny-by-default）。
fn normalize_url_egress_entry(value: &str) -> Option<String> {
    let url = url::Url::parse(value.trim()).ok()?;
    let host = url.host_str()?.trim_matches(['[', ']']).to_string();
    if host.is_empty() {
        return None;
    }
    match url.port() {
        Some(_) if host.contains(':') => None, // IPv6 带端口：见 render 注。
        Some(p) => Some(format!("{host}:{p}")),
        None => Some(host),
    }
}

/// 判断 IP 是否私网段（allow_private=false 时拒绝目标）。
///
/// pub：私网判定原语（v4-mapped/NAT64 归一、ULA/link-local/CGNAT 等段表）
/// 独立成面供边界测试钉死——绕过面回归不允许只靠 e2e 兜。
#[must_use]
pub fn is_private_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => is_private_v4(v4),
        std::net::IpAddr::V6(v6) => {
            // IPv4-mapped（ffff:0:0/96）与 NAT64（64:ff9b:/96）内嵌的
            // IPv4 归一回 v4 判定——DNS 返回 v4-mapped AAAA 时裸 v6 检查
            // 五项全不命中（非 loopback/ULA/link-local），是私网闸的真实
            // 绕过面（交付审查，rebinding 威胁模型内）。
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_private_v4(v4);
            }
            let seg = v6.segments();
            // NAT64 两种保留前缀（RFC 6052）：well-known 64:ff9b::/96 与
            // local-use 64:ff9b:1::/96（本地 NAT64 部署实际使用）——内嵌
            // IPv4 都归一回 v4 判定（后者是私网闸同类绕过面：裸 v6 五项
            // 全不命中）。
            let nat64_embedded = seg[0] == 0x0064
                && seg[1] == 0xff9b
                && (seg[2..6].iter().all(|s| *s == 0)
                    || seg[2] == 0x0001 && seg[3..6].iter().all(|s| *s == 0));
            if nat64_embedded {
                return is_private_v4(std::net::Ipv4Addr::new(
                    (seg[6] >> 8) as u8,
                    seg[6] as u8,
                    (seg[7] >> 8) as u8,
                    seg[7] as u8,
                ));
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || (seg[0] & 0xfe00) == 0xfc00 // ULA fc00:/7
                || (seg[0] & 0xffc0) == 0xfe80 // link-local fe80:/10
                || (seg[0] == 0x2001 && seg[1] == 0x0db8) // documentation 2001:db8:/32
        }
    }
}

/// IPv4 私网段（含 0.0.0.0/8「本网络」保留段——不只是单址 0.0.0.0）。
///
/// 封锁面按 IANA special-purpose registry 收口：benchmark 198.18/15
/// （RFC 2544——VPN/网络测试环境**实际可路由**，私网闸真实绕过段）、
/// reserved 240.0.0.0/4（Class E，`is_broadcast` 只盖单址
/// 255.255.255.255，段内其余地址漏拦；部分运营商/设备内部偷用）、
/// 6to4 relay anycast 192.88.99/24（RFC 7526 废弃保留）。组播 224/4
/// 不在此表——TCP 无组播路径，请求目标无攻击面。
fn is_private_v4(v4: std::net::Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_broadcast()
        || v4.is_unspecified()
        || v4.is_documentation()
        || o[0] == 0 // 0.0.0.0/8
        || o[0] == 100 && (o[1] & 0xC0) == 64 // CGNAT 100.64/10
        || o[0] == 169 && o[1] == 254
        || o[0] == 198 && (o[1] == 18 || o[1] == 19) // benchmark 198.18.0.0/15
        || o[0] >= 240 // reserved 240.0.0.0/4（Class E）
        || o[0] == 192 && o[1] == 88 && o[2] == 99 // 6to4 relay 192.88.99/24
}

/// allowlist 精确匹配（host 大小写不敏感；条目可带:port 钉端口）。
///
/// pub：allowlist 匹配原语（条目三分形态）独立成面供边界测试钉死——与
/// [`is_private_ip`] 同理，匹配面回归不允许只靠 e2e 兜。
///
/// 条目形态三分（此前 `rsplit_once(':')` 解析把
/// bracketed `[:1]:8080` 与裸 `:1:8080` 都判成「host 段含冒号」掉进
/// 整串比较分支，而请求 host 在 [`proxy_request_inner`] 已剥括号成
/// `:1`——钉端口文档语义对全部 IPv6 主机失效，条目静默永不命中）：
/// - `[host]:port`——bracketed IPv6 钉端口（RFC 3986 唯一无歧义形态）；
/// - `host:port`——v4/域名钉端口（host 段不含冒号才算 host:port）；
/// - 裸形态（含全部带冒号 IPv6 字面量，如 `:1`、`2001:db8:9`、
///   `:1:8080` 整串合法地址）——任意端口。
#[must_use]
pub fn allowlisted(policy: &EgressPolicy, host: &str, port: u16) -> bool {
    let host_lc = host.to_lowercase();
    for entry in &policy.allowlist {
        let (eh, ep): (&str, Option<&str>) = if let Some(rest) = entry.strip_prefix('[') {
            // bracketed：`[host]` 或 `[host]:port`；缺右括号 / 右括号后
            // 跟非端口尾巴 = 形态不合法，整串比较（不命中即拒绝）。
            match rest.split_once(']') {
                Some((h, "")) => (h, None),
                Some((h, tail)) if tail.starts_with(':') => (h, Some(&tail[1..])),
                _ => (entry.as_str(), None),
            }
        } else {
            match entry.rsplit_once(':') {
                // host:port 仅当 host 段无冒号（v4/域名）；含冒号 = 裸
                // IPv6 字面量（如 `:1:8080` 整体是合法地址），按裸处理。
                Some((h, p))
                    if !h.contains(':')
                        && !p.is_empty()
                        && p.chars().all(|c| c.is_ascii_digit()) =>
                {
                    (h, Some(p))
                }
                _ => (entry.as_str(), None),
            }
        };
        if !eh.eq_ignore_ascii_case(&host_lc) {
            continue;
        }
        match ep {
            // 钉端口：解析失败（如 >u16）不命中且不短路——后续条目照常尝试。
            Some(p) => {
                if p.parse::<u16>() == Ok(port) {
                    return true;
                }
            }
            None => return true,
        }
    }
    false
}

/// 执行一次代理请求（异步；宿主侧经 tokio Handle block_on 调用）。
pub async fn proxy_request(
    policy: &EgressPolicy,
    limits: &PluginLimits,
    req: EgressRequest,
) -> Result<EgressResponse, String> {
    proxy_request_inner(policy, limits, req).await
}

async fn proxy_request_inner(
    policy: &EgressPolicy,
    limits: &PluginLimits,
    req: EgressRequest,
) -> Result<EgressResponse, String> {
    if !policy.enabled {
        return Err("egress not granted (manifest permissions.egress empty)".into());
    }
    let url = url::Url::parse(&req.url).map_err(|e| format!("bad url: {e}"))?;
    let scheme = url.scheme().to_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(format!("scheme not allowed: {scheme}"));
    }
    let host = url
        .host_str()
        .ok_or_else(|| "url has no host".to_string())?
        .trim_matches(['[', ']'])
        .to_string();
    let port = url
        .port_or_known_default()
        .unwrap_or(if scheme == "https" { 443 } else { 80 });
    if !allowlisted(policy, &host, port) {
        return Err(format!("host not in egress allowlist: {host}:{port}"));
    }

    // DNS 解析 + 私网闸 + 钉地址（rebinding 防御）——**代理缺席路径专属**：
    // proxy 配置在场时本机 DNS/私网判定整体跳过（见 client 构造处分支）。
    let client = match &policy.proxy {
        Some(proxy_url) => {
            // 代理臂：socks5h/http 代理代答 DNS；allowlist 已钉真实目标
            // （上面精确匹配通过才到这）。诚实边界：代理隧道内目标是否私网
            // 不再经本机闸——操作员配置代理 = 声明「内网目标经此可达」的
            // 信任决策（企业内网域名本机不可解析正是代理存在的理由）。
            let proxy =
                reqwest::Proxy::all(proxy_url).map_err(|e| format!("proxy url invalid: {e}"))?;
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(std::time::Duration::from_millis(limits.egress_timeout_ms))
                .proxy(proxy)
                .build()
                .map_err(|e| format!("client build: {e}"))?
        }
        None => {
            let addr_host = format!("{host}:{port}");
            let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host(&addr_host)
                .await
                .map_err(|e| format!("dns resolution failed for {host}: {e}"))?
                .collect();
            if addrs.is_empty() {
                return Err(format!("dns resolution returned no addresses for {host}"));
            }
            let mut pinned: Option<std::net::SocketAddr> = None;
            for a in &addrs {
                if !policy.allow_private && is_private_ip(a.ip()) {
                    return Err(format!(
                        "target resolves to private address (allow_private=false): {}",
                        a.ip()
                    ));
                }
                if pinned.is_none() {
                    pinned = Some(*a);
                }
            }
            let pinned = pinned.expect("addrs non-empty");

            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(std::time::Duration::from_millis(limits.egress_timeout_ms))
                // DNS 钉地址：连接目标固定为解析结果，请求期 rebinding 不成立；
                // TLS SNI 仍用真实域名（resolve 只改连接目标），证书校验照常。
                .resolve(&host, pinned)
                .build()
                .map_err(|e| format!("client build: {e}"))?
        }
    };

    let method = reqwest::Method::from_bytes(req.method.to_uppercase().as_bytes())
        .map_err(|e| format!("bad method: {e}"))?;

    let mut out = client.request(method, &req.url);
    for (k, v) in &req.headers {
        // 宿主保留头不允许 guest 覆写（连接语义头）。
        let kl = k.to_lowercase();
        if matches!(
            kl.as_str(),
            "host" | "content-length" | "connection" | "transfer-encoding" | "upgrade"
        ) {
            continue;
        }
        out = out.header(k, v);
    }
    if !req
        .headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
    {
        out = out.header("User-Agent", "NemesisBot-WasmPlugin");
    }
    if let Some(body) = req.body {
        out = out.body(body);
    }

    let resp = out.send().await.map_err(|e| {
        format!(
            "request failed: {}",
            nemesis_utils::http_redact::reqwest_error_for_log(&e)
        )
    })?;
    let status = resp.status().as_u16();
    let headers: Vec<(String, String)> = resp
        .headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
        .collect();

    // 响应体上限：先看 content-length，再流式读取超限截断。
    let declared = resp.content_length();
    if let Some(n) = declared
        && n > limits.egress_body_max_bytes as u64
    {
        return Ok(EgressResponse {
            status,
            headers,
            body: Vec::new(),
        });
    }
    let mut body = Vec::with_capacity(declared.unwrap_or(0).min(64 * 1024) as usize);
    let mut stream = resp.bytes_stream();
    use futures::StreamExt as _;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| {
            format!(
                "body read: {}",
                nemesis_utils::http_redact::reqwest_error_for_log(&e)
            )
        })?;
        if body.len() + chunk.len() > limits.egress_body_max_bytes {
            // 超限：丢弃已读 + 终止（诚实截断；status/headers 已回传）。
            body.clear();
            break;
        }
        body.extend_from_slice(&chunk);
    }
    Ok(EgressResponse {
        status,
        headers,
        body,
    })
}

#[cfg(test)]
mod tests;

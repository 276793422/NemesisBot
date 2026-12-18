//! SSRF DNS resolver and comprehensive IP classification.
//!
//! Provides URL parsing, DNS resolution helpers, and IP address classification
//! for private, loopback, metadata, link-local, and reserved ranges.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Error type for resolver operations.
#[derive(Debug, thiserror::Error)]
pub enum ResolverError {
    #[error("empty URL")]
    EmptyUrl,
    #[error("failed to parse URL: {0}")]
    ParseError(String),
    #[error("URL has no host")]
    NoHost,
    #[error("unsupported scheme: {0}")]
    UnsupportedScheme(String),
    #[error("URLs with embedded credentials are not allowed")]
    EmbeddedCredentials,
    #[error("hostname contains control characters")]
    ControlChars,
    #[error("invalid hostname")]
    InvalidHost,
    #[error("invalid port: {0}")]
    InvalidPort(String),
    #[error("DNS lookup failed for {0}: {1}")]
    DnsFailed(String, String),
    #[error("no IP addresses resolved for {0}")]
    NoAddresses(String),
}

/// Parsed URL result.
#[derive(Debug, Clone)]
pub struct ParsedUrl {
    pub scheme: String,
    pub host: String,
    pub port: Option<u16>,
    pub path: String,
}

/// Parse and validate a URL string.
pub fn parse_url(raw_url: &str) -> Result<ParsedUrl, ResolverError> {
    if raw_url.is_empty() {
        return Err(ResolverError::EmptyUrl);
    }

    let to_parse = if !raw_url.contains("://") {
        format!("http://{}", raw_url)
    } else {
        raw_url.to_string()
    };

    let parsed =
        url::Url::parse(&to_parse).map_err(|e| ResolverError::ParseError(e.to_string()))?;

    let host = parsed.host_str().unwrap_or("");
    if host.is_empty() {
        return Err(ResolverError::NoHost);
    }

    let scheme = parsed.scheme().to_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(ResolverError::UnsupportedScheme(scheme));
    }

    if parsed.username() != "" || parsed.password().is_some() {
        return Err(ResolverError::EmbeddedCredentials);
    }

    if contains_control_chars(host) {
        return Err(ResolverError::ControlChars);
    }

    if host.contains('@') || host == "[" || host == "]" || host == "[]" {
        return Err(ResolverError::InvalidHost);
    }

    let port = parsed.port();
    if let Some(port_val) = port
        && port_val.to_string().parse::<u16>().is_err()
    {
        return Err(ResolverError::InvalidPort(port_val.to_string()));
    }

    Ok(ParsedUrl {
        scheme,
        host: host.to_string(),
        port,
        path: parsed.path().to_string(),
    })
}

/// Check if an IP address is in a private range.
///
/// Covers RFC 1918, RFC 4193, RFC 5735, RFC 3927, RFC 6598, etc.
pub fn is_private_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_ipv4(v4),
        IpAddr::V6(v6) => is_private_ipv6(v6),
    }
}

/// IPv4-mapped IPv6（`:ffff:0:0/96`）归一为内嵌 IPv4 地址；其余原样返回。
///
/// 双栈 socket 连接 `:ffff:127.0.0.1` 时 OS 按内嵌 IPv4 翻译——而 std 的
/// 分类（`is_loopback` 只认 `:1` 等）对映射形态全部漏放，构成 SSRF
/// 旁路。IP 分类入口必须先过本函数再判定。
pub fn normalize_ipv4_mapped(ip: &IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or_else(|| IpAddr::V6(*v6)),
        other => *other,
    }
}

/// RFC 4291 IPv4-compatible IPv6（`::a.b.c.d`：前六组全零、尾两节非零）
/// 折叠为内嵌 IPv4；`::`（unspecified）与 `::1`（loopback）各由专属分类
/// 承担，显式排除以保持其原语义。
///
/// [`normalize_ipv4_mapped`] 只折 `:ffff:0:0/96` 映射形态；兼容形态保持
/// IPv6 会溜过全部 v4 分类段（`::7f00:1` 语义上命名的就是 127.0.0.1）。
/// 现代 OS 已废弃不翻译该形态（连接层诚实失败），本折叠是分类完备性
/// 韧化而非可达实害修复——同围栏自洽逻辑（BUG-20261111-076）。
pub fn ipv4_compatible_of(v6: Ipv6Addr) -> Option<Ipv4Addr> {
    let [a, b, c, d, e, f, hi, lo] = v6.segments();
    if (a, b, c, d, e, f) == (0, 0, 0, 0, 0, 0) && (hi != 0 || lo > 1) {
        return Some(Ipv4Addr::new(
            (hi >> 8) as u8,
            (hi & 0xff) as u8,
            (lo >> 8) as u8,
            (lo & 0xff) as u8,
        ));
    }
    None
}

fn is_private_ipv4(ip: &Ipv4Addr) -> bool {
    let octets = ip.octets();

    // RFC 1918
    if octets[0] == 10 {
        return true;
    }
    if octets[0] == 172 && octets[1] >= 16 && octets[1] <= 31 {
        return true;
    }
    if octets[0] == 192 && octets[1] == 168 {
        return true;
    }

    // RFC 5735 TEST-NET
    if octets[0] == 192 && octets[1] == 0 && octets[2] == 2 {
        return true;
    }
    if octets[0] == 198 && octets[1] == 51 && octets[2] == 100 {
        return true;
    }
    if octets[0] == 203 && octets[1] == 0 && octets[2] == 113 {
        return true;
    }

    // RFC 6598 Carrier-grade NAT
    if octets[0] == 100 && octets[1] >= 64 && octets[1] <= 127 {
        return true;
    }

    // RFC 6890 IETF Protocol Assignments
    if octets[0] == 192 && octets[1] == 0 && octets[2] == 0 {
        return true;
    }

    // RFC 3068 6to4 Relay
    if octets[0] == 192 && octets[1] == 88 && octets[2] == 99 {
        return true;
    }

    // RFC 2544 Benchmarking
    if octets[0] == 198 && (octets[1] == 18 || octets[1] == 19) {
        return true;
    }

    false
}

fn is_private_ipv6(_ip: &Ipv6Addr) -> bool {
    // RFC 4193 Unique Local: fc00:/7
    let segments = _ip.segments();
    if (segments[0] & 0xfe00) == 0xfc00 {
        return true;
    }

    // RFC 4291 site-local fec0::/10（RFC 3879 已废弃的「站点内」地址类——
    // ULA 的前身，语义就是内网段）：内核仍接受手工配置（WSL `ip -6 addr
    // add fec0::1/10 dev lo` 实证 scope site 可绑定）。与 fe80::/10 链路
    // 本地段（& 0xffc0 == 0xfe80）按 /10 边界天然互斥（BUG-20261218-023）。
    if (segments[0] & 0xffc0) == 0xfec0 {
        return true;
    }

    // RFC 6052 IPv4/IPv6 Translation: 64:ff9b:/96（前两段匹配天然盖住
    // well-known 64:ff9b::/96 与 local-use 64:ff9b:1::/96 两个保留前缀）
    if segments[0] == 0x0064 && segments[1] == 0xff9b {
        return true;
    }

    // 6to4 2002::/16（RFC 7526 已废弃的隧道机制）：段内内嵌任意 IPv4——
    // `2002:7f00:1::` 语义上命名的就是 127.0.0.1（公网形态经 6to4 relay
    // 中转，relay 可达性取决于隧道在场）。与 NAT64 同族翻译形态，整体
    // 封锁从严、不做内嵌 v4 归一（归一放行是 egress 插件面的语义——
    // allow_private=true 场景要能经翻译形态取公网；SSRF 闸没有这个需求）。
    if segments[0] == 0x2002 {
        return true;
    }

    // Teredo 2001:0::/32（RFC 4380 隧道，现代 OS 已弃用客户端栈）：段内
    // XOR 内嵌 IPv4——与 6to4 同族翻译形态，封锁从严（BUG-20261212-081：
    // 6to4 封了、Teredo 漏封的同族不一致）。
    if segments[0] == 0x2001 && segments[1] == 0x0000 {
        return true;
    }

    // RFC 6666 discard-only 100::/64（不可路由 sinkhole 前缀，仅用于
    // 流量丢弃）——保留段封锁零成本（BUG-20261212-081 同批）。
    if segments[0] == 0x0100 && segments[1] == 0 && segments[2] == 0 && segments[3] == 0 {
        return true;
    }

    // RFC 3849 documentation: 2001:db8:/32——v4 TEST-NET 的 v6 对位
    // （不可路由保留段，封锁零成本）。
    if segments[0] == 0x2001 && segments[1] == 0x0db8 {
        return true;
    }

    false
}

/// Check if an IP address is loopback.
pub fn is_loopback_ip(ip: &IpAddr) -> bool {
    ip.is_loopback()
}

/// Check if an IP address is a cloud metadata endpoint.
pub fn is_metadata_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            octets[0] == 169 && octets[1] == 254 && octets[2] == 169 && octets[3] == 254
        }
        IpAddr::V6(v6) => {
            let segments = v6.segments();
            segments[0] == 0xfd00
                && segments[1] == 0x0ec2
                && segments[2..7].iter().all(|&s| s == 0)
                && segments[7] == 0x0254
        }
    }
}

/// Check if an IP address is link-local.
pub fn is_link_local_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            octets[0] == 169 && octets[1] == 254
        }
        IpAddr::V6(v6) => {
            let segments = v6.segments();
            (segments[0] & 0xffc0) == 0xfe80
        }
    }
}

/// Check if an IP address is in reserved ranges.
pub fn is_reserved_ip(ip: &IpAddr) -> bool {
    if ip.is_unspecified() {
        return true;
    }

    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            // 0.0.0.0/8 Current network
            if octets[0] == 0 {
                return true;
            }
            // 224.0.0.0/4 Multicast
            if octets[0] >= 224 {
                return true;
            }
            // 255.255.255.255/32 Broadcast
            if octets[0] == 255 && octets[1] == 255 && octets[2] == 255 && octets[3] == 255 {
                return true;
            }
            false
        }
        IpAddr::V6(v6) => {
            let segments = v6.segments();
            // ff00:/8 IPv6 multicast
            (segments[0] & 0xff00) == 0xff00
        }
    }
}

fn contains_control_chars(s: &str) -> bool {
    s.chars().any(|c| c < '\x20' || c == '\x7f')
}

/// Perform DNS resolution on a hostname and return all IP addresses.
///
/// If the host is already an IP address (v4 or v6), it is returned directly
/// without performing a DNS lookup.
///
/// Mirrors Go's `ResolveHost`.
pub async fn resolve_host(host: &str) -> Result<Vec<IpAddr>, ResolverError> {
    // Strip bracket notation for IPv6 URLs: [:1] ->:1
    let clean_host = if host.starts_with('[') && host.ends_with(']') && host.len() > 2 {
        &host[1..host.len() - 1]
    } else {
        host
    };

    // If it's already an IP, return it directly
    if let Ok(ip) = clean_host.parse::<IpAddr>() {
        return Ok(vec![ip]);
    }

    // DNS lookup using tokio's async resolver
    let addrs = tokio::net::lookup_host(format!("{}:0", clean_host))
        .await
        .map_err(|e| ResolverError::DnsFailed(clean_host.to_string(), e.to_string()))?;

    let ips: Vec<IpAddr> = addrs.map(|sa| sa.ip()).collect();
    if ips.is_empty() {
        return Err(ResolverError::NoAddresses(clean_host.to_string()));
    }

    Ok(ips)
}

#[cfg(test)]
mod cov_tests;
#[cfg(test)]
mod tests;

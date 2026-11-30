//! WS 升级 Origin 闸（BUG-20261130-093 CSWSH/drive-by 防护）。
//!
//! 浏览器对 WebSocket 握手**不执行 CORS**（fetch/XHR 的同源策略不覆盖
//! WS——响应层面无 ACAO 头可拦，浏览器不阻止跨源握手本身），任意网页
//! 都能向本机 WS 端点发起握手。服务端 Origin 校验是唯一的浏览器侧访问
//! 控制（业界标准缓解：localhost 服务同类缺陷先例 Ollama/Jupyter）。
//!
//! 语义（[`upgrade_origin_allowed`]）：
//! - `origin` 缺席 → 放行（非浏览器客户端：SDK / CLI 工具 / 集成测试
//!   的 tungstenite 客户端都不带 Origin 头）；
//! - 有 Origin → 解析 authority（`scheme://host[:port]` 的 `host[:port]`
//!   段），与请求 Host 头 authority 比较：
//!   * 完全一致（host 大小写不敏感）→ 放行；
//!   * 双方 host 都属回环别名集 {localhost, 127.0.0.1, ::1}（`[::1]`
//!     括号形态归一）且端口相等 → 放行（同一监听的不同拼法——本机
//!     用户经 localhost 或 127.0.0.1 打开页面是合法同机流；drive-by
//!     页面 origin 是攻击者域名，永远不可能落在回环拼写上）；
//!   * 其余 → 拒绝。
//! - 有 Origin 但 Host 头缺失 → 拒绝（fail-closed；WS 规范要求 HTTP/1.1，
//!   浏览器恒带 Host）。
//!
//! 调用方策略（[`bootstrap_driveby_allowed`]，四类升级面共用）：
//! 闸**只在引导凭据态启用**（[`crate::bootstrap::is_bootstrap_web_credential`]
//! = true：空/已知常量 token，值可预测，token 闸形同虚设）——此时
//! Origin 闸补位成为浏览器侧访问控制；正式凭据态 token 自身即访问
//! 控制（攻击网页拿不到 token），闸关闭以兼容反向代理/远程桥拓扑
//! （Origin≠Host 是那些拓扑的合法形态）。与 SEC-001 启动闸
//! （`ensure_control_plane_credential`）语义对齐：引导凭据只服务回环
//! 控制面的同机访问。

/// 解析 origin/host 的 authority 段：`scheme://host[:port][/...]` →
/// `host[:port]`（大小写保留原样，比较侧统一小写）。无 `://` 或
/// authority 为空 → `None`（诚实拒绝）。
fn authority_of(value: &str) -> Option<&str> {
    let v = value.trim();
    let (_scheme, rest) = v.split_once("://")?;
    let authority = match rest.find('/') {
        Some(i) => &rest[..i],
        None => rest,
    };
    if authority.is_empty() {
        return None;
    }
    Some(authority)
}

/// authority 拆 host 段（剥离端口）。IPv6 带端口 `[::1]:49000` / 不带
/// 端口 `[::1]` 都按 `[...]` 括号形态识别；其余按最后一个 `:` 拆
/// （IPv4/域名无裸 IPv6 形态，rsplit 安全）。
fn host_of(authority: &str) -> &str {
    if authority.starts_with('[') {
        return match authority.find(']') {
            Some(i) => &authority[..=i],
            None => authority,
        };
    }
    match authority.rsplit_once(':') {
        Some((host, _port)) => host,
        None => authority,
    }
}

fn port_of(authority: &str) -> Option<&str> {
    if authority.starts_with('[') {
        let close = authority.find(']')?;
        return authority[close + 1..].strip_prefix(':');
    }
    authority.rsplit_once(':').map(|(_host, port)| port)
}

/// 回环别名拼写（大小写不敏感；`[::1]` 与 `::1` 等价归一）。只判 host
/// 段——端口相等性由调用方（[`upgrade_origin_allowed`]）单独比较。
fn is_loopback_spelling(authority: &str) -> bool {
    matches!(
        host_of(authority)
            .trim_matches(['[', ']'])
            .to_ascii_lowercase()
            .as_str(),
        "localhost" | "127.0.0.1" | "::1"
    )
}

/// WS 升级 Origin 判定：Origin 与 Host 同源（精确或回环别名等价）才放行。
///
/// `origin` 缺席 → `true`（非浏览器客户端）。`host_header` 缺失且
/// Origin 在场 → `false`（fail-closed）。
pub fn upgrade_origin_allowed(origin: Option<&str>, host_header: Option<&str>) -> bool {
    let Some(origin) = origin.map(str::trim).filter(|o| !o.is_empty()) else {
        return true;
    };
    let Some(origin_auth) = authority_of(origin) else {
        return false;
    };
    let Some(host) = host_header.map(str::trim).filter(|h| !h.is_empty()) else {
        return false;
    };
    let host_auth = authority_of(host).unwrap_or(host);
    if origin_auth.eq_ignore_ascii_case(host_auth) {
        return true;
    }
    // 回环别名等价：同一监听的不同拼法（localhost ↔ 127.0.0.1 ↔ ::1），
    // 端口必须相等。
    is_loopback_spelling(origin_auth)
        && is_loopback_spelling(host_auth)
        && port_of(origin_auth) == port_of(host_auth)
}

/// drive-by 闸总判定（四类升级面共用单一策略真相源）：
/// 引导凭据态才启用 Origin 校验，正式凭据态恒放行（token 即访问控制，
/// 闸关以兼容代理/桥拓扑）。
pub fn bootstrap_driveby_allowed(
    auth_token: &str,
    origin: Option<&str>,
    host: Option<&str>,
) -> bool {
    if !crate::bootstrap::is_bootstrap_web_credential(auth_token) {
        return true;
    }
    upgrade_origin_allowed(origin, host)
}

#[cfg(test)]
mod tests;

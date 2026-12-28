//! 浏览器导航 URL scheme 闸（单一真相源）。
//!
//! BUG-20261228-106：`Page.navigate` 无 scheme 校验时，`file:///C:/...`
//! 形态可让浏览器进程（用户权限）打开任意本地文件，内容经 extract_text
//! 回流 agent——绕过 restrict_to_workspace 工作区围栏与文件工具审批面
//! （8 层管线的 scheme 校验只挂 network_download，navigate 投影
//! network_request 无 scheme 检查）。闸 = http/https + about:blank 白名单，
//! 其余一律拒绝；file/ftp/chrome/javascript/data 等 scheme 在浏览器进程内
//! 各有越界面（本地文件读取、页面内脚本执行、浏览器内部页面）。
//!
//! 消费点（漏斗体各一）：nemesis-browser `ChromiumCdpDriver::act(Navigate)`
//! + `open_tab`、nemesis-guest `browser::navigate`。

/// 浏览器导航 URL 白名单闸：仅放行 `http://` / `https://`（scheme 大小写
/// 不敏感）与 `about:blank`（首尾空白容忍——WHATWG URL 解析器同样剥前导
/// C0 控制与空格）。其余拒绝且不带 URL 回显（错误串避免把长 URL 塞进
/// 上下文）。
pub fn validate_browser_navigate_url(url: &str) -> Result<(), String> {
    let t = url.trim();
    let is_http = t
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"));
    let is_https = t
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"));
    if is_http || is_https || t.eq_ignore_ascii_case("about:blank") {
        Ok(())
    } else {
        Err(
            "navigate URL scheme 不受支持（仅允许 http/https 与 about:blank）：浏览器面只驱动网页；本地文件走文件工具（工作区边界与审批在其上生效）"
                .to_string(),
        )
    }
}

#[cfg(test)]
mod tests;

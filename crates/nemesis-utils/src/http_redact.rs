//! reqwest 错误串进消息前的 URL 脱敏（单一真相源）。
//!
//! reqwest 错误 `Display` 原样嵌 ` for url ({url})`（0.12.x error.rs fmt
//! 无脱敏）——URL 里的 **query 串凭据**（`?key=`/`?token=`）随之落
//! tracing 日志与 WSAPI/模型回显（BUG-20261202-037；Smithery 风格
//! `?key=` 端点是 MCP 家族既有实锤）。userinfo（`user:pass@`）经实证
//! reqwest 0.12.28 已在 connect/TLS/send 三路错误里剥除，本函数的
//! userinfo 脱敏为版本行为差异的防御层。
//!
//! 家族：[`crate::sanitize::sanitize_url_for_log`]（纯文本 URL 脱敏，
//! 本函数的 URL 渲染走它）+ [`crate::sanitize::redact_url_secrets`]
//! （query 参数名级脱敏）+ [`crate::proxy_redact`]（proxy 字面值）。
//! 消费面：nemesis-web release_fetch 下载管线、nemesis-utils http_cap
//! 出口、nemesis-tools web 搜索三 provider、nemesis-mcp http_transport。
//!
//! 纪律：**所有 reqwest 错误进错误串/日志/模型上下文前必须过本函数**
//! （nemesis-mcp http_transport 既有文件级纪律的 workspace 化）。

/// reqwest 错误的日志/模型安全形态：剥掉 Display 内嵌的原始 URL，
/// 补一条脱敏 URL（userinfo 掩 `***`、query 收敛 `?<redacted>`），
/// 主机与路径保留排障价值。错误不带 URL 上下文时只输出基础文本。
///
/// 引用签名（调用方多为 `map_err` owned 闭包或仅持 `&Error` 的
/// 错误链 walkers）：Display 剥离走文本级固定尾形 ` for url (<url>)`
///（reqwest 0.12.x 的 Display 恒定把 URL 嵌在**末尾**括号内，与
/// `without_url()` 的所有权语义等效；URL 值含空格本就百分号编码，
/// `rfind` 定位不受错误正文干扰）。
pub fn reqwest_error_for_log(e: &reqwest::Error) -> String {
    let text = e.to_string();
    let base = match text.rfind(" for url (") {
        Some(pos) if text.ends_with(')') => text[..pos].to_string(),
        _ => text,
    };
    match e.url() {
        Some(u) => format!(
            "{base}（url: {}）",
            crate::sanitize::sanitize_url_for_log(u.as_str())
        ),
        None => base,
    }
}

#[cfg(test)]
mod tests;

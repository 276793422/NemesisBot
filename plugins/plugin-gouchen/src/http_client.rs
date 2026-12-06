//! HTTP 请求执行面（批次 C——入口探活与请求编辑器重发；ureq rustls 链路，
//! 零 OpenSSL）。
//!
//! 纪律（计划 D1）：全部超时显式不依赖默认；重定向**不跟随**（探活/重发
//! 要看的就是这个入口自己对请求的答案——3xx 也算 alive，跳转行为如实上
//! 报 Location 头）；`http_status_as_error` 关闭（任何 HTTP 响应都是「服
//! 务在答话」的 alive 信号——4xx/5xx 不算传输失败）；响应体读取有字节帽
//! （响应体不是转储仓库）；方法大小写归一大写。

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::model::{HTTP_BODY_READ_BYTES_CAP, HTTP_HEADERS_PROJECTION_CAP};

/// 连接超时（计划 D1：探活 connect 5s）。
pub const CONNECT_TIMEOUT_MS: u64 = 5000;
/// 整请求墙钟超时（计划 D1：读写 10s）。
pub const TOTAL_TIMEOUT_MS: u64 = 10000;

/// 单请求执行结果（拿到任何 HTTP 响应 = Ok——状态码不筛）。
#[derive(Debug)]
pub struct HttpResponse {
    pub code: u16,
    pub headers: Vec<(String, String)>,
    /// 响应体预览（帽内读取 + UTF-8 lossy）。
    pub body: String,
    pub latency_ms: u64,
    /// 响应体触帽截断（诚实注记面）。
    pub body_truncated: bool,
}

/// 方法白名单（编辑器自由面是「重新编排既有请求」，不是协议 fuzz 面——
/// 词表外自由形态诚实拒；token 语法合法不等于业务允许，如 `NOT_A_METHOD`
/// 也是合法 HTTP token）。
const ALLOWED_METHODS: [&str; 7] = ["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS"];

/// 方法合法性校验 + 大写归一（白名单制）。
pub fn normalize_method(method: &str) -> Result<String, String> {
    let m = method.trim().to_ascii_uppercase();
    if m.is_empty() {
        return Err("method 不能为空".to_string());
    }
    if !ALLOWED_METHODS.contains(&m.as_str()) {
        return Err(format!(
            "method 非法（{m}）——编辑器白名单: {}",
            ALLOWED_METHODS.join("/")
        ));
    }
    Ok(m)
}

/// 执行单条 HTTP 请求。传输层失败（连接拒/超时/DNS/TLS）= Err（诚实
/// 原因链）；拿到任何状态码 = Ok。
pub fn execute(
    method: &str,
    url: &str,
    headers: &BTreeMap<String, String>,
    body: Option<&str>,
    connect_ms: u64,
    total_ms: u64,
) -> Result<HttpResponse, String> {
    let method = normalize_method(method)?;
    let url = url.trim();
    if url.is_empty() {
        return Err("url 不能为空".to_string());
    }
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(format!("url 必须是 http(s) 形态: {url}"));
    }
    let agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_millis(connect_ms.max(1))))
        .timeout_global(Some(Duration::from_millis(total_ms.max(1))))
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .new_agent();
    let t0 = Instant::now();
    let mut builder = ureq::http::Request::builder()
        .method(method.as_str())
        .uri(url);
    for (k, v) in headers {
        builder = builder.header(k.as_str(), v.as_str());
    }
    let req = builder
        .body(body.unwrap_or("").to_string())
        .map_err(|e| format!("请求构造失败: {e}"))?;
    let res = agent.run(req).map_err(|e| format!("请求失败: {e}"))?;
    let latency_ms = t0.elapsed().as_millis() as u64;
    let code = res.status().as_u16();
    let mut hdrs = Vec::new();
    for (k, v) in res.headers() {
        if hdrs.len() >= HTTP_HEADERS_PROJECTION_CAP {
            break;
        }
        hdrs.push((
            k.as_str().to_string(),
            v.to_str().unwrap_or("?").to_string(),
        ));
    }
    let mut b = res.into_body();
    let read = b
        .with_config()
        .limit(HTTP_BODY_READ_BYTES_CAP as u64)
        .lossy_utf8(true)
        .read_to_string()
        .map_err(|e| format!("响应体读取失败: {e}"))?;
    let body_truncated = read.len() >= HTTP_BODY_READ_BYTES_CAP;
    Ok(HttpResponse {
        code,
        headers: hdrs,
        body: read,
        latency_ms,
        body_truncated,
    })
}

#[cfg(test)]
mod tests;

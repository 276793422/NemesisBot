//! HTTP 响应体流式累计闸（BUG-20261101-273 哲学的 workspace 共享单一真相源）。
//!
//! 「承诺了响应体上限，却在 `bytes()` 全量读入内存**之后**才核对」= 核对
//! 发生之前，恶意/失控源已经把任意大 body 灌进内存——上限只约束落盘/返回，
//! 不约束读入过程本身。BUG-20261101-273 在 nemesis-skills 的 clawhub ZIP
//! 下载侧修复过此形态（本地 `read_body_capped`），但同一 crate 的
//! github_tree / github_registry 与全仓 web_fetch / 价目表同步仍是旧形态
//! （BUG-20261107-005 横扫收口）。本模块把「chunk 分块拉取 + 累计超限在
//! 读入中途即断」提升为共享实现，各下载数据面换用同一份，杜绝
//! bytes()-后置-检查手写形态回归。
//!
//! 哲学对齐 [`crate::pipe_cap`]（子进程 stdout/stderr 有界排干）：拒绝
//! 发生在读入过程本身，而不是读入完成之后。

/// 累计判定核心（与 [`read_body_capped`] 读循环内的三行判定同形；独立成
/// 纯函数是为了离线钉死「超限即停、不消费后续块」语义——计数迭代器测试
/// 在「读完全量才查」的旧形态下必红）。
pub fn accumulate_capped<'a, I>(chunks: I, cap: u64) -> Result<Vec<u8>, String>
where
    I: Iterator<Item = &'a [u8]>,
{
    let mut out: Vec<u8> = Vec::new();
    let mut total: u64 = 0;
    for chunk in chunks {
        total = total.saturating_add(chunk.len() as u64);
        if total > cap {
            return Err(format!(
                "response exceeds limit (>{cap} bytes); aborted mid-read"
            ));
        }
        out.extend_from_slice(chunk);
    }
    Ok(out)
}

/// 有帽读取的分型错误（BUG-20261115-024）：provider 成功体路径需要区分
/// 「传输读失败」（归 transport_error，保持既有可重试语义）与「超限」（
/// 端点失控/恶意，独立错误类）。String 版 [`read_body_capped`] 是本枚举
/// 的视图（消息形态不变，既有消费方零迁移）。
#[derive(Debug)]
pub enum BodyReadError {
    /// 响应体读取传输失败（连接中断/超时等）。
    Transport(reqwest::Error),
    /// 累计超 `cap`，读取中途断开。
    ExceedsLimit { cap: u64 },
}

/// [`read_body_capped`] 的分型核心：错误分类由类型承载，不靠消息子串
/// 反解。读循环与 String 版完全同形（单一真相源在循环，两版只是错误
/// 视图不同）。
pub async fn read_body_capped_typed(
    mut response: reqwest::Response,
    cap: u64,
) -> Result<Vec<u8>, BodyReadError> {
    let mut out: Vec<u8> = Vec::new();
    let mut total: u64 = 0;
    while let Some(chunk) = response.chunk().await.map_err(BodyReadError::Transport)? {
        total = total.saturating_add(chunk.len() as u64);
        if total > cap {
            return Err(BodyReadError::ExceedsLimit { cap });
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// 流式读响应体，累计超 `cap` **中途断开**：超限判定发生在每个 chunk 到达
/// 时，Err 返回即 drop `response`（连接关闭，后续数据不再拉取）——恶意源
/// 的巨大 body 在撑内存前被拒，内存峰值 = 已到达的前缀。
///
/// 错误返回 `String`（本模块不依赖 nemesis-types），调用方按各自错误
/// 体系 map。消息形态含 `exceeds limit`（273 既有测试断言的子串）。
/// 需要区分传输失败与超限的调用方用 [`read_body_capped_typed`]。
pub async fn read_body_capped(response: reqwest::Response, cap: u64) -> Result<Vec<u8>, String> {
    match read_body_capped_typed(response, cap).await {
        Ok(v) => Ok(v),
        // BUG-20261202-037：reqwest 错误 Display 原样嵌请求 URL（query 凭据
        // 随之泄露），出口统一过脱敏真相源。
        Err(BodyReadError::Transport(e)) => Err(format!(
            "failed to read response body: {}",
            crate::http_redact::reqwest_error_for_log(&e)
        )),
        Err(BodyReadError::ExceedsLimit { cap }) => Err(format!(
            "response exceeds limit (>{cap} bytes); aborted mid-read"
        )),
    }
}

/// [`read_body_capped`] 的 **blocking** 形态（2026-11-15 persona shop 同类
/// 横扫补）：`reqwest::blocking::Response` 无 `chunk()` 流式接口，但实现
/// [`std::io::Read`]——泛型收窄到 `Read`，读循环与 async 版逐行同形
///（chunk 换 `read` 判零），超限同样在读入过程中断（返回即 drop 调用方
/// 手里的 Response，连接关闭）。消息形态与 async 版一致（`exceeds limit`
/// 子串契约）。skills 源结构探测（reqwest::blocking）为此首个消费面。
pub fn read_body_capped_blocking<R: std::io::Read>(
    mut reader: R,
    cap: u64,
) -> Result<Vec<u8>, String> {
    let mut out: Vec<u8> = Vec::new();
    let mut total: u64 = 0;
    let mut buf = [0u8; 8192];
    loop {
        let n = reader.read(&mut buf).map_err(|e| {
            // BUG-20261202-037：reqwest blocking 的 Read 错误 = io::Error
            // 内包 reqwest::Error（into_io），Display 委托内层——同样嵌
            // 请求 URL。downcast 内层走脱敏真相源；非 reqwest 包装的纯
            // OS 错误不含 URL，原样输出。
            let is_reqwest = e
                .get_ref()
                .map(|r| r.is::<reqwest::Error>())
                .unwrap_or(false);
            if is_reqwest {
                let re = e
                    .into_inner()
                    .and_then(|b| b.downcast::<reqwest::Error>().ok())
                    .expect("is::<reqwest::Error> 已确认，downcast 必成功");
                format!(
                    "failed to read response body: {}",
                    crate::http_redact::reqwest_error_for_log(&re)
                )
            } else {
                format!("failed to read response body: {e}")
            }
        })?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > cap {
            return Err(format!(
                "response exceeds limit (>{cap} bytes); aborted mid-read"
            ));
        }
        out.extend_from_slice(&buf[..n]);
    }
    Ok(out)
}

/// 成功响应体有帽 JSON 反序列化的分型错误（BUG-20261207-040）：在
/// [`BodyReadError`] 两态上补 serde 解析态。Display 消息形态与家族契约
/// 对齐——超限臂原样复用 `exceeds limit` 子串（273 既有测试断言）、
/// 传输臂走脱敏真相源（BUG-20261202-037 同款）、解析臂新引入
/// `invalid JSON body` 前缀。
#[derive(Debug)]
pub enum JsonBodyError {
    /// 响应体读取传输失败（连接中断/超时等）。
    Transport(reqwest::Error),
    /// 累计超 `cap`，读取中途断开。
    ExceedsLimit { cap: u64 },
    /// 响应体已完整读入但 JSON 反序列化失败（原 `resp.json::<T>()` 的
    /// Err 面；此时体量已在帽内，不构成灌流面）。
    Serde(serde_json::Error),
}

impl std::fmt::Display for JsonBodyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport(e) => write!(
                f,
                "failed to read response body: {}",
                crate::http_redact::reqwest_error_for_log(e)
            ),
            Self::ExceedsLimit { cap } => {
                write!(f, "response exceeds limit (>{cap} bytes); aborted mid-read")
            }
            Self::Serde(e) => write!(f, "invalid JSON body: {e}"),
        }
    }
}

impl From<BodyReadError> for JsonBodyError {
    fn from(e: BodyReadError) -> Self {
        match e {
            BodyReadError::Transport(e) => Self::Transport(e),
            BodyReadError::ExceedsLimit { cap } => Self::ExceedsLimit { cap },
        }
    }
}

/// 成功响应体「有帽读入 → JSON 反序列化」单一入口（BUG-20261207-040）。
///
/// reqwest 的 `resp.json::<T>()` 是「无界 `bytes()` 全量缓冲 + serde 解析」
/// 的语法糖：本仓库 `.text()/.bytes()` 成功体形态已全数帽化（024/056/043/
/// 007 家族），但 json 语法糖形态躲过了 056 的横扫词表（`\.text().await |
/// .bytes().await` 不含 `.json(`）——通道域 40+ 处成功体位点全部裸奔。
/// 本函数读循环复用 [`read_body_capped_typed`]（超帽读入中途断开，内存
/// 峰值 = 已到达前缀），读完再 `from_slice` 反序列化；错误三态见
/// [`JsonBodyError`]，调用方按各自错误体系 map（Display 文本可直接进
/// 既有 `map_err` 文案槽位）。
///
/// 帽值语义归属各子系统既有拍板（release_fetch.rs 注释先例）：机制在本
/// 模块，帽值常量由消费方子系统定义。
pub async fn read_json_capped<T: serde::de::DeserializeOwned>(
    response: reqwest::Response,
    cap: u64,
) -> Result<T, JsonBodyError> {
    let bytes = read_body_capped_typed(response, cap).await?;
    serde_json::from_slice(&bytes).map_err(JsonBodyError::Serde)
}

/// 错误响应体有帽读取（BUG-20261113-164 单一真相源）。
///
/// 错误体只喂错误消息摘要（`from_status` 取 200 字符）与日志——全量读入
/// 毫无收益，却让失控/恶意源的巨大错误体（GB 级调试转储、中转网关回显
/// 请求体）在 `text()` 里灌满进程内存（reqwest 无默认体上限；600s 超时
/// 在快管路上不约束体积）。帽取 MCP 先例同款 256KB
///（`nemesis-mcp` http_transport `MAX_ERROR_BODY_READ_BYTES`）。
///
/// 语义与 [`read_body_capped` 的「超限即 hard error」]刻意不同：错误路径
/// 状态码已定类，截断信息够用——**超帽截断加注记**（不是 Err），读中断
/// 返回已积累前缀（调用方旧 `unwrap_or_default` 的「失败=空串」语义保留
/// 为零积累下位形态，信息严格不减）。成功路径响应本体**不得**用本函数
/// （图像 b64 / API JSON 是合法大载荷，须全量读）。
pub async fn read_error_body(mut response: reqwest::Response) -> String {
    const ERROR_BODY_READ_CAP: usize = 256 * 1024;
    let mut bytes: Vec<u8> = Vec::new();
    let mut truncated = false;
    loop {
        let chunk = match response.chunk().await {
            Ok(c) => c,
            // 读中断（连接断/超时）：返回已积累前缀，不伪装成完整错误体。
            Err(_) => break,
        };
        let Some(chunk) = chunk else { break };
        let room = ERROR_BODY_READ_CAP - bytes.len();
        if chunk.len() >= room {
            bytes.extend_from_slice(&chunk[..room]);
            truncated = true;
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    let mut s = String::from_utf8_lossy(&bytes).into_owned();
    if truncated {
        s.push_str("\n…[error body truncated]");
    }
    s
}

#[cfg(test)]
mod tests;

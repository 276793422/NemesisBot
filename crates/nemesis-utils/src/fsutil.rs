//! 文件系统韧性小工具（全仓共享；原 nemesis-cluster::fsutil 提升，见该 crate 的 re-export）。
//!
//! Windows 上刚写完的文件常被 Defender 实时扫描 / 索引服务短暂持有句柄，
//! `std::fs::remove_dir_all` 会瞬时失败（os error 5 Access denied /
//! 32 Sharing violation / 145 Directory not empty）——单发必胜的假设在
//! CI runner 上实证不成立（cluster-uat T-MRG-1：变更集/工作副本清扫
//! 失败被 `let _` 静默吞掉，残留目录直接打红验收断言）。

use std::path::Path;
use std::time::Duration;

const MAX_ATTEMPTS: u32 = 10;
const BACKOFF_MS: u64 = 80;

/// 带退避重试的目录树删除；耗尽后返回最后一次错误，`NotFound` 视为成功。
///
/// ~4.4s 窗口内退避重试让瞬时句柄释放。操作面变体：调用方把错误上抛
/// 报给用户/对端（rmdir、skill 删除、导出清空等「失败必须说话」的路径）。
pub fn remove_dir_all_retry(dir: impl AsRef<Path>) -> std::io::Result<()> {
    let dir = dir.as_ref();
    let mut last_err = None;
    for attempt in 0..MAX_ATTEMPTS {
        match std::fs::remove_dir_all(dir) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                tracing::debug!(
                    dir = %dir.display(),
                    attempt,
                    error = %e,
                    "[FsUtil] 目录树删除失败，退避重试"
                );
                last_err = Some(e);
            }
        }
        std::thread::sleep(Duration::from_millis(BACKOFF_MS * (attempt as u64 + 1)));
    }
    match last_err {
        Some(e) => Err(e),
        None => Err(std::io::Error::other("remove_dir_all retry exhausted")),
    }
}

/// 带退避重试的目录树删除，返回是否删除成功。
///
/// 清理类变体：窗口内的中间失败是常态，只落 `debug!`，彻底失败才
/// `warn!` 留痕（带最后错误）。清理类调用点维持「尽力而为」语义：
/// 不向上传播错误，残留由启动清扫兜底。
pub fn remove_dir_all_resilient(dir: impl AsRef<Path>) -> bool {
    let dir = dir.as_ref();
    match remove_dir_all_retry(dir) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(
                dir = %dir.display(),
                last_error = %e,
                "[FsUtil] 目录树删除重试耗尽（残留交启动清扫兜底）"
            );
            false
        }
    }
}

/// [`remove_dir_all_resilient`] 的异步包装（清理类变体，错误不向上传播）。
///
/// BUG-20261206-097 横向扫补位：韧性删除内部 `thread::sleep` 退避最坏
/// ~4.4s/条，async 上下文直调阻塞 tokio worker（BUG-172 家族纪律）。
/// `spawn_blocking` 移入阻塞线程池，实现单一真相源不变；spawn 本身失败
/// （join error）= false，与同步版 best-effort 语义一致。
pub async fn remove_dir_all_resilient_async(dir: impl AsRef<Path>) -> bool {
    let dir = dir.as_ref().to_path_buf();
    tokio::task::spawn_blocking(move || remove_dir_all_resilient(&dir))
        .await
        .unwrap_or(false)
}

/// 带退避重试的单层空目录删除（rmdir 语义：目录非空时失败）。
///
/// 与 [`remove_dir_all_retry`] 的差异是**安全性而非递归性**：「非空即败」
/// 是删空壳路径的竞态护栏——调用方判空到删除的窗口内新条目落进来时，
/// rmdir 诚实失败而不是把新条目一起带走（remove_dir_all 没有这层保护，
/// 不能用于该场景）。调用方对失败天然容忍（空壳留到下一拍重试，无
/// 正确性影响）。`NotFound` 视为成功。
pub fn remove_dir_retry(dir: impl AsRef<Path>) -> std::io::Result<()> {
    let dir = dir.as_ref();
    let mut last_err = None;
    for attempt in 0..MAX_ATTEMPTS {
        match std::fs::remove_dir(dir) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                tracing::debug!(
                    dir = %dir.display(),
                    attempt,
                    error = %e,
                    "[FsUtil] 空目录删除失败，退避重试"
                );
                last_err = Some(e);
            }
        }
        std::thread::sleep(Duration::from_millis(BACKOFF_MS * (attempt as u64 + 1)));
    }
    match last_err {
        Some(e) => Err(e),
        None => Err(std::io::Error::other("remove_dir retry exhausted")),
    }
}

/// 带退避重试的单层空目录删除，返回是否删除成功。
///
/// 清理类变体（语义与 [`remove_dir_all_resilient`] / [`remove_file_resilient`]
/// 对称）：rmdir「非空即败」护栏原样保留——重试只针对 Windows 瞬时句柄
/// （AV/索引器短暂持有目录句柄），非空目录重试必败不误伤新条目。窗口内
/// 中间失败只落 `debug!`，彻底失败 `warn!` 留痕；不向上传播错误。裸
/// `let _ = std::fs::remove_dir` 的一次性空壳清理位点用本变体替代
/// （BUG-20261210-028：「下一拍自愈」不在场时单发必胜假设不成立）。
pub fn remove_dir_resilient(dir: impl AsRef<Path>) -> bool {
    let dir = dir.as_ref();
    match remove_dir_retry(dir) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(
                dir = %dir.display(),
                last_error = %e,
                "[FsUtil] 空目录删除重试耗尽（残留交清扫兜底）"
            );
            false
        }
    }
}

/// 带退避重试的单文件删除；耗尽后返回最后一次错误，`NotFound` 视为成功。
///
/// 操作面变体（rename 覆盖目标清理、临时文件清扫等「必须删掉才能继续」
/// 的路径）：与目录变体同理，Windows 上刚写完的文件会被 Defender/索引器
/// 瞬时持有句柄，单发 remove 必胜的假设在 CI runner 上不成立。
pub fn remove_file_retry(file: impl AsRef<Path>) -> std::io::Result<()> {
    let file = file.as_ref();
    let mut last_err = None;
    for attempt in 0..MAX_ATTEMPTS {
        match std::fs::remove_file(file) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                tracing::debug!(
                    file = %file.display(),
                    attempt,
                    error = %e,
                    "[FsUtil] 文件删除失败，退避重试"
                );
                last_err = Some(e);
            }
        }
        std::thread::sleep(Duration::from_millis(BACKOFF_MS * (attempt as u64 + 1)));
    }
    match last_err {
        Some(e) => Err(e),
        None => Err(std::io::Error::other("remove_file retry exhausted")),
    }
}

/// 带退避重试的单文件删除，返回是否删除成功。
///
/// 清理类变体：语义与目录版 [`remove_dir_all_resilient`] 对称——窗口内
/// 中间失败只落 `debug!`，彻底失败 `warn!` 留痕；不向上传播错误。
/// 「删除旧文件/临时文件失败 = 残留垃圾」的调用点用本变体替代裸
/// `let _ = std::fs::remove_file`（瞬时句柄场景单发必胜假设不成立）。
pub fn remove_file_resilient(file: impl AsRef<Path>) -> bool {
    let file = file.as_ref();
    match remove_file_retry(file) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(
                file = %file.display(),
                last_error = %e,
                "[FsUtil] 文件删除重试耗尽（残留交清扫兜底）"
            );
            false
        }
    }
}

/// 带退避重试的单文件读取；`NotFound` 不重试（真缺席是语义结果，立即返回），
/// 其余错误（Windows 上刚写完的文件被 Defender/索引器瞬时持有句柄等）按
/// 退避重试，耗尽后返回最后一次错误。
///
/// 「读自己刚写回的文件」的指纹/校验类调用点用本变体替代裸 `fs::read`：
/// 单发读必胜的假设与删除侧同样不成立，读失败被当成「文件缺席」会把
/// 合法自写内容误分类（BUG-20261229-001：redo 写回凭证落了 None 指纹，
/// 冲突预检豁免闸失明又回到假冲突）。
pub fn read_file_retry(file: impl AsRef<Path>) -> std::io::Result<Vec<u8>> {
    let file = file.as_ref();
    let mut last_err = None;
    for attempt in 0..MAX_ATTEMPTS {
        match std::fs::read(file) {
            Ok(bytes) => return Ok(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(e),
            Err(e) => {
                tracing::debug!(
                    file = %file.display(),
                    attempt,
                    error = %e,
                    "[FsUtil] 文件读取失败，退避重试"
                );
                last_err = Some(e);
            }
        }
        std::thread::sleep(Duration::from_millis(BACKOFF_MS * (attempt as u64 + 1)));
    }
    match last_err {
        Some(e) => Err(e),
        None => Err(std::io::Error::other("read_file retry exhausted")),
    }
}

/// [`remove_dir_all_retry`] 的异步包装。
///
/// 同步实现的 `thread::sleep` 退避不能直接进 async 上下文（阻塞 executor
/// 线程），故经 `spawn_blocking` 移入阻塞线程池执行——实现单一真相源不变，
/// 语义与同步版一致（`NotFound` 视为成功，耗尽返回最后错误）。
pub async fn remove_dir_all_retry_async(dir: impl AsRef<Path>) -> std::io::Result<()> {
    let dir = dir.as_ref().to_path_buf();
    tokio::task::spawn_blocking(move || remove_dir_all_retry(dir))
        .await
        .unwrap_or_else(|e| Err(std::io::Error::other(format!("spawn_blocking join: {e}"))))
}

/// [`remove_file_retry`] 的异步包装（[`remove_dir_all_retry_async`] 同款
/// `spawn_blocking` 模式——同步 `thread::sleep` 退避不阻塞 executor 线程，
/// 实现单一真相源不变，语义一致：`NotFound` 视为成功，耗尽返回最后错误）。
pub async fn remove_file_retry_async(file: impl AsRef<Path>) -> std::io::Result<()> {
    let file = file.as_ref().to_path_buf();
    tokio::task::spawn_blocking(move || remove_file_retry(file))
        .await
        .unwrap_or_else(|e| Err(std::io::Error::other(format!("spawn_blocking join: {e}"))))
}

/// [`remove_file_resilient`] 的异步包装（清理类变体，错误不向上传播）。
pub async fn remove_file_resilient_async(file: impl AsRef<Path>) -> bool {
    let file = file.as_ref().to_path_buf();
    match remove_file_retry_async(file.clone()).await {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(
                file = %file.display(),
                last_error = %e,
                "[FsUtil] 文件删除重试耗尽（残留交清扫兜底）"
            );
            false
        }
    }
}

/// [`remove_dir_resilient`] 的异步包装（清理类变体，错误不向上传播）。
///
/// BUG-20261210-028 补位：与 [`remove_dir_all_resilient_async`] 同款
/// `spawn_blocking` 模式——同步 `thread::sleep` 退避不阻塞 executor 线程，
/// 实现单一真相源不变；spawn 本身失败（join error）= false，与同步版
/// best-effort 语义一致。rmdir「非空即败」护栏在 async 包装下原样保留。
pub async fn remove_dir_resilient_async(dir: impl AsRef<Path>) -> bool {
    let dir = dir.as_ref().to_path_buf();
    tokio::task::spawn_blocking(move || remove_dir_resilient(&dir))
        .await
        .unwrap_or(false)
}

/// 剥离前导 UTF-8 BOM（`\u{FEFF}`）——字符串级原语（[`read_config_string`]
/// 的实现基础）。
///
/// BOM 不在 `char::is_whitespace` 内：`trim` / `trim_start` **不剥 BOM**，
/// 锚定开头的解析逻辑（serde_json 的「首字符必须是值」、SKILL.md
/// frontmatter 的 `^---` 判定）会被一个前导 BOM 破坏。需要剥 BOM 的
/// 解析入口一律走本函数，不自拼 `strip_prefix`。
/// （toml crate 按 TOML 规范容忍前导 BOM，见 [`read_config_string`] 注。）
pub fn strip_bom(content: &str) -> &str {
    content.strip_prefix('\u{feff}').unwrap_or(content)
}

/// 读取配置文件文本并剥离前导 UTF-8 BOM（`\u{FEFF}`）。
///
/// Windows 记事本「带 BOM 的 UTF-8」保存形态：serde_json 不认 BOM，报
/// `expected value at line 1 column 1` 一类无从定位的错误。toml crate
/// （锁内 0.8.2 / 1.1.6+spec-1.1.0）按 TOML 规范**容忍**前导 BOM
/// （nemesis-cluster tests.rs BUG-20261103-334 实测钉死，R1407 旧代码
/// 复核确认）——统一剥除是不依赖各解析器行为差异的防御纵深，勿据
/// 「toml 反正容忍」把读取点回退裸 `read_to_string`。所有「用户可手工
/// 编辑的 JSON/TOML 配置」读取点一律走本函数，不走裸 `read_to_string`。
/// 非 BOM 文件字节
/// 不变（`strip_prefix` 不命中时原 String 原样返回，零拷贝）。skills 域
/// 远程响应同款处理`nemesis-skills/src/modelscope_registry.rs`。
pub fn read_config_string(path: impl AsRef<Path>) -> std::io::Result<String> {
    let content = std::fs::read_to_string(path)?;
    Ok(strip_bom(&content).to_string())
}

/// [`read_config_string`] 的退避重试变体（BUG-20261229-002）：`NotFound`
/// 不重试（真缺席是语义结果，立即返回），其余错误（Windows 上 AV/索引器
/// 瞬时持有句柄等）按 [`read_file_retry`] 同款退避重试，耗尽返回最后错误。
///
/// 「热更探测/装载探测」类调用点用本变体替代裸 [`read_config_string`]：
/// 单发读失败被调用方折叠成「文件缺席/内容变化」会把合法在盘内容误分类
/// （实录：MCP 热更记账把瞬时读失败落成假 None，后续真删除时 None==None
/// 漏检——删除态对账结构性失明复活）。启动期一次性装载仍用
/// [`read_config_string`]（失败向上抛报，无记账语义）。
pub fn read_config_string_retry(path: impl AsRef<Path>) -> std::io::Result<String> {
    let bytes = read_file_retry(path)?;
    let content = String::from_utf8(bytes)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid UTF-8"))?;
    Ok(strip_bom(&content).to_string())
}

/// 上限读文本（BUG-20261229-007 整读族）：[`read_config_string`] 的有帽
/// 变体。读回后按 `max_bytes` 截断（字符边界安全，多字节字符不切半）并
/// 在文末追加诚实标记。
///
/// 语义：**截尾保头**——消费方（SKILL.md frontmatter/元数据提取、
/// load_skill 注入、persona bootstrap 进 system prompt）都是「头部即
/// 语义」的文本面，头部保留即可继续工作；尾部丢弃在文末显式声明，
/// 不静默。帽值族锚 [`pipe_cap::PIPE_CAPTURE_CAP_BYTES`]（1 MiB）与
/// `nemesis-skills::lint::MAX_SURFACE_FILE_BYTES`（同 1 MiB），调用方
/// 直接传值。防御面：LLM 可写/可装内容（工作区文件、远程注册表安装）
/// 超大载荷的全文读回 = 内存耗尽族，整读位点一律走本函数不走裸
/// `read_to_string`。
pub fn read_text_capped(path: impl AsRef<Path>, max_bytes: usize) -> std::io::Result<String> {
    let content = read_config_string(path)?;
    if content.len() <= max_bytes {
        return Ok(content);
    }
    let mut cut = max_bytes;
    while cut > 0 && !content.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut capped = content[..cut].to_string();
    capped.push_str(&format!(
        "\n[content truncated: exceeded {max_bytes} byte reader cap]\n"
    ));
    Ok(capped)
}

#[cfg(test)]
mod tests;

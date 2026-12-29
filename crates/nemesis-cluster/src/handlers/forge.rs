//! Forge action handler - processes forge_share and forge_get_reflections.
//!
//! Handles incoming forge-related RPC actions for cross-node learning:
//! - `forge_share`: receive a remote reflection report, sanitize, and store
//! - `forge_get_reflections`: list local reflections, optionally return content
//!
//! The handler integrates with `ForgeDataProvider` which abstracts file I/O
//! and sanitization, matching Go's `ForgeDataProvider` interface.

use std::path::{Path, PathBuf};

use crate::handlers::default_handler::HandleResult;

// ---------------------------------------------------------------------------
// ForgeDataProvider interface
// ---------------------------------------------------------------------------

/// Provider interface for forge data operations.
/// Decouples the handler from the forge package.
pub trait ForgeDataProvider: Send + Sync {
    /// Receive and store a remote reflection report.
    fn receive_reflection(&self, payload: &serde_json::Value) -> Result<(), String>;

    /// Get the list payload for reflections.
    fn get_reflections_list_payload(&self) -> serde_json::Value;

    /// Read the content of a specific reflection file.
    fn read_reflection_content(&self, filename: &str) -> Result<String, String>;

    /// Sanitize content before sending to remote nodes.
    fn sanitize_content(&self, content: &str) -> String;

    /// Clone into a boxed trait object.
    fn clone_boxed(&self) -> Box<dyn ForgeDataProvider>;
}

// ---------------------------------------------------------------------------
// Default file-based provider
// ---------------------------------------------------------------------------

/// Default file-based forge data provider that stores reflections on disk.
#[derive(Clone)]
pub struct FileForgeProvider {
    reflections_dir: PathBuf,
    remote_dir: PathBuf,
}

impl FileForgeProvider {
    /// Create a new file-based provider rooted at `workspace/forge/`.
    pub fn new(forge_dir: impl Into<PathBuf>) -> Self {
        let forge_dir = forge_dir.into();
        Self {
            reflections_dir: forge_dir.join("reflections"),
            remote_dir: forge_dir.join("reflections").join("remote"),
        }
    }

    /// Ensure the directories exist.
    fn ensure_dirs(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.reflections_dir)?;
        std::fs::create_dir_all(&self.remote_dir)?;
        Ok(())
    }

    /// Sanitize content by replacing sensitive patterns.
    ///
    /// This is a simplified version of Go's `Sanitizer`. A full implementation
    /// would handle API keys, private IPs, file paths, etc.
    fn do_sanitize(content: &str) -> String {
        let mut result = content.to_string();

        // Simple string-based redaction for common patterns
        result = redact_api_keys(&result);
        result = redact_private_ips(&result);
        result = redact_file_paths(&result);

        result
    }
}

/// Redact common API key patterns from content.
///
/// F-NEW-1（四轮审计）：`find` 返回字节下标，`pos+20` 可能落在
/// 多字节 UTF-8 字符中间——旧写法先切片后校验，长度检查只防越界不防
/// boundary，远端可控内容（forge_share 报告，`receive_reflection` →
/// `do_sanitize`）可构造 panic 杀死 handler。改为**逐字节预检**（`get`
/// 出界/跨字符返回 None + 全 ASCII 字母数字才通过），通过后切片必然
/// 安全且确为 AWS key 形态。
fn redact_api_keys(content: &str) -> String {
    // BUG-20261229-013：全量扫描——旧写法只检查首个 AKIA 候选（首个形态
    // 不完整即整体放弃；合法也只替换那一个 key 串，第二个不同 key 明文漏过）。
    // do_sanitize 是远端报告落盘前的脱敏单一闸，第二个敏感形态漏红 = 契约违反。
    // 单趟线性；游标恒在字符边界（find 命中点 + ASCII 字面推进）。
    let mut out = String::with_capacity(content.len());
    let mut cursor = 0usize;
    while let Some(rel) = content[cursor..].find("AKIA") {
        let pos = cursor + rel;
        let valid = content
            .as_bytes()
            .get(pos + 4..pos + 20)
            .is_some_and(|bytes| bytes.iter().all(|b| b.is_ascii_alphanumeric()));
        out.push_str(&content[cursor..pos]);
        if valid {
            out.push_str("[REDACTED_AWS_KEY]");
            cursor = pos + 20;
        } else {
            // 形态不完整：原样保留（"AKIA" 是 ASCII 字面），继续找下一处。
            out.push_str("AKIA");
            cursor = pos + 4;
        }
    }
    out.push_str(&content[cursor..]);
    out
}

/// Redact private/internal IP addresses.
///
/// BUG-20261229-013 复杂度面：单趟扫描 + 增量拼接替代逐次整串 `format!`
/// 重建（O(出现次数 × n) → O(n)），脱敏语义不变（前缀全量、候选 <3 点
/// 跳过前缀长度继续扫）。
fn redact_private_ips(content: &str) -> String {
    let mut result = content.to_string();

    // Replace common private IP prefixes
    for prefix in &[
        "192.168.", "10.", "172.16.", "172.17.", "172.18.", "172.19.",
    ] {
        let mut out = String::with_capacity(result.len());
        let mut cursor = 0usize;
        while cursor < result.len() {
            let Some(rel) = result[cursor..].find(prefix) else {
                break;
            };
            let pos = cursor + rel;
            // Find the end of the IP address
            let end = result[pos..]
                .find(|c: char| !c.is_ascii_digit() && c != '.')
                .map(|e| pos + e)
                .unwrap_or(result.len());
            let ip_str = &result[pos..end];
            // Only redact if it looks like a full IP (has at least 3 dots)
            if ip_str.matches('.').count() >= 3 {
                out.push_str(&result[cursor..pos]);
                out.push_str("[IP]");
                cursor = end;
            } else {
                // 形态不完整：文本原样保留（含前缀），仅推进扫描游标越过
                // 前缀自身字节（保留重叠候选的复检机会）。
                out.push_str(&result[cursor..pos + prefix.len()]);
                cursor = pos + prefix.len();
            }
        }
        out.push_str(&result[cursor..]);
        result = out;
    }

    result
}

/// Redact file paths that look like absolute paths.
///
/// BUG-20261229-013：改全量扫描——旧写法每前缀只处理**首次出现**（单个
/// `find` 无循环），同段内容第二个 `C:\Users\...`/`/home/...` 路径明文
/// 漏红落盘。前缀间仍串行复扫更新后的文本（与旧管线一致）。
fn redact_file_paths(content: &str) -> String {
    let mut result = content.to_string();

    // On Windows: C:\Users\... or C:\AI\...
    // On Linux: /home/..., /root/..., /etc/...
    // Simple heuristic: replace paths that start with / or drive letter
    for prefix in &["C:\\Users\\", "/home/", "/root/"] {
        let mut out = String::with_capacity(result.len());
        let mut cursor = 0usize;
        while cursor < result.len() {
            let Some(rel) = result[cursor..].find(prefix) else {
                break;
            };
            let pos = cursor + rel;
            let end = result[pos..]
                .find(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == ',')
                .map(|e| pos + e)
                .unwrap_or(result.len());
            out.push_str(&result[cursor..pos]);
            out.push_str("[REDACTED_PATH]");
            cursor = end;
        }
        out.push_str(&result[cursor..]);
        result = out;
    }

    result
}

impl ForgeDataProvider for FileForgeProvider {
    fn receive_reflection(&self, payload: &serde_json::Value) -> Result<(), String> {
        self.ensure_dirs().map_err(|e| e.to_string())?;

        let source_node = payload
            .get("source_node")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");

        let report = payload.get("report").ok_or("report field is required")?;

        // Generate a filename from source node and timestamp.
        // （三轮审计）：source_node 是远端可控标识符——文件
        // 名成分前消毒（仓内单一真相源白名单段消毒，`../` 等映射 `_`，真
        // 实节点名逐字节不变），否则 `remote-{source_node}-{ts}.json` 可逃
        // remote_dir 任意路径写（同族）。读侧 read_reflection_content
        // 已有 `file_name()` 围栏，本修只补写侧。
        let safe_name = nemesis_utils::sanitize::sanitize_path_segment(source_node);
        let timestamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let filename = format!("remote-{safe_name}-{}.json", timestamp);
        let path = self.remote_dir.join(&filename);

        // Sanitize the report before storing
        let report_str = serde_json::to_string_pretty(report).unwrap_or_default();
        let sanitized = Self::do_sanitize(&report_str);

        std::fs::write(&path, sanitized).map_err(|e| e.to_string())?;

        tracing::info!(
            source_node = source_node,
            path = %path.display(),
            "[ForgeHandler] Stored remote reflection report"
        );

        Ok(())
    }

    fn get_reflections_list_payload(&self) -> serde_json::Value {
        // LOW-14（四轮审计）：read_dir 顺序是平台实现细节
        // （NTFS 字典序 vs ext4 哈希序）——先收集后显式排序，列表顺序跨
        // 平台确定（对端按序消费/展示不漂）。
        let mut reflections = Vec::new();

        // Read local reflections
        if let Ok(entries) = std::fs::read_dir(&self.reflections_dir) {
            let mut names: Vec<String> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
                .filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(String::from))
                .collect();
            names.sort();
            for name in names {
                reflections.push(serde_json::json!({
                    "filename": name,
                    "remote": false,
                }));
            }
        }

        // Read remote reflections
        if let Ok(entries) = std::fs::read_dir(&self.remote_dir) {
            let mut names: Vec<String> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
                .filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(String::from))
                .collect();
            names.sort();
            for name in names {
                reflections.push(serde_json::json!({
                    "filename": name,
                    "remote": true,
                }));
            }
        }

        serde_json::json!({
            "reflections": reflections,
            "count": reflections.len(),
        })
    }

    fn read_reflection_content(&self, filename: &str) -> Result<String, String> {
        // Prevent path traversal
        let filename = Path::new(filename)
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("invalid filename")?;

        // Try local reflections first, then remote
        let local_path = self.reflections_dir.join(filename);
        let remote_path = self.remote_dir.join(filename);

        let path = if local_path.exists() {
            local_path
        } else if remote_path.exists() {
            remote_path
        } else {
            return Err(format!("reflection file not found: {}", filename));
        };

        std::fs::read_to_string(&path).map_err(|e| e.to_string())
    }

    fn sanitize_content(&self, content: &str) -> String {
        Self::do_sanitize(content)
    }

    fn clone_boxed(&self) -> Box<dyn ForgeDataProvider> {
        Box::new(self.clone())
    }
}

// ---------------------------------------------------------------------------
// Handler
// ---------------------------------------------------------------------------

/// Handler for forge-related cluster actions.
pub struct ForgeHandler {
    node_id: String,
    provider: Option<Box<dyn ForgeDataProvider>>,
}

impl ForgeHandler {
    /// Create a new forge handler with file-based storage.
    pub fn new(node_id: String) -> Self {
        Self {
            node_id,
            provider: None,
        }
    }

    /// Create a forge handler with a custom data provider.
    pub fn with_provider(node_id: String, provider: Box<dyn ForgeDataProvider>) -> Self {
        Self {
            node_id,
            provider: Some(provider),
        }
    }

    /// Set the data provider (used when forge is initialized after handler creation).
    pub fn set_provider(&mut self, provider: Box<dyn ForgeDataProvider>) {
        self.provider = Some(provider);
    }

    /// Handle a forge action (share or get_reflections).
    pub fn handle(&self, action: &str, payload: serde_json::Value) -> HandleResult {
        match action {
            "forge_share" => self.handle_share(payload),
            "forge_get_reflections" => self.handle_get_reflections(payload),
            _ => HandleResult {
                success: false,
                response: serde_json::Value::Null,
                error: Some(format!("Unknown forge action: {}", action)),
            },
        }
    }

    fn handle_share(&self, payload: serde_json::Value) -> HandleResult {
        let from = payload
            .get("from")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");

        tracing::info!(
            source_node = from,
            local_node = %self.node_id,
            "[ForgeHandler] Received forge reflection report from peer"
        );

        if payload.get("report").is_none() {
            return HandleResult {
                success: false,
                response: serde_json::Value::Null,
                error: Some("report field is required".into()),
            };
        }

        // If we have a provider, store the reflection
        if let Some(ref provider) = self.provider
            && let Err(e) = provider.receive_reflection(&payload)
        {
            tracing::error!(error = %e, "[ForgeHandler] Failed to store reflection");
            return HandleResult {
                success: false,
                response: serde_json::Value::Null,
                error: Some(format!("Failed to store reflection: {}", e)),
            };
        }

        HandleResult {
            success: true,
            response: serde_json::json!({
                "status": "received",
                "node_id": self.node_id,
                "timestamp": chrono::Local::now().to_rfc3339(),
            }),
            error: None,
        }
    }

    fn handle_get_reflections(&self, payload: serde_json::Value) -> HandleResult {
        let from = payload
            .get("from")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");

        tracing::info!(
            from = from,
            local_node = %self.node_id,
            "[ForgeHandler] Reflections list requested by peer"
        );

        let mut result = if let Some(ref provider) = self.provider {
            provider.get_reflections_list_payload()
        } else {
            serde_json::json!({
                "reflections": [],
                "count": 0,
            })
        };

        // If a specific reflection is requested, include its content (sanitized)
        if let Some(filename) = payload.get("filename").and_then(|v| v.as_str())
            && !filename.is_empty()
            && let Some(ref provider) = self.provider
        {
            match provider.read_reflection_content(filename) {
                Ok(content) => {
                    result["content"] =
                        serde_json::Value::String(provider.sanitize_content(&content));
                    result["filename"] = serde_json::Value::String(filename.into());
                }
                Err(e) => {
                    tracing::error!(
                        filename = filename,
                        error = %e,
                        "[ForgeHandler] Failed to read reflection"
                    );
                    return HandleResult {
                        success: false,
                        response: serde_json::Value::Null,
                        error: Some(format!("Failed to read reflection: {}", e)),
                    };
                }
            }
        }

        result["node_id"] = serde_json::Value::String(self.node_id.clone());

        HandleResult {
            success: true,
            response: result,
            error: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;

#[cfg(test)]
mod cov_tests;

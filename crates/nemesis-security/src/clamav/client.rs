//! ClamAV TCP client for the clamd daemon.

use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncWriteExt, BufReader};
// tests.rs 的假 clamd harness 经 `use super::*` 取用（生产代码已无
// read_line 消费点——BUG-20261122-020 后全部走 read_response_line_capped）。
#[cfg(test)]
use tokio::io::AsyncBufReadExt;
use tokio::net::TcpStream;

/// Scan result from clamd.
#[derive(Debug, Clone)]
pub struct ClamavScanResult {
    pub path: String,
    pub infected: bool,
    pub virus: String,
    pub raw: String,
}

impl ClamavScanResult {
    pub fn clean(&self) -> bool {
        !self.infected
    }
}

/// Strip the `\\?\` verbatim prefix `canonicalize()` prepends on Windows,
/// converting the UNC form (`\\?\UNC\server\share`) back to `\\server\share`
/// (BUG-20261130-078: stripping only `\\?\` yielded a malformed
/// `UNC\server\share` path). Plain paths pass through unchanged.
fn strip_verbatim_prefix(s: &str) -> String {
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    s.strip_prefix(r#"\\?\"#)
        .map(str::to_string)
        .unwrap_or_else(|| s.to_string())
}

/// TCP client for clamd.
pub struct Client {
    address: String,
    timeout: Duration,
    socket_addr: SocketAddr,
}

/// clamd 响应单行帽（字节）。clamd 是本机第三方守护进程，响应行不受我方
/// 完全控制（DB 重载卡死/被替换/版本 bug 都可能吐垃圾）——无界 read_line
/// 是 OOM 面（BUG-20261122-020）。真实 clamd 判据行（OK / FOUND / ERROR）
/// 远低于此帽；超帽 = 协议失步，诚实 Err（fail-closed——安全判据宁可
/// 失败不给假 clean）。
const MAX_RESPONSE_LINE_BYTES: usize = 64 * 1024;

/// clamd 响应单行的带帽读 + 一次性 lossy 解码（BUG-20261122-020；正解
/// 先例 = [`nemesis_utils::line_cap`]，MCP stdio stderr 排水同族）。
enum ReadLineOutcome {
    Eof,
    Line(String),
    Io(std::io::Error),
    Oversize,
}

async fn read_response_line_capped<R: AsyncBufRead + Unpin>(reader: &mut R) -> ReadLineOutcome {
    match nemesis_utils::line_cap::read_line_capped(reader, MAX_RESPONSE_LINE_BYTES).await {
        Err(e) => ReadLineOutcome::Io(e),
        Ok(None) => ReadLineOutcome::Eof,
        Ok(Some((mut raw, truncated))) => {
            if truncated {
                return ReadLineOutcome::Oversize;
            }
            // 剥尾部换行；字节收齐后一次性 lossy（分块 lossy 劈多字节
            // 字符的纪律见 line_cap 模块）。
            if raw.last() == Some(&b'\n') {
                raw.pop();
            }
            if raw.last() == Some(&b'\r') {
                raw.pop();
            }
            ReadLineOutcome::Line(String::from_utf8_lossy(&raw).into_owned())
        }
    }
}

impl Client {
    pub fn new(address: &str) -> Self {
        let socket_addr: SocketAddr = address.parse().unwrap_or("127.0.0.1:3310".parse().unwrap());
        Self {
            address: address.to_string(),
            timeout: Duration::from_secs(30),
            socket_addr,
        }
    }

    pub fn with_timeout(address: &str, timeout: Duration) -> Self {
        let socket_addr: SocketAddr = address.parse().unwrap_or("127.0.0.1:3310".parse().unwrap());
        Self {
            address: address.to_string(),
            timeout,
            socket_addr,
        }
    }

    pub fn address(&self) -> &str {
        &self.address
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Ping clamd to check if it's alive.
    pub async fn ping(&self) -> Result<(), String> {
        let resp = self.send_command("PING").await?;
        if resp != "PONG" {
            return Err(format!("unexpected ping response: {}", resp));
        }
        Ok(())
    }

    /// Ask clamd to shut down (clamd `SHUTDOWN` command). clamd typically closes
    /// the connection right after, so callers treat a read error as "already
    /// exiting". Used on bot exit to stop a clamd we are reusing (no child
    /// handle because we didn't spawn it); a spawned clamd is killed via its
    /// `Child` handle instead.
    pub async fn shutdown(&self) -> Result<(), String> {
        self.send_command("SHUTDOWN").await.map(|_| ())
    }

    /// Get clamd version.
    pub async fn version(&self) -> Result<String, String> {
        self.send_command("VERSION").await
    }

    /// Scan a single file by path.
    pub async fn scan_file(&self, file_path: &Path) -> Result<ClamavScanResult, String> {
        // clamd runs with its own working directory (clamav_path, set in
        // daemon.rs), so a *relative* path is resolved against clamd's cwd,
        // not ours. clamd then can't find the file and returns a not-found
        // response, which `parse_scan_response` reads as CLEAN (infected=false)
        // — a silent false-negative. Force an absolute path. On Windows,
        // canonicalize() prepends the `\\?\` verbatim prefix that clamd rejects
        // on the SCAN command line, so strip it — via `strip_verbatim_prefix`,
        // which also converts the UNC form (`\\?\UNC\server\share`, what
        // canonicalize emits for network paths) back to `\\server\share`
        // (BUG-20261130-078: stripping only `\\?\` yielded a malformed
        // `UNC\server\share` path that clamd can't resolve → not-found →
        // parsed as CLEAN, the same silent false-negative).
        let abs = match std::fs::canonicalize(file_path) {
            Ok(p) => std::path::PathBuf::from(strip_verbatim_prefix(&p.to_string_lossy())),
            Err(_) => file_path.to_path_buf(),
        };
        let path_str = abs.display().to_string();
        // BUG-20261123-040：路径含 CR/LF（Linux 文件名合法；来源 = 层 7 写
        // 路径扫描的代理可控文件名、下载 hook 的远端 Content-Disposition）
        // 无法安全走 `SCAN {path}` 命令行——send_command 的守卫会诚实拒绝，
        // 层 7 fail-open 语义下「拒绝」=「未扫放行」。此处改回落 INSTREAM
        // 内容扫描（读字节、分块上行，行框架无关），文件仍获得真实判定；
        // 读取失败按普通扫描错误上报（上游按既定 fail-open 语义处置）。
        // 内存上界由上游 Scanner::scan_file 的 max_file_size 闸先行钳制。
        if path_needs_instream_fallback(&path_str) {
            let bytes =
                std::fs::read(&abs).map_err(|e| format!("read file for instream fallback: {e}"))?;
            let mut result = self.scan_stream(&bytes).await?;
            result.path = path_str;
            return Ok(result);
        }
        let cmd = format!("SCAN {}", path_str);
        let resp = self.send_command(&cmd).await?;
        Ok(parse_scan_response(&resp))
    }

    /// Scan directory without stopping on infected files.
    pub async fn cont_scan(&self, path: &Path) -> Result<Vec<ClamavScanResult>, String> {
        let cmd = format!("CONTSCAN {}", path.display());
        let resp = self.send_command(&cmd).await?;
        Ok(parse_multi_scan_response(&resp))
    }

    /// Scan content using the INSTREAM protocol.
    pub async fn scan_stream(&self, content: &[u8]) -> Result<ClamavScanResult, String> {
        tokio::time::timeout(self.timeout, async {
            let mut stream = TcpStream::connect(&self.socket_addr)
                .await
                .map_err(|e| format!("failed to connect to clamd: {}", e))?;

            // Send INSTREAM command
            let cmd = b"nINSTREAM\n";
            stream
                .write_all(cmd)
                .await
                .map_err(|e| format!("failed to send INSTREAM: {}", e))?;

            // Stream in chunks with 4-byte big-endian length prefix
            let chunk_size = 32 * 1024;
            let mut offset = 0;
            while offset < content.len() {
                let end = (offset + chunk_size).min(content.len());
                let chunk = &content[offset..end];
                let len = chunk.len() as u32;
                stream
                    .write_all(&len.to_be_bytes())
                    .await
                    .map_err(|e| format!("write chunk len: {}", e))?;
                stream
                    .write_all(chunk)
                    .await
                    .map_err(|e| format!("write chunk data: {}", e))?;
                offset = end;
            }

            // Send termination (0-length chunk)
            stream
                .write_all(&0u32.to_be_bytes())
                .await
                .map_err(|e| format!("send termination: {}", e))?;

            // Read response（带帽行读：BUG-20261122-020）
            let mut reader = BufReader::new(stream);
            let resp_line = match read_response_line_capped(&mut reader).await {
                ReadLineOutcome::Line(l) => l,
                ReadLineOutcome::Oversize => {
                    return Err(format!(
                        "clamd response line exceeds {}KB cap — verdict refused",
                        MAX_RESPONSE_LINE_BYTES / 1024
                    ));
                }
                ReadLineOutcome::Eof => String::new(),
                ReadLineOutcome::Io(e) => return Err(format!("read response: {e}")),
            };

            // 空应答（clamd 收完 INSTREAM 后直接关连接、不给结论）必须报 Err，
            // 与 send_command 的空应答处理对称。原实现把空串喂给
            // parse_scan_response → Ok(raw=""、infected=false)，静默当 clean
            // ——与 scan_file 注释里"相对路径假阴性"同类的静默漏检面。
            if resp_line.trim().is_empty() {
                return Err("empty response from clamd".to_string());
            }

            Ok::<ClamavScanResult, String>(parse_scan_response(resp_line.trim()))
        })
        .await
        .map_err(|_| "scan_stream timed out".to_string())?
    }

    /// Reload the virus database.
    pub async fn reload(&self) -> Result<(), String> {
        let resp = self.send_command("RELOAD").await?;
        if resp.contains("RELOADING") {
            Ok(())
        } else {
            Err(format!("unexpected reload response: {}", resp))
        }
    }

    /// Get clamd statistics.
    pub async fn stats(&self) -> Result<String, String> {
        self.send_command("STATS").await
    }

    async fn send_command(&self, command: &str) -> Result<String, String> {
        // BUG-20261123-040 协议不变量守卫：clamd 是行框架协议
        // （`n{command}\n`），命令载荷携带 CR/LF 即成协议注入——注入命令在
        // clamd 侧照常执行（`SHUTDOWN` 杀引擎 → 层 7 后续全 fail-open）。
        // Linux 文件名合法含 `\n`，SCAN/CONTSCAN 的路径载荷可被代理/远端
        // 间接控制。守卫放 send_command 单点（覆盖全部现有与未来命令）；
        // scan_file 的 INSTREAM 回落在此守卫之前分叉，扫描面不受影响。
        if command.contains('\r') || command.contains('\n') {
            return Err(format!(
                "clamd command contains CR/LF — line-framed protocol would treat it as command injection (refused): {:40}",
                command
            ));
        }
        let stream = tokio::time::timeout(self.timeout, TcpStream::connect(&self.socket_addr))
            .await
            .map_err(|_| format!("connect to clamd at {} timed out", self.address))?
            .map_err(|e| format!("connect to clamd at {}: {}", self.address, e))?;

        let cmd = format!("n{}\n", command);
        let (read_half, mut write_half) = stream.into_split();
        write_half
            .write_all(cmd.as_bytes())
            .await
            .map_err(|e| format!("send command: {}", e))?;

        // 读侧总闸。此前只有 connect 包了 timeout，
        // read_line 循环无界——clamd 半死（TCP 已 accept 但不回包：DB 重载
        // 持锁 / 守护进程卡死）时 PING/SCAN/CONTSCAN 永久挂死，Layer 7 的
        // block_in_place + rt.block_on 一并挂死，工具调用永不返回（agent
        // loop 卡死在该调用上）。与 同族（那次修引擎下载
        // read_timeout，扫描链路这条漏网），与 scan_stream 的整体 timeout
        // 同语义：整个读循环共享一个截止点，写侧不计入窗口。
        let deadline = tokio::time::Instant::now() + self.timeout;
        let mut reader = BufReader::new(read_half);
        let mut lines = Vec::new();

        loop {
            let read =
                tokio::time::timeout_at(deadline, read_response_line_capped(&mut reader)).await;
            match read {
                Err(_) => {
                    return Err(format!(
                        "read response from clamd at {} timed out",
                        self.address
                    ));
                }
                Ok(ReadLineOutcome::Eof) => break,
                Ok(ReadLineOutcome::Oversize) => {
                    return Err(format!(
                        "clamd response line exceeds {}KB cap — verdict refused",
                        MAX_RESPONSE_LINE_BYTES / 1024
                    ));
                }
                Ok(ReadLineOutcome::Io(_)) => break,
                Ok(ReadLineOutcome::Line(line)) => {
                    let trimmed = line.trim().to_string();
                    if !trimmed.is_empty() {
                        lines.push(trimmed);
                    }
                    if is_single_response_command(command) {
                        break;
                    }
                }
            }
        }

        if lines.is_empty() {
            return Err("empty response from clamd".to_string());
        }

        Ok(lines.join("\n"))
    }
}

fn is_single_response_command(cmd: &str) -> bool {
    matches!(cmd, "PING" | "VERSION") || cmd.starts_with("SCAN ") || cmd.starts_with("CONTSCAN ")
}

/// BUG-20261123-040：`SCAN {path}` 命令行不能携带 CR/LF（行框架协议会把
/// 命令行剩余部分当新命令执行）。命中即回落 INSTREAM 内容扫描——纯函数
/// 便于跨平台单测（`\n` 文件名只在 Unix 可构造，决策逻辑本身平台无关）。
fn path_needs_instream_fallback(path_str: &str) -> bool {
    path_str.contains('\r') || path_str.contains('\n')
}

fn parse_scan_response(raw: &str) -> ClamavScanResult {
    let raw = raw.to_string();

    if raw.ends_with(" ERROR") {
        return ClamavScanResult {
            path: String::new(),
            infected: false,
            virus: String::new(),
            raw,
        };
    }

    if let Some(idx) = raw.rfind(": ") {
        let path = raw[..idx].to_string();
        let status = &raw[idx + 2..];

        if status.ends_with(" FOUND") {
            return ClamavScanResult {
                path,
                infected: true,
                virus: status.trim_end_matches(" FOUND").to_string(),
                raw,
            };
        } else if status == "OK" {
            return ClamavScanResult {
                path,
                infected: false,
                virus: String::new(),
                raw,
            };
        }
    }

    if raw.ends_with(" FOUND") {
        return ClamavScanResult {
            path: String::new(),
            infected: true,
            virus: raw.trim_end_matches(" FOUND").to_string(),
            raw,
        };
    }

    ClamavScanResult {
        path: String::new(),
        infected: false,
        virus: String::new(),
        raw,
    }
}

fn parse_multi_scan_response(raw: &str) -> Vec<ClamavScanResult> {
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| parse_scan_response(l.trim()))
        .collect()
}

#[cfg(test)]
mod tests;

//! MCP command - manage MCP (Model Context Protocol) servers.
//!
//! Provides full client connectivity via nemesis_mcp crate for
//! listing tools/resources/prompts and testing server connections.

use crate::common;
use anyhow::Result;
use nemesis_mcp::client::Client;

#[derive(clap::Subcommand)]
pub enum McpAction {
    /// List configured MCP servers
    List,
    /// Add a new MCP server (stdio: --command；HTTP: --url [+ --header])
    ///
    /// HTTP 服务直连示例（无需桥接脚本，一行复制即可执行）：
    ///   nemesisbot mcp add -n pet --url http://127.0.0.1:8808/mcp -H "Authorization: vault:pet-token"
    ///
    /// header 值支持 vault:/env:/yaml: 凭据引用（整值前缀，每次连接现查；
    /// 不支持 'Bearer vault:<别名>' 内嵌写法）。vault 值存完整头值
    /// （如 'Bearer <token>'），需先交互式写入：nemesisbot vault set pet-token
    /// （exec 工具无 stdin，无法代写）。
    Add {
        /// Server name
        #[arg(short, long)]
        name: String,
        /// Command to start server (stdio 形态；与 --url 互斥，恰给其一)
        #[arg(short, long)]
        command: Option<String>,
        /// URL of the MCP server (HTTP 形态，如 'http://localhost:8808/mcp'；与 --command 互斥)
        #[arg(short, long)]
        url: Option<String>,
        /// Transport type override (http|stdio；缺省按 --command/--url 推断)
        #[arg(long)]
        transport: Option<String>,
        /// HTTP request header, "KEY: VALUE" (HTTP 专用，可多次；值支持 vault:/env: 引用)
        #[arg(short = 'H', long)]
        header: Vec<String>,
        /// Arguments for command (stdio 专用，comma-separated)
        #[arg(short, long)]
        args: Option<String>,
        /// Environment variables (stdio 专用，KEY=VALUE)
        #[arg(short, long)]
        env: Vec<String>,
        /// Timeout in seconds
        #[arg(short, long, default_value_t = 30)]
        timeout: u64,
        /// 装前扫描命中时确认放行（风险自担；落 allowlist，同定义再接入免重复确认）
        #[arg(long)]
        confirm_scan_risk: bool,
    },
    /// Remove a MCP server
    Remove {
        /// Server name
        name: String,
    },
    /// Test a MCP server connection
    Test {
        /// Server name
        name: String,
    },
    /// Inspect MCP server details
    Inspect {
        /// Server name
        name: String,
    },
    /// List available tools from a server
    Tools {
        /// Server name
        name: String,
    },
    /// List available resources from a server
    Resources {
        /// Server name
        name: String,
    },
    /// List available prompts from a server
    Prompts {
        /// Server name
        name: String,
    },
    /// Discover capabilities of an MCP server (stdio or HTTP)
    Discover {
        /// Command to start the MCP server (for stdio-based servers)
        #[arg(short, long)]
        command: Option<String>,
        /// URL of the MCP server (for HTTP-based servers, e.g. 'http://localhost:8080/mcp')
        #[arg(short, long)]
        url: Option<String>,
        /// HTTP request header, "KEY: VALUE" (HTTP 专用，可多次；带认证探测)
        #[arg(short = 'H', long)]
        header: Vec<String>,
        /// Arguments for the command (stdio only, comma-separated)
        #[arg(short, long)]
        args: Option<String>,
        /// Timeout in seconds
        #[arg(short, long, default_value_t = 15)]
        timeout: u64,
    },
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// 读取 config.mcp.json 的**宽容真相源视图**（BUG-20261120-011）：
/// 经 [`nemesis_config::McpConfig`] 宽容解析（三形状 + servers/mcpServers
/// 混合吸收合并），CLI 诊断/查重面不再只认 servers 数组——mcpServers
/// 形状条目（宽容契约明示接纳的外部生态形态）此前对 find_server/list/
/// 查重/remove 整体隐形，而运行期 gateway 却正常挂载它们。返回
/// (enabled, 条目 Value 投影)；文件缺失 = (false, 空)。解析失败诚实 Err
/// （与运行期同命运）。投影为 Value 让 display/find 既有 Value 面零改动。
fn read_effective_mcp_config(
    mcp_cfg_path: &std::path::Path,
) -> Result<(bool, Vec<serde_json::Value>)> {
    if !mcp_cfg_path.exists() {
        return Ok((false, Vec::new()));
    }
    let data = nemesis_utils::fsutil::read_config_string(mcp_cfg_path)?;
    let raw: serde_json::Value =
        serde_json::from_str(&data).map_err(|e| anyhow::anyhow!("Invalid MCP config: {}", e))?;
    let cfg: nemesis_config::McpConfig = match serde_json::from_value(raw.clone()) {
        Ok(cfg) => cfg,
        // 坏类型文件（如 servers 是 map 的存量形状）typed 解析 Err——查重/
        // 诊断面退化为 raw 扫描（best-effort），不得堵死 cmd_add 的修复
        // 重写通路（test_cmd_add_non_array_servers_is_repaired_not_dropped
        // 钉住的契约：坏形状被修复而不是拒绝）。
        Err(_) => {
            let enabled = raw
                .get("enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let mut servers = Vec::new();
            if let Some(arr) = raw.get("servers").and_then(|v| v.as_array()) {
                servers.extend(arr.iter().filter(|v| v.is_object()).cloned());
            }
            if let Some(map) = raw.get("mcpServers").and_then(|v| v.as_object()) {
                for (key, sv) in map {
                    if sv.is_object() {
                        let mut entry = sv.clone();
                        if entry.get("name").is_none() {
                            entry["name"] = serde_json::Value::String(key.clone());
                        }
                        servers.push(entry);
                    }
                }
            }
            return Ok((enabled, servers));
        }
    };
    let servers = cfg
        .servers
        .iter()
        .map(|s| serde_json::to_value(s).unwrap_or(serde_json::Value::Null))
        .collect();
    Ok((cfg.enabled, servers))
}

fn find_server(mcp_cfg_path: &std::path::Path, name: &str) -> Result<Option<serde_json::Value>> {
    let (_, servers) = read_effective_mcp_config(mcp_cfg_path)?;
    for s in servers {
        if s.get("name").and_then(|v| v.as_str()) == Some(name) {
            return Ok(Some(s));
        }
    }
    Ok(None)
}

/// Connect to an MCP server, initialize, and return a client for use.
///
/// 单一真相源收敛：删除手搓的 `json_to_server_config`（只认
/// `timeout` 键、`env: null` 直接丢 env——与 Dashboard/MCP runtime 解析
/// 结果分叉的第三条解析路径）。现在 serde 直接解析为
/// [`nemesis_config::McpServerConfig`]：与全仓同一类型，宽容反序列化
/// （null/map 形状的 args/env、timeout/timeout_secs 双键）统一生效。
async fn connect_to_server(server: &serde_json::Value) -> Result<nemesis_mcp::client::McpClient> {
    let config: nemesis_config::McpServerConfig = serde_json::from_value(server.clone())
        .map_err(|e| anyhow::anyhow!("Invalid MCP server config: {}", e))?;
    // from_config 只认 stdio（HTTP 条目空 command 直接
    // 报错）；改用 from_server_config 按 transport_type 分派（与 manager
    // 注册路径同源），HTTP 型服务 test/tools/resources/prompts 直连。
    let mut client = nemesis_mcp::client::McpClient::from_server_config(&config)
        .map_err(|e| anyhow::anyhow!("Failed to create MCP client: {}", e))?;
    client
        .initialize()
        .await
        .map_err(|e| anyhow::anyhow!("Failed to initialize MCP connection: {}", e))?;
    Ok(client)
}

// ---------------------------------------------------------------------------
// Command implementations
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// mcp add 的请求校验（HTTP 化）
// ---------------------------------------------------------------------------

/// `mcp add` 的一次请求（校验后的形态）。
///
/// stdio（`--command`）与 HTTP（`--url`）两形态互斥，恰给其一；`--header`
/// 仅 HTTP 合法，`--args`/`--env` 仅 stdio 合法。校验规则单一权威 =
/// [`AddRequest::build`]（CLI 分发与单测共用）；本结构只承载语法校验，
/// 绝不解引用任何 `vault:`/`env:` 值（凭据真值只在连接期由
/// `nemesis-mcp` 现查）。
#[derive(Debug, Clone)]
struct AddRequest {
    name: String,
    /// "stdio" | "http"（已推断/已校验一致）
    transport: &'static str,
    command: Option<String>,
    url: Option<String>,
    headers: Vec<String>,
    args: Vec<String>,
    env: Vec<String>,
    timeout: u64,
}

impl AddRequest {
    #[allow(clippy::too_many_arguments)]
    fn build(
        name: &str,
        command: Option<&str>,
        url: Option<&str>,
        transport: Option<&str>,
        headers: &[String],
        args: Option<&str>,
        env: &[String],
        timeout: u64,
    ) -> Result<Self> {
        let command = command.map(str::trim).filter(|s| !s.is_empty());
        let url = url.map(str::trim).filter(|s| !s.is_empty());

        // 恰给其一
        match (command, url) {
            (Some(_), Some(_)) => anyhow::bail!(
                "--command 与 --url 只能给一个：stdio 服务用 --command，HTTP 服务用 --url"
            ),
            (None, None) => anyhow::bail!(
                "必须提供 --command <stdio 启动命令> 或 --url <HTTP 端点> 之一；\
                 HTTP 示例：nemesisbot mcp add -n pet --url http://127.0.0.1:8808/mcp \
                 -H \"Authorization: vault:pet-token\""
            ),
            _ => {}
        }

        // transport 显式值校验 + 与形态一致性；缺省按 command/url 推断
        let transport: &'static str = match transport.map(str::trim).filter(|s| !s.is_empty()) {
            None => {
                if url.is_some() {
                    "http"
                } else {
                    "stdio"
                }
            }
            Some(t) => match t.to_ascii_lowercase().as_str() {
                "http" => {
                    if command.is_some() {
                        anyhow::bail!(
                            "--transport http 与 --command 冲突（stdio 服务请用 --transport stdio 或省略）"
                        );
                    }
                    "http"
                }
                "stdio" => {
                    if url.is_some() {
                        anyhow::bail!(
                            "--transport stdio 与 --url 冲突（HTTP 服务请用 --transport http 或省略）"
                        );
                    }
                    "stdio"
                }
                other => anyhow::bail!("未知 transport '{}'（支持：http、stdio）", other),
            },
        };

        // 形态专属参数
        if transport == "http" {
            if args.map(str::trim).filter(|s| !s.is_empty()).is_some() {
                anyhow::bail!("--args 是 stdio 专用参数，HTTP 服务（--url）不支持");
            }
            if !env.is_empty() {
                anyhow::bail!("--env 是 stdio 专用参数，HTTP 服务（--url）不支持");
            }
        } else if !headers.is_empty() {
            anyhow::bail!("--header 是 HTTP 专用参数，stdio 服务（--command）不支持");
        }

        // header 行格式校验：只验语法与引用形态，绝不解析值
        for h in headers {
            validate_header_line(h)?;
        }

        // env 行格式校验：与 headers 同纪律——单一
        // 真相源 nemesis_config::validate_mcp_env_line，坏行在写入面 loud
        // 拒绝（此前静默落盘，挂载期被运行期跳过，变量无声消失）。

        for e in env {
            validate_env_line(e)?;
        }
        // 与旧版逐字节一致：split(',') + trim，不过滤空段
        let args: Vec<String> = args
            .map(|a| a.split(',').map(|s| s.trim().to_string()).collect())
            .unwrap_or_default();

        Ok(Self {
            name: name.to_string(),
            transport,
            command: command.map(str::to_string),
            url: url.map(str::to_string),
            headers: headers.to_vec(),
            args,
            env: env.to_vec(),
            timeout,
        })
    }
}

/// 校验一行 `"KEY: VALUE"` 头（CLI 侧语法闸）。规则单一权威 =
/// `nemesis_config::validate_mcp_header_line`（运行期 `resolved_header_pairs`
/// 与 Dashboard server.add/update 同源）：缺冒号 / 头名为空或含空白控制
/// 字符 / `Mcp-Session-Id` 保留头 / 整值 `vault:`/`env:`/`yaml:` 引用名为
/// 空或带首尾空格——只验语法，值原样落盘，绝不解引用。错误文案附加脱敏
/// 后的行（截掉值段），校验器本体不回显值段。
fn validate_header_line(line: &str) -> Result<()> {
    nemesis_config::validate_mcp_header_line(line)
        .map_err(|reason| anyhow::anyhow!("{reason}：{}", redact_header_for_error(line)))
}

/// env 行校验：规则单一权威 =
/// `nemesis_config::validate_mcp_env_line`（Dashboard server.add/update
/// 与运行期 `resolved_env` 同源）。错误文案附加脱敏后的行（截掉 '=' 后
/// 值段），校验器本体不回显值段。
fn validate_env_line(line: &str) -> Result<()> {
    nemesis_config::validate_mcp_env_line(line)
        .map_err(|reason| anyhow::anyhow!("{reason}：{}", redact_env_for_error(line)))
}

/// 错误消息里的 env 行脱敏：截掉 '=' 后的值段（值可能含凭据字面量）。
fn redact_env_for_error(line: &str) -> String {
    match line.split_once('=') {
        Some((name, _)) => format!("{}=<redacted>", name.trim()),
        None => "<redacted>".to_string(),
    }
}

/// 错误消息里的头行脱敏：截掉冒号后的值段（值可能含凭据字面量）。
fn redact_header_for_error(line: &str) -> String {
    match line.split_once(':') {
        Some((name, _)) => format!("{}: <redacted>", name.trim()),
        None => "<redacted>".to_string(),
    }
}

/// 收集 header 行中引用的 vault 别名（整值 `vault:<alias>` 前缀形态），
/// 用于 add 成功后的「凭据需交互式写入」提示与 test 401 诊断。
fn header_vault_aliases(headers: &[serde_json::Value]) -> Vec<String> {
    headers
        .iter()
        .filter_map(|v| v.as_str())
        .filter_map(|line| line.split_once(':').map(|(_, v)| v.trim()))
        .filter_map(|value| {
            value
                .strip_prefix("vault:")
                .filter(|alias| !alias.is_empty())
                .map(str::to_string)
        })
        .collect()
}

/// header 值内嵌引用前缀但非整值形态（如 `Bearer vault:x`）——运行期
/// `is_secret_reference` 只认整值前缀，内嵌形态按字面量整值发送，鉴权
/// 几乎必坏（外部设备实盘案例的隐性坑）。返回可疑行（仅用于提示；
/// 打印时只接头名，不回显值）。
fn embedded_ref_headers(headers: &[String]) -> Vec<String> {
    headers
        .iter()
        .filter(|h| match h.split_once(':') {
            Some((_, v)) => {
                let v = v.trim();
                ["vault:", "env:", "yaml:"]
                    .iter()
                    .any(|p| v.contains(p) && !v.starts_with(p))
            }
            None => false,
        })
        .cloned()
        .collect()
}

/// `mcp test` 的 HTTP 形态判定。
///
/// 与 [`nemesis_mcp::client::McpClient::from_server_config`] 的分派**同源**：
/// 同一别名集（`http` / `streamable_http` / `streamable-http`）、同大小写
/// 敏感语义，外加旧手写条目兼容（无 transport_type、无 command、有 url）。
/// 判定为 HTTP 才走直连测试分支；其余形态按 stdio 走 PATH 探测——与
/// 运行时分派一致，避免「test 一套口径、连接另一套口径」的断层。
/// `mcp list` 的命令显示值：与分派真相源的 stdio 回落同款（`command`
/// 空而 `url` 非空时显示 `url`——Dashboard stdio 约定命令存 url 字段），
/// 两者皆空回 "?"。
fn display_command_for(server: &serde_json::Value) -> String {
    let command = server.get("command").and_then(|v| v.as_str()).unwrap_or("");
    if !command.is_empty() {
        return command.to_string();
    }
    let url = server.get("url").and_then(|v| v.as_str()).unwrap_or("");
    if !url.is_empty() {
        url.to_string()
    } else {
        "?".to_string()
    }
}

fn server_entry_is_http(server: &serde_json::Value) -> bool {
    let transport_type = server
        .get("transport_type")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let url = server.get("url").and_then(|v| v.as_str()).unwrap_or("");
    matches!(
        transport_type,
        "http" | "streamable_http" | "streamable-http"
    ) || (transport_type.is_empty()
        && !url.is_empty()
        && server
            .get("command")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .is_empty())
}

/// Sync the master MCP switch in the home-root config.json.
///
/// When `mcp add` adds the first server, we flip `mcp.enabled = true` in
/// config.json so that the gateway sees MCP is enabled on next start.
///
/// 修复：此前从 config.mcp.json 父目录推导 config.json，得到
/// `<home>/workspace/config/config.json`——无人读取的位置，exists() 恒
/// miss，`mcp.enabled` 从不真正置位（静默 no-op）。现由调用方直传
/// `common::config_path(&home)`（真实主配置路径，唯一拼接点见
/// nemesis-path / common.rs）。
/// 读 config.json 原始 JSON（read_config_string 剥 BOM；坏文件 = None）。
/// BUG-20261221-028：preinstall 门 raw 解析专用——裸读时记事本 BOM →
/// None → 扫描门静默落默认，用户显式配置被无视。
#[cfg(feature = "security")]
fn read_config_raw(config_json_path: &std::path::Path) -> Option<serde_json::Value> {
    let raw = nemesis_utils::fsutil::read_config_string(config_json_path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn sync_mcp_master_switch(config_json_path: &std::path::Path, enabled: bool) -> Result<()> {
    if !config_json_path.exists() {
        return Ok(());
    }

    let mut cfg: serde_json::Value = serde_json::from_str(
        &nemesis_utils::fsutil::read_config_string(config_json_path)?,
    )?;
    if cfg
        .get("mcp")
        .and_then(|m| m.get("enabled"))
        .and_then(|v| v.as_bool())
        == Some(enabled)
    {
        return Ok(()); // already in desired state
    }

    // BUG-20261202-044：mcp 段为非对象标量（如手编 "mcp": false）时下方
    // IndexMut 会 panic——调用点在 config.mcp.json server 落盘之后（现改为
    // 先 sync 后落盘），panic 曾造成半成功态（server 已写入、总开关未翻）。
    // loud 拒绝（BUG-20261123-038 顶层非对象同款语义）；null 缺席走升格不拦。
    if let Some(existing) = cfg.get("mcp")
        && !existing.is_object()
        && !existing.is_null()
    {
        anyhow::bail!(
            "config.json 的 mcp 段必须是对象（当前为 {}）：请手工修正后再执行 mcp add",
            existing
        );
    }

    cfg["mcp"]["enabled"] = serde_json::Value::Bool(enabled);
    // 统一原子写入（mcp 总开关在主配置）。
    nemesis_utils::write_file_atomic(
        &config_json_path.to_string_lossy(),
        serde_json::to_string_pretty(&cfg)
            .unwrap_or_default()
            .as_bytes(),
        0o600,
    )
    .map_err(anyhow::Error::msg)?;
    tracing::info!(
        "[MCP] Synced master switch: config.json mcp.enabled = {}",
        enabled
    );
    Ok(())
}

fn cmd_list(mcp_cfg_path: &std::path::Path) -> Result<()> {
    // Check if MCP is explicitly disabled (even if config file doesn't exist yet)
    if let Ok(data) = nemesis_utils::fsutil::read_config_string(mcp_cfg_path)
        && let Ok(cfg) = serde_json::from_str::<serde_json::Value>(&data)
        && cfg.get("enabled").and_then(|v| v.as_bool()) == Some(false)
    {
        println!("MCP is disabled in config.");
        return Ok(());
    }

    if mcp_cfg_path.exists() {
        // 宽容真相源视图（BUG-20261120-011）：servers 数组 + mcpServers
        // 吸收合并后统一渲染，诊断面与运行期挂载面同源。
        let (enabled, servers) = read_effective_mcp_config(mcp_cfg_path)?;
        println!("Configured MCP Servers ({}):", servers.len());
        println!("-------------------------");

        if servers.is_empty() {
            println!("  No servers configured.");
        } else {
            for server in servers {
                let name = server.get("name").and_then(|v| v.as_str()).unwrap_or("?");
                let command = display_command_for(&server);
                let args = server
                    .get("args")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str())
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                // 收敛：规范键 timeout_secs，旧文件 timeout 键兼容读
                let timeout = server
                    .get("timeout_secs")
                    .or_else(|| server.get("timeout"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let env_count = server
                    .get("env")
                    .and_then(|v| v.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0);

                println!("  {}", name);
                if server_entry_is_http(&server) {
                    // HTTP 条目显示 URL——无 command 键，
                    // 走旧分支会打出误导性的 "Command: ?"。
                    let url = server.get("url").and_then(|v| v.as_str()).unwrap_or("?");
                    println!("    Transport: HTTP");
                    println!("    URL: {}", url);
                    let header_count = server
                        .get("headers")
                        .and_then(|v| v.as_array())
                        .map(|a| a.len())
                        .unwrap_or(0);
                    if header_count > 0 {
                        println!("    Headers: {} line(s)", header_count);
                    }
                } else {
                    println!("    Command: {} {}", command, args);
                }
                if timeout > 0 {
                    println!("    Timeout: {} seconds", timeout);
                }
                if env_count > 0 {
                    println!("    Environment: {} variable(s)", env_count);
                }
                println!();
            }
        }
        println!("  MCP enabled: {}", enabled);
    } else {
        println!("Configured MCP Servers (0):");
        println!("  No MCP configuration found.");
        println!("  Add a server with: nemesisbot mcp add -n <name> -c <command>");
        println!(
            "  HTTP server example: nemesisbot mcp add -n <name> --url http://127.0.0.1:8808/mcp \
             -H \"Authorization: vault:<alias>\""
        );
    }
    Ok(())
}

fn cmd_add(
    mcp_cfg_path: &std::path::Path,
    config_json_path: &std::path::Path,
    workspace: &std::path::Path,
    req: &AddRequest,
    confirm_scan_risk: bool,
) -> Result<()> {
    let dir = mcp_cfg_path.parent().unwrap();
    let _ = std::fs::create_dir_all(dir);
    // security feature 关 = 装前扫描不编译（门内消费，占位防 unused）。
    let _ = (workspace, confirm_scan_risk);

    let mut cfg = if mcp_cfg_path.exists() {
        serde_json::from_str::<serde_json::Value>(&nemesis_utils::fsutil::read_config_string(
            mcp_cfg_path,
        )?)?
    } else {
        serde_json::json!({"enabled": true, "servers": []})
    };
    // BUG-20261123-038 同族：顶层非对象（手改坏 `[...]`/标量）会让下方
    // servers 补建 `cfg["servers"] = ...` IndexMut panic、push 臂
    // `.expect("just normalized to array")` 同炸。顶层非对象不承载
    // enabled/servers 语义，无可修复形态——loud 拒绝（与
    // read_effective_mcp_config 的「解析失败诚实 Err」同口径）。
    if !cfg.is_object() {
        anyhow::bail!(
            "config.mcp.json 顶层必须是对象（当前为 {}）：无法接入新 MCP server；请修复或删除该文件后重试",
            if cfg.is_null() {
                "null"
            } else if cfg.is_array() {
                "array"
            } else {
                "scalar"
            }
        );
    }

    // Check for duplicate —— 宽容真相源视图（BUG-20261120-011）：查重面
    // 看到的是「运行期会挂载的全体条目」（servers 数组 + mcpServers 吸收
    // 合并），不再对 mcpServers 形状盲区假成功写出重复名条目。
    {
        let (_, effective) = read_effective_mcp_config(mcp_cfg_path)?;
        if effective
            .iter()
            .any(|s| s.get("name").and_then(|v| v.as_str()) == Some(req.name.as_str()))
        {
            anyhow::bail!(
                "Server '{}' already exists.
Remove it first: nemesisbot mcp remove {}",
                req.name,
                req.name
            );
        }
    }

    // stdio 旧写盘形态逐字节不变；HTTP 新形态带
    // transport_type/url/headers（headers 值原样落盘，凭据引用在连接期现查）。
    let server = if req.transport == "http" {
        serde_json::json!({
            "name": req.name,
            "transport_type": "http",
            "url": req.url,
            "headers": req.headers,
            "timeout_secs": req.timeout,
        })
    } else {
        serde_json::json!({
            "name": req.name,
            "command": req.command,
            "args": req.args,
            "env": req.env,
            // 收敛：写规范键 timeout_secs（读取侧双键兼容）
            "timeout_secs": req.timeout,
        })
    };

    // servers 数组缺失（旧 schema / 手工编辑）时补建，否则下面 push 静默
    // 跳过仍报成功 —— 用户以为已添加，实际文件里没有该服务器。
    if !cfg
        .get("servers")
        .map(serde_json::Value::is_array)
        .unwrap_or(false)
    {
        cfg["servers"] = serde_json::json!([]);
    }

    // #14 装前扫描门（W2 批三，2026-11-20 拍板）：新接入定义双信号扫描
    // （注入检测 + eval 规则）× 模式裁决。命中：On = 拒绝本次、重发加
    // --confirm-scan-risk；Enforced = 硬拒；confirm 放行落 allowlist
    // （同定义再接入免重复确认）。security feature 关 = 门不编译。
    #[cfg(feature = "security")]
    {
        use nemesis_config::PreinstallScanMode;
        use nemesis_security::preinstall as pre;

        // BUG-20261221-028：read_config_string 剥 BOM（裸读时记事本 BOM →
        // None → preinstall 扫描门静默落默认，用户显式配置被无视）。
        let raw = read_config_raw(config_json_path);
        let mode = nemesis_config::resolve_preinstall_scan(raw.as_ref());
        if mode != PreinstallScanMode::Off {
            let allowlist = pre::Allowlist::new(pre::Allowlist::path_in_workspace(workspace));
            let fingerprint = pre::definition_fingerprint(&server);
            let allowlisted = allowlist.contains(&fingerprint);
            let rules_path = nemesis_path::resolve_eval_rules_path_in_workspace(workspace);
            let rules = match nemesis_config::eval_rules::load_rules(&rules_path) {
                Ok(r) => Some(r),
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "装前扫描规则文件加载失败——规则信号缺席（注入检测照常）"
                    );
                    None
                }
            };
            let text = pre::definition_text(&server);
            let scan = pre::scan_text(&text, rules.as_ref());
            let decision = pre::decide(mode, allowlisted, &scan, confirm_scan_risk);
            // #53 安全事件流（W3 批一）：装前扫描命中即告警（High）——
            // 确认放行/待确认/强拒都是风险面；零命中 Allow 不告警。
            if !scan.is_clean() {
                let verdict_word = match &decision {
                    pre::PreinstallDecision::Allow => "confirm-accepted",
                    pre::PreinstallDecision::AllowAllowlisted => "allowlisted",
                    pre::PreinstallDecision::RequireConfirm => {
                        "require-confirm (denied this attempt)"
                    }
                    pre::PreinstallDecision::Reject => "rejected (enforced)",
                };
                nemesis_security::alert::emit(
                    nemesis_security::AlertKind::McpPreinstallRisk,
                    nemesis_security::AlertLevel::High,
                    "",
                    "mcp_add",
                    format!(
                        "MCP preinstall scan hit for '{}': {verdict_word}; findings: {}",
                        req.name,
                        scan.findings_summary().join("; ")
                    ),
                );
            }
            match decision {
                pre::PreinstallDecision::Allow | pre::PreinstallDecision::AllowAllowlisted => {
                    if !scan.is_clean() && !allowlisted {
                        // confirm 放行：落 allowlist 留痕 + 风险明示。
                        allowlist
                            .add(pre::AllowlistEntry {
                                fingerprint,
                                name: req.name.clone(),
                                verdict: "confirmed-risk-accepted".to_string(),
                                added_at: pre::now_rfc3339(),
                            })
                            .map_err(anyhow::Error::msg)?;
                        eprintln!("⚠ 装前扫描命中（已确认放行，风险自担）：");
                        for f in scan.findings_summary() {
                            eprintln!("  - {f}");
                        }
                    }
                }
                pre::PreinstallDecision::RequireConfirm => {
                    let findings = scan.findings_summary().join("\n  - ");
                    tracing::info!(name = %req.name, "MCP 装前扫描命中——CLI 待确认");
                    anyhow::bail!(
                        "装前扫描命中，拒绝接入「{}」（重发加 --confirm-scan-risk 确认放行，风险自担）：\n  - {findings}",
                        req.name
                    );
                }
                pre::PreinstallDecision::Reject => {
                    let findings = scan.findings_summary().join("\n  - ");
                    tracing::warn!(name = %req.name, "MCP 装前扫描强制拒绝（Enforced）");
                    anyhow::bail!(
                        "装前扫描命中且安全档位为强制（命中不可确认放行），拒绝接入「{}」：\n  - {findings}",
                        req.name
                    );
                }
            }
        }
    }

    cfg["servers"]
        .as_array_mut()
        .expect("just normalized to array")
        .push(server);
    cfg["enabled"] = serde_json::Value::Bool(true);

    // BUG-20261202-044：主开关同步前置——sync 失败（如 config.json mcp 段
    // 为非对象标量）时 server 条目零写入，杜绝「server 已落盘、总开关未翻」
    // 的半成功态（重复 add 报 already exists、list 报 disabled 的矛盾态）。
    // 先翻开关后写 server：写失败残留 true 开关 + 零 server 无害（挂载循环空转）。
    sync_mcp_master_switch(config_json_path, true)?;

    // 统一原子写入（config.mcp.json）。
    nemesis_utils::write_file_atomic(
        &mcp_cfg_path.to_string_lossy(),
        serde_json::to_string_pretty(&cfg)
            .unwrap_or_default()
            .as_bytes(),
        0o600,
    )
    .map_err(anyhow::Error::msg)?;

    println!("🔌 MCP server '{}' added.", req.name);
    println!("Configuration saved to: {}", mcp_cfg_path.display());
    if req.transport == "http" {
        println!("  Transport: HTTP");
        println!("  URL: {}", req.url.as_deref().unwrap_or("?"));
        if !req.headers.is_empty() {
            println!("  Headers: {} line(s)", req.headers.len());
        }
        println!("  Note: 运行中的 gateway 需重启后才会挂载新 server。");
        // 机制教训产品化（案例学费 → 内建提示）：vault 凭据只能交互式写入。
        let aliases = header_vault_aliases(
            &req.headers
                .iter()
                .map(|h| serde_json::json!(h))
                .collect::<Vec<_>>(),
        );
        if !aliases.is_empty() {
            println!();
            println!("🔐 Header 使用 vault 凭据引用（{}）。", aliases.join(", "));
            println!("   凭据需先交互式写入（exec 工具无 stdin，无法代写）：");
            for alias in &aliases {
                println!("     nemesisbot vault set {}", alias);
            }
            println!("   vault 值应为完整头值（如 'Bearer <token>'）——引用是整值形态，");
            println!("   不支持 'Bearer vault:<别名>' 内嵌写法（会按字面量发送）。");
        }
        // 内嵌引用形态 loud 提示（字面量发送，鉴权大概率失败）。
        for h in embedded_ref_headers(&req.headers) {
            let name = h.split_once(':').map(|(n, _)| n.trim()).unwrap_or("?");
            println!(
                "  ⚠ Header '{}' 的值内嵌 vault:/env: 引用——运行期按字面量发送，鉴权大概率失败；",
                name
            );
            println!(
                "    正确形态：'{}: vault:<别名>'，vault 值存完整头值（如 'Bearer <token>'）。",
                name
            );
        }
    }
    println!();
    // 缺陷 17：sanitize 前缀碰撞写面 warn（与加载面
    // McpManager::load_config 同源 helper）——碰撞名在热重载下第二个
    // 永不挂载、启动挂载工具键互相覆盖。
    if let Some(servers) = cfg["servers"].as_array() {
        let names: Vec<&str> = servers
            .iter()
            .filter_map(|s| s.get("name").and_then(|v| v.as_str()))
            .collect();
        for (prefix, group) in nemesis_mcp::adapter::sanitize_prefix_collisions(names) {
            if group.iter().any(|n| n == &req.name) {
                println!(
                    "  ⚠ 名字 [{}] 归一后共用工具前缀 '{}'——热重载只挂首个，建议改名其中一个（remove + add）。",
                    group.join(", "),
                    prefix
                );
            }
        }
    }
    println!("Next steps:");
    println!("  1. Test the connection: nemesisbot mcp test {}", req.name);
    println!("  2. List tools: nemesisbot mcp tools {}", req.name);
    Ok(())
}

fn cmd_remove(mcp_cfg_path: &std::path::Path, name: &str) -> Result<()> {
    if mcp_cfg_path.exists() {
        // 宽容真相源视图（BUG-20261120-011）：移除面吃全量条目（含
        // mcpServers 吸收合并），typed 落盘顺带把外来形状收敛为标准形状
        //（save_mcp_config 原子写，与 web/manager 写路径同一实现）。
        let data = nemesis_utils::fsutil::read_config_string(mcp_cfg_path)?;
        let mut cfg: nemesis_config::McpConfig = serde_json::from_str(&data)
            .map_err(|e| anyhow::anyhow!("Invalid MCP config: {}", e))?;
        let before = cfg.servers.len();
        cfg.servers.retain(|s| s.name != name);
        if cfg.servers.len() < before {
            nemesis_config::save_mcp_config(mcp_cfg_path, &cfg).map_err(anyhow::Error::msg)?;
            println!("MCP server '{}' removed.", name);
            println!("Restart agent/gateway to apply changes.");
        } else {
            anyhow::bail!("Server '{}' not found.", name);
        }
    } else {
        anyhow::bail!("Server '{}' not found.", name);
    }
    Ok(())
}

async fn cmd_test(mcp_cfg_path: &std::path::Path, name: &str) -> Result<()> {
    println!("🔌 Testing MCP server '{}'...", name);

    let server = match find_server(mcp_cfg_path, name)? {
        Some(s) => s,
        None => {
            anyhow::bail!("Server '{}' not found in configuration.", name);
        }
    };

    // HTTP 型条目跳过 PATH 探测直连；stdio 条目保持原路径。
    // 复查修复：别名集与大小写语义对齐 McpClient::from_server_config
    // （分派统一定义）——此前只认 "http"（且大小写不敏感），手写
    // streamable_http 条目会掉进 stdio 分支被 which::which("?") 误判
    // 「NOT found in PATH」跳过测试。
    if server_entry_is_http(&server) {
        let url = server.get("url").and_then(|v| v.as_str()).unwrap_or("");
        println!("  Transport: HTTP");
        println!("  URL: {}", url);
    } else {
        // 与分派真相源 stdio 回落同源：web 形态 stdio 条目命令存
        // url 字段——直读 command 键会探测 which("?") 误导跳过连接测试。
        let command = display_command_for(&server);
        println!("  Command: {}", command);

        // Check if command exists
        if which::which(&command).is_ok() {
            println!("  Command found in PATH: OK");
        } else {
            anyhow::bail!(
                "Command '{}' NOT found in PATH — connection test cannot pass.",
                command
            );
        }
    }

    println!("  Connecting...");
    match connect_to_server(&server).await {
        Ok(mut client) => {
            println!("✅ Connection: OK");

            if let Some(info) = client.server_info() {
                println!("  Server: {} v{}", info.name, info.version);
            }

            // Try listing tools
            match client.list_tools().await {
                Ok(tools) => println!("  Tools: {} available", tools.len()),
                Err(e) => println!("  Tools: error - {}", e),
            }

            client
                .close()
                .await
                .map_err(|e| anyhow::anyhow!("close error: {}", e))?;
            println!("  Disconnected: OK");
            println!();
            println!("✅ Test passed.");
        }
        Err(e) => {
            println!("❌ Connection: FAILED");
            println!("  Error: {:#}", e);
            // 机制教训产品化（连带小项 2）：401 且 header 含 vault 引用
            // → 指向 vault 条目检查（解析失败 WARN 跳过 = 头未注入，表现即 401）。
            let err_text = format!("{:#}", e);
            if err_text.contains("HTTP 401") {
                let aliases = header_vault_aliases(
                    server
                        .get("headers")
                        .and_then(|v| v.as_array())
                        .map(|a| a.as_slice())
                        .unwrap_or(&[]),
                );
                if !aliases.is_empty() {
                    println!(
                        "  诊断提示：服务端返回 401，且 header 使用 vault 凭据引用（{}）。",
                        aliases.join(", ")
                    );
                    println!("  检查凭据是否已写入：nemesisbot vault list；");
                    println!(
                        "  缺则交互式执行 nemesisbot vault set <别名>（exec 工具无 stdin，无法代写）；"
                    );
                    println!("  vault 值须为完整头值（如 'Bearer <token>'，引用不支持内嵌写法）。");
                }
            }
            // 失败 = 非零退出（自动化契约：agent/exec 工具靠退出码判断成败）。
            return Err(anyhow::anyhow!("connection test failed: {:#}", e));
        }
    }
    Ok(())
}

async fn cmd_tools(mcp_cfg_path: &std::path::Path, name: &str) -> Result<()> {
    println!("Fetching tools from MCP server '{}'...", name);

    let server = match find_server(mcp_cfg_path, name)? {
        Some(s) => s,
        None => anyhow::bail!("Server '{}' not found.", name),
    };

    let mut client = connect_to_server(&server).await?;
    let tools = client
        .list_tools()
        .await
        .map_err(|e| anyhow::anyhow!("list_tools failed: {}", e))?;

    if tools.is_empty() {
        println!("  No tools available.");
    } else {
        println!();
        println!("Found {} tool(s):", tools.len());
        println!("-------------------");
        for (i, tool) in tools.iter().enumerate() {
            let desc = tool.description.as_deref().unwrap_or("(no description)");
            println!("{}. {}", i + 1, tool.name);
            println!("   Description: {}", desc);

            // Extract parameters from input_schema
            if let Some(properties) = tool
                .input_schema
                .get("properties")
                .and_then(|v| v.as_object())
            {
                let required: Vec<&str> = tool
                    .input_schema
                    .get("required")
                    .and_then(|v| v.as_array())
                    .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
                    .unwrap_or_default();

                let param_names: Vec<String> = properties
                    .keys()
                    .map(|k| {
                        if required.contains(&k.as_str()) {
                            format!("{}*", k)
                        } else {
                            k.clone()
                        }
                    })
                    .collect();

                if !param_names.is_empty() {
                    println!("   Parameters: {}", param_names.join(", "));
                }
            }
        }
    }

    client
        .close()
        .await
        .map_err(|e| anyhow::anyhow!("close error: {}", e))?;
    Ok(())
}

async fn cmd_resources(mcp_cfg_path: &std::path::Path, name: &str) -> Result<()> {
    println!("Fetching resources from MCP server '{}'...", name);

    let server = match find_server(mcp_cfg_path, name)? {
        Some(s) => s,
        None => anyhow::bail!("Server '{}' not found.", name),
    };

    let mut client = connect_to_server(&server).await?;
    let resources = client
        .list_resources()
        .await
        .map_err(|e| anyhow::anyhow!("list_resources failed: {}", e))?;

    if resources.is_empty() {
        println!("  No resources available.");
    } else {
        println!();
        println!("Found {} resource(s):", resources.len());
        println!("-------------------");
        for (i, res) in resources.iter().enumerate() {
            println!("{}. {}", i + 1, res.name);
            println!("   URI: {}", res.uri);
            if let Some(desc) = res.description.as_deref()
                && !desc.is_empty()
            {
                println!("   Description: {}", desc);
            }
            if let Some(mime) = res.mime_type.as_deref()
                && !mime.is_empty()
            {
                println!("   MIME Type: {}", mime);
            }
        }
    }

    client
        .close()
        .await
        .map_err(|e| anyhow::anyhow!("close error: {}", e))?;
    Ok(())
}

async fn cmd_prompts(mcp_cfg_path: &std::path::Path, name: &str) -> Result<()> {
    println!("Fetching prompts from MCP server '{}'...", name);

    let server = match find_server(mcp_cfg_path, name)? {
        Some(s) => s,
        None => anyhow::bail!("Server '{}' not found.", name),
    };

    let mut client = connect_to_server(&server).await?;
    let prompts = client
        .list_prompts()
        .await
        .map_err(|e| anyhow::anyhow!("list_prompts failed: {}", e))?;

    if prompts.is_empty() {
        println!("  No prompts available.");
    } else {
        println!();
        println!("Found {} prompt(s):", prompts.len());
        println!("-------------------");
        for (i, p) in prompts.iter().enumerate() {
            println!("{}. {}", i + 1, p.name);
            if let Some(desc) = p.description.as_deref()
                && !desc.is_empty()
            {
                println!("   Description: {}", desc);
            }
            if !p.arguments.is_empty() {
                println!("   Arguments:");
                for arg in &p.arguments {
                    let required_marker = if arg.required.unwrap_or(false) {
                        "*"
                    } else {
                        ""
                    };
                    if let Some(arg_desc) = arg.description.as_deref() {
                        if !arg_desc.is_empty() {
                            println!("     - {}{}: {}", arg.name, required_marker, arg_desc);
                        } else {
                            println!("     - {}{}", arg.name, required_marker);
                        }
                    } else {
                        println!("     - {}{}", arg.name, required_marker);
                    }
                }
                println!("   (* = required)");
            }
        }
    }

    client
        .close()
        .await
        .map_err(|e| anyhow::anyhow!("close error: {}", e))?;
    Ok(())
}

fn cmd_inspect(mcp_cfg_path: &std::path::Path, name: &str) -> Result<()> {
    println!("Inspecting MCP server '{}'...", name);
    if let Some(server) = find_server(mcp_cfg_path, name)? {
        println!(
            "{}",
            serde_json::to_string_pretty(&server).unwrap_or_default()
        );
    } else {
        anyhow::bail!("Server '{}' not found.", name);
    }
    Ok(())
}

/// BUG-20261202-024：one-shot discovery 全败裁决（纯函数，可测）。
/// 三类能力查询（tools/resources/prompts）全部失败 → `Some(错误摘要)`，
/// 调用方非零退出；部分失败或零失败 → `None`（部分失败由调用方把
/// `failed_lists` 逐条打到 stdout，摘要不误导）。
fn discovery_all_failed(failed_lists: &[(&'static str, String)]) -> Option<String> {
    // 与 manager 侧三个 list 查询恒等（tools/resources/prompts）。
    const TOTAL_QUERIES: usize = 3;
    if failed_lists.len() < TOTAL_QUERIES {
        return None;
    }
    let detail = failed_lists
        .iter()
        .map(|(name, err)| format!("{name}: {err}"))
        .collect::<Vec<_>>()
        .join("; ");
    Some(format!(
        "discovery produced nothing: all {TOTAL_QUERIES} capability queries failed \
         ({detail}) — server reached initialize but every list errored; \
         this is NOT a capability-less server"
    ))
}

async fn cmd_discover(
    command: Option<&str>,
    url: Option<&str>,
    headers: &[String],
    args: Option<&str>,
    timeout: u64,
) -> Result<()> {
    let result = match (url, command) {
        (Some(url), _) => {
            println!("Discovering MCP HTTP server: {}", url);
            // --header 带认证探测（值可含 vault:/env: 引用，
            // 与运行时头消费化同源；CLI 侧只验语法不解引用）。
            for h in headers {
                validate_header_line(h)?;
            }
            nemesis_mcp::manager::discover_server_metadata_http_with_headers(
                url,
                headers.to_vec(),
                timeout,
            )
            .await
        }
        (None, Some(command)) => {
            println!("Discovering MCP server: {}", command);
            let tool_args: Vec<String> = args
                .map(|a| a.split(',').map(|s| s.trim().to_string()).collect())
                .unwrap_or_default();
            // BUG-20261123-037：CLI 侧显式传 None（继承进程 cwd）——终端里
            // 用户手动 cwd 是显式意志，不锚 workspace（gateway 装配路径才
            // 注入 workspace 根）。
            nemesis_mcp::manager::discover_server_metadata(
                command,
                tool_args,
                vec![],
                timeout,
                None,
            )
            .await
        }
        (None, None) => {
            anyhow::bail!("provide either --command <path> or --url <url>");
        }
    };

    match result {
        Ok(result) => {
            // BUG-20261202-024：全败 ≠ 真零能力。三类查询全失败 → 非零退出
            // （自动化契约，同 cmd_test 连接失败口径——agent/exec 靠退出码
            // 判断成败，此前全败返回 0 + 全 (none) 摘要，服务器能力残缺被
            // 误读成无能力）；部分失败 → stdout 逐条 ⚠ 后照常输出摘要。
            if let Some(msg) = discovery_all_failed(&result.failed_lists) {
                anyhow::bail!("{}", msg);
            }
            for (name, err) in &result.failed_lists {
                println!("  ⚠ {name} query failed: {err}");
            }

            // Server info
            if let Some(ref info) = result.server_info {
                println!("\n  Server: {} v{}", info.name, info.version);
            } else {
                println!("\n  Server: (unknown)");
            }

            // Tools
            if result.tools.is_empty() {
                println!("\n  Tools: (none)");
            } else {
                println!("\n  Tools ({}):", result.tools.len());
                println!("  -------------------");
                for (i, tool) in result.tools.iter().enumerate() {
                    let desc = tool.description.as_deref().unwrap_or("(no description)");
                    println!("  {}. {}", i + 1, tool.name);
                    println!("     {}", desc);

                    if let Some(props) = tool
                        .input_schema
                        .get("properties")
                        .and_then(|p| p.as_object())
                    {
                        let required: Vec<&str> = tool
                            .input_schema
                            .get("required")
                            .and_then(|r| r.as_array())
                            .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
                            .unwrap_or_default();
                        let param_names: Vec<String> = props
                            .keys()
                            .map(|k| {
                                if required.contains(&k.as_str()) {
                                    format!("{}*", k)
                                } else {
                                    k.clone()
                                }
                            })
                            .collect();
                        if !param_names.is_empty() {
                            println!("     Parameters: {}", param_names.join(", "));
                        }
                    }
                }
            }

            // Resources
            if result.resources.is_empty() {
                println!("\n  Resources: (none)");
            } else {
                println!("\n  Resources ({}):", result.resources.len());
                println!("  -------------------");
                for (i, res) in result.resources.iter().enumerate() {
                    println!("  {}. {} ({})", i + 1, res.name, res.uri);
                    if let Some(desc) = res.description.as_deref()
                        && !desc.is_empty()
                    {
                        println!("     {}", desc);
                    }
                }
            }

            // Prompts
            if result.prompts.is_empty() {
                println!("\n  Prompts: (none)");
            } else {
                println!("\n  Prompts ({}):", result.prompts.len());
                println!("  -------------------");
                for (i, p) in result.prompts.iter().enumerate() {
                    println!("  {}. {}", i + 1, p.name);
                    if let Some(desc) = p.description.as_deref()
                        && !desc.is_empty()
                    {
                        println!("     {}", desc);
                    }
                }
            }

            println!("\nDiscovery complete.");
        }
        Err(e) => {
            anyhow::bail!("Discovery failed: {}", e);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Main dispatch
// ---------------------------------------------------------------------------

pub fn run(action: McpAction, local: bool) -> Result<()> {
    let home = common::resolve_home(local);
    let mcp_cfg_path = common::mcp_config_path(&home);

    match action {
        McpAction::List => cmd_list(&mcp_cfg_path)?,
        McpAction::Add {
            name,
            command,
            url,
            transport,
            header,
            args,
            env,
            timeout,
            confirm_scan_risk,
        } => {
            let req = AddRequest::build(
                &name,
                command.as_deref(),
                url.as_deref(),
                transport.as_deref(),
                &header,
                args.as_deref(),
                &env,
                timeout,
            )?;
            cmd_add(
                &mcp_cfg_path,
                &common::config_path(&home),
                &common::workspace_path(&home),
                &req,
                confirm_scan_risk,
            )?;
        }
        McpAction::Remove { name } => cmd_remove(&mcp_cfg_path, &name)?,
        McpAction::Test { name } => {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(cmd_test(&mcp_cfg_path, &name))
            })?;
        }
        McpAction::Inspect { name } => cmd_inspect(&mcp_cfg_path, &name)?,
        McpAction::Tools { name } => {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(cmd_tools(&mcp_cfg_path, &name))
            })?;
        }
        McpAction::Resources { name } => {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(cmd_resources(&mcp_cfg_path, &name))
            })?;
        }
        McpAction::Prompts { name } => {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(cmd_prompts(&mcp_cfg_path, &name))
            })?;
        }
        McpAction::Discover {
            command,
            url,
            header,
            args,
            timeout,
        } => {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(cmd_discover(
                    command.as_deref(),
                    url.as_deref(),
                    &header,
                    args.as_deref(),
                    timeout,
                ))
            })?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;

//! Channel command - manage communication channels.

use crate::common;
use anyhow::Result;

const KNOWN_CHANNELS: &[&str] = &[
    "web",
    "websocket",
    "telegram",
    "discord",
    "whatsapp",
    "feishu",
    "slack",
    "line",
    "onebot",
    "qq",
    "dingtalk",
    "maixcam",
    "external",
    "desktoppet",
];

#[derive(clap::Subcommand)]
pub enum ChannelAction {
    /// List all channels and their status
    List,
    /// Enable a channel
    Enable {
        /// Channel name
        name: String,
    },
    /// Disable a channel
    Disable {
        /// Channel name
        name: String,
    },
    /// Show channel detailed status
    Status {
        /// Channel name
        name: String,
    },
    /// Web channel specific commands
    Web {
        #[command(subcommand)]
        action: WebAction,
    },
    /// WebSocket channel specific commands
    WebSocket {
        #[command(subcommand)]
        action: WebSocketAction,
    },
    /// External channel specific commands
    External {
        #[command(subcommand)]
        action: ExternalAction,
    },
}

#[derive(clap::Subcommand)]
pub enum WebAction {
    /// Set authentication token interactively
    Auth,
    /// Set authentication token directly
    AuthSet { token: String },
    /// Show current token (masked)
    AuthGet,
    /// Set web server host
    Host { host: String },
    /// Set web server port
    Port { port: u16 },
    /// Show web channel status
    Status,
    /// Clear authentication token
    Clear,
    /// Show detailed configuration
    Config,
}

#[derive(clap::Subcommand)]
pub enum WebSocketAction {
    /// Interactive setup
    Setup,
    /// Show configuration
    Config,
    /// Set a configuration parameter
    Set {
        /// Parameter name (host, port, path, auth_token, enabled)
        key: String,
        /// Parameter value
        value: String,
    },
    /// Get a configuration parameter
    Get {
        /// Parameter name
        key: String,
    },
}

#[derive(clap::Subcommand)]
pub enum ExternalAction {
    /// Interactive setup
    Setup,
    /// Show configuration
    Config,
    /// Test external programs
    Test,
    /// Set a configuration parameter
    Set { key: String, value: String },
    /// Get a configuration parameter
    Get { key: String },
}

pub fn run(action: ChannelAction, local: bool) -> Result<()> {
    let home = common::resolve_home(local);
    let cfg_path = common::config_path(&home);

    match action {
        ChannelAction::List => {
            println!("NemesisBot Channel Status");
            println!("========================");
            println!();
            println!("{:<12} {:<12}", "Channel", "Status");
            println!("{}", "-".repeat(30));

            if cfg_path.exists() {
                let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
                let cfg: serde_json::Value = serde_json::from_str(&data)?;
                for ch in KNOWN_CHANNELS {
                    let section = cfg.get("channels").and_then(|c| c.get(*ch));
                    // BUG-20261206-085：web 的 enabled 经 env 优先取值。
                    let enabled = if *ch == "web" {
                        web_enabled_effective(section)
                    } else {
                        section
                            .and_then(|c| c.get("enabled"))
                            .and_then(|v| v.as_bool())
                    }
                    .unwrap_or(false);
                    println!(
                        "{:<12} {:<12}",
                        ch,
                        if enabled { "enabled" } else { "disabled" }
                    );
                }
            } else {
                for ch in KNOWN_CHANNELS {
                    println!("{:<12} {:<12}", ch, "unknown");
                }
            }
            println!();
            println!("Note: 'Running' status is only accurate when gateway is running.");
        }
        ChannelAction::Enable { name } => {
            if !KNOWN_CHANNELS.contains(&name.as_str()) {
                // BUG-20261214-004：未知频道此前打印「Unknown channel」却
                // return Ok(())——退码 0 假成功（BUG-20261205-059 同族），
                // 脚本按退码判成败会把 typo 当已生效。
                anyhow::bail!(
                    "Unknown channel: {} (available: {})",
                    name,
                    KNOWN_CHANNELS.join(", ")
                );
            }
            // BUG-20261205-062：守卫已删——config 不存在时
            // set_channel_config_value 内 bail loud 报错；此前 if exists
            // 守卫跳过写入后仍打印 "Channel enabled"（假成功，059 同族）。
            set_channel_config_value(&cfg_path, &name, "enabled", serde_json::Value::Bool(true))?;
            println!("Channel '{}' enabled.", name);
            println!("Restart gateway for changes to take effect.");
        }
        ChannelAction::Disable { name } => {
            if !KNOWN_CHANNELS.contains(&name.as_str()) {
                // BUG-20261214-004：同 Enable 臂——退码 0 假成功修正。
                anyhow::bail!(
                    "Unknown channel: {} (available: {})",
                    name,
                    KNOWN_CHANNELS.join(", ")
                );
            }
            // BUG-20261205-062 复核：维持既有语义拍板——Disable 对「无
            // config」「条目缺席」都是 no-op（频道本就未启用，禁用意图已
            // 满足；不物化 {enabled:false} 假条目，wave_b + noop 双测试钉），
            // 打印 disabled 是真实状态描述非假成功。损坏形态（条目非
            // object）loud 拒绝。与 Enable（缺席必须物化）不对称是刻意的。
            if cfg_path.exists() {
                let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
                let mut cfg: serde_json::Value = serde_json::from_str(&data)?;
                if let Some(ch) = cfg.pointer_mut(&format!("/channels/{}", name)) {
                    let obj = ch.as_object_mut().ok_or_else(|| {
                        anyhow::anyhow!(
                            "config.json 中 channels.{} 不是 JSON 对象（配置已损坏），\
                             拒绝覆盖以免丢失数据；请手工修正该条目后重试",
                            name
                        )
                    })?;
                    obj.insert("enabled".to_string(), serde_json::Value::Bool(false));
                }
                // 统一原子写入（主 config 含 API key，0600）。序列化
                // 失败 loud 报错而非 unwrap_or_default 静默写空文件（model-4
                // 同款纪律；Value 序列化当前不可达失败，保底不写空）。
                let body = serde_json::to_string_pretty(&cfg)
                    .map_err(|e| anyhow::anyhow!("序列化 config 失败: {e}"))?;
                nemesis_utils::write_file_atomic(
                    &cfg_path.to_string_lossy(),
                    body.as_bytes(),
                    0o600,
                )
                .map_err(anyhow::Error::msg)?;
            }
            println!("Channel '{}' disabled.", name);
        }
        ChannelAction::Status { name } => {
            println!("  {} Channel Status", name);
            println!("  {}", "=".repeat(30));
            if cfg_path.exists() {
                let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
                let cfg: serde_json::Value = serde_json::from_str(&data)?;
                if let Some(ch) = cfg.get("channels").and_then(|c| c.get(&name)) {
                    // BUG-20261206-085：web 三键 env 优先。
                    let enabled = (if name == "web" {
                        web_enabled_effective(Some(ch))
                    } else {
                        ch.get("enabled").and_then(|v| v.as_bool())
                    })
                    .unwrap_or(false);
                    match name.as_str() {
                        "web" => {
                            let host = web_host_effective(Some(ch));
                            let port = web_port_effective(Some(ch));
                            let auth = ch.get("auth_token").and_then(|v| v.as_str()).unwrap_or("");
                            let has_auth = !auth.is_empty();
                            println!("  Enabled: {}", enabled);
                            println!("  Host: {}", host);
                            println!("  Port: {}", port);
                            println!(
                                "  Authentication: {}",
                                if has_auth { "enabled" } else { "disabled" }
                            );
                            if has_auth {
                                let last4 = if auth.len() > 4 {
                                    let s = nemesis_types::utils::ceil_char_boundary(
                                        auth,
                                        auth.len() - 4,
                                    );
                                    &auth[s..]
                                } else {
                                    auth
                                };
                                println!("  Auth Token: ****{} (length: {})", last4, auth.len());
                            }
                            println!("  Access URL: http://{}:{}", host, port);
                        }
                        "websocket" => {
                            let host = ch
                                .get("host")
                                .and_then(|v| v.as_str())
                                .unwrap_or("127.0.0.1");
                            let port = read_port_flex(ch.get("port"), 49001);
                            let path = ch.get("path").and_then(|v| v.as_str()).unwrap_or("/ws");
                            let auth = ch.get("auth_token").and_then(|v| v.as_str()).unwrap_or("");
                            let has_auth = !auth.is_empty();
                            println!("  Enabled: {}", enabled);
                            println!("  Host: {}", host);
                            println!("  Port: {}", port);
                            println!("  Path: {}", path);
                            println!(
                                "  Authentication: {}",
                                if has_auth { "enabled" } else { "disabled" }
                            );
                            println!("  Connection URL: ws://{}:{}{}", host, port, path);
                        }
                        _ => {
                            println!("  Enabled: {}", enabled);
                            if let Some(obj) = ch.as_object() {
                                for (k, v) in obj {
                                    if k != "enabled" {
                                        // BUG-20261205-063：凭据键掩码显示
                                        // （telegram.token 等此前明文回显；
                                        // web/websocket 臂既有掩码，通配臂漏）。
                                        match mask_credential_value(k, v) {
                                            Some(masked) => println!("  {}: {}", k, masked),
                                            None => println!("  {}: {}", k, v),
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    println!("  Not configured.");
                }
            } else {
                println!("  No configuration found.");
            }
        }
        ChannelAction::Web { action } => {
            match action {
                WebAction::Auth => {
                    use std::io::{self, Write};
                    println!("Set Web Authentication Token");
                    println!("  Note: The auth token protects access to the Web UI.");
                    print!("Token: ");
                    io::stdout().flush().ok();
                    let mut token = String::new();
                    io::stdin().read_line(&mut token).ok();
                    let token = token.trim().to_string();
                    if token.is_empty() {
                        // BUG-20261205-059：自称 Error 却 Ok(())=退码假成功。
                        anyhow::bail!("Token cannot be empty.");
                    }
                    if token.len() < 8 {
                        println!(
                            "  Warning: Token is short (less than 8 characters). Consider using a longer token."
                        );
                    }
                    print!("  Save this token? (y/N): ");
                    io::stdout().flush().ok();
                    let mut answer = String::new();
                    io::stdin().read_line(&mut answer).ok();
                    if answer.trim().to_lowercase() != "y" {
                        println!("  Cancelled.");
                        return Ok(());
                    }
                    set_channel_config(&cfg_path, "web", "auth_token", &token)?;
                    println!(
                        "  Web auth token set: {}****",
                        if token.len() > 4 {
                            let e = nemesis_types::utils::floor_char_boundary(&token, 4);
                            &token[..e]
                        } else {
                            "***"
                        }
                    );
                }
                WebAction::AuthSet { token } => {
                    if token.is_empty() {
                        // BUG-20261205-059：自称 Error 却 Ok(())=退码假成功。
                        anyhow::bail!("Token cannot be empty.");
                    }
                    if token.len() < 8 {
                        println!(
                            "  Warning: Token is short. Consider using a longer token for better security."
                        );
                    }
                    set_channel_config(&cfg_path, "web", "auth_token", &token)?;
                    println!(
                        "  Web auth token set: {}****",
                        if token.len() > 4 {
                            let e = nemesis_types::utils::floor_char_boundary(&token, 4);
                            &token[..e]
                        } else {
                            "***"
                        }
                    );
                }
                WebAction::AuthGet => {
                    let masked = get_channel_config(&cfg_path, "web", "auth_token")
                        .map(|v| common::format_token(&v))
                        .unwrap_or_else(|| "(not set)".to_string());
                    println!("Web auth token: {}", masked);
                }
                WebAction::Host { host } => {
                    set_channel_config(&cfg_path, "web", "host", &host)?;
                    println!("Web host set to: {}", host);
                }
                WebAction::Port { port } => {
                    // BUG-20261214-004：web 臂补零值闸（web-socket set port
                    // 同款校验此前只覆盖 websocket 臂，port 0 会静默落盘）。
                    if port == 0 {
                        anyhow::bail!("Port cannot be 0");
                    }
                    // 数字落盘（旧实现 to_string() 存字符串，typed 读侧
                    // i64 解析失败会拖垮整个 config 加载）
                    set_channel_config_value(&cfg_path, "web", "port", serde_json::json!(port))?;
                    println!("Web port set to: {}", port);
                }
                WebAction::Status => {
                    println!("  Web Channel Status");
                    println!("  ==================");
                    if cfg_path.exists() {
                        let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
                        let cfg: serde_json::Value = serde_json::from_str(&data)?;
                        if let Some(web) = cfg.get("channels").and_then(|c| c.get("web")) {
                            // BUG-20261206-085：enabled/host/port 经 env 优先取值。
                            let enabled = web_enabled_effective(Some(web)).unwrap_or(false);
                            let host = web_host_effective(Some(web));
                            let port = web_port_effective(Some(web));
                            let auth = web.get("auth_token").and_then(|v| v.as_str()).unwrap_or("");
                            let ws_path = web.get("path").and_then(|v| v.as_str()).unwrap_or("/ws");
                            let has_auth = !auth.is_empty();
                            println!("  Enabled: {}", enabled);
                            println!("  Host: {}", host);
                            println!("  Port: {}", port);
                            println!(
                                "  Authentication: {}",
                                if has_auth { "enabled" } else { "disabled" }
                            );
                            if has_auth {
                                let last4 = if auth.len() > 4 {
                                    let s = nemesis_types::utils::ceil_char_boundary(
                                        auth,
                                        auth.len() - 4,
                                    );
                                    &auth[s..]
                                } else {
                                    auth
                                };
                                println!("  Auth Token: ****{} (length: {})", last4, auth.len());
                            }
                            println!("  WebSocket Path: {}", ws_path);
                            println!("  Access URL: http://{}:{}", host, port);
                        } else {
                            println!("  (not configured)");
                        }
                    } else {
                        println!("  No configuration found.");
                    }
                }
                WebAction::Clear => {
                    use std::io::{self, Write};
                    println!(
                        "  WARNING: Clearing the auth token means anyone can access the Web UI."
                    );
                    print!("  Continue? (y/N): ");
                    io::stdout().flush().ok();
                    let mut answer = String::new();
                    io::stdin().read_line(&mut answer).ok();
                    if answer.trim().to_lowercase() != "y" {
                        println!("  Cancelled.");
                        return Ok(());
                    }
                    remove_channel_config(&cfg_path, "web", "auth_token")?;
                    println!("  Web auth token cleared.");
                }
                WebAction::Config => {
                    println!("  Web Channel Configuration");
                    println!("  =========================");
                    if cfg_path.exists() {
                        let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
                        let cfg: serde_json::Value = serde_json::from_str(&data)?;
                        if let Some(web) = cfg.get("channels").and_then(|c| c.get("web")) {
                            // BUG-20261206-085：enabled/host/port 经 env 优先取值。
                            let enabled = web_enabled_effective(Some(web));
                            let host = web_host_effective(Some(web));
                            let port = web_port_effective(Some(web));
                            let auth = web.get("auth_token").and_then(|v| v.as_str()).unwrap_or("");
                            let ws_path = web.get("path").and_then(|v| v.as_str()).unwrap_or("/ws");
                            let tls_cert = web.get("tls_cert").and_then(|v| v.as_str());
                            let tls_key = web.get("tls_key").and_then(|v| v.as_str());
                            let cors = web.get("cors").and_then(|v| v.as_bool());
                            let max_connections =
                                web.get("max_connections").and_then(|v| v.as_u64());

                            println!(
                                "  Enabled: {}",
                                enabled
                                    .map(|b| b.to_string())
                                    .unwrap_or("(not set)".to_string())
                            );
                            println!("  Host: {}", host);
                            println!("  Port: {}", port);
                            println!(
                                "  Authentication: {}",
                                if !auth.is_empty() {
                                    "enabled"
                                } else {
                                    "disabled"
                                }
                            );
                            if !auth.is_empty() {
                                let last4 = if auth.len() > 4 {
                                    let s = nemesis_types::utils::ceil_char_boundary(
                                        auth,
                                        auth.len() - 4,
                                    );
                                    &auth[s..]
                                } else {
                                    auth
                                };
                                println!("  Auth Token: ****{} (length: {})", last4, auth.len());
                            }
                            println!("  WebSocket Path: {}", ws_path);
                            println!("  Access URL: http://{}:{}", host, port);
                            if let Some(cert) = tls_cert {
                                println!("  TLS Certificate: {}", cert);
                            }
                            if let Some(key) = tls_key {
                                println!("  TLS Key: {}", key);
                            }
                            if let Some(c) = cors {
                                println!("  CORS: {}", c);
                            }
                            if let Some(mc) = max_connections {
                                println!("  Max Connections: {}", mc);
                            }
                            // Show any other fields not covered above
                            if let Some(obj) = web.as_object() {
                                let covered = [
                                    "enabled",
                                    "host",
                                    "port",
                                    "auth_token",
                                    "path",
                                    "tls_cert",
                                    "tls_key",
                                    "cors",
                                    "max_connections",
                                ];
                                for (k, v) in obj {
                                    if !covered.contains(&k.as_str()) {
                                        println!("  {}: {}", k, v);
                                    }
                                }
                            }
                        } else {
                            println!("  (not configured)");
                        }
                    } else {
                        println!("  No configuration found.");
                    }
                }
            }
        }
        ChannelAction::WebSocket { action } => {
            match action {
                WebSocketAction::Setup => {
                    use std::io::{self, Write};
                    println!("WebSocket Channel Setup");
                    println!("{}", "-".repeat(40));

                    let mut host = get_channel_config(&cfg_path, "websocket", "host")
                        .unwrap_or_else(|| "127.0.0.1".to_string());
                    let mut port = get_channel_config(&cfg_path, "websocket", "port")
                        .unwrap_or_else(|| "49001".to_string());
                    let mut path = get_channel_config(&cfg_path, "websocket", "path")
                        .unwrap_or_else(|| "/ws".to_string());
                    let mut token = get_channel_config(&cfg_path, "websocket", "auth_token")
                        .unwrap_or_default();

                    print!("Host [{}]: ", host);
                    io::stdout().flush().ok();
                    let mut input = String::new();
                    io::stdin().read_line(&mut input).ok();
                    let v = input.trim().to_string();
                    if !v.is_empty() {
                        host = v;
                    }

                    print!("Port [{}]: ", port);
                    io::stdout().flush().ok();
                    input.clear();
                    io::stdin().read_line(&mut input).ok();
                    let v = input.trim().to_string();
                    if !v.is_empty() {
                        port = v;
                    }
                    // 端口统一校验并落 JSON 数字（与 WebSocket Set 同契约）
                    let port_num: u16 = port
                        .trim()
                        .parse()
                        .map_err(|_| anyhow::anyhow!("Invalid port number: {}", port))?;

                    print!("Path [{}]: ", path);
                    io::stdout().flush().ok();
                    input.clear();
                    io::stdin().read_line(&mut input).ok();
                    let v = input.trim().to_string();
                    if !v.is_empty() {
                        path = v;
                    }

                    print!(
                        "Auth token [{}]: ",
                        if token.is_empty() {
                            "none"
                        } else {
                            // token 预览必须走 char boundary 安全切片——
                            // 裸 &token[..4] 在多字节字符中间切会 panic（如中文 token「密码…」第 4 字节落「码」内部）。
                            &token[..nemesis_types::utils::floor_char_boundary(&token, 4)]
                        }
                    );
                    io::stdout().flush().ok();
                    input.clear();
                    io::stdin().read_line(&mut input).ok();
                    let v = input.trim().to_string();
                    if !v.is_empty() {
                        token = v;
                    }

                    // Save all values
                    set_channel_config(&cfg_path, "websocket", "host", &host)?;
                    set_channel_config_value(
                        &cfg_path,
                        "websocket",
                        "port",
                        serde_json::json!(port_num),
                    )?;
                    set_channel_config(&cfg_path, "websocket", "path", &path)?;
                    if token.is_empty() {
                        remove_channel_config(&cfg_path, "websocket", "auth_token")?;
                    } else {
                        set_channel_config(&cfg_path, "websocket", "auth_token", &token)?;
                    }

                    // Enable the websocket channel（同修：统一走
                    // set_channel_config_value，写失败 loud 上抛——此前读/解析
                    // 失败静默跳过、`let _ =` 吞写失败，值已存而 enabled 未开
                    // 仍打印 "configured and enabled"）。
                    set_channel_config_value(
                        &cfg_path,
                        "websocket",
                        "enabled",
                        serde_json::Value::Bool(true),
                    )?;

                    // Sync to Web channel question
                    print!("  Sync to Web channel? (Y/n): ");
                    io::stdout().flush().ok();
                    input.clear();
                    io::stdin().read_line(&mut input).ok();
                    let sync_answer = input.trim().to_lowercase();
                    if sync_answer != "n" {
                        // Read or generate session ID
                        let default_session = uuid_session();
                        print!("  Session ID [{}]: ", default_session);
                        io::stdout().flush().ok();
                        input.clear();
                        io::stdin().read_line(&mut input).ok();
                        let session = if input.trim().is_empty() {
                            default_session
                        } else {
                            input.trim().to_string()
                        };

                        // Sync host, port, path, and token to web channel
                        set_channel_config(&cfg_path, "web", "host", &host)?;
                        set_channel_config_value(
                            &cfg_path,
                            "web",
                            "port",
                            serde_json::json!(port_num),
                        )?;
                        set_channel_config(&cfg_path, "web", "path", &path)?;
                        if token.is_empty() {
                            remove_channel_config(&cfg_path, "web", "auth_token")?;
                        } else {
                            set_channel_config(&cfg_path, "web", "auth_token", &token)?;
                        }
                        set_channel_config(&cfg_path, "web", "session_id", &session)?;
                        println!("  Synced to Web channel (session: {}).", session);
                    }

                    println!("WebSocket channel configured and enabled.");
                    println!("  Host: {}", host);
                    println!("  Port: {}", port);
                    println!("  Path: {}", path);
                }
                WebSocketAction::Config => {
                    println!("WebSocket Channel Configuration");
                    if cfg_path.exists() {
                        let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
                        let cfg: serde_json::Value = serde_json::from_str(&data)?;
                        if let Some(ws) = cfg.get("channels").and_then(|c| c.get("websocket")) {
                            // BUG-20261205-063：auth_token 此前随全文明文打印
                            // （同文件 WebAction::Config 掩码，此处漏）。
                            println!(
                                "{}",
                                serde_json::to_string_pretty(&mask_config_for_display(ws))
                                    .unwrap_or_default()
                            );
                        } else {
                            println!("  (not configured)");
                        }
                    }
                }
                WebSocketAction::Set { key, mut value } => {
                    // Validate port range
                    if key == "port" {
                        let port: u16 = value
                            .parse()
                            .map_err(|_| anyhow::anyhow!("Invalid port number"))?;
                        if port == 0 {
                            anyhow::bail!("Port cannot be 0");
                        }
                    }
                    // Ensure path starts with "/"
                    if key == "path" && !value.starts_with('/') {
                        value = format!("/{}", value);
                    }
                    if key == "port" {
                        // 数字落盘
                        set_channel_config_value(
                            &cfg_path,
                            "websocket",
                            &key,
                            serde_json::json!(value.parse::<u16>().unwrap_or_default()),
                        )?;
                    } else {
                        set_channel_config(&cfg_path, "websocket", &key, &value)?;
                    }
                    println!("  Set websocket.{} = {}", key, value);
                }
                WebSocketAction::Get { key } => {
                    let val = get_channel_config(&cfg_path, "websocket", &key)
                        .unwrap_or_else(|| "(not set)".to_string());
                    println!("websocket.{} = {}", key, val);
                }
            }
        }
        ChannelAction::External { action } => {
            match action {
                ExternalAction::Setup => {
                    use std::io::{self, Write};
                    println!("External Channel Setup");
                    println!("{}", "-".repeat(40));

                    let mut input_exe =
                        get_channel_config(&cfg_path, "external", "input_exe").unwrap_or_default();
                    let mut output_exe =
                        get_channel_config(&cfg_path, "external", "output_exe").unwrap_or_default();
                    let mut chat_id = get_channel_config(&cfg_path, "external", "chat_id")
                        .unwrap_or_else(|| "external:main".to_string());

                    print!(
                        "Input executable [{}]: ",
                        if input_exe.is_empty() {
                            "none"
                        } else {
                            &input_exe
                        }
                    );
                    io::stdout().flush().ok();
                    let mut input = String::new();
                    io::stdin().read_line(&mut input).ok();
                    let v = input.trim().to_string();
                    if !v.is_empty() {
                        input_exe = v;
                    }

                    print!(
                        "Output executable [{}]: ",
                        if output_exe.is_empty() {
                            "none"
                        } else {
                            &output_exe
                        }
                    );
                    io::stdout().flush().ok();
                    input.clear();
                    io::stdin().read_line(&mut input).ok();
                    let v = input.trim().to_string();
                    if !v.is_empty() {
                        output_exe = v;
                    }

                    print!("Chat ID [{}]: ", chat_id);
                    io::stdout().flush().ok();
                    input.clear();
                    io::stdin().read_line(&mut input).ok();
                    let v = input.trim().to_string();
                    if !v.is_empty() {
                        chat_id = v;
                    }

                    // Save all values
                    if input_exe.is_empty() {
                        remove_channel_config(&cfg_path, "external", "input_exe")?;
                    } else {
                        set_channel_config(&cfg_path, "external", "input_exe", &input_exe)?;
                    }
                    if output_exe.is_empty() {
                        remove_channel_config(&cfg_path, "external", "output_exe")?;
                    } else {
                        set_channel_config(&cfg_path, "external", "output_exe", &output_exe)?;
                    }
                    set_channel_config(&cfg_path, "external", "chat_id", &chat_id)?;

                    // Enable the external channel（同修：同
                    // websocket setup，吞错写盘改为 loud 上抛）。
                    set_channel_config_value(
                        &cfg_path,
                        "external",
                        "enabled",
                        serde_json::Value::Bool(true),
                    )?;

                    println!("External channel configured and enabled.");
                    println!(
                        "  Input exe:  {}",
                        if input_exe.is_empty() {
                            "(none)"
                        } else {
                            &input_exe
                        }
                    );
                    println!(
                        "  Output exe: {}",
                        if output_exe.is_empty() {
                            "(none)"
                        } else {
                            &output_exe
                        }
                    );
                    println!("  Chat ID:    {}", chat_id);
                }
                ExternalAction::Config => {
                    println!("External Channel Configuration");
                    if cfg_path.exists() {
                        let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
                        let cfg: serde_json::Value = serde_json::from_str(&data)?;
                        if let Some(ext) = cfg.get("channels").and_then(|c| c.get("external")) {
                            // BUG-20261205-063：Set 接受任意键（用户可自设
                            // api_key 类凭据），全文打印同走掩码。
                            println!(
                                "{}",
                                serde_json::to_string_pretty(&mask_config_for_display(ext))
                                    .unwrap_or_default()
                            );
                        } else {
                            println!("  (not configured)");
                        }
                    }
                }
                ExternalAction::Test => {
                    println!("Testing External Channel Programs");
                    println!("{}", "-".repeat(40));

                    let input_exe =
                        get_channel_config(&cfg_path, "external", "input_exe").unwrap_or_default();
                    let output_exe =
                        get_channel_config(&cfg_path, "external", "output_exe").unwrap_or_default();

                    if input_exe.is_empty() && output_exe.is_empty() {
                        println!("  No external programs configured.");
                        println!("  Run 'nemesisbot channel external setup' first.");
                        return Ok(());
                    }

                    // BUG-20261128-034 横向排查：probe 收尸必须整树——裸
                    // child.kill() 只杀 cmd 包装层，脚本派生的孙进程（如
                    // input.cmd→python 链）残留成孤儿，每次 test 泄漏一条链。
                    // 同根修复见 crates/nemesis-channels/src/external.rs
                    // tree_kill；副本约定对齐 background_registry 等四处。
                    fn kill_probe_tree(child: &mut std::process::Child) {
                        #[cfg(target_os = "windows")]
                        {
                            use std::os::windows::process::CommandExt;
                            let _ = std::process::Command::new("taskkill")
                                .args(["/T", "/F", "/PID", &child.id().to_string()])
                                .creation_flags(0x0800_0000)
                                .output();
                        }
                        // BUG-20261128-035：std Child::id() 恒返 u32（tokio 的
                        // 才是 Option<u32>）——if let Some 形态在 cfg(not(windows))
                        // 下 E0308，作者 Windows 本地编译不到此臂故漏。
                        #[cfg(not(target_os = "windows"))]
                        {
                            let pid = child.id();
                            let _ = std::process::Command::new("kill")
                                .args(["-TERM", "--", &format!("-{pid}")])
                                .output();
                        }
                    }

                    // Test input program
                    if !input_exe.is_empty() {
                        print!("  Input program ({}): ", input_exe);
                        let path = std::path::Path::new(&input_exe);
                        if path.exists() {
                            // Try to run it briefly
                            let mut probe = std::process::Command::new(&input_exe);
                            probe
                                .stdin(std::process::Stdio::piped())
                                .stdout(std::process::Stdio::piped())
                                .stderr(std::process::Stdio::piped());
                            // BUG-20261223-025：release 镜像无 console，抑制探测子进程新窗口
                            #[cfg(target_os = "windows")]
                            {
                                use std::os::windows::process::CommandExt as _;
                                probe.creation_flags(0x0800_0000);
                            }
                            // Unix 组杀前提：子进程自成一进程组（pgid == pid）
                            #[cfg(not(target_os = "windows"))]
                            {
                                use std::os::unix::process::CommandExt;
                                probe.process_group(0);
                            }
                            match probe.spawn() {
                                Ok(mut child) => {
                                    // Kill immediately, we just wanted to verify it starts
                                    kill_probe_tree(&mut child);
                                    let _ = child.wait();
                                    println!("OK (starts successfully)");
                                }
                                Err(e) => println!("FAILED ({})", e),
                            }
                        } else {
                            println!("NOT FOUND");
                        }
                    } else {
                        println!("  Input program: not configured");
                    }

                    // Test output program
                    if !output_exe.is_empty() {
                        print!("  Output program ({}): ", output_exe);
                        let path = std::path::Path::new(&output_exe);
                        if path.exists() {
                            let mut probe = std::process::Command::new(&output_exe);
                            probe
                                .stdout(std::process::Stdio::piped())
                                .stderr(std::process::Stdio::piped());
                            // BUG-20261223-025：release 镜像无 console，抑制探测子进程新窗口
                            #[cfg(target_os = "windows")]
                            {
                                use std::os::windows::process::CommandExt as _;
                                probe.creation_flags(0x0800_0000);
                            }
                            // Unix 组杀前提：子进程自成一进程组（pgid == pid）
                            #[cfg(not(target_os = "windows"))]
                            {
                                use std::os::unix::process::CommandExt;
                                probe.process_group(0);
                            }
                            match probe.spawn() {
                                Ok(mut child) => {
                                    kill_probe_tree(&mut child);
                                    let _ = child.wait();
                                    println!("OK (starts successfully)");
                                }
                                Err(e) => println!("FAILED ({})", e),
                            }
                        } else {
                            println!("NOT FOUND");
                        }
                    } else {
                        println!("  Output program: not configured");
                    }

                    println!();
                    println!("External channel test complete.");
                }
                ExternalAction::Set { key, value } => {
                    set_channel_config(&cfg_path, "external", &key, &value)?;
                    println!("Set external.{} = {}", key, value);
                }
                ExternalAction::Get { key } => {
                    let val = get_channel_config(&cfg_path, "external", &key)
                        .unwrap_or_else(|| "(not set)".to_string());
                    println!("external.{} = {}", key, val);
                }
            }
        }
    }
    Ok(())
}

/// Generate a simple session ID using timestamp and random suffix.
fn uuid_session() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    // Use low bits as a simple random-ish suffix
    let suffix = ts % 100000;
    format!("ws-{:05}", suffix)
}

/// Set a value at `channels.<channel>.<key>` in the JSON config file.
fn set_channel_config(
    cfg_path: &std::path::Path,
    channel: &str,
    key: &str,
    value: &str,
) -> Result<()> {
    // 布尔键强制转 JSON bool（数字同族第二例，IT profile/cli 实证）：
    // CLI set 的一切入参都是字符串，`enabled` 写成 "true"（字符串）会让
    // typed Config 的 `enabled: bool` 字段解析整份 config 直接炸
    // （invalid type: string "true", expected a boolean）。
    // 仅对**已知布尔键**做强制（四路评审 E- 根修：此前对一切键无差别
    // 强制，token/auth_token 等字符串键的合法值恰好是 "true"/"1" 时会被
    // 毒化成 JSON bool）。布尔键值集限定 true/false/yes/no/on/off/1/0
    // （大小写不敏感）；布尔键命中但值不在值集 → 原样落串，typed 读侧
    // loud 报错，不做静默猜值纠偏。
    // （BUG-20261117-066）sync_to_web 死旋钮已删：bool 全仓零读者（sync
    // 路由单一真相源是 sync_to），CLI 设它本就无效，不再列布尔键面。
    const BOOL_KEYS: &[&str] = &["enabled", "cors"];
    let coerced = if BOOL_KEYS.contains(&key) {
        match value.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" | "1" => serde_json::Value::Bool(true),
            "false" | "no" | "off" | "0" => serde_json::Value::Bool(false),
            _ => serde_json::Value::String(value.into()),
        }
    } else {
        serde_json::Value::String(value.into())
    };
    set_channel_config_value(cfg_path, channel, key, coerced)
}

/// Value-typed variant of [`set_channel_config`]: numeric keys (ports) must be
/// stored as JSON numbers so typed readers (`WebChannelConfig.port: i64`,
/// ) and `as_u64()` display arms see the real value.
///
/// If `channels.<channel>` exists as a NON-object entry (corrupt/hand-edited
/// config), refuse loudly instead of silently dropping the write while
/// reporting success (, same family as cron/mcp store corruption).
fn set_channel_config_value(
    cfg_path: &std::path::Path,
    channel: &str,
    key: &str,
    value: serde_json::Value,
) -> Result<()> {
    if !cfg_path.exists() {
        anyhow::bail!("Config file not found: {}", cfg_path.display());
    }
    let data = nemesis_utils::fsutil::read_config_string(cfg_path)?;
    let mut cfg: serde_json::Value = serde_json::from_str(&data)?;

    // Ensure the path channels.<channel> exists as an object
    if let Some(channels) = cfg
        .as_object_mut()
        .and_then(|o| o.get_mut("channels"))
        .and_then(|v| v.as_object_mut())
    {
        match channels.entry(channel.to_string()) {
            serde_json::map::Entry::Vacant(vac) => {
                vac.insert(serde_json::json!({ key: value }));
            }
            serde_json::map::Entry::Occupied(mut occ) => {
                let entry = occ.get_mut();
                let obj = entry.as_object_mut().ok_or_else(|| {
                    anyhow::anyhow!(
                        "config.json 中 channels.{} 不是 JSON 对象（配置已损坏），\
                         拒绝覆盖以免丢失数据；请手工修正该条目后重试",
                        channel
                    )
                })?;
                obj.insert(key.to_string(), value);
            }
        }
    } else {
        // No "channels" key at all; create the full path
        let mut ch_map = serde_json::Map::new();
        ch_map.insert(key.to_string(), value);
        let mut channels_map = serde_json::Map::new();
        channels_map.insert(channel.to_string(), serde_json::Value::Object(ch_map));
        if let Some(obj) = cfg.as_object_mut() {
            obj.insert(
                "channels".to_string(),
                serde_json::Value::Object(channels_map),
            );
        }
    }

    // 统一原子写入（主 config 含 API key，0600）。序列化失败 loud
    // 报错而非 unwrap_or_default 静默写空文件（model-4 同款纪律）。
    let body = serde_json::to_string_pretty(&cfg)
        .map_err(|e| anyhow::anyhow!("序列化 config 失败: {e}"))?;
    nemesis_utils::write_file_atomic(&cfg_path.to_string_lossy(), body.as_bytes(), 0o600)
        .map_err(anyhow::Error::msg)?;
    Ok(())
}

/// Tolerant port reader for status/display arms: accepts JSON numbers or
/// decimal strings. Legacy CLI builds wrote ports as strings, so
/// reading with plain `as_u64()` silently displayed defaults instead of the
/// configured value; this heals that for pre-fix disks.
fn read_port_flex(v: Option<&serde_json::Value>, default: u16) -> u64 {
    match v {
        Some(serde_json::Value::Number(n)) => n.as_u64().unwrap_or(default as u64),
        Some(serde_json::Value::String(s)) => s.trim().parse().unwrap_or(default as u64),
        _ => default as u64,
    }
}

/// `channels.web.enabled` 的显示生效值（BUG-20261206-085）：env overlay
/// （`NEMESISBOT_CHANNELS_WEB_ENABLED`，io.rs 只覆盖 typed Config）优先，其次
/// 文件值；两者皆无 = None（调用方沿用各自显示兜底）。裸读 raw 会让显示与
/// gateway 实际监听态矛盾。
fn web_enabled_effective(web: Option<&serde_json::Value>) -> Option<bool> {
    nemesis_config::env_web_enabled()
        .or_else(|| web.and_then(|w| w.get("enabled")).and_then(|v| v.as_bool()))
}

/// `channels.web.host` 的显示生效值（env `NEMESISBOT_CHANNELS_WEB_HOST` 非空
/// 优先 > 文件值 > "0.0.0.0"）。
fn web_host_effective(web: Option<&serde_json::Value>) -> String {
    nemesis_config::env_web_host()
        .or_else(|| {
            web.and_then(|w| w.get("host"))
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "0.0.0.0".to_string())
}

/// `channels.web.port` 的显示值（字符串形态）：env
/// `NEMESISBOT_CHANNELS_WEB_PORT` 可解析即按字面显示（越域值 gateway 起不
/// 来，照实显示不回绕）；否则沿用 `read_port_flex`（数字/数字字符串容错，
/// 其余缺省 8080）。
fn web_port_effective(web: Option<&serde_json::Value>) -> String {
    nemesis_config::env_web_port()
        .map(|n| n.to_string())
        .unwrap_or_else(|| read_port_flex(web.and_then(|w| w.get("port")), 8080).to_string())
}

/// BUG-20261205-063：凭据键判定词表（子串匹配，大小写不敏感）。
/// 刻意保守偏宽：显示面误掩码无害（最坏少看一个非敏感值），漏掩即泄漏
/// ——覆盖 token/access_token/bot_token/app_token/verification_token/
/// app_secret/client_secret/channel_secret/password/encrypt_key/
/// encoding_aes_key 等模板全量凭据键。
const CREDENTIAL_KEY_PARTS: &[&str] = &["token", "secret", "password", "_key", "aes"];

fn is_credential_key(key: &str) -> bool {
    let kl = key.to_ascii_lowercase();
    CREDENTIAL_KEY_PARTS.iter().any(|p| kl.contains(p))
}

/// 非空字符串凭据值 → `****last4 (length: N)` 掩码形态（对齐同文件
/// web/websocket 臂既有掩码纪律）；空串/非字符串/非凭据键 → None 原样。
fn mask_credential_value(key: &str, v: &serde_json::Value) -> Option<String> {
    if !is_credential_key(key) {
        return None;
    }
    let s = v.as_str()?;
    if s.is_empty() {
        return None;
    }
    let last4 = if s.len() > 4 {
        let i = nemesis_types::utils::ceil_char_boundary(s, s.len() - 4);
        &s[i..]
    } else {
        s
    };
    Some(format!("****{} (length: {})", last4, s.len()))
}

/// 全文 Config 打印（websocket/external `channel X config`）用：clone 后
/// 凭据键的非空字符串值替换为掩码串，其余键原样。
fn mask_config_for_display(v: &serde_json::Value) -> serde_json::Value {
    match v.as_object() {
        Some(obj) => {
            let mut out = serde_json::Map::new();
            for (k, val) in obj {
                match mask_credential_value(k, val) {
                    Some(masked) => {
                        out.insert(k.clone(), serde_json::Value::String(masked));
                    }
                    None => {
                        out.insert(k.clone(), val.clone());
                    }
                }
            }
            serde_json::Value::Object(out)
        }
        None => v.clone(),
    }
}

/// Get a value from `channels.<channel>.<key>` in the JSON config file.
fn get_channel_config(cfg_path: &std::path::Path, channel: &str, key: &str) -> Option<String> {
    if !cfg_path.exists() {
        return None;
    }
    let data = nemesis_utils::fsutil::read_config_string(cfg_path).ok()?;
    let cfg: serde_json::Value = serde_json::from_str(&data).ok()?;
    let v = cfg.get("channels")?.get(channel)?.get(key)?;
    Some(match v {
        serde_json::Value::String(s) => s.clone(),
        // 端口等键修复后落 JSON 数字，读取按原文回显而非误报 (not set)
        other => other.to_string(),
    })
}

/// Remove a key from `channels.<channel>` in the JSON config file.
fn remove_channel_config(cfg_path: &std::path::Path, channel: &str, key: &str) -> Result<()> {
    if !cfg_path.exists() {
        return Ok(());
    }
    let data = nemesis_utils::fsutil::read_config_string(cfg_path)?;
    let mut cfg: serde_json::Value = serde_json::from_str(&data)?;

    if let Some(ch) = cfg.pointer_mut(&format!("/channels/{}", channel))
        && let Some(obj) = ch.as_object_mut()
    {
        obj.remove(key);
    }

    // 统一原子写入（主 config 含 API key，0600）。序列化失败 loud
    // 报错而非 unwrap_or_default 静默写空文件（model-4 同款纪律）。
    let body = serde_json::to_string_pretty(&cfg)
        .map_err(|e| anyhow::anyhow!("序列化 config 失败: {e}"))?;
    nemesis_utils::write_file_atomic(&cfg_path.to_string_lossy(), body.as_bytes(), 0o600)
        .map_err(anyhow::Error::msg)?;
    Ok(())
}

#[cfg(test)]
mod tests;

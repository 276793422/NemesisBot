//! Cluster command - manage bot cluster configuration and status.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use chrono::Local;
use tracing::{info, warn};

use crate::common;

/// Cluster subcommands.
#[derive(clap::Subcommand)]
pub enum ClusterAction {
    /// Show cluster status and configuration
    Status,
    /// Show or modify cluster configuration
    Config {
        /// UDP discovery port
        #[arg(short, long, default_value = "11949")]
        udp_port: u16,
        /// RPC communication port
        #[arg(short, long, default_value = "21949")]
        rpc_port: u16,
        /// Broadcast interval in seconds
        #[arg(short, long, default_value = "30")]
        broadcast_interval: u64,
    },
    /// Show or modify current node information
    Info {
        /// Node name
        #[arg(short, long)]
        name: Option<String>,
        /// Node role (manager/coordinator/worker/observer/standby)
        #[arg(short, long)]
        role: Option<String>,
        /// Node category (design/development/testing/ops/deployment/analysis/general)
        #[arg(short, long)]
        category: Option<String>,
        /// Tags (comma-separated)
        #[arg(short, long)]
        tags: Option<String>,
        /// Node address
        #[arg(short, long)]
        address: Option<String>,
    },
    /// Manage configured peer nodes
    Peers {
        #[command(subcommand)]
        action: Option<PeerAction>,
    },
    /// Pair with a peer by reachable address (auto-detects UDP/RPC port,
    /// fetches the peer's real ID via RPC get_info, writes peers.toml)
    Pair {
        /// Peer address in host:port form (UDP or RPC port — auto-probed)
        address: String,
    },
    /// Manage RPC authentication token
    Token {
        #[command(subcommand)]
        action: TokenAction,
    },
    /// Initialize cluster configuration
    Init {
        /// Node name
        #[arg(short, long)]
        name: Option<String>,
        /// Node role (manager/coordinator/worker/observer/standby)
        #[arg(short, long)]
        role: Option<String>,
        /// Node category (design/development/testing/ops/deployment/analysis/general)
        #[arg(short, long)]
        category: Option<String>,
        /// Tags (comma-separated)
        #[arg(short, long)]
        tags: Option<String>,
        /// Node address
        #[arg(short, long)]
        address: Option<String>,
        /// 职能清单（逗号分隔 slug，如 `dev,dev:cpp,test-blackbox`；写入 peers.toml [node] 段供看板派发匹配）
        #[arg(long)]
        professions: Option<String>,
        /// 节点档位（mini/normal/big；写 peers.toml [node] 段，看板派发 tier 闸数据源）
        #[arg(long)]
        tier: Option<String>,
        /// 环境能力声明（逗号分隔，如 `browser,chrome,firefox`；写 peers.toml [node] 段，
        /// 与工具名并集进宣告面，看板派发 required_capabilities 硬条件数据源）
        #[arg(long)]
        capabilities: Option<String>,
        /// 运行时后端形态宣告（process|vm；写 peers.toml [node] 段进宣告面，
        /// 看板派发数据源——本批只宣告不做 matcher 闸）
        #[arg(long)]
        runtime_backend: Option<String>,
    },
    /// Enable cluster
    Enable,
    /// Disable cluster
    Disable,
    /// Start cluster services (alias for enable)
    Start,
    /// Stop cluster services (alias for disable)
    Stop,
    /// Reset cluster configuration
    Reset {
        /// Hard reset: also clear peers.toml
        #[arg(long)]
        hard: bool,
    },
    /// Manage cluster node identity (name, role, capabilities, personality)
    Identity {
        #[command(subcommand)]
        action: IdentityAction,
    },
    /// Manage firewall rules for cluster ports
    Firewall {
        #[command(subcommand)]
        action: FirewallAction,
    },
    /// Start a lightweight cluster node (discovery + RPC, no LLM)
    Node {
        /// UDP discovery port (overrides config)
        #[arg(short, long)]
        udp_port: Option<u16>,
        /// RPC port (overrides config)
        #[arg(short, long)]
        rpc_port: Option<u16>,
        /// Node name (overrides config)
        #[arg(short = 'n', long)]
        name: Option<String>,
        /// Broadcast interval in seconds (overrides config; 0 clamps to 1)
        #[arg(short, long)]
        broadcast_interval: Option<u64>,
    },
    /// Manage iroh cross-network roaming (A1 overlay layer; identity keygen
    /// 2026-10-23 起归 `quic keygen`——身份是 QUIC 层资产)
    Roaming {
        #[command(subcommand)]
        action: RoamingAction,
    },
}

/// iroh 漫游子命令（A1 叠加层；keygen 已挪
/// `quic keygen`——2026-10-23 与集群解耦，身份文件物理路径不变）。
#[derive(clap::Subcommand)]
pub enum RoamingAction {
    /// Show roaming identity status (key file / node ID / trust book)
    Status,
    /// Enable cross-network roaming (writes config.cluster.json roaming.enabled;
    /// takes effect on gateway restart)
    Enable,
    /// Disable cross-network roaming (writes config.cluster.json roaming.enabled;
    /// takes effect on gateway restart)
    Disable,
    /// Add node to trust book（L16：写盘即激活互信 allowlist regime——
    /// 首次写入 trust.toml 起发现链 TOFU 钉存 + 插件 accept 闸 allowlist 语义）
    TrustAdd {
        /// iroh node_id hex（64 hex；接受 `iroh:` 前缀 / 大写，归一入簿）
        node_id: String,
    },
    /// List trust book contents（trusted / revoked 全量 + regime 状态）
    TrustList,
    /// Revoke node（从 trusted 移除 + 入 revoked 留痕；三臂生效：其 announce
    /// 不采信 / 新 iroh 连接被拒 / 本节点出站拨号 veto）
    Revoke {
        /// iroh node_id hex（64 hex；接受 `iroh:` 前缀 / 大写，归一入簿）
        node_id: String,
    },
    /// Un-revoke（从 revoked 移除；不自动恢复信任——重信需显式 trust-add）
    Unrevoke {
        /// iroh node_id hex（64 hex；接受 `iroh:` 前缀 / 大写，归一入簿）
        node_id: String,
    },
    /// List mandate 公钥钉存（L13-a：`[mandate_keys]` / `[mandate_revoked]`
    /// 全量 + 各节点验签态）
    MandateList,
    /// Force-pin mandate 公钥（管理面显式写簿：覆盖既有 pin / 轮换唯一
    /// 通道；簿缺席时创建——trust-add 同款 regime 激活语义）
    MandatePin {
        /// cluster node_id（大小写归一入簿）
        node_id: String,
        /// P-256 SEC1 公钥 hex（66 compressed / 130 uncompressed）
        pubkey: String,
    },
    /// Revoke mandate 公钥（吊销态一票否决验签；keys 保留留痕）
    MandateRevoke {
        /// cluster node_id
        node_id: String,
    },
    /// Un-revoke mandate 公钥（pin 保留，验签态恢复）
    MandateUnrevoke {
        /// cluster node_id
        node_id: String,
    },
}

#[derive(clap::Subcommand)]
pub enum PeerAction {
    List,
    Add {
        /// Peer ID (required)
        #[arg(long)]
        id: String,
        /// Peer name
        #[arg(short, long)]
        name: Option<String>,
        /// Peer address
        #[arg(short, long)]
        address: Option<String>,
        /// Peer role (default: worker)
        #[arg(short, long)]
        role: Option<String>,
        /// Peer category (default: general)
        #[arg(short, long)]
        category: Option<String>,
        /// Priority (default: 0)
        #[arg(short, long)]
        priority: Option<i32>,
    },
    Remove {
        /// Peer ID to remove
        #[arg(long)]
        id: String,
    },
    /// Enable a peer
    Enable {
        /// Peer ID to enable
        #[arg(long)]
        id: String,
    },
    /// Disable a peer
    Disable {
        /// Peer ID to disable
        #[arg(long)]
        id: String,
    },
}

#[derive(clap::Subcommand)]
pub enum TokenAction {
    /// Generate a new authentication token
    Generate {
        /// Token length in bytes (default 32)
        #[arg(long, default_value = "32")]
        length: usize,
        /// Save to cluster config
        #[arg(long)]
        save: bool,
    },
    /// Show current token (masked by default)
    Show {
        /// Show full token
        #[arg(long)]
        full: bool,
    },
    /// Set a token value
    Set {
        /// Token value (omit with --generate to auto-generate)
        token: Option<String>,
        /// Auto-generate a token
        #[arg(long)]
        generate: bool,
        /// Token length for auto-generated token
        #[arg(long, default_value = "32")]
        length: usize,
    },
    /// Verify a token against the saved one
    Verify {
        /// Token to verify
        token: String,
    },
    /// Revoke/remove the token
    Revoke,
}

#[derive(clap::Subcommand)]
pub enum IdentityAction {
    /// Show current cluster identity content
    Show,
    /// Create identity from template for editing (prints file path)
    Edit,
    /// Reset identity to default (贾维斯 / 专家开发工程师)
    Reset,
}

#[derive(clap::Subcommand)]
pub enum FirewallAction {
    /// Add firewall rules for cluster discovery and RPC ports
    Add {
        /// UDP discovery port
        #[arg(long, default_value = "11949")]
        udp_port: u16,
        /// TCP RPC port
        #[arg(long, default_value = "21949")]
        tcp_port: u16,
    },
    /// Remove firewall rules for cluster ports
    Remove {
        /// UDP discovery port
        #[arg(long, default_value = "11949")]
        udp_port: u16,
        /// TCP RPC port
        #[arg(long, default_value = "21949")]
        tcp_port: u16,
    },
}

/// 默认节点显示名（`Bot <node_id 前 16 字节>`）：node_id 由 hostname 拼
/// UUID 构成，而 hostname 来自 COMPUTERNAME/HOSTNAME 环境变量——Linux
/// HOSTNAME 支持 UTF-8 中文（每汉字 3 字节），裸 `&s[..16]` 会在多字节
/// 字符内部切片 panic（byte index is not a char boundary）。先落到边界
/// 再切（与 commands/channel.rs token 显示同纪律）。
fn default_node_display_name(node_id: &str) -> String {
    format!(
        "Bot {}",
        &node_id[..nemesis_types::utils::floor_char_boundary(node_id, 16)]
    )
}

/// 存量配置值（u64 读回，不截断）与 CLI 新值是否有差异（`cluster config`
/// 写闸）。比较必须升域到 u64：裸 `as u16` 读回越域配置会回绕
/// （66000→464），与合法请求 464 撞相等 → 用户写请求被静默跳过
/// （BUG-20261116-043）。u16→u64 升域无损，越域存量照常判差异。
fn cluster_config_differs(stored: (u64, u64, u64), new: (u16, u16, u64)) -> bool {
    stored.0 != new.0 as u64 || stored.1 != new.1 as u64 || stored.2 != new.2
}

pub async fn run(action: ClusterAction, local: bool) -> Result<()> {
    let home = common::resolve_home(local);

    match action {
        ClusterAction::Status => {
            println!("Cluster Status");
            println!("===============");
            let cfg_path = common::cluster_config_path(&home);
            if cfg_path.exists() {
                println!("  Config: {} [found]", cfg_path.display());
                if let Ok(data) = nemesis_utils::fsutil::read_config_string(&cfg_path)
                    && let Ok(cfg) = serde_json::from_str::<serde_json::Value>(&data)
                {
                    // 系统参数从 config.cluster.json 读
                    if let Some(enabled) = cfg.get("enabled").and_then(|v| v.as_bool()) {
                        println!("  Enabled: {}", enabled);
                    }
                    if let Some(port) = cfg.get("port").and_then(|v| v.as_u64()) {
                        println!("  UDP Port: {}", port);
                    }
                    if let Some(rpc_port) = cfg.get("rpc_port").and_then(|v| v.as_u64()) {
                        println!("  RPC Port: {}", rpc_port);
                    }
                    if let Some(interval) = cfg.get("broadcast_interval").and_then(|v| v.as_u64()) {
                        println!("  Broadcast Interval: {}s", interval);
                    }
                    // L13-b：mandate 授权配置（CLI 是离线静态视图——运行时
                    // 签名器状态看 Dashboard runtime.status 的 mandate 段）。
                    if let Some(m) = cfg.get("mandate").and_then(|v| v.as_object()) {
                        let mode = m.get("mode").and_then(|v| v.as_str()).unwrap_or("verify");
                        let sign = m
                            .get("sign_enabled")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(true);
                        println!("  Mandate: mode={} sign={}", mode, sign);
                    }
                    let key_path = common::cluster_dir(&home).join("mandate_key.json");
                    println!(
                        "  Mandate key: {} [{}]",
                        key_path.display(),
                        if key_path.exists() {
                            "found"
                        } else {
                            "not found (generated at gateway start)"
                        }
                    );
                }

                // 身份字段从 peers.toml [node] 段读
                let peers_path = common::cluster_dir(&home).join("peers.toml");
                if peers_path.exists() {
                    println!("  Peers config: {} [found]", peers_path.display());
                    if let Ok(sc) = nemesis_cluster::cluster_config::load_static_config(&peers_path)
                    {
                        if !sc.node.id.is_empty() {
                            println!("  Node ID: {}", sc.node.id);
                        }
                        if !sc.node.name.is_empty() {
                            println!("  Node name: {}", sc.node.name);
                        }
                        if !sc.node.role.is_empty() {
                            println!("  Role: {}", sc.node.role);
                        }
                        if !sc.node.category.is_empty() {
                            println!("  Category: {}", sc.node.category);
                        }
                    }
                } else {
                    println!("  Peers config: {} [not found]", peers_path.display());
                }
            } else {
                println!("  Config: {} [not found]", cfg_path.display());
                println!("  Cluster is not initialized. Run: nemesisbot cluster init");
            }
        }
        ClusterAction::Config {
            udp_port,
            rpc_port,
            broadcast_interval,
        } => {
            let cfg_path = common::cluster_config_path(&home);
            println!("Cluster Configuration");
            println!("======================");
            if cfg_path.exists() {
                if let Ok(data) = nemesis_utils::fsutil::read_config_string(&cfg_path)
                    && let Ok(mut cfg) = serde_json::from_str::<serde_json::Value>(&data)
                {
                    // 读回值保持 u64 域（不截断）：裸 `as u16` 会把越域配置
                    // 回绕（66000→464）——显示谎报 + 写闸比较与合法新值撞
                    // 相等致用户写请求静默跳过（BUG-20261116-043）。
                    let cur_udp = cfg.get("port").and_then(|v| v.as_u64()).unwrap_or(11949);
                    let cur_rpc = cfg
                        .get("rpc_port")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(21949);
                    let cur_interval = cfg
                        .get("broadcast_interval")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(30);

                    // Display current values
                    println!("  UDP Port: {}", cur_udp);
                    println!("  RPC Port: {}", cur_rpc);
                    println!("  Broadcast Interval: {}s", cur_interval);

                    // Only update and save if values differ from what's currently stored
                    if cluster_config_differs(
                        (cur_udp, cur_rpc, cur_interval),
                        (udp_port, rpc_port, broadcast_interval),
                    ) && let Some(obj) = cfg.as_object_mut()
                    {
                        obj.insert(
                            "port".to_string(),
                            serde_json::Value::Number(udp_port.into()),
                        );
                        obj.insert(
                            "rpc_port".to_string(),
                            serde_json::Value::Number(rpc_port.into()),
                        );
                        obj.insert(
                            "broadcast_interval".to_string(),
                            serde_json::Value::Number(broadcast_interval.into()),
                        );
                        // REL-002：统一原子写入。写失败不再静默宣称成功（横扫
                        // 族 C 四轮，2026-11-06）——CLI 面用户意志写必须诚实。
                        // BUG-20261221-030：写失败退码非 0（此前只诚实输出仍退 0）。
                        match nemesis_utils::write_file_atomic(
                            &cfg_path.to_string_lossy(),
                            serde_json::to_string_pretty(&cfg)
                                .unwrap_or_default()
                                .as_bytes(),
                            0o600,
                        ) {
                            Ok(()) => println!("Configuration updated."),
                            Err(e) => {
                                return Err(anyhow::anyhow!(
                                    "配置写盘失败：{e}（变更未落盘，请重试）"
                                ));
                            }
                        }
                    }
                } else {
                    // BUG-20261221-030：文件存在但读/解析失败此前静默跳过（退码 0）。
                    return Err(anyhow::anyhow!(
                        "config.cluster.json 读取或解析失败（文件损坏或不可读），未做任何修改"
                    ));
                }
            } else {
                println!("Config file not found. Run 'nemesisbot cluster init' first.");
            }
        }
        ClusterAction::Info {
            name,
            role,
            category,
            tags,
            address,
        } => {
            let peers_path = common::cluster_dir(&home).join("peers.toml");
            if peers_path.exists() {
                if let Ok(mut sc) = nemesis_cluster::cluster_config::load_static_config(&peers_path)
                {
                    let mut changed = false;
                    if let Some(n) = name {
                        sc.node.name = n;
                        changed = true;
                    }
                    if let Some(r) = role {
                        sc.node.role = r;
                        changed = true;
                    }
                    if let Some(c) = category {
                        sc.node.category = c;
                        changed = true;
                    }
                    if let Some(t) = tags {
                        sc.node.tags = t
                            .split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                        changed = true;
                    }
                    if let Some(a) = address {
                        sc.node.address = a;
                        changed = true;
                    }
                    if changed
                        && let Err(e) =
                            nemesis_cluster::cluster_config::save_static_config(&peers_path, &sc)
                    {
                        println!("  Failed to save peers.toml: {}", e);
                    }
                    println!("Node Information");
                    println!("================");
                    println!(
                        "  Name: {}",
                        if sc.node.name.is_empty() {
                            "(not set)"
                        } else {
                            &sc.node.name
                        }
                    );
                    println!(
                        "  Role: {}",
                        if sc.node.role.is_empty() {
                            "(not set)"
                        } else {
                            &sc.node.role
                        }
                    );
                    println!(
                        "  Category: {}",
                        if sc.node.category.is_empty() {
                            "(not set)"
                        } else {
                            &sc.node.category
                        }
                    );
                    let tags_str = if sc.node.tags.is_empty() {
                        "(not set)".to_string()
                    } else {
                        sc.node.tags.join(",")
                    };
                    println!("  Tags: {}", tags_str);
                    println!(
                        "  Address: {}",
                        if sc.node.address.is_empty() {
                            "(not set)"
                        } else {
                            &sc.node.address
                        }
                    );
                    if changed {
                        println!("Configuration updated (peers.toml).");
                    }
                } else {
                    println!("  Failed to parse peers.toml.");
                }
            } else {
                println!("  Not configured. Run 'nemesisbot cluster init' first.");
            }
        }
        ClusterAction::Peers { action } => match action {
            Some(PeerAction::List) => {
                println!("Configured Peers");
                println!("=================");
                let peers_path = common::cluster_dir(&home).join("peers.toml");
                if peers_path.exists() {
                    if let Ok(data) = std::fs::read_to_string(&peers_path) {
                        println!("{}", data);
                    }
                } else {
                    println!("  No peers configured.");
                }
            }
            Some(PeerAction::Add {
                id,
                name,
                address,
                role,
                category,
                priority: _,
            }) => {
                let display_name = name.as_deref().unwrap_or(&id);
                let peer_addr = address.as_deref().unwrap_or("127.0.0.1:11949");
                let peer_role = role.as_deref().unwrap_or("worker");
                let peer_cat = category.as_deref().unwrap_or("general");
                println!(
                    "Adding peer: {} ({}, addr: {}, role: {}, category: {})",
                    display_name, id, peer_addr, peer_role, peer_cat
                );
                let peers_path = common::cluster_dir(&home).join("peers.toml");
                // CLI 手工加节点：无探测，rpc_port=0（不落盘，装载端推导）。
                match nemesis_cluster::cluster_config::append_peer_to_file(
                    &peers_path,
                    &id,
                    peer_addr,
                    peer_role,
                    peer_cat,
                    0,
                ) {
                    Ok(()) => println!("Peer added: {} ({})", display_name, id),
                    // BUG-20261221-030：写失败退码非 0（此前只打印仍退 0）。
                    Err(e) => return Err(anyhow::anyhow!("Failed to add peer: {}", e)),
                }
            }
            Some(PeerAction::Remove { id }) => {
                println!("Removing peer: {}", id);
                // (BUG #26, quality-hardening goal 冲刺 S11) 权威写路径
                // sanitize_peer_key 只替换 `.`/`:`（保留 `-`），而此处旧逻辑把
                // `-` 也换成 `_` 再查表 → `peers add --id node-a` 写出
                // `[peers.node-a]`，`peers remove --id node-a` 查 `node_a`
                // 永远 not found；真实节点 ID（node-{host}-{uuid}）全带 `-`。
                // 修法对齐 enable_peer_in_toml：候选 key 依次尝试
                // （legacy `-`→`_` / canonical `.`+`:` / 原始 id），再兜底按
                // address 扫描。
                let peers_path = common::cluster_dir(&home).join("peers.toml");
                if peers_path.exists() {
                    if let Ok(data) = std::fs::read_to_string(&peers_path)
                        && let Ok(mut doc) = data.parse::<toml::Value>()
                        && let Some(peers) = doc
                            .as_table_mut()
                            .and_then(|t| t.get_mut("peers"))
                            .and_then(|v| v.as_table_mut())
                    {
                        let legacy_key = id.replace(['.', ':', '-'], "_");
                        let canonical_key = id.replace(['.', ':'], "_");
                        let target_key = if peers.contains_key(&legacy_key) {
                            Some(legacy_key)
                        } else if peers.contains_key(&canonical_key) {
                            Some(canonical_key)
                        } else if peers.contains_key(id.as_str()) {
                            Some(id.clone())
                        } else {
                            // 兜底：按 address 字段匹配（enable/disable 同款）
                            peers.iter().find_map(|(k, v)| {
                                let addr = v
                                    .as_table()
                                    .and_then(|t| t.get("address"))
                                    .and_then(|a| a.as_str());
                                if addr == Some(id.as_str()) {
                                    Some(k.clone())
                                } else {
                                    None
                                }
                            })
                        };
                        if let Some(key) = target_key {
                            if peers.remove(&key).is_some() {
                                // REL-002：统一原子写入。toml 序列化真实可败
                                //（不同于 serde_json::Value）——失败不落盘诚实
                                // 报错，写成功行只走写成功臂（横扫族 C 五轮，
                                // 2026-11-06）。
                                let serialized = match toml::to_string_pretty(&doc) {
                                    Ok(data) => data,
                                    Err(e) => {
                                        return Err(anyhow::anyhow!(
                                            "peers.toml 序列化失败：{e}（变更未落盘，peer 实际仍在）"
                                        ));
                                    }
                                };
                                match nemesis_utils::write_file_atomic(
                                    &peers_path.to_string_lossy(),
                                    serialized.as_bytes(),
                                    0o600,
                                ) {
                                    Ok(()) => println!("  Peer {} removed.", id),
                                    // BUG-20261221-030：写失败退码非 0（此前只诚实输出仍退 0）。
                                    Err(e) => {
                                        return Err(anyhow::anyhow!(
                                            "peers.toml 写盘失败：{e}（变更未落盘，peer 实际仍在）"
                                        ));
                                    }
                                }
                            } else {
                                println!("  Peer {} not found.", id);
                            }
                        } else {
                            println!("  Peer {} not found.", id);
                        }
                    } else {
                        // BUG-20261221-030：文件存在但读/解析失败此前静默跳过（退码 0）。
                        return Err(anyhow::anyhow!(
                            "peers.toml 读取或解析失败（文件损坏或缺少 [peers] 段）"
                        ));
                    }
                } else {
                    println!("  No peers file found.");
                }
            }
            Some(PeerAction::Enable { id }) => {
                println!("Enabling peer: {}", id);
                let peers_path = common::cluster_dir(&home).join("peers.toml");
                if peers_path.exists() {
                    let data = std::fs::read_to_string(&peers_path).map_err(|e| {
                        // BUG-20261221-030：读取失败此前静默跳过（退码 0）。
                        anyhow::anyhow!("peers.toml 读取失败：{e}")
                    })?;
                    match enable_peer_in_toml(&data, &id, true) {
                        Ok(new_data) => {
                            // REL-002：统一原子写入。写失败诚实报错（横扫
                            // 族 C 四轮，2026-11-06）。
                            match nemesis_utils::write_file_atomic(
                                &peers_path.to_string_lossy(),
                                new_data.as_bytes(),
                                0o600,
                            ) {
                                Ok(()) => println!("  Peer {} enabled.", id),
                                // BUG-20261221-030：写失败退码非 0。
                                Err(e) => {
                                    return Err(anyhow::anyhow!(
                                        "peers.toml 写盘失败：{e}（变更未落盘，实际仍为禁用）"
                                    ));
                                }
                            }
                        }
                        Err(PeerOpError::NotFound(msg)) => println!("  {}", msg),
                        // BUG-20261221-030：文件完整性/写回失败退码非 0。
                        Err(PeerOpError::Hard(msg)) => return Err(anyhow::anyhow!("{}", msg)),
                    }
                } else {
                    println!("  No peers file found.");
                }
            }
            Some(PeerAction::Disable { id }) => {
                println!("Disabling peer: {}", id);
                let peers_path = common::cluster_dir(&home).join("peers.toml");
                if peers_path.exists() {
                    let data = std::fs::read_to_string(&peers_path).map_err(|e| {
                        // BUG-20261221-030：读取失败此前静默跳过（退码 0）。
                        anyhow::anyhow!("peers.toml 读取失败：{e}")
                    })?;
                    match enable_peer_in_toml(&data, &id, false) {
                        Ok(new_data) => {
                            // REL-002：统一原子写入。写失败诚实报错（横扫
                            // 族 C 四轮，2026-11-06）。
                            match nemesis_utils::write_file_atomic(
                                &peers_path.to_string_lossy(),
                                new_data.as_bytes(),
                                0o600,
                            ) {
                                Ok(()) => println!("  Peer {} disabled.", id),
                                // BUG-20261221-030：写失败退码非 0。
                                Err(e) => {
                                    return Err(anyhow::anyhow!(
                                        "peers.toml 写盘失败：{e}（变更未落盘，实际仍为启用）"
                                    ));
                                }
                            }
                        }
                        Err(PeerOpError::NotFound(msg)) => println!("  {}", msg),
                        // BUG-20261221-030：文件完整性/写回失败退码非 0。
                        Err(PeerOpError::Hard(msg)) => return Err(anyhow::anyhow!("{}", msg)),
                    }
                } else {
                    println!("  No peers file found.");
                }
            }
            None => {
                println!("Usage: nemesisbot cluster peers <list|add|remove>");
            }
        },
        ClusterAction::Pair { address } => {
            println!("Pairing with peer at {} ...", address);
            let peers_path = common::cluster_dir(&home).join("peers.toml");
            // RPC 鉴权 token 与集群运行时同源（config.cluster.json `token` 字段，
            // 见 Cluster::load_rpc_auth_token）——同一把钥匙才解得开对端 AEAD 帧。
            let token =
                nemesis_utils::fsutil::read_config_string(common::cluster_config_path(&home))
                    .ok()
                    .and_then(|data| serde_json::from_str::<serde_json::Value>(&data).ok())
                    .and_then(|cfg| cfg.get("token").and_then(|t| t.as_str()).map(String::from))
                    .filter(|t| !t.is_empty());

            let outcome =
                nemesis_cluster::pair::pair_with_peer(&peers_path, token.as_deref(), &address)
                    .await;
            match outcome {
                Ok(o) => {
                    println!("Paired successfully:");
                    println!("  Peer ID (written as table key): {}", o.peer_id);
                    if !o.name.is_empty() {
                        println!("  Name: {}", o.name);
                    }
                    println!("  RPC address: {}", o.rpc_address);
                    println!("  peers.toml address (UDP): {}", o.udp_address);
                    if !o.addresses.is_empty() {
                        println!("  Peer self-reported addresses: {}", o.addresses.join(", "));
                    }
                    if o.literal_port_was_rpc {
                        println!("  Port probe: literal port is the RPC port");
                    } else {
                        println!(
                            "  Port probe: RPC port derived as UDP+10000 ({} → {})",
                            o.rpc_port - 10000,
                            o.rpc_port
                        );
                    }
                    println!("  Written (read-back verified): {}", peers_path.display());
                    println!("  Restart the gateway (or wait for discovery) to activate.");
                }
                Err(e) => {
                    println!("Pair failed: {}", e);
                    anyhow::bail!("{}", e);
                }
            }
        }
        ClusterAction::Token { action } => match action {
            TokenAction::Generate { length, save } => {
                if !(16..=128).contains(&length) {
                    anyhow::bail!("Token length must be between 16 and 128 bytes");
                }
                let token = generate_token(length).map_err(|e| anyhow::anyhow!(e))?;
                println!("Generated token: {}", token);
                if save {
                    let cfg_path = common::cluster_config_path(&home);
                    if cfg_path.exists() {
                        let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
                        let mut cfg: serde_json::Value = serde_json::from_str(&data)?;
                        if let Some(obj) = cfg.as_object_mut() {
                            obj.insert(
                                "token".to_string(),
                                serde_json::Value::String(token.clone()),
                            );
                            // REL-002：统一原子写入（config.cluster.json 含 token）。
                            nemesis_utils::write_file_atomic(
                                &cfg_path.to_string_lossy(),
                                serde_json::to_string_pretty(&cfg)
                                    .unwrap_or_default()
                                    .as_bytes(),
                                0o600,
                            )
                            .map_err(anyhow::Error::msg)?;
                            println!("Token saved to cluster config.");
                        }
                    } else {
                        println!(
                            "Config file not found. Run 'nemesisbot cluster init' first, or use without --save."
                        );
                    }
                } else {
                    println!("(Not saved. Use --save to persist to config.)");
                }
            }
            TokenAction::Show { full } => {
                let cfg_path = common::cluster_config_path(&home);
                if cfg_path.exists() {
                    let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
                    let cfg: serde_json::Value = serde_json::from_str(&data)?;
                    match cfg.get("token").and_then(|v| v.as_str()) {
                        Some(t) => {
                            if full {
                                println!("Current token: {}", t);
                            } else {
                                println!("Current token: {}", mask_token(t));
                            }
                            println!("  RPC authentication is enabled.");
                        }
                        None => {
                            println!("  No RPC token configured.");
                            println!(
                                "  RPC authentication is disabled (any token will be accepted)."
                            );
                            println!("  To generate: nemesisbot cluster token generate --save");
                        }
                    }
                } else {
                    println!("No cluster config found.");
                }
            }
            TokenAction::Set {
                token,
                generate,
                length,
            } => {
                let value = if let Some(t) = token {
                    if t.len() < 16 || t.len() > 128 {
                        anyhow::bail!("Token must be between 16 and 128 characters");
                    }
                    t
                } else if generate {
                    if !(16..=128).contains(&length) {
                        anyhow::bail!("Token length must be between 16 and 128 bytes");
                    }
                    generate_token(length).map_err(|e| anyhow::anyhow!(e))?
                } else {
                    // BUG-20261205-059：自称 Error 却 Ok(())=退码假成功。
                    anyhow::bail!("provide a token value or use --generate.");
                };
                let cfg_path = common::cluster_config_path(&home);
                if cfg_path.exists() {
                    let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
                    let mut cfg: serde_json::Value = serde_json::from_str(&data)?;
                    if let Some(obj) = cfg.as_object_mut() {
                        obj.insert(
                            "token".to_string(),
                            serde_json::Value::String(value.clone()),
                        );
                        // REL-002：统一原子写入（config.cluster.json 含 token）。
                        nemesis_utils::write_file_atomic(
                            &cfg_path.to_string_lossy(),
                            serde_json::to_string_pretty(&cfg)
                                .unwrap_or_default()
                                .as_bytes(),
                            0o600,
                        )
                        .map_err(anyhow::Error::msg)?;
                        println!("Token set: {}", mask_token(&value));
                    }
                } else {
                    println!("Config file not found. Run 'nemesisbot cluster init' first.");
                }
            }
            TokenAction::Verify { token } => {
                let cfg_path = common::cluster_config_path(&home);
                if cfg_path.exists() {
                    let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
                    let cfg: serde_json::Value = serde_json::from_str(&data)?;
                    match cfg.get("token").and_then(|v| v.as_str()) {
                        Some(saved) => {
                            if crate::common::constant_time_eq(saved.as_bytes(), token.as_bytes()) {
                                println!("Token matches.");
                            } else {
                                println!("Token does NOT match.");
                            }
                        }
                        None => println!("No token configured to verify against."),
                    }
                } else {
                    println!("No cluster config found.");
                }
            }
            TokenAction::Revoke => {
                let cfg_path = common::cluster_config_path(&home);
                if cfg_path.exists() {
                    let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
                    let mut cfg: serde_json::Value = serde_json::from_str(&data)?;
                    if let Some(obj) = cfg.as_object_mut() {
                        obj.remove("token");
                        // REL-002：统一原子写入（config.cluster.json 含 token）。
                        nemesis_utils::write_file_atomic(
                            &cfg_path.to_string_lossy(),
                            serde_json::to_string_pretty(&cfg)
                                .unwrap_or_default()
                                .as_bytes(),
                            0o600,
                        )
                        .map_err(anyhow::Error::msg)?;
                        println!(
                            "Token revoked. Generate a new one with 'nemesisbot cluster token generate'."
                        );
                    }
                } else {
                    println!("No cluster config found.");
                }
            }
        },
        ClusterAction::Init {
            name,
            role,
            category,
            tags,
            address,
            professions,
            tier,
            capabilities,
            runtime_backend,
        } => {
            println!("Initializing cluster configuration...");
            let cfg_path = common::cluster_config_path(&home);
            let dir = cfg_path.parent().unwrap();
            let _ = std::fs::create_dir_all(dir);

            // Check if config already exists and prompt for confirmation
            if cfg_path.exists() {
                use std::io::{self, IsTerminal, Write};
                if io::stdin().is_terminal() {
                    print!(
                        "  Cluster config already exists. Reinitialize? This will overwrite existing configuration. (y/N): "
                    );
                    io::stdout().flush().ok();
                    let mut answer = String::new();
                    io::stdin().read_line(&mut answer).ok();
                    if answer.trim().to_lowercase() != "y" {
                        println!("  Aborted.");
                        return Ok(());
                    }
                }
            }

            // Generate proper node ID
            let hostname = std::env::var("COMPUTERNAME")
                .or_else(|_| std::env::var("HOSTNAME"))
                .unwrap_or_else(|_| "node".to_string());
            let node_id = format!("node-{}-{}", hostname.to_lowercase(), uuid::Uuid::new_v4());
            let default_name = default_node_display_name(&node_id);

            // --- 写 config.cluster.json（系统参数 + token）---
            // config.cluster.json 不再含身份字段，只含系统参数 + token。
            // token 用 generate_token（32 字节 CSPRNG，与 `cluster token generate`
            // 同源）：空 token = RPC/UDP 发现层双双无鉴权裸奔（审计 F4），init 即生成。
            let init_token = generate_token(32).map_err(|e| anyhow::anyhow!(e))?;
            let mut cluster_cfg =
                serde_json::from_str::<serde_json::Value>(crate::CONFIG_CLUSTER_DEFAULT)
                    .unwrap_or_else(|_| serde_json::json!({}));
            if let Some(obj) = cluster_cfg.as_object_mut() {
                obj.insert(
                    "token".to_string(),
                    serde_json::Value::String(init_token.clone()),
                );
            }
            // REL-002：统一原子写入。写失败 WARN 不致命——init 继续写
            // peers.toml 并打印结果，用户从警告知晓配置未落盘（横扫族 C
            // 四轮，2026-11-06）。
            if let Err(e) = nemesis_utils::write_file_atomic(
                &cfg_path.to_string_lossy(),
                serde_json::to_string_pretty(&cluster_cfg)
                    .unwrap_or_default()
                    .as_bytes(),
                0o600,
            ) {
                eprintln!(
                    "  警告：config.cluster.json 写盘失败：{e}（token 未落盘，集群将无法鉴权）"
                );
            }

            // --- 写 peers.toml [node] 段（完整身份）---
            let cluster_dir = common::cluster_dir(&home);
            let _ = std::fs::create_dir_all(&cluster_dir);
            let peers_path = cluster_dir.join("peers.toml");
            let tags_vec: Vec<String> = tags
                .map(|t| {
                    t.split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            // 职能 slug 规范化（小写+trim）；非法 slug loud 拒绝（写进去=派发匹配永不命中）。
            let professions_vec: Vec<String> = professions
                .map(|p| {
                    p.split(',')
                        .map(nemesis_prompts::professions::meta::normalize_slug)
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            for slug in &professions_vec {
                if let Err(e) = nemesis_prompts::professions::meta::validate_slug(slug) {
                    eprintln!("  Invalid profession slug '{slug}': {e}");
                    std::process::exit(1);
                }
            }
            let tier_value = tier
                .map(|t| {
                    let v = t.trim().to_ascii_lowercase();
                    if !matches!(v.as_str(), "mini" | "normal" | "big") {
                        eprintln!("  Invalid tier '{v}' (expected mini/normal/big).");
                        std::process::exit(1);
                    }
                    v
                })
                .or_else(|| {
                    // 未显式指定时按声明的职能推断（catalog min_tier 最大值）。
                    nemesis_prompts::professions::meta::min_tier_for_set(&professions_vec)
                });
            // 环境能力词（NB-122 批 ③ 数据面）：逗号分隔，trim + 剔空；
            // 自由词表（与 professions slug 不同，无 catalog 校验）。
            let capabilities_vec: Vec<String> = capabilities
                .map(|c| {
                    c.split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            // 运行时后端形态（第 4 步 ③）：值域校验对齐 tier 先例——
            // 非法值 loud 拒绝；缺省 None = 未宣告（matcher fail-open 语义）。
            let runtime_backend_value = runtime_backend.map(|v| {
                let v = v.trim().to_ascii_lowercase();
                if !matches!(v.as_str(), "process" | "vm") {
                    eprintln!("  Invalid runtime-backend '{v}' (expected process/vm).");
                    std::process::exit(1);
                }
                v
            });
            let sc = nemesis_cluster::cluster_config::StaticConfig {
                node: nemesis_cluster::cluster_config::NodeInfo {
                    id: node_id.clone(),
                    name: name.unwrap_or(default_name),
                    address: address.unwrap_or_default(),
                    role: role.unwrap_or_else(|| "worker".to_string()),
                    category: category.unwrap_or_else(|| "development".to_string()),
                    tags: tags_vec,
                    professions: professions_vec,
                    tier: tier_value,
                    capabilities: capabilities_vec,
                    // 本节点 iroh 身份真相源是 roaming.key（`quic keygen`），
                    // init 不写声明（setup_roaming 按派生对账）。
                    iroh_id: None,
                    runtime_backend: runtime_backend_value,
                    // mandate 签名公钥声明（L13-a）：init 期无运行时签名密钥
                    //（L13-b 落地后真相源改为运行时 leaf key 派生），不写声明。
                    pubkey: None,
                    // 档位基线：init 不写声明（缺省未宣告）。需要档位
                    // 画像的部署手工编辑 peers.toml `[node].security_level`
                    // 或走 WSAPI `node.update_identity`（值域校验同源）。
                    security_level: None,
                },
            };
            if let Err(e) = nemesis_cluster::cluster_config::save_static_config(&peers_path, &sc) {
                println!("  Failed to save peers.toml: {}", e);
            }

            println!("Cluster configuration initialized:");
            println!("  System config: {}", cfg_path.display());
            println!("  Node identity: {}", peers_path.display());
            println!("  Node ID:       {}", node_id);
            println!("  Auth token:    {}", init_token);
            println!(
                "  ⚠ 多节点部署：请将相同 token 配置到每个对端（nemesisbot cluster token set <token>），否则节点互不可见。"
            );
            println!("Enable with: nemesisbot cluster enable");
        }
        ClusterAction::Enable => {
            // 幂等判定必须看双旗标（UAT-U1 2026-09-15）：子系统开关
            // （config.cluster.json）与主开关（config.json cluster.enabled）
            // 由不同路径维护，用户手改任一文件都会失步——若只查子系统旗标
            // 就提前返回，主开关漏写 → 网关静默无网络（RPC/discovery 不启）。
            // 真幂等 = 两者已同真；否则只补缺失的一侧（修复失步，不盲写）。
            let subsystem = cluster_flag(&home, "enabled").unwrap_or(false);
            let main = main_cluster_flag(&home).unwrap_or(false);
            if subsystem && main {
                // 存量已启用部署不自动生成（重跑 enable 静默换 token 会
                // 拆散已互通的集群）——但空 token 必须至少 WARN 出声，否则
                // 存量无鉴权状态永远无感知。
                if read_cluster_token(&home).is_empty() {
                    println!(
                        "  ⚠ 集群已启用但 token 为空（RPC/发现层将无鉴权）。请手动配置（nemesisbot cluster token set <token>）；此处不自动生成，以免拆散已互通的存量集群。"
                    );
                }
                println!("Cluster is already enabled.");
                return Ok(());
            }
            if !subsystem {
                update_cluster_config(&home, "enabled", true)?;
            }
            if !main {
                update_main_config_cluster(&home, true)?;
            }
            if subsystem != main {
                println!("Detected inconsistent enable flags; repaired.");
            }
            // （2026-09-23） enable 是集群进入可网络触达状态的时刻——
            // 空 token = RPC/UDP 发现层无鉴权裸奔，此处自动生成并打印
            // （非静默，带对端同步提示）。已启用部署的幂等早退路径不经过
            // 这里（存量配置不被改动）；跨节点 token 失配 = 节点互不可见，
            // 打印的对端同步提示是唯一修复指引。
            if let Some(new_token) = ensure_cluster_token(&home)? {
                println!("  ⚠ 检测到集群 token 为空（RPC/发现层将无鉴权），已自动生成：");
                println!("    {}", new_token);
                println!(
                    "  ⚠ 多节点部署：请将相同 token 配置到每个对端（nemesisbot cluster token set <token>），否则节点互不可见。"
                );
            }
            println!("Cluster enabled. Restart gateway to apply.");
        }
        ClusterAction::Disable => {
            let subsystem = cluster_flag(&home, "enabled").unwrap_or(true);
            let main = main_cluster_flag(&home).unwrap_or(true);
            if !subsystem && !main {
                println!("Cluster is already disabled.");
                return Ok(());
            }
            if subsystem {
                update_cluster_config(&home, "enabled", false)?;
            }
            if main {
                update_main_config_cluster(&home, false)?;
            }
            if subsystem != main {
                println!("Detected inconsistent enable flags; repaired.");
            }
            println!("Cluster disabled. Restart gateway to apply.");
        }
        ClusterAction::Start => {
            let cfg_path = common::cluster_config_path(&home);
            if cfg_path.exists()
                && let Ok(data) = nemesis_utils::fsutil::read_config_string(&cfg_path)
                && let Ok(cfg) = serde_json::from_str::<serde_json::Value>(&data)
                && cfg
                    .get("enabled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
            {
                println!("Cluster is already enabled.");
                return Ok(());
            }
            update_cluster_config(&home, "enabled", true)?;
            println!("Cluster enabled. Restart gateway to apply.");
        }
        ClusterAction::Stop => {
            let cfg_path = common::cluster_config_path(&home);
            if cfg_path.exists()
                && let Ok(data) = nemesis_utils::fsutil::read_config_string(&cfg_path)
                && let Ok(cfg) = serde_json::from_str::<serde_json::Value>(&data)
                && !cfg
                    .get("enabled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
            {
                println!("Cluster is already disabled.");
                return Ok(());
            }
            update_cluster_config(&home, "enabled", false)?;
            println!("Cluster disabled. Restart gateway to apply.");
        }
        ClusterAction::Reset { hard } => {
            if !hard {
                // Soft reset: only clear state.toml (discovered nodes)
                println!("Soft reset: clearing discovered nodes...");
                let state_path = common::cluster_dir(&home).join("state.toml");
                if state_path.exists() {
                    let _ = nemesis_utils::fsutil::remove_file_resilient(&state_path);
                    println!("  Discovered nodes cleared.");
                } else {
                    println!("  No state file found (nothing to clear).");
                }
                println!("Use --hard to also clear peers.toml and all cluster data.");
                return Ok(());
            }
            // Hard reset: clear everything
            println!("WARNING: Hard reset - clearing all cluster configuration.");
            print!(
                "  WARNING: This will remove all cluster data including peers. Continue? (y/N): "
            );
            use std::io::{self, Write};
            io::stdout().flush().ok();
            let mut answer = String::new();
            io::stdin().read_line(&mut answer).ok();
            if answer.trim().to_lowercase() != "y" {
                println!("  Aborted.");
                return Ok(());
            }
            let cfg_path = common::cluster_config_path(&home);
            let _ = nemesis_utils::fsutil::remove_file_resilient(&cfg_path);
            let peers_path = common::cluster_dir(&home).join("peers.toml");
            let _ = nemesis_utils::fsutil::remove_file_resilient(&peers_path);
            let state_path = common::cluster_dir(&home).join("state.toml");
            let _ = nemesis_utils::fsutil::remove_file_resilient(&state_path);
            println!("Cluster configuration reset (hard).");
        }
        ClusterAction::Identity { action } => {
            let cluster_dir = common::cluster_dir(&home);
            let identity_path = cluster_dir.join("IDENTITY.md");

            match action {
                IdentityAction::Show => {
                    if identity_path.exists() {
                        let content = std::fs::read_to_string(&identity_path)
                            .unwrap_or_else(|_| "(failed to read file)".to_string());
                        println!("Cluster Identity");
                        println!("=================");
                        println!("  File: {}", identity_path.display());
                        println!();
                        println!("{}", content);
                    } else {
                        println!("Cluster identity not found.");
                        println!(
                            "  Use 'nemesisbot cluster identity edit' to create one from template."
                        );
                        println!(
                            "  Or run 'nemesisbot onboard default' to install default identity (贾维斯)."
                        );
                    }
                }
                IdentityAction::Edit => {
                    // Ensure cluster directory exists
                    let _ = std::fs::create_dir_all(&cluster_dir);

                    if identity_path.exists() {
                        println!("Cluster identity already exists at:");
                        println!("  {}", identity_path.display());
                        println!("Edit this file directly to customize your cluster identity.");
                    } else {
                        // Write template to file
                        let template = crate::CLUSTER_IDENTITY_TEMPLATE;
                        // REL-002：统一原子写入（节点身份关键文件）。
                        nemesis_utils::write_file_atomic(
                            &identity_path.to_string_lossy(),
                            template.as_bytes(),
                            0o600,
                        )
                        .map_err(anyhow::Error::msg)?;
                        println!("Cluster identity template created at:");
                        println!("  {}", identity_path.display());
                        println!("Edit this file to customize your cluster identity.");
                    }
                    println!();
                    println!("Tip: after editing, restart gateway to apply changes.");
                }
                IdentityAction::Reset => {
                    println!("Resetting cluster identity to default...");
                    println!("  Default identity: 贾维斯（老贾）— 专家开发工程师");
                    println!("  This will overwrite the current cluster identity file.");
                    println!();

                    let _ = std::fs::create_dir_all(&cluster_dir);
                    let default_content = crate::DEFAULT_IDENTITY_CLUSTER;
                    // REL-002：统一原子写入（节点身份关键文件）。
                    nemesis_utils::write_file_atomic(
                        &identity_path.to_string_lossy(),
                        default_content.as_bytes(),
                        0o600,
                    )
                    .map_err(anyhow::Error::msg)?;
                    println!("  Cluster identity reset to default (贾维斯).");
                    println!("  File: {}", identity_path.display());
                    println!();
                    println!("Restart gateway to apply changes.");
                }
            }
        }
        ClusterAction::Node {
            udp_port,
            rpc_port,
            name,
            broadcast_interval,
        } => {
            run_node(&home, udp_port, rpc_port, name, broadcast_interval).await?;
        }
        ClusterAction::Firewall { action } => {
            run_firewall(action)?;
        }
        ClusterAction::Roaming { action } => {
            run_roaming(action, &home).await?;
        }
    }
    Ok(())
}

/// iroh 漫游管理（A1 叠加层；status/enable/disable；keygen 已挪 `quic keygen`
/// ——2026-10-23 与集群解耦）。QUIC 插件化 M2：身份/派生面在 plugin_roaming
/// ——CLI 进程先装载插件（幂等）再走桥；插件缺席 = status 诚实注记（配置/
/// 信任簿段照常展示）、enable 诚实报错（显式意志不降级，与 `quic keygen`
/// 同口径）。
async fn run_roaming(action: RoamingAction, home: &Path) -> Result<()> {
    use crate::plugins::roaming_plugin_loader::{
        RoamingLoadOutcome, load_roaming_plugin, relay_init_json,
    };
    use nemesis_cluster::roaming::plugin_bridge::{self, BridgeOutcome};
    use nemesis_cluster::roaming::roaming_key_path;
    use nemesis_cluster::roaming::trust::{TrustBook, trust_book_path};

    // roaming_* / resolve_*_in_workspace 系列收的是 workspace 根（与 gateway
    // setup_roaming、WSAPI 面同口径），不是 home——错传会把 key/config 写到
    // `.nemesisbot/` 而非 `.nemesisbot/workspace/`，gateway 读不到。
    let workspace = common::workspace_path(home);
    let quic_path = common::quic_config_path(home);

    match action {
        RoamingAction::Status => {
            let key_path = roaming_key_path(&workspace);
            println!("Roaming Status");
            let cfg_path = nemesis_path::resolve_cluster_config_path_in_workspace(&workspace);
            println!(
                "  开关: {}（config.cluster.json roaming.enabled）",
                if nemesis_cluster::cluster::Cluster::roaming_enabled_in_config(&cfg_path) {
                    "已启用"
                } else {
                    "未启用"
                }
            );
            // 身份段走桥（seed→node_id 派生是 ed25519 运算，在插件内）；
            // 缺席/拒载/读失败 = 诚实注记，状态面不因身份读不到而失败。
            if key_path.exists() {
                match load_roaming_plugin(
                    &workspace,
                    &relay_init_json(&quic_path),
                    &nemesis_path::workspace_config_dir(&workspace),
                ) {
                    RoamingLoadOutcome::Loaded => match plugin_bridge::get_iroh_id().await {
                        BridgeOutcome::Ok(hex) => {
                            println!("  密钥: {}（已配置）", key_path.display());
                            println!("  node_id: {hex}");
                            println!("  完整地址: iroh:{hex}");
                        }
                        BridgeOutcome::Failed(e) => {
                            println!("  密钥: {}（读取失败: {e}）", key_path.display());
                        }
                        BridgeOutcome::Absent => {
                            println!("  密钥: 未装载（plugin_roaming 桥槽空——身份面在插件内）");
                        }
                    },
                    RoamingLoadOutcome::DisabledBySwitch => {
                        println!(
                            "  密钥: {}（plugin_roaming 已停用——本地插件库开关）",
                            key_path.display()
                        );
                    }
                    RoamingLoadOutcome::Absent => {
                        println!(
                            "  密钥: {}（plugin_roaming 未安装——身份派生面在插件内）",
                            key_path.display()
                        );
                    }
                    RoamingLoadOutcome::Rejected(reason) => {
                        println!(
                            "  密钥: {}（plugin_roaming 拒载: {reason}）",
                            key_path.display()
                        );
                    }
                }
            } else {
                println!("  密钥: 未生成（`nemesisbot quic keygen` 创建）");
            }
            match TrustBook::load(&workspace) {
                Ok(Some(book)) => {
                    let d = book.data();
                    println!(
                        "  信任名单: trust.toml 已启用（trusted {} 条 / revoked {} 条）",
                        d.trusted.len(),
                        d.revoked.len()
                    );
                    println!(
                        "  mandate 公钥: {} 条（L13-a 分发面；验签消费在 L13-b，详情 `roaming mandate-list`）",
                        d.mandate_keys.len()
                    );
                }
                Ok(None) => println!("  信任名单: 未启用（无 trust.toml——token 单层语义）"),
                Err(e) => println!("  信任名单: 读取失败: {e}"),
            }
            Ok(())
        }
        RoamingAction::Enable | RoamingAction::Disable => {
            let enabled = matches!(action, RoamingAction::Enable);
            set_roaming_config_enabled(&workspace, enabled)?;
            println!(
                "Roaming {}：config.cluster.json roaming.enabled = {}",
                if enabled { "启用" } else { "停用" },
                enabled
            );
            if enabled {
                // 缺 key 顺手备料（与 WSAPI enable / setup_roaming 同一语义）。
                // QUIC 插件化 M2：备料面（load_or_create）在插件内——装载走
                // 桥；插件缺席/拒载 = 诚实报错（CLI 显式意志，闸已写不回滚）。
                let key_path = roaming_key_path(&workspace);
                match load_roaming_plugin(
                    &workspace,
                    &relay_init_json(&quic_path),
                    &nemesis_path::workspace_config_dir(&workspace),
                ) {
                    RoamingLoadOutcome::Loaded => {}
                    RoamingLoadOutcome::DisabledBySwitch => anyhow::bail!(
                        "plugin_roaming 已停用（本地插件库开关 config.plugin.native.json）\
——身份面在插件内，请启用后重试"
                    ),
                    RoamingLoadOutcome::Absent => anyhow::bail!(
                        "plugin_roaming 未找到（exe 旁 plugins/plugin_roaming 缺席）——\
身份面在插件内，请随发行包安装 plugins/plugin_roaming/plugin_roaming.dll"
                    ),
                    RoamingLoadOutcome::Rejected(reason) => {
                        anyhow::bail!("plugin_roaming 拒载: {reason}");
                    }
                }
                match plugin_bridge::identity_ensure().await {
                    BridgeOutcome::Ok(info) => {
                        if info.created {
                            println!("  已生成漫游身份密钥: {}", key_path.display());
                        }
                        println!("  node_id: {}", info.iroh_id);
                    }
                    BridgeOutcome::Absent => {
                        anyhow::bail!("plugin_roaming 未装载（桥槽空）——身份备料面在插件内");
                    }
                    BridgeOutcome::Failed(e) => anyhow::bail!("{e}"),
                }
            }
            // 集群本体闸链诚实检查（与 gateway cluster_should_start 同源两道闸：
            // config.json cluster.enabled × config.cluster.json 顶层 enabled）。
            // 闸未开时叠加层装配整个被跳过——只重启永远不生效，别说「重启后生效」。
            let main_enabled = nemesis_utils::fsutil::read_config_string(common::config_path(home))
                .ok()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                .and_then(|v| {
                    v.get("cluster")
                        .and_then(|c| c.get("enabled"))
                        .and_then(|b| b.as_bool())
                })
                .unwrap_or(false);
            let cluster_enabled =
                nemesis_cluster::config_loader::load_app_config(&workspace).enabled;
            if enabled && !(main_enabled && cluster_enabled) {
                println!(
                    "  ⚠ 集群本体未启用（config.json cluster.enabled={} / config.cluster.json enabled={}）——漫游层随集群装配，仅重启不会生效；先 `nemesisbot cluster enable` 或在 Dashboard 集群页启用集群本体",
                    main_enabled, cluster_enabled
                );
            }
            println!("  （重启网关后生效：nemesisbot gateway）");
            Ok(())
        }
        RoamingAction::TrustAdd { node_id } => {
            let hex = normalize_trust_hex(&node_id)?;
            let regime_was_off = !trust_book_path(&workspace).exists();
            // 锁内管理面变更（TOFU_PIN_LOCK——绕锁直改可被锁内 TOFU 钉存的
            // 陈旧快照整簿覆盖；与 WSAPI 管理面同源 admin_trust_* 包装）。
            nemesis_cluster::roaming::trust::admin_trust_add(&workspace, &hex)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            println!("Trusted iroh:{hex}");
            if regime_was_off {
                // 写入即建文件 = regime 激活唯一路径——一次性语义说明。
                println!("  trust.toml 已创建 = 互信 allowlist regime 激活：");
                println!("  - 发现链首见节点自动钉存（TOFU）；");
                println!(
                    "  - 插件 accept 闸转 allowlist 语义（仅 trusted/已钉存节点可连入，陌生直连拒）；"
                );
                println!(
                    "  - revoked 一票否决（revoke 三臂：announce 不采信 / accept 拒连 / dial veto）。"
                );
            }
            Ok(())
        }
        RoamingAction::TrustList => {
            match TrustBook::load(&workspace) {
                Ok(Some(book)) => {
                    let d = book.data();
                    println!(
                        "TrustBook: {}（regime 已激活）",
                        trust_book_path(&workspace).display()
                    );
                    println!("  trusted（{} 条）:", d.trusted.len());
                    if d.trusted.is_empty() {
                        println!("    （空——显式关门形态：TOFU 钉存外全部拒绝）");
                    }
                    for s in &d.trusted {
                        println!("    iroh:{s}");
                    }
                    println!("  revoked（{} 条）:", d.revoked.len());
                    if d.revoked.is_empty() {
                        println!("    （空）");
                    }
                    for s in &d.revoked {
                        println!("    iroh:{s}");
                    }
                }
                Ok(None) => {
                    println!("TrustBook: 未启用（无 trust.toml——token 单层语义）");
                    println!(
                        "  激活路径：`cluster roaming trust-add <hex>` 或 `revoke <hex>`（首次写入即激活）。"
                    );
                }
                Err(e) => anyhow::bail!("trust.toml 读取失败: {e}"),
            }
            Ok(())
        }
        RoamingAction::Revoke { node_id } => {
            let hex = normalize_trust_hex(&node_id)?;
            // 锁内管理面变更（同 trust-add——admin_trust_* 单一写入口）。
            nemesis_cluster::roaming::trust::admin_trust_revoke(&workspace, &hex)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            println!("Revoked iroh:{hex}");
            println!(
                "  三臂生效：其 announce 不再采信 / 新 iroh 连接被拒 / 本节点出站 iroh 拨号 veto。"
            );
            // TCP 边界注记（§2.3 对称面）：trust 簿只管辖 roaming 叠加层。
            println!(
                "  注意：信任簿只管辖 iroh 漫游叠加层——TCP 主通路直连不受此拦（节点级移除走 `cluster peer remove`）；在途连接不踢，下次连接由 accept 闸拒绝。"
            );
            Ok(())
        }
        RoamingAction::Unrevoke { node_id } => {
            let hex = normalize_trust_hex(&node_id)?;
            // 锁内管理面变更（同 trust-add——admin_trust_* 单一写入口）。
            nemesis_cluster::roaming::trust::admin_trust_unrevoke(&workspace, &hex)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            println!("Un-revoked iroh:{hex}（重新信任需显式 `cluster roaming trust-add <hex>`）");
            Ok(())
        }
        RoamingAction::MandateList => {
            use nemesis_cluster::roaming::trust::{MandateKeyVerdict, mandate_key_state};
            match TrustBook::load(&workspace) {
                Ok(Some(book)) => {
                    let d = book.data();
                    println!(
                        "Mandate 公钥簿: {}（regime 已激活）",
                        trust_book_path(&workspace).display()
                    );
                    println!("  mandate_keys（{} 条）:", d.mandate_keys.len());
                    if d.mandate_keys.is_empty() {
                        println!("    （空——发现链 TOFU 首见钉存后此处出现条目）");
                    }
                    for (node_id, pk) in &d.mandate_keys {
                        let state = match mandate_key_state(&workspace, node_id) {
                            MandateKeyVerdict::Pinned(_) => "pinned",
                            MandateKeyVerdict::Revoked => "revoked",
                            MandateKeyVerdict::Absent => "absent",
                            MandateKeyVerdict::BookUnreadable => "unreadable（trust.toml 损坏）",
                        };
                        println!("    {node_id}: {pk}（{state}）");
                    }
                    println!("  mandate_revoked（{} 条）:", d.mandate_revoked.len());
                    if d.mandate_revoked.is_empty() {
                        println!("    （空）");
                    }
                    for s in &d.mandate_revoked {
                        println!("    {s}");
                    }
                }
                Ok(None) => {
                    println!("Mandate 公钥簿: 未启用（无 trust.toml）");
                    println!(
                        "  激活路径：`cluster roaming mandate-pin <node_id> <pubkey>`（首次写入即激活）；激活后发现链对 announce 携带的 mandate 公钥 TOFU 首见自动钉存（L13-a），验签消费在 L13-b。"
                    );
                }
                Err(e) => anyhow::bail!("trust.toml 读取失败: {e}"),
            }
            Ok(())
        }
        RoamingAction::MandatePin { node_id, pubkey } => {
            use nemesis_cluster::roaming::trust::mandate_pin_forced;
            let regime_was_off = !trust_book_path(&workspace).exists();
            match mandate_pin_forced(&workspace, &node_id, &pubkey) {
                Ok(outcome) => {
                    println!("Pinned mandate 公钥: {node_id}");
                    if outcome.persisted() {
                        println!("  （盘上已更新）");
                    }
                    if regime_was_off {
                        println!("  trust.toml 已创建 = mandate 公钥钉存 regime 激活：");
                        println!("  - 发现链对 announce 携带的 mandate 公钥 TOFU 首见自动钉存；");
                        println!("  - 轮换唯一通道 = 本命令（mandate-pin 覆盖既有 pin）。");
                    }
                    Ok(())
                }
                Err(e) => anyhow::bail!("mandate pin 失败: {e}"),
            }
        }
        RoamingAction::MandateRevoke { node_id } => {
            use nemesis_cluster::roaming::trust::mandate_revoke;
            mandate_revoke(&workspace, &node_id)
                .map_err(|e| anyhow::anyhow!("mandate revoke 失败: {e}"))?;
            println!("Revoked mandate 公钥: {node_id}（keys 保留留痕，验签一票否决）");
            Ok(())
        }
        RoamingAction::MandateUnrevoke { node_id } => {
            use nemesis_cluster::roaming::trust::mandate_unrevoke;
            mandate_unrevoke(&workspace, &node_id)
                .map_err(|e| anyhow::anyhow!("mandate unrevoke 失败: {e}"))?;
            println!("Un-revoked mandate 公钥: {node_id}（pin 保留，验签态恢复）");
            Ok(())
        }
    }
}

/// 管理面入参校验：剥 `iroh:` 前缀 → 64 hex + on-curve（`node_id_from_hex`
/// 同款）loud 拒绝。管理面入簿条目会实际影响插件 accept 闸——垃圾条目 =
/// 无声死区（对端真 hex 对不上永不命中），必须在门口拦住。返回小写 hex
/// （TOML 存储形态）。
fn normalize_trust_hex(input: &str) -> Result<String> {
    let bare = input.trim().trim_start_matches("iroh:").trim();
    let arr = nemesis_cluster::roaming::node_id_from_hex(bare)
        .map_err(|e| anyhow::anyhow!("node_id 非法: {e}"))?;
    Ok(arr.iter().map(|b| format!("{b:02x}")).collect())
}

/// 漫游 config 键写入（CLI 面）：`roaming.enabled` = bool。咽喉锁 + 原子写，
/// 与 WSAPI `update_cluster_config_roaming` 同形态。收 workspace 根（非 home）。
fn set_roaming_config_enabled(workspace: &Path, enabled: bool) -> Result<()> {
    let _cfg_serial = nemesis_config::config_write_lock();
    let path = nemesis_path::resolve_cluster_config_path_in_workspace(workspace);
    let mut cfg: serde_json::Value = if path.exists() {
        // read_config_string 剥 BOM——运行期 cluster 配置装载已走 helper
        // （BUG-334 记录：cluster_config.rs canonical 读写全走），BOM 文件
        // 运行期正常而本 RMW 拒绝写 = 同文件读面分裂（BUG-20261103-334 同族）。
        let content = nemesis_utils::fsutil::read_config_string(&path)
            .map_err(|e| anyhow::anyhow!("读取 cluster 配置失败: {e}"))?;
        // 横扫族 C 六轮（2026-11-06）：文件在但解析失败（损坏/半截写）不许
        // 静默当 `{}`——本函数是读改写环，回写会把既有系统参数层
        // （enabled/port/rpc_port/token/llm_timeout_secs 等）整段覆盖丢失。
        serde_json::from_str(&content).map_err(|e| {
            anyhow::anyhow!(
                "cluster 配置解析失败（{}）：{e}；已拒绝写入，原配置未变更",
                path.display()
            )
        })?
    } else {
        serde_json::json!({})
    };
    if let Some(obj) = cfg.as_object_mut() {
        obj.insert(
            "roaming".to_string(),
            serde_json::json!({ "enabled": enabled }),
        );
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let json = serde_json::to_string_pretty(&cfg)?;
    nemesis_utils::write_file_atomic(&path.to_string_lossy(), json.as_bytes(), 0o600)
        .map_err(|e| anyhow::anyhow!("写 cluster 配置失败: {e}"))?;
    Ok(())
}

/// Manage firewall rules for cluster ports.
fn run_firewall(action: FirewallAction) -> Result<()> {
    match action {
        FirewallAction::Add { udp_port, tcp_port } => {
            // 端口 0 在命令层显式拒绝：此前「非法端口 fail-fast」仰赖
            // netsh/ufw 的参数校验，2026-11 runner 镜像更新后 netsh 放行
            // localport=0（真写进 allow 规则并返回成功）——fail-fast
            // 契约不能依赖外部工具版本 whim，命令层先校验，全平台一致。
            if udp_port == 0 || tcp_port == 0 {
                anyhow::bail!("无效端口（0）：firewall add 需要具体端口号");
            }
            println!("Adding firewall rules for cluster...");
            println!("  UDP port: {}", udp_port);
            println!("  TCP port: {}", tcp_port);

            firewall_add_rules(udp_port, tcp_port)?;
            println!("Firewall rules added successfully.");
        }
        FirewallAction::Remove { udp_port, tcp_port } => {
            println!("Removing firewall rules for cluster...");
            println!("  UDP port: {}", udp_port);
            println!("  TCP port: {}", tcp_port);

            firewall_remove_rules(udp_port, tcp_port)?;
            println!("Firewall rules removed successfully.");
        }
    }
    Ok(())
}

/// netsh spawn 单一出口（BUG-20261223-025）：release 镜像是 windows 子系统
/// （无 console），console 子进程默认各自新分配可见控制台窗口。
#[cfg(target_os = "windows")]
fn netsh_cmd() -> std::process::Command {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = std::process::Command::new("netsh");
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

#[cfg(target_os = "windows")]
fn firewall_add_rules(udp_port: u16, tcp_port: u16) -> Result<()> {
    let udp_result = netsh_cmd()
        .args([
            "advfirewall",
            "firewall",
            "add",
            "rule",
            "name=NemesisBot Discovery",
            "dir=in",
            "action=allow",
            "protocol=UDP",
            &format!("localport={}", udp_port),
            "profile=any",
        ])
        .output()?;
    if !udp_result.status.success() {
        anyhow::bail!(
            "UDP rule failed: {}",
            nemesis_utils::child_decode::decode_child_output(&udp_result.stderr)
        );
    }
    println!("  UDP rule added: NemesisBot Discovery (port {})", udp_port);

    let tcp_result = netsh_cmd()
        .args([
            "advfirewall",
            "firewall",
            "add",
            "rule",
            "name=NemesisBot RPC",
            "dir=in",
            "action=allow",
            "protocol=TCP",
            &format!("localport={}", tcp_port),
            "profile=any",
        ])
        .output()?;
    if !tcp_result.status.success() {
        anyhow::bail!(
            "TCP rule failed: {}",
            nemesis_utils::child_decode::decode_child_output(&tcp_result.stderr)
        );
    }
    println!("  TCP rule added: NemesisBot RPC (port {})", tcp_port);
    Ok(())
}

#[cfg(target_os = "windows")]
fn firewall_remove_rules(_udp_port: u16, _tcp_port: u16) -> Result<()> {
    let udp_result = netsh_cmd()
        .args([
            "advfirewall",
            "firewall",
            "delete",
            "rule",
            "name=NemesisBot Discovery",
        ])
        .output()?;
    if udp_result.status.success() {
        println!("  UDP rule removed: NemesisBot Discovery");
    } else {
        println!("  UDP rule not found or already removed");
    }

    let tcp_result = netsh_cmd()
        .args([
            "advfirewall",
            "firewall",
            "delete",
            "rule",
            "name=NemesisBot RPC",
        ])
        .output()?;
    if tcp_result.status.success() {
        println!("  TCP rule removed: NemesisBot RPC");
    } else {
        println!("  TCP rule not found or already removed");
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn firewall_add_rules(udp_port: u16, tcp_port: u16) -> Result<()> {
    let ufw_exists = std::process::Command::new("which")
        .arg("ufw")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);

    if ufw_exists {
        let udp_result = std::process::Command::new("ufw")
            .args(["allow", &format!("{}/udp", udp_port)])
            .output()?;
        if udp_result.status.success() {
            println!("  UFW UDP rule added: port {}", udp_port);
        } else {
            anyhow::bail!(
                "UFW UDP failed: {}",
                nemesis_utils::child_decode::decode_child_output(&udp_result.stderr)
            );
        }
        let tcp_result = std::process::Command::new("ufw")
            .args(["allow", &format!("{}/tcp", tcp_port)])
            .output()?;
        if tcp_result.status.success() {
            println!("  UFW TCP rule added: port {}", tcp_port);
        } else {
            anyhow::bail!(
                "UFW TCP failed: {}",
                nemesis_utils::child_decode::decode_child_output(&tcp_result.stderr)
            );
        }
    } else {
        let udp_result = std::process::Command::new("iptables")
            .args([
                "-I",
                "INPUT",
                "-p",
                "udp",
                "--dport",
                &udp_port.to_string(),
                "-j",
                "ACCEPT",
            ])
            .output()?;
        if !udp_result.status.success() {
            anyhow::bail!(
                "iptables UDP failed: {}",
                nemesis_utils::child_decode::decode_child_output(&udp_result.stderr)
            );
        }
        println!("  iptables UDP rule added: port {}", udp_port);

        let tcp_result = std::process::Command::new("iptables")
            .args([
                "-I",
                "INPUT",
                "-p",
                "tcp",
                "--dport",
                &tcp_port.to_string(),
                "-j",
                "ACCEPT",
            ])
            .output()?;
        if !tcp_result.status.success() {
            anyhow::bail!(
                "iptables TCP failed: {}",
                nemesis_utils::child_decode::decode_child_output(&tcp_result.stderr)
            );
        }
        println!("  iptables TCP rule added: port {}", tcp_port);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn firewall_remove_rules(udp_port: u16, tcp_port: u16) -> Result<()> {
    let ufw_exists = std::process::Command::new("which")
        .arg("ufw")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);

    if ufw_exists {
        let udp_result = std::process::Command::new("ufw")
            .args(["delete", "allow", &format!("{}/udp", udp_port)])
            .output()?;
        if udp_result.status.success() {
            println!("  UFW UDP rule removed: port {}", udp_port);
        } else {
            // 删除失败不谎报 removed（BUG-20261116-031：原实现 `let _ =`
            // 吞结果后无条件打印 removed——非 root 跑 disable 时规则残留
            // 却报成功）。非零含幂等场景（规则本不存在），stderr 带现场。
            println!(
                "  UFW UDP rule not removed (rule may not exist, or root required): {}",
                nemesis_utils::child_decode::decode_child_output(&udp_result.stderr).trim()
            );
        }
        let tcp_result = std::process::Command::new("ufw")
            .args(["delete", "allow", &format!("{}/tcp", tcp_port)])
            .output()?;
        if tcp_result.status.success() {
            println!("  UFW TCP rule removed: port {}", tcp_port);
        } else {
            println!(
                "  UFW TCP rule not removed (rule may not exist, or root required): {}",
                nemesis_utils::child_decode::decode_child_output(&tcp_result.stderr).trim()
            );
        }
    } else {
        let udp_result = std::process::Command::new("iptables")
            .args([
                "-D",
                "INPUT",
                "-p",
                "udp",
                "--dport",
                &udp_port.to_string(),
                "-j",
                "ACCEPT",
            ])
            .output()?;
        if udp_result.status.success() {
            println!("  iptables UDP rule removed: port {}", udp_port);
        } else {
            println!(
                "  iptables UDP rule not removed (rule may not exist, or root required): {}",
                nemesis_utils::child_decode::decode_child_output(&udp_result.stderr).trim()
            );
        }
        let tcp_result = std::process::Command::new("iptables")
            .args([
                "-D",
                "INPUT",
                "-p",
                "tcp",
                "--dport",
                &tcp_port.to_string(),
                "-j",
                "ACCEPT",
            ])
            .output()?;
        if tcp_result.status.success() {
            println!("  iptables TCP rule removed: port {}", tcp_port);
        } else {
            println!(
                "  iptables TCP rule not removed (rule may not exist, or root required): {}",
                nemesis_utils::child_decode::decode_child_output(&tcp_result.stderr).trim()
            );
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn firewall_add_rules(_udp_port: u16, _tcp_port: u16) -> Result<()> {
    println!("  macOS pf 通常不阻止局域网流量，无需手动添加规则。");
    println!("  如需配置，请编辑 /etc/pf.conf");
    Ok(())
}

#[cfg(target_os = "macos")]
fn firewall_remove_rules(_udp_port: u16, _tcp_port: u16) -> Result<()> {
    println!("  macOS 不需要移除规则。");
    Ok(())
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
fn firewall_add_rules(_udp_port: u16, _tcp_port: u16) -> Result<()> {
    anyhow::bail!("当前平台不支持防火墙规则管理");
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
fn firewall_remove_rules(_udp_port: u16, _tcp_port: u16) -> Result<()> {
    anyhow::bail!("当前平台不支持防火墙规则管理");
}

/// run_node 的有效广播间隔决策表（BUG-20261114-021 单一裁决点）：
/// 显式 flag 优先，缺省回落 config.cluster.json 的 broadcast_interval；
/// 0 一律钳到 1（tokio `interval(Duration::ZERO)` 构造期 panic——gateway
/// 装载臂 `cluster_init.rs` 同款 `.max(1)` 钳制，两臂语义对齐）。
fn effective_broadcast_interval(flag: Option<u64>, config_value: u64) -> u64 {
    // 上界钳制（BUG-20261116-001）：sync loop interval() 巨值防护
    // （CLI flag 与 config 双入口同闸）。
    crate::common::bounded_tick_interval_secs(flag.unwrap_or(config_value), 1)
}

/// Start a lightweight cluster node with UDP discovery and RPC server, no LLM.
async fn run_node(
    home: &Path,
    udp_port_override: Option<u16>,
    rpc_port_override: Option<u16>,
    name_override: Option<String>,
    broadcast_interval_override: Option<u64>,
) -> Result<()> {
    // 检查 config.cluster.json 是否存在（确保已 onboard）
    let cluster_cfg_path = common::cluster_config_path(home);
    if !cluster_cfg_path.exists() {
        anyhow::bail!(
            "Cluster not initialized. Run 'nemesisbot cluster init' first.\n  Missing: {}",
            cluster_cfg_path.display()
        );
    }
    // Load cluster app config (system params: port/rpc_port/...)
    let cluster_app_cfg = nemesis_cluster::config_loader::load_app_config(&home.join("workspace"));
    let udp_port = udp_port_override.unwrap_or(cluster_app_cfg.port);
    let rpc_port = rpc_port_override.unwrap_or(cluster_app_cfg.rpc_port);
    // 有效广播间隔（BUG-20261114-021）：显式 flag 优先，缺省回落 config——
    // 旧实现 flag 只进 println、config 完全不读，cluster 实际跑
    // DEFAULT_BROADCAST_INTERVAL(30s)，打印/默认/实际三方矛盾；0 钳 1
    // （tokio interval 构造 0 时长 panic，gateway 装载臂同款钳制）。
    let broadcast_interval_secs = effective_broadcast_interval(
        broadcast_interval_override,
        cluster_app_cfg.broadcast_interval,
    );

    // Init logger
    let cfg_path = common::config_path(home);
    let _ = common::init_logger_from_config(&cfg_path, &[]);

    println!("Cluster Node (lightweight)");
    println!("==========================");
    println!("  UDP Port:   {}", udp_port);
    println!("  RPC Port:   {}", rpc_port);
    println!("  Broadcast:  every {}s", broadcast_interval_secs);
    println!();

    // Build ClusterConfig — node_id 留空，with_workspace() 会从 peers.toml 加载真实身份；
    // node_name 留空走自动解析链（--name override 仍最高）
    let cluster_config = nemesis_cluster::types::ClusterConfig {
        node_id: String::new(),
        bind_address: format!("0.0.0.0:{}", rpc_port),
        peers: vec![],
        node_name: String::new(),
    };
    let mut cluster =
        nemesis_cluster::cluster::Cluster::with_workspace(cluster_config, home.join("workspace"));
    cluster.set_ports(udp_port, rpc_port);
    if let Some(name) = name_override {
        cluster.set_node_name(&name);
    }
    cluster.set_node_type("node");
    // A1 运行时硬化批：announce 携带本节点构建号（与 gateway 装载同源）。
    cluster.set_build_hash(crate::common::VERSION_INFO.git_commit);
    // BUG-20261114-021：广播间隔实际应用——旧实现从未调用本 setter，
    // node 恒跑 30s 常量而打印用户值（UAT/config 的 3s 期望被静默落空）。
    cluster.set_broadcast_interval(std::time::Duration::from_secs(broadcast_interval_secs));

    // Load static peers from peers.toml
    let peers_path = common::cluster_dir(home).join("peers.toml");
    if peers_path.exists()
        && let Ok(content) = std::fs::read_to_string(&peers_path)
        && let Ok(doc) = content.parse::<toml::Value>()
        && let Some(peers_table) = doc.get("peers").and_then(|v| v.as_table())
    {
        for (key, val) in peers_table {
            // 同款（与 gateway 装载器一致）：表键=字面 peer_id，不做有损
            // sanitize 替换——系统写盘（pair/占位升级）落的是字面键。
            let peer_id = key.clone();
            let addr = val.get("address").and_then(|v| v.as_str()).unwrap_or("");
            let name = val.get("name").and_then(|v| v.as_str()).unwrap_or(&peer_id);
            let role = val.get("role").and_then(|v| v.as_str()).unwrap_or("worker");
            let cat = val
                .get("category")
                .and_then(|v| v.as_str())
                .unwrap_or("general");
            // 静态声明职能/档位（BUG-20261207-032 同族：PeerConfig schema
            // 明言 [peers.X] 手工声明走这两个键，此前 CLI 装载器不读）。
            // 形态同 gateway 装载器：trim + 滤空；非法 slug 由 matcher
            // 精确匹配天然不命中（不另设校验闸）。
            let professions: Vec<String> = val
                .get("professions")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            let tier = val
                .get("tier")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            if addr.is_empty() {
                continue;
            }
            // RPC 端口：显式 `rpc_port` 字段优先（pair/占位升级实测值），
            // 回落 udp+10000 约定——与 gateway 装载器同源（resolve_peer_rpc_port）。
            let (host, up) = parse_host_port(addr);
            let rp = nemesis_cluster::cluster_config::resolve_peer_rpc_port(val, up);
            let addresses = if host.is_empty() { vec![] } else { vec![host] };
            info!(
                "[Node] Loading static peer: {} ({}) addr={} rpc_port={}",
                name, peer_id, addr, rp
            );
            cluster.handle_discovered_node_ex(
                &peer_id,
                name,
                addresses,
                rp,
                role,
                cat,
                vec![],
                vec![],
                "unknown",
                professions,
                tier,
                Vec::new(),
                None,
                None,
                None,
                None,
                None,
                "",
            );
        }
    }

    // Create and set RPC server (before start)
    let rpc_server_config = nemesis_cluster::rpc::server::RpcServerConfig {
        bind_address: format!("0.0.0.0:{}", rpc_port),
        ..Default::default()
    };
    cluster.set_rpc_server(Arc::new(nemesis_cluster::rpc::server::RpcServer::new(
        rpc_server_config,
    )));

    // Start cluster (registers local node, creates RPC client, starts sync/recovery loops)
    cluster.start();

    // 节点身份由 with_workspace() 从 peers.toml [node] 段加载，cluster.node_id() 返回真值
    let node_id = cluster.node_id().to_string();
    let node_name = cluster.node_name();
    println!("  Node ID:    {}", node_id);
    println!("  Name:       {}", node_name);
    info!(
        "[Node] Cluster started (node_id={}, name={}, udp={}, rpc={})",
        node_id, node_name, udp_port, rpc_port
    );

    // Register basic RPC handlers (ping, get_info, get_capabilities)
    if let Err(e) = cluster.register_basic_handlers() {
        warn!("[Node] Failed to register basic RPC handlers: {}", e);
    }

    // Start RPC server
    // P0 vault fail-closed（BUG-20261102-297 扩展）：token 引用解析失败**或**
    // 为空 → 拒绝 bind（宁可没有 RPC，不可无认证 RPC）。`cluster node` 整体
    // 退出，让运维当场看到错误。空 token 不看旗标（旗标带 enabled 闸——
    // 子系统关着不置位），node 子命令是显式起 B 端 worker，直接查真值。
    if cluster.rpc_auth_unavailable() {
        if cluster.rpc_reference_broken() {
            anyhow::bail!(
                "Cluster RPC auth token 引用解析失败 —— fail-closed：RPC 服务拒绝启动（请修复引用或运行 `nemesisbot vault set <alias>` 后重试）"
            );
        } else {
            anyhow::bail!(
                "Cluster RPC auth token 为空 —— fail-closed：RPC 服务拒绝启动（无认证 RPC = 局域网任意主机可驱动本节点 agent）。请运行 `nemesisbot cluster token generate --save`（或重跑 `nemesisbot cluster enable`）后重试"
            );
        }
    }
    if cluster_app_cfg.token.trim().is_empty() {
        anyhow::bail!(
            "Cluster RPC auth token 为空 —— fail-closed：RPC 服务拒绝启动（无认证 RPC = 局域网任意主机可驱动本节点 agent）。请运行 `nemesisbot cluster token generate --save`（或重跑 `nemesisbot cluster enable`）后重试"
        );
    }
    let rpc_server_ref = cluster.rpc_server().expect("rpc_server just set").clone();
    if let Err(e) = rpc_server_ref.start().await {
        anyhow::bail!("RPC server error on port {}: {}", rpc_port, e);
    }
    info!("[Node] RPC server started on port {}", rpc_port);
    println!("  RPC server started on 0.0.0.0:{}", rpc_port);

    // Start UDP Discovery (managed by Cluster)
    let cluster_arc: Arc<nemesis_cluster::cluster::Cluster> = Arc::new(cluster);
    // 自根弱引用安装（ping 探针身份回传链路，同 gateway 装配点）
    cluster_arc.install_self_weak();
    cluster_arc.start_discovery(cluster_arc.clone());
    info!("[Node] UDP discovery started on port {}", udp_port);
    println!("  UDP discovery started on port {}", udp_port);

    println!();
    println!("  Waiting for peers... (Ctrl+C to stop)");
    println!();

    // Real-time peer display loop
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    let mut last_count: usize = 0;
    loop {
        tokio::select! {
            _ = tick.tick() => {
                let peers = cluster_arc.get_online_peers();
                let count = peers.len();
                if count != last_count {
                    let now = Local::now().format("%H:%M:%S");
                    println!("[{}] Peers changed: {} -> {} online", now, last_count, count);
                    for p in &peers {
                        let ntype = if p.node_type.is_empty() { "unknown" } else { &p.node_type };
                        let caps = if p.capabilities.is_empty() {
                            "none".to_string()
                        } else {
                            p.capabilities.join(", ")
                        };
                        println!("  - {} ({}) addr={} type={} caps=[{}]",
                            p.base.name, p.base.id, p.base.address, ntype, caps);
                    }
                    println!();
                    last_count = count;
                }
            }
            _ = tokio::signal::ctrl_c() => {
                println!("\n  Stopping cluster node...");
                info!("[Node] Shutdown signal received");
                break;
            }
        }
    }
    Ok(())
}

fn parse_host_port(addr: &str) -> (String, u16) {
    let parts: Vec<&str> = addr.rsplitn(2, ':').collect();
    if parts.len() == 2 {
        (parts[1].to_string(), parts[0].parse().unwrap_or(0))
    } else {
        (addr.to_string(), 0)
    }
}

fn update_cluster_config(
    home: &std::path::Path,
    key: &str,
    value: impl Into<serde_json::Value>,
) -> Result<()> {
    let cfg_path = common::cluster_config_path(home);
    if !cfg_path.exists() {
        anyhow::bail!("Cluster not initialized. Run 'nemesisbot cluster init' first.");
    }
    let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
    let mut cfg: serde_json::Value = serde_json::from_str(&data)?;
    if let Some(obj) = cfg.as_object_mut() {
        obj.insert(key.to_string(), value.into());
        // REL-002：统一原子写入（config.cluster.json 含 token）。
        nemesis_utils::write_file_atomic(
            &cfg_path.to_string_lossy(),
            serde_json::to_string_pretty(&cfg)
                .unwrap_or_default()
                .as_bytes(),
            0o600,
        )
        .map_err(anyhow::Error::msg)?;
    }
    Ok(())
}

/// Update the master cluster switch in the main config.json.
/// Creates the "cluster" section if it doesn't exist.
fn update_main_config_cluster(home: &std::path::Path, enabled: bool) -> Result<()> {
    let cfg_path = common::config_path(home);
    if !cfg_path.exists() {
        return Ok(());
    }
    let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
    let mut cfg: serde_json::Value = serde_json::from_str(&data)?;
    if let Some(obj) = cfg.as_object_mut() {
        obj.insert(
            "cluster".to_string(),
            serde_json::json!({ "enabled": enabled }),
        );
        // REL-002：统一原子写入（config.cluster.json 含 token）。
        nemesis_utils::write_file_atomic(
            &cfg_path.to_string_lossy(),
            serde_json::to_string_pretty(&cfg)
                .unwrap_or_default()
                .as_bytes(),
            0o600,
        )
        .map_err(anyhow::Error::msg)?;
    }
    Ok(())
}

/// 读子系统旗标（config.cluster.json 的 `key` 布尔值）；文件/键缺失返回
/// `None`（由调用方决定缺省语义：enable 视 false、disable 视 true）。
fn cluster_flag(home: &std::path::Path, key: &str) -> Option<bool> {
    let cfg_path = common::cluster_config_path(home);
    let data = nemesis_utils::fsutil::read_config_string(&cfg_path).ok()?;
    let cfg: serde_json::Value = serde_json::from_str(&data).ok()?;
    cfg.get(key).and_then(|v| v.as_bool())
}

/// 读 config.cluster.json 的 token 原文（可能为 vault:/env: 引用，调用方
/// 只判空不解析）。文件缺失/解析失败/键缺失一律按空串处理——与运行时
/// `unwrap_or("")` 的空 = 无鉴权语义一致。
fn read_cluster_token(home: &std::path::Path) -> String {
    let cfg_path = common::cluster_config_path(home);
    nemesis_utils::fsutil::read_config_string(&cfg_path)
        .ok()
        .and_then(|data| serde_json::from_str::<serde_json::Value>(&data).ok())
        .and_then(|cfg| cfg.get("token").and_then(|t| t.as_str()).map(String::from))
        .unwrap_or_default()
}

/// token 空则生成 32 字节 CSPRNG token 并写回 config.cluster.json，
/// 返回 `Some(新 token)`；非空不动配置返回 `None`。文件缺失 = 未 init，
/// `update_cluster_config` 的 "not initialized" 错误照常上抛。
fn ensure_cluster_token(home: &std::path::Path) -> Result<Option<String>> {
    if read_cluster_token(home).is_empty() {
        let token = generate_token(32).map_err(|e| anyhow::anyhow!(e))?;
        update_cluster_config(home, "token", token.clone())?;
        Ok(Some(token))
    } else {
        Ok(None)
    }
}

/// 读主开关（config.json 的 `cluster.enabled`）；文件/键缺失返回 `None`。
fn main_cluster_flag(home: &std::path::Path) -> Option<bool> {
    let cfg_path = common::config_path(home);
    let data = nemesis_utils::fsutil::read_config_string(&cfg_path).ok()?;
    let cfg: serde_json::Value = serde_json::from_str(&data).ok()?;
    cfg.get("cluster")
        .and_then(|c| c.get("enabled"))
        .and_then(|v| v.as_bool())
}

/// Generate a cryptographically secure random standard base64 token of the given byte length.
///
/// RNG 失败 = **hard-fail 上抛**（无兜底）：旧版回落 uuid 有两重坏——uuid v4
/// 拉的是同一 OS 随机源（getrandom 刚失败它也会炸）且 16 字节填充对
/// 32 字节 token 留 16 字节零段（可预测半截密钥）。随机源不可用时诚实地
/// 拒绝生成弱凭据，由调用方上抛为命令错误。
fn generate_token(byte_len: usize) -> Result<String, String> {
    let mut bytes = vec![0u8; byte_len];
    // Use getrandom for cryptographically secure randomness
    getrandom::getrandom(&mut bytes)
        .map_err(|e| format!("系统随机源不可用（getrandom 失败: {e}），拒绝生成弱 token"))?;
    Ok(base64_encode(&bytes))
}

/// Simple standard base64 encoding with padding (to match Go's base64.StdEncoding).
fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    let mut i = 0;
    while i + 3 <= data.len() {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8) | (data[i + 2] as u32);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push(TABLE[(n & 0x3F) as usize] as char);
        i += 3;
    }
    if data.len() - i == 2 {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push('=');
    } else if data.len() - i == 1 {
        let n = (data[i] as u32) << 16;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push_str("==");
    }
    out
}

/// Mask a token showing first 4 and last 4 chars with **** in between.
fn mask_token(token: &str) -> String {
    if token.len() <= 8 {
        return "****".to_string();
    }
    let end = nemesis_types::utils::floor_char_boundary(token, 4);
    let start = nemesis_types::utils::ceil_char_boundary(token, token.len() - 4);
    format!("{}****{}", &token[..end], &token[start..])
}

/// BUG-20261221-030：peers 开关操作错误二分——NotFound=实体未命中（无状态
/// 变更，保持提示+退码 0）；Hard=文件完整性/写回失败（操作已尝试，退码非 0）。
#[derive(Debug)]
enum PeerOpError {
    NotFound(String),
    Hard(String),
}

/// Enable or disable a specific peer in peers.toml using proper TOML parsing.
///
/// Uses the `toml` crate to parse the TOML document, locates the peer section
/// by address, and sets the `enabled` field accordingly. This avoids naive
/// string replacement which could modify the wrong entry.
///
/// # Arguments
/// * `toml_content` - The current contents of peers.toml
/// * `addr` - The peer address to modify (e.g. "192.168.1.10:11949")
/// * `enabled` - Whether to enable (true) or disable (false) the peer
///
/// # Returns
/// The modified TOML content, or a [`PeerOpError`] distinguishing entity-miss
/// (NotFound) from file-integrity failures (Hard).
fn enable_peer_in_toml(
    toml_content: &str,
    addr: &str,
    enabled: bool,
) -> Result<String, PeerOpError> {
    let mut doc: toml::Value = toml_content
        .parse::<toml::Value>()
        .map_err(|e| PeerOpError::Hard(format!("Failed to parse peers.toml: {}", e)))?;

    // Navigate to [peers] section
    let peers = doc
        .as_table_mut()
        .and_then(|t| t.get_mut("peers"))
        .and_then(|v| v.as_table_mut())
        .ok_or_else(|| PeerOpError::Hard("No [peers] section found in peers.toml".to_string()))?;

    // Search for the peer with matching address.
    // The peer key is the sanitized address (dots, colons, hyphens → underscores).
    let key_safe = addr.replace(['.', ':', '-'], "_");

    // Try the sanitized key first, then fall back to scanning all peers for matching address.
    let target_key = if peers.contains_key(&key_safe) {
        key_safe.clone()
    } else {
        // Scan all peer entries for one whose address matches
        let mut found = None;
        for (key, val) in peers.iter() {
            if let Some(peer_table) = val.as_table()
                && let Some(peer_addr) = peer_table.get("address").and_then(|v| v.as_str())
                && peer_addr == addr
            {
                found = Some(key.clone());
                break;
            }
        }
        found.ok_or_else(|| {
            PeerOpError::NotFound(format!("Peer {} not found in peers.toml", addr))
        })?
    };

    // Set the enabled field on the found peer
    if let Some(peer_table) = peers.get_mut(&target_key).and_then(|v| v.as_table_mut()) {
        peer_table.insert("enabled".to_string(), toml::Value::Boolean(enabled));
    }

    // Serialize back to TOML, preserving human-readable formatting
    toml::to_string_pretty(&doc)
        .map_err(|e| PeerOpError::Hard(format!("Failed to serialize peers.toml: {}", e)))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod cov_tests;

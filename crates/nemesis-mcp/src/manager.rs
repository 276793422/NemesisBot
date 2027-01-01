//! MCP Manager — centralized MCP server configuration and tool discovery.
//!
//! Manages the MCP config file (`config.mcp.json`), provides CRUD operations
//! for server entries, discovers tools from MCP servers, and supports
//! hot-reload via content comparison.

use std::path::PathBuf;
use std::sync::Arc;

use nemesis_config::McpConfig;
use tracing::{info, warn};

use crate::adapter::{self, Tool};
use crate::client::{Client, ElicitationHandler, McpClient};
use crate::http_transport::{HttpTransport, sanitize_url_for_log};
use crate::stdio_transport::StdioTransport;
use crate::tasks::{FileTaskJournal, TaskJournal};
use crate::types::{McpTool, Resource, ServerConfig, ServerInfo};

// ---------------------------------------------------------------------------
// McpManager
// ---------------------------------------------------------------------------

/// Centralized manager for MCP server configuration and tool discovery.
///
/// Reads/writes `config.mcp.json`, discovers tools from MCP servers,
/// and supports automatic hot-reload via file content comparison
/// （内容比对不赌钟，同族收编：mtime 等值判定在 Windows
/// 毫秒级粒度下漏检同刻改写，Dashboard `save_mcp_config` 直写落盘与热更
/// 检查撞同刻 → 配置静默永久陈旧）。
///
/// 单一真相源收敛：私有 `McpFileConfig`（与 nemesis-config 的
/// `McpConfig` 字段分叉的同族重复定义）已删除，配置层直接复用
/// [`McpConfig`]——与 Dashboard/CLI 解析同一类型，宽容反序列化统一生效。
pub struct McpManager {
    config_path: PathBuf,
    config: McpConfig,
    /// 上次记账的盘上文本（read_config_string 同源剥 BOM；None = 确认缺席
    /// 或装载失败未记账）。记账真相源 = `load_config` 实际消费的内容
    /// （BUG-20261229-002：外层探测读可能瞬时失败折叠成 None，把外层结果
    /// 落账会在真删除后 None==None 漏检——删除态对账失明复活）。
    last_content: Option<String>,
    /// per-agent 浏览器 profile 显式覆盖（gateway
    /// agent loop 装配时注入；None = 连接时回落进程 env——执行体子进程
    /// 上下文/共享形态零变化）。`discover_tools` 是单一消费点（启动全量
    /// 挂载与热重载补挂都经它，manager 实例贯穿两者）。
    browser_profile: Option<String>,
    /// 图像落盘槽（Phase 5 F1）。`discover_tools` / `refresh_tools` 两个
    /// 消费点（逐适配器注入——同连接刷新重建的适配器同样带槽，刷新不
    /// 回退旧占位）——MCP server 返回 image content 时经槽落盘，
    /// `[Image saved: <path>]` 注记替代旧占位。None = 旧行为（启动默认，
    /// 装配方显式 set 才启用）。
    image_sink: Option<crate::adapter::McpImageSink>,
    /// 子进程 cwd 锚点（BUG-20261123-037：gateway agent loop 装配注入
    /// workspace 根；None = 继承进程 cwd 旧行为）。`discover_tools` 是
    /// 单一消费点——stdio server 的相对路径命令随 gateway 部署形态
    /// （终端/托盘自启/任务计划的进程 cwd）漂移的根修。
    working_dir: Option<PathBuf>,
    /// MCP Tasks 任务日志目录（B63；gateway 装配注入
    /// `<workspace>/logs/mcp_tasks`；None = 任务句柄不落盘——崩溃后无从
    /// 续轮询，CLI 直连/测试形态）。`discover_tools` 是单一消费点：
    /// server 条目 `tasks` 显式 opt-in 且本槽在场时，具体 client 装箱前
    /// 注入 `FileTaskJournal`；挂载成功后分离 sweep 恢复 pending 任务。
    task_journal_root: Option<PathBuf>,
    /// MCP elicitation 宿主回调（B68 经典实时面 + B63 任务 input_required
    /// 面；gateway 装配注入问题卡桥接）。`discover_tools` 是单一消费点：
    /// 具体 client 装箱前注入——`elicitation` 能力声明只在握手时决定
    /// （handler 在场才向 server 声明），因此必须在 `initialize` 之前。
    /// None = 经典实时 elicitation 回落传输默认处置（-32601），任务
    /// input_required 无人应答（等待时钟不暂停，按预算/轮次照常收口）。
    elicitation_handler: Option<Arc<dyn ElicitationHandler>>,
    /// server 名 → ack 时序列化配置指纹（BUG-20261217-019）。ack 语义：
    /// 该 server 的工具已成功挂载时刻的定义快照；热重载对账单一真相源
    /// （ghost = ack 在册但配置缺席；changed = 同名但指纹漂移）。
    /// 存序列化原值不做哈希——server 数量级小，原值比对即够，省碰撞面。
    acked_servers: std::collections::HashMap<String, String>,
    /// server 名 → 挂载 client 的工具目录陈旧旗标（B70）。`discover_tools`
    /// 单一记账点（与浏览器 profile/cwd 锚同款「装配期注入、discover 单点
    /// 消费」家族纪律）：每个挂载 client 构造后记录其
    /// [`crate::client::Client::tools_stale_flag`] Arc——client 三触发
    /// （reinitialize 成功 / list_changed 通知 / unknown-tool 错误）置位，
    /// agent loop 的 check_mcp_reload 每轮经 [`Self::take_runtime_stale_servers`]
    /// 取走消费（swap false → 该 server 目录刷新，见 [`Self::refresh_tools`]）。
    /// 条目只在**发现成功**后登记 = 恒指向在册工具所持的 client；刷新失败
    /// 登记表不动（在册旧 client 的信号仍对得上号）。同连接刷新沿用同一
    /// client，条目不变；[`Self::release_server`]（配置删除/变更/关闭）
    /// 随工具摘除一并遗忘条目——旧 client 的残留置位不污染下一轮对账。
    /// 内层 Mutex：discover_tools 以 `&self` 运行（调用方外层锁序
    /// mgr → tools，内层短临界区无重入面）。
    runtime_stale_flags:
        std::sync::Mutex<std::collections::HashMap<String, Arc<std::sync::atomic::AtomicBool>>>,
    /// server 名 → 在册工具适配器共享的 client 句柄（B70 同连接刷新）。
    /// 不变量：**有在册适配器持连接的 server 才有条目**——`discover_tools`
    /// 发现成功且目录非空时登记（零工具 = 无适配器持连接，不登记，与旧
    /// 行为一致：零工具 server 的连接随发现结束即释放）；
    /// [`Self::refresh_tools`] 对在册连接原地重拉目录重建适配器（与在册
    /// 工具同一句柄——不重连、不重启 server 进程；重拉为空同步摘条目）；
    /// [`Self::release_server`] 摘条目 = 释放连接。内层 Mutex 同上。
    mounted_clients: std::sync::Mutex<std::collections::HashMap<String, adapter::SharedClient>>,
}

impl McpManager {
    /// Create a new manager bound to the given config file path.
    ///
    /// Loads the config if the file exists; otherwise starts with empty defaults.
    pub fn new(config_path: PathBuf) -> Self {
        let mut mgr = Self {
            config_path,
            config: McpConfig::default(),
            last_content: None,
            browser_profile: None,
            image_sink: None,
            working_dir: None,
            task_journal_root: None,
            elicitation_handler: None,
            acked_servers: std::collections::HashMap::new(),
            runtime_stale_flags: std::sync::Mutex::new(std::collections::HashMap::new()),
            mounted_clients: std::sync::Mutex::new(std::collections::HashMap::new()),
        };
        match mgr.load_config() {
            Ok(consumed) => mgr.last_content = consumed,
            Err(e) => {
                warn!("[McpManager] Failed to load config on init: {}", e);
                mgr.last_content = Self::read_config_text(&mgr.config_path);
            }
        }
        mgr
    }

    /// 设置 per-agent 浏览器 profile（须在 `discover_tools` 之前调用；
    /// None = 清除回落 env 语义）。
    pub fn set_browser_profile(&mut self, profile: Option<String>) {
        self.browser_profile = profile;
    }

    /// 当前生效的 per-agent 浏览器 profile（可观测面）。
    pub fn browser_profile(&self) -> Option<&str> {
        self.browser_profile.as_deref()
    }

    /// 设置子进程 cwd 锚点（BUG-20261123-037；须在 `discover_tools` 之前
    /// 调用，与 browser profile 同时序约定；None = 继承进程 cwd 旧行为）。
    pub fn set_working_dir(&mut self, working_dir: Option<PathBuf>) {
        self.working_dir = working_dir;
    }

    /// 当前生效的子进程 cwd 锚点（可观测面）。
    pub fn working_dir(&self) -> Option<&std::path::Path> {
        self.working_dir.as_deref()
    }

    /// 设置图像落盘槽（Phase 5 F1；须在 `discover_tools` 之前调用，
    /// 与 browser profile 同时序约定；None = 旧占位行为）。
    pub fn set_image_sink(&mut self, sink: Option<crate::adapter::McpImageSink>) {
        self.image_sink = sink;
    }

    /// 当前生效的图像落盘槽（可观测面）。
    pub fn image_sink(&self) -> Option<&crate::adapter::McpImageSink> {
        self.image_sink.as_ref()
    }

    /// 设置 MCP Tasks 任务日志目录（B63；须在 `discover_tools` 之前调用，
    /// 与 browser profile 同时序约定；None = 任务句柄不落盘旧行为）。
    /// 每个 opt-in server 的 client 各持一份 `FileTaskJournal`
    /// （`<root>/<sanitize(server)>.jsonl`）。
    pub fn set_task_journal_root(&mut self, root: Option<PathBuf>) {
        self.task_journal_root = root;
    }

    /// 当前生效的 MCP Tasks 任务日志目录（可观测面）。
    pub fn task_journal_root(&self) -> Option<&std::path::Path> {
        self.task_journal_root.as_deref()
    }

    /// 设置 MCP elicitation 宿主回调（B68/B63；须在 `discover_tools` 之前
    /// 调用——能力声明只在握手时决定；None = 经典实时面回落传输默认
    /// 处置 -32601）。
    pub fn set_elicitation_handler(&mut self, handler: Option<Arc<dyn ElicitationHandler>>) {
        self.elicitation_handler = handler;
    }

    /// 当前生效的 elicitation 宿主回调（可观测面）。
    pub fn elicitation_handler(&self) -> Option<&Arc<dyn ElicitationHandler>> {
        self.elicitation_handler.as_ref()
    }

    // -----------------------------------------------------------------------
    // Config I/O
    // -----------------------------------------------------------------------

    /// Load config from disk. Returns `Ok(consumed)` where `consumed` is the
    /// text actually parsed（或 None = 文件确认缺席，内存已重置为空配置）。
    /// 该返回值就是 `last_content` 记账的真相源（BUG-20261229-002）。
    pub fn load_config(&mut self) -> Result<Option<String>, String> {
        let data = match nemesis_utils::fsutil::read_config_string_retry(&self.config_path) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // BUG-20261221-033：文件被删除（而非清空 servers）= 配置真相为空，
                // 内存态必须同步清空。否则 check_config_changed 落账 None 后
                // stale_servers/find_new_servers 拿陈旧 self.config 对账双空——
                // 「Config file changed, reloaded」日志照打，但 ghost 工具与
                // 孤儿 stdio 子进程永不收敛（热重载对账对删除形态结构性失明）。
                // 启动臂（new）本就自 default 起步，行为不变；只修正热重载臂
                // 的陈旧滞留。
                // BUG-20261229-002：缺席判定改由读探测 NotFound 确认（单发读
                // 退避重试），不再前置 `exists()` stat——stat 瞬时失败会把在盘
                // 文件误判缺席、误清内存配置（对账把已挂载 server 全判 ghost
                // 的全量拆挂-重挂风暴）。
                self.config = McpConfig::default();
                return Ok(None);
            }
            Err(e) => return Err(format!("Failed to read MCP config: {}", e)),
        };
        self.config = serde_json::from_str(&data)
            .map_err(|e| format!("Failed to parse MCP config: {}", e))?;
        // 缺陷 17：sanitize 前缀碰撞可观测（加载面单一 warn 点，
        // 启动 + 热重载都经此处）。挂载语义：热重载只挂首个（其余被
        // find_new_servers 静默过滤），启动全量挂载但工具键后到者覆盖。
        for (prefix, names) in crate::adapter::sanitize_prefix_collisions(
            self.config.servers.iter().map(|s| s.name.as_str()),
        ) {
            warn!(
                "[McpManager] Server names {} collide on tool prefix '{}' — hot-reload mounts only the first, startup mount overwrites tool keys; rename one (config: {})",
                names.join(", "),
                prefix,
                self.config_path.display()
            );
        }
        Ok(Some(data))
    }

    /// Save current config to disk.
    ///
    /// 写路径收编到 `nemesis_config::save_mcp_config`
    /// （write_file_atomic 原子写，与 Dashboard/CLI 写同一实现）；此前本地手搓
    /// tmp+rename 无 sync/cleanup，与同文件 web 写路径漂移（同族 BUG-45 形态）。
    /// 错误保留 "Failed to write MCP config" 前缀（Windows 钉住依赖）。
    pub fn save_config(&self) -> Result<(), String> {
        nemesis_config::save_mcp_config(&self.config_path, &self.config)
            .map_err(|e| format!("Failed to write MCP config: {}", e))
    }

    // -----------------------------------------------------------------------
    // Queries
    // -----------------------------------------------------------------------

    /// Whether MCP is enabled.
    pub fn is_enabled(&self) -> bool {
        self.config.enabled
    }

    /// Return the config file path.
    pub fn config_path(&self) -> &PathBuf {
        &self.config_path
    }

    /// List all configured servers.
    pub fn list_servers(&self) -> &[ServerConfig] {
        &self.config.servers
    }

    /// Find a server by name.
    pub fn get_server(&self, name: &str) -> Option<&ServerConfig> {
        self.config.servers.iter().find(|s| s.name == name)
    }

    // -----------------------------------------------------------------------
    // CRUD
    // -----------------------------------------------------------------------

    /// Add a new server. Returns Err if a server with the same name exists.
    pub fn add_server(&mut self, config: ServerConfig) -> Result<(), String> {
        // 写串行锁：config.mcp.json 的生产写者（web handlers::mcp 的
        // update_mcp_config）持同把 config_write_lock——本 CRUD 虽当前无
        // 生产接线（横扫六期记档的死码地雷），锁取在函数内使任何未来
        // 接线者结构性安全（横扫六期）。
        let _cfg_serial = nemesis_config::config_write_lock();
        if self.config.servers.iter().any(|s| s.name == config.name) {
            return Err(format!("Server '{}' already exists", config.name));
        }
        self.config.servers.push(config);
        self.config.enabled = true;
        self.save_config()?;
        self.sync_last_content();
        Ok(())
    }

    /// Remove a server by name. Returns true if a server was removed.
    pub fn remove_server(&mut self, name: &str) -> Result<bool, String> {
        // 同 add_server：与 web 写家族同锁（横扫六期）。
        let _cfg_serial = nemesis_config::config_write_lock();
        let before = self.config.servers.len();
        self.config.servers.retain(|s| s.name != name);
        let removed = self.config.servers.len() < before;
        if removed {
            self.save_config()?;
            self.sync_last_content();
        }
        Ok(removed)
    }

    // -----------------------------------------------------------------------
    // Hot-reload
    // -----------------------------------------------------------------------

    /// Check if the config file content has changed since the last check.
    /// Updates the internal record and returns true if changed.
    pub fn check_config_changed(&mut self) -> bool {
        let current = Self::read_config_text(&self.config_path);
        if current != self.last_content {
            match self.load_config() {
                Ok(consumed) => {
                    // BUG-20261229-002：记账 = 装载实际消费的内容，不是外层
                    // 探测读结果——外层读瞬时失败折叠成 None 时把 None 落账，
                    // 后续真删除 None==None 漏检（BUG-20261221-033 失明形态
                    // 经记账洞复活）。
                    self.last_content = consumed;
                    info!("[McpManager] Config file changed, reloaded");
                    return true;
                }
                Err(e) => {
                    warn!("[McpManager] Failed to reload config: {}", e);
                    // Do NOT update last_content — will retry next round
                    return false;
                }
            }
        }
        false
    }

    /// Return servers that are not yet represented in the registered tools list.
    ///
    /// `registered_tool_prefixes` contains the sanitized server-name prefixes
    /// of already-registered MCP tools (e.g., `["mcp_test_server_"]`).
    /// BUG-20261228-083：总开关关 = 无 server 可挂载（与启动臂同裁决），恒空。
    pub fn find_new_servers(&self, registered_tool_prefixes: &[String]) -> Vec<&ServerConfig> {
        if !self.config.enabled {
            return Vec::new();
        }
        self.config
            .servers
            .iter()
            .filter(|server| {
                let prefix = format!("mcp_{}_", adapter::sanitize_name(&server.name));
                !registered_tool_prefixes.contains(&prefix)
            })
            .collect()
    }

    /// BUG-20261217-019：ack 该 server 的工具已挂载（记录当前配置指纹）。
    /// 调用时序：工具注册成功后调用；配置中无同名条目 = 防御性 no-op
    /// （发现与 ack 间配置被并发改写的窗口，不记录即视为未挂载）。
    pub fn ack_server(&mut self, name: &str) {
        if let Some(server) = self.config.servers.iter().find(|s| s.name == name) {
            self.acked_servers
                .insert(name.to_string(), Self::server_fingerprint(server));
        }
    }

    /// 清除 ack（工具已从注册表摘除后调用；对账后再挂载前不得残留旧指纹）。
    /// 返回是否确有 ack 记录。
    pub fn unack_server(&mut self, name: &str) -> bool {
        self.acked_servers.remove(name).is_some()
    }

    /// BUG-20261217-019：热重载对账——返回 (ghost, changed)。
    /// ghost = ack 在册但当前配置已删该 server（工具滞留注册表 +
    /// 孤儿 client 子进程照常存活的根因面）；changed = 同名 server 指纹
    /// 漂移（替换命令/参数后旧定义永不生效的根因面）。两族都需上层摘除
    /// 工具后清 ack；changed 随后经 find_new_servers 判新重挂载。
    /// BUG-20261228-083：`enabled=false` = 全部 acked 成 ghost、changed 恒空
    /// （开关关与 servers 清空同语义；ack 随摘除清除，重开后经
    /// find_new_servers 判新重挂）。
    pub fn stale_servers(&self) -> (Vec<String>, Vec<String>) {
        if !self.config.enabled {
            let mut ghosts: Vec<String> = self.acked_servers.keys().cloned().collect();
            ghosts.sort();
            return (ghosts, Vec::new());
        }
        let mut ghosts = Vec::new();
        let mut changed = Vec::new();
        for (name, acked_fp) in &self.acked_servers {
            match self.config.servers.iter().find(|s| &s.name == name) {
                None => ghosts.push(name.clone()),
                Some(server) => {
                    if &Self::server_fingerprint(server) != acked_fp {
                        changed.push(name.clone());
                    }
                }
            }
        }
        ghosts.sort();
        changed.sort();
        (ghosts, changed)
    }

    /// 指纹单一真相源：ServerConfig 序列化字符串（失败回落 Debug 形态，
    /// 序列化对全字段 struct 实际不达——防御性保底不断链）。
    fn server_fingerprint(server: &ServerConfig) -> String {
        serde_json::to_string(server).unwrap_or_else(|_| format!("{server:?}"))
    }

    /// B70：登记 server 的目录陈旧旗标（`discover_tools` 单一记账点 +
    /// 测试 seam）。同名重记 = 替换（一次性语义，见字段注释）。
    pub fn note_runtime_stale_flag(
        &self,
        server_name: &str,
        flag: Arc<std::sync::atomic::AtomicBool>,
    ) {
        match self.runtime_stale_flags.lock() {
            Ok(mut map) => {
                map.insert(server_name.to_string(), flag);
            }
            Err(_) => {
                // Mutex 中毒 = 持锁线程 panic（记账临界区无 panic 面，纯
                // 防御臂）：放弃本条登记，目录刷新退化为「无此信号」，不断链。
                warn!(
                    server = %server_name,
                    "[McpManager] runtime stale-flag registry poisoned; flag dropped"
                );
            }
        }
    }

    /// B70：取走全部已置位的目录陈旧旗标（swap false）→ server 名单。
    /// 返回排序去重名单；消费方（agent loop check_mcp_reload）对每个名字
    /// 刷新目录：配置未变的 server 走 [`Self::refresh_tools`]（在册连接
    /// 原地重拉，成功才换装；失败保留在册工具，等下一次信号——不自动
    /// 重试，不每轮吃请求超时），与 ghost/changed 同轮双命中的走配置对账
    /// 路径（摘除 + 清 ack → find_new_servers 判新重挂）。空名单 = 无运行
    /// 期目录变更信号（与 config 变更对账互不影响）。
    pub fn take_runtime_stale_servers(&self) -> Vec<String> {
        let map = match self.runtime_stale_flags.lock() {
            Ok(m) => m,
            Err(_) => return Vec::new(),
        };
        let mut stale: Vec<String> = map
            .iter()
            .filter(|(_, flag)| flag.swap(false, std::sync::atomic::Ordering::Relaxed))
            .map(|(name, _)| name.clone())
            .collect();
        stale.sort();
        stale.dedup();
        stale
    }

    /// B70：遗忘某 server 的目录陈旧旗标登记（配置里已无此 server 的
    /// 残留置位不得再进对账）。
    pub fn forget_runtime_stale_flag(&self, server_name: &str) {
        if let Ok(mut map) = self.runtime_stale_flags.lock() {
            map.remove(server_name);
        }
    }

    /// B70：取某 server 在册工具适配器共享的 client 句柄（None = 无在册
    /// 连接：零工具 server / 从未挂载成功 / 已释放）。临界区只做克隆，
    /// 句柄的等锁与请求在临界区外进行。
    pub fn mounted_client(&self, server_name: &str) -> Option<adapter::SharedClient> {
        self.mounted_clients
            .lock()
            .ok()
            .and_then(|m| m.get(server_name).cloned())
    }

    /// B70：登记/摘除某 server 的在册连接句柄（`discover_tools` /
    /// `refresh_tools` 的记账点）。None = 摘除（目录为空 = 无适配器持
    /// 连接；最后一个适配器随工具摘除释放时连接才真正终结）。
    pub fn note_mounted_client(&self, server_name: &str, shared: Option<adapter::SharedClient>) {
        match self.mounted_clients.lock() {
            Ok(mut map) => match shared {
                Some(shared) => {
                    map.insert(server_name.to_string(), shared);
                }
                None => {
                    map.remove(server_name);
                }
            },
            Err(_) => {
                // Mutex 中毒（记账临界区无 panic 面，纯防御臂）：条目落空 =
                // 该 server 目录刷新回落全新发现，不断链。
                warn!(
                    server = %server_name,
                    "[McpManager] mounted-client registry poisoned; entry dropped"
                );
            }
        }
    }

    /// B70 配置对账释放：server 被 ghost（配置删除）/ changed（配置变更）/
    /// 总开关关闭——工具摘除后调用。清 ack（返回是否确有 ack 记录，与
    /// [`Self::unack_server`] 同义）+ 遗忘目录陈旧旗标登记 + 释放在册
    /// 连接句柄。旗标必须随摘除一并遗忘：旧 client 的残留置位（在飞
    /// unknown-tool / 拆除窗口内的 list_changed）否则会被下一轮对账取走，
    /// 落成「stale but no tools found」的误导性 warn；句柄不摘则无适配器
    /// 持有的连接（子进程）滞留。
    pub fn release_server(&mut self, server_name: &str) -> bool {
        let was_acked = self.acked_servers.remove(server_name).is_some();
        self.forget_runtime_stale_flag(server_name);
        self.note_mounted_client(server_name, None);
        was_acked
    }

    /// B70 同连接刷新：在**在册连接**上重拉工具目录并重建适配器——与在册
    /// 工具同一 client 句柄，不新建连接、不重启 server 进程（有状态
    /// server 的会话态、独占资源型 server 的单实例锁、启动即发
    /// list_changed 的 server 的重启风暴面都由此规避；连接已死时由
    /// client 自身的恢复臂重连重握手）。
    ///
    /// 返回的新适配器与在册旧适配器共享连接：调用方比较目录、换装
    /// （摘旧挂新）期间双方都可用，飞行中的工具调用不受影响。失败 =
    /// 诚实 Err，调用方保留在册工具。无在册连接（零工具 server / 从未
    /// 挂载成功）回落 [`Self::discover_tools`]（全新发现）。目录重拉为空
    /// 时同步摘除句柄登记（此后无适配器持连接）。
    pub async fn refresh_tools(&self, server: &ServerConfig) -> Result<Vec<Box<dyn Tool>>, String> {
        let Some(shared) = self.mounted_client(&server.name) else {
            return self.discover_tools(server).await;
        };
        let timeout = std::time::Duration::from_secs(if server.timeout_secs > 0 {
            server.timeout_secs
        } else {
            30
        });
        // 等锁有界：在飞工具调用持锁最长 = 其自身执行超时，刷新不无限
        // 排队（对账发生在 LLM 轮首，常态下无在飞调用）。目录重拉本身
        // 只靠 client 逐请求超时兜底（与发现路径一致，不叠外层墙钟——
        // 分页目录多次往返的累计时长不该被单请求预算截断）。
        let tools = {
            let guard = tokio::time::timeout(timeout, shared.lock()).await;
            let mut guard = match guard {
                Ok(guard) => guard,
                Err(_) => {
                    return Err(format!(
                        "MCP server '{}' catalog refresh timed out waiting for in-flight calls on its connection",
                        server.name
                    ));
                }
            };
            guard.list_tools().await.map_err(|e| {
                format!("MCP server '{}' catalog refresh failed: {}", server.name, e)
            })?
        };
        let tools = adapter::build_adapters_from_shared(
            tools,
            shared,
            &server.name,
            server.timeout_secs,
            self.image_sink.clone(),
        );
        if tools.is_empty() {
            self.note_mounted_client(&server.name, None);
        }
        Ok(tools)
    }

    // -----------------------------------------------------------------------
    // Discovery
    // -----------------------------------------------------------------------

    /// BUG-20261202-045：自引用检测——command 解析（BUG-20261202-049：经
    /// which 做 PATH+PATHEXT 解析，bare-name 形态 `command: "nemesisbot"`
    /// 不再绕过；带分隔符路径 which 直查在活性）后 canonicalize 与当前进程
    /// exe 相等 = 该 stdio 条目会 spawn 本程序自身。解析失败（路径不存在 /
    /// 所有搜索项都找不到）→ false（spawn 也会失败或命中他程序，无自引用
    /// 递归面；诚实不拦）。HTTP 条目 command 为空串 → false。
    /// BUG-20261208-050：bare-name 解析改为镜像 spawn 侧实际语义（tokio
    /// Command → Windows CreateProcess 经典搜索顺序：①父进程应用目录
    /// ②父进程 cwd ③System32 ④Windows ⑤PATH）——which 只查 cwd+PATH，
    /// 部署目录（exe 所在 bin）不在 PATH 是双击/解压部署常态，裸名 which
    /// miss 而 spawn 经应用目录命中 → 防护被完全绕过（fork bomb 复活；
    /// 唯一命名副本实测实证：三搜索项前提全 false 下 bare-name spawn
    /// 成功）。带扩展名按原文、无扩展名按 CreateProcess 语义补 `.exe`。
    pub fn is_self_referential_command(command: &str) -> bool {
        Self::is_self_referential_command_with_args(command, &[])
    }

    /// BUG-20261214-020：args 臂——包装器形态的自启动嵌在 args 里
    /// （`cmd /c nemesisbot mcp-serve` / `bash -c "nemesisbot ..."` /
    /// powershell -Command），command 只指向 shell 本身 → command 臂
    /// （045/049/050 三轮防护）对该形态恒 miss，fork bomb 复活通路。
    /// 每个 arg 按空白切 token 逐个走镜像解析：Windows 子进程
    /// （cmd/bash/powershell）拿到命令行后**重新按空白切**，引号整串形态
    /// 同样按 token 命中——token 切分与两侧实际执行形态一致。
    /// 数据参数撞解析（arg 恰好指向本程序 exe 的数据形态）= 诚实拒绝
    /// （fail-closed；错误信息指引 `mcp test` 显式驱动，与 045 同取舍）。
    /// BUG-20261218-002：tilde 前缀臂——BUG-20261206-072 让 stdio command
    /// 构造期 expand_tilde 后可成功 spawn，而 which 6.0.3 的 tilde_expansion
    /// 只作用于 PATH 条目（binary_name 自带 `~` 前缀落 cwd 相对分支按字面
    /// 解析必 miss），`command: "~/nemesisbot.exe"` 形态过闸后 spawn 命中
    /// 自身 = fork bomb 复活通路。镜像解析与 spawn 侧同序先展开；home 经
    /// 参数注入（生产 dirs::home_dir()，测试临时 home）。
    pub fn is_self_referential_command_with_args(command: &str, args: &[String]) -> bool {
        Self::is_self_referential_command_with_args_in(command, args, dirs::home_dir().as_deref())
    }

    /// BUG-20261221-032：server 条目闸入口——读**生效命令**
    /// （[`McpClient::effective_stdio_command`] 单一真相源，url 回落与
    /// spawn 分派同源）而非原始 `command` 字段。Dashboard stdio 形态
    /// command 落盘空串、命令存 `url`（前端 payload 不发 command），旧闸
    /// 读原始 command 对该形态恒 miss → 045 fork-bomb 对唯一生产入口
    /// 形态无牙。
    pub fn is_self_referential_server(server: &ServerConfig) -> bool {
        let effective = McpClient::effective_stdio_command(server);
        Self::is_self_referential_command_with_args(&effective, &server.args)
    }

    /// [`Self::is_self_referential_command_with_args`] 的 home 注入变体
    /// （BUG-20261218-002 测试 seam）：dirs 6.0 Windows 走
    /// SHGetKnownFolderPath 不读 USERPROFILE，env 操作无法重定向真实
    /// home，测试经 Some(临时目录) 布 tilde 形态；生产传
    /// `dirs::home_dir().as_deref()`——与 expand_tilde 内部同源同调用时机。
    fn is_self_referential_command_with_args_in(
        command: &str,
        args: &[String],
        home: Option<&std::path::Path>,
    ) -> bool {
        let Some(cur) = std::env::current_exe()
            .ok()
            .and_then(|p| std::fs::canonicalize(p).ok())
        else {
            return false;
        };
        let resolves_to_self = |token: &str| -> bool {
            Self::resolve_spawn_semantics_in(token, home).is_some_and(|p| p == cur)
        };
        if !command.is_empty() && resolves_to_self(command) {
            return true;
        }
        args.iter()
            .any(|arg| arg.split_whitespace().any(resolves_to_self))
    }

    /// 镜像 spawn 侧的程序路径解析。unix：execvp 只搜 PATH（空段=cwd），
    /// which 语义等价，bare/带分隔符统一 which（行为与 049 一致不变）。
    /// Windows：带分隔符 which（与 lpApplicationName 直查形态等价）；
    /// bare-name（无分隔符）走 CreateProcess 经典顺序五项镜像
    /// （①应用目录②cwd③System32④Windows⑤PATH），首个存在的文件即
    /// 命中——与「首个命中生效」一致，判「spawn 实际会跑什么」。
    /// BUG-20261218-002：解析前先过 expand_tilde_with_home——spawn 侧
    /// （BUG-20261206-072）构造期展开 `~` 后才解析，本镜像必须同序；
    /// which 对 binary_name 自带的 `~` 不展开（只展开 PATH 条目）。
    fn resolve_spawn_semantics_in(
        command: &str,
        home: Option<&std::path::Path>,
    ) -> Option<std::path::PathBuf> {
        let command = nemesis_config::expand_tilde_with_home(command, home)
            .to_string_lossy()
            .into_owned();
        #[cfg(not(windows))]
        {
            // BUG-20261209-007：块尾即返回值；显式 return 触发 Linux clippy needless_return 门禁红
            which::which(&command)
                .ok()
                .and_then(|p| std::fs::canonicalize(p).ok())
        }
        #[cfg(windows)]
        {
            if command.contains(['/', '\\']) {
                return which::which(&command)
                    .ok()
                    .and_then(|p| std::fs::canonicalize(p).ok());
            }
            // CreateProcess：无扩展名补 .exe，带扩展名按原文。
            let bare = match std::path::Path::new(&command).extension() {
                Some(_) => command.clone(),
                None => format!("{command}.exe"),
            };
            let mut dirs: Vec<std::path::PathBuf> = Vec::with_capacity(8);
            if let Some(d) = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            {
                dirs.push(d); // ①父进程应用目录
            }
            if let Ok(d) = std::env::current_dir() {
                dirs.push(d); // ②父进程 cwd
            }
            if let Some(root) = std::env::var_os("SystemRoot") {
                let root = std::path::PathBuf::from(root);
                dirs.push(root.join("System32")); // ③
                dirs.push(root); // ④
            }
            if let Some(path_var) = std::env::var_os("PATH") {
                dirs.extend(std::env::split_paths(&path_var)); // ⑤PATH
            }
            for d in dirs {
                let p = d.join(&bare);
                if p.is_file() {
                    return std::fs::canonicalize(p).ok();
                }
            }
            None
        }
    }

    /// Connect to an MCP server, discover its tools, and return adapter Tool objects.
    ///
    /// Uses the config name (not the server's self-reported name) for tool prefixing.
    pub async fn discover_tools(
        &self,
        server: &ServerConfig,
    ) -> Result<Vec<Box<dyn Tool>>, String> {
        // BUG-20261202-045：自引用防护（单一消费点=discover_tools，自动装配
        // 全路径覆盖：AgentLoop startup 臂 + 热重载臂）。stdio 条目 command
        // 指向本程序自身（nemesisbot mcp-serve）时，被挂载的子进程装配期会
        // 再次急切挂载同一条目 → 默认 home 解析形态下无限递归 spawn 全量
        // 装配子进程（fork bomb；隔离环境实测 4s 繁殖 17 进程）。CLI
        // `mcp test/tools/inspect` 显式连接不经此路径，不受影响。
        // BUG-20261214-020：args 臂——包装器形态（`cmd /c nemesisbot` 等）
        // 自启动嵌在 args 里，command 臂对它无牙；args 扫描同闸收口。
        // BUG-20261221-032：闸读**生效命令**（is_self_referential_server，
        // 与 spawn 分派的 url→command 回落单一真相源同源）——Dashboard
        // stdio 约定命令存 `url` 字段（command 落盘空串），读原始 command
        // 对该形态恒 miss，回落臂照常 spawn，045 fork-bomb 对唯一生产
        // 入口形态无牙。
        if Self::is_self_referential_server(server) {
            return Err(format!(
                "自引用 MCP server '{}'（command/args/url 指向本程序自身，含包装器与 url 回落形态）拒绝自动挂载：会形成无限递归进程链（子进程装配期再次挂载同一条目）。如需验证请用 `mcp test {}` 显式驱动",
                server.name, server.name
            ));
        }
        // 按 transport_type 分派：stdio（默认）| http（Streamable HTTP）。
        // HTTP 型 MCP 服务器（如 desktop-pet2 的 8808/mcp 端点）不再需要
        // stdio bridge 脚本——直接注册。
        // 收敛：分派逻辑上移到 McpClient::from_server_config
        // ，与 CLI `mcp test/tools/...` 连接路径共用。
        // per-agent 浏览器 profile 随此处注入（opt-in 闸在 transport
        // 侧按 server 配置执行——未 opt-in 的 server 目录在场也不注入）。
        // cwd 锚点随此处注入（BUG-20261123-037）：stdio server 的相对
        // 路径命令按 workspace 根解析，不随 gateway 部署 cwd 漂移。
        let mut concrete = match McpClient::from_server_config_with_profile_cwd(
            server,
            self.browser_profile.as_deref(),
            self.working_dir.clone(),
        ) {
            Ok(c) => c,
            Err(e) => return Err(e.to_string()),
        };
        // 注入面（装箱前 + initialize 前——elicitation 能力声明按 handler
        // 在场与否在握手时决定）：
        // - server label 恒注入（问题卡 `[MCP:<server>]` 前缀 / 任务日志
        //   归属 / 日志检索键）；
        // - elicitation handler 在场才注入（client 侧同一契约：None =
        //   经典实时面回落传输默认处置 -32601）；
        // - task support 按 server 条目 `tasks` 显式 opt-in（缺省 false =
        //   普通 MCP server 零变化：握手不提议 2025-11-25、tools/call 不带
        //   task 增强）；journal 在场才带上（崩溃续轮询面；CLI/测试形态
        //   None = 句柄不落盘）。
        concrete = concrete.with_server_label(&server.name);
        if let Some(h) = &self.elicitation_handler {
            concrete = concrete.with_elicitation_handler(h.clone());
        }
        if server.tasks {
            let journal = self
                .task_journal_root
                .as_ref()
                .map(|root| -> Arc<dyn TaskJournal> {
                    Arc::new(FileTaskJournal::new(root, &server.name))
                });
            concrete = concrete.with_task_support(journal);
        }
        let mut client: Box<dyn Client> = Box::new(concrete);
        // B70 记账点：本 client 的目录陈旧旗标 Arc（与 manager 共享）。只在
        // **发现成功**后登记（见函数尾部）——失败臂 client 被丢弃、旗标
        // 永不再置位；记在 initialize 之前会把在册旧 client 的条目顶成死
        // 旗标（刷新失败保留的在册工具之后真发出目录变更信号再也对不上
        // 号）。client 稍后被包进共享句柄，先取 Arc；旗标状态住在原子量
        // 里，登记时机不丢信号（发现期间被置位 = 登记后仍置位）。
        let stale_flag = client.tools_stale_flag();

        let timeout = std::time::Duration::from_secs(if server.timeout_secs > 0 {
            server.timeout_secs
        } else {
            30
        });

        // Initialize with timeout
        let init_result = tokio::time::timeout(timeout, client.initialize()).await;
        match init_result {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                // Init failed — client dropped here, killing the subprocess
                drop(client);
                return Err(format!(
                    "MCP server '{}' initialization failed: {}",
                    server.name, e
                ));
            }
            Err(_) => {
                // Timeout — client dropped here, killing the subprocess
                drop(client);
                return Err(format!(
                    "MCP server '{}' initialization timed out",
                    server.name
                ));
            }
        }

        info!(
            server = %server.name,
            "[McpManager] MCP server initialized"
        );

        // Discover tools using config name. client 先包成共享句柄——成功后
        // 同一句柄登记进在册连接表，供 B70 同连接刷新（refresh_tools）在
        // 同一连接上重拉目录（不重连、不重启 server 进程）。
        let shared: adapter::SharedClient = std::sync::Arc::new(tokio::sync::Mutex::new(client));
        let discovered = adapter::create_tools_from_shared_named_with_sink(
            shared.clone(),
            &server.name,
            server.timeout_secs,
            self.image_sink.clone(),
        )
        .await;
        if let Ok(tools) = &discovered {
            // 成功 = 该 client 被（返回给调用方的）工具适配器持有，旗标
            // 从此有人置位；失败臂登记表保持发现前的条目（在册旧 client
            // 的旗标与连接）不动。连接句柄同规则：目录非空才登记（零工具
            // = 无适配器持连接，与旧行为一致——连接随发现结束即释放）。
            // B63 重启续轮询：opt-in server 挂载成功后分离 sweep（持共享
            // 句柄锁跑 `resume_pending_tasks`——终态取数/过期取消/无能力
            // 全取消都在 client 内部定性）。零工具 server 连接随发现结束
            // 即释放，不 spawn（对死连接 sweep 无意义）。结果只进日志——
            // 续完的结果不回灌对话（本轮会话早已结束，诚实边界）。
            let sweep_shared = if server.tasks && !tools.is_empty() {
                Some(shared.clone())
            } else {
                None
            };
            self.note_runtime_stale_flag(&server.name, stale_flag);
            self.note_mounted_client(
                &server.name,
                if tools.is_empty() { None } else { Some(shared) },
            );
            if let Some(sweep_shared) = sweep_shared {
                let sweep_server = server.name.clone();
                tokio::spawn(async move {
                    let mut guard = sweep_shared.lock().await;
                    match guard.resume_pending_tasks().await {
                        Ok(n) if n > 0 => info!(
                            server = %sweep_server,
                            "[McpManager] MCP Tasks 重启续轮询处理 {} 条 pending 任务（结果进任务日志）",
                            n
                        ),
                        Ok(_) => {}
                        Err(e) => warn!(
                            server = %sweep_server,
                            "[McpManager] MCP Tasks 重启续轮询失败（条目留日志待下次挂载）: {}",
                            e
                        ),
                    }
                });
            }
        }
        discovered.map_err(|e| format!("Failed to discover tools from '{}': {}", server.name, e))
    }

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    /// 读取盘上文本（read_config_string_retry 同源剥 BOM + 退避重试）作为
    /// 热更探测/记账读（BUG-20261229-002：NotFound 即 None=真缺席；瞬时
    /// 读失败退避重试，不再单发折叠成「文件缺席」触发假变更/假重载）。
    fn read_config_text(path: &PathBuf) -> Option<String> {
        nemesis_utils::fsutil::read_config_string_retry(path).ok()
    }

    /// 自写落盘后回读记账（消除下一次 `check_config_changed` 对自写内容
    /// 的冗余重载——内容比对下自写文本必然「已见」，无需再赌时钟）。
    fn sync_last_content(&mut self) {
        self.last_content = Self::read_config_text(&self.config_path);
    }
}

// ---------------------------------------------------------------------------
// One-shot discovery (for mcp_discover tool)
// ---------------------------------------------------------------------------

/// one-shot 探测的外层预算（0/缺省 = 15s）。
fn one_shot_budget(timeout_secs: u64) -> std::time::Duration {
    std::time::Duration::from_secs(if timeout_secs > 0 { timeout_secs } else { 15 })
}

/// one-shot 探测的内层逐请求超时 = 外层预算 + 1s 让位宽限（超时阶梯纪律：
/// 内层必须大于外层——外层确定性先到并报 `timed out after Ns`；内层只兜
/// 住传输层读挂死）。：此前两处 one-shot 走裸
/// `McpClient::new()`，内层硬编码 30s——调用方（mcp_discover 工具 /
/// CLI `mcp discover`）传 timeout>30 想放宽预算时被内层静默截断（外层
/// 形同虚设，报错形态是内层 `-3 request timed out` 而非外层
/// `timed out after Ns`；红证：31s 慢 server + --timeout 35 → 32s 失败
/// 于内层）。只修了 `from_server_config` 注册路径，
/// one-shot 探测路径同族漏配（当时「裸 new() 无外层配对」的归类对本
/// 函数不成立——它有 `tokio::time::timeout` 外层包裹）。
fn one_shot_request_timeout_ms(timeout_secs: u64) -> u64 {
    // BUG-20261117-070：裸 `+ 1_000` 在巨值 timeout_secs 下 debug panic /
    // release 回绕——saturating_add（同 client.rs::from_server_config）。
    (one_shot_budget(timeout_secs).as_millis() as u64).saturating_add(1_000)
}

/// Result of one-shot MCP server discovery.
///
/// Contains raw metadata (not adapter objects) for formatting/display.
pub struct DiscoveryResult {
    /// Server name and version from the initialize handshake.
    pub server_info: Option<ServerInfo>,
    /// Tools exposed by the server.
    pub tools: Vec<McpTool>,
    /// Resources exposed by the server.
    pub resources: Vec<Resource>,
    /// Prompts exposed by the server.
    pub prompts: Vec<crate::types::Prompt>,
    /// Capability queries that failed after a successful handshake（list 名 +
    /// 错误文本）。BUG-20261202-024：此前失败被静默塌缩进空列表——「握手
    /// 成功但所有查询超时/报错」与「服务器真的零能力」在本结构体、CLI 退出
    /// 码、agent 文本三层全部不可区分，agent 会把能力残缺的服务器误判为
    /// 「无能力服务器」。空 Vec = 全部查询成功（真零能力服务器的列表为空
    /// 且本字段也为空，两者就此可分）。
    pub failed_lists: Vec<(&'static str, String)>,
}

/// One-shot discovery: connect to an MCP server, collect metadata, close.
///
/// This is intended for the `mcp_discover` agent tool. It does NOT keep
/// the client alive — the subprocess is killed after discovery.
pub async fn discover_server_metadata(
    command: &str,
    args: Vec<String>,
    env: Vec<String>,
    timeout_secs: u64,
    cwd: Option<std::path::PathBuf>,
) -> Result<DiscoveryResult, String> {
    let transport = StdioTransport::new(command, args, env).with_cwd(cwd);
    let mut client: Box<dyn Client> = Box::new(
        McpClient::new(Box::new(transport))
            .with_request_timeout_ms(one_shot_request_timeout_ms(timeout_secs)),
    );

    let duration = one_shot_budget(timeout_secs);

    // Initialize with timeout
    let init_result = tokio::time::timeout(duration, client.initialize()).await;
    match init_result {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => {
            let _ = client.close().await;
            return Err(format!(
                "MCP server '{}' initialization failed: {}. \
                 If this is an HTTP-based MCP server, stdio discovery will not work.",
                command, e
            ));
        }
        Err(_) => {
            let _ = client.close().await;
            return Err(format!(
                "MCP server '{}' timed out after {}s. \
                 If this is an HTTP-based MCP server, use the 'url' parameter instead.",
                command,
                duration.as_secs()
            ));
        }
    }

    let server_info = client.server_info().cloned();

    // Collect metadata — each call is best-effort，但失败记录进 failed_lists
    // 而非静默塌缩成空列表（BUG-20261202-024：全败发现要与真零能力可区分）。
    let mut failed_lists: Vec<(&'static str, String)> = Vec::new();
    let tools = match client.list_tools().await {
        Ok(t) => t,
        Err(e) => {
            warn!("[McpManager] list_tools failed: {}", e);
            failed_lists.push(("tools", e.to_string()));
            Vec::new()
        }
    };
    let resources = match client.list_resources().await {
        Ok(r) => r,
        Err(e) => {
            warn!("[McpManager] list_resources failed: {}", e);
            failed_lists.push(("resources", e.to_string()));
            Vec::new()
        }
    };
    let prompts = match client.list_prompts().await {
        Ok(p) => p,
        Err(e) => {
            warn!("[McpManager] list_prompts failed: {}", e);
            failed_lists.push(("prompts", e.to_string()));
            Vec::new()
        }
    };

    // Always close to kill the subprocess
    let _ = client.close().await;

    Ok(DiscoveryResult {
        server_info,
        tools,
        resources,
        prompts,
        failed_lists,
    })
}

/// One-shot HTTP discovery: connect to an MCP server via Streamable HTTP,
/// collect metadata, close.
///
/// This is the HTTP counterpart of [`discover_server_metadata`].
pub async fn discover_server_metadata_http(
    url: &str,
    timeout_secs: u64,
) -> Result<DiscoveryResult, String> {
    discover_server_metadata_http_with_headers(url, Vec::new(), timeout_secs).await
}

/// One-shot HTTP discovery with configured header lines（"KEY: VALUE"，
/// 值可含 vault:/env:/yaml: 引用——带认证探测与运行时头消费化同源，
/// 消除「探测能通、安装后 401」的断层）。
pub async fn discover_server_metadata_http_with_headers(
    url: &str,
    header_lines: Vec<String>,
    timeout_secs: u64,
) -> Result<DiscoveryResult, String> {
    let transport = HttpTransport::with_headers(url, header_lines).map_err(|e| {
        format!(
            "MCP HTTP server '{}' transport build failed: {}",
            sanitize_url_for_log(url),
            e
        )
    })?;
    let mut client: Box<dyn Client> = Box::new(
        McpClient::new(Box::new(transport))
            .with_request_timeout_ms(one_shot_request_timeout_ms(timeout_secs)),
    );

    let duration = one_shot_budget(timeout_secs);

    let init_result = tokio::time::timeout(duration, client.initialize()).await;
    match init_result {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => {
            let _ = client.close().await;
            return Err(format!(
                "MCP HTTP server '{}' initialization failed: {}",
                sanitize_url_for_log(url),
                e
            ));
        }
        Err(_) => {
            let _ = client.close().await;
            return Err(format!(
                "MCP HTTP server '{}' timed out after {}s",
                sanitize_url_for_log(url),
                duration.as_secs()
            ));
        }
    }

    let server_info = client.server_info().cloned();

    // 同 stdio 变体：失败记录进 failed_lists，不静默塌缩（BUG-20261202-024）。
    let mut failed_lists: Vec<(&'static str, String)> = Vec::new();
    let tools = match client.list_tools().await {
        Ok(t) => t,
        Err(e) => {
            warn!("[McpManager] HTTP list_tools failed: {}", e);
            failed_lists.push(("tools", e.to_string()));
            Vec::new()
        }
    };
    let resources = match client.list_resources().await {
        Ok(r) => r,
        Err(e) => {
            warn!("[McpManager] HTTP list_resources failed: {}", e);
            failed_lists.push(("resources", e.to_string()));
            Vec::new()
        }
    };
    let prompts = match client.list_prompts().await {
        Ok(p) => p,
        Err(e) => {
            warn!("[McpManager] HTTP list_prompts failed: {}", e);
            failed_lists.push(("prompts", e.to_string()));
            Vec::new()
        }
    };

    let _ = client.close().await;

    Ok(DiscoveryResult {
        server_info,
        tools,
        resources,
        prompts,
        failed_lists,
    })
}

#[cfg(test)]
mod tests;

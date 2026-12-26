//! 桌宠统一通道反连——gateway 侧消费方装配（统一通道反连改造批 B1，2026-12-25）。
//!
//! **改造定案（用户拍板）**：桌宠对话走 Dashboard 同款统一基础通道——pet
//! 进程内 WS 客户端连 `<gateway>/ws`，auth 首帧声明 [`PET_CONSUMER_ROLE`] +
//! 本模块装配期生成的一次性 token；帧分发按 role 移交
//! （[`nemesis_web::ws_consumer`]），协议语义归消费方桥。私有行协议 socket
//! （desktop-pet.port）已随 B2 桥接改造退役（B3 收口，含全部端口文件面）。
//!
//! **枢纽归属偏离（实现期定案，交付报告注记项）**：帧搬运枢纽
//! [`nemesis_web::ws_hub::ConsumerHub`] 落 nemesis-web 而非本 crate——
//! `SendQueue` 的测试构造器是 nemesis-web crate 内 `#[cfg(test)]`，枢纽放
//! nemesisbot 造不出端到端测试夹具。本模块只做：[`PetConsumer`]（token
//! 校验 + 帧移交）+ 装配（token 生成 / 反连配置文件落盘 / 注册表与调用器
//! 注入）。
//!
//! **token 链路（Design B，交付报告注记项）**：env
//! `NEMESIS_PET_WS_CONNECT` 的值 = 反连配置**文件路径**（非内容）。理由：
//! ①壳 np_start 早于 init_web（GatewayCtx::assemble 内）——auto_start 的
//! pet 在文件写出前拉起，env=内容会让 pet 永久拿不到 token 暗跑；②gateway
//! 重启 → 旧 pet 每次重连重读文件拾新 token，零停机无缝重连（也不需要任何
//! 「拿不到 token 自退」逻辑——监督者租约已覆盖 gateway 死亡自退语义）。
//! pet 侧每次连接尝试重读文件，缺文件 = 安静退避重试（永不放弃不吵）。
//!
//! **端点以真实 bind 地址为准（实现期修正，交付报告注记项）**：WebServer
//! bind 带端口走查（配置端口被占 → 换端口）且支持端口 0 随机分配，
//! `channels.web.port` ≠ 真实监听端口是常态路径（一机多 gateway 必走查）。
//! 装配（[`build_pet_link`] + [`install_pet_link`]）只管 token/枢纽/注册表
//! ——必须在 listener 存在之前就位（否则窗口期内连进来的 pet 撞空注册表）；
//! 配置文件推迟到 bind 结果出来后由 [`publish_pet_link`] 以真实地址落盘。

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use nemesis_web::ws_consumer::{ConsumerCtx, ConsumerRegistry, WsConsumer, set_consumer_registry};
use nemesis_web::ws_hub::ConsumerHub;

/// 桌宠消费方 role（auth 帧 `role` 字段匹配键）。
pub const PET_CONSUMER_ROLE: &str = "desktoppet";

/// 桌宠插件的**注册名**（native 插件注册名 / 开关键 / 数据目录请求名 =
/// 库文件词干）。gateway 装配消费方枢纽（[`install_pet_link`]）登记的路由键
/// 即本值——壳 `request_consumer` 投递时传的路由名必须与它相等（契约：
/// 宿主按插件注册名校验路由）。
///
/// 与 [`PET_CONSUMER_ROLE`]（= 壳的裸身份名 / 工具前缀）**不是一回事**：
/// 2026-12-26 B2 活体验收抓出壳把裸名当路由键投递 → `no consumer hub`
/// （pet 反连连接其实好好的，错误文案「连不上桌宠」误导排障）。壳侧对应
/// 常量 `PLUGIN_FILE_STEM`——嵌套 workspace 无法共享常量，两侧各有测试钉
/// 同一字面量（契约锁名在本模块 tests）。
pub const PET_PLUGIN_NAME: &str = "plugin_desktoppet";

/// 反连配置文件名（落 [`nemesis_plugin::native_plugin_owned_config_dir`]
/// 派生的插件自有配置目录下——本机回环凭据文件）。
pub const PET_WS_CONFIG_FILE: &str = "desktop-pet.ws.json";

/// 反连配置 env 键（值 = 配置文件路径，Design B）。壳拉起 pet 时注入——
/// 壳是独立编译单元硬编码同名（契约锁名在本模块 tests）。
#[allow(dead_code)]
pub const PET_WS_CONNECT_ENV: &str = "NEMESIS_PET_WS_CONNECT";

/// 消费方请求投递缺省超时（壳侧 Timing.command_timeout 同源 3s 口径；实际
/// 超时由 vtable 调用方以 timeout_ms 传入，本常量只作文档锚与契约锁名
/// ——契约锁名在本模块 tests）。
#[allow(dead_code)]
pub const PET_REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

/// 反连配置落盘面（token + 文件路径；内容在 WebServer bind 后由
/// [`publish_pet_link`] 以真实监听地址写入）。token 是凭据——**不派生
/// Debug**（SEC-002 纪律：日志/断言失败输出不得带出凭据）。
struct PetLinkFile {
    ws_config_path: PathBuf,
    token: String,
}

/// 桌宠枢纽槽（gateway 进程级单例）。B1 单消费者；多消费方路由由注入侧
/// 调用器按 plugin_name 校验分发（未注册名诚实拒绝，不跨消费方误路由）。
struct PetHubSlot {
    plugin_name: String,
    hub: Arc<ConsumerHub>,
    link: PetLinkFile,
}

static PET_HUB_SLOT: OnceLock<PetHubSlot> = OnceLock::new();

/// gateway 装配期取桌宠枢纽（B2 桌宠通道桥与事件接线消费——接线前 allow
/// dead_code，勿摘）。
#[allow(dead_code)]
pub fn pet_hub() -> Option<&'static Arc<ConsumerHub>> {
    PET_HUB_SLOT.get().map(|s| &s.hub)
}

/// 桌宠消费方（[`WsConsumer`] 实现）：token 恒时校验 + 帧移交枢纽。
pub struct PetConsumer {
    token: String,
    hub: Arc<ConsumerHub>,
}

impl PetConsumer {
    pub fn new(token: String, hub: Arc<ConsumerHub>) -> Self {
        Self { token, hub }
    }
}

impl WsConsumer for PetConsumer {
    fn role(&self) -> &str {
        PET_CONSUMER_ROLE
    }

    fn authenticate(&self, token: &str) -> bool {
        nemesis_utils::verify_token(token, &self.token)
    }

    fn on_frame(&self, ctx: &ConsumerCtx, raw: &str) {
        self.hub.on_upstream(&ctx.session_id, &ctx.sink, raw);
    }

    fn on_connect(&self, ctx: &ConsumerCtx) {
        // auth 成功即入账——桌宠是被动消费方（auth 后只挂机等下行命令，
        // 心跳 Ping 不是 Text 帧不触发 on_frame），惰性登记对它永不生效
        // （2026-12-26 B2 活体验收抓出的死等缺陷：hub 恒空 → 下行恒
        // `no active consumer connection`）。重连替换由 register 异 session
        // 臂承担（旧 pending 就地失败化）。
        self.hub.register(&ctx.session_id, ctx.sink.clone());
    }

    fn on_disconnect(&self, session_id: &str) {
        self.hub.on_disconnect(session_id);
    }
}

/// 反连端点 URL——**以 WebServer 真实 bind 地址为准**。桌宠与 gateway 同机：
/// 未指定地址（0.0.0.0 / `::`）→ 回环（同机恒可达）；回环或具体网卡 IP →
/// bind 到哪个地址连哪个地址（gateway.host 绑具体网卡 IP 时回环**不在**
/// 监听范围内——硬拼 127.0.0.1 会指到不可达地址）。IPv6 字面量带方括号。
/// 端口 0 = bind 结果异常（OS 分配的端口恒非 0）→ 拒绝落盘。
fn pet_ws_url(bound: SocketAddr) -> Result<String, String> {
    if bound.port() == 0 {
        return Err("WebServer 真实监听端口为 0（bind 结果异常），桌宠反连配置不落盘".to_string());
    }
    let host = match bound.ip() {
        ip if ip.is_unspecified() => {
            if ip.is_ipv6() {
                "[::1]".to_string()
            } else {
                "127.0.0.1".to_string()
            }
        }
        IpAddr::V6(v6) => format!("[{v6}]"),
        IpAddr::V4(v4) => v4.to_string(),
    };
    Ok(format!("ws://{host}:{}/ws", bound.port()))
}

/// 反连配置 JSON（壳与 pet 侧消费形状单一真相源）。
fn pet_ws_config_json(ws_url: &str, token: &str) -> String {
    serde_json::json!({ "ws": ws_url, "token": token }).to_string()
}

/// 反连配置文件路径（插件自有配置目录派生——壳与 pet 两侧同源同一目录）。
fn pet_ws_config_path(workspace: &Path, plugin_name: &str) -> PathBuf {
    nemesis_plugin::native_plugin_owned_config_dir(workspace, plugin_name).join(PET_WS_CONFIG_FILE)
}

/// 随机 hex token（32B = 64 hex 字符）。getrandom 硬失败 = 拒绝生成弱凭据
/// （cluster generate_token / events_tool random_hex 先例——随机源不可用
/// 时诚实地拒绝，不回退弱源）。
fn random_hex_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes)
        .map_err(|e| format!("系统随机源不可用（getrandom 失败: {e}），拒绝生成弱凭据"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// 装配产物（build 不触任何进程级槽、不碰盘——可测试）。
pub struct PetLinkComponents {
    pub hub: Arc<ConsumerHub>,
    pub registry: Arc<ConsumerRegistry>,
    /// 反连配置文件路径（壳 env 注入值与其同源；内容由 [`publish_pet_link`]
    /// 在 WebServer bind 后写入）。
    pub ws_config_path: PathBuf,
    /// 反连 token（消费方校验源）。
    pub token: String,
}

/// 构建桌宠反连链路：token 生成 → 枢纽/消费方/注册表构造。**不落盘**——
/// 端点地址此刻未知（见模块头「端点以真实 bind 地址为准」）。失败 = 桌宠
/// 反连不可用（调用点 warn 继续，gateway 不被可选件绑架——Sandboxie 先例）。
pub fn build_pet_link(workspace: &Path, plugin_name: &str) -> Result<PetLinkComponents, String> {
    let token = random_hex_token()?;
    let hub = Arc::new(ConsumerHub::new());
    let registry = Arc::new(ConsumerRegistry::new());
    registry
        .register(Arc::new(PetConsumer::new(token.clone(), hub.clone())))
        .map_err(|e| format!("桌宠消费方注册失败: {e}"))?;

    Ok(PetLinkComponents {
        hub,
        registry,
        ws_config_path: pet_ws_config_path(workspace, plugin_name),
        token,
    })
}

/// 写反连配置文件（原子写——pet 每次重连重读，裸写的截断/半写窗口会让
/// pet 读到空文件或半截 JSON；gateway.json 同面同口径）。返回端点 URL。
fn write_pet_link_file(link: &PetLinkFile, bound: SocketAddr) -> Result<String, String> {
    let ws_url = pet_ws_url(bound)?;
    // token 是凭据：对齐 gateway.json / config.* 凭据面统一 0o600（config
    // 家族口径——pet 同用户读取不受影响）。
    nemesis_utils::write_file_atomic(
        &link.ws_config_path.to_string_lossy(),
        pet_ws_config_json(&ws_url, &link.token).as_bytes(),
        0o600,
    )
    .map_err(|e| format!("反连配置写入失败 {}: {e}", link.ws_config_path.display()))?;
    Ok(ws_url)
}

/// 以 WebServer 真实监听地址发布反连配置（bind 成功后调用一次）。
/// 未装配（桌宠通道禁用）= `Ok(false)` 非错误；已装配 = 落盘并 `Ok(true)`。
fn publish_to_slot(slot: Option<&PetHubSlot>, bound: SocketAddr) -> Result<bool, String> {
    let Some(slot) = slot else {
        return Ok(false);
    };
    let ws_url = write_pet_link_file(&slot.link, bound)?;
    tracing::info!(
        "[pet_hub] 桌宠反连配置已发布 {}（端点 {}）",
        slot.link.ws_config_path.display(),
        ws_url
    );
    Ok(true)
}

/// [`publish_to_slot`] 的进程槽入口（gateway Step 17 bind 结果处调用）。
pub fn publish_pet_link(bound: SocketAddr) -> Result<bool, String> {
    publish_to_slot(PET_HUB_SLOT.get(), bound)
}

/// 安装装配产物：注册表注入 nemesis-web 静态槽 + 枢纽入进程槽 + 消费方
/// 请求调用器注入 host vtable（B2 壳 tools 经 `request_consumer` 调）。
/// 幂等容忍重复装配（loud warn 保留首个——gateway 生命周期内装配一次）。
pub fn install_pet_link(components: &PetLinkComponents, plugin_name: &str) {
    set_consumer_registry(components.registry.clone());

    let slot = PetHubSlot {
        plugin_name: plugin_name.to_string(),
        hub: components.hub.clone(),
        link: PetLinkFile {
            ws_config_path: components.ws_config_path.clone(),
            token: components.token.clone(),
        },
    };
    if PET_HUB_SLOT.set(slot).is_err() {
        tracing::warn!("[pet_hub] 桌宠反连枢纽已装配，重复装配保留首个实例");
    }

    nemesis_plugin::set_consumer_request_invoker(Some(Arc::new(
        |plugin: &str, payload: &str, timeout_ms: u64| {
            dispatch_to_slot(
                PET_HUB_SLOT.get(),
                plugin,
                payload,
                Duration::from_millis(timeout_ms),
            )
        },
    )));
}

/// 消费方请求投递（host vtable `request_consumer` 的注入侧实现）。
/// plugin_name 校验路由（未装配/未注册名诚实拒绝，不跨消费方误路由）；
/// fresh current-thread runtime block_on（host_download_file_impl 先例——
/// FFI 调用线程不保证在 runtime 上下文，不得假定调用方 runtime）。
/// 超时同时约束入队背压与响应等待（枢纽 request 单超时语义）。
fn dispatch_to_slot(
    slot: Option<&PetHubSlot>,
    plugin_name: &str,
    payload: &str,
    timeout: Duration,
) -> Result<String, String> {
    let Some(slot) = slot else {
        return Err("consumer link not assembled".to_string());
    };
    if plugin_name != slot.plugin_name {
        return Err(format!("no consumer hub for plugin '{plugin_name}'"));
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("runtime build failed: {e}"))?;
    rt.block_on(slot.hub.request(payload, timeout))
}

// ---------------------------------------------------------------------------
// B2：桌宠通道桥（下行适配器 + 上行事件闭包）
// ---------------------------------------------------------------------------

/// 桌宠通道下行适配器（B2）：把 nemesis-channels 桌宠通道的下行请求
/// （chat_show）转发到 [`ConsumerHub`]（reqId 配对）。落 gateway 侧而非
/// nemesis-channels——依赖倒置（nemesis-channels 分层不得依赖 nemesis-web，
/// 本 crate 两者都可见）。
struct HubPetDownlink {
    hub: Arc<ConsumerHub>,
}

impl nemesis_channels::desktoppet::PetBridgeDownlink for HubPetDownlink {
    fn request<'a>(
        &'a self,
        payload: &'a str,
        timeout: Duration,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + 'a>>
    {
        Box::pin(self.hub.request(payload, timeout))
    }

    fn has_connection(&self) -> bool {
        self.hub.has_connection()
    }
}

/// 接线桌宠通道桥（B2）：下行注入适配器 + 上行挂 hub 事件闭包。
/// web_init 在 install_pet_link 成功臂调用（反连枢纽已入槽）。
/// **上行惰性解引用**：hub 事件闭包 set 一次、每次事件现读
/// `desktoppet::event_emitter()` 槽——通道构建（init_channels）在此之后，
/// 闭包不能在装配期抓死通道注入器；通道未启动（槽 None）= 帧诚实丢弃
/// （与旧 TCP 未连接语义一致）。通道 stop/start 换注入器自动跟随。
pub fn connect_pet_channel_bridge(hub: &Arc<ConsumerHub>) {
    nemesis_channels::desktoppet::set_downlink(Arc::new(HubPetDownlink { hub: hub.clone() }));
    hub.set_event_handler(Arc::new(|line: &str| {
        if let Some(em) = nemesis_channels::desktoppet::event_emitter() {
            em(line);
        }
    }));
    tracing::info!("[pet_hub] 桌宠通道桥已接线（下行适配器 + 上行事件闭包）");
}

#[cfg(test)]
mod tests;

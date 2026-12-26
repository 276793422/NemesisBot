//! WS 消费方注册表——连接级 role 分发（统一通道反连基建，2026-12-25）。
//!
//! **目标形态（用户拍板）**：dashboard 的 WS 端点是唯一入口，任何进程内
//! 外的 UI 消费方（桌宠 / 插件 UI / 未来第三 UI）经「auth 帧声明 role +
//! 消费方自带凭据校验」接入——鉴权走统一首帧协议
//! （[`nemesis_utils::ws_first_auth`]），鉴权通过后帧分发按 role 移交给
//! 消费方回调。未来新增消费方 = 实现本 trait + gateway 装配期注册，
//! 端点/协议/鉴权框架零改动。
//!
//! **移交语义（帧分发移交，非整连接移交）**：连接循环（shutdown/ping/
//! touch/断开清理/逐出）留在统一 [`crate::websocket_handler::handle_websocket`]
//! ——只有 `Message::Text` 帧读取后的分发按会话的
//! [`crate::session::AuthMethod::Consumer`] 短路移交 [`WsConsumer::on_frame`]。
//! 消费方自跑循环会重复 shutdown 语义且容易漏关停。
//!
//! **注册表槽（进程级单例）**：消费方注册表是 gateway 级单例（一个
//! gateway 一份），走 `OnceLock` 静态槽——gateway 装配期
//! [`set_consumer_registry`] 一次，[`verify_first_frame_auth`]（自由函数，
//! 只有 `&AppState` 可达）经 [`consumer_registry`] 直读。放 AppState
//! 字段会污染 200+ 个测试构造点（全字段列举无 spread）；静态槽测试
//! 串扰为零（set 点只在 gateway main，nemesis-web 测试不触）——
//! `plugins_wasm::set_tool_sync_hook` 同款先例。

use std::sync::{Arc, OnceLock, RwLock};

use crate::websocket_handler::SendQueue;

/// 消费方连接上下文（每连接一份）。
///
/// `sink` 是该连接的下行写口（SendQueue 单写者纪律与 dashboard 会话
/// 同源）——消费方经它向对端进程回写帧（动作回执/命令下发）。
pub struct ConsumerCtx {
    /// 会话 id（日志/断开对账用）。
    pub session_id: String,
    /// 下行帧写口（线程安全，写失败即连接死）。
    pub sink: Arc<SendQueue>,
}

/// WS 消费方 trait——统一通道的消费端接口。
///
/// 实现方各自承担：
/// - `role`：auth 帧 `role` 字段的匹配键（注册表按此路由）；
/// - `authenticate`：本消费方的凭据校验（各消费方各管各的校验源——
///   一次性 token / 票据 / 静态密钥形态自定；推荐实现内部走
///   [`nemesis_utils::verify_token`] 恒时比较）；
/// - `on_frame`：上行文本帧移交（连接循环内同步调用——**不得阻塞**
///   长任务，重活内部自行 spawn；帧顺序保证）；
/// - `on_disconnect`：断开通知（连接清理路径，同步调用；消费方在此
///   收拾每连接状态）。
pub trait WsConsumer: Send + Sync + 'static {
    /// auth 帧 `role` 字段匹配键（如 `"desktoppet"`）。
    fn role(&self) -> &str;

    /// 本消费方的凭据校验。`true` = 通过（连接建立为
    /// [`crate::session::AuthMethod::Consumer`] 会话）。
    fn authenticate(&self, token: &str) -> bool;

    /// 上行文本帧移交（原样字节，协议语义归消费方）。
    fn on_frame(&self, ctx: &ConsumerCtx, raw: &str);

    /// 连接建立通知（auth 成功、会话创建后同步调用一次；重连 = 新会话 =
    /// 再次调用）。
    ///
    /// **登记语义**：消费方在此时把连接入账（枢纽 register）——auth 成功 =
    /// 消费方在场，不依赖对端先上行首帧。B2 活体验收抓出的死等缺陷
    /// （2026-12-26）：惰性登记只在 `on_frame` 驱动，被动消费方（桌宠 auth
    /// 后只挂机等下行命令，心跳 Ping 不是 Text 帧）永不触发登记 → 下行
    /// request 恒 `no active consumer connection`。默认空实现 = 不需要
    /// 每连接状态的消费方零负担。
    fn on_connect(&self, _ctx: &ConsumerCtx) {}

    /// 连接断开通知（session 清理时同步调用）。
    fn on_disconnect(&self, session_id: &str);
}

/// 消费方注册表：role → 消费方（gateway 装配期注册）。
pub struct ConsumerRegistry {
    entries: RwLock<Vec<Arc<dyn WsConsumer>>>,
}

impl Default for ConsumerRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ConsumerRegistry {
    pub fn new() -> Self {
        Self {
            entries: RwLock::new(Vec::new()),
        }
    }

    /// 注册消费方。同 role 重复注册 = loud 拒绝（装配 bug 不静默覆盖）。
    pub fn register(&self, consumer: Arc<dyn WsConsumer>) -> Result<(), String> {
        let mut entries = self
            .entries
            .write()
            .map_err(|_| "consumer registry poisoned".to_string())?;
        if entries.iter().any(|c| c.role() == consumer.role()) {
            return Err(format!(
                "ws consumer role '{}' already registered",
                consumer.role()
            ));
        }
        entries.push(consumer);
        Ok(())
    }

    /// 按 role 查消费方。
    pub fn find(&self, role: &str) -> Option<Arc<dyn WsConsumer>> {
        self.entries
            .read()
            .ok()?
            .iter()
            .find(|c| c.role() == role)
            .cloned()
    }
}

static CONSUMER_REGISTRY: OnceLock<Arc<ConsumerRegistry>> = OnceLock::new();

/// gateway 装配期注册进程级消费方注册表（一次）。
///
/// 二次调用 = 装配 bug：保留首个实例并 loud warn（不 panic——已跑起来
/// 的 gateway 不能因重复装配死掉）。
pub fn set_consumer_registry(registry: Arc<ConsumerRegistry>) {
    if CONSUMER_REGISTRY.set(registry).is_err() {
        tracing::warn!("[WsConsumer] consumer registry 已装配，重复 set 保留首个实例");
    }
}

/// 读进程级消费方注册表。None = 未装配（headless/测试/引导态）——
/// role 臂在此形态下诚实拒绝（不回落 dashboard 臂，防引导态任意
/// token 借 role 形态钻进 dashboard 全权会话——插件 UI 臂 P0.6 同款
/// 「注册表先查」纪律）。
pub fn consumer_registry() -> Option<&'static Arc<ConsumerRegistry>> {
    CONSUMER_REGISTRY.get()
}

/// role 臂裁决内核（注册表由调用方注入——生产传 [`consumer_registry`]，
/// 测试直接传 `None`/`Some` 隔离静态槽：OnceLock 进程级先设不可清，
/// 直接驱动 `verify_first_frame_auth` 无法测「注册表缺席」臂）。
///
/// 判序：注册表缺席 → 未知 role → 凭据不过。三败因独立留痕
/// （调用方按返回值 loud warn），通过 = `Ok(())`。
pub(crate) fn authenticate_consumer_role(
    registry: Option<&ConsumerRegistry>,
    role: &str,
    token: &str,
) -> Result<(), &'static str> {
    let Some(registry) = registry else {
        return Err("consumer registry not assembled");
    };
    let Some(consumer) = registry.find(role) else {
        return Err("unknown consumer role");
    };
    if !consumer.authenticate(token) {
        return Err("consumer authentication failed");
    }
    Ok(())
}

#[cfg(test)]
mod tests;

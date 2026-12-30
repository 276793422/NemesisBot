//! NemesisBot - Channel System
//!
//! Channel adapters for message I/O between external services and the agent engine.
//! Provides a unified `Channel` trait, a `ChannelManager` for lifecycle management,
//! and concrete implementations for various messaging platforms.

/// SEC-002 Debug 脱敏共享件（BUG-20261111-068）：带凭据字段的通道配置
/// 结构手写 Debug 宏 + helper，禁止 derive(Debug)。
mod debug_redact;

/// SEC-002 Debug 脱敏回归（BUG-20261111-068）：通道配置结构 Debug 输出
/// 不落明文凭据（每测试按同款通道 feature 门控）。
#[cfg(test)]
mod debug_redact_tests;

/// 通道去重缓存超限淘汰（BUG-20261211-016）：「按插入序淘汰最旧、保留
/// 最新」的单一真相源——std HashMap 迭代序随进程随机种子漂移，裸
/// `keys().take(n)` 淘汰的是随机的一半。
///
/// 随消费方门控（BUG-20261211-017）：调用方全部住在 feature 门后
/// （email/mastodon/nostr/tencent），而本模块是 private mod +
/// `pub(crate) fn`——默认 feature 面下无人可达即 dead_code 真红（与
/// `pub mod http_min` 的「恒编译」豁免不同：pub 项对外可达不算死）。
#[cfg(any(
    feature = "email",
    feature = "mastodon",
    feature = "nostr",
    feature = "tencent"
))]
mod dedup_cache;

/// 手写 webhook 服务器的最小 HTTP 请求有界重组读（BUG-20261126-106）：
/// wechat/line 手写 `handle_connection` 共用的单一真相源，单次 read 不耐
/// TCP 分段的根修。恒编译（消费方按各自 feature 门控，本模块零依赖开销）。
pub mod http_min;

/// 入站回调重放防护共享件（BUG-20261230-001）：wechat/wecom 统一闸
/// （时效窗 + nonce 去重）与 line 事件 ID 去重共用的原语。恒编译
/// （消费方按各自 feature 门控，本模块零依赖开销）。
pub mod replay_guard;

pub mod base;
pub mod manager;
pub mod rpc_channel;
/// B73 通用出站分段器：manager 派发环投递前按通道限长分段（三族单位 /
/// 默认高置信表 / 自带分段通道豁免）。恒编译——消费面是 manager 的
/// split_limits 存储，配置缺席时零行为差异。
pub mod splitter;
/// B73 分段器单测（三族边界 / 段落优先 / 硬切 / 默认表 / 豁免名单）。
#[cfg(test)]
mod splitter_tests;
pub mod web;
// webhook 入站通道随 `webhook` feature 门控（IoT 最小包关——无外部
// webhook 推送消费面；默认开 = 全量构建行为不变）。
// ⚠ 未接线保留件（2026-11-18 用户裁定）：生产装配面全缺是有意现状，
// 不删、暂不接线，未来会有用；与 events 系统的活 webhook 重名不同物，
// 详见 webhook_inbound.rs 模块头注记。
#[cfg(feature = "webhook")]
pub mod webhook_inbound;
#[cfg(feature = "websocket")]
pub mod websocket;

// Platform channels (optional, enabled via Cargo features)
#[cfg(feature = "telegram")]
pub mod telegram;
#[cfg(feature = "telegram")]
pub mod telegram_commands;

#[cfg(feature = "discord")]
pub mod discord;

#[cfg(feature = "slack")]
pub mod slack;

#[cfg(feature = "whatsapp")]
pub mod whatsapp;

#[cfg(feature = "feishu")]
pub mod feishu;

#[cfg(feature = "dingtalk")]
pub mod dingtalk;

#[cfg(feature = "tencent")]
pub mod qq;

#[cfg(feature = "email")]
pub mod email;

#[cfg(feature = "matrix")]
pub mod matrix;

#[cfg(feature = "irc")]
pub mod irc;

#[cfg(feature = "signal")]
pub mod signal;

#[cfg(feature = "mastodon")]
pub mod mastodon;

#[cfg(feature = "bluesky")]
pub mod bluesky;

#[cfg(feature = "onebot")]
pub mod onebot;

// Wave 3：五新通道——feature 默认关，mod 声明先行开桩
//（实现按工作流填充各自文件/目录，共享注册面不再并行改动）。
#[cfg(feature = "wecom")]
pub mod wecom;

#[cfg(feature = "mattermost")]
pub mod mattermost;

#[cfg(feature = "nostr")]
pub mod nostr;

#[cfg(feature = "mqtt")]
pub mod mqtt;

#[cfg(feature = "wechat")]
pub mod wechat;

#[cfg(feature = "external")]
pub mod external;

#[cfg(feature = "maixcam")]
pub mod maixcam;

#[cfg(feature = "line")]
pub mod line;

// 桌宠对话通道（2026-12-20）：gateway 侧 TCP 客户端，直连桌宠执行体
// 行协议端口；对话窗上行 chat → InboundMessage，bot 回复下行 chat_show。
// feature 默认开（2026-12-21 拍板修正：桌宠聊天唯一链路 = 产品形态必备，
// 不再属增值面；注释曾失实默认关——BUG-20261226-013）。
#[cfg(feature = "desktoppet")]
pub mod desktoppet;

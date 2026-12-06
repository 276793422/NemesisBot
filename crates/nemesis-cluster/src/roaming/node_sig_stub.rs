//! node_sig 裁剪态 shim（批 0 编译裁剪，2026-12-06）。
//!
//! `compliance` feature 关闭时以本 shim 顶替真实现同名模块。语义 =
//! **W1-W6 增强包之前的集群旧行为**：
//! - 出站恒不签：[`NodeSigSigner::from_key_file`] 诚实报错（无装配路径——
//!   gateway 装配点同挂 cfg），[`NodeSigSigner::sign_for_request`] 恒 Err
//!   （防御性：类型面公开，不可达路径也不撒谎）；
//! - 入站恒过：[`NodeSigPolicy::check`] 恒 `Ok(())`——mode/时窗/钉存钥
//!   裁剪态全部不消费（`NodeSigConfig` typed 段保留 round-trip，键不抹）；
//! - [`extract_sig`] **保留真行为**（纯摘键函数）：rpc/server dispatch 对
//!   签名键无条件摘除是 wire 兼容契约（handler 永不见 `_node_sig`），
//!   与合规增强无关——裁剪态照常摘，旧对端发来的签名载荷不泄进 handler；
//! - 纯函数面（canonical/digest/parse/sign/verify 原语）逐字节保留：
//!   依赖（p256/sha2/hex）由 mandate 共享恒在，API 面零漂移；
//! - 类型面（NodeSigBody/NodeSigEnvelope/NodeSigViolation）逐字节保留：
//!   client/server 槽位字段与装配签名零织入。
//!
//! 恒静默纪律：不 warn 不 report degraded——裁剪态是用户显式关闭，运行期
//! 噪音只会误导（storage_enc/alert shim 同纪律）。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use sha2::Digest;

use super::mandate::{MandateKeyFile, p256_sign, p256_verify, verifying_key_from_hex};

// ---------------------------------------------------------------------------
// Wire 形态（逐字节保留 = 真实现同构）
// ---------------------------------------------------------------------------

/// 载荷内签名键（`payload["_node_sig"]`）。
pub const PAYLOAD_KEY: &str = "_node_sig";

/// 节点签名体（规范化字节的统一定义）。字段声明序即 wire 序。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeSigBody {
    /// 协议版本（当前恒 1）。
    pub v: u32,
    /// 声明的发送方身份。
    pub from: String,
    /// 目标身份。
    pub to: String,
    /// 请求 id。
    pub id: String,
    /// action 字符串。
    pub action: String,
    /// 签发时刻（unix secs）。
    pub ts: u64,
    /// 载荷摘要。
    pub ph: String,
}

/// 节点签名信封（body 内联 + sig 追尾）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeSigEnvelope {
    #[serde(flatten)]
    pub body: NodeSigBody,
    /// ECDSA P-256 签名（64B r||s 的 128 hex 小写）。
    pub sig: String,
}

// ---------------------------------------------------------------------------
// 摘取 / 规范化 / 摘要（真行为——wire 兼容契约）
// ---------------------------------------------------------------------------

/// 摘出并移除载荷内的节点签名键（真实现同构：dispatch 无条件先摘——
/// handler 永见不到 `_node_sig` 是 wire 契约，不是合规增强行为）。
pub fn extract_sig(payload: &mut serde_json::Value) -> Option<serde_json::Value> {
    let obj = payload.as_object_mut()?;
    obj.remove(PAYLOAD_KEY)
}

/// 签名体规范化字节（真实现同构）。
pub fn canonical_bytes(body: &NodeSigBody) -> Result<Vec<u8>, String> {
    serde_json::to_vec(body).map_err(|e| format!("node_sig canonical serialize: {e}"))
}

/// 载荷摘要 = hex(SHA-256(serde_json::to_vec(payload)))（真实现同构）。
pub fn payload_digest_hex(payload: &serde_json::Value) -> Result<String, String> {
    let bytes = serde_json::to_vec(payload).map_err(|e| format!("payload serialize: {e}"))?;
    Ok(hex::encode(sha2::Sha256::digest(&bytes)))
}

/// 签发节点签名信封（真实现同构：纯函数，依赖 mandate 恒在；生产不可达
/// ——signer 装配点同挂 cfg）。
pub fn sign_node_sig(
    body: &NodeSigBody,
    sk: &p256::ecdsa::SigningKey,
) -> Result<NodeSigEnvelope, String> {
    let canonical = canonical_bytes(body)?;
    let digest = sha2::Sha256::digest(&canonical);
    let sig = p256_sign(sk, &digest);
    Ok(NodeSigEnvelope {
        body: body.clone(),
        sig: hex::encode(sig),
    })
}

/// 从 wire Value 解析信封（真实现同构）。
pub fn parse_envelope(value: &serde_json::Value) -> Result<NodeSigEnvelope, NodeSigViolation> {
    if !value.is_object() {
        return Err(NodeSigViolation::Malformed("节点签名不是 JSON 对象".into()));
    }
    let env: NodeSigEnvelope = serde_json::from_value(value.clone())
        .map_err(|e| NodeSigViolation::Malformed(format!("字段形态: {e}")))?;
    if env.body.v != 1 {
        return Err(NodeSigViolation::Malformed(format!(
            "未知协议版本 v={}",
            env.body.v
        )));
    }
    Ok(env)
}

/// 纯密码学验证（真实现同构；生产不可达——policy 恒过短路）。
pub fn verify_node_sig(
    env: &NodeSigEnvelope,
    pinned_pubkey_hex: &str,
) -> Result<(), NodeSigViolation> {
    let sig_bytes = hex::decode(env.sig.trim())
        .ok()
        .and_then(|v| <[u8; 64]>::try_from(v).ok());
    let Some(sig) = sig_bytes else {
        return Err(NodeSigViolation::Malformed(
            "sig 非法（应 128 hex = 64B r||s）".into(),
        ));
    };
    let vk = verifying_key_from_hex(pinned_pubkey_hex).map_err(NodeSigViolation::Malformed)?;
    let canonical = canonical_bytes(&env.body).map_err(NodeSigViolation::Malformed)?;
    let digest = sha2::Sha256::digest(&canonical);
    if !p256_verify(&vk, digest.as_slice(), &sig) {
        return Err(NodeSigViolation::BadSignature);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// A 端签名器（裁剪态：无装配路径）
// ---------------------------------------------------------------------------

/// A 端节点签名器 shim。`from_key_file` 恒 Err（gateway 装配点同挂 cfg，
/// 生产无构造路径；公开类型面的防御性语义也诚实报错不撒谎）。
#[derive(Clone, Debug)]
pub struct NodeSigSigner {
    /// 公钥指纹（hex 小写）。
    pub key_fp: String,
    /// 公钥（130 hex SEC1 uncompressed）。
    pub public_key: String,
}

impl NodeSigSigner {
    /// 裁剪态恒 Err：子系统未编译，出站请求不签名（旧行为）。
    pub fn from_key_file(_kf: &MandateKeyFile) -> Result<Self, String> {
        Err("node_sig 子系统未编译（合规增强裁剪态）：出站请求不签名".into())
    }

    /// 裁剪态恒 Err：签名体按真实现签名绑定（类型面零漂移）。
    pub fn sign_for_request(
        &self,
        _from: &str,
        _to: &str,
        _id: &str,
        _action: &str,
        _payload: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        Err("node_sig 子系统未编译（合规增强裁剪态）：出站请求不签名".into())
    }
}

// ---------------------------------------------------------------------------
// B 端前置闸（裁剪态：恒过 = 旧行为）
// ---------------------------------------------------------------------------

/// B 端节点签名校验策略 shim：[`check`](NodeSigPolicy::check) 恒 `Ok(())`
/// ——mode/时窗/trust.toml 钉存钥全部不消费（W1-W6 之前的旧行为：
/// AEAD + token 之上无 per-request 身份验证）。字段面与真实现一致
/// （装配点构造路径保持编译通过；gateway 装配点同挂 cfg，生产不注入）。
pub struct NodeSigPolicy {
    /// workspace（真实现为 trust.toml 钉存钥根；裁剪态不消费）。
    pub workspace: PathBuf,
    /// posture（config `[node_sig].mode` 解析产物；typed 段保留 round-trip，
    /// 裁剪态运行期不消费）。
    pub mode: crate::config_loader::NodeSigMode,
    /// 每请求签名时窗（秒；裁剪态不消费）。
    pub window_secs: u64,
}

impl NodeSigPolicy {
    /// 装配期构造（字段面零漂移）。
    pub fn new(
        workspace: PathBuf,
        mode: crate::config_loader::NodeSigMode,
        window_secs: u64,
    ) -> Self {
        Self {
            workspace,
            mode,
            window_secs,
        }
    }

    /// B 端裁决：恒放行（旧行为——无验证）。
    pub fn check(
        &self,
        _claimed_from: &str,
        _to: &str,
        _id: &str,
        _action: &str,
        _payload: &serde_json::Value,
        _sig_value: Option<&serde_json::Value>,
        _now: u64,
    ) -> Result<(), NodeSigViolation> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// 违例分类（类型面逐字节保留 = 真实现同构）
// ---------------------------------------------------------------------------

/// 节点签名校验失败分类（Display 文案与真实现逐字节一致）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeSigViolation {
    /// 形态非法。
    Malformed(String),
    /// 签发节点密钥已被吊销。
    Revoked,
    /// 本地无钉存钥。
    NoPinnedKey,
    /// 信任簿在场但不可读。
    TrustBookUnreadable,
    /// 签名验不过。
    BadSignature,
    /// 签名体.from ≠ wire.from。
    FromMismatch,
    /// 签名体.to ≠ wire.to。
    ToMismatch,
    /// 签名体.id ≠ wire.id。
    IdMismatch,
    /// 签名体.action ≠ wire.action。
    ActionMismatch,
    /// 载荷摘要不匹配。
    PayloadMismatch,
    /// 签名时间未生效。
    NotYetValid { ts: u64, now: u64 },
    /// 已过期。
    Expired { ts: u64, now: u64 },
}

impl std::fmt::Display for NodeSigViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Malformed(d) => write!(f, "节点签名拒绝: 形态非法（{d}）"),
            Self::Revoked => write!(f, "节点签名拒绝: 签发节点密钥已吊销"),
            Self::NoPinnedKey => write!(f, "节点签名拒绝: 无钉存公钥（等待 announce 分发）"),
            Self::TrustBookUnreadable => write!(
                f,
                "节点签名拒绝: 信任簿 trust.toml 在场但不可读（损坏/编码非法）——验签基础设施失效，修复或删除 trust.toml 后恢复"
            ),
            Self::BadSignature => write!(f, "节点签名拒绝: 签名验证失败"),
            Self::FromMismatch => {
                write!(
                    f,
                    "节点签名拒绝: from 绑定不匹配（声明身份与签名身份不一致）"
                )
            }
            Self::ToMismatch => write!(f, "节点签名拒绝: to 绑定不匹配"),
            Self::IdMismatch => write!(f, "节点签名拒绝: 请求 id 绑定不匹配"),
            Self::ActionMismatch => write!(f, "节点签名拒绝: action 绑定不匹配"),
            Self::PayloadMismatch => write!(f, "节点签名拒绝: 载荷摘要不匹配（载荷被篡改）"),
            Self::NotYetValid { ts, now } => {
                write!(f, "节点签名拒绝: 时间未生效（ts={ts} > now={now}+容差）")
            }
            Self::Expired { ts, now } => {
                write!(f, "节点签名拒绝: 已过期（ts={ts}+window <= now={now}）")
            }
        }
    }
}

/// 裁剪态行为契约测试（本 shim 只在 compliance-off 编译——测试自动跟随
/// 正确状态；真实现测试在 node_sig/ 下，两态互斥不重复跑）。显式
/// `#[path]` 钉死子模块位置（同族预防：本文件经 mod.rs 的
/// `#[path = "node_sig_stub.rs"]` 装载，rustfmt 对 path 装载模块的子
/// 目录推导与 rustc 不一致——alert_stub/storage_enc_stub 同批实录
/// 「failed to resolve mod tests」卡死 cargo fmt）。
#[cfg(test)]
#[path = "node_sig_stub/tests.rs"]
mod tests;

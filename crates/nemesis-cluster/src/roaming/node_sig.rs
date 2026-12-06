//! #34：节点签名（传输层短效令牌——每请求 P2P 自签）——数据形态与
//! 密码学内核（纯函数层；wire 接线在 rpc/client（A 端每请求签名注入）
//! 与 rpc/server（B 端 dispatch 单一漏斗验签））。
//!
//! 评估报告原文语义：「节点启动用长期凭据向 master 换短效 JWT，RPC 互验
//! 签名」——集群是 P2P 拓扑（无强制 master），适配为**每请求自签**：每节点
//! 用自身身份钥（复用 mandate_key.json，P-256）对每条出站 RPC request 帧
//! 签名，收端用 announce 分发 + trust.toml TOFU 钉存的公钥验签——同等安全
//! 属性（`WireMessage.from` 密码学可验证），去掉换发协议与 master 单点。
//! **设计偏差（交付报告注记）**：① master 换发短效 JWT → P2P 每请求自签
//! （ts 时窗承担「短效」语义）；② vault 存长期凭据 → mandate_key.json
//! 0600 文件（mandate 先例既成形态，密钥不进 workspace/仓库红线不变）。
//!
//! 威胁模型：AEAD 保护帧机密性/完整性，但 token 是集群共享的——任意持有
//! token 的进程可声明任意 `from` 冒充既有节点（审计归因污染 / peer_chat
//! sender_id 复合键会话串台 / 任务归属伪造 / 拓扑欺骗）。本模块使 from
//! 可验证：签名体绑定 (from,to,id,action,ph,ts)，ph = 剥签名后载荷的
//! SHA-256（载荷篡改即 PayloadMismatch）。
//!
//! **诚实边界（交付报告注记）**：
//! - 只验 request 帧——response/error 由 AEAD + id 关联匹配覆盖；
//! - 不防 token 持有者在时窗内的重放（ts 时窗只限重放面，不消灭）；
//! - 不防裸 token 泄露后注入**新**身份（准入问题，非身份问题——新身份
//!   无钉存钥，require 模式拒 / verify 模式放行是既有 regime 语义）；
//! - ping 免验：roaming 会话池心跳 ping 是裸帧路径（不过 dispatch 咽喉，
//!   `WireMessage::new_request` 直发），且 ping 无业务载荷、不触碰服务端
//!   拓扑状态（拓扑学习在 announce 面，G2 探针确认走 A 端自身连接）——
//!   伪造 ping 效应上限 = 换一个 pong；require 验 ping 会把心跳/探针活性
//!   链路打断（自伤）。G2 健康探针走 RpcClient dispatch（带真 from），
//!   正常被签，无需豁免。
//! - Go 节点不签不验（wire 兼容共存；verify 模式缺失放行即旧节点兼容）。
//!
//! 摘要语义单源声明（mandate 同纪律）：签名体规范化字节 =
//! `serde_json::to_vec(&NodeSigBody)`（derive 声明序，字段重排 = 破坏性
//! 变更）；载荷摘要 = SHA-256(`serde_json::to_vec(剥签名后载荷)`)。签发
//! 与验证两侧同走 serde_json Value 往返（同 build 内字节确定——BTreeMap
//! 排序或 preserve_order 插入序皆成立，mandate canonical 同前提）。
//! **全部字段必填（无 serde default）**——缺失字段 = Malformed 拒，不做
//! 缺省猜测（canonical roundtrip 前提，mandate 同纪律）。

use std::path::PathBuf;
use std::sync::Arc;

use p256::ecdsa::SigningKey;
use serde::{Deserialize, Serialize};
use sha2::Digest;

use super::mandate::{
    CLOCK_SKEW_TOLERANCE_SECS, MandateKeyFile, key_fp_hex, now_unix, p256_sign, p256_verify,
    signing_key_from_hex, verifying_key_from_hex,
};
use super::trust::{MandateKeyVerdict, mandate_key_state};

// ---------------------------------------------------------------------------
// Wire 形态
// ---------------------------------------------------------------------------

/// 载荷内签名键（`payload["_node_sig"]`）。走 payload 键而非 WireMessage
/// 字段——全仓 WireMessage 结构字面量零改动（mandate `payload["mandate"]`
/// 同先例镜像）；handler 永不见该键（dispatch 摘除后才执行）。
pub const PAYLOAD_KEY: &str = "_node_sig";

/// 节点签名体（规范化字节的统一定义）。字段声明序即 wire 序。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeSigBody {
    /// 协议版本（当前恒 1；未知版本 = Malformed 拒）。
    pub v: u32,
    /// 声明的发送方身份（必须与 wire `from` 逐字节一致）。
    pub from: String,
    /// 目标身份（与 wire `to` 逐字节一致；广播为空串）。
    pub to: String,
    /// 请求 id（防跨请求移植签名）。
    pub id: String,
    /// action 字符串（与线上逐字节一致）。
    pub action: String,
    /// 签发时刻（unix secs）。Expired = now >= ts + window_secs。
    pub ts: u64,
    /// 载荷摘要：hex(SHA-256(serde_json::to_vec(剥签名后载荷)))。
    pub ph: String,
}

/// 节点签名信封（body 内联 + sig 追尾）。`#[serde(flatten)]` 保证 wire 上
/// body 字段在顶层、`sig` 最后——签发与解析共用同一形态（mandate 同）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeSigEnvelope {
    #[serde(flatten)]
    pub body: NodeSigBody,
    /// ECDSA P-256 签名（64B r||s 的 128 hex 小写）。
    pub sig: String,
}

// ---------------------------------------------------------------------------
// 摘取 / 规范化 / 摘要 / 签验原语
// ---------------------------------------------------------------------------

/// 摘出并移除载荷内的节点签名键。返回 `None` = 载荷非 JSON 对象（无法
/// 承载签名）或键缺席。dispatch 侧**无条件先摘后验**——handler 永不见
/// `_node_sig`；签的摘要按剥签名后的载荷算。
pub fn extract_sig(payload: &mut serde_json::Value) -> Option<serde_json::Value> {
    let obj = payload.as_object_mut()?;
    obj.remove(PAYLOAD_KEY)
}

/// 签名体规范化字节（**单一真相源**：签发与验证同走本函数）。
pub fn canonical_bytes(body: &NodeSigBody) -> Result<Vec<u8>, String> {
    serde_json::to_vec(body).map_err(|e| format!("node_sig canonical serialize: {e}"))
}

/// 载荷摘要 = hex(SHA-256(serde_json::to_vec(payload)))。`payload` 必须是
/// 已剥签名的载荷（调用方先 [`extract_sig`]）。
pub fn payload_digest_hex(payload: &serde_json::Value) -> Result<String, String> {
    let bytes = serde_json::to_vec(payload).map_err(|e| format!("payload serialize: {e}"))?;
    Ok(hex::encode(sha2::Sha256::digest(&bytes)))
}

/// 签发节点签名信封（body → canonical → SHA-256 → P-256 → hex）。
pub fn sign_node_sig(body: &NodeSigBody, sk: &SigningKey) -> Result<NodeSigEnvelope, String> {
    let canonical = canonical_bytes(body)?;
    let digest = sha2::Sha256::digest(&canonical);
    let sig = p256_sign(sk, &digest);
    Ok(NodeSigEnvelope {
        body: body.clone(),
        sig: hex::encode(sig),
    })
}

/// 从 wire Value 解析信封（严格形态：非对象/缺字段/类型错/未知版本 =
/// Malformed）。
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

/// 纯密码学验证（canonical → SHA-256 → P-256 验签）。绑定/时窗/钉存钥
/// 查询在 [`NodeSigPolicy::check`]（policy 层持 claimed 值与 posture）。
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
// A 端签名器
// ---------------------------------------------------------------------------

/// A 端节点签名器（gateway 装配期构造一次，注入
/// [`crate::rpc::client::RpcClient::set_node_sig_signer`]——dispatch 咽喉
/// 对每条出站请求签名）。密钥复用 mandate_key.json（每节点运行时身份）。
#[derive(Clone, Debug)]
pub struct NodeSigSigner {
    key: Arc<SigningKey>,
    /// 公钥指纹（hex 小写；`cluster status` 状态行显示用）。
    pub key_fp: String,
    /// 公钥（130 hex SEC1 uncompressed）。
    pub public_key: String,
}

impl NodeSigSigner {
    /// 从密钥文件构造。密钥文件已由 [`super::mandate::load_or_generate_mandate_key`]
    /// 校验公私一致（装配点同一次读取复用）。
    pub fn from_key_file(kf: &MandateKeyFile) -> Result<Self, String> {
        let key = Arc::new(signing_key_from_hex(&kf.private_key)?);
        Ok(Self {
            key,
            key_fp: key_fp_hex(&hex::decode(&kf.public_key).map_err(|e| format!("公钥 hex: {e}"))?),
            public_key: kf.public_key.clone(),
        })
    }

    /// 为单条出站请求签节点签名（wire Value 形态——直接进
    /// `payload["_node_sig"]`）。绑定四元组 (from,to,id,action) 必须与
    /// `wire_from_request` 产物逐字节一致（client 侧共用
    /// `wire_action_string` 单点保证）。
    pub fn sign_for_request(
        &self,
        from: &str,
        to: &str,
        id: &str,
        action: &str,
        payload: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let body = NodeSigBody {
            v: 1,
            from: from.to_string(),
            to: to.to_string(),
            id: id.to_string(),
            action: action.to_string(),
            ts: now_unix(),
            ph: payload_digest_hex(payload)?,
        };
        let env = sign_node_sig(&body, &self.key)?;
        serde_json::to_value(&env).map_err(|e| format!("node_sig envelope 序列化失败: {e}"))
    }
}

// ---------------------------------------------------------------------------
// B 端前置闸
// ---------------------------------------------------------------------------

/// B 端节点签名校验策略（gateway 装配期构造，注入 RpcServer；每请求现读
/// live 槽——装配晚于 start 也能生效）。posture（`config_loader::NodeSigMode`）
/// 装配期钉死，重启生效。
pub struct NodeSigPolicy {
    /// workspace（trust.toml 钉存钥面根；mandate 同面复用）。
    pub workspace: PathBuf,
    /// posture（config `[node_sig].mode` 解析产物）。
    pub mode: super::super::config_loader::NodeSigMode,
    /// 每请求签名时窗（秒）：Expired = now >= ts + window_secs。
    pub window_secs: u64,
    /// verify 模式钉存钥缺席（regime 休眠）放行面的限频 WARN 闸
    /// （每节点 60s 冷却；拒绝路径不限频——安全信号逐条留痕）。
    warn_gate: crate::discovery::AnnounceWarnGate,
}

impl NodeSigPolicy {
    /// 装配期构造（warn 闸 60s 冷却）。
    pub fn new(
        workspace: PathBuf,
        mode: super::super::config_loader::NodeSigMode,
        window_secs: u64,
    ) -> Self {
        Self {
            workspace,
            mode,
            window_secs,
            warn_gate: crate::discovery::AnnounceWarnGate::with_cooldown(
                std::time::Duration::from_secs(60),
            ),
        }
    }

    /// B 端裁决（dispatch 单一漏斗消费；`sig_value` 为 [`extract_sig`]
    /// 摘出的签名键值，`payload` 为剥签名后载荷）。
    ///
    /// 判定序：mode=Off → 放行；签名缺失/null：Verify → 放行（旧行为逐
    /// 字节保持）/ Require → 拒（防剥离攻击）；签名在场 → 形态 → 绑定
    /// （from/to/id/action/ph 五绑定，cheap 先行不触 IO）→ 时窗 → 钉存钥
    /// 状态（Revoked 拒 / BookUnreadable 硬拒不降级 / Absent verify 放行
    /// + 限频 warn / require 拒 / Pinned → 验签）。
    pub fn check(
        &self,
        claimed_from: &str,
        to: &str,
        id: &str,
        action: &str,
        payload: &serde_json::Value,
        sig_value: Option<&serde_json::Value>,
        now: u64,
    ) -> Result<(), NodeSigViolation> {
        if self.mode == super::super::config_loader::NodeSigMode::Off {
            return Ok(());
        }
        let sig_value = match sig_value {
            Some(v) if !v.is_null() => v,
            // 签名缺失与 null 同语义（mandate 缺失臂同形态）。
            _ => {
                return if self.mode == super::super::config_loader::NodeSigMode::Require {
                    Err(NodeSigViolation::Malformed(
                        "节点签名缺失（require 模式）".into(),
                    ))
                } else {
                    Ok(())
                };
            }
        };
        let env = parse_envelope(sig_value)?;
        // 五绑定（cheap，不触 IO；攻击流量在 IO 前就被拒出）。
        if env.body.from != claimed_from {
            return Err(NodeSigViolation::FromMismatch);
        }
        if env.body.to != to {
            return Err(NodeSigViolation::ToMismatch);
        }
        if env.body.id != id {
            return Err(NodeSigViolation::IdMismatch);
        }
        if env.body.action != action {
            return Err(NodeSigViolation::ActionMismatch);
        }
        let expected_ph = payload_digest_hex(payload).map_err(NodeSigViolation::Malformed)?;
        if env.body.ph != expected_ph {
            return Err(NodeSigViolation::PayloadMismatch);
        }
        // 时窗：未生效（对端时钟超前超过容差）/ 已过期。
        if env.body.ts.saturating_sub(CLOCK_SKEW_TOLERANCE_SECS) > now {
            return Err(NodeSigViolation::NotYetValid {
                ts: env.body.ts,
                now,
            });
        }
        if now >= env.body.ts.saturating_add(self.window_secs) {
            return Err(NodeSigViolation::Expired {
                ts: env.body.ts,
                now,
            });
        }
        // 钉存钥状态（IO——trust.toml 读）。
        let pinned = match mandate_key_state(&self.workspace, claimed_from) {
            MandateKeyVerdict::Revoked => return Err(NodeSigViolation::Revoked),
            // 簿在场但坏 = regime 已激活而基础设施失效 → 不降级（Verify/
            // Require 均拒——降级只给「簿缺席」的 regime 休眠，mandate
            // 同方向）。
            MandateKeyVerdict::BookUnreadable => return Err(NodeSigViolation::TrustBookUnreadable),
            MandateKeyVerdict::Absent => {
                return if self.mode == super::super::config_loader::NodeSigMode::Require {
                    Err(NodeSigViolation::NoPinnedKey)
                } else {
                    // verify：regime 对该对端休眠（announce 未钉/簿未激活）
                    // → 放行（旧行为），限频 warn 不刷屏。
                    if self.warn_gate.admit(claimed_from) {
                        tracing::warn!(
                            node = %claimed_from,
                            "[NodeSig] verify 模式钉存钥缺席（trust.toml 未激活/对端未钉）——放行（旧行为；管理面激活后恢复验签）"
                        );
                    }
                    Ok(())
                };
            }
            MandateKeyVerdict::Pinned(k) => k,
        };
        verify_node_sig(&env, &pinned)
    }
}

// ---------------------------------------------------------------------------
// 违例分类
// ---------------------------------------------------------------------------

/// 节点签名校验失败分类（Display 文案 = wire error reason 与审计留痕的
/// 统一定义，前缀「节点签名拒绝: 」内建）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeSigViolation {
    /// 形态非法（非对象/缺字段/版本未知/sig 非 128 hex/公钥解不出/缺失
    /// （require））。
    Malformed(String),
    /// 签发节点密钥已被吊销（trust.toml `[mandate_revoked]`，一票否决）。
    Revoked,
    /// 本地无钉存钥（簿缺席/未钉）。**policy 消费注意**：Verify 模式降级
    /// 为放行（regime 休眠）；仅 Require 硬拒（[`NodeSigPolicy::check`]
    /// Absent 臂）。
    NoPinnedKey,
    /// 信任簿 trust.toml 在场但不可读——regime 已激活而验签基础设施失效。
    /// **不做降级**（mandate 同方向）。
    TrustBookUnreadable,
    /// 签名验不过（伪造/篡改/钉存钥与签发钥不一致）。
    BadSignature,
    /// 签名体.from ≠ wire.from（冒名声明）。
    FromMismatch,
    /// 签名体.to ≠ wire.to。
    ToMismatch,
    /// 签名体.id ≠ wire.id（跨请求移植）。
    IdMismatch,
    /// 签名体.action ≠ wire.action。
    ActionMismatch,
    /// 载荷摘要不匹配（载荷被篡改）。
    PayloadMismatch,
    /// 签名时间未生效（对端时钟超前超过容差）。
    NotYetValid { ts: u64, now: u64 },
    /// 已过期（now >= ts + window_secs；边界秒拒绝——mandate Expired 同纪律）。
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

#[cfg(test)]
mod node_sig_tests;

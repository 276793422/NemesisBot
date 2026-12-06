//! #32 可验证执行体凭据（W4 2026-12-05）——gateway → executor 子进程的
//! spawn 时刻身份证明。
//!
//! 背景：executor 分离（Layer 1/2）把高危工具执行剥到独立子进程后，子进程
//! 与网关之间只有进程边界隔离；一个能替换/伪造子进程二进制的本地攻击者
//! （同用户权限）可以自己 `Command::new(nemesisbot)` 冒充 executor 接入。
//! 本模块给 spawn 链路补一条密码学身份：网关 spawn 时注入短效 Ed25519 签名
//! 令牌（JWS compact）+ 验证公钥两组 env；子进程在 sandbox engage **之前**
//! 验签并核对 claims，失败 fail-closed 拒绝执行（干净协议错误回给网关）。
//!
//! 令牌形态（JWS compact，EdDSA）：`b64url(header).b64url(payload).b64url(sig)`
//! - header 固定 `{"alg":"EdDSA","typ":"JWT"}`（verify 时检查 alg，防混淆）；
//! - claims：`sub="executor"` / `aud="executor"` / `iat` / `exp` / `jti` /
//!   `wid`（workspace 指纹 = canonical 路径 sha256 hex 前 16，小写）。
//!   `wid` 缺失 = fail-closed 拒绝；不符 = 拒绝——凭据钉死在签发时的工作区。
//!
//! 密钥形态（与计划原文「vault 持久化签发钥」的刻意偏差，交付报告注记）：
//! 网关进程内**临时**密钥（[`generate_signing_key`]，OsRng），不落盘、不进
//! vault。理由：持久化签发钥把「网关进程被读内存」的暴露面升级成「盘上
//! 长期密钥文件被盗」的暴露面；凭据生命周期 ⊆ 网关进程生命周期（重启即
//! 换钥，旧凭据自然失效）已满足威胁模型——本凭据防的是**跨用户伪造子进程
//! 身份**，不是同用户内存读取（那已经是全用户权限沦陷）。
//!
//! 诚实边界（交付报告注记）：
//! 1. 同用户攻击者可读子进程 env（`/proc` 或同会话内存），TTL 内可重放
//!    token——该威胁模型下攻击者已有全用户权限，凭据不宣称防御此面；
//! 2. 跨用户攻击者读不到 token 也拿不到签名钥，无法伪造合法凭据（真实收益）；
//! 3. 校验只发生在 spawn 时刻（per-call 一请求一 spawn 等价于逐请求校验；
//!    persistent 长会话超 TTL 后校验不会重跑——但校验点在 spawn，超时
//!    不构成新攻击面）；
//! 4. 同一二进制自 spawn（child = gateway `current_exe`），无版本偏斜问题。
//!
//! feature 一致性：nemesisbot `security` feature 关 → 本 crate 整包不在依赖
//! 树 → 网关不注入 env + 子进程跳过校验（`check_env_credential` 返回
//! `Absent` 的调用点随 cfg 消失），两侧一致 no-op。

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};

/// token env 名（`ExecutorSeparationConfig::credential` 打开时由网关注入）。
pub const ENV_TOKEN: &str = "NEMESISBOT_EXECUTOR_CRED";
/// 验证公钥 env 名（base64 STD 编码的 Ed25519 32 字节公钥）。
pub const ENV_PUBKEY: &str = "NEMESISBOT_EXECUTOR_CRED_PUBKEY";
/// TTL 缺省（秒）：90000 = 25h——覆盖 per-call 单请求 24h 超时上限 + slack。
pub const DEFAULT_TTL_SECS: u64 = 90_000;

const CLAIM_SUB: &str = "executor";
const CLAIM_AUD: &str = "executor";
const HEADER_JSON: &[u8] = br#"{"alg":"EdDSA","typ":"JWT"}"#;
/// workspace 指纹截取长度（sha256 hex 前 16 字符，防碰撞已远超需求）。
const WID_LEN: usize = 16;

/// jti 单调计数器（millis + 计数，同进程内不重复）。
static JTI_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 凭据 claims（JWS payload）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecutorClaims {
    pub sub: String,
    pub aud: String,
    pub iat: u64,
    pub exp: u64,
    pub jti: String,
    /// workspace 指纹绑定；None = fail-closed 拒绝（防手搓 token 漏绑）。
    pub wid: Option<String>,
}

/// 验证失败的分类（Display 文本直接进 executor 协议错误回给网关）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialError {
    /// 结构性坏损：段数不对 / base64 / JSON 解析失败 / alg 不符 / 签名字节数不对。
    Malformed(String),
    /// 验签失败（payload 或签名被篡改 / 验证钥不符）。
    BadSignature,
    /// 已过期。
    Expired { expired_at_secs: u64, now_secs: u64 },
    /// 尚未生效（签发时刻在未来 = 时钟回拨）。
    NotYetValid { issued_at_secs: u64, now_secs: u64 },
    /// claims 缺 workspace 绑定（fail-closed）。
    MissingWorkspace,
    /// workspace 绑定与当前工作区不符（凭据被搬去别处用）。
    WorkspaceMismatch { expected: String, got: String },
    /// sub / aud 不符。
    ClaimMismatch(String),
}

impl std::fmt::Display for CredentialError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Malformed(m) => write!(f, "credential malformed: {}", m),
            Self::BadSignature => write!(f, "credential signature invalid"),
            Self::Expired {
                expired_at_secs,
                now_secs,
            } => {
                write!(
                    f,
                    "credential expired (exp={}, now={})",
                    expired_at_secs, now_secs
                )
            }
            Self::NotYetValid {
                issued_at_secs,
                now_secs,
            } => {
                write!(
                    f,
                    "credential not yet valid (iat={}, now={})",
                    issued_at_secs, now_secs
                )
            }
            Self::MissingWorkspace => write!(f, "credential missing workspace binding"),
            Self::WorkspaceMismatch { expected, got } => {
                write!(
                    f,
                    "credential workspace mismatch (expected={}, got={})",
                    expected, got
                )
            }
            Self::ClaimMismatch(m) => write!(f, "credential claims mismatch: {}", m),
        }
    }
}

impl std::error::Error for CredentialError {}

/// 子进程侧 env 凭据核查三态（`exec_worker::executor_main` 消费）。
#[derive(Debug, Clone, PartialEq)]
pub enum EnvCredentialStatus {
    /// 双 env 缺席 = 老网关兼容 / 凭据功能关闭：跳过校验（现状字节不变）。
    Absent,
    /// 校验通过。
    Valid(ExecutorClaims),
    /// 半 env / 验签失败 / claims 不符 → fail-closed 拒绝（文本进协议错误）。
    Invalid(String),
}

/// 生成网关侧临时签名钥（OsRng；进程内持有，刻意不持久化——见模块文档）。
pub fn generate_signing_key() -> SigningKey {
    SigningKey::generate(&mut rand::rngs::OsRng)
}

/// 网关进程级签发钥（OnceLock 惰性生成，OsRng）：per-call 与 persistent
/// 两族 spawn 共用同一钥——验证公钥 env 恒一致，子侧验签无歧义。进程重启
/// 即换钥（旧凭据自然失效）；刻意不落盘 / 不进 vault（理由见模块文档
/// 「密钥形态」节）。调用方不触碰 `SigningKey` 类型本身时，nemesisbot
/// 无需对 ed25519-dalek 的生产依赖（测试依赖即可）。
pub fn process_signing_key() -> &'static SigningKey {
    static KEY: std::sync::OnceLock<SigningKey> = std::sync::OnceLock::new();
    KEY.get_or_init(generate_signing_key)
}

/// 验证公钥的 base64 STD 编码（进 `ENV_PUBKEY`）。
pub fn public_key_b64(signing: &SigningKey) -> String {
    crate::signature::export_public_key(&signing.verifying_key())
}

/// env 公钥解码（子进程侧消费；与 [`public_key_b64`] 同一编码）。
pub fn import_public_key_b64(b64: &str) -> Result<VerifyingKey, String> {
    crate::signature::import_public_key(b64)
}

/// workspace 指纹：canonical 路径字符串 sha256 hex 前 16 位（小写）。
/// 网关与子进程对同一路径各算一次（canonicalize 抹掉尾斜杠/相对形态差异；
/// Windows `\\?\` 前缀两侧一致出现，不构成分歧）。canonicalize 失败 =
/// None（调用方 fail-closed）。
pub fn workspace_fingerprint(workspace: &Path) -> Option<String> {
    let canonical = workspace.canonicalize().ok()?;
    let full = crate::signature::compute_fingerprint(&canonical.to_string_lossy());
    Some(full[..WID_LEN].to_string())
}

/// 当前 Unix 秒。
pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 下一个 jti（millis hex + 进程内计数 hex）。
pub fn next_jti() -> String {
    let n = JTI_COUNTER.fetch_add(1, Ordering::Relaxed);
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    format!("{millis:x}-{n:x}")
}

/// 签发凭据（真实时钟；workspace 取 canonical 指纹，canonicalize 失败 =
/// Err——签发侧同样 fail-closed，不发无绑定凭据）。
pub fn issue(signing: &SigningKey, workspace: &Path, ttl_secs: u64) -> Result<String, String> {
    let wid = workspace_fingerprint(workspace)
        .ok_or_else(|| "workspace fingerprint unavailable (canonicalize failed)".to_string())?;
    issue_at(signing, &wid, ttl_secs, now_secs())
}

/// 签发凭据（显式 wid + 确定性时钟——测试与 #34 传输层令牌复用入口）。
pub fn issue_at(
    signing: &SigningKey,
    wid: &str,
    ttl_secs: u64,
    now_secs: u64,
) -> Result<String, String> {
    let claims = ExecutorClaims {
        sub: CLAIM_SUB.to_string(),
        aud: CLAIM_AUD.to_string(),
        iat: now_secs,
        exp: now_secs
            .checked_add(ttl_secs)
            .ok_or_else(|| "credential ttl overflow".to_string())?,
        jti: next_jti(),
        wid: Some(wid.to_string()),
    };
    sign_claims(signing, &claims)
}

/// 低层签发：把给定 claims 编成 JWS compact（测试构造非法 claims 用；
/// #34 传输层令牌复用同一编码底座）。
pub fn sign_claims(signing: &SigningKey, claims: &ExecutorClaims) -> Result<String, String> {
    let header_b64 = URL_SAFE_NO_PAD.encode(HEADER_JSON);
    let payload_json =
        serde_json::to_vec(claims).map_err(|e| format!("claims serialize failed: {}", e))?;
    let payload_b64 = URL_SAFE_NO_PAD.encode(&payload_json);
    let signing_input = format!("{}.{}", header_b64, payload_b64);
    let sig = signing.sign(signing_input.as_bytes());
    Ok(format!(
        "{}.{}.{}",
        header_b64,
        payload_b64,
        URL_SAFE_NO_PAD.encode(sig.to_bytes())
    ))
}

/// 验证：验签 + 全量 claims 核查（sub/aud/exp/iat/wid）。
///
/// `expected_wid` 来自当前工作区指纹——凭据必须钉在签发时的工作区。
pub fn verify(
    verifying: &VerifyingKey,
    token: &str,
    expected_wid: &str,
    now_secs: u64,
) -> Result<ExecutorClaims, CredentialError> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return Err(CredentialError::Malformed(format!(
            "expected 3 segments, got {}",
            parts.len()
        )));
    }
    let (h, p, s) = (parts[0], parts[1], parts[2]);

    // header：base64 + JSON + alg 白名单（防算法混淆）。
    let header_bytes = URL_SAFE_NO_PAD
        .decode(h)
        .map_err(|e| CredentialError::Malformed(format!("header base64: {}", e)))?;
    let header: serde_json::Value = serde_json::from_slice(&header_bytes)
        .map_err(|e| CredentialError::Malformed(format!("header json: {}", e)))?;
    let alg = header.get("alg").and_then(|v| v.as_str()).unwrap_or("");
    if alg != "EdDSA" {
        return Err(CredentialError::Malformed(format!(
            "unexpected alg {:?} (expected EdDSA)",
            alg
        )));
    }

    // payload：base64 + JSON。
    let payload_bytes = URL_SAFE_NO_PAD
        .decode(p)
        .map_err(|e| CredentialError::Malformed(format!("payload base64: {}", e)))?;
    let claims: ExecutorClaims = serde_json::from_slice(&payload_bytes)
        .map_err(|e| CredentialError::Malformed(format!("payload json: {}", e)))?;

    // 签名：以原串 `{h}.{p}` 为签名输入（不重编码——JWS 签的是字节面）。
    let signing_input = format!("{}.{}", h, p);
    let sig_bytes = URL_SAFE_NO_PAD
        .decode(s)
        .map_err(|e| CredentialError::Malformed(format!("signature base64: {}", e)))?;
    let sig = Signature::from_slice(&sig_bytes)
        .map_err(|e| CredentialError::Malformed(format!("signature bytes: {}", e)))?;
    verifying
        .verify(signing_input.as_bytes(), &sig)
        .map_err(|_| CredentialError::BadSignature)?;

    // claims 核查（验签通过才轮到语义，顺序不可倒置）。
    if claims.sub != CLAIM_SUB {
        return Err(CredentialError::ClaimMismatch(format!(
            "sub {:?} (expected {:?})",
            claims.sub, CLAIM_SUB
        )));
    }
    if claims.aud != CLAIM_AUD {
        return Err(CredentialError::ClaimMismatch(format!(
            "aud {:?} (expected {:?})",
            claims.aud, CLAIM_AUD
        )));
    }
    if now_secs < claims.iat {
        return Err(CredentialError::NotYetValid {
            issued_at_secs: claims.iat,
            now_secs,
        });
    }
    if now_secs >= claims.exp {
        return Err(CredentialError::Expired {
            expired_at_secs: claims.exp,
            now_secs,
        });
    }
    let got_wid = claims
        .wid
        .as_deref()
        .ok_or(CredentialError::MissingWorkspace)?;
    if got_wid != expected_wid {
        return Err(CredentialError::WorkspaceMismatch {
            expected: expected_wid.to_string(),
            got: got_wid.to_string(),
        });
    }
    Ok(claims)
}

/// 子进程侧一站式 env 核查（真实时钟）。读两组 env：
/// 双缺席 = `Absent`（老网关/功能关闭兼容）；只有其一 = `Invalid`（半注入
/// 不给过）；双齐 = 验签 + claims 全查。空串视同缺席（网关要么注入非空值
/// 要么不注入，绝不注入空串）。
pub fn check_env_credential(workspace: &Path) -> EnvCredentialStatus {
    check_env_credential_at(workspace, now_secs())
}

/// [`check_env_credential`] 的确定性时钟形态（测试用）。
pub fn check_env_credential_at(workspace: &Path, at_secs: u64) -> EnvCredentialStatus {
    let token = std::env::var(ENV_TOKEN).ok().filter(|v| !v.is_empty());
    let pubkey = std::env::var(ENV_PUBKEY).ok().filter(|v| !v.is_empty());
    match (token, pubkey) {
        (None, None) => EnvCredentialStatus::Absent,
        (Some(_), None) => EnvCredentialStatus::Invalid(format!(
            "executor credential env incomplete: {} present but {} absent",
            ENV_TOKEN, ENV_PUBKEY
        )),
        (None, Some(_)) => EnvCredentialStatus::Invalid(format!(
            "executor credential env incomplete: {} present but {} absent",
            ENV_PUBKEY, ENV_TOKEN
        )),
        (Some(token), Some(pubkey_b64)) => {
            let verifying = match import_public_key_b64(&pubkey_b64) {
                Ok(k) => k,
                Err(e) => {
                    return EnvCredentialStatus::Invalid(format!(
                        "executor credential pubkey invalid: {}",
                        e
                    ));
                }
            };
            let expected_wid = match workspace_fingerprint(workspace) {
                Some(w) => w,
                None => {
                    return EnvCredentialStatus::Invalid(
                        "executor workspace fingerprint unavailable (canonicalize failed)"
                            .to_string(),
                    );
                }
            };
            match verify(&verifying, &token, &expected_wid, at_secs) {
                Ok(claims) => EnvCredentialStatus::Valid(claims),
                Err(e) => {
                    EnvCredentialStatus::Invalid(format!("executor credential rejected: {}", e))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;

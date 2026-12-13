//! NemesisBot 签名验证核心（**v3 架构**：DLL 验证模块 + 公钥随签名走 + 根锚）。
//!
//! 本 crate 是签名验证体系的核心：
//! - **lib**：签发/验证原语 + 数据结构（codec / envelope / crypto / cert + CRL / SignedResponse）
//! - **cdylib**（加）：C ABI 导出 `nv_*`，产物 `nemesis_verify.dll` / `libnemesis_verify.so` / `.dylib`
//!
//! # v3 vs v1/v2（revoke-common）
//! - envelope **去 AEAD**（明文 body，像 PKCS#7），加 `pubkey` + `cert_chain`（**公钥随签名走**）
//! - 验证用 envelope 自带 pubkey 验签（取代"内置公钥验"），链到内置根公钥确认可信
//! - 破坏性升级，不兼容 v1/v2；旧签名全部重签
//!
//! 详见 `signature-strength-hardening`。

// 迁移：格式解析 + content_hash（v3 逻辑不变）
pub mod codec;
pub mod elf;
pub mod hex_util;
pub mod pe;
// v3 核心
pub mod bundle; // 密钥分包（BundleKind 四形态 + SigningMaterial/IssuingMaterial/RootMaterial 装载即校验 + 铸叶/拆分/锚提取）
pub mod c_abi; // C ABI 导出（cdylib 产物：nv_* 接口）
pub mod cert; // 证书 + 链验证（envelope.cert_chain 的解析与链到根验证）
pub mod crypto; // v4：ECDSA P-256 + SHA-256（RFC 6979 确定式签名）
pub mod envelope; // v3：明文 body + pubkey + cert_chain
pub mod keygen; // 密钥体系生成（根/CA/发行方 + 证书链 + 存加载）
pub mod revocation; // DLL 联网查 CRL（数据模式 + 根验签 + 缓存 + 四维度查）
pub mod verify; // 验证流程（v4 Authenticode 管线：链到根锚 + EKU + digest + 签名 + 吊销）
pub mod view; // 查看接口（离线展示签名 + 证书链，不下结论）

// ===== 根锚注入（定稿：单一权威定义；c_abi 与未来宿主集成同源消费）=====

/// 编译期固化根锚 hex（build 时 `NEMESIS_BUILD_ROOT_ANCHOR` 注入）。
///
/// **值形态（定稿）= 自签根证书 SHA-256 指纹 hex（64 字符）**——v3 的
/// `NEMESIS_BUILD_ROOT_PUBKEY`（公钥本体 32B/65B）作废：v4 信任终止条件 = 链
/// 根证书 SHA-256 指纹匹配（实测：发行锚不可作信任锚，必须自签根）。
/// `None` = 未固化（占位，运行时 env fallback）。
pub(crate) const BUILTIN_ROOT_ANCHOR_HEX: Option<&str> = option_env!("NEMESIS_BUILD_ROOT_ANCHOR");

/// 根锚解析（纯函数，三臂可测）：build 注入优先 → 运行时 env fallback → 空集。
///
/// - `builtin`：编译期固化值（`Some` 时 runtime 被忽略——防运行时篡改）。
/// - `runtime`：运行时 env 值（部署灵活 / 测试用）。
/// - **fail-closed**：固化值存在但非法（非 64 hex 字符）= 装配失败 → 空锚集，
///   **不回落 runtime**（防固化值被废后 env 顶替信任根）；双臂皆缺/非法 → 空集
///   = 默认不可信状态（一切签名 Untrusted，`nv_self_verify` 拒 -5）。
pub fn resolve_root_anchors(builtin: Option<&str>, runtime: Option<&str>) -> Vec<[u8; 32]> {
    let parse = |hex: &str| hex_util::hex_decode_32(hex.trim()).ok();
    match builtin {
        Some(hex) => parse(hex).map(|fp| vec![fp]).unwrap_or_default(),
        None => runtime
            .and_then(parse)
            .map(|fp| vec![fp])
            .unwrap_or_default(),
    }
}

/// 内置根锚指纹列表（DLL `nv_*` 验证与宿主集成共用的装配点）。
///
/// 编译期 `NEMESIS_BUILD_ROOT_ANCHOR` 优先；fallback 运行时 `NEMESIS_ROOT_ANCHOR`。
pub fn builtin_root_anchors() -> Vec<[u8; 32]> {
    let runtime = std::env::var("NEMESIS_ROOT_ANCHOR").ok();
    resolve_root_anchors(BUILTIN_ROOT_ANCHOR_HEX, runtime.as_deref())
}

use anyhow::{Result, anyhow};
use p256::ecdsa::{SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};

// =====：数据模型（云端吊销 / trusted_keys / 签名响应）=====

/// 吊销维度（核心四维度）。
///
/// 升级说明：新增维度在此 enum 加变体 + serde rename；CRL `version` bump。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevDim {
    /// 密钥级（吊销整把密钥）：value = key_fp = SHA-256(签名者公钥 SEC1 uncompressed 65B)
    KeyFp,
    /// 签名级（吊销单个签名）：value = sig_hash = SHA-256(SignerInfo.signature DER)
    SigHash,
    /// 文件级（吊销特定文件）：value = content_hash
    FileHash,
    /// 发布者级（吊销某发布者所有签名）：value = publisher 字符串
    Publisher,
}

/// CRL 单条吊销条目。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrlEntry {
    pub dim: RevDim,
    /// hex（key_fp / sig_hash / content_hash）或 publisher 字符串。
    pub value: String,
    /// 吊销时间（Unix epoch）。
    pub revoked_at: u64,
    /// 吊销原因（自由文本，如 "key_leak" / "version_deprecated"）。
    pub reason: String,
}

/// CRL（吊销列表）。`version` 单调递增；`valid_until` 为本 CRL 有效期。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Crl {
    pub version: u64,
    pub valid_until: u64,
    pub entries: Vec<CrlEntry>,
}

/// 受信任公钥状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyStatus {
    Active,
    Revoked,
}

/// 受信任公钥条目（公钥轮换：新公钥发布、旧公钥吊销）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustedKey {
    /// hex 公钥指纹。
    pub key_fp: String,
    pub status: KeyStatus,
    /// 该公钥信任截止时间（可选）。
    pub not_after: Option<u64>,
}

/// 受信任公钥列表。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustedKeyList {
    pub version: u64,
    pub valid_until: u64,
    pub keys: Vec<TrustedKey>,
}

/// 带签名的响应（云端所有响应用此包装；客户端用根公钥验签，防 MITM 伪造"未吊销"）。
///
/// 签名方 = "根私钥"（信任链顶端）。数据模式——云端只返回被根签认证的数据，
/// 客户端本地验签 + 本地裁决，云端被破不能伪造（需根私钥）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignedResponse<T> {
    pub payload: T,
    /// hex ECDSA P-256 签名（64B r||s；签的是 `payload` 的 canonical JSON bytes）。
    pub sig: String,
}

/// CRL 匹配：检查给定 (维度, 值) 是否命中 CRL。命中返回第一条（含 revoked_at/reason）。
///
/// verify 时按 key_fp / sig_hash / content_hash / publisher 四维度逐项查；任一命中即 Revoked。
pub fn crl_match<'a>(crl: &'a Crl, dim: RevDim, value: &str) -> Option<&'a CrlEntry> {
    // BUG-20261213-030：hex 指纹三维（key_fp/sig_hash/file_hash）大小写不敏感匹配，兼容旧库/快照大写行；publisher 保持精确匹配。
    let hex_dim = !matches!(dim, RevDim::Publisher);
    crl.entries.iter().find(|e| {
        e.dim == dim
            && if hex_dim {
                e.value.trim().eq_ignore_ascii_case(value.trim())
            } else {
                e.value == value
            }
    })
}

// =====：根密钥签名 / 验签（云端签数据，客户端验）=====

/// hex 编码（本地实现，避免引 hex crate）。
fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

/// hex 解码 64 字节（P-256 r||s 签文）。
fn hex_decode_64(hex: &str) -> Result<[u8; 64]> {
    let hex = hex.trim();
    if !hex.is_ascii() {
        // BUG-20261125-012：非 ASCII 输入会让下方 `hex[i*2..i*2+2]` 切片
        // 落在多字节字符中间直接 panic（byte len==128 门只数字节，拦不住）。
        // 本函数是 hex_util 非 ASCII 门「全仓横扫」的漏网本地复制体（注释
        // 「本地实现，避免引 hex crate」）；攻击面 = verify_response 的
        // `signed.sig` 字段——反序列化自网络 JSON（CRL 走 plain HTTP，
        // 分发点/中间人可控），crafted sig 使验证进程崩溃退出（exit 101），
        // 替代 revocation 文档承诺的 soft-fail 韧性语义（拉取失败→Unknown）。
        // 同款门见 hex_util::hex_decode_32 / hex_decode_vec。
        return Err(anyhow!("non-ascii hex"));
    }
    if hex.len() != 128 {
        return Err(anyhow!(
            "expected 128 hex chars (64 bytes), got {}",
            hex.len()
        ));
    }
    let mut arr = [0u8; 64];
    for i in 0..64 {
        arr[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)
            .map_err(|e| anyhow!("invalid hex at {}: {}", i * 2, e))?;
    }
    Ok(arr)
}

/// 用根私钥签名 `payload`，返回 [`SignedResponse`]。
///
/// 签名对象 = `serde_json::to_vec(payload)`（struct 字段按定义序，确定性）；
/// ECDSA P-256，RFC 6979 确定式 nonce（同 payload 两次签名 hex 一致）。
pub fn sign_response<T: Serialize + Clone>(
    payload: &T,
    root_key: &SigningKey,
) -> Result<SignedResponse<T>> {
    let bytes = serde_json::to_vec(payload).map_err(|e| anyhow!("serialize payload: {}", e))?;
    let sig = crate::crypto::p256_sign(root_key, &bytes);
    Ok(SignedResponse {
        payload: payload.clone(),
        sig: hex_encode(sig.as_ref()),
    })
}

/// 验证 [`SignedResponse`] 的签名（用根公钥）。`true` = 签名有效（响应可信）。
///
/// 调用方先用 `serde_json` 反序列化出 `SignedResponse<T>`（需 `T: DeserializeOwned`），
/// 再调本函数验签。验签失败 = 响应可能被篡改/伪造，调用方应视为不可信。
pub fn verify_response<T: Serialize>(
    signed: &SignedResponse<T>,
    root_pub: &VerifyingKey,
) -> Result<bool> {
    let bytes =
        serde_json::to_vec(&signed.payload).map_err(|e| anyhow!("serialize payload: {}", e))?;
    let sig_bytes = hex_decode_64(&signed.sig)?;
    Ok(crate::crypto::p256_verify(root_pub, &bytes, &sig_bytes))
}

#[cfg(test)]
mod fixtures; // v4 测试夹具（verify / c_abi / revocation 共用真链签名器，无 #[test]）
#[cfg(test)]
mod tests;

/// 跨模块共享的测试串行锁（覆盖率批次引入）。
///
/// env（NEMESIS_ROOT_ANCHOR / NEMESIS_REVOCATION_URL / NEMESIS_STRICT_OFFLINE）
/// 与全局 CRL_CACHE 是进程级可变状态：revocation / verify / c_abi / keygen 的
/// 测试都会在 verify 流程里读到它们，各模块各一把锁挡不住跨模块并行竞争
/// （env-test-race-lock-pattern：必须 crate 根唯一一把）。
/// 仅测试构建存在；形态是 static（非内联测试模块），不违反独立测试文件纪律。
#[cfg(test)]
pub(crate) static GLOBAL_STATE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

//! Skill Signature Verification
//!
//! Ed25519-based skill signature verification with trust store management,
//! key generation, file persistence, and trust levels.
//!
//! Signature format:
//!   - Single file: SHA-256(file content) -> Ed25519 sign
//!   - Directory: sorted file paths, each SHA-256 concatenated -> SHA-256 of concatenation -> Ed25519 sign
//!
//! A skill directory stores its signature in a `.signature` file at the skill root.

use base64::Engine;
use ed25519_dalek::Verifier as Ed25519Verifier;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use parking_lot::RwLock;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::Path;

/// Name of the signature file placed in skill directories.
const SIGNATURE_FILE_NAME: &str = ".signature";

/// Algorithm identifier used in the signature envelope.
const ALGORITHM_NAME: &str = "ed25519";

// ---------------------------------------------------------------------------
// TrustLevel
// ---------------------------------------------------------------------------

/// Trust level for a signing key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TrustLevel {
    /// Unknown key, not trusted.
    #[serde(rename = "unknown")]
    #[default]
    Unknown,
    /// Key belongs to a community signer.
    #[serde(rename = "community")]
    Community,
    /// Key belongs to an officially verified signer.
    #[serde(rename = "verified")]
    Verified,
    /// Key has been revoked and should not be trusted.
    #[serde(rename = "revoked")]
    Revoked,
}

impl std::fmt::Display for TrustLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown => write!(f, "unknown"),
            Self::Community => write!(f, "community"),
            Self::Verified => write!(f, "verified"),
            Self::Revoked => write!(f, "revoked"),
        }
    }
}

// ---------------------------------------------------------------------------
// TrustedKey
// ---------------------------------------------------------------------------

/// A trusted public key entry persisted in the trust store.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustedKey {
    /// 公钥字符串（skills 生态 base64；connector/plugin 生态 hex64；hex64
    /// 键入库即 canonical 小写形态——见 [`canonical_key`]，BUG-20261202-016）。
    pub public_key: String,
    /// Signer name / identifier.
    pub name: String,
    /// Trust level.
    pub level: TrustLevel,
    /// When the key was added (RFC 3339).
    pub added_at: String,
    /// SHA-256 fingerprint of the public key bytes (hex).
    pub fingerprint: String,
}

// ---------------------------------------------------------------------------
// TrustStore file envelope
// ---------------------------------------------------------------------------

/// On-disk trust store JSON envelope.
#[derive(Debug, Serialize, Deserialize)]
struct TrustStoreFile {
    version: i32,
    keys: Vec<TrustedKey>,
}

// ---------------------------------------------------------------------------
// BUG-20261202-016：hex64 公钥 canonical 形态（信任库查找/入库归一）
// ---------------------------------------------------------------------------

/// hex64 公钥归一（trim + 小写）——信任库的规范键形态。
///
/// hex64 密钥的正形**大小写等价**：验签侧 `hex_decode_32`（`from_str_radix`）
/// 大小写不敏感，同一把钥的 `AB..` 与 `ab..` 密码学同钥。信任库若按原样
/// 字符串精确匹配，两形态互不相识：大写形态 trust 的密钥永远匹配不上小写
/// 形态的 sig 公钥（Verified 徽标永不命中）；库内小写吊销条目可被 sig 里
/// public_key 大写改写绕过（Revoked→拒收变 Community→收录，改写不动签名
/// 字节、验签照过）；trust-revoke 按大写形态查钥假阴性。非 hex64 键
/// （skills base64 生态 / 测试杂形）原样保留——base64 本身大小写敏感，
/// 不存在 hex 形态的等价改写，折叠反而会错并不同钥。
fn canonical_key(public_key: &str) -> String {
    let t = public_key.trim();
    if t.len() == 64 && t.is_ascii() && t.bytes().all(|b| b.is_ascii_hexdigit()) {
        t.to_ascii_lowercase()
    } else {
        public_key.to_string()
    }
}

/// 按 canonical 形态查条目：先精确命中（canonical 键入库后的主路径），
/// miss 后按归一形态兜底比对——存量库里的非规范条目免迁移即命中。
fn get_by_key_locked(keys: &HashMap<String, TrustedKey>, public_key: &str) -> Option<TrustedKey> {
    let want = canonical_key(public_key);
    keys.get(&want)
        .or_else(|| keys.values().find(|k| canonical_key(&k.public_key) == want))
        .cloned()
}

/// 按 canonical 形态解析出库内**原样键**（写面用：remove/revoke 按库内
/// 存储键操作；解析次序与 [`get_by_key_locked`] 一致，精确命中优先）。
fn resolve_key_locked(keys: &HashMap<String, TrustedKey>, public_key: &str) -> Option<String> {
    let want = canonical_key(public_key);
    if keys.contains_key(&want) {
        return Some(want);
    }
    keys.values()
        .find(|k| canonical_key(&k.public_key) == want)
        .map(|k| k.public_key.clone())
}

// ---------------------------------------------------------------------------
// TrustStore
// ---------------------------------------------------------------------------

/// Trust store managing trusted Ed25519 public keys with file persistence.
///
/// Thread-safe via `parking_lot::RwLock`. If created without a file path,
/// the store operates in-memory only.
#[derive(Debug)]
pub struct TrustStore {
    keys: RwLock<HashMap<String, TrustedKey>>,
    path: Option<std::path::PathBuf>,
}

impl TrustStore {
    /// Create or load a trust store from the given file path.
    ///
    /// If the file does not exist, an empty store is returned.
    /// If `path` is empty / None, the store operates in-memory only.
    pub fn new(path: Option<impl Into<std::path::PathBuf>>) -> Self {
        let path = path.map(|p| p.into());
        let store = Self {
            keys: RwLock::new(HashMap::new()),
            path,
        };
        // (BUG-20261114-026) 构造期加载失败不能静默（与 AuthStore::new /
        // WorkspaceStateManager::new 同族纪律）：盘上 trust.json 损坏时
        // store 按空信任库继续——既有信任决策不可见（已装签名技能/插件
        // 验签方向性失败，fail-closed 但不可诊断），下次 save 会以空 +
        // 新条目覆盖盘上残留。loud 留痕让损失可追溯。load() 对「文件不
        // 存在」返回 Ok，Err 必为真损坏/不可读。
        if let Err(e) = store.load() {
            tracing::warn!(
                error = %e,
                path = ?store.path,
                "[TrustStore] 信任库加载失败，按空信任库继续（下次保存会覆盖盘上残留）"
            );
        }
        store
    }

    /// Create an empty in-memory trust store.
    pub fn in_memory() -> Self {
        Self::new(Option::<String>::None)
    }

    /// Add a public key to the trust store with the given name and trust level,
    /// then persist the store to disk.
    pub fn add_key(&self, public_key: &str, name: &str, level: TrustLevel) {
        // BUG-20261114-033：变更族是「读-改-写」——先 refresh 同步盘上真相
        // 再改，否则基线陈旧（其他进程已 remove）时全量 save 把已删条目
        // 复活回盘。
        self.refresh();
        // BUG-20261202-016：hex64 密钥入库即归一（canonical 形态），后续
        // 查找面按同一规范比对——大小写两形态不再各立条目/互相看不见。
        let public_key = canonical_key(public_key);
        let fingerprint = compute_fingerprint(&public_key);
        let entry = TrustedKey {
            public_key: public_key.clone(),
            name: name.to_string(),
            level,
            added_at: chrono::Local::now().to_rfc3339(),
            fingerprint,
        };
        self.keys.write().insert(public_key.clone(), entry);
        // 信任库持久化失败不能静默吞掉：内存态信任与盘上真相分叉，重启后
        // 该公钥退回不受信（签名验签面判定翻转）——loud 留痕。
        if let Err(e) = self.save() {
            tracing::error!(
                error = %e,
                "[TrustStore] 信任库持久化失败：公钥 {public_key} 仅存内存（重启即丢）"
            );
        }
    }

    /// Remove a key by signer name. Returns true if a key was removed.
    /// 同名异钥时移除 (added_at, public_key) 字典序最早者（BUG-20261122-012：
    /// 旧实现走 HashMap 迭代序=任意取，CLI 每进程新 RandomState 下跨 run
    /// 翻转；CLI 吊销面经 resolve_trust_entry 拒歧义后走 by-public-key
    /// 变体，本方法只兜底直调）。
    pub fn remove_key(&self, name: &str) -> bool {
        // 同 add_key：先 refresh 同步盘上真相再改（BUG-20261114-033）。
        self.refresh();
        let mut keys = self.keys.write();
        let mut matches: Vec<(&String, &TrustedKey)> =
            keys.iter().filter(|(_, v)| v.name == name).collect();
        matches.sort_by(|a, b| {
            (&a.1.added_at, &a.1.public_key).cmp(&(&b.1.added_at, &b.1.public_key))
        });
        let b64 = matches.into_iter().next().map(|(k, _)| k.clone());
        if let Some(b64) = b64 {
            keys.remove(&b64);
            drop(keys);
            if let Err(e) = self.save() {
                tracing::error!(
                    error = %e,
                    "[TrustStore] 信任库持久化失败：{b64} 的移除未落盘（重启后复现）"
                );
            }
            return true;
        }
        false
    }

    /// Remove a key by its base64-encoded public key string. Returns true if removed.
    pub fn remove_key_by_public_key(&self, public_key: &str) -> bool {
        // 同 add_key：先 refresh 同步盘上真相再改（BUG-20261114-033）。
        self.refresh();
        let mut keys = self.keys.write();
        // BUG-20261202-016：按 canonical 形态解析（hex64 大小写/trim 归一
        // + 存量非规范条目兜底），再按库内原样键移除。
        let removed = match resolve_key_locked(&keys, public_key) {
            Some(stored) => keys.remove(&stored).is_some(),
            None => false,
        };
        drop(keys);
        // 信任库持久化失败不能静默吞掉（重启后移除项复现）——loud 留痕。
        if removed && let Err(e) = self.save() {
            tracing::error!(
                error = %e,
                "[TrustStore] 信任库持久化失败：{public_key} 的移除未落盘（重启后复现）"
            );
        }
        removed
    }

    /// Check whether a public key is trusted (present and not revoked).
    ///
    /// Returns `(trust_level, true)` if trusted, or `(TrustLevel::Unknown, false)` otherwise.
    pub fn is_trusted(&self, public_key: &str) -> (TrustLevel, bool) {
        self.refresh();
        // BUG-20261202-016：canonical 形态查找——验签侧大小写不敏感
        // （from_str_radix），查库侧必须同规范，否则大写改写可绕吊销、
        // 大写形态入库的信任条目永不命中。
        get_by_key_locked(&self.keys.read(), public_key)
            .map(|k| {
                if k.level == TrustLevel::Revoked {
                    (TrustLevel::Revoked, false)
                } else {
                    (k.level, true)
                }
            })
            .unwrap_or((TrustLevel::Unknown, false))
    }

    /// Get trust level for a key.
    pub fn trust_level(&self, public_key: &str) -> TrustLevel {
        self.refresh();
        // BUG-20261202-016：同 is_trusted 的 canonical 查找。
        get_by_key_locked(&self.keys.read(), public_key)
            .map(|k| k.level)
            .unwrap_or(TrustLevel::Unknown)
    }

    /// List all keys currently in the trust store. The returned vec is a copy.
    pub fn list_keys(&self) -> Vec<TrustedKey> {
        self.keys.read().values().cloned().collect()
    }

    /// Revoke a key by signer name. Returns an error string if the key was not found.
    /// 同名异钥时吊销 (added_at, public_key) 字典序最早者（确定性，同
    /// remove_key 的 BUG-20261122-012 修复；CLI 吊销面走 by-public-key）。
    pub fn revoke_key(&self, name: &str) -> Result<(), String> {
        // 同 add_key：先 refresh 同步盘上真相再改（BUG-20261114-033）。
        self.refresh();
        let mut keys = self.keys.write();
        let mut matches: Vec<(&String, &TrustedKey)> =
            keys.iter().filter(|(_, v)| v.name == name).collect();
        matches.sort_by(|a, b| {
            (&a.1.added_at, &a.1.public_key).cmp(&(&b.1.added_at, &b.1.public_key))
        });
        let b64 = matches.into_iter().next().map(|(k, _)| k.clone());
        if let Some(b64) = b64
            && let Some(entry) = keys.get_mut(&b64)
        {
            entry.level = TrustLevel::Revoked;
            drop(keys);
            // 信任库持久化失败不能静默吞掉（此前 `let _`
            // 吞掉，与 add/remove 的 loud 不变量不一致）——重启后吊销失效=
            // 已撤密钥复信，安全语义反向恶化。
            if let Err(e) = self.save() {
                tracing::error!(
                    error = %e,
                    "[TrustStore] 信任库持久化失败：{b64} 的吊销未落盘（重启后吊销失效）"
                );
            }
            return Ok(());
        }
        Err(format!("key not found: {}", name))
    }

    /// Revoke a key by its base64-encoded public key string.
    pub fn revoke_key_by_public_key(&self, public_key: &str) -> Result<(), String> {
        // 同 add_key：先 refresh 同步盘上真相再改（BUG-20261114-033）。
        self.refresh();
        let mut keys = self.keys.write();
        // BUG-20261202-016：canonical 解析后按库内原样键吊销（同
        // remove_key_by_public_key）。
        let mut revoked = false;
        if let Some(stored) = resolve_key_locked(&keys, public_key)
            && let Some(entry) = keys.get_mut(&stored)
        {
            entry.level = TrustLevel::Revoked;
            revoked = true;
        }
        drop(keys);
        // 同 revoke_key：吊销持久化失败 loud 留痕（重启后吊销失效=
        // 已撤密钥复信），对齐 add/remove 的文档化不变量。
        if revoked && let Err(e) = self.save() {
            tracing::error!(
                error = %e,
                "[TrustStore] 信任库持久化失败：{public_key} 的吊销未落盘（重启后吊销失效）"
            );
        }
        if revoked {
            return Ok(());
        }
        Err("key not found".to_string())
    }

    /// Get a key by its base64-encoded public key string.
    pub fn get_key(&self, public_key: &str) -> Option<TrustedKey> {
        // BUG-20261202-016：canonical 形态查找（trust-revoke --key 解析面
        // 经此查库，大写形态不得假阴性）。
        get_by_key_locked(&self.keys.read(), public_key)
    }

    /// Get all keys matching a signer name, sorted deterministically by
    /// `(added_at, public_key)`（BUG-20261122-012：HashMap 迭代序跨进程
    /// 不稳定——CLI 每次启动新 RandomState，同名异钥时按名解析可在不同
    /// run 落到不同公钥条目）。added_at 为 RFC3339 字符串，同机同偏移下
    /// 字典序=时序；跨偏移手工编辑的极端场景退化为确定性字典序（仍是
    /// 确定序，只是非时序）。信任吊销面应全量取回后拒歧义（见
    /// nemesisbot resolve_trust_entry）。
    pub fn get_keys_by_name(&self, name: &str) -> Vec<TrustedKey> {
        let mut matches: Vec<TrustedKey> = self
            .keys
            .read()
            .values()
            .filter(|k| k.name == name)
            .cloned()
            .collect();
        matches.sort_by(|a, b| (&a.added_at, &a.public_key).cmp(&(&b.added_at, &b.public_key)));
        matches
    }

    /// Get a key by its signer name. 同名异钥时返回 `(added_at,
    /// public_key)` 字典序最早者（BUG-20261122-012 确定性修复）；信任
    /// 吊销面请改用 [`Self::get_keys_by_name`] 全量取回后拒歧义。
    pub fn get_key_by_name(&self, name: &str) -> Option<TrustedKey> {
        self.get_keys_by_name(name).into_iter().next()
    }

    /// Number of keys in the trust store.
    pub fn key_count(&self) -> usize {
        self.keys.read().len()
    }

    /// File path of the persistence file, or None if in-memory.
    pub fn file_path(&self) -> Option<&std::path::Path> {
        self.path.as_deref()
    }

    /// 信任决策前的磁盘真相重读（跨进程信任写入的可见性）。
    ///
    /// 信任库文件是统一定义：CLI（独立进程）的 trust/revoke/remove 只写盘，
    /// 常驻进程若只在构造期 load 一次就会拿陈旧缓存做信任判定——新增信任
    /// 不可见（先信后装的热信任流断链），吊销不可见（已撤密钥仍按 trusted
    /// 放行，安全语义反向恶化），删除不可见（BUG-20261114-033：已删密钥
    /// 仍驻内存，is_trusted 继续放行且 save 会复活盘上已删条目）。load 是
    /// **替换**语义（解析成功后以盘上清单整体替换内存 map），读前重读即让
    /// 盘上真相三类操作（trust/revoke/remove）即时全量生效；信任判定只发生
    /// 在安装/验签时刻，非热路径，小文件重读代价可忽略。文件损坏时 load
    /// 失败保持现有缓存（最后好状态，原子写防撕裂）。
    fn refresh(&self) {
        if self.path.is_some() {
            let _ = self.load();
        }
    }

    /// Persist the trust store to disk. Caller does NOT need to hold the lock;
    /// this method acquires a read lock internally.
    fn save(&self) -> Result<(), String> {
        let path = match self.path {
            Some(ref p) => p,
            None => return Ok(()),
        };

        let keys: Vec<TrustedKey> = self.keys.read().values().cloned().collect();
        let file = TrustStoreFile { version: 1, keys };
        let json = serde_json::to_string_pretty(&file).map_err(|e| e.to_string())?;

        // Ensure parent directory exists.
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }

        // 统一原子写入（信任库撕裂 = 签名信任面损坏；唯一临时名 +
        // sync_all + 失败清理由 helper 承担，替换此前的固定 `.tmp` 自制实现）
        nemesis_utils::write_file_atomic(&path.to_string_lossy(), json.as_bytes(), 0o600)
            .map_err(|e| format!("failed to write trust store: {e}"))?;

        Ok(())
    }

    /// Load the trust store from disk (if a path is set and the file exists).
    fn load(&self) -> Result<(), String> {
        let path = match self.path {
            Some(ref p) => p,
            None => return Ok(()),
        };

        if !path.exists() {
            return Ok(());
        }

        let data =
            std::fs::read_to_string(path).map_err(|e| format!("cannot read trust store: {}", e))?;
        if data.is_empty() {
            return Ok(());
        }

        let f: TrustStoreFile = serde_json::from_str(&data)
            .map_err(|e| format!("invalid trust store format: {}", e))?;

        // BUG-20261114-033：以盘上清单为准**替换**内存 map（旧 merge 语义
        // 只能覆盖插入、不能删除——CLI `plugin trust-remove`（独立进程）
        // 删盘后，常驻进程 refresh 读盘时被删条目仍驻内存：is_trusted 继续放
        // 行（已删密钥签名的插件装回按 trusted 过闸），且常驻进程后续
        // add_key 的全量 save 把已删条目复活回盘。trust/revoke 经 merge 可见
        // 而 remove 不可见，同族三操作保护不对称）。替换只发生在解析成功
        // 之后——上方任何 Err 分支已提前 return，保持「最后好状态」缓存
        // 降级语义不变。
        let mut loaded = HashMap::new();
        for k in f.keys {
            // Validate the public key format by attempting to decode.
            // 兼容两种历史并存的编码：base64（export_public_key，44 字符）与
            // hex（KeyPair.public_key / verify_skill 的 public_key_hex，64 字符）。
            // 原实现只用 base64 的 import_public_key：64 个 hex 字符恰好是
            // 合法 base64（解码 48 字节）→ 校验必失败 → 持久化的 hex key 在
            // 重载时被全部静默跳过（trust store 重启即清空，测试
            // 首触即抓）。
            let b64_ok = import_public_key(&k.public_key).is_ok();
            let hex_ok = match hex_decode_32(&k.public_key) {
                Ok(bytes) => VerifyingKey::from_bytes(&bytes).is_ok(),
                Err(_) => false,
            };
            if !(b64_ok || hex_ok) {
                continue; // skip malformed entries
            }
            loaded.insert(k.public_key.clone(), k);
        }
        *self.keys.write() = loaded;

        Ok(())
    }
}

impl Default for TrustStore {
    fn default() -> Self {
        Self::in_memory()
    }
}

// ---------------------------------------------------------------------------
// VerificationResult
// ---------------------------------------------------------------------------

/// Result of a signature verification operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationResult {
    /// Whether the signature is valid.
    pub valid: bool,
    /// The signer name (from trust store or embedded hint).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub signer: String,
    /// Trust level of the signer.
    pub trust_level: TrustLevel,
    /// Algorithm used for verification ("ed25519").
    pub algorithm: String,
    /// Error message if verification failed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    /// Number of files verified.
    pub files_verified: usize,
    /// ISO 8601 timestamp of verification.
    pub timestamp: String,
}

impl VerificationResult {
    /// Create a successful verification result.
    pub fn ok(signer: &str, trust_level: TrustLevel, files_verified: usize) -> Self {
        Self {
            valid: true,
            signer: signer.to_string(),
            trust_level,
            algorithm: ALGORITHM_NAME.to_string(),
            error: String::new(),
            files_verified,
            timestamp: chrono::Local::now().to_rfc3339(),
        }
    }

    /// Create a failed verification result.
    pub fn err(error: &str) -> Self {
        Self {
            valid: false,
            signer: String::new(),
            trust_level: TrustLevel::Unknown,
            algorithm: ALGORITHM_NAME.to_string(),
            error: error.to_string(),
            files_verified: 0,
            timestamp: chrono::Local::now().to_rfc3339(),
        }
    }

    /// Create a failed result with file count information.
    pub fn err_with_files(error: &str, files_verified: usize) -> Self {
        Self {
            valid: false,
            signer: String::new(),
            trust_level: TrustLevel::Unknown,
            algorithm: ALGORITHM_NAME.to_string(),
            error: error.to_string(),
            files_verified,
            timestamp: chrono::Local::now().to_rfc3339(),
        }
    }
}

// ---------------------------------------------------------------------------
// SkillSignature — on-disk signature envelope
// ---------------------------------------------------------------------------

/// The on-disk signature envelope stored in `.signature` files.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SkillSignature {
    /// Algorithm identifier (always "ed25519").
    algorithm: String,
    /// Base64-encoded Ed25519 signature.
    signature: String,
    /// Base64-encoded signer public key.
    public_key: String,
    /// Optional signer name hint.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    signer_name: String,
    /// ISO 8601 timestamp when signed.
    signed_at: String,
    /// Number of files covered.
    file_count: usize,
    /// SHA-256 hex of the aggregate content hash.
    hash: String,
}

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

/// Configuration for the signature verifier.
#[derive(Debug, Clone)]
pub struct Config {
    /// Whether signature verification is enabled.
    pub enabled: bool,
    /// If true, unsigned skills are rejected; if false, warn only.
    pub strict: bool,
    /// Path to the trust store JSON file. Empty means in-memory.
    pub trust_store_path: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            strict: false,
            trust_store_path: String::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Verifier
// ---------------------------------------------------------------------------

/// Ed25519 signature verifier with trust store backing.
pub struct Verifier {
    trust_store: TrustStore,
    #[allow(dead_code)]
    config: Config,
}

impl Verifier {
    /// Create a new Verifier with the given configuration.
    ///
    /// If `config.trust_store_path` is empty, an in-memory trust store is used.
    /// If the file does not exist, an empty trust store is used.
    pub fn new(config: Config) -> Result<Self, String> {
        let ts = if config.trust_store_path.is_empty() {
            TrustStore::in_memory()
        } else {
            TrustStore::new(Some(&config.trust_store_path))
        };
        Ok(Self {
            trust_store: ts,
            config,
        })
    }

    /// Get a reference to the underlying trust store.
    pub fn trust_store(&self) -> &TrustStore {
        &self.trust_store
    }

    /// Verify the signature of an entire skill directory.
    ///
    /// Reads the `.signature` file inside `skill_path`, recomputes the aggregate
    /// hash over all files (excluding `.signature`), and checks the Ed25519
    /// signature against the embedded public key.
    pub fn verify_skill(&self, skill_path: &Path) -> VerificationResult {
        let now = chrono::Local::now().to_rfc3339();

        // Validate the path exists and is a directory.
        if !skill_path.exists() {
            let r = VerificationResult {
                valid: false,
                signer: String::new(),
                trust_level: TrustLevel::Unknown,
                algorithm: ALGORITHM_NAME.to_string(),
                error: "cannot access skill path: not found".to_string(),
                files_verified: 0,
                timestamp: now,
            };
            return r;
        }
        if !skill_path.is_dir() {
            let r = VerificationResult {
                valid: false,
                signer: String::new(),
                trust_level: TrustLevel::Unknown,
                algorithm: ALGORITHM_NAME.to_string(),
                error: "skill path is not a directory".to_string(),
                files_verified: 0,
                timestamp: now,
            };
            return r;
        }

        // Read the.signature file.
        let sig_path = skill_path.join(SIGNATURE_FILE_NAME);
        let sig_data = match std::fs::read_to_string(&sig_path) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return VerificationResult {
                    valid: false,
                    signer: String::new(),
                    trust_level: TrustLevel::Unknown,
                    algorithm: ALGORITHM_NAME.to_string(),
                    error: "no signature file found (.signature)".to_string(),
                    files_verified: 0,
                    timestamp: now,
                };
            }
            Err(e) => {
                return VerificationResult {
                    valid: false,
                    signer: String::new(),
                    trust_level: TrustLevel::Unknown,
                    algorithm: ALGORITHM_NAME.to_string(),
                    error: format!("cannot read signature file: {}", e),
                    files_verified: 0,
                    timestamp: now,
                };
            }
        };

        // Parse the signature envelope.
        let sig: SkillSignature = match serde_json::from_str(&sig_data) {
            Ok(s) => s,
            Err(e) => {
                return VerificationResult {
                    valid: false,
                    signer: String::new(),
                    trust_level: TrustLevel::Unknown,
                    algorithm: ALGORITHM_NAME.to_string(),
                    error: format!("invalid signature format: {}", e),
                    files_verified: 0,
                    timestamp: now,
                };
            }
        };

        if sig.algorithm != ALGORITHM_NAME {
            let algo = sig.algorithm.clone();
            return VerificationResult {
                valid: false,
                signer: String::new(),
                trust_level: TrustLevel::Unknown,
                algorithm: algo,
                error: format!("unsupported algorithm: {}", sig.algorithm),
                files_verified: 0,
                timestamp: now,
            };
        }

        // Decode the public key.
        let verifying_key = match import_public_key(&sig.public_key) {
            Ok(vk) => vk,
            Err(e) => {
                return VerificationResult {
                    valid: false,
                    signer: String::new(),
                    trust_level: TrustLevel::Unknown,
                    algorithm: ALGORITHM_NAME.to_string(),
                    error: format!("invalid public key in signature: {}", e),
                    files_verified: 0,
                    timestamp: now,
                };
            }
        };

        // Decode the signature bytes.
        let sig_bytes = match base64::engine::general_purpose::STANDARD.decode(&sig.signature) {
            Ok(b) => b,
            Err(e) => {
                return VerificationResult {
                    valid: false,
                    signer: String::new(),
                    trust_level: TrustLevel::Unknown,
                    algorithm: ALGORITHM_NAME.to_string(),
                    error: format!("invalid signature encoding: {}", e),
                    files_verified: 0,
                    timestamp: now,
                };
            }
        };

        if sig_bytes.len() != 64 {
            return VerificationResult {
                valid: false,
                signer: String::new(),
                trust_level: TrustLevel::Unknown,
                algorithm: ALGORITHM_NAME.to_string(),
                error: format!(
                    "invalid signature length: expected 64 bytes, got {}",
                    sig_bytes.len()
                ),
                files_verified: 0,
                timestamp: now,
            };
        }

        // Compute the aggregate hash of all files in the directory (excluding.signature).
        let (aggregate_hash, file_count) = match compute_directory_hash(skill_path) {
            Ok(r) => r,
            Err(e) => {
                return VerificationResult {
                    valid: false,
                    signer: String::new(),
                    trust_level: TrustLevel::Unknown,
                    algorithm: ALGORITHM_NAME.to_string(),
                    error: format!("failed to hash directory: {}", e),
                    files_verified: 0,
                    timestamp: now,
                };
            }
        };

        // Check the embedded hash against the computed one.
        let computed_hex = hex_encode(&aggregate_hash);
        if sig.hash != computed_hex {
            return VerificationResult {
                valid: false,
                signer: String::new(),
                trust_level: TrustLevel::Unknown,
                algorithm: ALGORITHM_NAME.to_string(),
                error: "content hash mismatch -- files have been modified".to_string(),
                files_verified: file_count,
                timestamp: now,
            };
        }

        // Verify the Ed25519 signature over the aggregate hash.
        let mut sig_arr = [0u8; 64];
        sig_arr.copy_from_slice(&sig_bytes[..64]);
        let ed25519_sig = Signature::from_bytes(&sig_arr);
        if verifying_key.verify(&aggregate_hash, &ed25519_sig).is_err() {
            return VerificationResult {
                valid: false,
                signer: String::new(),
                trust_level: TrustLevel::Unknown,
                algorithm: ALGORITHM_NAME.to_string(),
                error: "signature verification failed".to_string(),
                files_verified: file_count,
                timestamp: now,
            };
        }

        // Look up the signer in the trust store.
        let mut signer_name = sig.signer_name;
        let (trust_level, trusted) = self.trust_store.is_trusted(&sig.public_key);
        if trusted {
            // Prefer the trust store name over the embedded hint.
            if let Some(k) = self.trust_store.get_key(&sig.public_key) {
                signer_name = k.name;
            }
        }

        VerificationResult {
            valid: true,
            signer: signer_name,
            trust_level,
            algorithm: ALGORITHM_NAME.to_string(),
            error: String::new(),
            files_verified: file_count,
            timestamp: now,
        }
    }

    /// Verify the Ed25519 signature of a single file.
    ///
    /// The signature should be the raw Ed25519 signature bytes (64 bytes).
    /// The verification computes SHA-256 of the file content and checks it
    /// against all keys in the trust store (skipping revoked keys).
    pub fn verify_file(
        &self,
        file_path: &Path,
        signature: &[u8],
    ) -> Result<VerificationResult, String> {
        let now = chrono::Local::now().to_rfc3339();

        let content = std::fs::read(file_path).map_err(|e| format!("cannot read file: {}", e))?;

        let hash = Sha256::digest(&content);

        // Try all keys in the trust store.
        let keys = self.trust_store.list_keys();
        for k in &keys {
            if k.level == TrustLevel::Revoked {
                continue;
            }
            if let Ok(verifying_key) = import_public_key(&k.public_key)
                && signature.len() == 64
            {
                let mut sig_arr = [0u8; 64];
                sig_arr.copy_from_slice(signature);
                let sig = Signature::from_bytes(&sig_arr);
                if verifying_key.verify(&hash, &sig).is_ok() {
                    return Ok(VerificationResult {
                        valid: true,
                        signer: k.name.clone(),
                        trust_level: k.level,
                        algorithm: ALGORITHM_NAME.to_string(),
                        error: String::new(),
                        files_verified: 1,
                        timestamp: now,
                    });
                }
            }
        }

        Ok(VerificationResult {
            valid: false,
            signer: String::new(),
            trust_level: TrustLevel::Unknown,
            algorithm: ALGORITHM_NAME.to_string(),
            error: "signature does not match any trusted key".to_string(),
            files_verified: 1,
            timestamp: now,
        })
    }
}

// ---------------------------------------------------------------------------
// Free functions — key generation, signing, verification
// ---------------------------------------------------------------------------

/// Key pair for signing (hex-encoded).
pub struct KeyPair {
    /// Hex-encoded Ed25519 private key (64 hex chars = 32 bytes seed).
    pub private_key: String,
    /// Hex-encoded Ed25519 public key (64 hex chars = 32 bytes).
    pub public_key: String,
}

/// Debug 脱敏：private_key 只露长度（Debug/日志输出不得携带私钥任何明文
/// 片段）；public_key 非秘密原样。
impl std::fmt::Debug for KeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyPair")
            .field(
                "private_key",
                &format!("<redacted; {} hex chars>", self.private_key.len()),
            )
            .field("public_key", &self.public_key)
            .finish()
    }
}

/// Generate a new Ed25519 key pair.
pub fn generate_key_pair() -> Result<KeyPair, String> {
    let mut csprng = OsRng;
    let signing_key = SigningKey::generate(&mut csprng);
    let verifying_key = signing_key.verifying_key();

    Ok(KeyPair {
        private_key: hex_encode(signing_key.to_bytes().as_ref()),
        public_key: hex_encode(verifying_key.to_bytes().as_ref()),
    })
}

/// Export a public key as a base64 string.
pub fn export_public_key(verifying_key: &VerifyingKey) -> String {
    base64::engine::general_purpose::STANDARD.encode(verifying_key.to_bytes().as_ref())
}

/// Import a public key from a base64 string.
pub fn import_public_key(b64: &str) -> Result<VerifyingKey, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|e| format!("invalid base64: {}", e))?;
    if bytes.len() != 32 {
        return Err(format!(
            "invalid public key size: expected 32 bytes, got {}",
            bytes.len()
        ));
    }
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&bytes);
    VerifyingKey::from_bytes(&arr).map_err(|e| format!("invalid public key: {}", e))
}

/// Compute a SHA-256 fingerprint (hex) of a public key string, suitable for display.
pub fn compute_fingerprint(public_key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(public_key.as_bytes());
    hex_encode(&hasher.finalize())
}

/// Sign a single file.
///
/// Computes SHA-256 of the file content and signs the hash with the provided
/// signing key. Returns the raw 64-byte Ed25519 signature.
pub fn sign_file(file_path: &Path, signing_key: &SigningKey) -> Result<Vec<u8>, String> {
    let content = std::fs::read(file_path).map_err(|e| format!("cannot read file: {}", e))?;

    let hash = Sha256::digest(&content);
    let sig = signing_key.sign(&hash);
    Ok(sig.to_bytes().to_vec())
}

/// Verify a single file's signature against a specific public key.
///
/// Returns a `VerificationResult` without consulting the trust store.
pub fn verify_file_with_key(
    file_path: &Path,
    verifying_key: &VerifyingKey,
    signature: &[u8],
) -> Result<VerificationResult, String> {
    let now = chrono::Local::now().to_rfc3339();

    let content = std::fs::read(file_path).map_err(|e| format!("cannot read file: {}", e))?;

    let hash = Sha256::digest(&content);

    if signature.len() != 64 {
        return Ok(VerificationResult {
            valid: false,
            signer: String::new(),
            trust_level: TrustLevel::Unknown,
            algorithm: ALGORITHM_NAME.to_string(),
            error: format!("invalid signature length: {}", signature.len()),
            files_verified: 1,
            timestamp: now,
        });
    }

    let mut sig_arr = [0u8; 64];
    sig_arr.copy_from_slice(signature);
    let sig = Signature::from_bytes(&sig_arr);

    if verifying_key.verify(&hash, &sig).is_err() {
        return Ok(VerificationResult {
            valid: false,
            signer: String::new(),
            trust_level: TrustLevel::Unknown,
            algorithm: ALGORITHM_NAME.to_string(),
            error: "signature verification failed".to_string(),
            files_verified: 1,
            timestamp: now,
        });
    }

    Ok(VerificationResult {
        valid: true,
        signer: String::new(),
        trust_level: TrustLevel::Unknown,
        algorithm: ALGORITHM_NAME.to_string(),
        error: String::new(),
        files_verified: 1,
        timestamp: now,
    })
}

/// Sign an entire skill directory and write the `.signature` file.
///
/// Computes the aggregate hash of all files in the directory, signs it with
/// the provided signing key, and writes a `SkillSignature` envelope to
/// `{skill_path}/.signature`.
pub fn sign_skill(
    skill_path: &Path,
    signing_key: &SigningKey,
    signer_name: &str,
) -> Result<(), String> {
    let verifying_key = signing_key.verifying_key();

    let (aggregate_hash, file_count) = compute_directory_hash(skill_path)?;

    let sig = signing_key.sign(&aggregate_hash);

    let envelope = SkillSignature {
        algorithm: ALGORITHM_NAME.to_string(),
        signature: base64::engine::general_purpose::STANDARD.encode(sig.to_bytes().as_ref()),
        public_key: export_public_key(&verifying_key),
        signer_name: signer_name.to_string(),
        signed_at: chrono::Local::now().to_rfc3339(),
        file_count,
        hash: hex_encode(&aggregate_hash),
    };

    let json = serde_json::to_string_pretty(&envelope)
        .map_err(|e| format!("failed to marshal signature: {}", e))?;

    let sig_path = skill_path.join(SIGNATURE_FILE_NAME);
    // BUG-20261206-102：原子写（同族：connectors signing / skills signer
    // 同批收口）——撕裂 = 半截信封 = 验签拒收，信任状态依赖私钥可重签性。
    nemesis_utils::write_file_atomic(&sig_path.to_string_lossy(), json.as_bytes(), 0o644)
        .map_err(|e| format!("failed to write signature file: {}", e))?;

    Ok(())
}

/// Sign content with a private key (hex-encoded private key seed).
///
/// This is a convenience function that creates a `SigningKey` from the hex
/// private key, signs the content directly (not hashing first), and returns
/// the hex-encoded signature. Used by the existing test suite.
pub fn sign_content_hex(content: &str, private_key_hex: &str) -> Result<String, String> {
    let pk_bytes = hex_decode_32(private_key_hex)?;
    let signing_key = SigningKey::from_bytes(&pk_bytes);
    let signature = signing_key.sign(content.as_bytes());
    Ok(hex_encode(signature.to_bytes().as_ref()))
}

/// Derive the hex-encoded public key from a hex-encoded private key seed.
///
/// Signing flows that must publish the matching `public-key` field alongside
/// the signature (e.g. plugin manifests) use this instead of round-tripping
/// through base64 helpers.
pub fn derive_public_key_hex(private_key_hex: &str) -> Result<String, String> {
    let pk_bytes = hex_decode_32(private_key_hex)?;
    let signing_key = SigningKey::from_bytes(&pk_bytes);
    Ok(hex_encode(signing_key.verifying_key().to_bytes().as_ref()))
}

/// Verify a signature against content and a public key (hex-encoded).
///
/// Used by the existing `SignatureVerifier` compatibility layer.
pub fn verify_signature_ed25519(content: &[u8], signature_hex: &str, public_key_hex: &str) -> bool {
    if let Ok(sig_bytes) = hex_decode_vec(signature_hex)
        && let Ok(pk_bytes) = hex_decode_32(public_key_hex)
        && let Ok(verifying_key) = VerifyingKey::from_bytes(&pk_bytes)
        && sig_bytes.len() == 64
    {
        let mut sig_arr = [0u8; 64];
        sig_arr.copy_from_slice(&sig_bytes[..64]);
        let sig = Signature::from_bytes(&sig_arr);
        return verifying_key.verify(content, &sig).is_ok();
    }
    false
}

// ---------------------------------------------------------------------------
// Directory hash
// ---------------------------------------------------------------------------

/// Compute a deterministic hash over all regular files in the given directory
/// (excluding the `.signature` file).
///
/// Files are sorted by their relative path (forward-slash normalized). Each
/// file contributes its relative path bytes followed by its SHA-256 hash.
/// The SHA-256 of the concatenation of all contributions is returned as the
/// aggregate hash.
fn compute_directory_hash(dir_path: &Path) -> Result<([u8; 32], usize), String> {
    let mut entries: Vec<(String, [u8; 32])> = Vec::new();

    let walker = walkdir::WalkDir::new(dir_path)
        .into_iter()
        .filter_entry(|e| {
            // Skip the signature file at the root level.
            if !e.file_type().is_dir() && e.file_name() == SIGNATURE_FILE_NAME {
                let rel = e.path().strip_prefix(dir_path).unwrap_or(e.path());
                // Only skip the root-level.signature
                rel.parent().is_some_and(|p| !p.as_os_str().is_empty())
            } else {
                true
            }
        });

    for entry in walker {
        let entry = entry.map_err(|e| format!("walk error: {}", e))?;
        if entry.file_type().is_dir() {
            continue;
        }
        // Skip the.signature file.
        if entry.file_name() == SIGNATURE_FILE_NAME {
            // Check if it's at the root level of the skill dir.
            let rel = entry.path().strip_prefix(dir_path).unwrap_or(entry.path());
            if rel.parent().is_none_or(|p| p.as_os_str().is_empty()) {
                continue;
            }
        }

        let rel = entry
            .path()
            .strip_prefix(dir_path)
            .map_err(|e| format!("cannot compute relative path: {}", e))?;
        // Normalize to forward slashes for cross-platform determinism.
        let rel_str = rel.to_string_lossy().replace('\\', "/");

        let content = std::fs::read(entry.path())
            .map_err(|e| format!("cannot read file {}: {}", rel_str, e))?;

        let hash = Sha256::digest(&content);
        entries.push((rel_str, hash.into()));
    }

    // Sort by relative path for deterministic ordering.
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    // Concatenate path + hash for each entry.
    let mut buf: Vec<u8> = Vec::new();
    for (rel, hash) in &entries {
        buf.extend_from_slice(rel.as_bytes());
        buf.extend_from_slice(hash);
    }

    let aggregate = Sha256::digest(&buf);
    Ok((aggregate.into(), entries.len()))
}

// ---------------------------------------------------------------------------
// Hex utilities
// ---------------------------------------------------------------------------

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

fn hex_decode_32(hex: &str) -> Result<[u8; 32], String> {
    let hex = hex.trim();
    if !hex.is_ascii() {
        // 长度门只数字节；非 ASCII 输入（远端技能签名字段可控行）会让
        // 下面的字节切片落在多字节字符中间直接 panic——先诚实拒绝。
        return Err("non-ascii hex".to_string());
    }
    if hex.len() != 64 {
        return Err(format!("expected 64 hex chars, got {}", hex.len()));
    }
    let mut arr = [0u8; 32];
    for i in 0..32 {
        arr[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(|e| e.to_string())?;
    }
    Ok(arr)
}

fn hex_decode_vec(hex: &str) -> Result<Vec<u8>, String> {
    let hex = hex.trim();
    if !hex.is_ascii() {
        // 偶数长度门同样只数字节——见 hex_decode_32 注记。
        return Err("non-ascii hex".to_string());
    }
    if !hex.len().is_multiple_of(2) {
        return Err("odd hex length".to_string());
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).map_err(|e| e.to_string()))
        .collect()
}

// ---------------------------------------------------------------------------
// Legacy SignatureVerifier (compatibility)
// ---------------------------------------------------------------------------

/// Legacy Ed25519 skill signature verifier (for backward compatibility).
///
/// This struct wraps a `TrustStore` and provides a simpler API that uses
/// hex-encoded keys and signatures. For new code, prefer using `Verifier`
/// directly.
pub struct SignatureVerifier {
    trust_store: TrustStore,
}

impl SignatureVerifier {
    /// Create a new verifier backed by a fresh (empty) trust store.
    pub fn new() -> Self {
        Self {
            trust_store: TrustStore::in_memory(),
        }
    }

    /// Create a verifier that shares an existing trust store.
    pub fn with_trust_store(trust_store: TrustStore) -> Self {
        Self { trust_store }
    }

    /// Create a verifier with file-persisted trust store.
    pub fn with_persistence(path: impl Into<std::path::PathBuf>) -> Self {
        Self {
            trust_store: TrustStore::new(Some(path)),
        }
    }

    /// Borrow the trust store (read-only).
    pub fn trust_store_ref(&self) -> &TrustStore {
        &self.trust_store
    }

    /// Verify a signature against content and a public key.
    pub fn verify_signature(&self, content: &str, signature: &str, public_key: &str) -> bool {
        // Step 1: key must be trusted.
        if !self.trust_store.is_trusted(public_key).1 {
            return false;
        }

        // Step 2: Ed25519 verification (哈希 fallback 已删——
        // sha256(content||pubkey) 任何人可算，公钥是公开信息，留着它等于
        // 任何持受信公钥字符串的攻击者都能对任意内容伪造"签名"）。
        verify_signature_ed25519(content.as_bytes(), signature, public_key)
    }

    /// Verify a signature against raw bytes and a public key.
    ///
    /// 字节串变体（skills 目录签名用——文件原始字节不保证 UTF-8）；判定
    /// 顺序与 [`Self::verify_signature`] 一致：信任检查 → Ed25519
    /// （哈希 fallback 已删，理由同上）。
    pub fn verify_signature_bytes(
        &self,
        content: &[u8],
        signature: &str,
        public_key: &str,
    ) -> bool {
        // Step 1: key must be trusted.
        if !self.trust_store.is_trusted(public_key).1 {
            return false;
        }

        // Step 2: Ed25519 verification only.
        verify_signature_ed25519(content, signature, public_key)
    }

    /// Convenience: add a trusted key through the verifier.
    pub fn add_trusted_key(&self, public_key: &str, label: &str) {
        self.trust_store
            .add_key(public_key, label, TrustLevel::Verified);
    }

    /// Verify a skill payload given as raw bytes.
    pub fn verify_skill_bytes(
        &self,
        content: &[u8],
        signature_hex: &str,
        public_key_hex: &str,
    ) -> SkillVerification {
        let (_, trusted) = self.trust_store.is_trusted(public_key_hex);
        let trust_level = self.trust_store.trust_level(public_key_hex);
        let valid = self.verify_signature_bytes(content, signature_hex, public_key_hex);

        SkillVerification {
            valid,
            trusted,
            trust_level,
            public_key: public_key_hex.to_string(),
            error: if !valid {
                "signature verification failed".to_string()
            } else {
                String::new()
            },
        }
    }

    /// Verify a skill file.
    pub fn verify_skill(
        &self,
        content: &str,
        signature_hex: &str,
        public_key_hex: &str,
    ) -> SkillVerification {
        let (_, trusted) = self.trust_store.is_trusted(public_key_hex);
        let trust_level = self.trust_store.trust_level(public_key_hex);
        let valid = self.verify_signature(content, signature_hex, public_key_hex);

        SkillVerification {
            valid,
            trusted,
            trust_level,
            public_key: public_key_hex.to_string(),
            error: if !valid {
                "signature verification failed".to_string()
            } else {
                String::new()
            },
        }
    }
}

impl Default for SignatureVerifier {
    fn default() -> Self {
        Self::new()
    }
}

/// Result of legacy skill verification.
#[derive(Debug, Clone)]
pub struct SkillVerification {
    pub valid: bool,
    pub trusted: bool,
    pub trust_level: TrustLevel,
    pub public_key: String,
    pub error: String,
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod cov_tests;
#[cfg(test)]
mod tests;

//! Skill signer - Ed25519 skill signing wrapper.
//!
//! Wraps the nemesis-security::signature module with skill-specific logic
//! for signing, verifying, and generating key pairs for skills.

use std::path::Path;

use ed25519_dalek::Signer;
use serde::{Deserialize, Serialize};
use tracing::debug;

use nemesis_security::signature::{
    SignatureVerifier, SkillVerification, TrustLevel, TrustStore, generate_key_pair,
};

use nemesis_types::error::{NemesisError, Result};

/// Metadata for a generated key pair, saved alongside the keys.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct KeyMetadata {
    public_key: String,
    fingerprint: String,
    algorithm: String,
}

/// High-level skill signing and verification operations.
///
/// Wraps the security signature package with skill-specific logic,
/// including directory scanning and manifest-based signing.
pub struct SkillSigner {
    verifier: SignatureVerifier,
}

impl SkillSigner {
    /// Create a SkillSigner with an in-memory trust store.
    pub fn new() -> Self {
        Self {
            verifier: SignatureVerifier::new(),
        }
    }

    /// Create a SkillSigner with a file-persisted trust store.
    pub fn with_persistence(config_path: &str) -> Self {
        let verifier = SignatureVerifier::with_persistence(config_path);
        Self { verifier }
    }

    /// Sign all files in a skill directory.
    ///
    /// Walks the skill directory, concatenates all file contents, signs the
    /// combined content with the private key, and writes a `.signature` manifest.
    ///
    /// `key_path` should point to a file containing the hex-encoded Ed25519
    /// private key (64 hex chars = 32 bytes).
    pub fn sign_skill(&self, skill_path: &str, key_path: &str) -> Result<()> {
        let skill_dir = Path::new(skill_path);
        if !skill_dir.exists() || !skill_dir.is_dir() {
            return Err(NemesisError::Validation(format!(
                "skill path is not a directory: {}",
                skill_path
            )));
        }

        // Load the private key.
        let private_key_hex = std::fs::read_to_string(key_path)
            .map_err(NemesisError::Io)?
            .trim()
            .to_string();

        // Parse into a SigningKey.
        let pk_bytes = hex_decode(&private_key_hex)
            .map_err(|e| NemesisError::Security(format!("invalid private key: {}", e)))?;
        let signing_key = ed25519_dalek::SigningKey::from_bytes(&pk_bytes);
        let verifying_key = signing_key.verifying_key();
        let public_key_hex = hex_encode(verifying_key.to_bytes().as_ref());

        // Build manifest content (same method used by verify_skill).
        let manifest = self.build_manifest(skill_dir)?;

        // Sign the manifest content using Ed25519（原始字节载荷）.
        let signature_bytes = signing_key.sign(&manifest.content);
        let signature_hex = hex_encode(signature_bytes.to_bytes().as_ref());

        // Write.signature file.
        let sig_path = skill_dir.join(".signature");
        let sig_data = serde_json::json!({
            "algorithm": "ed25519",
            "public_key": public_key_hex,
            "signature": signature_hex,
            "files": manifest.files,
        });
        let sig_json =
            serde_json::to_string_pretty(&sig_data).map_err(NemesisError::Serialization)?;
        // BUG-20261206-102：原子写——.signature 是持久信任状态（重签依赖
        // 私钥在手，非公钥/meta 那类可重生成产物），撕裂 = skill 验签失败
        // 拒收。与同函数私钥写同纪律（BUG-20261120-034 同族）。
        nemesis_utils::write_file_atomic(
            sig_path.to_string_lossy().as_ref(),
            sig_json.as_bytes(),
            0o644,
        )
        .map_err(NemesisError::Other)?;

        debug!("Signed skill at {}", skill_path);
        Ok(())
    }

    /// Verify the signature of a skill directory.
    ///
    /// Reads the `.signature` file, verifies the signature against the
    /// directory contents, and checks the trust store for the public key.
    pub fn verify_skill(&self, skill_path: &str) -> Result<SkillVerification> {
        let skill_dir = Path::new(skill_path);
        if !skill_dir.exists() || !skill_dir.is_dir() {
            return Err(NemesisError::Validation(format!(
                "skill path is not a directory: {}",
                skill_path
            )));
        }

        let sig_path = skill_dir.join(".signature");
        if !sig_path.exists() {
            return Ok(SkillVerification {
                valid: false,
                trusted: false,
                trust_level: TrustLevel::Unknown,
                public_key: String::new(),
                error: "no .signature file found".to_string(),
            });
        }

        let sig_data: serde_json::Value = std::fs::read_to_string(&sig_path)
            .map_err(NemesisError::Io)
            .and_then(|s| serde_json::from_str(&s).map_err(NemesisError::Serialization))?;

        let public_key = sig_data["public_key"].as_str().unwrap_or("").to_string();
        let signature = sig_data["signature"].as_str().unwrap_or("").to_string();

        // Rebuild manifest content for verification (same method as sign_skill).
        let manifest = self.build_manifest(skill_dir)?;

        Ok(self
            .verifier
            .verify_skill_bytes(&manifest.content, &signature, &public_key))
    }

    /// Generate a new Ed25519 key pair and save to output directory.
    ///
    /// Saves `skill_sign.key` (private key) and `skill_sign.pub` (public key).
    /// Also saves `skill_sign.meta.json` with human-readable metadata.
    /// Returns the output directory path.
    pub fn generate_key_pair(output_dir: &str) -> Result<String> {
        let out_path = Path::new(output_dir);
        std::fs::create_dir_all(out_path).map_err(NemesisError::Io)?;

        let key_pair = generate_key_pair()
            .map_err(|e| NemesisError::Security(format!("failed to generate key pair: {}", e)))?;

        // Save private key.：私钥落盘 0o600 + 原子写（对齐
        // auth.json 的凭据面纪律——裸 std::fs::write 在 Unix
        // 按 umask 常为 0644 世界可读，进程中断撕裂 = 半截 hex key）。
        // 公钥与 meta 非敏感，维持普通写。
        let priv_path = out_path.join("skill_sign.key");
        nemesis_utils::write_file_atomic(
            priv_path.to_string_lossy().as_ref(),
            key_pair.private_key.as_bytes(),
            0o600,
        )
        .map_err(NemesisError::Other)?;

        // Save public key.
        let pub_path = out_path.join("skill_sign.pub");
        std::fs::write(&pub_path, &key_pair.public_key).map_err(NemesisError::Io)?;

        // Save metadata.
        let fingerprint = compute_public_key_fingerprint(&key_pair.public_key);
        let metadata = KeyMetadata {
            public_key: key_pair.public_key.clone(),
            fingerprint,
            algorithm: "ed25519".to_string(),
        };
        let meta_path = out_path.join("skill_sign.meta.json");
        let meta_json =
            serde_json::to_string_pretty(&metadata).map_err(NemesisError::Serialization)?;
        std::fs::write(&meta_path, meta_json).map_err(NemesisError::Io)?;

        debug!("Generated key pair in {}", output_dir);
        Ok(output_dir.to_string())
    }

    /// Borrow the underlying verifier for advanced operations.
    pub fn verifier(&self) -> &SignatureVerifier {
        &self.verifier
    }

    /// Borrow the underlying trust store.
    pub fn trust_store(&self) -> &TrustStore {
        self.verifier.trust_store_ref()
    }

    /// Build a deterministic manifest of all files in a skill directory.
    ///
    /// 先递归收集文件清单并按规范化相对路径排序（分隔符统一 `/`），再逐个
    /// 读**原始字节**参与拼接与哈希——签名载荷与 read_dir 枚举顺序、平台
    /// 分隔符、UTF-8 有效性全部解耦（复查修复：此前拼接跟随
    /// 枚举顺序、Windows `\` 分隔符直接进载荷（跨平台签验必失败）、非
    /// UTF-8 文件令整个签名/验证报错）。
    fn build_manifest(&self, skill_dir: &Path) -> std::result::Result<SkillManifest, NemesisError> {
        use sha2::{Digest, Sha256};

        let mut paths = Vec::new();
        Self::collect_files(skill_dir, skill_dir, &mut paths)?;
        paths.sort_by(|a, b| a.0.cmp(&b.0));

        let mut files = Vec::with_capacity(paths.len());
        let mut combined = Vec::new();
        for (relative, abs) in &paths {
            let content = std::fs::read(abs).map_err(NemesisError::Io)?;

            let mut hasher = Sha256::new();
            hasher.update(&content);
            let hash = format!("{:x}", hasher.finalize());

            combined.extend_from_slice(relative.as_bytes());
            combined.push(b'\n');
            combined.extend_from_slice(&content);
            combined.push(b'\n');

            files.push(FileEntry {
                path: relative.clone(),
                hash,
            });
        }

        Ok(SkillManifest {
            content: combined,
            files,
            public_key_hint: String::new(),
        })
    }

    /// 递归收集（规范化相对路径, 绝对路径）清单；系统元数据条目跳过
    /// （[`crate::types::is_metadata_entry`]——`.signature` 自引用必须排除，
    /// 安装后落盘的 `.skill-origin.json` 同理；其余点开头文件照常入
    /// manifest。BUG-20261111-065：旧 blanket 点前缀跳过让载荷文件置身
    /// 签名之外）。
    fn collect_files(
        base: &Path,
        current: &Path,
        out: &mut Vec<(String, std::path::PathBuf)>,
    ) -> std::result::Result<(), NemesisError> {
        let entries = std::fs::read_dir(current).map_err(NemesisError::Io)?;
        for entry in entries {
            let entry = entry.map_err(NemesisError::Io)?;
            let path = entry.path();

            let name = entry.file_name().to_string_lossy().to_string();
            if crate::types::is_metadata_entry(&name) {
                continue;
            }

            // 链接条目（symlink/junction）不跟进也不进载荷——与 lockfile.rs
            // /lint.rs 同口径（BUG-20261110-059 同族）：技能包内 symlink 可
            // 指向安装主机任意文件，跟随读取即越界；目录环更是无限递归栈
            // 溢出（entry.file_type() 不跟随链接，Path::is_dir() 会跟随）。
            let ft = entry.file_type().map_err(NemesisError::Io)?;
            if ft.is_symlink() {
                continue;
            }

            if ft.is_dir() {
                Self::collect_files(base, &path, out)?;
            } else if ft.is_file() {
                // 相对路径规范化：组件以 `/` 连接（Windows `\` 不进载荷，
                // 签名跨平台可验）。
                let relative = path
                    .strip_prefix(base)
                    .unwrap_or(&path)
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().to_string())
                    .collect::<Vec<_>>()
                    .join("/");
                out.push((relative, path));
            }
        }
        Ok(())
    }
}

impl Default for SkillSigner {
    fn default() -> Self {
        Self::new()
    }
}

/// A file entry in the skill manifest.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct FileEntry {
    path: String,
    hash: String,
}

/// The combined manifest of a skill directory.
struct SkillManifest {
    /// 签名载荷（原始字节——文件内容不保证 UTF-8）。
    content: Vec<u8>,
    files: Vec<FileEntry>,
    #[allow(dead_code)]
    public_key_hint: String,
}

/// Compute a SHA-256 fingerprint of the public key.
fn compute_public_key_fingerprint(public_key: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(public_key.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Encode bytes to hex string.
fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Decode hex string to 32 bytes.
fn hex_decode(hex: &str) -> std::result::Result<[u8; 32], String> {
    let hex = hex.trim();
    if hex.len() != 64 {
        return Err(format!("expected 64 hex chars, got {}", hex.len()));
    }
    // 非 ASCII 输入（字节数可能恰为 64 但含多字节字符）
    // 会让下方 `&hex[i*2..i*2+2]` 字节切片落在 char boundary 之外直接 panic
    // ——key 文件内容写坏时应报 Err 而非崩调用方，前置 ASCII 检查。
    if !hex.is_ascii() {
        return Err(format!(
            "expected 64 ASCII hex chars, got {} bytes containing non-ASCII",
            hex.len()
        ));
    }
    let mut arr = [0u8; 32];
    for i in 0..32 {
        arr[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(|e| e.to_string())?;
    }
    Ok(arr)
}

#[cfg(test)]
mod tests;

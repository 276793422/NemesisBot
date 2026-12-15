//! 静态加密（#59，W3 批二）装配点。
//!
//! 职责（gateway / run / acp / agent / mcp_serve / skills 共用——全部经
//! [`build_security_plugin_with` 顶部] 调用，与安全装配同点不同闸）：
//! 1. 读 `<home>/config.json` 的 `security.storage_encryption` typed 段。
//! 2. 总闸开时：为缺失组件自动 provision DEK（32B CSPRNG → hex 入
//!    vault，别名 `storage/<component>`，domain=storage）。
//! 3. `storage_enc::configure` + 注册 DEK provider（现开现解锁无缓存，
//!    与 [`crate::security::vault_runtime`] 解析纪律同源——`vault set`/轮换落盘后
//!    下一次解析即生效）。
//!
//! 降级纪律（**不 fail-closed**——加密是增强不是依赖）：vault 缺失且无法
//! 建库 / 锁定（argon2 无口令）/ 损坏 → loud WARN + 明文照旧。组件值域
//! 真相源 = 本模块 `SUPPORTED_COMPONENTS`（未知组件 loud WARN）；写侧
//! （chat_log/审计链）按各自 `STORAGE_ENC_COMPONENT` 常量调用，配置里
//! 删掉某组件 = 该组件回落明文。
//!
//! 门控随 nemesis-security（`security` feature off 时本模块不编译——
//! vault 不可得，DEK 无宿主；配置键存在也被忽略，明文照旧）。

use tracing::warn;

/// 当前受支持组件值域（与写侧常量对齐）：
/// - `chat_log`：会话日志（`nemesis-agent/src/chat_log.rs::STORAGE_ENC_COMPONENT`）
/// - `audit_chain`：审计链（`nemesis-security/src/integrity.rs::STORAGE_ENC_COMPONENT`）
const SUPPORTED_COMPONENTS: &[&str] = &["chat_log", "audit_chain"];

/// 装配入口（启动期一次性调用，串行装配无并发面）。
#[cfg(feature = "security")]
pub(crate) fn setup(home: &std::path::Path) {
    let Some(raw) = crate::security::security_setup::read_home_config_raw(home) else {
        return;
    };
    let Some(sec) = raw.get("security") else {
        return;
    };
    let Some(enc) = sec.get("storage_encryption") else {
        return;
    };
    // typed 段直读（避免整档反序列化——off 档批同款 raw 纪律）。
    let enabled = enc
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !enabled {
        return;
    }
    let mut components: Vec<String> = enc
        .get("components")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|c| c.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if components.is_empty() {
        // 手滑空清单 = 回落缺省清单（与 typed default 同源语义）。
        components = SUPPORTED_COMPONENTS.iter().map(|s| s.to_string()).collect();
    }
    for c in &components {
        if !SUPPORTED_COMPONENTS.contains(&c.as_str()) {
            warn!(
                "[StorageEnc] 配置组件 '{c}' 不在受支持值域 {SUPPORTED_COMPONENTS:?}——忽略（写侧不会用到该键）"
            );
        }
    }

    // DEK provision + provider 注册（vault 纪律同源：现开现解锁）。
    let ws = crate::common::workspace_path(home);
    let vault_path = nemesis_path::resolve_vault_path_in_workspace(&ws);
    match provision_and_register(&vault_path, &components) {
        Ok(()) => {
            nemesis_utils::storage_enc::configure(true, components);
            tracing::info!(
                "[StorageEnc] 已启用（组件 {:?}；DEK=vault:storage/<component>；读侧双形态兼容旧明文行）",
                SUPPORTED_COMPONENTS
            );
        }
        Err(e) => {
            warn!("[StorageEnc] vault 不可用，静态加密未启用（明文照旧，不 fail-closed）：{e}");
        }
    }
}

/// provision 缺失 DEK + 注册 provider。vault 打开/建库/解锁任一失败 =
/// Err（调用方 WARN + 明文降级）。
#[cfg(feature = "security")]
fn provision_and_register(
    vault_path: &std::path::Path,
    components: &[String],
) -> Result<(), String> {
    let mut store = crate::security::vault_runtime::open_or_create_unlocked_at(vault_path)?;
    for component in components {
        if !SUPPORTED_COMPONENTS.contains(&component.as_str()) {
            continue;
        }
        let alias = format!("storage/{component}");
        match store.get(&alias) {
            Ok(_) => {} // 已有 DEK：幂等跳过（轮换走 vault set，重启生效）
            Err(nemesis_security::vault::VaultError::UnknownAlias(_)) => {
                let dek = random_dek_hex()?;
                store
                    .set(&alias, &dek, "storage", "storage-encryption DEK (hex 32B)")
                    .map_err(|e| format!("DEK 写入失败（{alias}）: {e}"))?;
                tracing::info!("[StorageEnc] 已生成 {alias} DEK（32B CSPRNG）");
            }
            Err(e) => return Err(format!("DEK 读取失败（{alias}）: {e}")),
        }
    }
    store.save().map_err(|e| format!("vault 保存失败: {e}"))?;
    // provider：每次解析现开 vault（无缓存）——与 vault_runtime 同纪律；
    // hex 解码 + 32B 长度校验失败 = None（storage_enc 侧明文降级 + 限频 WARN）。
    let p = vault_path.to_path_buf();
    nemesis_utils::storage_enc::set_dek_provider(Some(std::sync::Arc::new(
        move |component: &str| {
            let alias = format!("storage/{component}");
            // Zeroizing 在此边界解包（副本进 DEK hex 解码，释放时点由
            // secure-alloc 兜底擦零）。
            let hex = crate::security::vault_runtime::resolve_alias_at(&p, &alias)
                .ok()?
                .as_str()
                .to_string();
            decode_dek_hex(&hex)
        },
    )));
    Ok(())
}

/// 32B CSPRNG → 64 hex 字符（getrandom 已在依赖图；vault 同源 OsRng 纪律）。
#[cfg(feature = "security")]
fn random_dek_hex() -> Result<String, String> {
    let mut buf = [0u8; 32];
    getrandom::getrandom(&mut buf).map_err(|e| format!("CSPRNG 失败: {e}"))?;
    Ok(encode_hex(&buf))
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// hex → 32B DEK；形态非法（长度/字符）= None（调用方降级）。
fn decode_dek_hex(hex: &str) -> Option<Vec<u8>> {
    let h = hex.trim();
    if h.len() != 64 || !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    (0..32)
        .map(|i| u8::from_str_radix(&h[i * 2..i * 2 + 2], 16).ok())
        .collect()
}

#[cfg(test)]
mod tests;

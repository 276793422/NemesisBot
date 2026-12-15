//! 进程级 vault 运行时（vault 计划，2026-09-22 计划）。
//!
//! 依赖环约束：nemesis-config 不能依赖 nemesis-security，所以 `vault:<alias>`
//! 解析器由本模块在 nemesisbot 启动路径注入 `set_global_vault_resolver`。
//! 安装点与 `set_global_credentials_path` 一一对应（gateway / run / agent /
//! acp / eval-worker / skills / credentials CLI），保证任意入口的消费点
//! （provider api_key、channel token、cluster token、MCP env/headers）
//! 都能解析。
//!
//! 语义与 `env:` / `yaml:` 对齐：**每次解析现开 vault 文件、无缓存**——
//! `vault set`/轮换在进程运行中经 CLI 落盘后，下一次解析即生效。文件是
//! KB 级、AES-GCM 解锁微秒级，相比每次解析所服务的 LLM/网络调用可忽略。
//! DPAPI 模式开箱即解（当前用户）；argon2 模式从 `NEMESISBOT_VAULT_PASSPHRASE`
//! 取口令（与 `vault` CLI 同源），缺失则报锁定。vault 缺失/锁定不让进程
//! 起不来，只让**引用它的那一次解析** fail loud。

use std::path::Path;
use zeroize::Zeroizing;

/// 在 nemesisbot 各启动路径调用（与 set_global_credentials_path 同点）。
/// 只注册解析器闭包（捕获 vault 路径），不做 IO；后装覆盖先装。
/// B4（2026-11-08）：同点注册全局**写入器**——question 凭据形态的收取
/// 通道（读/写同一 vault 文件、同一路径拼接点，与 WASM 插件 secret-set
/// 的自持写通道同源语义）。
pub fn install(home: &Path) {
    let ws = crate::common::workspace_path(home);
    let path = nemesis_path::resolve_vault_path_in_workspace(&ws);
    let rpath = path.clone();
    nemesis_config::set_global_vault_resolver(std::sync::Arc::new(move |alias| {
        resolve_alias(&rpath, alias)
    }));
    let wpath = path;
    nemesis_config::set_global_vault_writer(std::sync::Arc::new(move |alias, value| {
        write_alias_at(&wpath, alias, value)
    }));
}

/// 测试纪律（同 crate 测试复用）：按平台默认 vault 模式准备口令 env——
/// argon2id 平台（Linux 等）设固定测试口令，「缺文件自动建库」臂才有得走
/// （无口令 = 诚实 Err 是生产正确语义）；DPAPI 平台（Windows）清除。
/// 值全仓测试统一 `rt-test-pw`：并发测试交错 set 同值，竞态良性。
#[cfg(test)]
pub(crate) fn test_restore_passphrase_env() {
    use nemesis_security::vault::VaultMode;
    if nemesis_security::vault::VaultStore::default_mode() == VaultMode::Argon2id {
        unsafe { std::env::set_var("NEMESISBOT_VAULT_PASSPHRASE", "rt-test-pw") };
    } else {
        unsafe { std::env::remove_var("NEMESISBOT_VAULT_PASSPHRASE") };
    }
}

/// 写入裸别名凭据（每次现开现写现存盘，与解析侧「现查无缓存」同纪律）。
/// upsert 语义（`VaultStore::set` 保留 created_at）；vault 文件缺失 = 按
/// 平台默认模式自动建库（DPAPI 免口令；argon2id 无 env 口令 = 诚实 Err）。
/// domain 记 `agent`——与 `plugin`（WASM secret-set）并列的来源标记。
/// 值不落日志：错误串只含别名与根因，不含 value。
///
/// RMW 串行锁（BUG-20261209-022）：open→set→save 整文件读改写，与 WSAPI
/// vault.set / WASM secret-set / 凭据卡 broker 同文件并发——共用
/// `nemesis_security::vault::VAULT_IO_LOCK` 单一真相源，否则并发各持旧
/// 快照互相整文件覆盖、先落盘条目静默丢失。
pub fn write_alias_at(path: &Path, alias: &str, value: &str) -> Result<(), String> {
    let _io = nemesis_security::vault::VAULT_IO_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut store =
        open_or_create_unlocked_at(path).map_err(|e| format!("凭据写入失败（{alias}）：{e}"))?;
    store
        .set(
            alias,
            value,
            "agent",
            "session credential (question secret field)",
        )
        .map_err(|e| format!("凭据写入失败（{alias}）：vault 写入: {e}"))?;
    store
        .save()
        .map_err(|e| format!("凭据写入失败（{alias}）：vault 保存: {e}"))?;
    Ok(())
}

/// `vault:<alias>` → secret。错误带补救指引（vault_ref 约定：fail loud，
/// 绝不静默降级）。
///
/// pub 供同 crate 内非 `vault:` 标准形态的别名消费方复用（WASM 插件桥
/// 的 x-secret 解析——到达时已剥 `vault:` 前缀）。明文以 [`Zeroizing`]
/// 返回（drop 即 volatile 覆写；内存擦除批，2026-12-14）。
pub fn resolve_alias_at(path: &Path, alias: &str) -> Result<Zeroizing<String>, String> {
    let store = open_unlocked(path)?;
    store.get(alias).map_err(|e| {
        format!(
            "vault 别名 '{alias}' 解析失败: {e}——用 `nemesisbot vault set {alias}` 写入；\
             argon2 模式需 NEMESISBOT_VAULT_PASSPHRASE"
        )
    })
}

/// 全局解析器闭包入口（`vault:<alias>` 全前缀形态）。
fn resolve_alias(path: &Path, alias: &str) -> Result<Zeroizing<String>, String> {
    resolve_alias_at(path, alias.strip_prefix("vault:").unwrap_or(alias))
}

/// 原生插件 `secret_get` 宿主面（HostServices v4 尾插，2026-12-06 勾陈
/// 得分物提交通道轮）。命名空间强制住宿主 vtable 单点
/// （nemesis-plugin::host_secret_get——alias 必须带调用插件自己的
/// `plugin/<注册名>/` 前缀，越界 -1 不到达本闭包）；本闭包只管 vault
/// 读取：现开现解锁现查（与 `vault:` 解析器同纪律无缓存），别名不存在
/// = 机器可读 AliasMissing（-3），文件缺席/锁定/IO/解密失败 =
/// Unavailable（-4，细节走信封与宿主日志）。错误串不含秘密原文。
pub fn install_native_plugin_secret_get(home: &Path) {
    let ws = crate::common::workspace_path(home);
    let path = nemesis_path::resolve_vault_path_in_workspace(&ws);
    let invoker: nemesis_plugin::SecretGetInvoker = std::sync::Arc::new(
        move |plugin_name: &str, alias: &str| -> Result<String, nemesis_plugin::SecretLookupFail> {
            use nemesis_plugin::SecretLookupFail;
            use nemesis_security::vault::VaultError;
            let store = open_unlocked_at(&path).map_err(|e| {
                tracing::warn!(
                    target: "native_plugin",
                    "[vault_runtime] plugin {plugin_name} 取 {alias}: {e}"
                );
                SecretLookupFail::Unavailable(e)
            })?;
            match store.get(alias) {
                // 出 FFI 边界放弃包装：SecretGetInvoker 的 ABI 终点是普通
                // String（宿主 vtable 契约，无法携带 Rust 类型包装）——
                // vault_runtime 持有期受 Zeroizing 保护，跨边界后的下游
                // 副本由全局擦零分配器（secure-alloc）free 时点兜底。
                Ok(v) => Ok(v.as_str().to_string()),
                Err(VaultError::UnknownAlias(_)) => Err(SecretLookupFail::AliasMissing),
                Err(e) => {
                    tracing::warn!(
                        target: "native_plugin",
                        "[vault_runtime] plugin {plugin_name} 取 {alias}: {e}"
                    );
                    Err(SecretLookupFail::Unavailable(e.to_string()))
                }
            }
        },
    );
    nemesis_plugin::set_secret_get_invoker(Some(invoker));
    tracing::info!(
        target: "native_plugin",
        "[vault_runtime] secret_get 宿主面已接线（plugin/<注册名>/ 命名空间 + 现开现查无缓存）"
    );
}

/// 打开并解锁 vault 的 pub 变体（agent 迁移的凭据导出用——迁移
/// 编排需要拿整个 [`VaultStore`] 做 export_entries，不是单别名读取）。
/// 语义与私有 [`open_unlocked`] 完全同源（现开现解锁、argon2 走
/// `NEMESISBOT_VAULT_PASSPHRASE`）。
pub fn open_unlocked_at(path: &Path) -> Result<nemesis_security::vault::VaultStore, String> {
    open_unlocked(path)
}

/// 打开（缺文件时按平台默认模式创建）并解锁 vault——自持写通道（WASM
/// 插件面板表单 secret-set）用。与 CLI `open_or_create`（commands/vault.rs）
/// 建库语义同源，但**不交互 prompt**（调用方在常驻进程内，读 stdin 是错的）：
/// DPAPI 免口令直接建；argon2id 只认 `NEMESISBOT_VAULT_PASSPHRASE`，缺失 =
/// 诚实 Err 带 CLI 一次性补救指引（`nemesisbot vault set <alias>` 建库）。
pub fn open_or_create_unlocked_at(
    path: &Path,
) -> Result<nemesis_security::vault::VaultStore, String> {
    use nemesis_security::vault::VaultMode;
    if path.exists() {
        return open_unlocked_at(path);
    }
    let mode = nemesis_security::vault::VaultStore::default_mode();
    let pw = match mode {
        VaultMode::Dpapi => None,
        VaultMode::Argon2id => match std::env::var("NEMESISBOT_VAULT_PASSPHRASE") {
            Ok(p) if !p.is_empty() => Some(Zeroizing::new(p)),
            _ => {
                return Err(format!(
                    "vault 文件不存在（{}）且 argon2id 模式无 NEMESISBOT_VAULT_PASSPHRASE——\
                     headless 进程不能交互输入口令；先跑一次 `nemesisbot vault set <alias>` 建库",
                    path.display()
                ));
            }
        },
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("vault 目录创建失败: {e}（{}）", dir.display()))?;
    }
    nemesis_security::vault::VaultStore::create(path, mode, pw.as_ref().map(|p| p.as_str()))
        .map_err(|e| format!("vault 创建失败: {e}（文件: {}）", path.display()))
}

/// 打开并解锁 vault（每次解析现开）。文件不存在是常见态（还没人 set 过），
/// 报错带创建指引。
fn open_unlocked(path: &Path) -> Result<nemesis_security::vault::VaultStore, String> {
    if !path.exists() {
        return Err(format!(
            "vault 文件不存在（{}）——用 `nemesisbot vault set <alias>` 创建",
            path.display()
        ));
    }
    let mut store = nemesis_security::vault::VaultStore::open(path)
        .map_err(|e| format!("vault 打开失败: {e}（文件: {}）", path.display()))?;
    if !store.is_unlocked() {
        // 口令副本包 Zeroizing（env 块内原件软件不可擦——诚实边界，见交付报告）。
        let pw = std::env::var("NEMESISBOT_VAULT_PASSPHRASE")
            .ok()
            .filter(|p| !p.is_empty())
            .map(Zeroizing::new);
        match pw {
            Some(p) => store
                .unlock(p.as_str())
                .map_err(|e| format!("vault 解锁失败: {e}（检查 NEMESISBOT_VAULT_PASSPHRASE）"))?,
            None => {
                return Err(format!(
                    "vault 已锁定（argon2 模式）——设置 NEMESISBOT_VAULT_PASSPHRASE 后重启进程\
                    （文件: {}）",
                    path.display()
                ));
            }
        }
    }
    Ok(store)
}

#[cfg(test)]
mod tests;

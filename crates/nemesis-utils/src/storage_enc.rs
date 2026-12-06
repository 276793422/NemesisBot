//! 静态加密（#59，W3 批二 2026-12-05）：敏感落盘组件的**行级信封加密**。
//!
//! 设计（W3 计划 #59 节拍板定稿）：
//! - **形态**：明文行外包一层 envelope
//!   `{"enc":"a256gcm","kid":"<component>","nonce":"<b64>","ct":"<b64>"}`
//!   ——单行 JSON，行式存储（jsonl）天然兼容；`kid` = 组件名（解密侧
//!   据此取对应 DEK，同时兼容未来按组件轮换密钥）；nonce 12B 随机
//!   （uuid v4 字节切片，不引 rand）、密文 AES-256-GCM、无 AAD。
//! - **读侧双形态探测**：逐行看前缀，envelope 行解密、明文行原样放行
//!   ——新旧行平滑共存（无存量回填命令，新写入走信封、旧明文照读）。
//! - **DEK**：`vault:storage/<component>` 别名条目（32B AES-256-GCM
//!   密钥），由宿主（gateway 装配点）经 [`set_dek_provider`] 注入获取
//!   闭包——本 crate 是底层工具（nemesis-utils），不得反向依赖 vault
//!   或其宿主。
//! - **降级纪律（不 fail-closed）**：总闸关 / 组件不在清单 / provider
//!   缺席 / DEK 取不到（vault 未初始化或锁定）→ [`encrypt_line`] 返回
//!   明文原样（限频 WARN + degraded 登记），写入照常继续。加密是增强
//!   不是依赖：安全面缺席不能把业务写入卡死。
//! - **篡改语义**：信封行密文被动过 = AEAD 认证失败 → [`decrypt_line`]
//!   返回原串（调用方既有宽容解析跳行 + 本模块限频 WARN 可见）。对
//!   审计链等链式自校验组件，跳行 = hash 断链 = 篡改被诚实检出（verify
//!   恒红），不做「尽力恢复」的假绿色。
//! - **hash 公式零改动**：审计链等消费方先算哈希后序列化，信封只包在
//!   整行外侧——verify 侧先解密再验 hash，公式字节不变。
//!
//! 组件值域（`security.storage_encryption.components`，typed config 同源）：
//! `chat_log`（会话消息 jsonl）/ `audit_chain`（审计链段文件）。
//!
//! 诚实边界：FTS 索引库、boundary 侧车（无消息正文）、replay 账本、
//! capture/llm 报文面等会话树内其余记录面不在 v1 范围。

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use parking_lot::RwLock;
use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// envelope 版本标记（当前唯一值；未来换形态时版本字段区分新旧）。
const ENC_TAG: &str = "a256gcm";
/// 信封行前缀（写入形态固定 = 检测形态精确；明文行不可能以此开头——
/// 会话行首键恒 role/timestamp 族，审计事件首键恒 id/timestamp 族）。
/// pub：格式契约常量（消费方测试/诊断面直引，避免魔数漂移）。
pub const ENVELOPE_PREFIX: &str = "{\"enc\":\"a256gcm\"";
/// DEK 缺席/取失败的 WARN 限频（全局一支够用——告警疲劳防线）。
const WARN_COOLDOWN: Duration = Duration::from_secs(60);

/// DEK 获取闭包：组件名 → 32 字节密钥。None = 该组件当前拿不到 DEK
/// （vault 未初始化/锁定/条目缺失/长度非法）→ 调用方明文降级。
pub type DekProvider = Arc<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>;

#[derive(Default)]
struct EncState {
    /// None = 总闸关（未配置/显式 enabled=false/components 空）。Some =
    /// 总闸开，集合内组件生效。
    components: Option<HashSet<String>>,
    dek_provider: Option<DekProvider>,
}

static STATE: RwLock<EncState> = RwLock::new(EncState {
    components: None,
    dek_provider: None,
});

/// WARN 限频（进程级单支）。
static LAST_WARN: RwLock<Option<Instant>> = RwLock::new(None);

fn warn_throttled(detail: String) {
    {
        let last = LAST_WARN.read();
        if last.is_some_and(|t| t.elapsed() < WARN_COOLDOWN) {
            return;
        }
    }
    *LAST_WARN.write() = Some(Instant::now());
    tracing::warn!(target: "nemesis_utils::storage_enc", "{detail}");
    // 写入降级面登记（gateway 水泵 → SSE system-alert + /ready 降级面，
    // 与 chat_log / audit_chain 同族基建）。
    crate::degraded::report("storage_enc", detail);
}

/// 装配点配置（gateway 启动调用一次；重启生效——不挂 config mtime 热载）。
/// `enabled=false` 或 `components` 空 = 总闸关（清空状态）。
pub fn configure(enabled: bool, components: Vec<String>) {
    let mut st = STATE.write();
    if enabled {
        let set: HashSet<String> = components
            .into_iter()
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty())
            .collect();
        st.components = if set.is_empty() { None } else { Some(set) };
    } else {
        st.components = None;
    }
}

/// 注册 DEK 获取闭包（gateway 装配点调用；`None` = 摘除）。
pub fn set_dek_provider(provider: Option<DekProvider>) {
    STATE.write().dek_provider = provider;
}

/// 组件当前是否在加密生效态（总闸开 + 清单命中 + provider 在场）。
/// 仅供测试/诊断面；写入路径不先查这个（encrypt_line 内部自判）。
pub fn is_active(component: &str) -> bool {
    let st = STATE.read();
    st.components
        .as_ref()
        .is_some_and(|set| set.contains(component))
        && st.dek_provider.is_some()
}

/// 该组件的信封行当前是否**不可读**（provider 缺席，或 provider 对该
/// kid 解析不出 32B 键——vault 未解锁/未初始化/条目缺失）。诊断面消费：
/// chain_verify 等读面对含加密行的文件给诚实注记（「需解锁 vault」而非
/// 误导性的「链断」）。刻意**不带组件闸**——读侧解密（decrypt_line）
/// 是 kid 寻址不走组件清单，可读性只取决于 provider 能否给出键。
pub fn dek_unavailable(component: &str) -> bool {
    let st = STATE.read();
    st.dek_provider
        .as_ref()
        .and_then(|f| f(component))
        .is_none()
}

/// 信封行探测（纯函数）。前缀精确匹配写入形态；后随键的完整性由解析
/// 把关（缺键/坏键 = 解析失败 = 按明文放行 + WARN）。
fn looks_envelope(line: &str) -> bool {
    line.starts_with(ENVELOPE_PREFIX)
}

/// 解密信封行。明文行零拷贝放行；信封行解密失败（认证失败/键损坏/
/// DEK 不可用）返回原串——调用方既有宽容解析纪律接管跳行，本模块限频
/// WARN 留痕。
pub fn decrypt_line<'a>(line: &'a str) -> Cow<'a, str> {
    if !looks_envelope(line) {
        return Cow::Borrowed(line);
    }
    let Some(obj) = serde_json::from_str::<serde_json::Value>(line).ok() else {
        warn_throttled("storage_enc: 信封行 JSON 解析失败（按明文放行）".to_string());
        return Cow::Borrowed(line);
    };
    let tag_ok = obj.get("enc").and_then(|v| v.as_str()) == Some(ENC_TAG);
    // kid 缺席 = 极旧形态容错（按 chat_log 取键——首接入组件，实际不会
    // 出现在生产数据里）。
    let kid = obj
        .get("kid")
        .and_then(|v| v.as_str())
        .unwrap_or("chat_log")
        .to_string();
    let nonce = obj
        .get("nonce")
        .and_then(|v| v.as_str())
        .and_then(|s| B64.decode(s).ok());
    let ct = obj
        .get("ct")
        .and_then(|v| v.as_str())
        .and_then(|s| B64.decode(s).ok());
    let dek = STATE.read().dek_provider.clone();
    let key_bytes = dek.as_ref().and_then(|f| f(&kid));
    let Some(key_bytes) = key_bytes.filter(|k| k.len() == 32) else {
        warn_throttled(format!(
            "storage_enc: 组件 {kid} 信封行 DEK 不可用（vault 未初始化/锁定/条目缺失）——行不可解，按原串放行"
        ));
        return Cow::Borrowed(line);
    };
    if !tag_ok {
        warn_throttled(format!(
            "storage_enc: 未知 envelope 版本（期望 {ENC_TAG}）——按明文放行"
        ));
        return Cow::Borrowed(line);
    }
    let (Some(nonce), Some(ct)) = (nonce, ct) else {
        warn_throttled("storage_enc: 信封行 nonce/ct 键损坏——按明文放行".to_string());
        return Cow::Borrowed(line);
    };
    // nonce 必须 12B（GenericArray::from_slice 长度不符会 panic）——审计
    // 链等读者面可能吃进被篡改/损坏的信封行，长度闸在解码侧，防损坏
    // 数据炸读者进程。
    if nonce.len() != 12 {
        warn_throttled("storage_enc: 信封行 nonce 长度非法（期望 12B）——按明文放行".to_string());
        return Cow::Borrowed(line);
    }
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key_bytes));
    match cipher.decrypt(Nonce::from_slice(&nonce), Payload { msg: &ct, aad: &[] }) {
        Ok(plain) => match String::from_utf8(plain) {
            Ok(s) => Cow::Owned(s),
            Err(_) => {
                warn_throttled("storage_enc: 解密结果非 UTF-8——按明文放行".to_string());
                Cow::Borrowed(line)
            }
        },
        Err(_) => {
            warn_throttled(
                "storage_enc: 信封行 AEAD 认证失败（密文被篡改或 DEK 不匹配）——按原串放行，交调用方宽容纪律跳行"
                    .to_string(),
            );
            Cow::Borrowed(line)
        }
    }
}

/// 整段内容按行解密（无信封行 = 零拷贝原样返回）。read_to_string 形态
/// 读取方的单行接入点。
pub fn decrypt_content(content: &str) -> Cow<'_, str> {
    if !content.lines().any(looks_envelope) {
        return Cow::Borrowed(content);
    }
    let mut out = String::with_capacity(content.len());
    for (i, line) in content.lines().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&decrypt_line(line));
    }
    Cow::Owned(out)
}

/// 加密一行（组件在生效态且 DEK 可用 → 信封；否则明文原样返回）。
pub fn encrypt_line(component: &str, plain: &str) -> String {
    let (provider, active) = {
        let st = STATE.read();
        (
            st.dek_provider.clone(),
            st.components
                .as_ref()
                .is_some_and(|set| set.contains(component)),
        )
    };
    if !active {
        return plain.to_string();
    }
    let Some(provider) = provider else {
        warn_throttled(format!(
            "storage_enc: 组件 {component} 在加密清单但 DEK provider 未装配——明文降级写入"
        ));
        return plain.to_string();
    };
    let key_bytes = provider(component);
    let Some(key_bytes) = key_bytes.filter(|k| k.len() == 32) else {
        warn_throttled(format!(
            "storage_enc: 组件 {component} DEK 不可用（vault 未初始化/锁定/条目缺失）——明文降级写入"
        ));
        return plain.to_string();
    };
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key_bytes));
    // nonce：uuid v4 前 12 字节（CSPRNG，96 位随机；避免为 12 字节引 rand）。
    let uuid_bytes = *uuid::Uuid::new_v4().as_bytes();
    let nonce = Nonce::from_slice(&uuid_bytes[..12]);
    let ct = cipher.encrypt(
        nonce,
        Payload {
            msg: plain.as_bytes(),
            aad: &[],
        },
    );
    let Ok(ct) = ct else {
        warn_throttled(format!(
            "storage_enc: 组件 {component} 加密失败——明文降级写入"
        ));
        return plain.to_string();
    };
    format!(
        "{{\"enc\":\"{ENC_TAG}\",\"kid\":\"{component}\",\"nonce\":\"{}\",\"ct\":\"{}\"}}",
        B64.encode(nonce),
        B64.encode(ct)
    )
}

/// 测试重置（进程级静态，测试间互染）。
pub fn reset_for_tests() {
    let mut st = STATE.write();
    st.components = None;
    st.dek_provider = None;
    *LAST_WARN.write() = None;
}

/// 跨 crate 测试守护：构造时重置进程级状态（组件闸 + provider 槽 +
/// 限频），drop 时再重置—— nemesisbot 装配侧测试用，防静态槽互染
/// （同 crate 测试走 TEST_LOCK + 手动 reset 既有纪律）。
pub struct TestStateGuard;

impl TestStateGuard {
    pub fn install_for_tests() -> Self {
        reset_for_tests();
        TestStateGuard
    }
}

impl Drop for TestStateGuard {
    fn drop(&mut self) {
        reset_for_tests();
    }
}

/// 测试直读：当前注册 provider 对组件的 DEK 解析结果（不落加密路径）。
pub fn dek_for_tests(component: &str) -> Option<Vec<u8>> {
    let p = STATE.read().dek_provider.clone()?;
    p(component)
}

#[cfg(test)]
mod tests;

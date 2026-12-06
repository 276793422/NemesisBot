//! storage_enc 裁剪态 no-op shim（批 0 编译裁剪，2026-12-06）。
//!
//! `compliance` feature 关闭时以 `#[path]` 顶替真实现同名模块。行为 =
//! 「总闸关」形态**逐字节一致**（真实现 `configure(false, ..)` 后的运行态）：
//! - [`encrypt_line`] 恒明文原样（写入照常继续，零差异）；
//! - [`decrypt_line`]/[`decrypt_content`] 恒透传（新写入全为明文行，读侧
//!   零差异）；
//! - [`is_active`] 恒 false、[`dek_unavailable`] 恒 true（诊断面诚实投影：
//!   合规增强包未编译，DEK 体系不存在——对增强版存量信封行「不可读」是
//!   真实语义，不是「链断」）。
//!
//! 类型面（[`ENVELOPE_PREFIX`] / [`DekProvider`]）完整保留——消费方 API
//! 引用零漂移，装配点在宿主侧按 cfg 跳过注入（见 nemesisbot
//! storage_enc_setup 的 cfg 织入）。
//!
//! 纪律：shim 不得引入任何新行为（不 warn、不 report degraded——裁剪态
//! 用户显式关闭了合规增强包，运行期噪音反而误导）。

use std::borrow::Cow;
use std::sync::Arc;

/// envelope 版本标记（格式契约常量；与真实现逐字节一致）。
pub const ENVELOPE_PREFIX: &str = "{\"enc\":\"a256gcm\"";

/// DEK 获取闭包类型（面保留；裁剪态无人注册、无人调用）。
pub type DekProvider = Arc<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>;

/// 装配点配置（no-op：裁剪态无加密体系可配置）。
pub fn configure(_enabled: bool, _components: Vec<String>) {}

/// 注册 DEK 获取闭包（no-op）。
pub fn set_dek_provider(_provider: Option<DekProvider>) {}

/// 组件当前是否在加密生效态：恒 false（总闸关语义）。
pub fn is_active(_component: &str) -> bool {
    false
}

/// 该组件的信封行当前是否不可读：恒 true（合规包未编译 = DEK 体系
/// 不存在；对增强版存量信封行诚实投影「不可读」）。
pub fn dek_unavailable(_component: &str) -> bool {
    true
}

/// 解密信封行：恒零拷贝透传（裁剪态不产生信封行；增强版存量信封行按
/// 原串放行 = 真实现「解密失败放行」同形态，调用方宽容纪律接管）。
pub fn decrypt_line<'a>(line: &'a str) -> Cow<'a, str> {
    Cow::Borrowed(line)
}

/// 整段内容按行解密：恒零拷贝原样返回。
pub fn decrypt_content(content: &str) -> Cow<'_, str> {
    Cow::Borrowed(content)
}

/// 加密一行：恒明文原样（写入零差异，与真实现「总闸关」逐字节一致）。
pub fn encrypt_line(_component: &str, plain: &str) -> String {
    plain.to_string()
}

/// 测试重置（no-op：无进程级状态）。
pub fn reset_for_tests() {}

/// 跨 crate 测试守护（no-op 版：面保留，drop 无副作用）。
pub struct TestStateGuard;

impl TestStateGuard {
    pub fn install_for_tests() -> Self {
        TestStateGuard
    }
}

impl Drop for TestStateGuard {
    fn drop(&mut self) {}
}

/// 测试直读（no-op：无 provider 可解析，恒 None）。
pub fn dek_for_tests(_component: &str) -> Option<Vec<u8>> {
    None
}

/// 裁剪态行为契约测试（本模块只在 compliance-off 编译——测试自动跟随
/// 正确状态，定向跑 `cargo test -p nemesis-utils storage_enc_stub`）。
/// 显式 `#[path]` 钉死子模块位置：本文件经 lib.rs 的
/// `#[path = "storage_enc_stub.rs"]` 装载，rustfmt 对 path 装载模块的
/// 子目录推导与 rustc 不一致（曾把 `mod tests` 解析到 src/tests.rs 报
/// 「does not exist」卡死 cargo fmt）——显式路径两侧一致。
#[cfg(test)]
#[path = "storage_enc_stub/tests.rs"]
mod tests;

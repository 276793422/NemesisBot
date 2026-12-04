//! 宿主壳 DLL 缺席降级：`PluginManager::new` = `NotAvailable`（诚实关闭
//! 子系统，gateway 侧 `build_plugin_stack` 据此整体置 None——不崩、不静默
//! 假装可用）。
//!
//! 独立 `[[test]]` 目标 = 独立进程：不受其他测试二进制的
//! `NEMESIS_WASM_HOST_DLL` 注入与 loader OnceLock 装载缓存串扰。

use std::sync::Arc;

use nemesis_plugins_wasm::PluginError;
use nemesis_plugins_wasm::host_impl::SecretResolver;
use nemesis_plugins_wasm::limits::PluginLimits;
use nemesis_plugins_wasm::registry::PluginManager;

// 临时目录锚到 target/tmp（BUG-20261201-167 同族：不走会被宿主 VM 清扫的
// `%TEMP%`，机理见 common/tempdir.rs）。只挂这一个件、不挂整个 common——
// 本二进制按设计只含这一个用例（独立进程隔离），不引入 common 的回归锁
// 用例，也不调 `ensure_host_dll`（被测前提就是壳缺席）。
#[path = "common/tempdir.rs"]
mod tempdir;

struct NoSecrets;

impl SecretResolver for NoSecrets {
    fn resolve(&self, _alias: &str) -> Option<String> {
        None
    }
}

#[test]
fn host_dll_missing_degrades_to_not_available() {
    // env 权威覆盖语义：显式指定 = 只试该路径、不回落探测——无论开发机
    // 上壳产物是否在位（deps 候选/仓库开发路径），缺席都确定性成立。
    // SAFETY: 单线程测试进程早期，无并发读者。
    unsafe {
        std::env::set_var(
            "NEMESIS_WASM_HOST_DLL",
            "Z:/definitely/not/here/plugin_wasm.dll",
        );
    }
    let ws = tempdir::test_tempdir();
    let err = PluginManager::new(ws.path(), PluginLimits::default(), Arc::new(NoSecrets))
        .err()
        .expect("DLL 缺席必须失败");
    assert!(
        matches!(err, PluginError::NotAvailable(ref msg) if msg.contains("not found")),
        "期望 NotAvailable + 候选路径清单，实得：{err}"
    );
}

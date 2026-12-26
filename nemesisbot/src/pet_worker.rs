//! pet 运行形态入口（NEMESISBOT_ROLE=desktoppet，2026-12-21 桌宠进程形态重构；
//! 同日拍板修正：pet 进程 = **纯桌宠宿主**）。
//!
//! pet 进程只承载桌宠本身：UI（plugin_desktoppet.dll，LoadLibrary 直载，
//! 单 dll 融合 2026-12-25——gateway 装载与 pet 宿主消费同一文件，pet_*
//! 导出静态并入插件 cdylib）。对话框是 dll 内桌宠事件循环上
//! 的第二个窗口（同进程，不再 spawn 对话框子进程）。**不装配**
//! dashboard/web/agent/通道——pet 进程与 gateway 进程是两个独立进程，聊天
//! 链路 = 桌宠对话框 → pet 侧 ws_link WS 反连 gateway 统一基础通道
//! （B2 桥接形态；本机 TCP 行协议端口已随 B3 退役）→ gateway 的
//! desktoppet 通道 → AgentLoop → 回复经通道回桌宠显示。
//! 模型/会话/安全审计全部在 gateway 进程侧，pet 进程零 LLM 面。
//!
//! 装配链（任一步失败 = 诚实报错退出——无 UI 的 pet 进程没意义，fail-fast
//! 不静默）：
//! 1. UI dll 定位（候选序：`NEMESIS_DESKTOPPET_UI_DLL` env 覆盖 → exe 旁
//!    `plugins/plugin_desktoppet.dll` → 开发路径——wasm 壳 loader 候选序
//!    纪律同款）；
//! 2. dlopen + `pet_abi_version` 握手（错版诚实拒绝——plugin_desktoppet.dll
//!    与 nemesisbot 版本漂移防线；resources/roaming 装载器家族同款纪律）；
//! 3. `pet_start`（内部线程起 winit/wgpu 宿主循环；MCP 面按 B3 拍板保留——
//!    0.0.0.0:8808 起 23 工具外部直驱通道 + desktop-pet.mcp.port 端口发现
//!    面；gateway 侧驱动走 desktoppet 工具（统一通道反连），两通道并行）；
//! 4. 轻量待机循环（[`run`]）——轮询 `pet_is_running` 保活进程，零 gateway
//!    装配。
//!
//! 生命周期：托管形态租约断开 → dll 读线程 `process::exit(0)` 直接带走
//! 进程；UI 线程以其他方式停转 → 待机循环检出 → 进程诚实退出（不挂无
//! 桌宠的空壳）；ctrl_c/CTRL_CLOSE 等停机信号 → 优雅退出。桌宠生命周期
//! = 进程生命周期（租约语义不变）。
//!
//! Windows-only：plugin-desktoppet 是 Windows-only 插件（winit/wgpu 桌面
//! 形态），非 Windows 构建无本模块——`NEMESISBOT_ROLE=desktoppet` env 在
//! 非 Windows 构建无短路点，按普通 CLI 处理（该平台无桌宠形态，诚实）。

use anyhow::{Context, Result};
use libloading::Library;

/// UI dll 路径覆盖（测试/部署注入；空白 = 没设，走候选序）。
const UI_DLL_ENV: &str = "NEMESIS_DESKTOPPET_UI_DLL";

/// 宿主侧期望的 C ABI 版本（真相源：`plugins/plugin-desktoppet/pet/src/
/// ffi.rs` 的 `PET_ABI_VERSION`；两侧 ABI 面变更时同步 bump——v2：对话框
/// 收编桌宠进程内，`pet_chat_start` 导出退役）。
const HOST_PET_ABI_VERSION: u32 = 2;

/// 托管标记 env 名（跨进程 wire 契约：壳侧真相源 = shell/src/executor.rs
/// 的 `PET_MANAGED_ENV`，两侧同名同值——nemesisbot 零依赖壳 crate，契约
/// 靠此注释锚点对齐，改动必须双侧同步）。
pub(crate) const PET_MANAGED_ENV: &str = "NEMESISBOT_PET_MANAGED";

/// 托管标记（壳 spawn 注入 `NEMESISBOT_PET_MANAGED=1`）：pet 侧
/// `mark_managed` 语义 = 监督者租约（末监督者断开自退）+ 互斥不强杀
/// （`takeover_previous` 分流），语义同 exe 时代的 `--managed`。用户直启
/// 无此 env = 非托管（无租约；独立启动的桌宠不因外部断连自退）。
pub(crate) fn is_pet_managed() -> bool {
    std::env::var(PET_MANAGED_ENV).as_deref() == Ok("1")
}

/// UI dll 文件名（单 dll 融合 2026-12-25：桌宠宿主消费与 gateway 装载是
/// 同一个 plugin_desktoppet.dll——pet_* 导出静态并入插件 cdylib，
/// desktop_pet.dll 退役）。
const UI_DLL_NAME: &str = "plugin_desktoppet.dll";

/// UI dll 定位（候选序；纯函数形态便于测试注入）。
/// `exe_dir` = 当前进程 exe 所在目录（None = 取不到——诚实 Missing）。
fn resolve_ui_dll(
    env_override: Option<String>,
    exe_dir: Option<&std::path::Path>,
) -> Result<std::path::PathBuf> {
    // ① env 覆盖（测试/部署注入；空白 = 没设）
    if let Some(p) = env_override
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        let path = std::path::PathBuf::from(p);
        if path.is_file() {
            return Ok(path);
        }
        anyhow::bail!("{UI_DLL_ENV} 指定的桌宠 UI dll 不存在：{}", path.display());
    }
    // ② exe 旁 plugins/（部署形态：plugin_desktoppet.dll 单 dll 落 exe 旁
    //    plugins/——gateway 装载与 pet 宿主消费同一文件）
    if let Some(dir) = exe_dir {
        let path = dir.join("plugins").join(UI_DLL_NAME);
        if path.is_file() {
            return Ok(path);
        }
    }
    // ③ 开发路径（仓内嵌套 workspace 产物；debug 优先 release 兜底——
    //    与 desktop-pet.exe 时代的开发定位序一致）
    let manifest = env!("CARGO_MANIFEST_DIR");
    for profile in ["debug", "release"] {
        let path = std::path::Path::new(manifest)
            .join("..")
            .join("plugins")
            .join("plugin-desktoppet")
            .join("target")
            .join(profile)
            .join(UI_DLL_NAME);
        if path.is_file() {
            return Ok(path);
        }
    }
    anyhow::bail!(
        "桌宠 UI dll 未找到（候选序：{UI_DLL_ENV} → <exe>\\plugins\\plugin_desktoppet.dll → \
         开发路径 plugins/plugin-desktoppet/target/{{debug,release}}）——\
         pet 形态无 UI 无意义，拒绝启动。请先构建 plugin_desktoppet.dll（单 dll 融合形态）\
         或部署到 plugins/ 目录。"
    )
}

/// dlopen + ABI 握手（成功返回泄漏句柄——进程生命周期，与 resources/roaming
/// 装载器同款 `Box::leak` 纪律——句柄 fn 指针恒有效）。
fn load_ui_dll(path: &std::path::Path) -> Result<&'static Library> {
    // plugin-ui.dll 同级纪律：自产 UI 组件 dlopen 直载，不挂 v4 签名闸
    // （plugin_desktoppet.dll 是自产单 dll 插件，不进名册）。
    let lib = unsafe { Library::new(path) }
        .with_context(|| format!("桌宠 UI dll 加载失败：{}", path.display()))?;
    let lib: &'static Library = Box::leak(Box::new(lib));

    // ABI 握手（错版诚实拒绝——版本漂移防线）
    let abi_fn: libloading::Symbol<unsafe extern "C" fn() -> u32> =
        unsafe { lib.get(b"pet_abi_version\0") }
            .context("桌宠 UI dll 缺 pet_abi_version 导出（ABI 冻结面不完整——dll 版本过旧）")?;
    let plugin_abi = unsafe { abi_fn() };
    if plugin_abi != HOST_PET_ABI_VERSION {
        anyhow::bail!(
            "桌宠 UI dll ABI 版本不匹配：dll v{plugin_abi}，宿主 v{HOST_PET_ABI_VERSION}\
             （plugin_desktoppet.dll 与 nemesisbot 版本错配——升级到匹配版本）"
        );
    }
    Ok(lib)
}

/// dlopen + ABI 握手 + `pet_start`（桌宠 UI 宿主循环入口）。
fn load_and_start_ui(path: &std::path::Path, managed: bool) -> Result<&'static Library> {
    let lib = load_ui_dll(path)?;

    // pet_start：内部线程起宿主循环。MCP 面（0.0.0.0:8808，23 工具）按 B3
    // 拍板保留为外部直驱通道（desktop-pet.mcp.port 端口发现面）——不传 mcp
    // 键 = 默认监听起服务；桌宠的 gateway 侧驱动走 desktoppet 工具（统一
    // 通道反连），MCP 是并行存在的第三方直驱入口，互不替代。`"managed":true`
    // = 壳拉起形态：pet 侧 mark_managed（监督者租约 + 互斥不强杀）。
    // 幂等 + 内部 catch_unwind（ffi.rs 现成）。
    let start_fn: libloading::Symbol<unsafe extern "C" fn(*const std::ffi::c_char) -> bool> =
        unsafe { lib.get(b"pet_start\0") }
            .context("桌宠 UI dll 缺 pet_start 导出（ABI 冻结面不完整）")?;
    let cfg = std::ffi::CString::new(if managed {
        r#"{"managed":true}"#
    } else {
        r#"{}"#
    })
    .expect("合法 JSON 字面量");
    let started = unsafe { start_fn(cfg.as_ptr()) };
    if !started {
        anyhow::bail!("pet_start 返回 false（桌宠 UI 线程启动失败，详见 dll 侧日志）");
    }
    Ok(lib)
}

/// pet 形态入口（main.rs 短路点调用）。UI 先起（fail-fast 于任何装配之前），
/// 随后轻量待机循环常驻——**零 gateway 装配**（拍板修正：桌宠进程只暴露
/// 桌宠，聊天经 ws_link 反连 gateway desktoppet 通道——统一通道桥接形态）。
pub(crate) async fn run() -> Result<()> {
    // 轻量形态不读 config/不建 workspace：壳 spawn 场景注入的 NEMESISBOT_HOME
    // 仅是进程环境一致性（executor.rs 注入保留，本进程无人消费）；用户直启
    // 场景同样无文件面。
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));
    let env_override = std::env::var(UI_DLL_ENV).ok();
    let dll_path = resolve_ui_dll(env_override, exe_dir.as_deref())?;
    println!("[pet] UI dll: {}", dll_path.display());
    let lib = load_and_start_ui(&dll_path, is_pet_managed())?;
    println!(
        "[pet] 桌宠已启动（进程内 dll 线程）——纯桌宠宿主待机（聊天经 gateway desktoppet 通道）"
    );

    // `pet_is_running` = STARTED && 引擎请求通道在场（ffi.rs 导出）。UI
    // 线程停转 → 待机循环检出 → 诚实退出（不挂无桌宠的空壳）；托管形态
    // 租约断开走 dll 读线程 process::exit(0)（进程直接消失，本循环到不了
    // 检出点）；停机信号（ctrl_c/CTRL_CLOSE/...）→ 优雅退出——gateway
    // ShutdownSignalSet 同源（同一套统一停机信号面）。
    let running_fn: libloading::Symbol<unsafe extern "C" fn() -> bool> =
        unsafe { lib.get(b"pet_is_running\0") }
            .context("桌宠 UI dll 缺 pet_is_running 导出（ABI 冻结面不完整——dll 版本过旧）")?;
    let signals = crate::commands::gateway::shutdown::ShutdownSignalSet::register();
    tokio::select! {
        _ = signals.wait() => {
            println!("[pet] 收到停机信号，退出");
        }
        _ = async {
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                if !unsafe { running_fn() } {
                    println!("[pet] 桌宠 UI 已停转，进程退出");
                    return;
                }
            }
        } => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests;

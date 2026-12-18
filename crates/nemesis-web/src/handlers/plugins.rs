//! 插件状态总览（`plugins.list`）+ 开关（`plugins.native_set_enabled`）+
//! WASM 插件开发包下载（`wasm.devkit_download`）。
//!
//! Dashboard「插件」页（PluginsView）的数据源：`plugins.list` 枚举原生插件
//! 全目录（nemesis-config `plugins_native::NativePluginId::ALL` 全成员——目录
//! 真相源，清单逐成员补登记；夹具 plugin_fixture 刻意不在册）+ 管线插件；每个原生条目带文件探测 / 用户开关（`<workspace>/
//! config/config.plugin.native.json`，缺省启用）/ 签名状态（gateway 装配期经
//! [`set_native_status_probe`] 注入——验签执行体在 nemesisbot 侧，本 crate
//! 不依赖 nemesis-verify；槽空 = dormant 诚实降级）/ 未知库清单（只列出，
//! 不装载）。P0.7 起响应追加 `pure_plugins`（纯轨面：已装载条目 = probe
//! 缓存信息 + 运行期信任位 join；未装载纯文件 = 文件名条目 + 开关三态；
//! probe 缺席 = 空表降级；`native_set_enabled` 同时受理纯轨键——
//! `plugin_<bare>` 形态过裸名词表直写字符串键）。`wasm.*` 系列代理到 handlers/plugins_wasm.rs（宿主运行时管理
//! 面），其中 `wasm.devkit_download` 自处理。编译期子系统 feature 状态不在
//! 此处（system.features）。开关写有副作用（长期记忆文件），其余只读。

use crate::ws_router::{ModuleHandler, RequestContext};
use nemesis_agent::hooks::ToolHook;
use std::path::Path;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

/// 原生插件签名/未知库状态 probe（gateway 装配期注入；闭包 =
/// nemesisbot `native_plugins::native_payload_json` 捕获 config_dir/exe_dir）。
/// 本 crate 无 nemesis-verify 依赖——验签面只存在于注入后。
static NATIVE_STATUS_PROBE: OnceLock<Arc<dyn Fn() -> serde_json::Value + Send + Sync>> =
    OnceLock::new();

/// gateway 装配期注入（agent_build，与 plugins_wasm::set_installer 同批）。
pub fn set_native_status_probe(probe: Arc<dyn Fn() -> serde_json::Value + Send + Sync>) {
    let _ = NATIVE_STATUS_PROBE.set(probe);
}

fn signature_dormant_fallback() -> serde_json::Value {
    serde_json::json!({
        "mode": "dormant",
        "state": null,
        "detail": "签名状态探测未接入（gateway 未注入 probe）",
    })
}

/// probe 载荷 → 纯轨面两清单（`(loaded, unloaded)`；probe 缺席 / 缺 `pure`
/// 键 = 空表诚实降级——与签名 dormant 同语义）。loaded 条目 join 运行期
/// 信任位，谓词经参数注入（BUG-20261218-019：测试直测本形态可注入独立
/// 谓词，不碰进程全局信任位）。生产入口 [`pure_faces_from_probe`] 绑定
/// [`crate::handlers::plugins_native::ui_trusted`]（per-boot 内存态，
/// 信任阶梯 Dashboard 按钮消费）。
fn pure_faces_with(
    probe: &Option<serde_json::Value>,
    trusted: impl Fn(&str) -> bool,
) -> (Vec<serde_json::Value>, Vec<serde_json::Value>) {
    let Some(pure) = probe.as_ref().and_then(|p| p.get("pure")) else {
        return (Vec::new(), Vec::new());
    };
    let loaded = pure
        .get("loaded")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .map(|e| {
                    let mut obj = e.clone();
                    obj["trusted"] = serde_json::json!(trusted(
                        obj.get("id").and_then(|i| i.as_str()).unwrap_or_default(),
                    ));
                    obj
                })
                .collect()
        })
        .unwrap_or_default();
    let unloaded = pure
        .get("unloaded")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    (loaded, unloaded)
}

/// 生产入口：join 进程全局信任位（[`crate::handlers::plugins_native::
/// ui_trusted`]）。测试直测 [`pure_faces_with`] 注入独立谓词（probe 是
/// OnceLock 进程单例，注入后不可复位；全局信任位 set→assert→reset 的
/// 窗口撞并行测试读同一键 = 偶发红）。
fn pure_faces_from_probe(
    probe: &Option<serde_json::Value>,
) -> (Vec<serde_json::Value>, Vec<serde_json::Value>) {
    pure_faces_with(probe, crate::handlers::plugins_native::ui_trusted)
}

/// WASM 插件开发包（devkit）的 Release 附件名与落位子目录——CI
///（daily-release，仅 linux，平台无关源码包）打包链的固定产物。下载管线
/// 与 skins 同源（[`crate::handlers::release_fetch`]，SSRF 逐跳闸 + 上限）。
#[cfg(feature = "plugins-wasm")]
const DEVKIT_ZIP_NAME: &str = "nightly-wasm-devkit.zip";

pub struct PluginsHandler;

impl PluginsHandler {
    pub fn new() -> Self {
        Self
    }

    fn workspace(&self, ctx: &RequestContext) -> Result<String, String> {
        crate::handlers::require_workspace(ctx).map(|s| s.to_string())
    }

    /// `wasm.devkit_download`：官方 Release 拉 WASM 插件开发包（源码 zip，
    /// 最小可编译集合）落 `<workspace>/wasm-plugin-devkit/` 并解包到
    /// `devkit/`。`{overwrite}`（默认 false：zip 或 devkit/ 任一已存在即
    /// 拒绝）。返回 `{path, dir, size}`——前端指引用户在 devkit/ 内
    /// `cargo run -p pack`。下载管线与 skins 同源（SSRF 逐跳闸 + 上限）。
    #[cfg(feature = "plugins-wasm")]
    async fn devkit_download(
        &self,
        workspace: &str,
        data: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, String> {
        use crate::handlers::release_fetch;
        let overwrite = data
            .as_ref()
            .and_then(|d| d.get("overwrite"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let base = std::path::Path::new(workspace).join("wasm-plugin-devkit");
        let zip_path = base.join(DEVKIT_ZIP_NAME);
        let devkit_dir = base.join("devkit");
        if !overwrite && (zip_path.exists() || devkit_dir.exists()) {
            return Err(format!(
                "开发包已存在：{}（传 overwrite=true 覆盖重下）",
                zip_path.display()
            ));
        }
        let bytes = release_fetch::fetch_release_asset(
            DEVKIT_ZIP_NAME,
            release_fetch::RELEASE_ASSET_MAX_BYTES,
            None,
        )
        .await?;
        std::fs::create_dir_all(&base).map_err(|e| format!("创建目录失败：{e}"))?;
        // BUG-20261125-063：zip 落盘（最大 RELEASE_ASSET_MAX_BYTES）+ 旧目录
        // 清除（退避最坏 ~4.4s）+ 解压是纯阻塞 IO，async 上下文直调卡死
        // tokio worker（BUG-20261118-172 同族纪律），整段移 spawn_blocking。
        let byte_len = bytes.len();
        let zip_path_sb = zip_path.clone();
        let devkit_dir_sb = devkit_dir.clone();
        let files = tokio::task::spawn_blocking(move || -> Result<usize, String> {
            std::fs::write(&zip_path_sb, &bytes).map_err(|e| format!("写入失败：{e}"))?;
            // 覆盖重下 = 先清旧解包目录（Windows AV/索引器瞬时句柄 → 韧性重试）。
            if devkit_dir_sb.exists()
                && !nemesis_utils::fsutil::remove_dir_all_resilient(&devkit_dir_sb)
            {
                return Err(format!(
                    "旧开发包目录清除失败（被占用？）：{}",
                    devkit_dir_sb.display()
                ));
            }
            extract_zip_root_stripped(&bytes, &devkit_dir_sb)
        })
        .await
        .map_err(|e| format!("devkit 落盘/解压任务失败: {e}"))??;
        Ok(serde_json::json!({
            "path": zip_path.display().to_string(),
            "dir": devkit_dir.display().to_string(),
            "size": byte_len,
            "files": files,
        }))
    }

    /// 单个插件库的探测条目。
    fn detect_plugin(&self, id: &str, label: &str, used_by: &str) -> serde_json::Value {
        let path: Option<PathBuf> = nemesis_utils::find_plugin_library(id);
        let mut obj = serde_json::json!({
            "id": id,
            "label": label,
            "used_by": used_by,
            "found": path.is_some(),
            "filename": nemesis_utils::plugin_library_filename(id),
        });
        if let Some(p) = path {
            obj["path"] = serde_json::json!(p.display().to_string());
        }
        obj
    }

    /// 原生插件目录条目：文件探测 + 用户开关 + 签名状态（probe 合并）+ 生效语义。
    fn native_entry(
        &self,
        id: &str,
        label: &str,
        used_by: &str,
        config_dir: &Path,
        signature: serde_json::Value,
    ) -> serde_json::Value {
        let mut obj = self.detect_plugin(id, label, used_by);
        let enabled = match nemesis_config::plugins_native::NativePluginId::from_id(id) {
            Some(pid) => nemesis_config::plugins_native::load_enabled(config_dir, pid),
            None => true,
        };
        obj["enabled"] = serde_json::json!(enabled);
        obj["immediate_effect"] = serde_json::json!(
            nemesis_config::plugins_native::NativePluginId::from_id(id)
                .map(|p| p.immediate_effect())
                .unwrap_or(false)
        );
        obj["signature"] = signature;
        obj
    }

    fn plugins_list(&self, workspace: &str) -> Result<serde_json::Value, String> {
        let workspace_path = Path::new(workspace);
        let config_dir = nemesis_path::workspace_config_dir(workspace_path);

        // 签名/未知库状态：probe 注入（gateway 装配期）优先；槽空 = dormant
        // 降级 + 空未知库（开关/探测不受影响——它们走 nemesis-config 直读）。
        let probe = NATIVE_STATUS_PROBE.get().map(|f| f());
        let sig_of = |id: &str| -> serde_json::Value {
            probe
                .as_ref()
                .and_then(|p| p.get("status"))
                .and_then(|s| s.as_array())
                .and_then(|arr| {
                    arr.iter()
                        .find(|e| e.get("id").and_then(|i| i.as_str()) == Some(id))
                })
                .and_then(|e| e.get("signature"))
                .cloned()
                .unwrap_or_else(signature_dormant_fallback)
        };
        let unrecognized = probe
            .as_ref()
            .and_then(|p| p.get("unrecognized"))
            .cloned()
            .unwrap_or_else(|| serde_json::json!([]));
        // 纯轨面（P0.7）：已装载条目（缓存信息 + 信任位 join）+ 未装载
        // 文件名条目。probe 缺席 = 空表降级。
        let (pure_loaded, pure_unloaded) = pure_faces_from_probe(&probe);

        // plugin_onnx：能力状态取自 embedding 配置（active tier 模型就绪与否）。
        // nemesis-memory 是可选依赖：feature off 时仅报告文件探测结果。
        let mut onnx = self.native_entry(
            "plugin_onnx",
            "ONNX 嵌入推理",
            "强化记忆 / 自动记忆注入",
            &config_dir,
            sig_of("plugin_onnx"),
        );
        onnx["capabilities"] = serde_json::json!(["embedding 推理（tokenizer + model.onnx）"]);
        #[cfg(feature = "memory")]
        {
            let emb = nemesis_memory::vector::embedding_config::load_embedding_config(&config_dir);
            let emb_data_dir =
                nemesis_memory::vector::embedding_config::embedding_data_dir(&config_dir);
            let active = &emb.active;
            let model_ready = emb.models.get(active).map(|mc| {
                (!mc.local_model_path.is_empty() && Path::new(&mc.local_model_path).exists())
                    || emb_data_dir.join(&mc.name).join("model.onnx").exists()
            });
            onnx["detail"] = serde_json::json!({
                "enhanced_memory_enabled": emb.enabled,
                "active_tier": active,
                "active_model": emb.models.get(active).map(|m| m.name.clone()),
                "model_ready": model_ready,
            });
        }
        #[cfg(not(feature = "memory"))]
        {
            onnx["detail"] = serde_json::json!({ "note": "memory feature 未编译" });
        }

        // plugin_ui：desktop 子系统消费（WebView UI + Linux 系统托盘）。
        let mut ui = self.native_entry(
            "plugin_ui",
            "WebView UI / 系统托盘",
            "desktop 集成（Linux 托盘经 plugin-ui.so 运行时加载）",
            &config_dir,
            sig_of("plugin_ui"),
        );
        ui["capabilities"] = serde_json::json!(["webview 宿主", "系统托盘（Linux）"]);

        // eval 监控 DLL：eval 沙盒事件采集（唯一事件驱动装载点 = 开关即时生效）。
        let mut eval_monitor = self.native_entry(
            "eval_monitor_dll",
            "eval 沙盒监控",
            "eval 行为评估（监控事件采集；开关即时生效）",
            &config_dir,
            sig_of("eval_monitor_dll"),
        );
        eval_monitor["capabilities"] =
            serde_json::json!(["沙盒驱动事件采集（注入宿主 + SbieAPI）"]);

        // WASM 宿主壳：wasmtime 运行时所在（宿主剥离）。
        let mut wasm_shell = self.native_entry(
            "plugin_wasm",
            "WASM 插件宿主壳",
            "WASM 组件插件子系统（plugin.<slug> 工具/观察者）",
            &config_dir,
            sig_of("plugin_wasm"),
        );
        wasm_shell["capabilities"] = serde_json::json!(["wasmtime 组件运行时（独立壳 DLL）"]);

        // VM 显示通道：sandbox VM 画面中继（gateway 装配期 v4 签名闸装载）。
        let mut vm_display = self.native_entry(
            "plugin_vm",
            "VM 显示通道",
            "sandbox VM 画面中继到 Dashboard（v4 签名闸装载；重启后生效）",
            &config_dir,
            sig_of("plugin_vm"),
        );
        vm_display["capabilities"] = serde_json::json!([
            "VM 显示端口中继（VNC 反向换算）",
            "guest 工具链内嵌释放（build-vm-image）"
        ]);

        // QUIC 中继/名册传输面（iroh 组网；gateway 装配期装载，v4 签名闸
        // + 名册开关闸双闸，重启后生效）。
        let mut roaming = self.native_entry(
            "plugin_roaming",
            "QUIC 中继/名册",
            "iroh 组网传输面（中继/成员注册表/身份派生；重启后生效）",
            &config_dir,
            sig_of("plugin_roaming"),
        );
        roaming["capabilities"] = serde_json::json!([
            "QUIC 中继服务器",
            "成员注册表（rendezvous）",
            "iroh 身份派生"
        ]);

        // 附加资源载体（人格超市上游快照编译期内嵌；gateway 装配期装载，
        // v4 签名闸 + 名册开关闸双闸，重启后生效——花名册第三例补登记，
        // 缺登记会被 scan_unrecognized 误列「未识别的库」）。
        let mut resources = self.native_entry(
            "plugin_resources",
            "附加资源载体",
            "人格超市上游快照（plugin-resources；重启后生效）",
            &config_dir,
            sig_of("plugin_resources"),
        );
        resources["capabilities"] =
            serde_json::json!(["persona-catalog 快照（prs_manifest/prs_get 纯数据查询面）"]);

        // 邮件基础设施（SMTP 直投收信 + relay 发信；maildir 按地址分库；
        // C-ABI 解冻第四例。gateway/CLI 装配期装载，v4 签名闸 + config.mail.json
        // enabled 双闸——缺登记会被 scan_unrecognized 误列「未识别的库」）。
        let mut mail = self.native_entry(
            "plugin_mail",
            "邮件基础设施",
            "agent 原生邮件收发（mail.* WSAPI / CLI mail / MailboxView）",
            &config_dir,
            sig_of("plugin_mail"),
        );
        mail["capabilities"] = serde_json::json!([
            "SMTP 服务端直投收信（RCPT 两级判定 + 按地址分库）",
            "SMTP relay 发信（发信回执 notify）"
        ]);

        // 管线插件（三段化的进程内插件；启停经 set_metrics_enabled）。
        let metrics = nemesis_agent::hooks::metrics_plugin_slot();
        let pipeline_plugins = serde_json::json!([{
            "name": metrics.name(),
            "scope": serde_json::Value::Null,
            "enabled": metrics.is_enabled(),
            "description": "每工具调用计时（around 段参考实现）",
        }]);

        Ok(serde_json::json!({
            "plugins": [onnx, ui, eval_monitor, wasm_shell, vm_display, roaming, resources, mail],
            "pipeline_plugins": pipeline_plugins,
            "unrecognized_libraries": unrecognized,
            "pure_plugins": {
                "loaded": pure_loaded,
                "unloaded": pure_unloaded,
            },
        }))
    }

    /// `plugins.native_set_enabled {id, enabled}`：写开关文件（长期记忆，
    /// 读-改-写保留他条目；写锁与 config 家族同源）。返回生效语义提示。
    ///
    /// 双轨键：名册 id（`NativePluginId::from_id` 命中）走枚举写；否则按
    /// 纯轨键处理——`plugin_<bare>` 形态且 bare 过裸名词表（单一真相源
    /// `nemesis_plugin::validate_bare_name`）→ 字符串键写（P0.7）。其余
    /// 形态 loud 拒绝（任意键不落盘）。纯轨开关恒重启生效（无热卸载）。
    fn native_set_enabled(
        &self,
        workspace: &str,
        data: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, String> {
        let data = data.ok_or("missing data")?;
        let id = data
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or("id (string) is required")?;
        let enabled = data
            .get("enabled")
            .and_then(|v| v.as_bool())
            .ok_or("enabled (bool) is required")?;
        let config_dir = nemesis_path::workspace_config_dir(Path::new(workspace));
        let pid = nemesis_config::plugins_native::NativePluginId::from_id(id);
        if let Some(pid) = pid {
            nemesis_config::plugins_native::set_enabled(&config_dir, pid, enabled)?;
            return Ok(serde_json::json!({
                "id": pid.id(),
                "enabled": enabled,
                "immediate_effect": pid.immediate_effect(),
                "note": if pid.immediate_effect() {
                    "开关即时生效（事件驱动装载）"
                } else {
                    "重启 gateway 后生效"
                },
            }));
        }
        // 纯轨键臂：形态闸（防任意键落盘）→ 字符串键写。
        let bare = id
            .strip_prefix("plugin_")
            .ok_or_else(|| format!("未知原生插件 id：{id}"))?;
        nemesis_plugin::validate_bare_name(bare)
            .map_err(|e| format!("非法纯轨插件键：{id}（{e}）"))?;
        nemesis_config::plugins_native::set_enabled_key(&config_dir, id, enabled)?;
        Ok(serde_json::json!({
            "id": id,
            "enabled": enabled,
            "immediate_effect": false,
            "note": "重启 gateway 后生效（原生插件无热卸载）",
        }))
    }
}

impl Default for PluginsHandler {
    fn default() -> Self {
        Self::new()
    }
}

/// 解包 devkit zip 到 `dest`，剥掉zip 内根目录段（`wasm-plugin-devkit/…`
/// → `dest/…`）。zip-slip 防护：路径段含 `..`、绝对形态（`/` 开头或
/// 解包 devkit zip 到 `dest`，剥掉zip 内根目录段（`wasm-plugin-devkit/…`
/// → `dest/…`）。zip-slip 防护：条目相对名过统一词法闸
/// [`is_unsafe_rel_path`]（`..`/绝对/盘符 + ADS 冒号/保留设备名，
/// BUG-20261124-001）一律诚实拒绝。目录条目懒建——只落文件，父目录
/// 逐级 create_dir_all。返回写入的文件数。
#[cfg(feature = "plugins-wasm")]
fn extract_zip_root_stripped(bytes: &[u8], dest: &std::path::Path) -> Result<usize, String> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|e| format!("ZIP 无法解析：{e}"))?;
    std::fs::create_dir_all(dest).map_err(|e| format!("创建目录失败：{e}"))?;
    let dest_canonical = dest
        .canonicalize()
        .map_err(|e| format!("目录解析失败：{e}"))?;
    let mut written = 0usize;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("ZIP 条目 {i} 不可读：{e}"))?;
        // zip 9：条目名解码可失败——诚实报错拒绝（zip-slip 检查前不允许含糊名字）。
        let raw = entry
            .name()
            .map_err(|e| format!("ZIP 条目 {i} 名字不可解码：{e}"))?
            .to_string();
        // 剥首段根目录；无 '/' 的散条目（不存在于本包形态）按原名落。
        let rel = raw.split_once('/').map(|(_, r)| r).unwrap_or(&raw);
        if rel.is_empty() {
            continue; // 根目录条目本身
        }
        let rel_path = std::path::PathBuf::from(rel.replace('\\', "/"));
        // zip-slip：统一词法闸 [`is_unsafe_rel_path`]（绝对/盘符/非 Normal
        // 组件 + ADS 冒号语法与保留设备名——BUG-20261124-001 rustc 实证；
        // 包名是攻击者可控的，不能只信词法前缀）。
        if nemesis_utils::zip_util::is_unsafe_rel_path(rel) {
            return Err(format!("ZIP 条目路径不合法（疑似路径穿越）：{raw}"));
        }
        let out = dest_canonical.join(&rel_path);
        if entry.is_dir() {
            std::fs::create_dir_all(&out).map_err(|e| format!("创建目录失败：{e}"))?;
            continue;
        }
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败：{e}"))?;
        }
        // 有界解压（BUG 横扫角度 B）：单条目 64 MiB 上限，
        // 解压炸弹在撑爆内存前拒绝。
        const DEVKIT_ENTRY_CAP: usize = 64 * 1024 * 1024;
        let buf = nemesis_utils::zip_util::read_entry_capped(&mut entry, DEVKIT_ENTRY_CAP)
            .map_err(|e| format!("条目 {raw} 不可读：{e}"))?;
        std::fs::write(&out, &buf).map_err(|e| format!("写入 {} 失败：{e}", out.display()))?;
        written += 1;
    }
    Ok(written)
}

#[async_trait::async_trait]
impl ModuleHandler for PluginsHandler {
    fn module_name(&self) -> &str {
        "plugins"
    }

    fn commands(&self) -> &'static [&'static str] {
        &[
            "list",
            "set_metrics_enabled",
            "native_set_enabled",
            #[cfg(feature = "plugins-wasm")]
            "wasm.list",
            #[cfg(feature = "plugins-wasm")]
            "wasm.install",
            #[cfg(feature = "plugins-wasm")]
            "wasm.enable",
            #[cfg(feature = "plugins-wasm")]
            "wasm.disable",
            #[cfg(feature = "plugins-wasm")]
            "wasm.uninstall",
            #[cfg(feature = "plugins-wasm")]
            "wasm.config.get",
            #[cfg(feature = "plugins-wasm")]
            "wasm.config.set",
            #[cfg(feature = "plugins-wasm")]
            "wasm.logs",
            #[cfg(feature = "plugins-wasm")]
            "wasm.panel_llm.get",
            #[cfg(feature = "plugins-wasm")]
            "wasm.panel_llm.set",
            #[cfg(feature = "plugins-wasm")]
            "wasm.devkit_download",
            #[cfg(feature = "plugins-wasm")]
            "ui.registry",
            #[cfg(feature = "plugins-wasm")]
            "ui.invoke",
        ]
    }

    async fn handle_cmd(
        &self,
        cmd: &str,
        data: Option<serde_json::Value>,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        // `plugins.wasm.*` 命令代理到 plugins_wasm.rs（宿主运行时整槽
        // 注入；槽空/未编译均诚实报错）。devkit 下载不依赖宿主运行时槽，
        // 在代理前拦截自处理。
        if let Some(bare) = cmd.strip_prefix("wasm.") {
            #[cfg(feature = "plugins-wasm")]
            {
                let workspace = crate::handlers::require_workspace(ctx)?.to_string();
                if bare == "devkit_download" {
                    return self.devkit_download(&workspace, data).await.map(Some);
                }
                return crate::handlers::plugins_wasm::handle(bare, data).await;
            }
            #[cfg(not(feature = "plugins-wasm"))]
            {
                let _ = (bare, &data);
                return Err(format!(
                    "WASM 插件子系统未编译（plugins-wasm feature 关）：plugins.{cmd}"
                ));
            }
        }
        // 面板通道（面板扩展批）：`ui.registry` 只读声明投影
        // 不冻结（Dashboard 渲染【定制】锚点无害）；`ui.invoke` 是动作面
        // estop 生效中 guest 命令转发一律拒绝（看板派发护栏同族）。
        if let Some(bare) = cmd.strip_prefix("ui.") {
            #[cfg(feature = "plugins-wasm")]
            {
                if bare == "invoke"
                    && ctx
                        .state
                        .estop
                        .as_ref()
                        .map(|e| e.is_engaged())
                        .unwrap_or(false)
                {
                    return Err("⛔ 急停（E-STOP）生效中：面板命令被拒绝（先释放急停）".to_string());
                }
                return crate::handlers::plugins_wasm::ui_handle(bare, data).await;
            }
            #[cfg(not(feature = "plugins-wasm"))]
            {
                let _ = (bare, &data);
                return Err(format!(
                    "WASM 插件子系统未编译（plugins-wasm feature 关）：plugins.{cmd}"
                ));
            }
        }
        let workspace = self.workspace(ctx)?;
        // 路由按 module_name 分发后 cmd 是裸名——不要带模块前缀
        // （commands.list 事故：臂写全名导致 100% unknown command）。
        let _ = data;
        match cmd {
            "list" => self.plugins_list(&workspace).map(Some),
            "native_set_enabled" => self.native_set_enabled(&workspace, data).map(Some),
            "set_metrics_enabled" => {
                let data = data.ok_or("missing data")?;
                let enabled = data
                    .get("enabled")
                    .and_then(|v| v.as_bool())
                    .ok_or("enabled (bool) is required")?;
                nemesis_agent::hooks::metrics_plugin_slot().set_enabled(enabled);
                Ok(Some(serde_json::json!({
                    "name": "metrics-pipeline",
                    "enabled": enabled,
                })))
            }
            _ => Err(format!("unknown command: plugins.{}", cmd)),
        }
    }
}

#[cfg(test)]
mod tests;

// AGT 覆盖率批次：Default 转发体。豁免（exe 旁 plugins/
// 探测目录劫持并行断言）见 agt_tests 头注。
#[cfg(test)]
mod agt_tests;

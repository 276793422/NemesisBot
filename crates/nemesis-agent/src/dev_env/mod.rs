//! 本机开发环境工具链运行时：
//! - [`DevEnvHandle`]：按 `config.dev_env.json` 内容键控缓存的热生效句柄（复刻 `KnowledgeHandle` 模式），
//!   Dashboard 修改或重扫写盘后下一轮 LLM 调用立即感知，无需重启 Agent。
//! - [`verify_and_repair_on_startup`]：启动按锚点存在性验证，有效项不动（零子进程、零写盘），
//!   仅对锚点失效的内置项、用户覆盖项与自定义项定向重探修正。
//! - [`full_scan_and_save`]：手动全量扫描并同步执行失效覆盖/自定义项校验（不覆写有效用户配置）。

pub mod probe;

use chrono::Utc;
use nemesis_config::dev_env::{
    DetectedTool, DevEnvConfig, EffectiveDevEnvView, ScanSnapshot, builtin_catalog_for_current_os,
    current_platform_name, default_path_exists, dev_env_file_lock, load_dev_env_config,
    render_dev_env_section, resolve_effective_view, save_dev_env_config_unlocked,
};
use parking_lot::RwLock;
use std::collections::BTreeSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// 全局单飞扫描锁：避免开机后台校验与前端手动「重新扫描」同时并发跑两套子进程。
static SCAN_IN_FLIGHT_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

fn scan_in_flight_lock() -> &'static tokio::sync::Mutex<()> {
    SCAN_IN_FLIGHT_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// 启动自检执行摘要（供日志与单测断言）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartupVerifyReport {
    /// 是否因首次启动无快照而执行了全量扫描。
    pub initial_full_scan: bool,
    /// 定向重探的内置工具 id 列表（缺失新项或锚点失效项）。
    pub reprobed_builtins: Vec<String>,
    /// 因原覆盖路径失效而自动更新回新探测结果的内置工具 id。
    pub auto_fixed_overrides: Vec<String>,
    /// 覆盖路径失效且重探未找到的内置工具 id（保留条目供 UI 标红）。
    pub still_invalid_overrides: Vec<String>,
    /// 因原路径失效经 `which` 补救成功的自定义工具 id。
    pub auto_fixed_custom: Vec<String>,
    /// 路径失效且无法补救的自定义工具 id（保留条目供 UI 标红）。
    pub still_invalid_custom: Vec<String>,
    /// 本次是否实际改写了磁盘配置。
    pub saved: bool,
}

/// 按 `config.dev_env.json` 内容键控缓存的运行时热生效句柄。
#[derive(Debug)]
pub struct DevEnvHandle {
    config_path: PathBuf,
    /// 内容键控缓存（BUG-20261229-003 收编 BUG-20261104-359 族：mtime 等值
    /// 在 Windows 毫秒级粒度同刻改写下漏检 → 配置静默永久陈旧）：键 = 盘上
    /// 原始文本（剥 BOM；None = 缺席），命中复用 Arc 跳过反序列化。
    cache: RwLock<Option<(Option<String>, Arc<DevEnvConfig>)>>,
}

impl DevEnvHandle {
    pub fn new(config_path: PathBuf) -> Self {
        Self {
            config_path,
            cache: RwLock::new(None),
        }
    }

    pub fn from_workspace(workspace: &Path) -> Self {
        Self::new(nemesis_path::resolve_dev_env_config_path_in_workspace(
            workspace,
        ))
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    /// 读取 `DevEnvConfig`（文本比对缓存：内容未变时零反序列化）。
    pub fn load(&self) -> Arc<DevEnvConfig> {
        let raw = match nemesis_utils::fsutil::read_config_string(&self.config_path) {
            Ok(t) => Some(t),
            // 真缺席 → 键 None（缺席语义由 load 的 fail-closed 承担）
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            // 非 NotFound 读失败（AV/索引器瞬时句柄）：读不到 ≠ 不存在，
            // 保留已缓存配置不翻转（BUG-20261229-002 同族纪律——不把在盘
            // 合法配置换缺省一轮）；无缓存时回落装载（fail-closed）。
            Err(_) => {
                let guard = self.cache.read();
                if let Some((_, ref cfg)) = *guard {
                    return Arc::clone(cfg);
                }
                return Arc::new(load_dev_env_config(&self.config_path));
            }
        };
        {
            let guard = self.cache.read();
            if let Some((cached_raw, cfg)) = guard.as_ref()
                && cached_raw == &raw
            {
                return Arc::clone(cfg);
            }
        }
        let fresh = Arc::new(load_dev_env_config(&self.config_path));
        *self.cache.write() = Some((raw, Arc::clone(&fresh)));
        fresh
    }

    /// 渲染当前应注入 Agent 上下文的 `# Local Dev Environment` 段落。
    pub fn render_section(&self) -> Option<String> {
        let cfg = self.load();
        render_dev_env_section(&cfg)
    }

    /// 构造可注入 `AgentLoop::set_dev_env_section_source` 的闭包。
    pub fn into_section_source(self: Arc<Self>) -> Arc<dyn Fn() -> Option<String> + Send + Sync> {
        Arc::new(move || self.render_section())
    }
}

/// 网关启动自检（4 分支策略，单飞加锁）：
/// 1. 首次启动（无文件或 `last_scan` 为空）→ 全量扫描落盘；
/// 2. 已有快照 → 仅检查锚点存在性，存在不动（零子进程、零写盘）；
/// 3. 锚点失效的内置项或覆盖项 → 仅定向重探该项并修正；
/// 4. 锚点失效的自定义项 → 尝试 `which` 按文件名补救，补救失败保留条目待 UI 标红。
pub async fn verify_and_repair_on_startup(
    config_path: &Path,
) -> Result<StartupVerifyReport, String> {
    let _scan_guard = scan_in_flight_lock().lock().await;
    verify_and_repair_with_hooks(
        config_path,
        current_platform_name(),
        default_path_exists,
        |id| async move { probe::probe_single_builtin(&id).await },
        probe::probe_all_current_os,
        probe::rescue_custom_path_by_which,
    )
    .await
}

/// 手动全量扫描并保存（保留所有仍有效的用户覆盖与自定义项；失效项执行定向修正检查）。
pub async fn full_scan_and_save(config_path: &Path) -> Result<EffectiveDevEnvView, String> {
    let _scan_guard = scan_in_flight_lock().lock().await;
    let items = probe::probe_all_current_os().await;
    let platform = current_platform_name();
    let cfg_after = apply_full_scan_results(
        config_path,
        platform,
        items,
        default_path_exists,
        probe::rescue_custom_path_by_which,
    )?;
    Ok(resolve_effective_view(&cfg_after))
}

fn apply_full_scan_results<E, R>(
    config_path: &Path,
    platform: &str,
    items: std::collections::BTreeMap<String, DetectedTool>,
    path_exists: E,
    rescue_custom: R,
) -> Result<DevEnvConfig, String>
where
    E: Fn(&str) -> bool,
    R: Fn(&str) -> Option<String>,
{
    let _file_guard = dev_env_file_lock()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let mut cfg = load_dev_env_config(config_path);
    cfg.last_scan = Some(ScanSnapshot {
        scanned_at: Utc::now().to_rfc3339(),
        platform: platform.to_string(),
        items,
    });
    let mut dummy_report = StartupVerifyReport::default();
    repair_user_entries_against_scan(&mut cfg, &path_exists, &rescue_custom, &mut dummy_report);
    save_dev_env_config_unlocked(config_path, &cfg)?;
    Ok(cfg)
}

/// 内部可注入测试钩子的启动自检核心（供单测离线确定性验证 4 种场景）。
pub(crate) async fn verify_and_repair_with_hooks<E, P, PFut, A, AFut, R>(
    config_path: &Path,
    platform: &str,
    path_exists: E,
    probe_one: P,
    probe_all: A,
    rescue_custom: R,
) -> Result<StartupVerifyReport, String>
where
    E: Fn(&str) -> bool,
    P: Fn(String) -> PFut,
    PFut: Future<Output = DetectedTool>,
    A: Fn() -> AFut,
    AFut: Future<Output = std::collections::BTreeMap<String, DetectedTool>>,
    R: Fn(&str) -> Option<String>,
{
    let mut report = StartupVerifyReport::default();
    let initial_cfg = load_dev_env_config(config_path);

    // 情况 1：首次启动或从未扫描（或跨平台迁移的旧快照）→ 全量扫描建立基线
    let need_full_scan = initial_cfg
        .last_scan
        .as_ref()
        .is_none_or(|s| s.items.is_empty() || (!s.platform.is_empty() && s.platform != platform));
    if need_full_scan {
        let items = probe_all().await;
        apply_full_scan_results(config_path, platform, items, &path_exists, &rescue_custom)?;
        report.initial_full_scan = true;
        report.saved = true;
        return Ok(report);
    }

    // 情况 2 & 3：识别需要定向重探的内置工具 id
    let mut to_reprobe: BTreeSet<String> = BTreeSet::new();
    let scan_items = &initial_cfg.last_scan.as_ref().unwrap().items;
    let catalog = nemesis_config::dev_env::builtin_catalog_for_platform(platform);

    for spec in catalog {
        match scan_items.get(spec.id) {
            None => {
                // 版本升级新增的内置盘点项 → 补探一次
                to_reprobe.insert(spec.id.to_string());
            }
            Some(det) => {
                if det.found {
                    let anchors = det.anchor_paths();
                    let any_broken = anchors.is_empty() || anchors.iter().any(|p| !path_exists(p));
                    if any_broken {
                        to_reprobe.insert(spec.id.to_string());
                    }
                }
            }
        }
        // 用户对内置项设了路径覆盖，但该路径已不存在 → 也触发定向重探
        if let Some(ov) = initial_cfg.overrides.get(spec.id) {
            if let Some(ref up) = ov.path
                && !up.trim().is_empty()
                && !path_exists(up)
            {
                to_reprobe.insert(spec.id.to_string());
            }
            if let Some(ref pref) = ov.preferred_instance
                && !pref.trim().is_empty()
                && let Some(det) = scan_items.get(spec.id)
                && !det.instances.is_empty()
                && !det.instances.iter().any(|i| {
                    i.instance_id.eq_ignore_ascii_case(pref.trim()) && path_exists(i.check_anchor())
                })
            {
                to_reprobe.insert(spec.id.to_string());
            }
        }
    }

    // 逐项定向重探失效项（若全部锚点有效，to_reprobe 为空 → 零子进程）
    let mut reprobed_results: Vec<(String, DetectedTool)> = Vec::with_capacity(to_reprobe.len());
    for id in &to_reprobe {
        let det = probe_one(id.clone()).await;
        reprobed_results.push((id.clone(), det));
        report.reprobed_builtins.push(id.clone());
    }

    // 持文件锁做「重读-合并-条件落盘」，避免覆盖期间前端刚保存的用户修改
    let _file_guard = dev_env_file_lock()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let mut cfg = load_dev_env_config(config_path);
    let mut dirty = false;

    if !reprobed_results.is_empty() {
        let snap = cfg.last_scan.get_or_insert_with(|| ScanSnapshot {
            scanned_at: Utc::now().to_rfc3339(),
            platform: platform.to_string(),
            items: std::collections::BTreeMap::new(),
        });
        for (id, det) in reprobed_results {
            if snap.items.get(&id) != Some(&det) {
                snap.items.insert(id, det);
                dirty = true;
            }
        }
        if dirty {
            snap.scanned_at = Utc::now().to_rfc3339();
        }
    }

    if repair_user_entries_against_scan(&mut cfg, &path_exists, &rescue_custom, &mut report) {
        dirty = true;
    }

    if dirty {
        save_dev_env_config_unlocked(config_path, &cfg)?;
        report.saved = true;
    }

    Ok(report)
}

/// 核对并修复失效的 `overrides` 与 `custom` 条目（返回是否有字段被实际改写）。
fn repair_user_entries_against_scan<E, R>(
    cfg: &mut DevEnvConfig,
    path_exists: &E,
    rescue_custom: &R,
    report: &mut StartupVerifyReport,
) -> bool
where
    E: Fn(&str) -> bool,
    R: Fn(&str) -> Option<String>,
{
    let mut dirty = false;
    let scan_items = cfg.last_scan.as_ref().map(|s| &s.items);

    // 1. 检查内置用户覆盖项
    for (id, ov) in cfg.overrides.iter_mut() {
        if let Some(old_path) = ov.path.clone().filter(|s| !s.trim().is_empty())
            && !path_exists(&old_path)
        {
            let new_valid_detected = scan_items
                .and_then(|m| m.get(id))
                .filter(|d| d.found)
                .and_then(|d| {
                    let p = d.path.as_deref()?;
                    let anchor = d
                        .anchor_path
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(p);
                    path_exists(anchor).then(|| p.to_string())
                });
            if let Some(new_path) = new_valid_detected {
                ov.path = None;
                ov.auto_fixed_note = Some(format!(
                    "原配置路径已失效（{old_path}），已自动更新为新探测路径（{new_path}）"
                ));
                report.auto_fixed_overrides.push(id.clone());
                dirty = true;
            } else {
                report.still_invalid_overrides.push(id.clone());
            }
        }

        if let Some(old_pref) = ov
            .preferred_instance
            .clone()
            .filter(|s| !s.trim().is_empty())
            && let Some(det) = scan_items.and_then(|m| m.get(id))
            && !det.instances.is_empty()
            && !det.instances.iter().any(|i| {
                i.instance_id.eq_ignore_ascii_case(old_pref.trim()) && path_exists(i.check_anchor())
            })
        {
            ov.preferred_instance = None;
            ov.auto_fixed_note = Some(format!(
                "原首选实例 `{old_pref}` 已不存在，已自动切换回当前可用实例"
            ));
            dirty = true;
        }
    }

    // 2. 检查用户自定义条目
    for entry in cfg.custom.iter_mut() {
        let old_path = entry.path.trim().to_string();
        if old_path.is_empty() || path_exists(&old_path) {
            continue;
        }
        if let Some(rescued) = rescue_custom(&old_path)
            && path_exists(&rescued)
        {
            entry.path = rescued.clone();
            entry.auto_fixed_note = Some(format!(
                "原配置路径已失效（{old_path}），已自动从 PATH 修正为 {rescued}"
            ));
            report.auto_fixed_custom.push(entry.id.clone());
            dirty = true;
        } else {
            report.still_invalid_custom.push(entry.id.clone());
        }
    }

    dirty
}

/// 便捷工具：供外部查询当前平台内置清单数量。
pub fn current_os_builtin_count() -> usize {
    builtin_catalog_for_current_os().len()
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

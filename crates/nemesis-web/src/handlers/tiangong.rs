//! 天工知识库生成面 handler（tiangong feature，2026-12-03 计划 B2）——
//! `tiangong.list / generate / resume / cancel / status / history / open_dir`
//! 七命令（open_dir：2026-12-04 生成任务页打开项目/天工库目录）+
//! `tiangong.backups / backup_restore / backup_delete` 三命令（P4/P5
//! 2026-12-04 第二轮自查：备份管理面——清单/恢复/删除，孤儿可见）。
//!
//! 引擎本体（`tiangong_engine`）住 nemesisbot bin crate——本 crate 无法
//! 命名该类型，故走**窄 trait 槽**：这里只定义 `TiangongSurface`（同步
//! 方法、JSON 进出），gateway 侧装配适配器经 `install_tiangong_surface`
//! 注入模块级 OnceLock（browser 管理面同款纪律——AppState 字面量测试
//! 遍布全库，加字段是断点级改动）。槽空（headless / feature 裁剪构建 /
//! 旧网关）= 十命令全部诚实报错。
//!
//! 生成动作落结构化日志（计划 §十：谁点的、pair、mode、版本）。

use crate::ws_router::{ModuleHandler, RequestContext};
use std::sync::{Arc, OnceLock};

/// 窄 trait 槽：天工引擎的 WSAPI 投影面。nemesisbot 侧适配器实现
/// （`TiangongSurfaceAdapter`），本 crate 只见 JSON。
pub trait TiangongSurface: Send + Sync {
    /// 全 pair 概览（`PairOverview` 序列化行）。
    fn list(&self) -> Vec<serde_json::Value>;
    /// 发起生成。`mode` ∈ {"full","incremental"} 透传——增量在引擎侧
    /// 诚实拒绝（批实现），本面不做静默纠偏。
    fn generate(&self, code_root: &str, mode: &str) -> Result<(), String>;
    /// 续跑（budget_parked / paused / interrupted）。
    fn resume(&self, code_root: &str) -> Result<(), String>;
    /// 协作式取消（下一个检查点收口，已完成文件保留）。
    fn cancel(&self, code_root: &str) -> Result<(), String>;
    /// 单 pair 任务详情：`{"meta": <TiangongMeta>, "is_running": bool}`。
    fn status(&self, code_root: &str) -> Result<serde_json::Value, String>;
    /// 单 pair 历史台账行数组。
    fn history(&self, code_root: &str) -> Result<Vec<serde_json::Value>, String>;
    /// 备份清单：`BackupEntry` 序列化行（含孤儿标记 matched=null）。
    fn backups(&self) -> Result<Vec<serde_json::Value>, String>;
    /// 从备份恢复（覆盖当前 info_root；引擎侧全链防御——归属校验、
    /// slip 防御、恢复前自动备份当前库）。
    fn backup_restore(&self, code_root: &str, archive: &str) -> Result<(), String>;
    /// 删除单个备份（孤儿清理出口）。
    fn backup_delete(&self, archive: &str) -> Result<(), String>;
}

static TIANGONG_SURFACE: OnceLock<Arc<dyn TiangongSurface>> = OnceLock::new();

/// gateway 装配期注入（幂等：重复注入首者胜——引擎是进程级单例，二次
/// 注入只可能是测试/装配路径 bug，WARN 留痕）。
pub fn install_tiangong_surface(surface: Arc<dyn TiangongSurface>) -> bool {
    match TIANGONG_SURFACE.set(surface) {
        Ok(()) => true,
        Err(_) => {
            tracing::warn!("[Tiangong] surface 槽重复注入（首者胜）——引擎应只装配一次");
            false
        }
    }
}

fn tiangong_surface() -> Result<Arc<dyn TiangongSurface>, String> {
    TIANGONG_SURFACE
        .get()
        .cloned()
        .ok_or_else(|| "天工引擎未装配（gateway 未注入或 tiangong feature 关闭）".to_string())
}

fn code_root_of(data: Option<&serde_json::Value>) -> Result<String, String> {
    data.and_then(|d| d.get("code_root"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "缺少 code_root（项目目录绝对路径）".to_string())
}

/// 配对根字符串归一（纯函数——单测面）：`\` → `/`、剥尾分隔符；
/// Windows 额外大小写不敏感（盘符/目录名），Unix 保持大小写敏感
/// （`/a/Proj` 与 `/a/proj` 是两个目录，折叠会假匹配放行错目录）。
/// config 字符串与前端回传可能形态漂移（正反斜杠/尾斜杠/盘符大小写），
/// 语义同路径即命中——放行集合仍收在已知配对根内，不因归一放大。
fn norm_pair_root(t: &str) -> String {
    let n = t.replace('\\', "/");
    let n = n.trim_end_matches('/');
    #[cfg(windows)]
    {
        n.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        n.to_string()
    }
}

/// open_dir 目标解析（纯函数——单测面）：在 `pairs`（surface.list() 行）
/// 里按归一 code_root 找配对，取 target 指向的根路径。**放行集合 =
/// 已知配对根（code_root ∪ info_root）**——与 projects.open_dir 同款
/// 纪律（防任意路径被诱导打开）；配对未命中 / 目录不存在都诚实报错。
fn resolve_pair_open_target(
    pairs: &[serde_json::Value],
    code_root: &str,
    target: &str,
) -> Result<std::path::PathBuf, String> {
    let field = match target {
        "code" => "code_root",
        "info" => "info_root",
        other => return Err(format!("target 必须是 code 或 info（当前 {other}）")),
    };
    let needle = norm_pair_root(code_root);
    let path = pairs
        .iter()
        .find(|p| {
            p.get("code_root")
                .and_then(|v| v.as_str())
                .map(|c| norm_pair_root(c) == needle)
                .unwrap_or(false)
        })
        .and_then(|p| p.get(field))
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("未找到配对（code_root={code_root}）——请先在「配对」TAB 配置"))?;
    let path = std::path::PathBuf::from(path);
    if !path.is_dir() {
        return Err(format!("目录不存在：{}", path.display()));
    }
    Ok(path)
}

pub struct TiangongHandler;

#[async_trait::async_trait]
impl ModuleHandler for TiangongHandler {
    fn module_name(&self) -> &str {
        "tiangong"
    }

    fn commands(&self) -> &'static [&'static str] {
        &[
            "list",
            "generate",
            "resume",
            "cancel",
            "status",
            "history",
            "open_dir",
            "backups",
            "backup_restore",
            "backup_delete",
        ]
    }

    async fn handle_cmd(
        &self,
        cmd: &str,
        data: Option<serde_json::Value>,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let surface = tiangong_surface()?;
        match cmd {
            "list" => {
                let pairs = surface.list();
                Ok(Some(serde_json::json!({ "pairs": pairs })))
            }
            "generate" => {
                let data = data.ok_or("missing request data")?;
                let code_root = code_root_of(Some(&data))?;
                let mode = data
                    .get("mode")
                    .and_then(|v| v.as_str())
                    .unwrap_or("full")
                    .to_string();
                if mode != "full" && mode != "incremental" {
                    return Err(format!("mode 必须是 full 或 incremental（当前 {mode}）"));
                }
                surface.generate(&code_root, &mode)?;
                // 结构化留痕（计划 §十）：谁点的（WS 会话）、pair、mode。
                tracing::info!(
                    "[Web/WSAPI] tiangong generate: session={} code_root={code_root} mode={mode}",
                    ctx.session_id
                );
                Ok(Some(serde_json::json!({
                    "started": true,
                    "code_root": code_root,
                    "mode": mode,
                })))
            }
            "resume" => {
                let code_root = code_root_of(data.as_ref())?;
                surface.resume(&code_root)?;
                tracing::info!(
                    "[Web/WSAPI] tiangong resume: session={} code_root={code_root}",
                    ctx.session_id
                );
                Ok(Some(serde_json::json!({
                    "resumed": true,
                    "code_root": code_root,
                })))
            }
            "cancel" => {
                let code_root = code_root_of(data.as_ref())?;
                surface.cancel(&code_root)?;
                tracing::info!(
                    "[Web/WSAPI] tiangong cancel: session={} code_root={code_root}",
                    ctx.session_id
                );
                Ok(Some(serde_json::json!({
                    "cancelled": true,
                    "code_root": code_root,
                })))
            }
            "status" => {
                let code_root = code_root_of(data.as_ref())?;
                let detail = surface.status(&code_root)?;
                Ok(Some(detail))
            }
            "history" => {
                let code_root = code_root_of(data.as_ref())?;
                let history = surface.history(&code_root)?;
                Ok(Some(serde_json::json!({ "history": history })))
            }
            "open_dir" => {
                let data = data.ok_or("missing request data")?;
                let code_root = code_root_of(Some(&data))?;
                let target = data
                    .get("target")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                // 放行集合 = 已知配对根（surface.list() 盘上真相现读）；
                // 未命中 / 目录不存在在 resolve 内诚实报错，不 spawn。
                let path = resolve_pair_open_target(&surface.list(), &code_root, &target)?;
                crate::handlers::shell_open::open_dir(&path)?;
                tracing::info!(
                    "[Web/WSAPI] tiangong open_dir: session={} code_root={code_root} target={target} path={}",
                    ctx.session_id,
                    path.display()
                );
                Ok(Some(serde_json::json!({
                    "opened": path.display().to_string(),
                    "target": target,
                    "code_root": code_root,
                })))
            }
            "backups" => {
                let backups = surface.backups()?;
                Ok(Some(serde_json::json!({ "backups": backups })))
            }
            "backup_restore" => {
                let data = data.ok_or("missing request data")?;
                let code_root = code_root_of(Some(&data))?;
                let archive = data
                    .get("archive")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .ok_or("缺少 archive（备份文件名）")?;
                // BUG-20261227-058:代码根备份 zip 解包还原同步段,offload(172 家族第五批)。
                nemesis_utils::blocking::run_off_worker(|| {
                    surface.backup_restore(&code_root, &archive)
                })?;
                tracing::info!(
                    "[Web/WSAPI] tiangong backup_restore: session={} code_root={code_root} archive={archive}",
                    ctx.session_id
                );
                Ok(Some(serde_json::json!({
                    "restored": true,
                    "code_root": code_root,
                    "archive": archive,
                })))
            }
            "backup_delete" => {
                let data = data.ok_or("missing request data")?;
                let archive = data
                    .get("archive")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .ok_or("缺少 archive（备份文件名）")?;
                surface.backup_delete(&archive)?;
                tracing::info!(
                    "[Web/WSAPI] tiangong backup_delete: session={} archive={archive}",
                    ctx.session_id
                );
                Ok(Some(
                    serde_json::json!({ "deleted": true, "archive": archive }),
                ))
            }
            _ => Err(format!("unknown command: tiangong.{}", cmd)),
        }
    }
}

#[cfg(test)]
mod tests;

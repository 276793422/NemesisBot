//! 服务透明度公开页管理面（国标 6.2 批 3；`compliance` 门控）handler —
//! `transparency.get/set`。
//!
//! 分工：本面是部署方**编辑面**（dashboard 鉴权，写
//! `config.transparency.json`）；公众阅读面 = `GET /api/transparency`
//! （crate::transparency 公开端点，config 闸 fail-closed）。
//!
//! `set` 为 PATCH 式部分合并（给出字段覆盖、缺字段保留现值，BUG-20261210-042
//! 修复期间 doc 措辞归真——旧文「全量覆盖」与实形态相悖）+ 自动盖
//! `updated_at` 时间戳；`get` 返回全貌（管理面
//! 可见 enabled 与全部字段，无脱敏——字段本身即部署方意图公开内容）。

use crate::transparency::{load_config, save_config};
use crate::ws_router::{ModuleHandler, RequestContext};
use std::sync::Mutex;

/// 配置写互斥（进程内；RMW 全程罩住，session_shares 同款纪律）。
static CONFIG_WRITE_LOCK: Mutex<()> = Mutex::new(());

pub struct TransparencyHandler;

#[async_trait::async_trait]
impl ModuleHandler for TransparencyHandler {
    fn module_name(&self) -> &str {
        "transparency"
    }

    fn commands(&self) -> &'static [&'static str] {
        &["get", "set"]
    }

    async fn handle_cmd(
        &self,
        cmd: &str,
        data: Option<serde_json::Value>,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let workspace = ctx
            .workspace
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or("workspace not available")?
            .to_string();
        match cmd {
            "get" => {
                // 损坏 = Err（BUG-20261218-005）：拒绝以缺省投影掩盖损坏
                // （部署方看到空表单误以为未配置，实际是文件坏了）。
                let cfg = load_config(&workspace).map_err(|e| {
                    format!("{e}——get 拒绝投影缺省（损坏即失真）；请手工修正该文件")
                })?;
                Ok(Some(serde_json::to_value(&cfg).map_err(|e| e.to_string())?))
            }
            "set" => {
                let data = data.unwrap_or(serde_json::Value::Null);
                // BUG-20261210-042：RMW 全程罩锁——旧形态 load+modify 在锁外，
                // 并发 set 互相丢更新（lost update）；对齐 charter/automations
                // 同族纪律（锁先取，load→modify→save 全程锁内）。
                let _g = CONFIG_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                // 损坏 = 拒绝写入（BUG-20261218-005）：缺省基底上的 PATCH
                // 合并会把部署方已声明字段覆盖成空串——与 config update 面
                // 「读/解析失败 = Err 不落盘」同纪律。
                let mut cfg = load_config(&workspace).map_err(|e| {
                    format!("{e}——set 拒绝写入以免覆盖已声明字段；请手工修正该文件")
                })?;
                // PATCH 式部分合并：给出字段覆盖，缺字段保留现值（部分
                // 更新对多字段声明面更友好）；enabled 是唯一闸字段。
                if let Some(v) = data.get("enabled").and_then(|v| v.as_bool()) {
                    cfg.enabled = v;
                }
                for (key, field) in [
                    ("service_name", &mut cfg.service_name),
                    ("operator", &mut cfg.operator),
                    ("contact", &mut cfg.contact),
                    ("statement", &mut cfg.statement),
                    ("ai_disclosure", &mut cfg.ai_disclosure),
                    ("data_retention", &mut cfg.data_retention),
                ] {
                    if let Some(v) = data.get(key).and_then(|v| v.as_str()) {
                        *field = v.to_string();
                    }
                }
                // BUG-20261230-026：本地日历日——Utc 串让 UTC+8 部署本地
                // 0-8 点的更新在披露页「最近更新」标成昨日。
                cfg.updated_at = chrono::Local::now().format("%Y-%m-%d").to_string();
                save_config(&workspace, &cfg)?;
                drop(_g);
                tracing::info!(
                    "[feedback/transparency] disclosure page enabled={}",
                    cfg.enabled
                );
                Ok(Some(serde_json::to_value(&cfg).map_err(|e| e.to_string())?))
            }
            _ => Err(format!("unknown command: transparency.{}", cmd)),
        }
    }
}

#[cfg(all(test, feature = "compliance"))]
mod tests;

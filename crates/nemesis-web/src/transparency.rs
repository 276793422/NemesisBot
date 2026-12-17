//! 服务透明度公开页（国标 6.2，批 3；`compliance` 门控）——部署方 opt-in
//! 的信息披露端点 `GET /api/transparency`。
//!
//! 定位：向服务使用者公开「服务是谁在提供、AI 参与形态、数据留存、投诉
//! 渠道」等透明度信息。**部署方显式开启才暴露**（config 闸 fail-closed：
//! `config.transparency.json` 缺席 / `enabled=false` / 非法 = 404，与
//! share 公开端点同款「不暴露存在性」纪律——关闭态下端点探测面为零）。
//! 鉴权：统一鉴权豁免清单成员（`server.rs::auth_exempt_path`）——无
//! token 可读是「公众信息披露」语义的一部分（share 先例）。
//!
//! 与 WSAPI `transparency.get/set`（`handlers/transparency.rs`，走
//! dashboard 鉴权）的分工：WSAPI 是部署方**编辑面**（写配置文件），本
//! 端点是公众**阅读面**（只投影声明字段，零敏感数据——文件里所有字段
//! 本身就是部署方意图公开的内容）。
//!
//! 声明模板联动（6.1）：`nemesisbot/workspace/APPLICABILITY_STATEMENT.md`
//! 是部署方适用范围声明的撰写模板；写完的声明文本可粘贴进本配置的
//! `statement` 字段对外公开。
//!
//! 诚实边界：v1 只做静态声明文本投影（无使用统计/无 SLA 数字——那些
//! 数据源未建设，不造假数字）；无缓存（每次现读配置——部署方改完即
//! 生效）；无防爬限流（自托管边界，share 同款）。

#![cfg(feature = "compliance")]

use crate::api_handlers::AppState;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// 透明度声明配置（部署方经 WSAPI `transparency.set` 编辑）。
/// Default derive：全字段缺省 = 关闭 + 空串（缺席文件 load 回落形态）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TransparencyConfig {
    /// 公开总闸（缺省 false = 端点 404，部署方 opt-in）。
    #[serde(default)]
    pub enabled: bool,
    /// 服务名称。
    #[serde(default)]
    pub service_name: String,
    /// 服务提供者（运营主体）。
    #[serde(default)]
    pub operator: String,
    /// 联系方式（投诉/咨询渠道入口）。
    #[serde(default)]
    pub contact: String,
    /// 服务声明文本（适用范围/义务边界——6.1 模板的对外投影位）。
    #[serde(default)]
    pub statement: String,
    /// AI 参与披露（生成式 AI 参与形态与边界说明）。
    #[serde(default)]
    pub ai_disclosure: String,
    /// 数据留存说明。
    #[serde(default)]
    pub data_retention: String,
    /// 部署方声明日期（set 时自动盖时间戳，可手改）。
    #[serde(default)]
    pub updated_at: String,
}

/// `<workspace>/config/config.transparency.json`。
pub fn transparency_path(workspace: &str) -> std::path::PathBuf {
    std::path::Path::new(workspace)
        .join("config")
        .join("config.transparency.json")
}

/// 读配置：文件缺席 = Ok(缺省)（「未开启」的合法态）；读失败/解析失败 =
/// Err 透传（BUG-20261218-005：旧形态损坏 ≡ 缺省，管理面 `set` 在缺省
/// 基底上 PATCH 合并落盘 = 部署方已声明字段被覆盖销毁；公开面由调用方
/// 映射 404）。BOM 剥除走 read_config_string（本文件可手改，
/// BUG-20261120-025 家族纪律）。
pub fn load_config(workspace: &str) -> Result<TransparencyConfig, String> {
    let path = transparency_path(workspace);
    match nemesis_utils::fsutil::read_config_string(&path) {
        Ok(body) => serde_json::from_str(&body)
            .map_err(|e| format!("config.transparency.json 解析失败: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(TransparencyConfig::default()),
        Err(e) => Err(format!("config.transparency.json 读取失败: {e}")),
    }
}

/// 写配置（原子写家族，BUG-20261210-043：旧形态手拼 temp+remove+rename，
/// 缺 symlink 保链与并发安全 tmp 名——统一走 `write_file_atomic` 单一真相
/// 源；写互斥由 WSAPI handler 层进程内锁保证）。
pub fn save_config(workspace: &str, config: &TransparencyConfig) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(config).map_err(|e| format!("配置序列化失败: {e}"))?;
    let path = transparency_path(workspace);
    nemesis_utils::write_file_atomic(&path.to_string_lossy(), &bytes, 0o644)
        .map_err(|e| format!("替换配置失败: {e}"))
}

/// 公开无鉴权端点（share 同款：不过 verify_token；config 闸是唯一暴露闸）。
pub async fn handle_api_transparency(
    axum::extract::State(state): axum::extract::State<std::sync::Arc<AppState>>,
) -> Result<axum::Json<serde_json::Value>, (axum::http::StatusCode, axum::Json<serde_json::Value>)>
{
    let Some(workspace) = state.workspace.as_deref().filter(|s| !s.is_empty()) else {
        return Err(not_found());
    };
    // 磁盘现读是小文件同步 IO——spawn_blocking 移出（share 同款纪律）。
    // 读失败/解析失败同样 404（公开面 fail-closed 不暴露存在性；损坏的
    // 发现面在 WSAPI transparency.get/set 的诚实报错，不在公众端点）。
    let ws = workspace.to_string();
    let config = match tokio::task::spawn_blocking(move || load_config(&ws)).await {
        Ok(Ok(config)) => config,
        _ => return Err(not_found()),
    };
    if !config.enabled {
        return Err(not_found());
    }
    Ok(axum::Json(json!({
        "service_name": config.service_name,
        "operator": config.operator,
        "contact": config.contact,
        "statement": config.statement,
        "ai_disclosure": config.ai_disclosure,
        "data_retention": config.data_retention,
        "updated_at": config.updated_at,
    })))
}

fn not_found() -> (axum::http::StatusCode, axum::Json<serde_json::Value>) {
    (
        axum::http::StatusCode::NOT_FOUND,
        axum::Json(json!({ "error": "not found" })),
    )
}

#[cfg(test)]
mod tests;

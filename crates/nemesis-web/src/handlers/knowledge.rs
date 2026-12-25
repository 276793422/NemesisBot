//! 知识库重定向（天工系统 v1，2026-11-26）handler — `knowledge.get` /
//! `knowledge.set`。
//!
//! 程序不理解「知识库」：用户配置声明（enabled + code_root/info_root 配
//! 对），程序机械执行（TIANGONG 存在性声明注入 + read/write/edit/multiedit
//! 四工具路径重定向）；LLM 从声明与 TIANGONG 内容获得全部语义。
//!
//! 配置文件按**实体路由**（与 `resolve_session_loop` 三分同款判定，但此处
//! 不需要 loop Arc——只定位 config 路径）：
//! - 主 loop：`<workspace>/config/config.knowledge.json`
//! - selfbuilt agent（session_key 形如 `agents:{id}:session:{sid}`）：
//!   `<workspace>/agents/agent/{id}/home/config/config.knowledge.json`
//! - 项目会话（2026-12-01 项目臂接线）：项目镜像 home 域同款路径
//!   （bridge 查镜像记录 home_path → home 域构建器；与装配侧 from_project
//!   同源同点）。镜像记录缺位/home 缺席 = 诚实报错（不静默落主槽——
//!   写错配置文件比报错更糟）。
//!
//! 写盘即热生效（`KnowledgeHandle` mtime 缓存——下一次工具调用 / 下一轮
//! build_messages 自动重读，无需重启）。围栏放行根（boundary.extra_roots）
//! 注册期烧入 = **重启网关生效**（前端设置窗注明）。

use crate::ws_router::{ModuleHandler, RequestContext};
use nemesis_config::knowledge::{
    KnowledgeConfig, load_knowledge_config, save_knowledge_config, validate_knowledge_config,
    validate_knowledge_config_operational,
};
use std::path::PathBuf;

/// 单一裁决：作用域（显式 project_id / session_id 归属）与对应 config 路径
/// 及 workspace 根（set 面操作性校验要用）。路由优先级：显式 `project_id`
/// （2026-12-07 天工页按项目登记——发现①作用域错配，此前天工页只写 main）
/// 优先于 session 归属三分（与 `resolve_session_loop` 同款顺序：agents 在先
/// ——纯字符串解析键空间不相交；projects bridge 次之；主槽兜底）。
///
/// 返回 (scope 标签, config 路径, workspace 根)，scope ∈
/// {"main","agent","project"}——项目臂镜像记录缺位在函数内诚实报错，不
/// 产生 scope。workspace 缺失 = headless 早期/测试形态，诚实报错。
fn resolve_scope(
    ctx: &RequestContext,
    project_id: Option<&str>,
    session_id: Option<&str>,
) -> Result<(&'static str, PathBuf, std::path::PathBuf), String> {
    let workspace = ctx
        .workspace
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or("workspace not available")?;
    let ws = std::path::Path::new(workspace);

    // 显式 project_id 臂（天工页/资源面板按项目登记）：bridge 查项目镜像
    // home 域配置路径。项目不存在 / 镜像记录缺位 = 诚实报错。
    if let Some(pid) = project_id.filter(|p| !p.is_empty())
        && let Some(bridge) = crate::handlers::projects::projects_bridge()
    {
        let path = bridge.knowledge_config_path(pid).ok_or_else(|| {
            format!("项目不存在或镜像记录缺位，知识库配置不可定位（project_id={pid}）")
        })?;
        return Ok(("project", path, ws.to_path_buf()));
    }

    // 会话键归一化（chat.rs / sessions.rs 同款变换）：线上契约 session_id =
    // 裸 sid（sessions.list 投影剥前缀后回传的形态），而 owner_of /
    // agent_owner_of 的语义键是完整 key 形态——裸 id 两级查找全 miss 会错落
    // 主槽（2026-12-01 UAT 部署实测抓到）。裸 sid（不含 ':'）拼主域前缀
    // `agent:main:session:{sanitize}`；已带 ':' 的入参（`agents:{id}:session:{sid}`
    // 全形 / 手工传完整 key）原样透传——两类真实形态都可达正确臂。
    let normalized = session_id.filter(|sid| !sid.contains(':')).map(|sid| {
        format!(
            "{}{}",
            nemesis_agent::cc_hooks::WEB_SESSION_KEY_PREFIX,
            nemesis_agent::session::SessionStore::sanitize_session_id(sid)
        )
    });
    let session_id = session_id.map(|sid| normalized.as_deref().unwrap_or(sid));

    // 1. selfbuilt agent 臂（agents::agent_owner_of 纯字符串解析）。
    if let Some(sid) = session_id
        && let Some(agent_id) = crate::handlers::agents::agent_owner_of(sid)
    {
        let path = nemesis_path::resolve_agent_knowledge_config_path_in_workspace(ws, &agent_id);
        return Ok(("agent", path, ws.to_path_buf()));
    }

    // 2. 项目会话臂（2026-12-01 项目臂接线）：归属命中 → 项目镜像 home
    //    域配置（scope="project"）。镜像记录缺位 / home 缺席 = 诚实报错
    //    （不静默落主槽——写错配置文件比报错更糟）。
    // 2. 项目会话臂（2026-12-01 项目臂接线）：归属命中 → 项目镜像 home
    //    域配置（scope="project"）。镜像记录缺位 / home 缺席 = 诚实报错
    //    （不静默落主槽——写错配置文件比报错更糟）。归属读不出 = Err
    //    诚实拒绝（BUG-20261224-002：读不出 ≠ 无绑定，静默落主槽会把
    //    项目会话的知识库配置写进主 workspace）。
    if let Some(sid) = session_id
        && let Some(bridge) = crate::handlers::projects::projects_bridge()
    {
        match bridge.owner_of(sid) {
            Ok(Some(project_id)) => {
                let path = bridge.knowledge_config_path(&project_id).ok_or_else(|| {
                    format!("项目会话镜像记录缺位，知识库配置不可定位（project_id={project_id}）")
                })?;
                return Ok(("project", path, ws.to_path_buf()));
            }
            // 无绑定 → 落臂 3 主 loop。
            Ok(None) => {}
            Err(e) => {
                return Err(format!(
                    "项目归属暂不可判（{e}），知识库配置拒绝回落主槽——稍后重试"
                ));
            }
        }
    }

    // 3. 主 loop 臂。
    Ok((
        "main",
        nemesis_path::resolve_workspace_knowledge_config_path_in_workspace(ws),
        ws.to_path_buf(),
    ))
}

pub struct KnowledgeHandler;

#[async_trait::async_trait]
impl ModuleHandler for KnowledgeHandler {
    fn module_name(&self) -> &str {
        "knowledge"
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
        match cmd {
            "get" => {
                let session_id = data
                    .as_ref()
                    .and_then(|d| d.get("session_id"))
                    .and_then(|v| v.as_str());
                let project_id = data
                    .as_ref()
                    .and_then(|d| d.get("project_id"))
                    .and_then(|v| v.as_str());
                let (scope_label, config_path, _ws) = resolve_scope(ctx, project_id, session_id)?;
                let config = load_knowledge_config(&config_path);
                Ok(Some(serde_json::json!({
                    "scope": scope_label,
                    "config_path": config_path.to_string_lossy(),
                    "config": config,
                })))
            }
            "set" => {
                let data = data.ok_or("missing request data")?;
                let session_id = data.get("session_id").and_then(|v| v.as_str());
                let project_id = data.get("project_id").and_then(|v| v.as_str());
                let config: KnowledgeConfig = serde_json::from_value(
                    data.get("config")
                        .cloned()
                        .ok_or("missing 'config' field")?,
                )
                .map_err(|e| format!("config 形状非法: {e}"))?;
                let (_scope, config_path, ws) = resolve_scope(ctx, project_id, session_id)?;
                // 三道闸都在落盘**之前**（拒绝 = 盘上零痕迹，无双真相）：
                // ① validate（绝对路径/枚举/重叠）——纯形状校验显式先行
                //    （错误优先级：形状错先报——save 内部同款校验幂等重跑）；
                // ② operational（code_root 存在性 / ↔ workspace 重叠 / info
                //    是文件 / info ⊇ workspace）——带盘上事实，2026-12-07
                //    检查发现④（此前只校验形状，code_root 打错字要到生成
                //    发车才被 resolve_pair 拒）；
                // ③ save（内部 validate 幂等 + 原子写盘）。热生效由
                //    KnowledgeHandle mtime 缓存承接——写盘后下一次消费点
                //    自动重读。
                validate_knowledge_config(&config)?;
                validate_knowledge_config_operational(&config, &ws)?;
                save_knowledge_config(&config_path, &config)?;
                tracing::info!(
                    "[Web/WSAPI] knowledge config saved: {} (enabled={}, pairs={})",
                    config_path.display(),
                    config.enabled,
                    config.pairs.len()
                );
                Ok(Some(serde_json::json!({
                    "saved": true,
                    "config_path": config_path.to_string_lossy(),
                })))
            }
            _ => Err(format!("unknown command: knowledge.{}", cmd)),
        }
    }
}

#[cfg(test)]
mod tests;

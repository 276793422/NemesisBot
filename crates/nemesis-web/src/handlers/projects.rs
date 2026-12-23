//! （2026-09-08）— `projects.list/create/remove/rename/open_dir`
//! WSAPI + 会话归属解析（resolve）基础设施。
//!
//! 依赖方向（关键）：nemesis-web 不能反向依赖 nemesisbot（项目注册表与
//! 项目 loop 生命周期管理器 `ProjectLoopManager` 在那边），所以这里定义
//! [`ProjectsBridge`] trait（先例 = nemesis-channels 的 `WebServerOps`：
//! trait 定义在消费方，实现方在上游 crate），nemesisbot 在 gateway 装配时
//! 把 manager 实现装进模块级 [`PROJECTS_BRIDGE`] 槽。handler 全部经 bridge
//! 走，不持具体类型；未装配（headless / 独立 web 测试）时诚实报错。
//!
//! [`resolve_session_loop`] 是「这条会话该用哪个 AgentLoop」的单一裁决点：
//! bridge 归属命中 → 项目 loop（不可用则诚实报错）；否则主槽
//! `AppState.agent_loop`（**不扩 AppState**——字面量 69 文件 105 处不碰）。

use crate::ws_router::{ModuleHandler, RequestContext};
use nemesis_agent::r#loop::AgentLoop;
use std::sync::Arc;

// Bridge trait + 进程级槽

/// 项目条目的 web 侧投影（serde 序列化直接进 WSAPI 响应）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct ProjectInfo {
    pub id: String,
    pub name: String,
    /// canonical（剥 verbatim）后的项目目录绝对路径。
    pub path: String,
    /// RFC3339 创建时间。
    pub created_at: String,
    /// 项目 loop 是否在运行。
    pub running: bool,
    /// 项目工作区指令是否受信（`projects.trust` 可翻转；缺省 true）。
    pub instructions_trusted: bool,
    /// 附加放行目录（围栏多根，2026-11-19 D 批；canonical 绝对路径）。
    /// 对在跑 loop **不热生效**（围栏在工具注册期烧入 Arc）——重启网关
    /// 或重建项目后生效；未在跑的 loop spawn 时自然读新注册表。
    #[serde(default)]
    pub extra_dirs: Vec<String>,
}

/// nemesisbot 侧项目管理能力的抽象（[`ProjectLoopManager`](动态)）。
/// 全部同步方法——注册表是文件读写，loop 句柄是内存查表。
pub trait ProjectsBridge: Send + Sync {
    /// 列出全部项目（lenient：注册表损坏给空 + warn）。
    fn list(&self) -> Vec<ProjectInfo>;
    /// 创建项目（校验链：路径存在→canonicalize→主 workspace 重叠拒绝→
    /// 上限→写 registry→spawn loop；项目与项目之间目录交叉放行（2026-12-10
    /// 用户裁决，唯一禁令=主工作区）；错误为诚实中文文案，直接回显前端）。
    fn create(&self, name: &str, path: &str) -> Result<ProjectInfo, String>;
    /// 移除项目（只解除分组——不删会话与项目目录内的任何文件）。
    /// 内部：写 registry + stop loop。返回被移除条目（前端提示用）。
    fn remove(&self, project_id: &str) -> Result<ProjectInfo, String>;
    /// 重命名（path 不可改—— 语义）。
    fn rename(&self, project_id: &str, new_name: &str) -> Result<ProjectInfo, String>;
    /// 翻转项目指令信任位（`projects.trust`）。实现方
    /// 写注册表（read-modify-write，损坏 loud 拒绝）+ 热更新在跑 loop
    /// （下一轮 build_messages 生效）；未在跑 = 仅写盘，spawn 时按注册表
    /// 解析起点。
    fn set_trust(&self, project_id: &str, trusted: bool) -> Result<ProjectInfo, String>;
    /// 添加附加放行目录（围栏多根，2026-11-19 D 批；`projects.add_dir`）。
    /// 校验链：绝对路径→存在且为目录→canonical→对主 workspace 任何重叠
    /// 拒绝→与自己已有 extra_dir 去重→上限→写 registry（与任何项目主根/
    /// 附加目录交叉放行，2026-12-10 用户裁决）。
    /// **不热更在跑 loop**（围栏 Arc 注册期烧入——重启网关或重建项目后
    /// 生效，未在跑 loop spawn 时自然读新注册表）。
    fn add_dir(&self, project_id: &str, dir: &str) -> Result<ProjectInfo, String>;
    /// 移除附加放行目录（`projects.remove_dir`；**摘列表不动磁盘**——
    /// 注册不拥有；入参按 canonical 比较匹配）。生效时机同 [`Self::add_dir`]。
    fn remove_dir(&self, project_id: &str, dir: &str) -> Result<ProjectInfo, String>;
    /// 会话归属查询（session_key → project_id）。三态（BUG-20261224-002）：
    /// `Ok(Some)` = 项目绑定；`Ok(None)` = 无绑定（对话组）；`Err` =
    /// sidecar **读不出**（非 NotFound：AV/索引器瞬时句柄等）——读不出 ≠
    /// 无绑定，静默 None 会把项目会话送进对话组/主 loop = 工作区边界
    /// 错位；消费方按各自面契约拒绝/重试/降级。
    fn owner_of(&self, session_key: &str) -> Result<Option<String>, String>;
    /// 项目名下全部会话键（新④ / v3 批次 5：`projects.remove` 显式
    /// `delete_sessions` 的枚举面）。真相源 = sidecar meta 的 `project_id`
    /// 烧入字段（重启后仍成立；内存索引只是缓存投影）。默认空实现 =
    /// bridge 侧测试假件零改动（假件下显式删除面诚实无会话可删）。
    fn sessions_of(&self, _project_id: &str) -> Vec<String> {
        Vec::new()
    }
    /// 项目 loop 句柄（未运行 / 目录消失 = None——调用方诚实报错）。
    fn loop_for_session(&self, project_id: &str) -> Option<Arc<AgentLoop>>;
    /// 项目目录（fs.tree / chat.todo_get 的根切换用；None = 未注册）。
    fn project_path(&self, project_id: &str) -> Option<std::path::PathBuf>;
    /// 不可用项目的展示名（默认 = pid 兜底；真实三级回落——注册表名 →
    /// 会话 sidecar project_path 尾段 → pid——由 nemesisbot
    /// ProjectLoopManager 覆写实现，bridge 侧测试假件零改动）。
    fn display_label(&self, project_id: &str, _session_key: &str) -> String {
        project_id.to_string()
    }
    /// 项目会话绑定（sessions.create 带 project_id）：校验项目存在 +
    /// 目录在 → 烧 sidecar project 字段 + 登记内存索引。
    fn bind_session(&self, session_key: &str, project_id: &str) -> Result<(), String>;
    /// 摘除会话归属（sessions.delete/clear 联动）：摘内存索引 + 清 sidecar
    /// 的 project 字段（title 等保留；sidecar 已随 delete_chat_log 删除时
    /// best-effort no-op）。
    fn forget_session(&self, session_key: &str);
    /// 模型配置热切联动（BUG）：项目 loop 在 gateway 装配期一次
    /// 性 spawn 且模型热切"不在范围"——主 loop 的 models.set_default 换了
    /// provider 后项目 loop 永远停在构建时的 provider（典型：先起网关后配
    /// LLM，项目模式永远 NullProvider「未配置模型」）。实现方用**当前盘上
    /// config** 重走解析并对每个在跑项目 loop 热换 provider（与主 loop 的
    /// runtime swap 同构，不重建 loop、不打断会话）。解析失败 = 保持现状
    /// （绝不把能用的 loop 换成 NullProvider）。default no-op——bridge 侧
    /// 测试假件零改动。
    fn reload_provider_all(&self) {}
    /// 重启全部在跑项目 loop（2026-12-05 档位热生效联动）：项目 loop 是
    /// 常驻实例，不随主 Agent 重启——安全档位切换（`security.level.set`
    /// apply）与人格激活（persona.activate）此前只覆盖主 loop，项目会话
    /// 侧的安全管线/人格停留在装配期旧值。实现方对每个在跑项目 loop 走
    /// stop + spawn 序列（spawn 构造期按盘上 config 重新裁决），显式重启
    /// 不吃 panic 监督熔断计数；注册表无条目的懒装配 loop（board 派发面
    /// `board-{pid}`）仅 stop——随下次派发按新 config 自动重建。返回实际
    /// 重启数量（失败逐项 warn 不中断）。default 0——bridge 侧测试假件
    /// 零改动。
    fn restart_all_loops(&self) -> usize {
        0
    }
    /// 项目镜像 home 域知识库配置路径（知识库项目臂 2026-12-01，
    /// `knowledge.get/set` 项目臂消费）。实现方查镜像记录（kind=project +
    /// project_id 匹配）取 home_path → home 域构建器派生（与装配侧
    /// `AgentLoopSpec::from_project` 同源同点）。None = 镜像记录缺位 /
    /// home 缺席（调用方诚实报错，不静默落主槽——写错配置文件比报错
    /// 更糟）。default None——bridge 侧测试假件零改动。
    fn knowledge_config_path(&self, _project_id: &str) -> Option<std::path::PathBuf> {
        None
    }
}

/// 进程级 bridge 槽。**设计偏差说明**（vs impl plan 原文「OnceLock」）：
/// OnceLock 只能 set 一次， nemesis-web 的 crate 测试需要「未装配诚实报错」
/// 与「装配后各命令臂」两类形态并存（并行测试进程内共享槽）——`RwLock<
/// Option<_>>` 保有完全相同的生产语义（gateway 装配期安装一次、handler
/// 只读）且让测试可以置换。gateway 侧重复安装按 latest-wins（每个 gateway
/// 实例装自己的 manager）。
static PROJECTS_BRIDGE: std::sync::RwLock<Option<Arc<dyn ProjectsBridge>>> =
    std::sync::RwLock::new(None);

/// gateway 装配期安装 bridge（nemesisbot `ProjectLoopManager` 的实现）。
pub fn install_projects_bridge(bridge: Arc<dyn ProjectsBridge>) {
    *PROJECTS_BRIDGE.write().expect("projects bridge lock") = Some(bridge);
}

/// 取当前 bridge（clone Arc 出来，不持锁返回）。
pub fn projects_bridge() -> Option<Arc<dyn ProjectsBridge>> {
    PROJECTS_BRIDGE
        .read()
        .expect("projects bridge lock")
        .clone()
}

fn require_bridge() -> Result<Arc<dyn ProjectsBridge>, String> {
    projects_bridge().ok_or_else(|| {
        "项目管理未装配（projects bridge 未接线，网关需为装配 gateway 模式）".to_string()
    })
}

#[cfg(test)]
pub(crate) fn set_projects_bridge_for_test(bridge: Option<Arc<dyn ProjectsBridge>>) {
    *PROJECTS_BRIDGE.write().expect("projects bridge lock") = bridge;
}

/// bridge 触碰类测试的共享串行锁（进程级槽是共享态——并行测试互相置换
/// 会 flake；同 env-test-race 家族纪律）。只在 tests 里 acquire。
#[cfg(test)]
pub(crate) static BRIDGE_TEST_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

// resolve：这条会话该用哪个 AgentLoop（单一裁决点）

/// 归属解析：agent 会话臂（`agents:{id}:session:{sid}` 形态——纯字符
/// 串解析，与项目臂键空间不相交，故在先）→ 自建 agent 常驻 loop（不存在/
/// 不可会话诚实报错）；项目 bridge 归属命中 → 项目 loop（不可用诚实报错，
/// 与 bus 路由的 send_unroutable_error 同语义）；无归属或 bridge 未装配
/// → 主槽 `AppState.agent_loop`。调用方（chat/tools/approval/question/agent
/// 各 handler）拿到的 Arc 直接替换原先的 `ctx.state.agent_loop.read().clone()`。
pub fn resolve_session_loop(
    ctx: &RequestContext,
    session_key: &str,
) -> Result<Arc<AgentLoop>, String> {
    if let Some(agent_id) = crate::handlers::agents::agent_owner_of(session_key) {
        let bridge = crate::handlers::agents::agents_bridge().ok_or_else(|| {
            "agent 会话面未装配（agents bridge 未接线，网关需为装配 gateway 模式）".to_string()
        })?;
        return bridge.loop_for_agent(&agent_id);
    }
    if let Some(bridge) = projects_bridge() {
        match bridge.owner_of(session_key) {
            Ok(Some(pid)) => {
                return bridge.loop_for_session(&pid).ok_or_else(|| {
                    let name = bridge.display_label(&pid, session_key);
                    format!("项目「{name}」当前不可用（目录缺失或已移除），无法操作该会话")
                });
            }
            Ok(None) => {}
            // BUG-20261224-002：归属读不出 ≠ 无绑定——绝不静默回落主
            // loop（工作区边界错位），诚实拒绝让调用方重试。
            Err(e) => {
                return Err(format!(
                    "项目归属暂不可判（{e}），拒绝回落主工作区——稍后重试"
                ));
            }
        }
    }
    ctx.state
        .agent_loop
        .read()
        .clone()
        .ok_or_else(|| "agent loop not running".to_string())
}

/// 项目会话的 workspace 根切换（fs.tree / fs.complete_path / chat.todo_get
/// 用）：归属命中且项目已注册 → 项目目录；否则 None（保持主 workspace）。
/// 返回 canonical 绝对路径字符串。
pub fn project_root_for_session(session_key: &str) -> Option<String> {
    let bridge = projects_bridge()?;
    let pid = match bridge.owner_of(session_key) {
        Ok(pid) => pid?,
        // BUG-20261224-002：sidecar 读不出 → 展示根降级主 workspace +
        // warn 留痕。fs 根切换是只读展示面（降级不越执行边界——真正
        // 的围栏由 resolve_session_loop 诚实拒绝承担）。
        Err(e) => {
            tracing::warn!("[projects] 归属查询失败，fs 展示根降级主 workspace：{e}");
            return None;
        }
    };
    bridge
        .project_path(&pid)
        .map(|p| p.to_string_lossy().to_string())
}

/// SessionEnd 桥归属解析（BUG-20261212-042）：项目/agents 会话的
/// SessionEnd 钩子必须由归属 loop 自己的 CcHookBridge 触发——每个 loop
/// 的桥带各自的 project_dir（hook 脚本 cwd + CLAUDE_PROJECT_DIR env 契约，
/// `cc_hooks.rs` spawn 点 `current_dir(project_dir)`），统一用主桥会把
/// 项目会话的钩子跑在主工作区。解析失败（归属 loop 不可用/已移除/无桥）
/// 回退主 loop 桥：hooks.json 全实例共享同一份，scope 圈定清除仍正确，
/// 只有 cwd 降级为主工作区（即修复前行为）。None = 全实例无桥。
pub fn resolve_session_cc_bridge(
    ctx: &RequestContext,
    session_key: &str,
) -> Option<std::sync::Arc<nemesis_agent::cc_hooks::CcHookBridge>> {
    let resolved = resolve_session_loop(ctx, session_key).ok();
    resolved.and_then(|al| al.cc_hooks_bridge()).or_else(|| {
        ctx.state
            .agent_loop
            .read()
            .as_ref()
            .and_then(|al| al.cc_hooks_bridge())
    })
}

/// [`resolve_session_cc_bridge`] 的 ctx-free 变体（后台 TTL 清扫用，
/// 无 RequestContext 可拿）：归属命中 → 归属 loop 桥；未命中 / bridge
/// 未装配 / loop 缺席 → None（调用方回落主桥）。
pub fn owned_session_cc_bridge(
    session_key: &str,
) -> Option<std::sync::Arc<nemesis_agent::cc_hooks::CcHookBridge>> {
    if let Some(agent_id) = crate::handlers::agents::agent_owner_of(session_key) {
        return crate::handlers::agents::agents_bridge()
            .and_then(|b| b.loop_for_agent(&agent_id).ok())
            .and_then(|al| al.cc_hooks_bridge());
    }
    let bridge = projects_bridge()?;
    let pid = match bridge.owner_of(session_key) {
        Ok(pid) => pid?,
        // BUG-20261224-002：归属读不出 → None 回落主桥 + warn（与既有
        // 「cwd 降级主工作区」降级面同向；hooks.json 全实例共享，scope
        // 圈定清除仍正确）。
        Err(e) => {
            tracing::warn!("[projects] 归属查询失败，SessionEnd 桥降级主桥：{e}");
            return None;
        }
    };
    bridge.loop_for_session(&pid)?.cc_hooks_bridge()
}

// WSAPI handler（projects.list / create / remove / rename / open_dir）

/// `open_dir` 目标解析：**只允许打开注册表已登记的项目目录**（防任意路径
/// 被诱导打开——打开能力虽然轻，入口也收在已知集合内）。未注册 / 目录已
/// 消失（inactive）都诚实报错。
pub(crate) fn resolve_open_target(
    bridge: &dyn ProjectsBridge,
    project_id: &str,
) -> Result<std::path::PathBuf, String> {
    let path = bridge
        .project_path(project_id)
        .ok_or_else(|| format!("项目不存在: {project_id}"))?;
    if !path.is_dir() {
        let name = bridge
            .list()
            .into_iter()
            .find(|p| p.id == project_id)
            .map(|p| p.name)
            .unwrap_or_else(|| project_id.to_string());
        return Err(format!(
            "项目「{name}」的目录不存在或已移动：{}",
            path.display()
        ));
    }
    Ok(path)
}

// 用系统文件管理器打开目录的动作已收编到 [`crate::handlers::shell_open`]
// （单一归宿：projects / skills / sandbox / board / system / fs 全部消费方
// 同源；Windows 臂 = explorer spawn + AttachThreadInput 激活阶梯前台看门
// ——后台进程 spawn explorer 开窗落后台的根修，2026-11-14）。

pub struct ProjectsHandler;

#[async_trait::async_trait]
impl ModuleHandler for ProjectsHandler {
    fn module_name(&self) -> &str {
        "projects"
    }

    fn commands(&self) -> &'static [&'static str] {
        &[
            "list",
            "create",
            "remove",
            "rename",
            "open_dir",
            "trust",
            "add_dir",
            "remove_dir",
        ]
    }

    async fn handle_cmd(
        &self,
        cmd: &str,
        data: Option<serde_json::Value>,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let bridge = require_bridge()?;
        match cmd {
            "list" => {
                let projects = bridge.list();
                let count = projects.len();
                Ok(Some(
                    serde_json::json!({ "projects": projects, "count": count }),
                ))
            }
            "create" => {
                let data = data.ok_or("missing data")?;
                let name = crate::handlers::get_str(&data, "name")?;
                let path = crate::handlers::get_str(&data, "path")?;
                let info = bridge.create(&name, &path)?;
                Ok(Some(serde_json::json!({ "project": info })))
            }
            "remove" => {
                let data = data.ok_or("missing data")?;
                let project_id = crate::handlers::get_str(&data, "project_id")?;
                // 新④（v3 批次 5）：显式 `delete_sessions` = 移除项目前把
                // 名下全部会话按 sessions.delete 同款级联软删（整树进回收
                // 站，7A 删除/恢复链路）。默认 false = L6++ 原语义原样
                // （只解除分组，不删任何文件）。**先删后会摘注册表**：
                // 项目 loop 还在时 resolve_session_loop 可解析，每个删除
                // 走归属 loop 的 history gate（在飞回合排队/拒绝后才动
                // 文件，与单删臂同闸）；摘除后 loop 停止，gate 无从谈起。
                // 逐会话失败不阻塞移除本体——失败会话留在盘上落灰组（可
                // 人工复查），失败清单进响应。
                let delete_sessions = data
                    .get("delete_sessions")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let mut deleted_sessions = 0usize;
                let mut failed_sessions: Vec<serde_json::Value> = Vec::new();
                if delete_sessions {
                    for session_key in bridge.sessions_of(&project_id) {
                        let session_id = session_key
                            .strip_prefix(nemesis_agent::cc_hooks::WEB_SESSION_KEY_PREFIX)
                            .unwrap_or(&session_key)
                            .to_string();
                        let gate_key = session_key.clone();
                        let outcome = match crate::handlers::projects::resolve_session_loop(
                            ctx,
                            &session_key,
                        ) {
                            Ok(al) => {
                                al.under_history_gate(&gate_key, "删除", || {
                                    crate::handlers::sessions::delete_session_body(
                                        ctx,
                                        &session_id,
                                        &gate_key,
                                        false,
                                        "project",
                                    )
                                })
                                .await
                            }
                            Err(_) => {
                                crate::handlers::sessions::delete_session_body(
                                    ctx,
                                    &session_id,
                                    &session_key,
                                    false,
                                    "project",
                                )
                                .await
                            }
                        };
                        match outcome {
                            Ok(_) => deleted_sessions += 1,
                            Err(e) => failed_sessions.push(serde_json::json!({
                                "session_key": session_key,
                                "error": e,
                            })),
                        }
                    }
                }
                let info = bridge.remove(&project_id)?;
                // 文案与设计档对齐：默认移除只解除分组，不删任何文件；
                // 显式 delete_sessions 时如实报删除账（回收站可恢复）。
                let note = if delete_sessions {
                    if failed_sessions.is_empty() {
                        format!("已解除分组；名下 {deleted_sessions} 个会话已移入回收站（可恢复）")
                    } else {
                        format!(
                            "已解除分组；{deleted_sessions} 个会话移入回收站，{} 个删除失败（留在盘上，人工复查）",
                            failed_sessions.len()
                        )
                    }
                } else {
                    "仅解除分组，未删除会话与项目目录内的任何文件".to_string()
                };
                Ok(Some(serde_json::json!({
                    "removed": info,
                    "note": note,
                    "deleted_sessions": deleted_sessions,
                    "failed_sessions": failed_sessions,
                })))
            }
            "rename" => {
                let data = data.ok_or("missing data")?;
                let project_id = crate::handlers::get_str(&data, "project_id")?;
                let name = crate::handlers::get_str(&data, "name")?;
                let info = bridge.rename(&project_id, &name)?;
                Ok(Some(serde_json::json!({ "project": info })))
            }
            "trust" => {
                let data = data.ok_or("missing data")?;
                let project_id = crate::handlers::get_str(&data, "project_id")?;
                let trusted = crate::handlers::get_opt_bool_loud(&data, "trusted")?
                    .ok_or("missing field: trusted")?;
                let info = bridge.set_trust(&project_id, trusted)?;
                Ok(Some(serde_json::json!({ "project": info })))
            }
            "add_dir" => {
                let data = data.ok_or("missing data")?;
                let project_id = crate::handlers::get_str(&data, "project_id")?;
                let dir = crate::handlers::get_str(&data, "dir")?;
                let info = bridge.add_dir(&project_id, &dir)?;
                Ok(Some(serde_json::json!({
                    "project": info,
                    "note": "已写入注册表；在跑的项目 loop 围栏与模型可见目录清单不热生效——重启网关或重建项目后生效",
                })))
            }
            "remove_dir" => {
                let data = data.ok_or("missing data")?;
                let project_id = crate::handlers::get_str(&data, "project_id")?;
                let dir = crate::handlers::get_str(&data, "dir")?;
                let info = bridge.remove_dir(&project_id, &dir)?;
                // 文案与 remove 项目同语义：摘列表不动磁盘；生效时机明示。
                Ok(Some(serde_json::json!({
                    "project": info,
                    "note": "仅解除放行（摘列表），未删除目录内任何文件；在跑的项目围栏与模型可见目录清单不热生效——重启网关或重建项目后生效",
                })))
            }
            "open_dir" => {
                let data = data.ok_or("missing data")?;
                let project_id = crate::handlers::get_str(&data, "project_id")?;
                let path = resolve_open_target(bridge.as_ref(), &project_id)?;
                crate::handlers::shell_open::open_dir(&path)?;
                Ok(Some(
                    serde_json::json!({ "opened": path.to_string_lossy() }),
                ))
            }
            _ => Err(format!("unknown projects cmd: {cmd}")),
        }
    }
}

// AGT 覆盖率批次：ProjectsBridge 两个默认方法体（display_label
// pid 兜底 + reload_provider_all no-op）——既有 MockBridge 覆写了 display_label，
// 默认体从未执行；本批用不覆写的最小桩直调。豁免（open_dir 弹窗
// 纪律）见 agt_tests 头注。
#[cfg(test)]
mod agt_tests;

//! Tool registration: default tools for the agent loop executor.
//!
//! Provides `register_default_tools()` which creates and returns a HashMap
//! of built-in tools (read_file, write_file, list_dir,
//! edit_file [action=edit/append], delete_file, create_dir, delete_dir,
//! sleep) that can be registered with an `AgentLoopExecutor`.
//! （message 工具不在基线集——register_shared_tools 按总闸注册，
//! 2026-12-07 中途回复接线批。）
//!
//! Also provides additional tools:
//! - Web search (Brave, DuckDuckGo, Perplexity)
//! - Web fetch
//! - Cluster RPC
//! - Spawn (sub-agent management)
//! - Memory tools
//! - Skills tools

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use nemesis_path::paths::canonicalize_for_compare;

use async_trait::async_trait;
use tokio::time::sleep;
use tracing::{debug, info};

use crate::background_registry::{
    BackgroundKillTool, BackgroundOutputTool, BackgroundProcessRegistry, BackgroundStartTool,
    BackgroundSteerTool,
};
use crate::context::RequestContext;
use crate::r#loop::{FileChange, FileChangeKind, McpToolSnapshotEntry, OperationOverride, Tool};
// ===========================================================================
// Basic file/message tools
// ===========================================================================

// ---------------------------------------------------------------------------
// 机械拆分：按工具族分文件。纯代码搬家，行为零变更；
// 各子模块 pub 项经 pub use 保持原 loop_tools:路径不变。
// ---------------------------------------------------------------------------
mod cluster_rpc;
mod context_status;
mod exec;
mod fs;
mod interactive;
mod mcp;
mod memory_skills;
// skill_manage create 面列表可见性形态闸（BUG-20261201-166）。
#[cfg(test)]
mod memory_skills_tests;
mod messaging;
mod misc;
mod read_image;
mod registry;
mod screen_tools;
mod search_code;
mod spawn;
mod web;
mod workflow;

pub use cluster_rpc::*;
pub use context_status::*;
pub use exec::*;
pub(crate) use fs::OUTSIDE_WORKSPACE_DENIAL_MARKER;
pub use fs::*;
pub use interactive::*;
pub use mcp::*;
pub use memory_skills::*;
pub use messaging::*;
pub use misc::*;
pub use read_image::*;
pub use registry::*;
pub use screen_tools::*;
pub use search_code::*;
pub use spawn::*;
pub use web::*;
#[cfg(feature = "workflow")]
pub use workflow::*;

/// : edit_file 失败修复指令 + unified diff 辅助。
pub(crate) mod edit_hint;

/// edit_file 五级模糊替换级联。
pub(crate) mod edit_replacers;

pub mod claude_code_tool;
pub mod cli_delegation;
pub mod codex_tool;
#[cfg(feature = "lsp")]
pub mod lsp_tool;

#[cfg(test)]
mod coverage_boost_tests;
// GitTool 写操作（add/commit/branch_create/checkout/restore/stash）
// 枚举白名单 + push/reset 不可达 + 参数走私拒绝测试。
#[cfg(test)]
mod git_tool_tests;
// web_fetch 重定向循环 + SSRF 逐跳复查测试。
#[cfg(test)]
mod exec_timeout_tests;
// AsyncExecTool 启动确认臂信号终止诚实上报（BUG-20261117-056）：
// wait Ok 臂 code None = 信号终止必须 Err，不得谎报「确认运行中」。
// 裁决纯函数全平台单测；真进程 e2e 用例 unix 门控。
#[cfg(test)]
mod exec_async_signal_tests;
// AsyncExecTool stdio 恒 null 回归（BUG-20261123-002 同族）：旧普通臂
// piped 在「still running」臂 drop Child 关读端——Unix SIGPIPE 杀后台命令。
// unix 门控 e2e 锁「返回后写 stdout 仍存活」；全平台契约 smoke。
#[cfg(test)]
mod exec_async_stdio_tests;
// exec deny 词表接线测试（2026-11-08 激活 tools.exec.* 死键：
// 默认词表/替换语义/全无效回落/execute 拒绝面/异步同源）。
#[cfg(test)]
mod exec_deny_tests;
// 磁盘格式化判定跨层 drift 测试（format 判定语义单一真相源批次：
// 五处检测点同向量同判定——exec deny 词表 / ABAC deny 参考表 /
// is_safe_command ×2 / 命令守卫参照）。
#[cfg(test)]
mod disk_format_drift_tests;
// B48 五形态判定跨层 drift 测试（fork bomb 经典+具名 / dd 块设备 /
// chmod 递归根：四点同判 + Guard 宽口径审批出路分层单列）。
#[cfg(test)]
mod b48_forms_drift_tests;
// exec 段两键热读测试（2026-11-20 C4 热生效语义）：path 缺席=构造期
// 旧行为 / mtime 现读 / 读坏保持上次值 / 装配臂同源语义 / execute 端到端。
#[cfg(test)]
mod exec_hot_read_tests;
// env 槽硬校验回归（BUG-20261116-025）：空键/含 `=` 键/含 NUL 键值
// 诚实 Err（std Command::env panic 面前置拦截），execute 面红证锁。
#[cfg(test)]
mod exec_env_slot_tests;
// exec 执行中输出流 tee（2026-11-08）：返回值路径不变 + EOF flush +
// 窗丢头保尾 + 节流 + hook 装配 e2e + exec_output_tx 广播接线。
#[cfg(test)]
mod exec_stream_tee_tests;
// 受限文件捕获读回读侧内存闸（BUG-20261126-102）：超帽 seek 尾读丢头保尾
// + 标记单一真相源；帽内原语义 + 双流接线 + 清理语义回归。
#[cfg(test)]
mod exec_capture_read_cap_tests;
#[cfg(test)]
mod loop_tools_extra_tests;
#[cfg(test)]
mod skill_manage_tests;
// install_skill 工具漏斗接线回归（lockfile/origin
// 记账凭证 + 门晚填槽时序 + slug/exists/force 语义）。
#[cfg(test)]
mod install_skill_funnel_tests;
// CronTool schema↔impl 一致性回归：schema 形态调用是
// 一等公民，死参（command/deliver）不再声明，schedule 字符串仅作回退。
#[cfg(test)]
mod cron_tool_tests;
// 工具 schema↔impl 契约一致性回归（BUG-20261211-021：死参不声明 + 消费面
// 参数必声明，跨工具钉住）。
#[cfg(test)]
mod schema_contract_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod web_fetch_tests;
// BUG-20261115-009 回归锁：带凭据 search client 的跨源重定向终停行为级测试。
#[cfg(test)]
mod web_search_redirect_tests;
// BUG-20261122-018 回归锁：percent_decode/url_decode_query_param multibyte
// UTF-8 整体重组（逐字节 as char Latin-1 映射 → uddg 解包非 ASCII 乱码）。
#[cfg(test)]
mod web_decode_utf8_tests;
// BUG-20261122-016 回归锁：web_search 生产实现响应状态闸（非 2xx 报错而非
// 静默零结果——Brave serde(default) 空成功 / DDG 验证码页零命中假无结果）。
#[cfg(test)]
mod web_search_status_gate_tests;
// search_code glob 过滤回归（BUG-20261117-050）：fnmatch 子集（`*`/`?`）
// 修复中间星号 glob（test_*.rs）静默失配 → 裸「No matches」假阴性。
#[cfg(test)]
mod search_code_glob_tests;
// read_image 超限降采样产物目录锚定回归（BUG-20261217-034）：产物走会话
// 资产区（会话 home uploads → 全局 uploads 回落），不得从边界根派生——
// 项目 loop 边界根 = 用户项目目录，落进去 = 污染工作树 + TTL 清扫不覆盖。
#[cfg(test)]
mod read_image_uploads_tests;
// grep 显式 path 工作区边界回归（BUG-20261117-067）：读族 fence 同源。
#[cfg(test)]
mod search_code_boundary_tests;

// 独立测试文件挂载（声明式，无内联测试）。
#[cfg(test)]
mod s9_tests;
#[cfg(test)]
mod s9c_tests;
// 独立测试文件挂载（声明式，无内联测试）。
#[cfg(test)]
mod s9d_tests;
// WorkspaceBoundary 校验矩阵 + write/edit/append 带界形态
// + register_shared_tools 注入接线测试。
#[cfg(test)]
mod workspace_boundary_tests;
// editor 开关（Full Access）× exec 族围栏接线：四处围栏
// （exec/run_script/exec_async/background_start）闸开/闸关/闸缺席矩阵
// + resolve_cwd 闸矩阵 + registry 分发行为化继承。
#[cfg(test)]
mod exec_editor_gate_tests;
// exec 族三工具 cwd 围栏/锚定基准分裂回归（BUG-20261205-060）：相对
// cwd 实际落 workspace 内（marker/proof 效果面断言）+ 界外恒拒绝。
#[cfg(test)]
mod exec_cwd_base_tests;
// exec 族 cwd 围栏统一升格（2026-12-23 统一围栏）：allows_cwd 判定矩阵
// + resolve_cwd 多根矩阵 + 六工具扩展目录行为化端到端 + registry 自检
// （凡带目录参数的注册工具必过围栏——「栅栏函数在每扇门前面」表面锁）。
#[cfg(test)]
mod cwd_fence_tests;
// ReadFileTool 读侧内存闸（20MB 帽）——超帽拒绝（含 offset/limit 分段）
// / 帽内行为不变 / 分段切片回归。
#[cfg(test)]
mod fs_read_cap_tests;
// list_dir 组装帽（BUG-20261212-088）：超条目帽截断 + 尾注记 +
// 帽内行为不变。
#[cfg(test)]
mod fs_list_cap_tests;
// todowrite 全量提交语义 + 原子落盘 + TodoUpdated 广播 +
// 安全管线放行 + tier 供给测试。
#[cfg(test)]
mod todowrite_tests;

// run_checks 生态探测/命令映射/统计解析/失败聚焦纯函数层 +
// 真实 cargo fixture 端到端（成功 build / 故意编译失败回灌 error 聚焦 + 存档）。
#[cfg(test)]
mod run_checks_tests;

// question 工具——注册门控（有 broker 才注册）/ args 校验
// / 回灌格式（选中项 / 超时按最佳判断继续）/ 槽未装配诚实报错 / id 自增。
#[cfg(test)]
mod question_tool_tests;

// session_context_status 工具（B77）——注册门控（槽 Some 才注册）/
// 槽未接线诚实报错 / 闭包读数回灌与 session_key 透传 / 只读平行安全面。
#[cfg(test)]
mod context_status_tests;

// present_plan 计划审批——注册门控 / schema /
// 批准翻转 build+事件 / 驳回与超时落 verdict / 无 broker 诚实报错 /
// build 模式拒绝 / plan 必填。
#[cfg(test)]
mod present_plan_tests;

// present_files 交付物登记——注册门控 / schema /
// 解析（title 缺省文件名）/ 存在性 all-or-nothing / 相对路径锚定工作区 /
// session_key 分桶 / 重复登记去重 / 校验路径。
#[cfg(test)]
mod present_files_tests;

// multiedit 批量编辑——args 解析 / 原子性（一败全不落盘）
// / 同文件累积 / 级联与 replace_all / preview_all 多文件预检 / 边界拦截。
#[cfg(test)]
mod multiedit_tests;

// （R3123 / BUG-20261127-039）写族工具 preview kind 的路径解析同源回归：
// write_file / edit_file(append) 的存在性判定经边界解析（相对路径不再
// 对照进程 CWD 误报 Create → checkpoint 基线漏捕 → rewind 整删）+
// checkpoint 级还原闭环锁。
#[cfg(test)]
mod fs_preview_kind_tests;

// read_file 二进制/PDF 分支——非 UTF-8 按 magic byte 分类
// 诚实摘要（png vision 提示 / pdf 诚实说明 / exe·无 magic 报字节数），
// 文本路径字节不变。
#[cfg(test)]
mod read_binary_tests;

// Wave4 覆盖率补充批次：exec 判定原语 / magic 分派 / run_one_stage /
// run_checks 解析助手 / WebSearch 无 key 早退（零网络）。
#[cfg(test)]
mod cov_more_tests;

// Wave6B 覆盖率收尾批次：checks_commands 全生态 / Default 实现 / 空 ctx 回退
// / 级联两臂 / 文件锁错误注入 / SkillManage 审批 Err+JoinError / 工作流创建
// 决策表 / register_shared_tools 各注册臂。
#[cfg(all(test, feature = "lsp"))]
mod cov_wave6_tests;

// mcp_discover 超时 LLM 输入面硬上界——缺省/显式 0 落 15s 旧行为
// / 常规值透传 / 巨值 clamp 600（挂死 agent loop 注入面回归锁）。
#[cfg(test)]
mod mcp_discover_timeout_tests;

// BUG-20261202-024：discovery 失败面渲染回归（失败节先行 / 部分失败只列
// 失败条目 / 零失败无失败节）。
#[cfg(test)]
mod mcp_discover_failure_tests;

// 知识库重定向接线（天工系统，2026-12-02「以知识库为主」）——
// resolve_tool_path_with_redirect 纯函数（None 恒等/多 pair 分发/幂等/
// 深层嵌套/三件套读镜像优先写恒镜像/普通文件读本地优先写恒本地/围栏
// 两臂）+ 四工具端到端（write 落镜像零新增/read 读镜像/edit 改镜像/
// multiedit 双 pair 单调用/knowledge=None 旁路零回归/热生效）。
#[cfg(test)]
mod knowledge_redirect_tests;

// BUG-20261204-038：围栏 restrict 返回已解析形态（S24 同款收编活路径），
// 消除「校验形态 ≠ IO 打开形态」表示漂移。
#[cfg(test)]
mod fs_boundary_return_tests;

//! plugin-gouchen — 勾陈大帝系统 C-ABI 插件本体。
//!
//! 通用 Native Plugin ABI 契约生产消费者：**P0.7 基建通用化 Batch 3 起
//! 经纯轨装载**（目录扫描自动发现——`plugin_gouchen.dll` 库文件身份 +
//! `np_plugin_name` 自报 + 文件名一致性闸；开关键 `plugin_gouchen` 缺席 +
//! 签名 Valid = 缺省装载，签名锚定缺省纪律），工具面经通用工具桥注册为
//! `gouchen_<裸名>`。
//!
//! # 能力面
//!
//! - **工具面**：单工具 `action`（宿主注册 `gouchen_action`；sync/write
//!   ——一切数据面经入参 `action` 子动作分发，2026-12-06 拍板的单工具
//!   纪律，能力生长走 action 枚举不走工具数量。P1 八子动作：status +
//!   scan_start/scan_status/scan_cancel + issue_list/issue_get/
//!   issue_feedback/issue_rejudge；写类子动作在场 → operation_type 诚实
//!   升 write）；
//! - **UI 面**：`np_ui_manifest` / `np_ui_resource` 双导出——**GCUI 勾陈
//!   UI 框架**（单 DLL 零外部文件，资源编译期内嵌 `ui/` 目录）：15 分区
//!   （home/overview + WEB 方向组四枚 + 防守独立组八项 + settings，P1 批
//!   次 D 版面；灰置分区框架内占位说明）+ 桥接引导四步自证链（npui-ready
//!   票据握手 → 一次性票据兑换作用域凭据 → WS 作用域会话 plugins.native
//!   直调 → 每插件 SSE 事件流）。宿主 PluginUiShell 只照清单画导航 + 按
//!   分区拉起 iframe（hash 路由），页面内机制完全本框架自治；工具直调的
//!   安全闸（作用域/信任阶梯/安全 8 层/审批/estop）全在宿主框架后端，
//!   页面不自持权限。
//!
//! # 自读配置纪律（裁决 c）
//!
//! host 只经 vtable `get_plugin_owned_config_dir` 给目录
//! （`workspace/config/plugins/gouchen/`），配置本体插件自读：
//! `<dir>/config.json` 缺席 = 默认档；**存在但损坏（非对象 JSON）=
//! fail-closed 拒载**（np_init 返回非 0，宿主侧装载失败日志可见）——
//! 不静默落默认，坏配置必须被人看见。
//!
//! # 同步-only 工具面（v1）
//!
//! v1 无异步长任务工具 → `np_job_poll`/`np_job_cancel` **不导出**（契约
//! 允许：工具面 5 符号可选，装载器仅对声明 async 的清单要求 job 符号）。
//! P1 引入长任务（扫描/巡检类）时随工具一并补导出。
//!
//! # estop 语义（通知即移交责任）
//!
//! `np_emergency_stop` 置位后：新工具执行诚实拒绝（结构化错误明说冻结
//! 中）；宿主不做兜底强杀——停不住是插件侧缺陷。解除即恢复。
//!
//! # FFI 纪律
//!
//! - 每个导出体 `catch_unwind`——panic 在插件侧转结构化返回值，不跨 FFI
//!   边界（跨界 = 进程 abort，宿主拦不住）；
//! - vtable np_init 时 deref-copy + Box::leak（传入指针只在调用期有效；
//!   Library 永不 unload）；
//! - 插件返回的 `*mut c_char` 全部经 `np_free_string` 归还（谁分配谁释放）。
//!
//! # 契约副本纪律
//!
//! `native_plugin.rs`（+测试模块）逐字节副本、`host_services.rs` 结构定义
//! 副本，drift 测试钉死与宿主真相源同步——漂移即 ABI/语义分叉。

#[cfg(test)]
mod drift_tests;
mod engine;
mod host_services;
mod http_client; // HTTP 请求执行面（批次 C——入口探活/请求编辑器重发；ureq rustls）
mod judge; // LLM 研判——提示词/解析/强信号直出/宿主调用包装（P1 批次 C）
mod model; // 数据模型 + 档案/议题/研判/缓存实体（P1 批次一）
#[allow(dead_code)]
mod native_plugin; // 契约副本（与 crates/nemesis-plugin/src/native_plugin.rs 逐字节相等，drift 测试钉死）
mod profile; // 赛制档案 schema v1（P1 批次一）
mod rules; // 检测规则三层合并 + 反馈增量（P1 批次一）
mod store; // 数据树落盘（议题/扫描/研判/缓存/用量，P1 批次二）
#[cfg(test)]
mod testutil;
mod timeutil; // 自造时间处理（零 chrono 依赖纪律）
#[cfg(test)]
mod tool_tests; // 工具臂层集成测试（dispatch_tool 全链，批次 D）
#[cfg(test)]
mod ui_tests;
mod vault; // 宿主 vault secret_get 消费（批次 D——提交通道凭据）

use host_services::HostServices;
use native_plugin::{NP_ERR_INTERNAL, NP_ERR_INVALID_ARG, NP_OK};
use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

/// 插件名（get_plugin_owned_config_dir 入参）——纯名段；自有配置目录 =
/// `workspace/config/plugins/gouchen/`。
const PLUGIN_NAME: &str = "gouchen";

// ---------------------------------------------------------------------------
// 插件状态（np_init 后进程生命周期存活）
// ---------------------------------------------------------------------------

struct PluginState {
    /// 扫描研判引擎（np_init 装配；host vtable 副本由引擎持有——契约
    /// 语义 deref-copy + Box::leak：传入指针只在调用期有效，插件持自己的
    /// 副本，Library 永不 unload 所以 'static 安全）。
    engine: Arc<engine::Engine>,
    /// 急停冻结旗标（np_emergency_stop 置/清）——**与引擎共享同一 Arc**
    /// （引擎扫描闸/研判停车轮询消费同一真相源：一次置位同时冻结工具面
    /// 与引擎面）。
    emergency: Arc<AtomicBool>,
    /// np_start 时刻（运行时长投影；None = 未 start）。
    started_at: parking_lot::Mutex<Option<Instant>>,
    /// 自有配置目录（np_init 时经 vtable 解析；None = host 未接线——运行
    /// 态诚实投影，配置面降级为默认档）。
    config_dir: Option<String>,
    /// 插件数据目录（np_init 时经 vtable 解析；None = host 未接线——引擎
    /// 动作面诚实报错不炸装载）。
    data_dir: Option<String>,
    /// 自读 config.json 的字节数（0 = 缺席/未接线，默认档生效）。
    own_config_bytes: usize,
    /// np_init 收到的装载配置 JSON（roster 层入参；存档投影字节数）。
    init_config: parking_lot::Mutex<String>,
}

static STATE: OnceLock<PluginState> = OnceLock::new();

/// 状态访问（np_init 之前被调 = None，导出诚实失败）。
fn state() -> Option<&'static PluginState> {
    STATE.get()
}

// ---------------------------------------------------------------------------
// 遏制纪律 + 字符串所有权辅助
// ---------------------------------------------------------------------------

/// 指针返回型导出的统一遏制壳：panic → NULL（FFI 级失败，宿主侧报结构化
/// 错误——工具桥 `plugin_ptr_call` 消费）。
fn guard_ptr<F: FnOnce() -> *mut c_char>(f: F) -> *mut c_char {
    std::panic::catch_unwind(AssertUnwindSafe(f)).unwrap_or(std::ptr::null_mut())
}

/// 整数返回型导出的统一遏制壳：panic → NP_ERR_INTERNAL。
fn guard_code<F: FnOnce() -> c_int>(f: F) -> c_int {
    std::panic::catch_unwind(AssertUnwindSafe(f)).unwrap_or(NP_ERR_INTERNAL)
}

/// 分配插件侧返回字符串（CString::into_raw；宿主 np_free_string 归还）。
/// 内嵌 NUL = NULL（FFI 级失败——JSON 载荷不含 NUL，纯防御）。
fn alloc_json(payload: &str) -> *mut c_char {
    match CString::new(payload) {
        Ok(c) => c.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

/// 读宿主传入的 C 字符串（调用期有效，不接管所有权）。
unsafe fn read_c(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    Some(
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned(),
    )
}

// ---------------------------------------------------------------------------
// 工具实现（纯 Rust 面——导出壳调这里）
// ---------------------------------------------------------------------------

/// 工具声明清单（JSON 数组；宿主侧 parse_tools_list 解析校验）。
/// **单工具纪律（2026-12-06 拍板）**：插件只导出一个工具（裸名 `action`，
/// 宿主注册 `gouchen_action`），一切数据面经入参 `action` 子动作分发——
/// 工具族面恒一维，能力生长走 action 枚举不走工具数量。
/// P1 批次 D：八子动作（status + 七工具臂）；写类子动作在场 →
/// `operation_type` 升 **write**（诚实声明——页面写类子动作首次弹审批卡、
/// pattern 记忆降噪；扫描/研判是宿主进程内的只读分析 + 结论落插件数据树，
/// 不碰宿主工作区）。参数全部句柄化：无自由载荷文本槽。
/// v1 同步-only：清单里零 async 工具 → job 符号不导出（见模块 doc）。
const TOOLS_LIST_JSON: &str = r#"[
  {
    "name": "action",
    "description": "勾陈统一行动入口（单一工具按子动作分发：status=运行态查询；scan_start=发起扫描（回 scan_id）；scan_status=查进度；scan_cancel=取消扫描；issue_list=议题清单；issue_get=议题详情；issue_feedback=反馈三值（可批量）；issue_rejudge=缓存重研判；target_list=目标花名册；target_add=接入远端目标；target_disable=禁用目标；target_enable=启用目标；target_remove=移除目标（软删）；target_select=选定当前目标；dataset_status=数据集状态与赛后边界；dataset_init=开赛初始化（归档旧树重建）；dataset_archive=赛后归档；dataset_clear=归档区清场；recon_run=结构侦察产快照；recon_list=快照清单；recon_get=快照详情；recon_diff=快照结构比对；recon_tables=侦察数据面直读；probe_run=服务面探测（TCP 三态+banner）；probe_get=探测报告；entry_add=接入入口/后门（探活绑定指纹）；entry_list=入口清单；entry_get=入口详情全量；entry_update=编辑入口；entry_probe=入口探活；entry_send=重发编辑器；entry_note=入口注记/认领；entry_delete=删除入口；entry_exec=入口单发执行（marker 切输出）；act_list=动作清单；act_get=动作详情；act_run=动作执行（占位符+expect 判定）；act_runs=动作史清单；act_run_get=动作史详情；pipe_list=契约清单；pipe_get=契约详情；pipe_save=契约保存；pipe_run=契约扇出执行；pipe_runs=实例清单；pipe_run_get=实例详情；pipe_cancel=取消实例；plan_save=计划提案；plan_approve=计划批准；plan_revoke=计划撤销；plan_list=计划清单；schedule_save=调度草稿；schedule_enable=调度启用；schedule_disable=调度禁用；schedule_remove=调度移除；schedule_list=调度清单+调度器态；schedule_get=调度详情；schedule_run_now=手动立即发车；capture_add=缴获入库（base64 ≤256KB）；capture_list=缴获清单；capture_confirm=缴获确认转入口；flag_add=得分物登记（去重）；flag_list=得分物台账；flag_submit=提交计分平台（回执预览随单返回）；flag_backfill=人工回填平台裁定；channel_get=提交通道读取；channel_set=通道配置；channel_test=试提交自检；rule_test=规则试跑；rule_stats=规则调优统计；payload_add=载荷入库（obf 掩护非加密；同 id 覆盖）；payload_list=载荷清单；payload_remove=载荷移除；payload_serve=载荷分发启停；payload_status=分发状态（实际口/token/窗口）；script_run=本地脚本执行；intel_add=情报入库；intel_list=情报清单；intel_search=情报检索；intel_match=指纹匹配；intel_remove=情报移除；lang_list=后门语言包清单；bd_site_eval=落点机械评估；bd_deploy=后门部署（写入+探活回读）；capture_leverage=缴获利用候选；diag_run=失败流水线诊断巡检；recap_run=赛后复盘；dossier_export=战报导出（自包含目录）；event_list=关键事件账本回读（type 前缀过滤+before_seq 游标分页，最新优先）；cs_listen=回连监听启停（欲态真相源重启恢复；启用臂同步接管回实际在位口）；cs_status=回连监听状态（在位口/token/会话/拒绝诊断）；cs_list=在册回连会话清单；cs_wait=等新会话回连（入册序判新；超时不猜成功）；cs_exec=会话内单发执行（GC1 帧；session_id 缺席=唯一在册；断链出册）；cs_kill=断开会话；cs_render=回连执行件渲染（产出文本供自定义投送）；cs_launch=回连执行件投放（url=http-drop 上传投送+触发；entry_id+path=exec-drop 写入+脱管拉起）)",
    "parameters": {
      "type": "object",
      "properties": {
        "action": {
          "type": "string",
          "description": "子动作名",
          "enum": ["status", "scan_start", "scan_status", "scan_cancel", "issue_list", "issue_get", "issue_feedback", "issue_rejudge", "target_list", "target_add", "target_disable", "target_enable", "target_remove", "target_select", "dataset_status", "dataset_init", "dataset_archive", "dataset_clear", "recon_run", "recon_list", "recon_get", "recon_diff", "recon_tables", "probe_run", "probe_get", "entry_add", "entry_list", "entry_get", "entry_update", "entry_probe", "entry_send", "entry_note", "entry_delete", "entry_exec", "act_list", "act_get", "act_run", "act_runs", "act_run_get", "pipe_list", "pipe_get", "pipe_save", "pipe_run", "pipe_runs", "pipe_run_get", "pipe_cancel", "plan_save", "plan_approve", "plan_revoke", "plan_list", "schedule_save", "schedule_enable", "schedule_disable", "schedule_remove", "schedule_list", "schedule_get", "schedule_run_now", "capture_add", "capture_list", "capture_confirm", "flag_add", "flag_list", "flag_submit", "flag_backfill", "channel_get", "channel_set", "channel_test", "rule_test", "rule_stats", "payload_add", "payload_list", "payload_remove", "payload_serve", "payload_status", "script_run", "intel_add", "intel_list", "intel_search", "intel_match", "intel_remove", "lang_list", "bd_site_eval", "bd_deploy", "capture_leverage", "diag_run", "recap_run", "dossier_export", "event_list", "cs_listen", "cs_status", "cs_list", "cs_wait", "cs_exec", "cs_kill", "cs_render", "cs_launch"]
        },
        "profile_id": {
          "type": "string",
          "description": "scan_start 可选：赛制档案 id（缺省=默认解析）"
        },
        "scan_id": {
          "type": "string",
          "description": "scan_status/scan_cancel 必填：扫描运行 id"
        },
        "issue_id": {
          "type": "string",
          "description": "issue_get/issue_rejudge 必填；issue_feedback 可选（与 issue_ids 二选一）"
        },
        "issue_ids": {
          "type": "array",
          "items": {"type": "string"},
          "description": "issue_feedback 可选：批量议题 id（与 issue_id 二选一）"
        },
        "feedback": {
          "type": "string",
          "description": "issue_feedback 必填：false_positive / whitelist / miss_judged",
          "enum": ["false_positive", "whitelist", "miss_judged"]
        },
        "note": {
          "type": "string",
          "description": "issue_feedback 可选：反馈注记（落规则增量文件）；entry_note 可选：入口注记（追加史，≤200 字符）；payload_add/intel_add 可选：注记；flag_backfill 可选：回填注记（≤256 字符，缺席保留原注记）"
        },
        "status": {
          "type": "string",
          "description": "issue_list 可选：按议题状态过滤（pending/analyzed/whitelisted）"
        },
        "layer": {
          "type": "string",
          "description": "issue_list 可选：按命中层别过滤（strong/obfuscation）"
        },
        "offset": {
          "type": "integer",
          "description": "issue_list 可选：分页起点（默认 0）"
        },
        "limit": {
          "type": "integer",
          "description": "issue_list/event_list 可选：分页大小（默认 50；issue_list 帽 500、event_list 帽 200）"
        },
        "target_id": {
          "type": "string",
          "description": "target_select/target_disable/target_enable/target_remove 必填；issue_list/probe_run/probe_get/entry_add/entry_list/capture_add/capture_list 可选（缺省=当前目标；本机目标 probe 拒）"
        },
        "name": {
          "type": "string",
          "description": "target_add 必填：目标名称（非空，≤64 字符，花名册内不重名）"
        },
        "host": {
          "type": "string",
          "description": "target_add 必填：目标地址（host:port 或 URL 基，非空 ≤256 字符）"
        },
        "label": {
          "type": "string",
          "description": "dataset_init 可选：赛季标签（去首尾空白，空=未命名，≤64 字符；归档史与展示）"
        },
        "end_ms": {
          "type": "integer",
          "description": "dataset_init 可选：比赛结束边界毫秒（正整数 unix 毫秒，0 拒绝；过后调度类动作自动停）"
        },
        "keep": {
          "type": "integer",
          "description": "dataset_clear 可选：保留归档代数（缺省=数据集配置默认 3；0=全清）"
        },
        "recon_id": {
          "type": "string",
          "description": "recon_get/recon_diff 必填：侦察快照 id；bd_site_eval 可选（缺省=最新快照）"
        },
        "baseline_id": {
          "type": "string",
          "description": "recon_diff 必填：对照基线快照 id"
        },
        "ports": {
          "type": "array",
          "items": {"type": "integer"},
          "description": "probe_run 可选：显式端口集（缺省=端口族表缺省族；空数组拒绝）"
        },
        "entry_id": {
          "type": "string",
          "description": "entry_get/entry_update/entry_probe/entry_note/entry_delete/entry_exec 必填；entry_send 可选（缺省场从入口字段预填）；act_run 可选（exec 步必填）"
        },
        "kind": {
          "type": "string",
          "description": "entry_add 必填（entry/backdoor）；entry_list/capture_confirm 可选过滤或指定；capture_add 必填（file/response/terminal）"
        },
        "title": {
          "type": "string",
          "description": "entry_add 必填（≤128 字符）；entry_update/capture_confirm 可选（capture_confirm 缺省=缴获名）"
        },
        "url": {
          "type": "string",
          "description": "entry_add/entry_update 可选必填场（http(s) 形态 ≤512 字符）；capture_confirm/entry_send 必填（entry_send 无 entry_id 预填时）；channel_set 可选（提交端点，空=清除配置；可带 {flag}/{target}/{token} 占位符）；capture_leverage 可选（站点基址注入利用候选提示词，空=跳过）"
        },
        "method": {
          "type": "string",
          "description": "entry_add/entry_update/capture_confirm/entry_send 可选（缺省 GET；大写归一，非法形态诚实拒）；channel_set 可选（缺省 POST）"
        },
        "headers": {
          "type": "object",
          "additionalProperties": {"type": "string"},
          "description": "entry_add/entry_update/capture_confirm/entry_send/channel_set 可选：HTTP 头键值对（值字符串，≤16 键）"
        },
        "body": {
          "type": "string",
          "description": "entry_add/entry_update/capture_confirm/entry_send 可选：请求体模板（入口臂存为 body_template；编辑器臂为必发体）；channel_set 可选：提交体模板（{flag}/{target}/{token} 占位符；与 url 至少一处带 {flag}；≤1024 字符）"
        },
        "trigger_template": {
          "type": "string",
          "description": "entry_add/entry_update/capture_confirm 可选：触发模板（如唤醒后门的一句话）"
        },
        "exec": {
          "type": "object",
          "description": "entry_add 可选；entry_update 三态（缺席=不动/null=清除/对象=设置）：执行通道声明 {param, place: query|body|header, encode: raw|base64, out_prefix?, out_suffix?}——out_prefix/out_suffix 成对声明（输出切取 marker）"
        },
        "cmd": {
          "type": "string",
          "description": "entry_exec 必填：要执行的命令（≤8192 字符）；act_run/pipe_run 可选：exec 步 {cmd} 占位符的命令值；cs_exec 必填：会话内单发命令（≤512 字符单行——多命令用 && / ; 串接）"
        },
        "cookies": {
          "type": "object",
          "additionalProperties": {"type": "string"},
          "description": "entry_exec 可选：Cookie 键值对（UI 终端会话连续性回传面）"
        },
        "action_id": {
          "type": "string",
          "description": "act_get/act_run 必填：动作 id（裸名词表 [a-z0-9_-]）"
        },
        "run_id": {
          "type": "string",
          "description": "act_run_get/pipe_run_get/pipe_cancel/diag_run 必填：运行记录 id（act_=动作史，pipe_=流水线实例）"
        },
        "pipe_id": {
          "type": "string",
          "description": "pipe_get/pipe_run 必填：契约 id（裸名词表 [a-z0-9_-]）"
        },
        "pipe": {
          "type": "object",
          "description": "pipe_save 必填：契约 JSON 全量 {schema_version, pipe_id, title, risk, note?, vars?, steps: [{step_id, title, kind: exec|request|script|harvest, args, expect?, on_fail?, degrade?}]}——保存即校验，非法拒存"
        },
        "target_ids": {
          "type": "array",
          "items": {"type": "string"},
          "description": "pipe_run 必填（与 target_id 二选一）：扇出目标清单（≤16；entry_ids 平行表时长度必须一致）"
        },
        "entry_ids": {
          "type": "array",
          "items": {"type": "string"},
          "description": "pipe_run 可选：与 target_ids 一一对应的入口平行表（与 entry_id 二选一——契约含 exec 步时必填其一）"
        },
        "vars": {
          "type": "object",
          "additionalProperties": {"type": "string"},
          "description": "act_run/pipe_run 可选：占位符变量表（模板自定义变量如 {user}/{pass}；target/entry_id/flag_dir/round/cmd 锚点解析值后盖调用方）"
        },
        "allow_takeover": {
          "type": "boolean",
          "description": "pipe_run 可选：AI 代班臂运行期授权（缺省 false=代班臂未过闸即停步告警永不接管；true=操作员当场批——契约另须带 takeover_ack 确认标记，两闸独立；调度自动发车走挂靠已批计划预授权）"
        },
        "claim": {
          "type": "boolean",
          "description": "entry_note 可选：认领入口（单向；true=已认领）"
        },
        "capture_id": {
          "type": "string",
          "description": "capture_confirm/capture_leverage 必填：缴获 id"
        },
        "content_b64": {
          "type": "string",
          "description": "capture_add 必填：缴获内容 base64（解码后 ≤256KB 且非空）；payload_add 必填：载荷内容 base64（解码后 ≤1MB 且非空）"
        },
        "obf": {
          "type": "string",
          "description": "payload_add 可选：混淆形态 none|b64|xor（缺省 none=现状兼容）。流量形态掩护非加密——入库即混淆，blob 与 sha256 均为混淆后字节；xor 必须搭配 obf_key（16..=64 字符，留操作机本地清单）；b64/none 给 obf_key=诚实忽略"
        },
        "obf_key": {
          "type": "string",
          "description": "payload_add 可选：xor 循环密钥（16..=64 字符）；仅 obf=xor 消费，其余形态诚实忽略"
        },
        "source": {
          "type": "string",
          "description": "capture_add 可选：缴获来源 tool/manual（缺省 tool）"
        },
        "content": {
          "type": "string",
          "description": "flag_add 必填：得分物内容短串（≤256 字符；同目标同内容去重）"
        },
        "flag_ids": {
          "type": "array",
          "items": {"type": "string"},
          "description": "flag_submit 可选：批量得分物 id（缺席=当前目标全部可提交条目）"
        },
        "flag_id": {
          "type": "string",
          "description": "flag_backfill 必填：得分物 id（单条回填）"
        },
        "state": {
          "type": "string",
          "description": "flag_backfill 必填：回填台账状态（pending=拨回可重提 / submitted / accepted=平台收分 / rejected / failed）",
          "enum": ["pending", "submitted", "accepted", "rejected", "failed"]
        },
        "round": {
          "type": "string",
          "description": "flag_add 可选：比赛轮次标记（≤32 字符）"
        },
        "vault_alias": {
          "type": "string",
          "description": "channel_set 可选：vault 凭据别名（强制 plugin/plugin_gouchen/ 前缀；空=无凭据）"
        },
        "timeout_secs": {
          "type": "integer",
          "description": "channel_set 可选：提交超时秒（0=缺省 15；帽 60）；entry_exec/act_run/pipe_run 可选：单请求总超时秒（缺省 15，1..=60）；script_run 可选：脚本墙钟预算秒（缺省 30）；bd_deploy 可选：写入+探活单请求超时秒（缺省 15，1..=60）；cs_exec 可选：单命令超时秒（缺省 15，1..=120）；cs_launch exec-drop 可选：写入/探活/拉起单请求超时秒（缺省 15，1..=60）"
        },
        "selfcheck_submit": {
          "type": "boolean",
          "description": "channel_set 可选：配置保存后立即试提交自检（true=自检）"
        },
        "rules_json": {
          "type": "string",
          "description": "rule_test 可选：规则文件草案 JSON（缺席=当前合并集生效面）"
        },
        "sample": {
          "type": "string",
          "description": "rule_test 必填：试跑样本文本（过规则集报命中，不落议题）"
        },
        "rule_id": {
          "type": "string",
          "description": "rule_stats 可选：按规则 id 过滤（缺席=全部规则账面）"
        },
        "plan": {
          "type": "object",
          "description": "plan_save 必填：计划 JSON {plan_id?, title, note?, cover: [sched_id...]}——plan_id 缺席自动生成；修订=新计划重新批准（已批凭证不可原地改写）"
        },
        "plan_id": {
          "type": "string",
          "description": "plan_approve/plan_revoke 必填：计划 id"
        },
        "operator": {
          "type": "string",
          "description": "plan_approve 必填：批准留痕署名（免审凭证可追责）"
        },
        "reason": {
          "type": "string",
          "description": "plan_revoke 必填：撤销理由（留痕可追溯）"
        },
        "schedule": {
          "type": "object",
          "description": "schedule_save 必填：调度 JSON {sched_id, title, kind: round_anchored|interval|event_reset, plan_id, pipe_id, target_ids(≤16), entry_ids?, entry_id?, cmd?, timeout_secs?, vars?, round_offset_secs?|interval_secs?(30..86400)|cooldown_secs?}——enabled 省略恒 false（启用走 schedule_enable 过计划闸）"
        },
        "sched_id": {
          "type": "string",
          "description": "schedule_get/schedule_enable/schedule_disable/schedule_remove/schedule_run_now 必填：调度 id"
        },
        "payload_id": {
          "type": "string",
          "description": "payload_add/payload_remove/script_run 必填：载荷 id（裸名词表 [a-z0-9_-]）"
        },
        "enabled": {
          "type": "boolean",
          "description": "payload_serve/cs_listen 必填：监听服务欲态（true=启用 false=停登——supervisor 下个周期生效；cs_listen 停登只解除监听，在册会话保留）"
        },
        "port": {
          "type": "integer",
          "description": "payload_serve 可选：监听口（缺省=上次配置或默认口；0=系统临时口——实际口以 payload_status 为准）；cs_listen 可选：回连监听口（缺省=上次配置或 4444；0 拒绝——执行件回连地址要写死口）"
        },
        "interp": {
          "type": "string",
          "description": "script_run 必填：解释器可执行名（python/sh/cmd…；pipe script 步 args.interp 同口径）"
        },
        "args": {
          "type": "string",
          "description": "script_run 可选：解释器参数模板（{payload_path}=载荷临时路径、{target}/{flag_dir} 等占位符照渲染；空白切分无引号语义；缺 {payload_path} 时尾追加）"
        },
        "ext": {
          "type": "string",
          "description": "script_run 可选：载荷临时落盘扩展名（只放行字母数字；缺省 bin——sh 不挑后缀，cmd 形态给 bat）"
        },
        "query": {
          "type": "string",
          "description": "intel_search 必填：检索子串（大小写不敏感扫 title/cve/note/poc_ref/fingerprints）"
        },
        "fingerprints": {
          "type": "array",
          "items": {"type": "string"},
          "description": "intel_match 必填：recon/probe 产出的指纹清单（与条目匹配键双向子串交集；候选按命中数降序）"
        },
        "intel_id": {
          "type": "string",
          "description": "intel_remove 必填：情报条目 id"
        },
        "entry": {
          "type": "object",
          "description": "intel_add 必填：情报条目 JSON {intel_id, title(≤128), cve?, fingerprints[](1..=16 每条≤128), poc_ref?, note?}——同 id 幂等覆盖"
        },
        "lang": {
          "type": "string",
          "description": "bd_deploy 必填：语言包名（language/<lang>/bd.tmpl 已部署形态；lang_list 列出）；cs_render/cs_launch 必填：回连执行件语言包（language/<lang>/cs.tmpl；投放形态见 lang_list.cs_modes）"
        },
        "path": {
          "type": "string",
          "description": "bd_deploy 必填：落点绝对路径（≤256 字符；经执行通道以 base64 写入）；cs_launch exec-drop 必填：目标侧落盘路径（与 entry_id 同给；无引号/换行）"
        },
        "pass": {
          "type": "string",
          "description": "bd_deploy 必填：口令（4..=64 字符，渲染进模板 {pass} 占位符；探活按回读校验）"
        },
        "shell": {
          "type": "string",
          "description": "bd_deploy 可选：执行通道壳（sh/cmd，缺省 sh）；cs_launch exec-drop 可选：目标侧命令解释器（sh/cmd，缺省 sh）"
        },
        "session_id": {
          "type": "string",
          "description": "cs_exec/cs_kill 可选：回连会话 id（缺席=唯一在册会话；多个在册时必须点名——cs_list 查清单）"
        },
        "type": {
          "type": "string",
          "description": "event_list 可选：事件类型前缀过滤（如 cs.exec / flag. / payload.——留空=全部）"
        },
        "before_seq": {
          "type": "integer",
          "description": "event_list 可选：翻页游标（只返回 seq 早于该值的事件——配合上次返回 oldest_seq 取更早一页）"
        },
        "expect_host": {
          "type": "string",
          "description": "cs_wait 可选：对端 IP 精确匹配（多目标同时回连时点名；缺席=任一新会话）"
        },
        "callback_host": {
          "type": "string",
          "description": "cs_render/cs_launch 可选：执行件回连地址（字面 IP/域名；缺席=按当前目标路由探测操作机出口 IP——域名/异网段目标须显式给）"
        },
        "callback_port": {
          "type": "integer",
          "description": "cs_render/cs_launch 可选：执行件回连口（缺席=监听在位口/配置口/缺省 4444）"
        },
        "token": {
          "type": "string",
          "description": "cs_render/cs_launch 可选：回连预共享 token（8..=64 字符字母数字 _ -；缺席=监听状态文件 token）"
        },
        "filename": {
          "type": "string",
          "description": "cs_launch http-drop 可选：执行件落盘文件名（≤64 字符，无路径分隔/引号；缺席=gc_<md5前8><扩展名>）"
        },
        "field": {
          "type": "string",
          "description": "cs_launch http-drop 可选：上传面文件字段名（≤64 字符字母数字 _ . -；缺席 f）"
        },
        "trigger_url": {
          "type": "string",
          "description": "cs_launch http-drop 可选：触发地址（http(s)；缺席=上传面回显落盘相对路径 > 同目录+文件名推导）"
        }
      },
      "required": ["action"]
    },
    "operation_type": "write",
    "min_tier": "auto",
    "mode": "sync"
  },
  {
    "name": "defense",
    "description": "勾陈防守翼统一入口（单工具按子动作分发：mon_baseline=监控基线采集（走树 sha256 快照落盘，同根重采覆盖）；mon_scan=手动扫 diff（当前树 vs 基线增/改/删三态；变化落史册+规则命中落防守语料议题）；mon_status=监控状态投影（基线/巡逻欲态/最近周期）；mon_watch=自动巡逻启停（watch.json 欲态真相源+线程常驻轮询，重启恢复，estop 冻结周期）；mon_changes=变化史清单（分页窗口）；bk_take=备份落库（版本化+轮转按策略）；bk_list=备份清单（条目+版本+策略）；bk_restore=恢复写回（按条目版本写回监控树）；bk_policy=轮转策略读取/设置；log_listen=日志监听启停（logtail.json 欲态真相源，tail-only 多路径——首见从当前末尾起步不回放史，轮转/重置从新末尾续起）；log_events=日志收割行清单（分页窗口，新在后）；tap_listen=tap 启停/配置（tap.json 欲态真相源；本机 TCP tap 接收转发 upstream，非内核抓包；bind 缺省回环；estop 摘监听；启停/换参摘监听下周期重绑）；tap_events=流量摘要行清单（分页窗口，新在后）；listen_status=监听件统一状态投影（两欲态+实绑地址+计数+estop 态+诚实边界注记）；exfil_watch=得分物外流告警启停/配形（exfil.json 欲态真相源；pattern 可配缺省通用 flag 形，启用时给定必须可编译；同内容窗口去重——日志/流量两臂共享去重表）；exfil_scan=外流全量补扫（对行史 logtail 行文本+tapd 摘要过当前形态——watch 关着也能补扫，命中与 watch 同一去重窗口）；dj_summary=防守研判视图（face=defense 议题按来源/状态/层级聚合+待处理清单+外流告警面+升格台账计数——面板与汇报单点）；disp_suspend=议题挂起（维护模式：目标改名隔离 .gch_suspended 后缀+清单持久化；ttl_secs>0 到期自动恢复，0/缺席=仅手动恢复）；disp_resume=手动恢复（挂起文件改回原名+清单行摘除；原路径被占诚实拒不覆盖）；disp_repush=复现重推（按备份版本写回工作区——委托备份恢复单一路径）；disp_list=挂起清单投影（行清单+到期计数）；hd_audit=源码级危险面只读审计（走树+防守规则+敏感配置/密钥文件名在场盘点——报告不落改动）；hd_perms=webroot 权限执行臂（Unix chmod 0o600；默认 dry-run 只出计划，显式 dry_run=false 才执行；Windows 诚实降级只读报告）；hd_firewall=防火墙端口策略建议（advisory-only 生成 iptables/firewalld/netsh 命令文本；防自锁护栏：allow_ports 白名单为空拒绝生成，白名单端口从封锁集剥离；插件面不执行系统调用）；hd_check=防守姿态只读体检（基线/备份/巡逻/规则/外流/tap/挂起清单/急停八项核对）；asset_push=哨兵记录件下发（语言感知 gd.tmpl 渲染——GCSDS/GCSDE 标记协议；落点=显式 path 或 recon 快照自动探测 webroot；本机直写+读回探活；在册同落点=升级覆盖，外来文件占位诚实拒不覆盖；策略缺省 record）；asset_remove=哨兵卸载（摘哨兵文件+摘台账行，事件档保留取证面；摘行即免自愈）；asset_list=哨兵台账投影（行清单+盘面健康+事件行数——在册即自愈对象）；hook_set=拦截规则表更新（哨兵内置形态黑名单 path/param 两族 needle+record/block 两档策略——下发即按台账重渲染哨兵写回；rules 空数组=显式清空）；hook_events=拦截事件视图（哨兵落盘 JSONL 直读，新在前回看最近窗；paths 缺席=全部台账行；进语料走 log_listen 挂事件档路径）；哨兵在册即自愈对象——文件缺失由调度 sweep 自动重下发（重置重下发语义）；范围声明：应用层哨兵拦截，非内核 hook/WAF",
    "parameters": {
      "type": "object",
      "properties": {
        "action": {
          "type": "string",
          "description": "子动作名",
          "enum": ["mon_baseline", "mon_scan", "mon_status", "mon_watch", "mon_changes", "bk_take", "bk_list", "bk_restore", "bk_policy", "log_listen", "log_events", "tap_listen", "tap_events", "listen_status", "exfil_watch", "exfil_scan", "dj_summary", "disp_suspend", "disp_resume", "disp_repush", "disp_list", "hd_audit", "hd_perms", "hd_firewall", "hd_check", "asset_push", "asset_remove", "asset_list", "hook_set", "hook_events"]
        },
        "root": {
          "type": "string",
          "description": "mon_baseline/mon_scan/bk_take 可选：监控根绝对路径（缺省=档案扫描根；显式给定只验存在——操作员意图）"
        },
        "paths": {
          "type": "array",
          "items": {"type": "string"},
          "description": "bk_take 可选：备份条目相对路径表（缺席=基线全量；显式根与基线根不一致时必填）；bk_restore/disp_repush 必填：恢复/重推条目相对路径表；disp_suspend/disp_resume 必填：挂起/恢复条目相对路径表（监控根相对）；hd_perms 必填：权限收紧目标相对路径表；asset_remove/hook_set 必填：哨兵路径表（绝对或监控根相对）；hook_events 可选：哨兵路径表（缺席=全部台账行）；log_listen 可选：tail 绝对路径表（缺席=沿用现有欲态）"
        },
        "enabled": {
          "type": "boolean",
          "description": "mon_watch/log_listen/tap_listen/exfil_watch 必填：启停欲态（true=启 false=停）"
        },
        "interval_secs": {
          "type": "integer",
          "description": "mon_watch 可选：巡逻间隔秒（30..=3600；缺席=沿用现有或缺省 60）"
        },
        "limit": {
          "type": "integer",
          "description": "mon_changes/log_events/tap_events 可选：分页大小（默认 50，帽 500）"
        },
        "offset": {
          "type": "integer",
          "description": "mon_changes/log_events/tap_events 可选：分页起点（默认 0）"
        },
        "version": {
          "type": "integer",
          "description": "bk_restore/disp_repush 可选：恢复/重推版本毫秒（缺席=最新版本）"
        },
        "keep": {
          "type": "integer",
          "description": "bk_policy 可选：每条目保留版本数（1..=50；缺席=只读当前策略）"
        },
        "bind": {
          "type": "string",
          "description": "tap_listen 可选：监听绑定地址（缺省 127.0.0.1——对外可见显式给 0.0.0.0）"
        },
        "listen_port": {
          "type": "integer",
          "description": "tap_listen 可选：监听端口（0 = 临时端口；启用时缺席沿用现有欲态）"
        },
        "upstream": {
          "type": "string",
          "description": "tap_listen 可选：转发目标 host:port（启用时缺席沿用现有欲态）"
        },
        "pattern": {
          "type": "string",
          "description": "exfil_watch 可选：得分物形态正则（空/缺席=沿用现有或缺省通用 flag 形；启用时给定必须可编译——非法正则诚实拒绝不静默纠偏）"
        },
        "ttl_secs": {
          "type": "integer",
          "description": "disp_suspend 可选：到期自动恢复秒（0/缺席=仅手动恢复；>0 由调度 sweep 到期改回）"
        },
        "ports": {
          "type": "array",
          "items": {"type": "integer"},
          "description": "hd_firewall 拟封锁目标端口显式列表（缺席/空=诚实无对象不生成建议；显式列表是防误封第一道闸）"
        },
        "dry_run": {
          "type": "boolean",
          "description": "hd_perms 可选：默认 true 只出计划不动盘；显式 false 才执行（Unix chmod 0o600）"
        },
        "allow_ports": {
          "type": "array",
          "items": {"type": "integer"},
          "description": "hd_firewall 必填：操作员可达端口白名单（防自锁护栏——为空拒绝生成收紧建议；白名单端口从封锁集剥离）"
        },
        "lang": {
          "type": "string",
          "description": "asset_push 必填：哨兵语言（语言包目录名；六包 php/asp/aspx/jsp/python/node——扩展映射在册语言；go 缝预留编译形态臂声明位不进映射）"
        },
        "recon_id": {
          "type": "string",
          "description": "asset_push 可选：WebRoot 自动探测用侦察快照 id（缺席=最新快照；path 显式给出时忽略）"
        },
        "name": {
          "type": "string",
          "description": "asset_push 可选：哨兵文件基名（缺省 gouchen_sentinel；裸名校验，扩展按语言自动补）"
        },
        "mode": {
          "type": "string",
          "description": "hook_set 可选：拦截策略档（record=只记录 | block=命中阻断——记录+阻断两档；缺席=沿用台账现值）"
        },
        "rules": {
          "type": "array",
          "items": {"type": "string"},
          "description": "hook_set 可选：拦截规则表（kind:needle 复合串，kind ∈ path|param，如 \"path:/admin\"、\"param:eval(\"；空数组=显式清空；缺席=沿用台账现值）"
        }
      },
      "required": ["action"]
    },
    "operation_type": "write",
    "min_tier": "auto",
    "mode": "sync"
  }
]"#;

/// 急停冻结检查（每个工具执行入口）——冻结中结构化拒绝，明说原因。
fn emergency_guard(st: &PluginState) -> Option<String> {
    if st.emergency.load(Ordering::Acquire) {
        return Some(
            "急停冻结中（np_emergency_stop 已置位；通知即移交责任——插件拒绝新受理）".to_string(),
        );
    }
    None
}

/// 运行态投影（np_status 与 status 工具共用单一真相源）。
fn status_payload(st: &PluginState) -> serde_json::Value {
    let uptime_secs = (*st.started_at.lock()).map(|t| t.elapsed().as_secs());
    let eng = &st.engine;
    serde_json::json!({
        "plugin": PLUGIN_NAME,
        "abi_version": native_plugin::NATIVE_PLUGIN_ABI_VERSION,
        "phase": "ui-framework",
        "emergency": st.emergency.load(Ordering::Acquire),
        "uptime_secs": uptime_secs,
        // 自有配置目录（None = host 未接线，诚实 null）。
        "config_dir": st.config_dir,
        // 插件数据目录（None = host 未接线——引擎动作面诚实报错）。
        "data_dir": st.data_dir,
        // 自读配置归档面的运行态投影（字节数；配置本体插件自持不外泄）。
        "own_config_bytes": st.own_config_bytes,
        "init_config_bytes": st.init_config.lock().len(),
        // 引擎观测面（议题库计数 / 今日用量 / 运行中扫描 / LLM 发起计数 /
        // 装载注记 / 默认档案轮次投影——设置页档案查看消费）。
        "engine": {
            "issues": eng.issue_counts(),
            "verdicts": eng.verdict_counts(),
            "sources": eng.source_counts(),
            "usage_today": eng.usage_today(),
            "cache_entries": eng.cache_entries(),
            "running": eng.running_snapshot(),
            "last_scan": eng.last_scan_record(),
            "llm_calls": eng.llm_calls.load(Ordering::SeqCst),
            "notes": eng.notes(),
            "round": eng.round_projection().ok(),
            // 批次二：目标花名册/当前目标/数据集状态/TTL 老化投影。
            "targets": eng.target_list(),
            "current_target": eng.current_target(),
            "dataset": eng.dataset_status(),
            "last_sweep": eng.last_sweep_snapshot(),
            // 批次 C：调度器状态投影（暂停原因/启用计数——运维诚实面）。
            "scheduler": eng.scheduler_projection(),
        },
    })
}

fn tool_status(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    NpToolResult::ok(status_payload(st).to_string())
}

/// 必填字符串参数读取（句柄化纪律——缺席/非字符串都结构化报错）。
fn req_str<'a>(args: &'a serde_json::Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("缺少必填字符串参数: {key}"))
}

fn tool_scan_start(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let profile_id = args.get("profile_id").and_then(|v| v.as_str());
    match st.engine.start_scan(profile_id) {
        Ok(scan_id) => NpToolResult::ok(
            serde_json::json!({
                "scan_id": scan_id,
                "hint": "进度查询用 scan_status{scan_id}；取消用 scan_cancel{scan_id}",
            })
            .to_string(),
        ),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_scan_status(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match req_str(args, "scan_id").and_then(|id| st.engine.scan_status(id)) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_scan_cancel(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match req_str(args, "scan_id").and_then(|id| st.engine.cancel_scan(id)) {
        Ok(msg) => {
            NpToolResult::ok(serde_json::json!({ "cancelled": true, "message": msg }).to_string())
        }
        Err(e) => NpToolResult::err(e),
    }
}

/// 议题清单条目（列表投影——详情走 issue_get）。
fn issue_summary(i: &model::Issue) -> serde_json::Value {
    serde_json::json!({
        "issue_id": i.issue_id,
        "target_id": i.target_id,
        "path": i.path,
        "rule_id": i.rule_id,
        "layer": i.layer,
        "status": i.status,
        "feedback": i.feedback,
        "face": i.face,
        "source": i.source,
        "direction": i.direction,
        "content_md5": i.content_md5,
        "first_seen_ms": i.first_seen_ms,
        "updated_ms": i.updated_ms,
        "hit_count": i.hit_count,
        "last_scan_id": i.last_scan_id,
    })
}

fn tool_issue_list(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let status_f = args.get("status").and_then(|v| v.as_str());
    let layer_f = args.get("layer").and_then(|v| v.as_str());
    let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0);
    let limit = args
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(50)
        .min(500);
    let mut items: Vec<serde_json::Value> = st
        .engine
        .with_issues(|s| s.all().iter().map(|i| issue_summary(i)).collect());
    if let Some(f) = status_f {
        items.retain(|x| x["status"].as_str() == Some(f));
    }
    if let Some(f) = layer_f {
        items.retain(|x| x["layer"].as_str() == Some(f));
    }
    if let Some(f) = args.get("target_id").and_then(|v| v.as_str()) {
        items.retain(|x| x["target_id"].as_str() == Some(f));
    }
    // 最近更新在前（议题流页面语义）。
    items.sort_by_key(|x| std::cmp::Reverse(x["updated_ms"].as_u64().unwrap_or(0)));
    let total = items.len() as u64;
    let page: Vec<serde_json::Value> = items
        .into_iter()
        .skip(offset as usize)
        .take(limit as usize)
        .collect();
    NpToolResult::ok(
        serde_json::json!({
            "total": total,
            "offset": offset,
            "limit": limit,
            "counts": st.engine.issue_counts(),
            "items": page,
        })
        .to_string(),
    )
}

fn tool_issue_get(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let id = match req_str(args, "issue_id") {
        Ok(v) => v.to_string(),
        Err(e) => return NpToolResult::err(e),
    };
    let issue = st.engine.with_issues(|s| s.get(&id).cloned());
    let Some(issue) = issue else {
        return NpToolResult::err(format!("议题不存在: {id}"));
    };
    match st.engine.analysis_latest(&id) {
        Ok(analysis) => NpToolResult::ok(
            serde_json::json!({
                "issue": issue_summary(&issue),
                "analysis": analysis,
            })
            .to_string(),
        ),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_issue_feedback(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let feedback = match req_str(args, "feedback") {
        Ok(v) => v.to_string(),
        Err(e) => return NpToolResult::err(e),
    };
    // 句柄化：issue_id 单个或 issue_ids 批量二选一（都给 = 批量优先）。
    let mut ids: Vec<String> = Vec::new();
    if let Some(arr) = args.get("issue_ids").and_then(|v| v.as_array()) {
        for v in arr {
            match v.as_str() {
                Some(s) => ids.push(s.to_string()),
                None => {
                    return NpToolResult::err("issue_ids 必须是字符串数组".to_string());
                }
            }
        }
    }
    if ids.is_empty() {
        match req_str(args, "issue_id") {
            Ok(v) => ids.push(v.to_string()),
            Err(e) => return NpToolResult::err(e),
        }
    }
    let note = args.get("note").and_then(|v| v.as_str()).unwrap_or("");
    match st.engine.apply_operator_feedback(&ids, &feedback, note) {
        Ok(results) => NpToolResult::ok(
            serde_json::json!({ "updated": results.len(), "results": results }).to_string(),
        ),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_issue_rejudge(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match req_str(args, "issue_id").and_then(|id| st.engine.rejudge_issue(id)) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

// -- 批次二：目标上下文 / 数据集生命周期 -------------------------------------

fn tool_target_list(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    NpToolResult::ok(st.engine.target_list().to_string())
}

fn tool_target_add(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let name = match req_str(args, "name") {
        Ok(v) => v.to_string(),
        Err(e) => return NpToolResult::err(e),
    };
    let host = match req_str(args, "host") {
        Ok(v) => v.to_string(),
        Err(e) => return NpToolResult::err(e),
    };
    match st.engine.target_add(&name, &host) {
        Ok(t) => NpToolResult::ok(
            serde_json::json!({
                "added": true,
                "target": t,
                "hint": "选定用 target_select{target_id}；服务面探测 probe_run 已接线；入口/后门句柄 entry_add 已接线（资产面）",
            })
            .to_string(),
        ),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_target_disable(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match req_str(args, "target_id").and_then(|id| st.engine.target_disable(id)) {
        Ok(t) => NpToolResult::ok(serde_json::json!({ "disabled": true, "target": t }).to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_target_enable(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match req_str(args, "target_id").and_then(|id| st.engine.target_enable(id)) {
        Ok(t) => NpToolResult::ok(serde_json::json!({ "enabled": true, "target": t }).to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_target_remove(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match req_str(args, "target_id").and_then(|id| st.engine.target_remove(id)) {
        Ok(t) => NpToolResult::ok(
            serde_json::json!({ "removed": true, "target": t, "note": "软删留档（removed 不入花名册）" })
                .to_string(),
        ),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_target_select(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match req_str(args, "target_id").and_then(|id| st.engine.target_select(id)) {
        Ok(id) => NpToolResult::ok(
            serde_json::json!({ "current_target": id, "hint": "数据按当前目标过滤；文件级扫描只支持本机目标" })
                .to_string(),
        ),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_dataset_status(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    NpToolResult::ok(st.engine.dataset_status().to_string())
}

fn tool_dataset_init(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let label = match args.get("label") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => Some(s.as_str()),
        Some(_) => return NpToolResult::err("label 必须是字符串（赛季标签）".to_string()),
    };
    let end_ms = match args.get("end_ms") {
        None | Some(serde_json::Value::Null) => None,
        Some(v) => match v.as_u64() {
            Some(n) => Some(n),
            None => {
                return NpToolResult::err(
                    "end_ms 必须是正整数毫秒（unix 毫秒；未设边界请不传）".to_string(),
                );
            }
        },
    };
    match st.engine.dataset_init(label, end_ms) {
        Ok(v) => {
            NpToolResult::ok(serde_json::json!({ "initialized": true, "dataset": v }).to_string())
        }
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_dataset_archive(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.dataset_archive() {
        Ok(v) => {
            NpToolResult::ok(serde_json::json!({ "archived": true, "dataset": v }).to_string())
        }
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_dataset_clear(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let keep = match args.get("keep") {
        None | Some(serde_json::Value::Null) => None,
        Some(v) => match v.as_u64().and_then(|n| u32::try_from(n).ok()) {
            Some(n) => Some(n),
            None => return NpToolResult::err("keep 必须是非负整数（代数；0=全清）".to_string()),
        },
    };
    match st.engine.dataset_clear(keep) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

// -- 批次 B：侦察快照 / 服务面探测 -------------------------------------------

fn tool_recon_run(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.recon_run() {
        Ok(v) => NpToolResult::ok(serde_json::json!({ "run": true, "snapshot": v }).to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_recon_list(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.recon_list() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_recon_get(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match req_str(args, "recon_id").and_then(|id| st.engine.recon_get(id)) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_recon_diff(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        let recon_id = req_str(args, "recon_id")?;
        let baseline_id = req_str(args, "baseline_id")?;
        st.engine.recon_diff(recon_id, baseline_id)
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_recon_tables(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.recon_tables() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_probe_run(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let target_id = args.get("target_id").and_then(|v| v.as_str());
    let ports = match args.get("ports") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::Array(a)) => {
            let mut ps = Vec::with_capacity(a.len());
            for v in a {
                match v.as_u64().and_then(|n| u16::try_from(n).ok()) {
                    Some(p) => ps.push(p),
                    None => {
                        return NpToolResult::err(
                            "ports 必须是端口整数数组（0-65535）".to_string(),
                        );
                    }
                }
            }
            Some(ps)
        }
        Some(_) => return NpToolResult::err("ports 必须是端口整数数组".to_string()),
    };
    match st.engine.probe_run(target_id, ports) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_probe_get(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let target_id = args.get("target_id").and_then(|v| v.as_str());
    match st.engine.probe_get(target_id) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

// -- 批次 C：入口/后门管理 + 缴获入库 -----------------------------------------

/// 可选字符串参数（缺席/null=None；类型不对诚实拒——不静默当缺省）。
fn opt_str<'a>(args: &'a serde_json::Value, key: &str) -> Result<Option<&'a str>, String> {
    match args.get(key) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(format!("{key} 必须是字符串")),
    }
}

/// headers 对象参数（批次 C 入口/编辑器共用）：缺席/null=None；对象（值全
/// 字符串）= Some(map)；其他形态诚实拒。
fn opt_headers(args: &serde_json::Value) -> Result<Option<BTreeMap<String, String>>, String> {
    match args.get("headers") {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Object(m)) => {
            let mut out = BTreeMap::new();
            for (k, v) in m {
                match v.as_str() {
                    Some(s) => {
                        out.insert(k.clone(), s.to_string());
                    }
                    None => return Err(format!("headers[{k}] 值必须是字符串")),
                }
            }
            Ok(Some(out))
        }
        Some(_) => Err("headers 必须是对象（键值对，值字符串）".to_string()),
    }
}

fn tool_entry_add(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        let headers = opt_headers(args)?.unwrap_or_default();
        let exec = match args.get("exec") {
            None | Some(serde_json::Value::Null) => None,
            Some(v) => Some(parse_exec_decl(v)?),
        };
        let v = st.engine.entry_add(
            opt_str(args, "target_id")?,
            req_str(args, "kind")?,
            req_str(args, "title")?,
            req_str(args, "url")?,
            opt_str(args, "method")?,
            headers,
            opt_str(args, "body")?,
            opt_str(args, "trigger_template")?,
            exec,
        )?;
        Ok(serde_json::json!({ "added": true, "entry": v }))
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

/// exec 段解析（入口执行通道声明——entry_add/entry_update 的工具参数面）。
/// 对象形态：`{param, place, encode, out_prefix?, out_suffix?}`；结构合法
/// 性（词表/配对）由 EntryExec::validate 在引擎层统一裁决。
fn parse_exec_decl(v: &serde_json::Value) -> Result<crate::model::EntryExec, String> {
    let obj = v.as_object().ok_or_else(|| {
        "exec 必须是对象 {param, place, encode, out_prefix?, out_suffix?}".to_string()
    })?;
    let s = |k: &str| -> Result<String, String> {
        obj.get(k)
            .and_then(|x| x.as_str())
            .map(|x| x.to_string())
            .ok_or_else(|| format!("exec.{k} 必填（字符串）"))
    };
    let opt =
        |k: &str| -> Option<String> { obj.get(k).and_then(|x| x.as_str()).map(|x| x.to_string()) };
    Ok(crate::model::EntryExec {
        param: s("param")?,
        place: s("place")?,
        encode: s("encode")?,
        out_prefix: opt("out_prefix"),
        out_suffix: opt("out_suffix"),
    })
}

fn tool_entry_list(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        st.engine
            .entry_list(opt_str(args, "target_id")?, opt_str(args, "kind")?)
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_entry_get(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match req_str(args, "entry_id").and_then(|id| st.engine.entry_get(id)) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_entry_update(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        // exec 三态：缺席 = 不动 / null = 清除 / 对象 = 设置（声明或改声明）。
        let exec = match args.get("exec") {
            None => None,
            Some(serde_json::Value::Null) => Some(None),
            Some(v) => Some(Some(parse_exec_decl(v)?)),
        };
        let v = st.engine.entry_update(
            req_str(args, "entry_id")?,
            opt_str(args, "title")?,
            opt_str(args, "url")?,
            opt_str(args, "method")?,
            opt_headers(args)?,
            opt_str(args, "body")?,
            opt_str(args, "trigger_template")?,
            exec,
        )?;
        Ok(serde_json::json!({ "updated": true, "entry": v }))
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_entry_probe(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match req_str(args, "entry_id").and_then(|id| st.engine.entry_probe(id)) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_entry_send(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        st.engine.entry_send(
            opt_str(args, "entry_id")?,
            opt_str(args, "method")?,
            opt_str(args, "url")?,
            opt_headers(args)?,
            opt_str(args, "body")?,
        )
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_entry_note(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let claim = match args.get("claim") {
        None | Some(serde_json::Value::Null) => false,
        Some(serde_json::Value::Bool(b)) => *b,
        Some(_) => return NpToolResult::err("claim 必须是布尔（true=认领入口）".to_string()),
    };
    let run = || -> Result<serde_json::Value, String> {
        // 无操作守卫在引擎层（note 空且不认领拒）——handler 直通。
        let v = st.engine.entry_note(
            req_str(args, "entry_id")?,
            opt_str(args, "note")?.unwrap_or(""),
            claim,
        )?;
        Ok(serde_json::json!({ "noted": true, "entry": v }))
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_entry_delete(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match req_str(args, "entry_id").and_then(|id| st.engine.entry_delete(id)) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

/// cookies 可选参数解析（对象键值对——UI 终端会话连续性回传面）。
fn opt_cookies(
    args: &serde_json::Value,
) -> Result<Option<std::collections::BTreeMap<String, String>>, String> {
    match args.get("cookies") {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Object(m)) => {
            let mut out = std::collections::BTreeMap::new();
            for (k, v) in m {
                match v.as_str() {
                    Some(s) => {
                        out.insert(k.clone(), s.to_string());
                    }
                    None => return Err(format!("cookies[{k}] 值必须是字符串")),
                }
            }
            Ok(Some(out))
        }
        Some(_) => Err("cookies 必须是对象（键值对，值字符串）".to_string()),
    }
}

/// vars 可选参数解析（占位符变量表——动作/契约模板的自定义变量面）。
fn opt_vars(
    args: &serde_json::Value,
) -> Result<std::collections::BTreeMap<String, String>, String> {
    match args.get("vars") {
        None | Some(serde_json::Value::Null) => Ok(Default::default()),
        Some(serde_json::Value::Object(m)) => {
            let mut out = std::collections::BTreeMap::new();
            for (k, v) in m {
                match v.as_str() {
                    Some(s) => {
                        out.insert(k.clone(), s.to_string());
                    }
                    None => return Err(format!("vars[{k}] 值必须是字符串")),
                }
            }
            Ok(out)
        }
        Some(_) => Err("vars 必须是对象（键值对，值字符串）".to_string()),
    }
}

fn tool_entry_exec(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        st.engine.entry_exec(
            req_str(args, "entry_id")?,
            req_str(args, "cmd")?,
            args.get("timeout_secs").and_then(|v| v.as_u64()),
            opt_cookies(args)?.as_ref(),
        )
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_act_list(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.action_list() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_act_get(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match req_str(args, "action_id").and_then(|id| st.engine.action_get(id)) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_act_run(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        st.engine.action_run(
            req_str(args, "action_id")?,
            opt_str(args, "entry_id")?,
            opt_str(args, "target_id")?,
            opt_str(args, "cmd")?,
            args.get("timeout_secs").and_then(|v| v.as_u64()),
            &opt_vars(args)?,
        )
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_act_runs(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.action_runs() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_act_run_get(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match req_str(args, "run_id").and_then(|id| st.engine.action_run_get(id)) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

/// 字符串数组可选参数（缺/空 = 空表；元素必须全字符串）。
fn opt_str_vec(args: &serde_json::Value, key: &str) -> Result<Vec<String>, String> {
    match args.get(key) {
        None | Some(serde_json::Value::Null) => Ok(Vec::new()),
        Some(serde_json::Value::Array(a)) => {
            let mut out = Vec::with_capacity(a.len());
            for v in a {
                match v.as_str() {
                    Some(s) => out.push(s.to_string()),
                    None => return Err(format!("{key} 元素必须是字符串")),
                }
            }
            Ok(out)
        }
        Some(_) => Err(format!("{key} 必须是字符串数组")),
    }
}

fn tool_pipe_list(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.pipe_list() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_pipe_get(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match req_str(args, "pipe_id").and_then(|id| st.engine.pipe_get(id)) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_pipe_save(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        let def: crate::model::PipeDef =
            serde_json::from_value(args.get("pipe").cloned().ok_or_else(|| {
                "缺少参数 pipe（契约 JSON 对象——schema 见 pipe_get 投影）".to_string()
            })?)
            .map_err(|e| format!("pipe 契约 JSON 解析失败: {e}"))?;
        st.engine.pipe_save(def)
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_pipe_run(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        // 扇出清单：target_ids 数组为主形态；单值 target_id 兼容形态归一。
        let mut target_ids = opt_str_vec(args, "target_ids")?;
        if target_ids.is_empty()
            && let Some(t) = opt_str(args, "target_id")?.filter(|t| !t.trim().is_empty())
        {
            target_ids.push(t.trim().to_string());
        }
        st.engine.pipe_run(
            req_str(args, "pipe_id")?,
            &target_ids,
            &opt_str_vec(args, "entry_ids")?,
            opt_str(args, "entry_id")?,
            opt_str(args, "cmd")?,
            args.get("timeout_secs").and_then(|v| v.as_u64()),
            &opt_vars(args)?,
            // AI 代班运行期授权（§2.4 红线：缺省 false=代班臂停步告警，
            // 显式 true=操作员当场批——契约确认标记是另一道独立闸）。
            args.get("allow_takeover")
                .is_some_and(|v| v.as_bool() == Some(true)),
        )
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_pipe_runs(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.pipe_runs() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_pipe_run_get(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match req_str(args, "run_id").and_then(|id| st.engine.pipe_run_get(id)) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_pipe_cancel(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match req_str(args, "run_id").and_then(|id| st.engine.pipe_cancel(id)) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

// ---- 行动计划/周期调度（批次 C——免审自动化凭证面；红线：无批拒臂）----

fn tool_plan_save(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        let plan: crate::model::Plan =
            serde_json::from_value(args.get("plan").cloned().ok_or_else(|| {
                "缺少参数 plan（计划 JSON 对象——title 必填，cover=覆盖调度 id 清单）".to_string()
            })?)
            .map_err(|e| format!("plan 计划 JSON 解析失败: {e}"))?;
        st.engine.plan_save(plan)
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_plan_approve(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        st.engine
            .plan_approve(req_str(args, "plan_id")?, req_str(args, "operator")?)
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_plan_revoke(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        st.engine
            .plan_revoke(req_str(args, "plan_id")?, req_str(args, "reason")?)
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_plan_list(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match opt_str(args, "status").and_then(|s| st.engine.plan_list(s)) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_schedule_save(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        let sched: crate::model::Schedule = serde_json::from_value(
            args.get("schedule").cloned().ok_or_else(|| {
                "缺少参数 schedule（调度 JSON 对象——sched_id/title/kind/plan_id/pipe_id/target_ids 必填；enabled 省略=false）".to_string()
            })?,
        )
        .map_err(|e| format!("schedule 调度 JSON 解析失败: {e}"))?;
        st.engine.schedule_save(sched)
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_schedule_enable(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match req_str(args, "sched_id").and_then(|id| st.engine.schedule_enable(id)) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_schedule_disable(
    st: &PluginState,
    args: &serde_json::Value,
) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match req_str(args, "sched_id").and_then(|id| st.engine.schedule_disable(id)) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_schedule_remove(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match req_str(args, "sched_id").and_then(|id| st.engine.schedule_remove(id)) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_schedule_list(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.schedule_list() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_schedule_get(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match req_str(args, "sched_id").and_then(|id| st.engine.schedule_get(id)) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_schedule_run_now(
    st: &PluginState,
    args: &serde_json::Value,
) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match req_str(args, "sched_id").and_then(|id| st.engine.schedule_run_now(id)) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

// ---------------------------------------------------------------------------
// 批次 D：载荷分发 + 本地脚本缝 + 情报库（11 子动作工具面）
// ---------------------------------------------------------------------------

fn tool_payload_add(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        st.engine.payload_add(
            req_str(args, "payload_id")?,
            req_str(args, "content_b64")?,
            opt_str(args, "note")?,
            opt_str(args, "obf")?,
            opt_str(args, "obf_key")?,
        )
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_payload_list(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.payload_list() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_payload_remove(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match req_str(args, "payload_id").and_then(|id| st.engine.payload_remove(id)) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_payload_serve(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        let enabled = args
            .get("enabled")
            .and_then(|v| v.as_bool())
            .ok_or_else(|| "缺少必填布尔参数: enabled".to_string())?;
        let port = match args.get("port").and_then(|v| v.as_u64()) {
            None => None,
            Some(raw) => Some(u16::try_from(raw).map_err(|_| format!("port 超出 u16 域: {raw}"))?),
        };
        st.engine.payload_serve(enabled, port)
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_payload_status(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.payload_status() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_script_run(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        let timeout_secs = args.get("timeout_secs").and_then(|v| v.as_u64());
        st.engine.script_run(
            req_str(args, "payload_id")?,
            req_str(args, "interp")?,
            opt_str(args, "args")?,
            opt_str(args, "ext")?,
            timeout_secs,
        )
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_intel_add(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        let entry: crate::model::IntelEntry = serde_json::from_value(
            args.get("entry")
                .cloned()
                .ok_or_else(|| "缺少必填对象参数: entry".to_string())?,
        )
        .map_err(|e| format!("entry 非法: {e}"))?;
        st.engine.intel_add(entry)
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_intel_list(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.intel_list() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_intel_search(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match req_str(args, "query").and_then(|q| st.engine.intel_search(q)) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_intel_match(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        let fps = match args.get("fingerprints") {
            Some(serde_json::Value::Array(a)) => {
                let mut v = Vec::new();
                for x in a {
                    v.push(
                        x.as_str()
                            .ok_or_else(|| "fingerprints 元素必须是字符串".to_string())?
                            .to_string(),
                    );
                }
                v
            }
            _ => return Err("fingerprints 必须是字符串数组".to_string()),
        };
        st.engine.intel_match(&fps)
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_intel_remove(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match req_str(args, "intel_id").and_then(|id| st.engine.intel_remove(id)) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_lang_list(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.lang_list() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_bd_site_eval(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match opt_str(args, "recon_id").and_then(|id| st.engine.bd_site_eval(id)) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_bd_deploy(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        let timeout_secs = args.get("timeout_secs").and_then(|v| v.as_u64());
        st.engine.bd_deploy(
            req_str(args, "entry_id")?,
            req_str(args, "lang")?,
            req_str(args, "path")?,
            req_str(args, "pass")?,
            opt_str(args, "shell")?,
            timeout_secs,
        )
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_capture_leverage(
    st: &PluginState,
    args: &serde_json::Value,
) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        st.engine
            .capture_leverage(req_str(args, "capture_id")?, opt_str(args, "url")?)
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

// -- 回连控制面（CS——反弹执行件监听/会话/投放） -------------------------------

fn tool_cs_listen(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        let enabled = args
            .get("enabled")
            .and_then(|v| v.as_bool())
            .ok_or_else(|| "缺少必填布尔参数: enabled".to_string())?;
        let port = match args.get("port").and_then(|v| v.as_u64()) {
            None => None,
            Some(raw) => Some(u16::try_from(raw).map_err(|_| format!("port 超出 u16 域: {raw}"))?),
        };
        let mut v = st.engine.cs_listen(enabled, port)?;
        // 启用臂同步补一次 supervisor tick——返回面直接带实际在位口（工具
        // 进程内无 supervisor 线程时也诚实）。
        if enabled {
            st.engine.cs_server_tick();
            let status = st.engine.cs_status().unwrap_or(serde_json::Value::Null);
            v["serving"] = status["serving"].clone();
            v["actual_port"] = status["port"].clone();
            v["bind_err"] = status["bind_err"].clone();
        }
        Ok(v)
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_cs_status(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.cs_status() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_cs_list(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.cs_list() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_cs_wait(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        st.engine.cs_wait(
            args.get("timeout_secs").and_then(|v| v.as_u64()),
            opt_str(args, "expect_host")?,
        )
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_cs_exec(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        st.engine.cs_exec(
            opt_str(args, "session_id")?,
            req_str(args, "cmd")?,
            args.get("timeout_secs").and_then(|v| v.as_u64()),
        )
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_cs_kill(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match opt_str(args, "session_id").and_then(|id| st.engine.cs_kill(id)) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_cs_render(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        let callback_port = match args.get("callback_port").and_then(|v| v.as_u64()) {
            None => None,
            Some(raw) => {
                Some(u16::try_from(raw).map_err(|_| format!("callback_port 超出 u16 域: {raw}"))?)
            }
        };
        st.engine.cs_render(
            req_str(args, "lang")?,
            opt_str(args, "callback_host")?,
            callback_port,
            opt_str(args, "token")?,
        )
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_cs_launch(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        let callback_port = match args.get("callback_port").and_then(|v| v.as_u64()) {
            None => None,
            Some(raw) => {
                Some(u16::try_from(raw).map_err(|_| format!("callback_port 超出 u16 域: {raw}"))?)
            }
        };
        st.engine.cs_launch(engine::cshell::CsLaunchSpec {
            lang: req_str(args, "lang")?,
            callback_host: opt_str(args, "callback_host")?,
            callback_port,
            token: opt_str(args, "token")?,
            url: opt_str(args, "url")?,
            field: opt_str(args, "field")?,
            filename: opt_str(args, "filename")?,
            trigger_url: opt_str(args, "trigger_url")?,
            entry_id: opt_str(args, "entry_id")?,
            path: opt_str(args, "path")?,
            shell: opt_str(args, "shell")?,
            timeout_secs: args.get("timeout_secs").and_then(|v| v.as_u64()),
        })
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_diag_run(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match req_str(args, "run_id").and_then(|id| st.engine.diag_run(id)) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_recap_run(st: &PluginState, _args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.recap_run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_dossier_export(st: &PluginState, _args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.dossier_export() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_event_list(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        let limit = args
            .get("limit")
            .and_then(|v| v.as_u64())
            .map(|v| usize::try_from(v).unwrap_or(200))
            .unwrap_or(50);
        let before_seq = args.get("before_seq").and_then(|v| v.as_u64());
        let prefix = opt_str(args, "type")?;
        st.engine.event_list(prefix, limit, before_seq)
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_capture_add(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        let v = st.engine.capture_add(
            opt_str(args, "target_id")?,
            req_str(args, "kind")?,
            req_str(args, "name")?,
            req_str(args, "content_b64")?,
            opt_str(args, "note")?,
            opt_str(args, "source")?,
        )?;
        Ok(serde_json::json!({ "stored": true, "capture": v }))
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_capture_list(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st
        .engine
        .capture_list(args.get("target_id").and_then(|v| v.as_str()))
    {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_capture_confirm(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        let headers = opt_headers(args)?.unwrap_or_default();
        let v = st.engine.capture_confirm(
            req_str(args, "capture_id")?,
            req_str(args, "url")?,
            opt_str(args, "kind")?,
            opt_str(args, "title")?,
            opt_str(args, "method")?,
            headers,
            opt_str(args, "body")?,
            opt_str(args, "trigger_template")?,
        )?;
        Ok(
            serde_json::json!({ "confirmed": true, "capture_id": v["capture_id"], "entry": v["entry"] }),
        )
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_flag_add(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        let v = st.engine.flag_add(
            opt_str(args, "target_id")?,
            req_str(args, "content")?,
            opt_str(args, "round")?,
        )?;
        Ok(serde_json::json!({ "added": true, "flag": v }))
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_flag_list(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st
        .engine
        .flag_list(args.get("target_id").and_then(|v| v.as_str()))
    {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_flag_submit(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        let ids = match args.get("flag_ids") {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::Array(a)) => {
                let mut v = Vec::new();
                for x in a {
                    v.push(
                        x.as_str()
                            .ok_or_else(|| "flag_ids 元素必须是字符串".to_string())?
                            .to_string(),
                    );
                }
                Some(v)
            }
            Some(_) => return Err("flag_ids 必须是字符串数组".to_string()),
        };
        st.engine.flag_submit(ids.as_deref())
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_flag_backfill(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        let v = st.engine.flag_backfill(
            req_str(args, "flag_id")?,
            req_str(args, "state")?,
            opt_str(args, "note")?,
        )?;
        Ok(serde_json::json!({ "backfilled": true, "flag": v }))
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_channel_get(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.channel_get() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_channel_set(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        let selfcheck = match args.get("selfcheck_submit") {
            None | Some(serde_json::Value::Null) => false,
            Some(serde_json::Value::Bool(b)) => *b,
            Some(_) => return Err("selfcheck_submit 必须是布尔".to_string()),
        };
        let timeout = match args.get("timeout_secs") {
            None | Some(serde_json::Value::Null) => 0u64,
            Some(v) => v
                .as_u64()
                .ok_or_else(|| "timeout_secs 必须是非负整数".to_string())?,
        };
        st.engine.channel_set(
            opt_str(args, "url")?.unwrap_or(""),
            opt_str(args, "method")?,
            opt_headers(args)?.unwrap_or_default(),
            opt_str(args, "body")?.unwrap_or(""),
            opt_str(args, "vault_alias")?.unwrap_or(""),
            timeout,
            selfcheck,
        )
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_channel_test(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.channel_test() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_rule_test(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let run = || -> Result<serde_json::Value, String> {
        st.engine
            .rule_test(opt_str(args, "rules_json")?, req_str(args, "sample")?)
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_rule_stats(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st
        .engine
        .rule_stats(args.get("rule_id").and_then(|v| v.as_str()))
    {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

/// 单工具入口（裸名 `action`）：入参 `{"action": "<子动作>", ...}` 分发。
/// 缺 action / 未知 action 都结构化报错（诚实失败，不猜默认动作）。
/// 子动作参数全部句柄化（schema 声明面即全量——无自由载荷文本槽）。
fn tool_action(st: &PluginState, args_json: &str) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let parsed: serde_json::Value = match serde_json::from_str(args_json) {
        Ok(v) => v,
        Err(e) => return NpToolResult::err(format!("args 非法 JSON: {e}")),
    };
    let action = parsed.get("action").and_then(|v| v.as_str()).unwrap_or("");
    match action {
        "status" => tool_status(st),
        "scan_start" => tool_scan_start(st, &parsed),
        "scan_status" => tool_scan_status(st, &parsed),
        "scan_cancel" => tool_scan_cancel(st, &parsed),
        "issue_list" => tool_issue_list(st, &parsed),
        "issue_get" => tool_issue_get(st, &parsed),
        "issue_feedback" => tool_issue_feedback(st, &parsed),
        "issue_rejudge" => tool_issue_rejudge(st, &parsed),
        "target_list" => tool_target_list(st),
        "target_add" => tool_target_add(st, &parsed),
        "target_disable" => tool_target_disable(st, &parsed),
        "target_enable" => tool_target_enable(st, &parsed),
        "target_remove" => tool_target_remove(st, &parsed),
        "target_select" => tool_target_select(st, &parsed),
        "dataset_status" => tool_dataset_status(st),
        "dataset_init" => tool_dataset_init(st, &parsed),
        "dataset_archive" => tool_dataset_archive(st),
        "dataset_clear" => tool_dataset_clear(st, &parsed),
        "recon_run" => tool_recon_run(st),
        "recon_list" => tool_recon_list(st),
        "recon_get" => tool_recon_get(st, &parsed),
        "recon_diff" => tool_recon_diff(st, &parsed),
        "recon_tables" => tool_recon_tables(st),
        "probe_run" => tool_probe_run(st, &parsed),
        "probe_get" => tool_probe_get(st, &parsed),
        "entry_add" => tool_entry_add(st, &parsed),
        "entry_list" => tool_entry_list(st, &parsed),
        "entry_get" => tool_entry_get(st, &parsed),
        "entry_update" => tool_entry_update(st, &parsed),
        "entry_probe" => tool_entry_probe(st, &parsed),
        "entry_send" => tool_entry_send(st, &parsed),
        "entry_note" => tool_entry_note(st, &parsed),
        "entry_delete" => tool_entry_delete(st, &parsed),
        "entry_exec" => tool_entry_exec(st, &parsed),
        "act_list" => tool_act_list(st),
        "act_get" => tool_act_get(st, &parsed),
        "act_run" => tool_act_run(st, &parsed),
        "act_runs" => tool_act_runs(st),
        "act_run_get" => tool_act_run_get(st, &parsed),
        "pipe_list" => tool_pipe_list(st),
        "pipe_get" => tool_pipe_get(st, &parsed),
        "pipe_save" => tool_pipe_save(st, &parsed),
        "pipe_run" => tool_pipe_run(st, &parsed),
        "pipe_runs" => tool_pipe_runs(st),
        "pipe_run_get" => tool_pipe_run_get(st, &parsed),
        "pipe_cancel" => tool_pipe_cancel(st, &parsed),
        "plan_save" => tool_plan_save(st, &parsed),
        "plan_approve" => tool_plan_approve(st, &parsed),
        "plan_revoke" => tool_plan_revoke(st, &parsed),
        "plan_list" => tool_plan_list(st, &parsed),
        "schedule_save" => tool_schedule_save(st, &parsed),
        "schedule_enable" => tool_schedule_enable(st, &parsed),
        "schedule_disable" => tool_schedule_disable(st, &parsed),
        "schedule_remove" => tool_schedule_remove(st, &parsed),
        "schedule_list" => tool_schedule_list(st),
        "schedule_get" => tool_schedule_get(st, &parsed),
        "schedule_run_now" => tool_schedule_run_now(st, &parsed),
        "capture_add" => tool_capture_add(st, &parsed),
        "capture_list" => tool_capture_list(st, &parsed),
        "capture_confirm" => tool_capture_confirm(st, &parsed),
        "flag_add" => tool_flag_add(st, &parsed),
        "flag_list" => tool_flag_list(st, &parsed),
        "flag_submit" => tool_flag_submit(st, &parsed),
        "flag_backfill" => tool_flag_backfill(st, &parsed),
        "channel_get" => tool_channel_get(st),
        "channel_set" => tool_channel_set(st, &parsed),
        "channel_test" => tool_channel_test(st),
        "rule_test" => tool_rule_test(st, &parsed),
        "rule_stats" => tool_rule_stats(st, &parsed),
        "payload_add" => tool_payload_add(st, &parsed),
        "payload_list" => tool_payload_list(st),
        "payload_remove" => tool_payload_remove(st, &parsed),
        "payload_serve" => tool_payload_serve(st, &parsed),
        "payload_status" => tool_payload_status(st),
        "script_run" => tool_script_run(st, &parsed),
        "intel_add" => tool_intel_add(st, &parsed),
        "intel_list" => tool_intel_list(st),
        "intel_search" => tool_intel_search(st, &parsed),
        "intel_match" => tool_intel_match(st, &parsed),
        "intel_remove" => tool_intel_remove(st, &parsed),
        "lang_list" => tool_lang_list(st),
        "bd_site_eval" => tool_bd_site_eval(st, &parsed),
        "bd_deploy" => tool_bd_deploy(st, &parsed),
        "capture_leverage" => tool_capture_leverage(st, &parsed),
        "diag_run" => tool_diag_run(st, &parsed),
        "recap_run" => tool_recap_run(st, &parsed),
        "dossier_export" => tool_dossier_export(st, &parsed),
        "event_list" => tool_event_list(st, &parsed),
        "cs_listen" => tool_cs_listen(st, &parsed),
        "cs_status" => tool_cs_status(st),
        "cs_list" => tool_cs_list(st),
        "cs_wait" => tool_cs_wait(st, &parsed),
        "cs_exec" => tool_cs_exec(st, &parsed),
        "cs_kill" => tool_cs_kill(st, &parsed),
        "cs_render" => tool_cs_render(st, &parsed),
        "cs_launch" => tool_cs_launch(st, &parsed),
        "" => {
            const ACTIONS: &[&str] = &[
                "status",
                "scan_start",
                "scan_status",
                "scan_cancel",
                "issue_list",
                "issue_get",
                "issue_feedback",
                "issue_rejudge",
                "target_list",
                "target_add",
                "target_disable",
                "target_enable",
                "target_remove",
                "target_select",
                "dataset_status",
                "dataset_init",
                "dataset_archive",
                "dataset_clear",
                "recon_run",
                "recon_list",
                "recon_get",
                "recon_diff",
                "recon_tables",
                "probe_run",
                "probe_get",
                "entry_add",
                "entry_list",
                "entry_get",
                "entry_update",
                "entry_probe",
                "entry_send",
                "entry_note",
                "entry_delete",
                "entry_exec",
                "act_list",
                "act_get",
                "act_run",
                "act_runs",
                "act_run_get",
                "pipe_list",
                "pipe_get",
                "pipe_save",
                "pipe_run",
                "pipe_runs",
                "pipe_run_get",
                "pipe_cancel",
                "plan_save",
                "plan_approve",
                "plan_revoke",
                "plan_list",
                "schedule_save",
                "schedule_enable",
                "schedule_disable",
                "schedule_remove",
                "schedule_list",
                "schedule_get",
                "schedule_run_now",
                "capture_add",
                "capture_list",
                "capture_confirm",
                "flag_add",
                "flag_list",
                "flag_submit",
                "flag_backfill",
                "channel_get",
                "channel_set",
                "channel_test",
                "rule_test",
                "rule_stats",
                "payload_add",
                "payload_list",
                "payload_remove",
                "payload_serve",
                "payload_status",
                "script_run",
                "intel_add",
                "intel_list",
                "intel_search",
                "intel_match",
                "intel_remove",
                "lang_list",
                "bd_site_eval",
                "bd_deploy",
                "capture_leverage",
                "diag_run",
                "recap_run",
                "dossier_export",
                "event_list",
                "cs_listen",
                "cs_status",
                "cs_list",
                "cs_wait",
                "cs_exec",
                "cs_kill",
                "cs_render",
                "cs_launch",
            ];
            NpToolResult::err(format!(
                "缺少 action 参数（{} 子动作：{}）",
                ACTIONS.len(),
                ACTIONS.join("/")
            ))
        }
        other => NpToolResult::err(format!("未知 action: {other}")),
    }
}

/// 工具分发（裸名；前缀在宿主侧拼装，插件内只见裸名）。
/// 双工具分区纪律（2026-12-07 批次四 D1 拍板）：attack 面 `action`（95 子
/// 动作）+ defense 面 `defense`（防守子动作独立生长——description 4000 字
/// 节帽装不下双翼全集，分区利于模型选型）；其余裸名一律诚实拒绝。
fn dispatch_tool(st: &PluginState, name: &str, args: &str) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    if let Some(frozen) = emergency_guard(st) {
        return NpToolResult::err(frozen);
    }
    match name {
        "action" => tool_action(st, args),
        "defense" => tool_defense(st, args),
        other => NpToolResult::err(format!(
            "未知工具裸名: {other}（双工具分区：action=攻击翼 / defense=防守翼，子动作经入参 action 分发）"
        )),
    }
}

/// 防守翼工具入口（defense 裸名——子动作分发；形态与 tool_action 同构）。
fn tool_defense(st: &PluginState, args_json: &str) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let parsed: serde_json::Value = match serde_json::from_str(args_json) {
        Ok(v) => v,
        Err(e) => return NpToolResult::err(format!("args 非法 JSON: {e}")),
    };
    let action = parsed.get("action").and_then(|v| v.as_str()).unwrap_or("");
    match action {
        "mon_baseline" => tool_mon_baseline(st, &parsed),
        "mon_scan" => tool_mon_scan(st, &parsed),
        "mon_status" => tool_mon_status(st),
        "mon_watch" => tool_mon_watch(st, &parsed),
        "mon_changes" => tool_mon_changes(st, &parsed),
        "bk_take" => tool_bk_take(st, &parsed),
        "bk_list" => tool_bk_list(st),
        "bk_restore" => tool_bk_restore(st, &parsed),
        "bk_policy" => tool_bk_policy(st, &parsed),
        "log_listen" => tool_log_listen(st, &parsed),
        "log_events" => tool_log_events(st, &parsed),
        "tap_listen" => tool_tap_listen(st, &parsed),
        "tap_events" => tool_tap_events(st, &parsed),
        "listen_status" => tool_listen_status(st),
        "exfil_watch" => tool_exfil_watch(st, &parsed),
        "exfil_scan" => tool_exfil_scan(st),
        "dj_summary" => tool_dj_summary(st),
        "disp_suspend" => tool_disp_suspend(st, &parsed),
        "disp_resume" => tool_disp_resume(st, &parsed),
        "disp_repush" => tool_disp_repush(st, &parsed),
        "disp_list" => tool_disp_list(st),
        "hd_audit" => tool_hd_audit(st),
        "hd_perms" => tool_hd_perms(st, &parsed),
        "hd_firewall" => tool_hd_firewall(st, &parsed),
        "hd_check" => tool_hd_check(st),
        "asset_push" => tool_asset_push(st, &parsed),
        "asset_remove" => tool_asset_remove(st, &parsed),
        "asset_list" => tool_asset_list(st),
        "hook_set" => tool_hook_set(st, &parsed),
        "hook_events" => tool_hook_events(st, &parsed),
        "" => {
            const ACTIONS: &[&str] = &[
                "mon_baseline",
                "mon_scan",
                "mon_status",
                "mon_watch",
                "mon_changes",
                "bk_take",
                "bk_list",
                "bk_restore",
                "bk_policy",
                "log_listen",
                "log_events",
                "tap_listen",
                "tap_events",
                "listen_status",
                "exfil_watch",
                "exfil_scan",
                "dj_summary",
                "disp_suspend",
                "disp_resume",
                "disp_repush",
                "disp_list",
                "hd_audit",
                "hd_perms",
                "hd_firewall",
                "hd_check",
                "asset_push",
                "asset_remove",
                "asset_list",
                "hook_set",
                "hook_events",
            ];
            NpToolResult::err(format!(
                "缺少 action 参数（{} 子动作：{}）",
                ACTIONS.len(),
                ACTIONS.join("/")
            ))
        }
        other => NpToolResult::err(format!("未知 defense action: {other}")),
    }
}

fn tool_mon_baseline(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st
        .engine
        .mon_baseline(args.get("root").and_then(|v| v.as_str()))
    {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_mon_scan(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st
        .engine
        .mon_scan(args.get("root").and_then(|v| v.as_str()))
    {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_mon_status(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.mon_status() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_mon_watch(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let Some(enabled) = args.get("enabled").and_then(|v| v.as_bool()) else {
        return NpToolResult::err("缺少必填布尔参数: enabled");
    };
    match st
        .engine
        .mon_watch(enabled, args.get("interval_secs").and_then(|v| v.as_u64()))
    {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_mon_changes(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(50);
    let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0);
    match st.engine.mon_changes(limit, offset) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_bk_take(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let paths = args
        .get("paths")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect::<Vec<_>>()
        })
        .filter(|v: &Vec<String>| !v.is_empty());
    match st
        .engine
        .bk_take(args.get("root").and_then(|v| v.as_str()), paths)
    {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_bk_list(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.bk_list() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_bk_restore(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let Some(paths) = args
        .get("paths")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect::<Vec<_>>()
        })
        .filter(|v: &Vec<String>| !v.is_empty())
    else {
        return NpToolResult::err("缺少必填数组参数: paths（恢复条目相对路径表）");
    };
    match st
        .engine
        .bk_restore(paths, args.get("version").and_then(|v| v.as_u64()))
    {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_bk_policy(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st
        .engine
        .bk_policy(args.get("keep").and_then(|v| v.as_u64()).map(|v| v as u32))
    {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_log_listen(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let Some(enabled) = args.get("enabled").and_then(|v| v.as_bool()) else {
        return NpToolResult::err("缺少必填布尔参数: enabled");
    };
    let paths = args.get("paths").and_then(|v| v.as_array()).map(|a| {
        a.iter()
            .filter_map(|x| x.as_str().map(|s| s.to_string()))
            .collect::<Vec<_>>()
    });
    match st.engine.log_listen(enabled, paths) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_log_events(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(50);
    let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0);
    match st.engine.log_events(limit, offset) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_tap_listen(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let Some(enabled) = args.get("enabled").and_then(|v| v.as_bool()) else {
        return NpToolResult::err("缺少必填布尔参数: enabled");
    };
    // 端口越档 loud 拒（as u16 静默回绕会把 65536 变成 0——临时端口槽）。
    let port = match args.get("listen_port").and_then(|v| v.as_u64()) {
        None => None,
        Some(v) if v <= u16::MAX as u64 => Some(v as u16),
        Some(v) => {
            return NpToolResult::err(format!("listen_port 越档（0..=65535）: {v}"));
        }
    };
    match st.engine.tap_listen(
        enabled,
        args.get("bind").and_then(|v| v.as_str()),
        port,
        args.get("upstream").and_then(|v| v.as_str()),
    ) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_tap_events(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(50);
    let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0);
    match st.engine.tap_events(limit, offset) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_listen_status(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.listen_status() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_exfil_watch(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let Some(enabled) = args.get("enabled").and_then(|v| v.as_bool()) else {
        return NpToolResult::err("缺少必填布尔参数: enabled");
    };
    match st
        .engine
        .exfil_watch(enabled, args.get("pattern").and_then(|v| v.as_str()))
    {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_exfil_scan(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.exfil_scan() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_dj_summary(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.dj_summary() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

/// paths 数组参数解析（disp_*/hd_perms 新族共用——缺席/空 = None 交由
/// 调用方报缺参；值只收字符串元素）。
fn tool_paths_arg(args: &serde_json::Value) -> Option<Vec<String>> {
    let v: Vec<String> = args
        .get("paths")
        .and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(|t| t.to_string()))
                .collect()
        })
        .unwrap_or_default();
    if v.is_empty() { None } else { Some(v) }
}

fn tool_disp_suspend(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let Some(paths) = tool_paths_arg(args) else {
        return NpToolResult::err("缺少必填数组参数: paths（挂起条目相对路径表）");
    };
    match st
        .engine
        .disp_suspend(paths, args.get("ttl_secs").and_then(|v| v.as_u64()))
    {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_disp_resume(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let Some(paths) = tool_paths_arg(args) else {
        return NpToolResult::err("缺少必填数组参数: paths（恢复条目相对路径表）");
    };
    match st.engine.disp_resume(paths) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_disp_repush(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let Some(paths) = tool_paths_arg(args) else {
        return NpToolResult::err("缺少必填数组参数: paths（复现重推条目相对路径表）");
    };
    match st
        .engine
        .disp_repush(paths, args.get("version").and_then(|v| v.as_u64()))
    {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_disp_list(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.disp_list() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_hd_audit(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.hd_audit() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_hd_perms(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let Some(paths) = tool_paths_arg(args) else {
        return NpToolResult::err("缺少必填数组参数: paths（权限收紧目标相对路径表）");
    };
    match st
        .engine
        .hd_perms(paths, args.get("dry_run").and_then(|v| v.as_bool()))
    {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_hd_firewall(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let parse_ports = |key: &str| -> Result<Vec<u16>, String> {
        match args.get(key).and_then(|v| v.as_array()) {
            None => Ok(Vec::new()),
            Some(a) => a
                .iter()
                .map(|x| {
                    x.as_u64()
                        .and_then(|n| u16::try_from(n).ok())
                        .ok_or_else(|| format!("{key} 含非法端口值（须 0..=65535 整数）: {x}"))
                })
                .collect(),
        }
    };
    let ports = match parse_ports("ports") {
        Ok(v) => v,
        Err(e) => return NpToolResult::err(e),
    };
    let allow = match parse_ports("allow_ports") {
        Ok(v) => v,
        Err(e) => return NpToolResult::err(e),
    };
    match st.engine.hd_firewall(ports, allow) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_hd_check(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.hd_check() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_asset_push(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let Some(lang) = args.get("lang").and_then(|v| v.as_str()) else {
        return NpToolResult::err("缺少必填字符串参数: lang（哨兵语言）");
    };
    match st.engine.asset_push(
        lang,
        args.get("path").and_then(|v| v.as_str()),
        args.get("recon_id").and_then(|v| v.as_str()),
        args.get("name").and_then(|v| v.as_str()),
    ) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_asset_remove(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let Some(paths) = tool_paths_arg(args) else {
        return NpToolResult::err("缺少必填数组参数: paths（哨兵路径表）");
    };
    match st.engine.asset_remove(paths) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_asset_list(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.asset_list() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_hook_set(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let Some(paths) = tool_paths_arg(args) else {
        return NpToolResult::err("缺少必填数组参数: paths（哨兵路径表）");
    };
    let rules = match args.get("rules").and_then(|v| v.as_array()) {
        None => Ok(None),
        Some(a) => a
            .iter()
            .map(|x| {
                x.as_str()
                    .map(|s| s.to_string())
                    .ok_or_else(|| format!("rules 含非字符串项（kind:needle 复合串）: {x}"))
            })
            .collect::<Result<Vec<String>, String>>()
            .map(Some),
    };
    let rules = match rules {
        Ok(v) => v,
        Err(e) => return NpToolResult::err(e),
    };
    match st
        .engine
        .hook_set(paths, args.get("mode").and_then(|v| v.as_str()), rules)
    {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

fn tool_hook_events(st: &PluginState, args: &serde_json::Value) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    match st.engine.hook_events(
        tool_paths_arg(args),
        args.get("limit").and_then(|v| v.as_u64()).unwrap_or(50),
    ) {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
}

// ---------------------------------------------------------------------------
// 生命周期导出（7 符号必备）
// ---------------------------------------------------------------------------

/// 读 ABI 版本（双向闸：必须等于宿主侧 NATIVE_PLUGIN_ABI_VERSION）。
#[unsafe(no_mangle)]
pub extern "C" fn np_abi_version() -> u32 {
    native_plugin::NATIVE_PLUGIN_ABI_VERSION
}

/// 初始化：deref-copy 宿主 vtable + 自读配置 + Box::leak 状态。返回 0 = 成功。
///
/// 自读配置纪律（裁决 c）：先经 vtable `get_plugin_owned_config_dir` 解析
/// 自有目录（host 未接线 = None，诚实降级默认档），再读 `<dir>/config.json`
/// ——缺席 = 默认档；存在但损坏（非法 JSON / 非对象）= **fail-closed 拒载**
/// （返回 NP_ERR_INTERNAL，宿主侧装载失败日志可见，坏配置不静默吞掉）。
///
/// # Safety
///
/// `host` 指向调用期有效的 HostServices（本函数内 deref-copy）；
/// `config_json` 调用期有效，不接管。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_init(host: *const HostServices, config_json: *const c_char) -> c_int {
    guard_code(|| {
        let Some(host_ref) = (if host.is_null() {
            None
        } else {
            Some(unsafe { &*host })
        }) else {
            return NP_ERR_INVALID_ARG;
        };
        let config = unsafe { read_c(config_json) }.unwrap_or_default();
        // 装载配置必须是合法 JSON（roster 层默认 "{}"；坏输入早失败）。
        if !serde_json::from_str::<serde_json::Value>(&config)
            .map(|v| v.is_object())
            .unwrap_or(false)
        {
            return NP_ERR_INVALID_ARG;
        }
        // deref-copy vtable（契约：传入指针只在调用期有效）→ leak 存活。
        let copied: &'static HostServices = Box::leak(Box::new(*host_ref));
        // 自有配置目录解析（v3 尾插函数；None 槽 = host 未接线）。
        let config_dir = copied.get_plugin_owned_config_dir.and_then(|f| {
            let name = CString::new(PLUGIN_NAME).ok()?;
            let mut buf = vec![0 as c_char; 4096];
            let n = f(name.as_ptr(), buf.as_mut_ptr(), buf.len());
            if n <= 0 {
                // 负数 = host 侧错误码（-1/-2/-3/-4）；0 = 空路径同样不可用。
                // 运行态投影诚实 null，不 fail init（配置缺席 ≠ 环境损坏）。
                return None;
            }
            let bytes: Vec<u8> = buf[..n as usize].iter().map(|&c| c as u8).collect();
            String::from_utf8(bytes).ok()
        });
        // 自读配置（缺席 = 默认档；损坏 = fail-closed 拒载）。
        let mut own_config_bytes = 0usize;
        if let Some(dir) = &config_dir {
            let path = std::path::Path::new(dir).join("config.json");
            if let Ok(raw) = std::fs::read_to_string(&path) {
                let parsed: Option<serde_json::Value> =
                    serde_json::from_str(raw.trim_start_matches('\u{feff}')).ok();
                if !parsed.is_some_and(|v| v.is_object()) {
                    return NP_ERR_INTERNAL; // 拒载：坏配置必须被人看见
                }
                own_config_bytes = raw.len();
            }
        }
        // 数据目录解析（get_plugin_data_dir 与 owned_config_dir 同形签名；
        // None 槽 = host 未接线——引擎空库构造，动作面诚实报错不炸 init）。
        let data_dir = copied.get_plugin_data_dir.and_then(|f| {
            let name = CString::new(PLUGIN_NAME).ok()?;
            let mut buf = vec![0 as c_char; 4096];
            let n = f(name.as_ptr(), buf.as_mut_ptr(), buf.len());
            if n <= 0 {
                // 负数 = host 侧错误码；0 = 空路径同样不可用。诚实 null。
                return None;
            }
            let bytes: Vec<u8> = buf[..n as usize].iter().map(|&c| c as u8).collect();
            String::from_utf8(bytes).ok()
        });
        // 急停旗标：PluginState 与引擎共享同一 Arc（单一真相源）。
        let emergency = Arc::new(AtomicBool::new(false));
        // 引擎装配（数据树 ensure + 缓存/账本装载注记在 Engine::new 内——
        // 派生数据损坏只注记不拒载；工作产物损坏 fail-loud 在消费点）。
        let engine = engine::Engine::new(
            copied,
            config_dir.clone().map(PathBuf::from),
            data_dir.clone().map(PathBuf::from),
            emergency.clone(),
        );
        let _ = STATE.set(PluginState {
            engine,
            emergency,
            started_at: parking_lot::Mutex::new(None),
            config_dir,
            data_dir,
            own_config_bytes,
            init_config: parking_lot::Mutex::new(config),
        });
        NP_OK
    })
}

/// 启动常驻服务（记录运行起点 + 引擎重入研判：中断扫描 sweep 补记 +
/// 待研判议题续跑——幂等，OnceLock 闸）。
#[unsafe(no_mangle)]
pub extern "C" fn np_start() -> c_int {
    guard_code(|| {
        if let Some(st) = state() {
            *st.started_at.lock() = Some(Instant::now());
            st.engine.on_start();
        }
        NP_OK
    })
}

/// 停止常驻服务（gateway 停机链；estop 不走这里）。
#[unsafe(no_mangle)]
pub extern "C" fn np_stop() -> c_int {
    NP_OK
}

/// 运行态 JSON（宿主只透传不解析；np_free_string 归还）。
///
/// # Safety
///
/// 返回指针归宿主所有。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_status() -> *mut c_char {
    guard_ptr(|| {
        let Some(st) = state() else {
            return std::ptr::null_mut();
        };
        alloc_json(&status_payload(st).to_string())
    })
}

/// 优雅停机（幂等；P0.5 无需清理面——句柄进程生命周期，shutdown 后再调 =
/// 插件侧幂等承接）。
#[unsafe(no_mangle)]
pub extern "C" fn np_shutdown() -> c_int {
    guard_code(|| NP_OK)
}

/// 急停通知（on: 非 0 = 冻结 / 0 = 解除）。0 = 已兑现（通知即移交责任）。
#[unsafe(no_mangle)]
pub extern "C" fn np_emergency_stop(on: c_int) -> c_int {
    guard_code(|| {
        let Some(st) = state() else {
            return NP_ERR_INTERNAL;
        };
        st.emergency.store(on != 0, Ordering::Release);
        NP_OK
    })
}

/// 纯轨身份符号（P0.7：`np_plugin_name` 可选契约符号——纯轨装载闸必读，
/// 混合轨不消费）。返回裸身份名（= 工具前缀）；经 np_free_string 归还。
/// 不依赖 init 态（装载闸在 np_init 之前读——身份核验先于一切副作用）。
///
/// # Safety
///
/// 返回指针归宿主所有。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_plugin_name() -> *mut c_char {
    guard_ptr(|| match CString::new(PLUGIN_NAME) {
        Ok(s) => s.into_raw(),
        Err(_) => std::ptr::null_mut(),
    })
}

// ---------------------------------------------------------------------------
// UI 面（v2 契约，P0.7 自升级）：np_ui_manifest / np_ui_resource 双导出
// ---------------------------------------------------------------------------

/// UI 清单 JSON（宿主侧 parse_ui_manifest 解析校验；装载期调用一次缓存）。
/// 17 分区 = P1 批次 D 版面 + 行动记录页（home/overview 独立 + WEB 方向组
/// 六枚连续 + 防守独立组八项连续 + settings——宿主 shell 按 group 字段连续
/// 分区归组，组序 = 首现序）。`ui_tool_scope: "write"` 与工具面自洽（写类
/// 子动作 scan_start/scan_cancel/issue_feedback/issue_rejudge 在场——诚实
/// 声明）。灰置分区（批次二/三/四点亮）在 `ui/framework.js` 渲染器实现
/// 占位说明卡——NpUiSection 契约无 disabled 字段，宿主 shell 零 diff 不能
/// 灰导航。分区 id 同时是页面 hash 路由键与 `ui/framework.js` SECTIONS
/// 注册表键——两处必须同步（ui_tests 钉住）。
const UI_MANIFEST_JSON: &str = r#"{
  "version": "0.7.0",
  "title": "勾陈上宫天皇大帝系统",
  "nav_label": "勾陈系统",
  "ui_tool_scope": "write",
  "sections": [
    {"id": "home", "label": "首页", "icon": "⌂", "entry": true},
    {"id": "overview", "label": "总览", "icon": "▤"},
    {"id": "web_recon", "label": "信息收集", "icon": "⌕", "group": "WEB"},
    {"id": "web_detect", "label": "检测研判", "icon": "⚖", "group": "WEB"},
    {"id": "web_action", "label": "攻击行动", "icon": "⚔", "group": "WEB"},
    {"id": "web_flag", "label": "得分物", "icon": "⚑", "group": "WEB"},
    {"id": "web_cs", "label": "回连", "icon": "☎", "group": "WEB"},
    {"id": "web_records", "label": "行动记录", "icon": "❑", "group": "WEB"},
    {"id": "defense_monitor", "label": "文件监控", "icon": "◉", "group": "防守", "badge": ""},
    {"id": "defense_traffic", "label": "流量与日志", "icon": "≋", "group": "防守", "badge": ""},
    {"id": "defense_handle", "label": "处置", "icon": "✚", "group": "防守", "badge": ""},
    {"id": "defense_harden", "label": "加固", "icon": "▲", "group": "防守", "badge": ""},
    {"id": "defense_backup", "label": "备份恢复", "icon": "⟲", "group": "防守", "badge": ""},
    {"id": "defense_asset", "label": "现场件", "icon": "▣", "group": "防守", "badge": ""},
    {"id": "defense_hook", "label": "hook", "icon": "➹", "group": "防守", "badge": ""},
    {"id": "defense_judge", "label": "防守研判视图", "icon": "☰", "group": "防守", "badge": ""},
    {"id": "settings", "label": "设置", "icon": "⚙", "group": "配置"}
  ]
}"#;

/// 页面框架资源（编译期内嵌——单 DLL 零外部文件裁决；`ui/` 目录只是
/// 源码组织形态，不随产物分发）。index.html 是模板：`__NP_SNAPSHOT__`
/// 占位符服务端渲染时替换为现取快照（每请求重取——刷新页面即新快照），
/// `__GCUI_VER__` 占位符取 manifest version 单一真相源（占位符与页面
/// 全局名 GCUI_VERSION 不同形——变量名内嵌占位符会被全局替换吃掉）。
const UI_INDEX_TEMPLATE: &str = include_str!("../ui/index.html");
const UI_FRAMEWORK_CSS: &str = include_str!("../ui/framework.css");
const UI_FRAMEWORK_JS: &str = include_str!("../ui/framework.js");

/// manifest version（页面顶栏展示 + 宿主 cache-bust `?v=` 参数的单一真相
/// 源：从 UI_MANIFEST_JSON 现解析，两处永不漂移）。
fn ui_version() -> &'static str {
    static V: OnceLock<String> = OnceLock::new();
    V.get_or_init(|| {
        native_plugin::parse_ui_manifest(UI_MANIFEST_JSON)
            .map(|m| m.version)
            .unwrap_or_default()
    })
}

/// 快照嵌入脚本（整赋值语句——模板占位符 `__NP_SNAPSHOT__` 与页面全局名
/// `window.__NP_STATUS__` 不同形，避免变量名内嵌占位符被全局替换吃掉）：
/// JSON 里的 `<` 转义为 `<`（合法 JSON 转义）——路径/字段值里出现
/// `</script>` 也不会断开脚本标签（嵌入面 XSS 纵深）。
fn snapshot_script(json: &str) -> String {
    format!("window.__NP_STATUS__ = {};", json.replace('<', "\\u003c"))
}

/// 服务端渲染 index.html：现取 `np_status` 快照嵌 `window.__NP_STATUS__`。
fn ui_index_html() -> String {
    let snapshot = state()
        .map(status_payload)
        .map(|v| v.to_string())
        .unwrap_or_else(|| "null".to_string());
    UI_INDEX_TEMPLATE
        .replace("__GCUI_VER__", ui_version())
        .replace("__NP_SNAPSHOT__", &snapshot_script(&snapshot))
}

/// 资源名 → NpUiResource JSON 信封（base64 上行）；未知名 = None（宿主 404）。
fn ui_resource_payload(name: &str) -> Option<String> {
    let (mime, body): (&str, String) = match name {
        "index.html" => ("text/html", ui_index_html()),
        "framework.css" => ("text/css", UI_FRAMEWORK_CSS.to_string()),
        "framework.js" => ("application/javascript", UI_FRAMEWORK_JS.to_string()),
        _ => return None,
    };
    use base64::Engine as _;
    let envelope = native_plugin::NpUiResource {
        mime: mime.to_string(),
        data_base64: base64::engine::general_purpose::STANDARD.encode(body),
    };
    Some(serde_json::to_string(&envelope).unwrap_or_default())
}

/// UI 清单 JSON（宿主装载期调用一次缓存；进程生命周期稳定）。
///
/// # Safety
///
/// 返回指针归宿主所有，经 np_free_string 归还。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_ui_manifest() -> *mut c_char {
    guard_ptr(|| alloc_json(UI_MANIFEST_JSON))
}

/// 取一个 UI 资源（mime + base64 信封）。未知名 = NULL（宿主诚实 404）。
///
/// # Safety
///
/// `name` 调用期有效；返回指针归宿主所有。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_ui_resource(name: *const c_char) -> *mut c_char {
    guard_ptr(|| {
        let Some(name) = (unsafe { read_c(name) }) else {
            return std::ptr::null_mut();
        };
        match ui_resource_payload(&name) {
            Some(json) => alloc_json(&json),
            None => std::ptr::null_mut(),
        }
    })
}

// ---------------------------------------------------------------------------
// 工具面导出（5 符号可选；v1 同步-only = 3 符号，job 符号缺席见模块 doc）
// ---------------------------------------------------------------------------

/// 工具声明清单 JSON。
///
/// # Safety
///
/// 返回指针归宿主所有，经 np_free_string 归还。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_tools_list() -> *mut c_char {
    guard_ptr(|| alloc_json(TOOLS_LIST_JSON))
}

/// 执行一个裸名工具。返回 NpToolResult JSON 信封。
///
/// # Safety
///
/// `name`/`args_json`/`ctx_json` 调用期有效；返回指针归宿主所有。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_tool_execute(
    name: *const c_char,
    args_json: *const c_char,
    ctx_json: *const c_char,
) -> *mut c_char {
    guard_ptr(|| {
        let Some(st) = state() else {
            return alloc_json(
                &serde_json::to_string(&native_plugin::NpToolResult::err(
                    "插件未初始化（np_init 未被调）",
                ))
                .unwrap_or_default(),
            );
        };
        // let-else 的 scrutinee 含块表达式（unsafe{}）必须括号包裹——
        // 否则右花括号被解析为 let-else 块尾（rustc loud 拒）。
        let Some(name) = (unsafe { read_c(name) }) else {
            return std::ptr::null_mut(); // NP_ERR_INVALID_ARG 形态（FFI 级）
        };
        let args = unsafe { read_c(args_json) }.unwrap_or_else(|| "{}".to_string());
        // ctx_json 只读透传（契约：NpToolContext 投影，无凭据）——P0.5
        // 无会话语义消费面，P1 工具按需读取。
        let _ctx = unsafe { read_c(ctx_json) }.unwrap_or_default();
        let result = dispatch_tool(st, &name, &args);
        alloc_json(&serde_json::to_string(&result).unwrap_or_default())
    })
}

/// 释放插件分配的字符串（工具面在场时必备——宿主归还内存的唯一途径）。
///
/// # Safety
///
/// `ptr` 必须是本插件分配的指针（alloc_json/into_raw 产物）。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_free_string(ptr: *mut c_char) {
    if !ptr.is_null() {
        unsafe {
            drop(CString::from_raw(ptr));
        }
    }
}

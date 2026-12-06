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
    "description": "勾陈统一行动入口（单一工具，按 action 子动作分发：status=运行态查询；scan_start=发起本机扫描返回 scan_id；scan_status=查扫描进度统计；scan_cancel=取消运行中扫描；issue_list=议题清单（可按状态/层别/目标过滤分页）；issue_get=议题详情与研判九字段结论；issue_feedback=操作员反馈三值（false_positive 误报标记 / whitelist 豁免加白 / miss_judged 漏报改判，支持 issue_ids 批量）；issue_rejudge=失效该议题内容缓存并重研判；target_list=目标花名册与当前目标；target_add=接入远端目标（名称+host）；target_disable=禁用目标（停调度）；target_enable=启用目标（禁用的逆转移，幂等）；target_remove=移除目标（软删留档，终态）；target_select=选定当前目标；dataset_status=数据集状态与赛后边界；dataset_init=开赛初始化（归档旧树重建新数据集）；dataset_archive=赛后归档（调度闸关闭读面照常）；dataset_clear=归档区清场；recon_run=本机结构侦察（walk 扫描根产快照：指纹识别/敏感检查单/文件清单基料）；recon_list=侦察快照清单；recon_get=侦察快照详情；recon_diff=快照结构 diff（对照基线看新增/移除/变更）；recon_tables=侦察数据面直读（指纹表/检查单/端口族表/双平台命令表）；probe_run=远端目标服务面探测（TCP 三态+banner+基线 diff 命中报重置疑似）；probe_get=探测报告读取（最新+史册摘要）；entry_add=接入入口/后门句柄（kind+title+url+method+headers+body+trigger；探活绑定指纹落定）；entry_list=入口清单（按目标/形态过滤；列表面不出 headers 与注记史）；entry_get=入口详情（全量字段）；entry_update=编辑入口（探活绑定场变更→探活态重置 unknown）；entry_probe=入口探活（真实 HTTP 请求，任何响应=alive；estop/赛后闸罩）；entry_send=请求编辑器重发（entry_id 预填自由覆盖；结果只回预览不落盘不改探活态）；entry_note=入口注记/认领（注记追加史≤50 条；claim 单向认领）；entry_delete=删除入口（硬删，缺席诚实拒）；capture_add=缴获入库（base64 内容落语料旁车文件；名 sanitize；≤256KB）；capture_list=缴获清单（按目标）；capture_confirm=缴获确认转入口（origin=capture 留痕；一缴获一入口，重复确认诚实拒）；flag_add=收割登记得分物入台账（content 短串 ≤256 字符；同目标同内容去重）；flag_list=得分物台账（按目标过滤+状态计数汇总）；flag_submit=提交得分物到计分平台（flag_ids 显式批量或缺省当前目标全部可提交；estop/赛后闸罩；传输失败重试帽 3 耗尽转 failed；任何 HTTP 响应=submitted，裁定归平台）；channel_get=提交通道读取（缺席=未配置）；channel_set=提交通道配置（url/method/headers/body/vault 别名/超时；url 或 body 至少一处必须带 {flag} 占位符；selfcheck_submit=true 顺手自检）；channel_test=试提交自检（金丝雀 GOUCHEN_SELFCHECK_* 渲染模板真发一单；不碰 flag 台账；结论写回通道）；rule_test=规则试跑（sample 过规则集报命中不落议题；rules_json 缺席=当前合并集、在场=草案）；rule_stats=规则调优统计（按规则聚合命中数/误报数/加白数——议题库账面）)",
    "parameters": {
      "type": "object",
      "properties": {
        "action": {
          "type": "string",
          "description": "子动作名",
          "enum": ["status", "scan_start", "scan_status", "scan_cancel", "issue_list", "issue_get", "issue_feedback", "issue_rejudge", "target_list", "target_add", "target_disable", "target_enable", "target_remove", "target_select", "dataset_status", "dataset_init", "dataset_archive", "dataset_clear", "recon_run", "recon_list", "recon_get", "recon_diff", "recon_tables", "probe_run", "probe_get", "entry_add", "entry_list", "entry_get", "entry_update", "entry_probe", "entry_send", "entry_note", "entry_delete", "capture_add", "capture_list", "capture_confirm", "flag_add", "flag_list", "flag_submit", "channel_get", "channel_set", "channel_test", "rule_test", "rule_stats"]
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
          "description": "issue_feedback 可选：反馈注记（落规则增量文件）；entry_note 可选：入口注记（追加史，≤200 字符）"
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
          "description": "issue_list 可选：分页大小（默认 50，帽 500）"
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
          "description": "recon_get/recon_diff 必填：侦察快照 id"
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
          "description": "entry_get/entry_update/entry_probe/entry_note/entry_delete 必填；entry_send 可选（缺省场从入口字段预填）"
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
          "description": "entry_add/entry_update 可选必填场（http(s) 形态 ≤512 字符）；capture_confirm/entry_send 必填（entry_send 无 entry_id 预填时）；channel_set 可选（提交端点，空=清除配置；可带 {flag}/{target}/{token} 占位符）"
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
        "claim": {
          "type": "boolean",
          "description": "entry_note 可选：认领入口（单向；true=已认领）"
        },
        "capture_id": {
          "type": "string",
          "description": "capture_confirm 必填：缴获 id"
        },
        "content_b64": {
          "type": "string",
          "description": "capture_add 必填：缴获内容 base64（解码后 ≤256KB 且非空）"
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
          "description": "channel_set 可选：提交超时秒（0=缺省 15；帽 60）"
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
        let v = st.engine.entry_add(
            opt_str(args, "target_id")?,
            req_str(args, "kind")?,
            req_str(args, "title")?,
            req_str(args, "url")?,
            opt_str(args, "method")?,
            headers,
            opt_str(args, "body")?,
            opt_str(args, "trigger_template")?,
        )?;
        Ok(serde_json::json!({ "added": true, "entry": v }))
    };
    match run() {
        Ok(v) => NpToolResult::ok(v.to_string()),
        Err(e) => NpToolResult::err(e),
    }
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
        let v = st.engine.entry_update(
            req_str(args, "entry_id")?,
            opt_str(args, "title")?,
            opt_str(args, "url")?,
            opt_str(args, "method")?,
            opt_headers(args)?,
            opt_str(args, "body")?,
            opt_str(args, "trigger_template")?,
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
        "capture_add" => tool_capture_add(st, &parsed),
        "capture_list" => tool_capture_list(st, &parsed),
        "capture_confirm" => tool_capture_confirm(st, &parsed),
        "flag_add" => tool_flag_add(st, &parsed),
        "flag_list" => tool_flag_list(st, &parsed),
        "flag_submit" => tool_flag_submit(st, &parsed),
        "channel_get" => tool_channel_get(st),
        "channel_set" => tool_channel_set(st, &parsed),
        "channel_test" => tool_channel_test(st),
        "rule_test" => tool_rule_test(st, &parsed),
        "rule_stats" => tool_rule_stats(st, &parsed),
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
                "capture_add",
                "capture_list",
                "capture_confirm",
                "flag_add",
                "flag_list",
                "flag_submit",
                "channel_get",
                "channel_set",
                "channel_test",
                "rule_test",
                "rule_stats",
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
/// 单工具纪律：清单恒一个 `action` 裸名，其余裸名一律诚实拒绝。
fn dispatch_tool(st: &PluginState, name: &str, args: &str) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    if let Some(frozen) = emergency_guard(st) {
        return NpToolResult::err(frozen);
    }
    match name {
        "action" => tool_action(st, args),
        other => NpToolResult::err(format!(
            "未知工具裸名: {other}（单工具纪律：只导出 action，子动作经入参 action 分发）"
        )),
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
/// 15 分区 = P1 批次 D 版面（home/overview 独立 + WEB 方向组四枚连续 +
/// 防守独立组八项连续 + settings——宿主 shell 按 group 字段连续分区归组，
/// 组序 = 首现序）。`ui_tool_scope: "write"` 与工具面自洽（写类子动作
/// scan_start/scan_cancel/issue_feedback/issue_rejudge 在场——诚实声明）。
/// 灰置分区（批次二/三/四点亮）在 `ui/framework.js` 渲染器实现占位说明卡
/// ——NpUiSection 契约无 disabled 字段，宿主 shell 零 diff 不能灰导航。
/// 分区 id 同时是页面 hash 路由键与 `ui/framework.js` SECTIONS 注册表键
/// ——两处必须同步（ui_tests 钉住）。
const UI_MANIFEST_JSON: &str = r#"{
  "version": "0.6.0",
  "title": "勾陈上宫天皇大帝系统",
  "nav_label": "勾陈系统",
  "ui_tool_scope": "write",
  "sections": [
    {"id": "home", "label": "首页", "icon": "⌂", "entry": true},
    {"id": "overview", "label": "总览", "icon": "▤"},
    {"id": "web_recon", "label": "信息收集", "icon": "⌕", "group": "WEB"},
    {"id": "web_detect", "label": "检测研判", "icon": "⚖", "group": "WEB"},
    {"id": "web_action", "label": "攻击行动", "icon": "⚔", "group": "WEB", "badge": "三"},
    {"id": "web_flag", "label": "得分物", "icon": "⚑", "group": "WEB"},
    {"id": "defense_monitor", "label": "文件监控", "icon": "◉", "group": "防守", "badge": "四"},
    {"id": "defense_traffic", "label": "流量与日志", "icon": "≋", "group": "防守", "badge": "四"},
    {"id": "defense_handle", "label": "处置", "icon": "✚", "group": "防守", "badge": "四"},
    {"id": "defense_harden", "label": "加固", "icon": "▲", "group": "防守", "badge": "四"},
    {"id": "defense_backup", "label": "备份恢复", "icon": "⟲", "group": "防守", "badge": "四"},
    {"id": "defense_asset", "label": "现场件", "icon": "▣", "group": "防守", "badge": "四"},
    {"id": "defense_hook", "label": "hook", "icon": "➹", "group": "防守", "badge": "四"},
    {"id": "defense_judge", "label": "防守研判视图", "icon": "☰", "group": "防守", "badge": "四"},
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

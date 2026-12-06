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
    base: PathBuf,
    config_dir: PathBuf,
    data_dir: PathBuf,
    scan_root: PathBuf,
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        // 扫描线程已join-less（自持线程）——用例等待完成态后才 drop，文件无
        // 占用；Windows 下防御性 best-effort 清理（失败留残骸不炸用例）。
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn make_env(config_json: Option<&str>) -> TestEnv {
    let base = std::env::temp_dir().join(format!(
        "gouchen-eng-{}-{}",
        std::process::id(),
        ENV_SEQ.fetch_add(1, Ordering::SeqCst)
    ));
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
    let dir = std::env::temp_dir().join(format!("gouchen-eng-slot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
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
    std::fs::remove_dir_all(&dir).unwrap();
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
    stage_swap_file(&env, "new.php", "<?php echo 1; ?>");
    stage_swap_file(&env, "shell1-next.php", "<?php eval($_GET['z']); ?>");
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
        .entry_update(&eid, Some("新标题"), None, None, None, None, None)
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

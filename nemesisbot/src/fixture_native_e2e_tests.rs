//! fixture-native-plugin 真装载 e2e（⑥：通用基建全链验证件）。
//!
//! 与 mock 单测（synth fn 指针）的分工：本文件全部走**真 DLL**——
//! `gated_load_at_path` 完整闸链（开关 + 签名 policy）→ dlopen → 双向
//! ABI 闸 → init/start → tools_list 解析 → agent 面注册（含 async 伴生
//! 三件套）→ 经 loop 注册表真执行 → estop 桥 watch→FFI 送达 → vtable
//! `llm_complete` 真调用（TestAIServer）+ usage 账本落库 → UI 面（v2）
//! 清单缓存 + 资源真链 + 未知/坏名诚实失败。
//!
//! # 诚实 SKIP 纪律
//!
//! - DLL 缺席（`plugins/fixture-native-plugin/target/release/` 未构建）=
//!   打印原因后 SKIP——构建产物不进 git，CI 未编夹具时不假红；可用
//!   `NEMESIS_FIXTURE_NATIVE_DLL` 显式指路。产物扩展名按平台
//!   （Windows=.dll / Unix=lib*.so），CI 两侧 workflow 各自现场构建。
//! - TestAIServer 缺席 = 仅 llm 真调用用例 SKIP（`NEMESIS_TESTAI_EXE`
//!   显式指路）；其余用例不依赖。
//!
//! # 全局态纪律
//!
//! - 装载注册表/插件 STATE 是进程级静态：`ensure_loaded` 幂等（装载链
//!   自带 LOAD_LOCK + 已装载快返回）；并行测试共享同一入口，无重复
//!   dlopen/双 init。
//! - llm 全局槽（invoker/estop gate）跨测试互踩 → 与
//!   `native_llm_bridge` vtable 单测同锁（[`crate::native_llm_bridge::
//!   LLM_SLOT_TEST_LOCK`]）串行；用例收尾摘槽不泄漏。

use std::ffi::CStr;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use nemesis_agent::context::RequestContext;
use nemesis_agent::r#loop::AgentLoop;
use nemesis_config::plugins_native::NativePluginId;
use nemesis_plugin::NativePluginHandle;

use crate::cabi_tool_bridge::{build_native_audit_logger, register_native_plugin_tools};
use crate::native_plugin_loader::{
    LoadedNativePlugin, NativeLoadOutcome, gated_load_at_path, loaded, spawn_estop_bridge,
};

const FIXTURE_NAME: &str = "plugin_fixture";
const PREFIX: &str = "fx";

/// 夹具 DLL 进程级单实例（STATE/emergency 旗标/job 注册表全在插件静态区）
/// ——本模块用例并行跑会互踩（estop 用例的冻结窗口会毒化并行的工具执行
/// 断言）。全部用例整用例持锁串行；current-thread runtime 跨 await 持
/// sync 锁无死锁面，串行是目的本身（各用例同款 allow 注记）。
static FIXTURE_E2E_SERIAL: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

// ---------------------------------------------------------------------------
// 跳过判定 + 夹具
// ---------------------------------------------------------------------------

/// 解析夹具 DLL（env 显式指路 > 仓库默认构建产物）。缺席 = None（调用方
/// 打印原因 SKIP）。产物扩展名按平台取（cdylib：Windows=.dll / Unix=lib*.so）。
fn resolve_fixture_dll() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("NEMESIS_FIXTURE_NATIVE_DLL") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    let file = if cfg!(windows) {
        "fixture_native_plugin.dll"
    } else {
        "libfixture_native_plugin.so"
    };
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../plugins/fixture-native-plugin/target/release/")
        .join(file);
    p.is_file().then_some(p)
}

/// 幂等装载（注册表已装载 = 直接取快照；否则完整闸链真装载）。
/// DLL 缺席返回 None；装载被拒 panic（真失败不静默）。
fn ensure_loaded() -> Option<LoadedNativePlugin> {
    let Some(dll) = resolve_fixture_dll() else {
        println!(
            "SKIP fixture e2e：夹具 DLL 缺席（先 cargo build --release --manifest-path \
             plugins/fixture-native-plugin/Cargo.toml，或设 NEMESIS_FIXTURE_NATIVE_DLL）"
        );
        return None;
    };
    if loaded(FIXTURE_NAME).is_none() {
        // 临时 config_dir/workspace 只在 np_init 时被消费（夹具自读归档），
        // 注册表条目常驻进程——临时目录 forget 保活避免悬挂。
        let tmp = tempfile::TempDir::new().unwrap();
        let outcome = gated_load_at_path(
            NativePluginId::NativeFixture,
            &dll,
            tmp.path(),
            tmp.path(),
            "{}",
            PREFIX,
        );
        std::mem::forget(tmp);
        let NativeLoadOutcome::Loaded(name) = outcome else {
            panic!("fixture DLL 在场但装载被拒: {outcome:?}");
        };
        assert_eq!(name, FIXTURE_NAME);
    }
    loaded(FIXTURE_NAME)
}

fn ctx() -> RequestContext {
    RequestContext::new("web", "chat-e2e", "tester", "agent:main:session:e2e")
}

/// 裸构造最小 loop（estop/security 全缺——本文件只验注册与工具执行面）。
fn stub_loop() -> AgentLoop {
    struct NeverProvider;
    #[async_trait::async_trait]
    impl nemesis_agent::r#loop::LlmProvider for NeverProvider {
        async fn chat(
            &self,
            _model: &str,
            _messages: Vec<nemesis_agent::r#loop::LlmMessage>,
            _options: Option<nemesis_agent::types::ChatOptions>,
            _tools: Vec<nemesis_agent::types::ToolDefinition>,
        ) -> Result<nemesis_agent::r#loop::LlmResponse, String> {
            Err("fixture e2e never chats".to_string())
        }
    }
    AgentLoop::new(
        Box::new(NeverProvider),
        nemesis_agent::types::AgentConfig {
            model: "fixture-e2e-stub".to_string(),
            ..Default::default()
        },
    )
}

/// 从受理文案抠 job_id（`…job_id=job-N。…`）。
fn extract_job_id(acceptance: &str) -> String {
    let start = acceptance.find("job_id=").expect("受理文案缺 job_id=") + "job_id=".len();
    let end = acceptance[start..]
        .find(|c: char| c == '。' || c.is_whitespace())
        .map_or(acceptance.len(), |i| start + i);
    acceptance[start..end].to_string()
}

/// 经 loop 注册表取工具并执行（agent face 真路径）。
async fn run_tool(loop_ref: &AgentLoop, full_name: &str, args: &str) -> Result<String, String> {
    let tool = {
        let guard = loop_ref.tools();
        guard
            .get(full_name)
            .cloned()
            .unwrap_or_else(|| panic!("工具 {full_name} 未注册"))
    };
    tool.execute(args, &ctx()).await
}

// ---------------------------------------------------------------------------
// ① 装载全链 + agent 面注册 + 同步工具真执行
// ---------------------------------------------------------------------------

#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn load_register_and_sync_tools_execute() {
    let _serial = FIXTURE_E2E_SERIAL.lock();
    let Some(plugin) = ensure_loaded() else {
        return;
    };
    assert_eq!(plugin.prefix, PREFIX);
    assert_eq!(
        plugin.abi_version,
        nemesis_plugin::NATIVE_PLUGIN_ABI_VERSION
    );
    let names: Vec<&str> = plugin.tools.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "echo_upper",
            "exec_echo",
            "slow_sum",
            "always_fails",
            "panic_tool",
            "llm_echo"
        ]
    );

    // agent 面注册：6 工具 + async 在场 → 伴生 job 三件套 = 9。
    let home = tempfile::TempDir::new().unwrap();
    let mut loop_ref = stub_loop();
    let registered = register_native_plugin_tools(
        &mut loop_ref,
        &plugin,
        &home.path().to_string_lossy(),
        build_native_audit_logger(home.path()),
    );
    assert_eq!(registered, 9);
    for t in [
        "fx_echo_upper",
        "fx_exec_echo",
        "fx_slow_sum",
        "fx_always_fails",
        "fx_panic_tool",
        "fx_llm_echo",
        "fx_job_output",
        "fx_job_wait",
        "fx_job_cancel",
    ] {
        assert!(loop_ref.tools().contains_key(t), "工具 {t} 未注册");
    }

    // 同步真执行：确定性 oracle（大写）+ 业务失败 → Err。
    let out = run_tool(&loop_ref, "fx_echo_upper", r#"{"text":"hello"}"#)
        .await
        .expect("echo_upper 必须成功");
    assert_eq!(out, "HELLO");
    let err = run_tool(&loop_ref, "fx_always_fails", "{}")
        .await
        .expect_err("always_fails 必须失败");
    assert!(err.contains("fixture 故意失败"), "实际: {err}");
}

// ---------------------------------------------------------------------------
// ② panic 遏制：插件侧导出内 catch_unwind → 结构化错误，gateway 不倒
// ---------------------------------------------------------------------------

#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn panic_tool_contained_and_gateway_survives() {
    let _serial = FIXTURE_E2E_SERIAL.lock();
    let Some(plugin) = ensure_loaded() else {
        return;
    };
    let home = tempfile::TempDir::new().unwrap();
    let mut loop_ref = stub_loop();
    register_native_plugin_tools(&mut loop_ref, &plugin, &home.path().to_string_lossy(), None);

    let err = run_tool(&loop_ref, "fx_panic_tool", "{}")
        .await
        .expect_err("panic_tool 必须返回结构化错误（遏制后）");
    assert!(
        err.contains("catch_unwind"),
        "遏制说明必须在错误文案里（可观测），实际: {err}"
    );
    // gateway 存活：同一 loop 后续工具照常执行。
    let out = run_tool(&loop_ref, "fx_echo_upper", r#"{"text":"still-alive"}"#)
        .await
        .expect("panic 后 gateway 必须存活");
    assert_eq!(out, "STILL-ALIVE");
}

// ---------------------------------------------------------------------------
// ③ 异步 job 全链：受理 → output 单查 → wait 收尾 → cancel 尽力兑现
// ---------------------------------------------------------------------------

#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn async_job_full_chain_with_companions() {
    let _serial = FIXTURE_E2E_SERIAL.lock();
    let Some(plugin) = ensure_loaded() else {
        return;
    };
    let home = tempfile::TempDir::new().unwrap();
    let mut loop_ref = stub_loop();
    register_native_plugin_tools(&mut loop_ref, &plugin, &home.path().to_string_lossy(), None);

    // 受理（异步 → job_id + 伴生工具指引文案）。
    let accept = run_tool(&loop_ref, "fx_slow_sum", r#"{"a":2,"b":40,"ms":100}"#)
        .await
        .expect("slow_sum 受理必须成功");
    assert!(accept.contains("已受理为异步任务"), "实际: {accept}");
    assert!(accept.contains("fx_job_output"), "受理文案应指引伴生工具");
    let job_id = extract_job_id(&accept);

    // output 单查：running 或 done 都合法（竞态两态都要收）。
    let peek = run_tool(
        &loop_ref,
        "fx_job_output",
        &format!(r#"{{"job_id":"{job_id}"}}"#),
    )
    .await
    .expect("job_output 必须成功");
    assert!(
        peek.contains("运行中") || peek.contains("sum=42"),
        "output 单查两态: {peek}"
    );

    // wait 收尾：阻塞到 done，确定性 oracle。
    let done = run_tool(
        &loop_ref,
        "fx_job_wait",
        &format!(r#"{{"job_id":"{job_id}","timeout_secs":10}}"#),
    )
    .await
    .expect("job_wait 必须等到完成");
    assert!(done.contains("sum=42"), "实际: {done}");

    // cancel：worker 睡醒检查旗标 → done(is_error) = 取消受理已兑现。
    let accept2 = run_tool(&loop_ref, "fx_slow_sum", r#"{"a":1,"b":1,"ms":2000}"#)
        .await
        .expect("第二次受理必须成功");
    let job2 = extract_job_id(&accept2);
    run_tool(
        &loop_ref,
        "fx_job_cancel",
        &format!(r#"{{"job_id":"{job2}"}}"#),
    )
    .await
    .expect("job_cancel 受理必须成功");
    let cancelled = run_tool(
        &loop_ref,
        "fx_job_wait",
        &format!(r#"{{"job_id":"{job2}","timeout_secs":10}}"#),
    )
    .await
    .expect_err("取消兑现的 job 必须以 is_error 终态映射 Err");
    assert!(cancelled.contains("cancelled"), "实际: {cancelled}");

    // 未知 job_id：诚实「不存在或已被回收」。
    let unknown = run_tool(&loop_ref, "fx_job_output", r#"{"job_id":"nope"}"#)
        .await
        .expect("未知 job 单查必须成功（诚实文案）");
    assert!(unknown.contains("不存在"), "实际: {unknown}");
}

// ---------------------------------------------------------------------------
// ⑤ estop 桥：watch 订阅 → np_emergency_stop 真送达 → 插件冻结/恢复
// ---------------------------------------------------------------------------

/// 读插件运行态 JSON（np_status 经真 vtable）。
fn fixture_status(h: &NativePluginHandle) -> Option<serde_json::Value> {
    let f = h.status;
    let raw = unsafe { f() };
    if raw.is_null() {
        return None;
    }
    let s = unsafe { CStr::from_ptr(raw) }
        .to_string_lossy()
        .into_owned();
    if let Some(free) = h.free_string {
        unsafe { free(raw) };
    }
    serde_json::from_str(&s).ok()
}

/// 轮询等到 emergency 旗标到位（watch→FFI 异步链路，5s 上限）。
/// 必须用 tokio 睡眠——std::thread::sleep 会阻塞 current-thread runtime，
/// spawned estop watcher 任务永远得不到轮询 = 永不送达。
async fn wait_emergency(h: &NativePluginHandle, want: bool) -> bool {
    for _ in 0..100 {
        if fixture_status(h).and_then(|v| v.get("emergency").and_then(|e| e.as_bool()))
            == Some(want)
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn estop_freeze_notifies_plugin_and_release_recovers() {
    let _serial = FIXTURE_E2E_SERIAL.lock();
    let Some(plugin) = ensure_loaded() else {
        return;
    };
    let home = tempfile::TempDir::new().unwrap();
    let mut loop_ref = stub_loop();
    register_native_plugin_tools(&mut loop_ref, &plugin, &home.path().to_string_lossy(), None);

    let estop = Arc::new(nemesis_agent::EstopState::new());
    spawn_estop_bridge(&plugin.handle, &plugin.name, &estop);

    // 触发 → watch 变更 → FFI 送达 → 插件冻结（通知即移交责任：插件拒绝
    // 新受理，宿主不兜底强杀）。
    estop.trigger();
    assert!(
        wait_emergency(&plugin.handle, true).await,
        "np_emergency_stop(true) 未在 5s 内送达插件"
    );
    let err = run_tool(&loop_ref, "fx_echo_upper", r#"{"text":"x"}"#)
        .await
        .expect_err("冻结中必须结构化拒绝");
    assert!(err.contains("急停冻结"), "实际: {err}");

    // 释放 → 恢复受理。
    estop.release();
    assert!(
        wait_emergency(&plugin.handle, false).await,
        "np_emergency_stop(false) 未在 5s 内送达插件"
    );
    let out = run_tool(&loop_ref, "fx_echo_upper", r#"{"text":"back"}"#)
        .await
        .expect("释放后必须恢复受理");
    assert_eq!(out, "BACK");
}

// ---------------------------------------------------------------------------
// ④ llm_echo 真调用（TestAIServer）+ usage 账本 + estop 闸真命中
// ---------------------------------------------------------------------------

/// TestAIServer 二进制解析（env 显式指路 > 仓库构建产物；跨平台双名）。
fn resolve_testai_exe() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("NEMESIS_TESTAI_EXE") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    for name in ["testaiserver.exe", "testaiserver"] {
        let p = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../test-tools/TestAIServer")
            .join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// /health 探活（裸 TCP 最小 HTTP——测试零额外依赖）。
fn health_ok(port: u16) -> bool {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_millis(500)) else {
        return false;
    };
    let _ = s.write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
    let mut buf = String::new();
    let _ = s.read_to_string(&mut buf);
    buf.starts_with("HTTP/1.1 200")
}

/// 候选端口起服（绑定失败 = 进程退出 → 换下一端口），返回 (子进程, 端口)。
fn spawn_testai() -> Option<(CommandedServer, u16)> {
    let exe = resolve_testai_exe()?;
    for port in [18741u16, 18742, 18743] {
        let mut child = Command::new(&exe)
            .arg("--port")
            .arg(port.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut ready = false;
        for _ in 0..30 {
            if health_ok(port) {
                ready = true;
                break;
            }
            if matches!(child.try_wait(), Ok(Some(_))) {
                break; // 绑定失败已退出（端口占用）
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if ready {
            return Some((CommandedServer(child), port));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
    println!("SKIP fixture llm e2e：TestAIServer 三候选端口全部起服失败");
    None
}

/// 子进程包装（Drop 兜底收割——测试 panic 也不留孤儿）。
struct CommandedServer(std::process::Child);

impl Drop for CommandedServer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// 互斥锁刻意贯穿全用例（含 await）——串行化正是其目的；#[tokio::test]
// 是 current-thread runtime，跨 await 持 sync 锁无死锁面（其余任务都在
// 等本任务，不会反等锁）。
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn llm_echo_real_call_with_usage_ledger_and_estop_gate() {
    let _serial = FIXTURE_E2E_SERIAL.lock();
    // 全局 llm 槽互斥（与 vtable 单测同锁；只本用例双锁，无反序无死锁）。
    let _llm_slots = crate::native_llm_bridge::LLM_SLOT_TEST_LOCK.lock();
    let Some(plugin) = ensure_loaded() else {
        return;
    };
    let Some((server, port)) = spawn_testai() else {
        if resolve_testai_exe().is_none() {
            println!(
                "SKIP fixture llm e2e：TestAIServer 二进制缺席（go build 后重跑，或设 NEMESIS_TESTAI_EXE）"
            );
            return;
        }
        return; // 起服失败已在 spawn_testai 打印原因
    };

    // 临时 gateway 配置：默认模型指 TestAIServer（openai 兼容协议显式钉）。
    let home = tempfile::TempDir::new().unwrap();
    let ws = tempfile::TempDir::new().unwrap();
    let config = serde_json::json!({
        "agents": {"defaults": {"llm": "fixture-e2e", "max_tool_iterations": 5}},
        "model_list": [{
            "model_name": "fixture-e2e",
            "model": "test/testai-1.1",
            "api_key": "test-key",
            "api_base": format!("http://127.0.0.1:{port}/v1"),
            "model_tier": "mini",
            "protocol": "openai"
        }]
    });
    std::fs::write(home.path().join("config.json"), config.to_string()).unwrap();
    let ds = Arc::new(nemesis_data::DataStore::open(&home.path().join("usage.db")).unwrap());

    // 宿主面接线（estop 从未触发——闸全程开）。
    let estop = Arc::new(nemesis_agent::EstopState::new());
    crate::native_llm_bridge::install(home.path(), ws.path(), estop.clone(), Some(ds.clone()));

    let mut loop_ref = stub_loop();
    register_native_plugin_tools(&mut loop_ref, &plugin, &ws.path().to_string_lossy(), None);

    // 真调用：fixture → vtable → 调用器 → TestAIServer → 成功信封。
    let out = run_tool(&loop_ref, "fx_llm_echo", r#"{"prompt":"你好，夹具"}"#)
        .await
        .expect("llm_echo 真调用必须成功");
    let envelope: serde_json::Value = serde_json::from_str(&out).unwrap_or_else(|e| {
        panic!("成功信封必须是 JSON: {e}; raw={out}");
    });
    assert!(
        envelope["content"].as_str().is_some_and(|c| !c.is_empty()),
        "content 非空，实际: {envelope}"
    );
    // 信封 model = resolution.model_name（wire 名——model_list 条目的
    // `model` 字段段名），不是别名 model_name。
    assert_eq!(envelope["model"], "testai-1.1");
    assert!(
        envelope["usage"]["input_tokens"].as_i64().is_some(),
        "TestAIServer 回实测 usage，实际: {envelope}"
    );

    // 裁决 d 账本：键 plugin:<名>/llm 聚合到 1 条实测行。
    let agg = ds
        .aggregate_session_usage("plugin:fixture-native-plugin/llm")
        .unwrap();
    assert_eq!(agg.requests, 1, "usage 账本必须落 1 条（键裁决 d）");
    assert!(agg.input_tokens > 0 && agg.output_tokens > 0);

    // estop 闸真命中（穿过真 vtable + 真 FFI）：-5 → 结构化 Err 明说冻结。
    estop.trigger();
    let err = run_tool(&loop_ref, "fx_llm_echo", r#"{"prompt":"x"}"#)
        .await
        .expect_err("冻结中 llm_echo 必须失败");
    assert!(err.contains("estop") || err.contains("冻结"), "实际: {err}");
    estop.release();

    // 收尾摘槽（同二进制其他测试不被本用例残留槽污染）。
    nemesis_plugin::set_llm_complete_invoker(None);
    nemesis_plugin::set_llm_estop_gate(None);
    drop(server);
}

// ---------------------------------------------------------------------------
// ⑥ CRITICAL 档全链（P0 验收第 2 项）：exec 声明工具经 dispatch 瀑布——
//    审批卡批准→真执行 + 审计链 allowed 留痕 / 拒绝→SECURITY BLOCKED /
//    estop→入口拒绝且审批卡不被触达
// ---------------------------------------------------------------------------

/// 记录型审批管理器（测试替身）：记录每次审批请求 (operation, target,
/// risk_level)，按旗标返回批准/拒绝。真实审批卡 UI（WebApprovalManager
/// SSE 卡片）归 gateway 套件——此处验证 auditor↔manager 桥接语义与
/// dispatch 瀑布的 CRITICAL 分档。
struct RecordingApprover {
    calls: parking_lot::Mutex<Vec<(String, String, String)>>,
    approved: AtomicBool,
}

impl nemesis_security::auditor::ApprovalManager for RecordingApprover {
    fn is_running(&self) -> bool {
        true
    }
    fn request_approval_sync(
        &self,
        _request_id: &str,
        operation: &str,
        target: &str,
        risk_level: &str,
        _reason: &str,
        _timeout_secs: u64,
    ) -> Result<nemesis_security::auditor::ApprovalVerdict, String> {
        self.calls.lock().push((
            operation.to_string(),
            target.to_string(),
            risk_level.to_string(),
        ));
        if self.approved.load(Ordering::Acquire) {
            Ok(nemesis_security::auditor::ApprovalVerdict::approved())
        } else {
            Ok(nemesis_security::auditor::ApprovalVerdict::denied())
        }
    }
}

// multi_thread runtime：安全管线 execute_tracked 的 spawn_blocking/block_in_place
// 需要非 current-thread 语境（pipeline 测试同款 flavor）。
#[allow(clippy::await_holding_lock)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn critical_dispatch_approval_audit_and_estop_refusal() {
    use nemesis_agent::types::ToolCallInfo;
    use nemesis_security::pipeline::{SecurityPlugin, SecurityPluginConfig};

    let _serial = FIXTURE_E2E_SERIAL.lock();
    let Some(plugin) = ensure_loaded() else {
        return;
    };
    let home = tempfile::TempDir::new().unwrap();
    let chain_path = home.path().join("chain.jsonl");

    // 安全管线：default_action=ask（无规则命中 → RequireApproval 审批卡）；
    // 审计链真落盘（Layer 8 allowed 事件）。审批规则表/无人值守放行槽全缺
    // （fresh SecurityPlugin）→ 必然走交互审批管理器。
    let sec_plugin = SecurityPlugin::new(SecurityPluginConfig {
        enabled: true,
        default_action: "ask".to_string(),
        audit_chain_enabled: true,
        audit_chain_path: Some(chain_path.to_string_lossy().into_owned()),
        ..Default::default()
    });
    let approver = Arc::new(RecordingApprover {
        calls: parking_lot::Mutex::new(Vec::new()),
        approved: AtomicBool::new(true),
    });
    sec_plugin.auditor().set_approval_manager(
        Arc::clone(&approver) as Arc<dyn nemesis_security::auditor::ApprovalManager>
    );

    let estop = Arc::new(nemesis_agent::EstopState::new());
    let mut loop_ref = stub_loop();
    loop_ref.set_estop(estop.clone());
    loop_ref.set_security_plugin(Arc::new(sec_plugin));
    register_native_plugin_tools(&mut loop_ref, &plugin, &home.path().to_string_lossy(), None);

    let tc = ToolCallInfo {
        id: "tc_crit".to_string(),
        name: "fx_exec_echo".to_string(),
        arguments: r#"{"text":"approved"}"#.to_string(),
    };
    let c = ctx();

    // (a) 批准 → 工具真执行（CRITICAL 档弹卡后放行；确定性 oracle）。
    let out = loop_ref.handle_tool_call(&tc, &c).await;
    assert_eq!(out, "EXEC:APPROVED", "批准后必须真执行, 实际: {out}");
    let calls = approver.calls.lock();
    assert_eq!(calls.len(), 1, "审批卡必须恰好弹一次");
    assert_eq!(calls[0].0, "process_exec", "exec 声明必须映射 ProcessExec");
    assert_eq!(calls[0].2, "CRITICAL", "ProcessExec 必须 CRITICAL 档");
    // target 是 catch-all 空串（自定义工具名 extract_target 不识别路径）——
    // 刻意不断言 target 内容。
    drop(calls);

    // (b) 审计链留痕：allowed 事件带工具名（Layer 8 append on allowed）。
    let chain = std::fs::read_to_string(&chain_path).expect("审计链文件必须已落盘");
    assert!(chain.contains("fx_exec_echo"), "审计链必须记工具名");
    assert!(chain.contains("allowed"), "审计链必须记 allowed");

    // (c) 拒绝 → SECURITY BLOCKED（User rejected 回灌），工具不再执行。
    approver.approved.store(false, Ordering::Release);
    let out = loop_ref.handle_tool_call(&tc, &c).await;
    assert!(
        out.contains("SECURITY BLOCKED") && out.contains("User rejected"),
        "拒绝必须结构化阻断, 实际: {out}"
    );
    assert_eq!(approver.calls.lock().len(), 2, "拒绝路径必须再次弹卡");

    // (d) estop → dispatch 入口拒绝（闸在安全管线之前——审批卡不被触达，
    //     工具不执行）。闸顺序回归锁：estop 先于 mandate/安全 8 层。
    estop.trigger();
    let out = loop_ref.handle_tool_call(&tc, &c).await;
    assert!(out.contains("ESTOP"), "急停必须入口拒绝, 实际: {out}");
    assert_eq!(approver.calls.lock().len(), 2, "estop 期间审批卡不得被触达");
    estop.release();
}

// ---------------------------------------------------------------------------
// ⑦ per-plugin 事件通道投影：工具执行事件只进本插件独立 hub（裁决 b），
//    零内容体（不带 args/results），他插件通道收不到
// ---------------------------------------------------------------------------

#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn tool_events_project_to_own_plugin_channel_with_zero_content_payload() {
    use crate::native_plugin_loader::{clear_event_sink, connect_plugin_event_hub};
    use nemesis_web::plugin_channels::unregister_plugin_event_hub;

    let _serial = FIXTURE_E2E_SERIAL.lock();
    let Some(plugin) = ensure_loaded() else {
        return;
    };

    // 本插件独立通道（connect = 注册 hub + 接 event sink）+ 对照插件通道。
    let hub = connect_plugin_event_hub(FIXTURE_NAME).expect("fixture 通道注册应成功");
    const OTHER: &str = "plugin_other_e2e";
    let other_hub = connect_plugin_event_hub(OTHER).expect("对照插件通道注册应成功");
    let mut rx = hub.subscribe();
    let mut rx_other = other_hub.subscribe();

    let home = tempfile::TempDir::new().unwrap();
    let mut loop_ref = stub_loop();
    register_native_plugin_tools(&mut loop_ref, &plugin, &home.path().to_string_lossy(), None);

    // 成功 + 业务失败各一次：两事件都只进本插件通道。
    let out = run_tool(&loop_ref, "fx_echo_upper", r#"{"text":"chan"}"#)
        .await
        .expect("echo_upper 必须成功");
    assert_eq!(out, "CHAN");
    let _ = run_tool(&loop_ref, "fx_always_fails", "{}").await;

    let ev_ok = rx.try_recv().expect("本插件通道必须收到成功事件");
    assert_eq!(ev_ok.event_type, "native_tool.finished");
    assert_eq!(ev_ok.seq, 1, "插件独立通道 seq 域从 1 起");
    assert_eq!(ev_ok.data["tool"], "fx_echo_upper");
    assert_eq!(ev_ok.data["session_key"], "agent:main:session:e2e");
    assert_eq!(ev_ok.data["ok"], true);
    assert_eq!(ev_ok.data["outcome"], "ok");
    assert!(ev_ok.data["call_id"].is_string());
    assert!(ev_ok.data["duration_ms"].is_u64());
    assert!(ev_ok.data["ts_ms"].is_number());
    // 零内容体：投影不得携带入参/结果文本。
    let text_ok = ev_ok.data.to_string();
    assert!(
        !text_ok.contains("chan") && !text_ok.contains("CHAN") && !text_ok.contains("args"),
        "零内容体投影不得带 args/results，实际: {text_ok}"
    );

    let ev_err = rx.try_recv().expect("本插件通道必须收到失败事件");
    assert_eq!(ev_err.seq, 2);
    assert_eq!(ev_err.data["ok"], false);
    assert_eq!(ev_err.data["outcome"], "plugin_error");

    // 隔离：对照插件通道一条都收不到。
    assert!(
        rx_other.try_recv().is_err(),
        "另一插件通道不得收到 fixture 事件"
    );

    // 清理（sink + hub 注册表，防泄漏进并行用例）。
    clear_event_sink(FIXTURE_NAME);
    clear_event_sink(OTHER);
    assert!(unregister_plugin_event_hub(FIXTURE_NAME));
    assert!(unregister_plugin_event_hub(OTHER));
}

// ---------------------------------------------------------------------------
// ⑧ UI 面全链（P0.6）：v2 契约真 DLL——清单装载缓存 + 资源按需取用 +
//    未知/坏名诚实失败。缓存命中语义（FFI 只打一次）归 loader 单测的
//    计数 mock（本文件只有真 DLL，无计数面）。
// ---------------------------------------------------------------------------

#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn ui_face_manifest_resources_and_honest_failures() {
    let _serial = FIXTURE_E2E_SERIAL.lock();
    let Some(plugin) = ensure_loaded() else {
        return;
    };

    // 清单装载（装载期解析缓存的产物随快照走）：标题/版本/分区结构。
    let ui = plugin.ui.as_ref().expect("夹具必须带 UI 面（v2 双导出）");
    assert_eq!(ui.manifest.title, "夹具工作台");
    assert_eq!(ui.manifest.version, "1.0.0");
    assert_eq!(ui.manifest.sections.len(), 2, "总览 + 关于两分区");
    assert_eq!(ui.manifest.sections[0].id, "overview");
    assert!(ui.manifest.sections[0].entry, "总览是入口分区");
    assert_eq!(ui.manifest.sections[1].id, "about");
    assert_eq!(ui.manifest.sections[1].group, "信息");

    // 名册投影：list_ui_plugins 必须含夹具（plugins.ui.list WSAPI 数据源）。
    assert!(
        crate::native_plugin_loader::list_ui_plugins()
            .iter()
            .any(|p| p.name == FIXTURE_NAME),
        "list_ui_plugins 必须投影出夹具"
    );

    // 资源取用真链（call_ui_resource：FFI → 信封解析 → base64 解码）。
    let html = crate::native_plugin_loader::call_ui_resource(FIXTURE_NAME, "index.html")
        .await
        .expect("夹具在场 → Some")
        .expect("index.html 必须取用成功");
    assert_eq!(html.mime, "text/html");
    assert!(
        html.bytes.starts_with(b"<!doctype html>"),
        "index.html 字节形态: {}",
        String::from_utf8_lossy(&html.bytes[..40.min(html.bytes.len())])
    );

    let css = crate::native_plugin_loader::call_ui_resource(FIXTURE_NAME, "style.css")
        .await
        .expect("Some")
        .expect("style.css 必须取用成功");
    assert_eq!(css.mime, "text/css");
    assert!(css.bytes.starts_with(b":root"), "style.css 字节形态");

    // 未知资源：插件侧 NULL → Some(Err) 诚实留痕（宿主侧 404 的原料）。
    let unknown = crate::native_plugin_loader::call_ui_resource(FIXTURE_NAME, "nope.css")
        .await
        .expect("夹具在场 → Some");
    let err = unknown.expect_err("未知资源必须 Err");
    assert!(err.contains("NULL"), "实际: {err}");

    // 坏名（路径穿越）：名词表先于 FFI，fail fast。
    let evil = crate::native_plugin_loader::call_ui_resource(FIXTURE_NAME, "../evil")
        .await
        .expect("夹具在场 → Some");
    let err = evil.expect_err("路径穿越必须 Err");
    assert!(err.contains("资源名非法"), "实际: {err}");
}

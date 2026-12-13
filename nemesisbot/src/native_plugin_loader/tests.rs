//! 通用原生插件装载器测试：estop 桥送达时序 / 注册表语义 / 装载链前置校验 /
//! 名册开关闸消费。真 DLL 全链（dlopen→符号→init→start→tools_list）归
//! 夹具插件（⑥）与 P0 验收——本文件只钉无 DLL 可验的装载纪律。

use super::*;
use std::os::raw::c_int;

// ---------------------------------------------------------------------------
// 合成句柄（无 DLL 的函数指针拼装——native_plugin/tests.rs handle_with 同源）
// ---------------------------------------------------------------------------

/// estop 桥测试的送达记录（recording emergency_stop 写入）。
static ESTOP_CALLS: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());

extern "C" fn synth_abi() -> u32 {
    NATIVE_PLUGIN_ABI_VERSION
}
extern "C" fn synth_rc0() -> c_int {
    0
}
extern "C" fn synth_rc0_on(_on: c_int) -> c_int {
    0
}
unsafe extern "C" fn synth_np_init(
    _host: *const nemesis_plugin::HostServices,
    _config: *const c_char,
) -> c_int {
    0
}
unsafe extern "C" fn synth_ret_null() -> *mut c_char {
    std::ptr::null_mut()
}
extern "C" fn synth_recording_estop(on: c_int) -> c_int {
    ESTOP_CALLS.lock().unwrap().push(on);
    0
}

/// 桥测试句柄（emergency_stop 记录送达序列）。
fn recording_handle() -> NativePluginHandle {
    NativePluginHandle {
        abi_version: synth_abi,
        init: synth_np_init,
        start: synth_rc0,
        stop: synth_rc0,
        status: synth_ret_null,
        shutdown: synth_rc0,
        emergency_stop: synth_recording_estop,
        tools_list: None,
        tool_execute: None,
        job_poll: None,
        job_cancel: None,
        free_string: None,
        ui_manifest: None,
        ui_resource: None,
        plugin_name: None,
    }
}

/// 普通测试句柄（emergency_stop 静默——不污染桥测试的送达记录）。
fn dummy_handle() -> NativePluginHandle {
    NativePluginHandle {
        emergency_stop: synth_rc0_on,
        ..recording_handle()
    }
}

/// 轮询送达记录到目标条数（异步交付无确定性时点——限时轮询）。
async fn wait_for_estop_calls(n: usize) -> Vec<i32> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        {
            let calls = ESTOP_CALLS.lock().unwrap();
            if calls.len() >= n {
                return calls.clone();
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "等待 estop 送达超时（期待 {n} 条）"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

// ---------------------------------------------------------------------------
// ③ estop 桥
// ---------------------------------------------------------------------------

#[tokio::test]
async fn estop_bridge_delivers_initial_trigger_release_and_pre_engaged_alignment() {
    // 两个场景合一个测试（共享静态送达记录——并行分测会互踩计数）：
    // 场景一 = 未急停装载（初始「解除」→ 触发「冻结」→ 释放「恢复」）；
    // 场景二 = 订阅前已急停的历史态（watch 零订阅者不落值、只有
    // AtomicBool 承载——桥初值必须从 is_engaged 读出「冻结」）。
    ESTOP_CALLS.lock().unwrap().clear();

    let estop = std::sync::Arc::new(nemesis_agent::EstopState::new());
    let h = recording_handle();
    spawn_estop_bridge(&h, "estop-bridge-test", &estop);
    // 初始对齐：装载时未急停 = 显式解除通知（两侧状态无歧义）
    let calls = wait_for_estop_calls(1).await;
    assert_eq!(calls[0], 0, "初始对齐必须送达「解除」");
    // 触发 → 冻结通知
    estop.trigger();
    let calls = wait_for_estop_calls(2).await;
    assert_eq!(calls[1], 1, "trigger 必须送达「冻结」");
    // 释放 → 恢复通知
    estop.release();
    let calls = wait_for_estop_calls(3).await;
    assert_eq!(calls[2], 0, "release 必须送达「恢复」");

    // 场景二：先触发后挂桥（无订阅者窗口——watch 不落值）
    let estop2 = std::sync::Arc::new(nemesis_agent::EstopState::new());
    estop2.trigger();
    let h2 = recording_handle();
    spawn_estop_bridge(&h2, "estop-bridge-pre-engaged", &estop2);
    let calls = wait_for_estop_calls(4).await;
    assert_eq!(calls[3], 1, "订阅前已急停的初值必须送达「冻结」");
    estop2.release();
    let calls = wait_for_estop_calls(5).await;
    assert_eq!(calls[4], 0, "release 必须送达「恢复」");
    assert_eq!(calls, vec![0, 1, 0, 1, 0], "送达序列 = 场景一 + 场景二");
}

// ---------------------------------------------------------------------------
// 注册表语义（真 DLL 全链归夹具——登记/幂等在此钉住）
// ---------------------------------------------------------------------------

pub(super) fn registry_entry(name: &str) -> LoadedNativePlugin {
    LoadedNativePlugin {
        name: name.to_string(),
        prefix: "fx".to_string(),
        path: PathBuf::from("./plugin_fixture.dll"),
        abi_version: NATIVE_PLUGIN_ABI_VERSION,
        handle: dummy_handle(),
        tools: Vec::new(),
        ui: None,
        // 合成条目无验签上下文（真 DLL 验签闸在 gate_load）——Dormant 诚实缺席。
        signature: GateSignature::Dormant,
        track: LoadTrack::Mixed,
    }
}

#[test]
fn registry_insert_list_and_idempotent_short_circuit() {
    let name = format!("reg-test-{}", std::process::id());
    let dup = registry()
        .write()
        .insert(name.clone(), registry_entry(&name));
    assert!(dup.is_none(), "首插 = None");
    assert!(loaded(&name).is_some(), "loaded 必须可见");
    assert!(
        list_loaded().iter().any(|e| e.name == name),
        "list 必须可见"
    );
    // 装载入口靠 loaded() 幂等短路防重复 dlopen——同键二次插入语义在此钉住
    //（覆盖旧值；生产路径永不走到这里）
    let dup2 = registry()
        .write()
        .insert(name.clone(), registry_entry(&name));
    assert!(dup2.is_some(), "同键二插 = 覆盖返回旧值");
    // 测试清理（生产注册表永不删——句柄进程生命周期；此处只是测试卫生）
    registry().write().remove(&name);
    assert!(loaded(&name).is_none());
}

// ---------------------------------------------------------------------------
// 装载链前置校验（先于 dlopen 的 fail fast）
// ---------------------------------------------------------------------------

#[test]
fn load_core_rejects_invalid_prefix_before_dlopen() {
    let ghost = Path::new("./definitely-not-loaded.dll");
    let err = load_core(
        "load-core-test",
        ghost,
        Some("Bad Prefix!"),
        Path::new("."),
        "{}",
    )
    .unwrap_err();
    assert!(err.contains("前缀非法"), "报错点名前缀: {err}");
}

#[test]
fn load_core_rejects_config_json_with_nul() {
    let ghost = Path::new("./definitely-not-loaded.dll");
    let err = load_core("load-core-test", ghost, Some("fx"), Path::new("."), "{}\0").unwrap_err();
    assert!(err.contains("NUL"), "报错点名 NUL 字节: {err}");
}

#[test]
fn load_core_rejects_missing_library_file() {
    let ghost = std::env::temp_dir().join(format!("np_loader_ghost_{}.dll", std::process::id()));
    let err = load_core("load-core-test", &ghost, Some("fx"), Path::new("."), "{}").unwrap_err();
    assert!(err.contains("库加载失败"), "报错点名库加载失败: {err}");
}

#[test]
fn load_core_pure_track_rejects_without_np_plugin_name_symbol() {
    // 纯轨形态（prefix=None）：无 np_plugin_name 导出 = 拒载（身份核验
    // 先于 np_init）。夹具正是「无身份符号」的混合轨形态 = 天然负例；
    // DLL 缺席（未构建）时 dlopen 失败同属诚实拒绝——负向意图不受环境
    // 影响，两态断言并存。真件按平台产物名解析（Unix 是
    // `libfixture_native_plugin.so`——写死 `.dll` 时该用例在 Unix 上恒走
    // dlopen 失败臂，身份闸从未被真件触发）。
    let dll = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../plugins/fixture-native-plugin/target/release")
        .join(nemesis_utils::plugin_library_filename(
            "fixture_native_plugin",
        ));
    let err = load_core("plugin_fixture", &dll, None, Path::new("."), "{}").unwrap_err();
    assert!(
        err.contains("np_plugin_name") || err.contains("库加载失败"),
        "拒因点名身份符号或 dlopen: {err}"
    );
}

/// 纯轨文件侧身份词干的平台归一（回归锁）：Unix 产物 `libplugin_<name>.so`
/// / `.dylib` 的身份是 `plugin_<name>`——按原始词干比对时 Unix 上自家产物
/// 恒判「文件名与 np_plugin_name 不一致」拒载。Windows 约定无 `lib` 前缀
/// （与 `plugin_library_filename` 对称：`libplugin_<name>.dll` 的身份就是
/// `libplugin_<name>`，不被当成 `plugin_<name>`）。空词干 = Err。
#[test]
fn pure_identity_stem_follows_platform_lib_naming() {
    let ok = |file: &str, unix: bool| pure_identity_stem_on(file, unix);
    assert_eq!(
        ok("libplugin_purefixture.so", true).as_deref(),
        Ok("plugin_purefixture")
    );
    assert_eq!(
        ok("libplugin_purefixture.dylib", true).as_deref(),
        Ok("plugin_purefixture")
    );
    assert_eq!(
        ok("plugin_purefixture.so", true).as_deref(),
        Ok("plugin_purefixture")
    );
    assert_eq!(
        ok("plugin_purefixture.dll", false).as_deref(),
        Ok("plugin_purefixture")
    );
    assert_eq!(
        ok("libplugin_purefixture.dll", false).as_deref(),
        Ok("libplugin_purefixture"),
        "Windows 约定不剥 lib 前缀"
    );
    assert!(ok("lib.so", true).is_err(), "空词干 = 无法解析");
}

// ---------------------------------------------------------------------------
// 前缀占用闸（纯函数——真 DLL 全链拒载归夹具验收）
// ---------------------------------------------------------------------------

#[test]
fn prefix_owner_detects_and_releases() {
    let name = format!("prefix-owner-{}", std::process::id());
    let mut entry = registry_entry(&name);
    entry.prefix = "coll-test".to_string(); // 独立前缀，不蹭 registry_entry 默认值
    assert!(prefix_owner("coll-test").is_none(), "装载前空闲");
    registry().write().insert(name.clone(), entry);
    assert_eq!(
        prefix_owner("coll-test").as_deref(),
        Some(name.as_str()),
        "占用者可查"
    );
    registry().write().remove(&name);
    assert!(prefix_owner("coll-test").is_none());
}

// ---------------------------------------------------------------------------
// 生产入口（路径感知形态；P0.7 装配臂退役后无按名册 id 的通用装载入口
// ——插件一律走纯轨装载循环，按名册开关闸的 wrapper 已随臂删除）
// ---------------------------------------------------------------------------

#[test]
fn gated_load_at_path_rejects_missing_file_as_rejected() {
    // 显式路径形态：闸放行（开关缺省启用 + 签名 warn）→ mechanics 在
    // dlopen 处诚实失败 = Rejected（不是 Absent——路径给定即在场承诺）。
    // 注册表已有同名插件时（全量单进程跑，夹具 e2e 先行装载是合法前序）
    // 走「已在册·不同路径」臂——同样 Rejected（幂等只对同路径重入成立，
    // 见 gated_load_at_path 内注记）。两臂都是诚实拒绝，断言双形态成立，
    // 用例顺序无关。
    let dir = std::env::temp_dir().join(format!("np_loader_gated_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let ghost = dir.join("plugin_fixture.dll");
    let out = gated_load_at_path(
        NativePluginId::NativeFixture,
        &ghost,
        &dir,
        Path::new("."),
        "{}",
        "fx",
    );
    match out {
        NativeLoadOutcome::Rejected(msg) => {
            assert!(
                msg.contains("库加载失败") || msg.contains("已在册"),
                "报错须点名拒绝根因（dlopen 失败 / 已在册不同路径）: {msg}"
            );
        }
        other => panic!("显式路径装载失败必须 Rejected: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// per-plugin 审计 / 事件两槽通用 helper（裁决 b 隔离回归）
// ---------------------------------------------------------------------------

#[test]
fn per_plugin_audit_sinks_are_strictly_isolated() {
    let p_a = "sink_iso_audit_a";
    let p_b = "sink_iso_audit_b";
    let p_unwired = "sink_iso_audit_unwired";
    clear_audit_sink(p_a);
    clear_audit_sink(p_b);
    clear_audit_sink(p_unwired);

    let log_a = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<(String, String)>::new()));
    let log_b = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<(String, String)>::new()));
    let log_a_ref = log_a.clone();
    let log_b_ref = log_b.clone();

    register_audit_sink(
        p_a,
        std::sync::Arc::new(move |ev, dt| {
            log_a_ref.lock().push((ev.to_string(), dt.to_string()));
        }),
    );
    register_audit_sink(
        p_b,
        std::sync::Arc::new(move |ev, dt| {
            log_b_ref.lock().push((ev.to_string(), dt.to_string()));
        }),
    );

    emit_audit(p_a, "op_a", "detail_a");
    emit_audit(p_b, "op_b", "detail_b");
    // 未注入槽的插件只走 tracing 兜底，不崩也不串入 A/B
    emit_audit(p_unwired, "op_u", "detail_u");

    assert_eq!(
        *log_a.lock(),
        vec![("op_a".to_string(), "detail_a".to_string())]
    );
    assert_eq!(
        *log_b.lock(),
        vec![("op_b".to_string(), "detail_b".to_string())]
    );

    clear_audit_sink(p_a);
    clear_audit_sink(p_b);
}

#[test]
fn per_plugin_event_sinks_connect_independent_event_hubs() {
    let p_a = "sink_iso_ev_a";
    let p_b = "sink_iso_ev_b";
    clear_event_sink(p_a);
    clear_event_sink(p_b);
    let _ = nemesis_web::plugin_channels::unregister_plugin_event_hub(p_a);
    let _ = nemesis_web::plugin_channels::unregister_plugin_event_hub(p_b);

    let hub_a = connect_plugin_event_hub(p_a).expect("连接 A 独立 EventHub 应成功");
    let hub_b = connect_plugin_event_hub(p_b).expect("连接 B 独立 EventHub 应成功");
    assert!(!std::sync::Arc::ptr_eq(&hub_a, &hub_b));

    let mut rx_a = hub_a.subscribe();
    let mut rx_b = hub_b.subscribe();

    emit_event(p_a, "a.tick", serde_json::json!({"n": 1}));
    emit_event(p_b, "b.tick", serde_json::json!({"n": 2}));

    let ev_a = rx_a.try_recv().expect("A 应收到自己事件");
    assert!(rx_a.try_recv().is_err(), "A 不得收到 B 事件");
    assert_eq!(ev_a.seq, 1);
    assert_eq!(ev_a.event_type, "a.tick");

    let ev_b = rx_b.try_recv().expect("B 应收到自己事件");
    assert!(rx_b.try_recv().is_err(), "B 不得收到 A 事件");
    assert_eq!(ev_b.seq, 1, "B 拥有独立 seq 序列");
    assert_eq!(ev_b.event_type, "b.tick");

    clear_event_sink(p_a);
    clear_event_sink(p_b);
    let _ = nemesis_web::plugin_channels::unregister_plugin_event_hub(p_a);
    let _ = nemesis_web::plugin_channels::unregister_plugin_event_hub(p_b);
}

// ---------------------------------------------------------------------------
// UI 面（v2）缓存语义：同名片 FFI 只打一次，后续命中进程级缓存
// ---------------------------------------------------------------------------

/// counting mock 的 FFI 调用计数（同测试独占——用例内先清零）。
static UI_FFI_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// free_string synth（与 synth_counting_ui_resource 的 into_raw 配对）。
unsafe extern "C" fn synth_free_string(ptr: *mut c_char) {
    if !ptr.is_null() {
        // SAFETY: 与 synth_counting_ui_resource 的 CString::into_raw 配对。
        unsafe {
            drop(std::ffi::CString::from_raw(ptr));
        }
    }
}

/// 已知名 → (mime, base64) 信封；未知名 → NULL。每次 FFI 计数 +1。
extern "C" fn synth_counting_ui_resource(name: *const c_char) -> *mut c_char {
    UI_FFI_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let name = unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned();
    match name.as_str() {
        "index.html" | "style.css" => {
            use base64::Engine as _;
            let envelope = serde_json::json!({
                "mime": if name == "index.html" { "text/html" } else { "text/css" },
                "data_base64":
                    base64::engine::general_purpose::STANDARD.encode(format!("body-{name}")),
            });
            std::ffi::CString::new(envelope.to_string())
                .unwrap()
                .into_raw()
        }
        _ => std::ptr::null_mut(),
    }
}

const TEST_UI_MANIFEST_JSON: &str = r#"{
  "version": "1.0.0",
  "title": "测试台",
  "sections": [{"id": "overview", "label": "总览", "entry": true}]
}"#;

#[tokio::test]
async fn ui_resource_cache_hits_ffi_once_per_name() {
    let name = format!("ui-cache-{}", std::process::id());
    UI_FFI_CALLS.store(0, std::sync::atomic::Ordering::SeqCst);
    let manifest = nemesis_plugin::parse_ui_manifest(TEST_UI_MANIFEST_JSON).expect("清单合法");
    let mut entry = registry_entry(&name);
    entry.handle = NativePluginHandle {
        ui_resource: Some(synth_counting_ui_resource),
        free_string: Some(synth_free_string),
        ..dummy_handle()
    };
    // 私有字段直构（子模块可见）：空缓存起手，FFI 计数是唯一命中观测面。
    entry.ui = Some(PluginUiFace {
        manifest,
        resources: std::sync::Arc::new(parking_lot::RwLock::new(BTreeMap::new())),
    });
    registry().write().insert(name.clone(), entry);

    // 首取：FFI 打一次，字节/mime 解码正确。
    let first = call_ui_resource(&name, "index.html")
        .await
        .expect("在场 → Some")
        .expect("已知名必须成功");
    assert_eq!(first.mime, "text/html");
    assert_eq!(first.bytes, b"body-index.html");
    assert_eq!(UI_FFI_CALLS.load(std::sync::atomic::Ordering::SeqCst), 1);

    // 同名再取：缓存命中——FFI 计数不动。
    let second = call_ui_resource(&name, "index.html")
        .await
        .expect("Some")
        .expect("缓存命中必须成功");
    assert_eq!(second.bytes, b"body-index.html");
    assert_eq!(
        UI_FFI_CALLS.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "同名片不得重打 FFI（进程级缓存语义）"
    );

    // 异名：各打各的 FFI。
    let css = call_ui_resource(&name, "style.css")
        .await
        .expect("Some")
        .expect("异名必须新打 FFI");
    assert_eq!(css.mime, "text/css");
    assert_eq!(UI_FFI_CALLS.load(std::sync::atomic::Ordering::SeqCst), 2);

    // 未知名：NULL → Some(Err)（FFI 计数照走——插件被真问询过）。
    let err = call_ui_resource(&name, "nope.css")
        .await
        .expect("Some")
        .expect_err("未知资源必须 Err");
    assert!(err.contains("NULL"), "实际: {err}");
    assert_eq!(UI_FFI_CALLS.load(std::sync::atomic::Ordering::SeqCst), 3);

    // 测试清理（生产注册表永不删——句柄进程生命周期；此处只是测试卫生）。
    registry().write().remove(&name);
}

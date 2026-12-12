//! roaming_plugin_loader 单测（无插件环境友好：CI/exe 旁一般无
//! plugin_roaming.dll——在场断言条件化，缺席路径恒可测）。

use super::*;

/// fixture 共锁（mail_loader 同款纪律）：[`shutdown_before_load_never_dlopens_present_file`]
/// 的「文件可删除 = 未 dlopen」证明要求调 shutdown 时该文件在本进程从未
/// 被 dlopen——[`load_absent_is_absent_not_error`] 在文件在场时会走装载链
/// dlopen+leak（Box::leak 先于符号检查，Rejected 臂无法卸载），与证明
/// 互斥。共锁后两种先后序都干净。
static FIXTURE_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

#[test]
fn host_vtable_version_matches_contract() {
    // 双向闸锚点：宿主 vtable 首字段必须与契约版本常量一致——构造错位
    // 会被插件 init 侧 -2 拒绝，此处编译期形态前移到断言钉死。
    assert_eq!(HOST_VTABLE.abi_version, HOST_ROAMING_ABI_VERSION);
    assert_eq!(HOST_ROAMING_ABI_VERSION, 2);
    // 回调全部就位（冻结面：宿主半边不许 None）。
    assert!(HOST_VTABLE.log.is_some());
    assert!(HOST_VTABLE.get_workspace_dir.is_some());
    assert!(HOST_VTABLE.audit_event.is_some());
    assert!(HOST_VTABLE.notify_incoming.is_some());
    assert!(HOST_VTABLE.notify_members.is_some());
}

#[test]
fn write_cstr_truncation_and_bounds() {
    let mut buf = [0 as c_char; 8];
    assert_eq!(write_cstr(buf.as_mut_ptr(), buf.len(), "abc"), 3);
    // 恰好放下（3 字节 + NUL = 4）。
    assert_eq!(write_cstr(buf.as_mut_ptr(), 4, "abc"), 3);
    // 截断 = -1。
    assert_eq!(write_cstr(buf.as_mut_ptr(), 3, "abc"), -1);
    assert_eq!(write_cstr(buf.as_mut_ptr(), 0, "abc"), -1);
    assert_eq!(write_cstr(std::ptr::null_mut(), 8, "abc"), -1);
}

#[test]
fn load_absent_is_absent_not_error() {
    let _serial = FIXTURE_LOCK.lock();
    // 插件文件在 exe 旁缺席（常态）→ Absent；在场则本测退化为幂等探测
    // （重复 load → Loaded），两种环境都绿。开关缺省 = 启用（临时空
    // config_dir），闸放行走装载链。
    let cfg = tempfile::tempdir().unwrap();
    match load_roaming_plugin(Path::new("."), r#"{"relay":{}}"#, cfg.path()) {
        RoamingLoadOutcome::Absent => assert!(!roaming_plugin_present()),
        RoamingLoadOutcome::Loaded => assert!(roaming_plugin_present()),
        RoamingLoadOutcome::Rejected(e) => {
            // 在场但被拒（签名/ABI）——记录形态即可，不算测红。
            assert!(!e.is_empty());
        }
        RoamingLoadOutcome::DisabledBySwitch => {
            panic!("缺省开关必须 = 启用（空 config_dir 无开关文件）")
        }
    }
}

#[test]
#[cfg(windows)]
fn shutdown_before_load_never_dlopens_present_file() {
    // BUG-20261201-129 同族回归锁（mail_loader 锚定测试同款）：未装载
    // （HANDLE 空）时 shutdown 不得对在场 DLL dlopen——remove 成功 =
    // 未 dlopen 直接证明。fixture 用系统 DLL 拷贝，装载链在符号检查即拒，
    // HANDLE 恒空。
    let _serial = FIXTURE_LOCK.lock();
    assert!(
        plugin_handle().is_none(),
        "前置：本测试进程从未成功装载 plugin-roaming（HANDLE 必须为空）"
    );
    let path = std::env::current_exe()
        .expect("current_exe")
        .parent()
        .expect("exe parent")
        .join("plugins")
        .join(PluginLibSpec::ROAMING.filename());
    std::fs::create_dir_all(path.parent().unwrap()).expect("建 plugins 目录");
    std::fs::copy(r"C:\Windows\System32\version.dll", &path)
        .expect("fixture 拷贝（version.dll 全 Windows 在场）");
    shutdown_plugin_roaming();
    let removed = std::fs::remove_file(&path).is_ok();
    assert!(
        removed,
        "shutdown 未装载时不得 dlopen 在场 DLL（文件可删除 = 未加载）"
    );
}

#[test]
fn load_disabled_by_switch_short_circuits_before_file_probe() {
    // 名册开关闸（同族义务）：停用 = DisabledBySwitch，
    // 且在文件探测之前短路——文件在不在无关（CI 无 DLL 环境恒可测）。
    let cfg = tempfile::tempdir().unwrap();
    nemesis_config::plugins_native::set_enabled(
        cfg.path(),
        nemesis_config::plugins_native::NativePluginId::PluginRoaming,
        false,
    )
    .unwrap();
    assert!(matches!(
        load_roaming_plugin(Path::new("."), r#"{"relay":{}}"#, cfg.path()),
        RoamingLoadOutcome::DisabledBySwitch
    ));
}

#[test]
fn call_roaming_without_handle_is_honest_error() {
    // 未装载（或本进程从未装配）→ 诚实 Err 不 panic。若恰好在场已装载
    // 则 status 应成功返回 JSON。
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let r = rt.block_on(call_roaming("roaming_status", RoamingPluginHandle::status));
    match plugin_handle() {
        None => assert!(r.is_err(), "未装载必须诚实报错"),
        Some(_) => assert!(r.is_ok(), "已装载 status 应成功: {r:?}"),
    }
}

#[test]
fn relay_init_json_raw_passthrough_and_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.quic.json");

    // 文件缺席 = 空节（插件侧宽容解析落默认档）。
    assert_eq!(relay_init_json(&path), r#"{"relay":{}}"#);

    // relay 段原节直传（raw——typed 往返不碰）；client 段兄弟键不跟随。
    std::fs::write(
        &path,
        r#"{"relay":{"enabled":true,"http_port":4000,"token":"x"},"client":{"relay_url":"http://r"}}"#,
    )
    .unwrap();
    assert_eq!(
        relay_init_json(&path),
        r#"{"relay":{"enabled":true,"http_port":4000,"token":"x"}}"#
    );

    // 非 JSON 文件 = 空节。
    std::fs::write(&path, "not json").unwrap();
    assert_eq!(relay_init_json(&path), r#"{"relay":{}}"#);

    // relay 段非对象 = 空节。
    std::fs::write(&path, r#"{"relay":42}"#).unwrap();
    assert_eq!(relay_init_json(&path), r#"{"relay":{}}"#);
}

#[test]
fn refresh_roaming_config_honest_in_both_environments() {
    // 快照缺口修复面（2026-11-15 BUG 档案）：插件未装载 = 诚实 no-op
    // （Ok(())，开关保持落盘-only 行为）；已装载（开发机 DLL 在场）=
    // init 幂等重入成功（配置刷新语义，运行中中继不受影响）。两种环境
    // 都必须 Ok——Err 只可能是盘上 config 读取层故障，此处空文件不触发。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.quic.json");
    let r = refresh_roaming_config(&path);
    assert!(
        r.is_ok(),
        "refresh 必须诚实成功（未装载 no-op / 已装载 init 重入）: {r:?}"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261211-005：宿主回调 C ABI panic 屏障
// ---------------------------------------------------------------------------

/// event 落盘即 panic 的 subscriber（模拟内部状态坏死的日志层）。
struct PanickingSubscriber;

impl tracing::Subscriber for PanickingSubscriber {
    fn enabled(&self, _meta: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
    fn event(&self, _event: &tracing::Event<'_>) {
        panic!("subscriber exploded");
    }
    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

#[test]
fn callbacks_survive_panicking_subscriber() {
    // 经 vtable 函数指针直调真实回调：回调体都以 tracing 收尾，subscriber
    // 在 event 内 panic = 一次真实的回调体 panic。屏障缺失时 unwind 穿
    // extern "C" 边界 = 测试进程 abort（进程级红不是断言红）。
    let tag = CString::new("roaming").unwrap();
    let msg = CString::new("hello").unwrap();
    let json = CString::new("{}").unwrap();
    tracing::subscriber::with_default(PanickingSubscriber, || {
        for lvl in 0..6 {
            (HOST_VTABLE.log.unwrap())(lvl, tag.as_ptr(), msg.as_ptr());
        }
        (HOST_VTABLE.audit_event.unwrap())(tag.as_ptr(), msg.as_ptr());
        (HOST_VTABLE.notify_incoming.unwrap())(7, 0, std::ptr::null());
        (HOST_VTABLE.notify_members.unwrap())(json.as_ptr());
    });
    // 屏障拦下后回调仍可用（没有毒化任何进程级状态）。
    (HOST_VTABLE.audit_event.unwrap())(tag.as_ptr(), msg.as_ptr());
}

#[test]
fn workspace_dir_callback_null_buffer_returns_minus_1() {
    // WORKSPACE_ROOT 未 set / null 缓冲 = -1（契约既有词汇）；panic 兜底与
    // 之同码（兜底臂本身无可注入的 panic 源，机制级锁在 ffi_barrier tests）。
    let n = (HOST_VTABLE.get_workspace_dir.unwrap())(std::ptr::null_mut(), 0);
    assert_eq!(n, -1);
}

/// 桥漏斗（集群 merge_rendezvous_members / server 受理臂）在插件循环线程
/// 上被本回调调用——sink 闭包内 panic 是 notify_* 最现实的 panic 源。
#[cfg(feature = "cluster")]
#[test]
fn bridge_sink_panic_does_not_cross_ffi_boundary() {
    use nemesis_cluster::roaming::plugin_bridge::{self, IncomingConn};
    plugin_bridge::set_incoming_sink(std::sync::Arc::new(|_: &IncomingConn| {
        panic!("incoming sink exploded")
    }));
    plugin_bridge::set_members_sink(std::sync::Arc::new(|_: &str| {
        panic!("members sink exploded")
    }));
    let json = CString::new("{}").unwrap();
    (HOST_VTABLE.notify_incoming.unwrap())(7, 0, std::ptr::null());
    (HOST_VTABLE.notify_members.unwrap())(json.as_ptr());

    // 复位：incoming 清回 None；members 无 clear 面，挂回与「未挂载」等价
    // 的空操作（本测试进程无成员包消费方）。
    plugin_bridge::clear_incoming_sink();
    plugin_bridge::set_members_sink(std::sync::Arc::new(|_: &str| {}));
}

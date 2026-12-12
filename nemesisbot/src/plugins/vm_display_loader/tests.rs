//! [`super`] 单测：端口查询语义 + workspace 写入约定。不 dlopen（真插件
//! cdylib 归 build 脚本/e2e 面）。签名闸口径与 find_path 的钉死
//! 用例在 [`crate::plugins::plugin_lib`]（统一定义搬家，测试跟着搬）。

use super::*;

/// 端口查询：supervisor 缺席（未 set 静态槽）= INTERNAL 错误码。
#[test]
fn port_query_without_supervisor_is_internal_error() {
    // 注意：模块级 OnceLock——若同 binary 其他测试已 set supervisor，
    // 本断言改为走有 supervisor 分支也成立（空 registry → 未知 agent）。
    match SUPERVISOR.get() {
        None => {
            let rc = host_display_port_query(c"agent-x".as_ptr());
            assert_eq!(rc, PORT_QUERY_ERR_INTERNAL);
        }
        Some(_) => {
            let rc = host_display_port_query(c"no-such-agent".as_ptr());
            assert_eq!(rc, PORT_QUERY_ERR_UNKNOWN);
        }
    }
}

/// 端口查询：null agent id = UNKNOWN（不崩）。
#[test]
fn port_query_null_agent_is_unknown() {
    // null 分支在 supervisor 检查之后——supervisor 缺席时先报 INTERNAL。
    if SUPERVISOR.get().is_some() {
        let rc = host_display_port_query(std::ptr::null());
        assert_eq!(rc, PORT_QUERY_ERR_UNKNOWN);
    }
}

/// workspace 路径写入：截断拒绝（-1）、精确写入成功。
#[test]
fn write_cstr_semantics() {
    let mut buf = [0i8; 16];
    let n = write_cstr(buf.as_mut_ptr() as *mut c_char, buf.len(), "short");
    assert_eq!(n, 5);
    // 截断：容量不足 = -1。
    let mut tiny = [0i8; 4];
    assert_eq!(
        write_cstr(tiny.as_mut_ptr() as *mut c_char, tiny.len(), "toolong"),
        -1
    );
    assert_eq!(write_cstr(std::ptr::null_mut(), 16, "x"), -1);
}

/// shutdown 幂等：插件缺席时静默 no-op（不 panic）。
#[test]
fn shutdown_absent_is_noop() {
    shutdown_plugin_vm();
}

/// BUG-20261201-129 同族回归锁（mail_loader 锚定测试同款）：LOADED 假
/// （测试进程从未 load 成功——load_plugin_vm 需要真插件 + VmSupervisor，
/// 测试恒不触发，旗标恒假）时 shutdown 不得对在场 DLL dlopen——Windows
/// 上已加载模块的文件删不掉，remove 成功 = 未 dlopen 直接证明。fixture
/// 用系统 DLL 拷贝（find_path 只看文件名在场；本模块其余测试不触
/// find_path，无需共锁）。
#[test]
#[cfg(windows)]
fn shutdown_before_load_never_dlopens_present_file() {
    assert!(
        !super::LOADED.load(std::sync::atomic::Ordering::Relaxed),
        "前置：本测试进程从未成功装载 plugin-vm（LOADED 必须为假）"
    );
    let path = std::env::current_exe()
        .expect("current_exe")
        .parent()
        .expect("exe parent")
        .join("plugins")
        .join("plugin_vm.dll");
    std::fs::create_dir_all(path.parent().unwrap()).expect("建 plugins 目录");
    std::fs::copy(r"C:\Windows\System32\version.dll", &path)
        .expect("fixture 拷贝（version.dll 全 Windows 在场）");
    shutdown_plugin_vm();
    let removed = std::fs::remove_file(&path).is_ok();
    assert!(
        removed,
        "shutdown 未装载时不得 dlopen 在场 DLL（文件可删除 = 未加载）"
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
    // 经 vtable 函数指针直调真实回调：回调体以 tracing 收尾，subscriber 在
    // event 内 panic = 一次真实的回调体 panic。屏障缺失时 unwind 穿
    // extern "C" 边界 = 测试进程 abort（进程级红不是断言红）。
    let vt = build_vtable();
    let tag = c"plugin-vm";
    let msg = c"hello";
    tracing::subscriber::with_default(PanickingSubscriber, || {
        for lvl in 0..6 {
            (vt.log.unwrap())(lvl, tag.as_ptr(), msg.as_ptr());
        }
        (vt.audit_event.unwrap())(tag.as_ptr(), msg.as_ptr());
    });
    // 屏障拦下后回调仍可用（没有毒化任何进程级状态）。
    (vt.audit_event.unwrap())(tag.as_ptr(), msg.as_ptr());
    (vt.log.unwrap())(2, tag.as_ptr(), msg.as_ptr());
}

#[test]
fn workspace_dir_callback_null_buffer_returns_minus_1() {
    // WORKSPACE_ROOT 未 set / null 缓冲 = -1（契约既有词汇）；panic 兜底与
    // 之同码（兜底臂本身无可注入的 panic 源，机制级锁在 ffi_barrier tests）。
    // port_query 同理兜底 PORT_QUERY_ERR_INTERNAL（契约既有「supervisor
    // 不可得」码，见上方 port_query_without_supervisor_is_internal_error）。
    let vt = build_vtable();
    let n = (vt.get_workspace_dir.unwrap())(std::ptr::null_mut(), 0);
    assert_eq!(n, -1);
}

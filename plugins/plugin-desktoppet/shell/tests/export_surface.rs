//! 导出面集成测试：经真实 DLL（LoadLibrary 全链）验 ABI 版本、身份、
//! 工具清单、UI 清单/资源、初始化前后拒绝语义，以及单 dll 融合面的
//! pet_* 宿主导出在场性。自声明的 vtable 副本若与壳的 repr(C) 布局漂移，
//! 这里第一个红。

mod common;

use common::{CAPTURED_LOG, DATA_DIR_REQUESTS, PluginDll, ensure_dll, test_host};
use std::sync::{Mutex, MutexGuard};

/// DLL 全局态单进程共享：所有触状态的测试串行。
static STATE_LOCK: Mutex<()> = Mutex::new(());

fn locked() -> MutexGuard<'static, ()> {
    STATE_LOCK.lock().expect("导出面状态锁")
}

fn fresh_dll() -> PluginDll {
    let dll = PluginDll::load(&ensure_dll());
    // 清冻结位（前序测试可能冻结过）+ 确保停机态。
    dll.emergency_stop(0);
    dll
}

#[test]
fn abi_and_identity_report_expected_values() {
    let dll = fresh_dll();
    assert_eq!(dll.abi_version(), 3, "ABI 版本必须钉在 3");
    assert_eq!(dll.plugin_name(), "desktoppet");
}

#[test]
fn tools_list_is_parseable_five_tool_catalog() {
    let dll = PluginDll::load(&ensure_dll());
    let raw = dll.tools_list();
    let list: Vec<serde_json::Value> =
        serde_json::from_str(&raw).expect("tools_list 必须是 JSON 数组");
    assert_eq!(list.len(), 5, "五个工具：query/act/launch/quit/auto_start");
    let names: Vec<&str> = list
        .iter()
        .map(|t| t["name"].as_str().expect("name 字段"))
        .collect();
    assert_eq!(names, ["query", "act", "launch", "quit", "auto_start"]);
    let ops: Vec<&str> = list
        .iter()
        .map(|t| t["operation_type"].as_str().expect("operation_type 字段"))
        .collect();
    assert_eq!(ops, ["read", "write", "write", "write", "write"]);
    for t in &list {
        assert_eq!(t["min_tier"], "big", "全工具 min_tier=big");
        assert_eq!(t["mode"], "sync", "全工具 sync 形态");
    }
    assert!(
        list[0]["parameters"].is_object(),
        "query 必须带 object 参数 schema"
    );
    assert!(
        list[1]["parameters"].is_object(),
        "act 必须带 object 参数 schema"
    );
    assert!(list[2]["parameters"].is_null(), "launch 无参");
    assert!(list[3]["parameters"].is_null(), "quit 无参");
    assert!(
        list[4]["parameters"].is_object(),
        "auto_start 必须带 enabled 参数 schema"
    );
}

#[test]
fn ui_manifest_and_resources_round_trip_via_dll() {
    let dll = PluginDll::load(&ensure_dll());
    let manifest_raw = dll.ui_manifest();
    let m: serde_json::Value = serde_json::from_str(&manifest_raw).expect("ui_manifest JSON 解析");
    assert_eq!(m["title"], "桌宠");
    assert_eq!(m["nav_label"], "桌宠");
    assert_eq!(m["ui_tool_scope"], "write");
    let sections = m["sections"].as_array().expect("sections 数组");
    let ids: Vec<&str> = sections
        .iter()
        .map(|s| s["id"].as_str().expect("section id"))
        .collect();
    assert_eq!(ids, ["status", "look", "behavior", "actions"]);

    // 资源信封三件套都能取回并 base64 解码。
    for (name, marker) in [
        ("index.html", "<!DOCTYPE html>"),
        ("style.css", ":root"),
        ("app.js", "plugin_desktoppet"),
    ] {
        let envelope = dll
            .ui_resource(name)
            .unwrap_or_else(|| panic!("资源 {name} 必须在场"));
        let res: serde_json::Value = serde_json::from_str(&envelope).expect("资源信封 JSON");
        let mime = res["mime"].as_str().expect("mime 字段");
        assert!(mime.contains('/'), "mime 必须带 /：{mime}");
        let b64 = res["data_base64"].as_str().expect("data_base64 字段");
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .unwrap_or_else(|e| panic!("资源 {name} base64 解码失败: {e}"));
        let text = String::from_utf8(bytes).expect("文本资源必为 UTF-8");
        assert!(
            text.contains(marker),
            "资源 {name} 内容与内嵌源不符（缺 {marker}）"
        );
    }
    assert!(dll.ui_resource("nope.css").is_none(), "未知资源名返回 null");
}

#[test]
fn before_init_everything_refuses() {
    let _g = locked();
    let dll = fresh_dll();
    assert!(dll.status().is_none(), "未初始化时 np_status 必须为 null");
    assert_eq!(dll.np_start(), -2, "未初始化 np_start → INTERNAL");
    let res: serde_json::Value = serde_json::from_str(&dll.tool_execute(
        "query",
        r#"{"action":"state"}"#,
        r#"{"source":"agent"}"#,
    ))
    .expect("结果 JSON");
    assert_eq!(res["is_error"], true);
    let content = res["content"].as_str().expect("content 字符串");
    assert!(
        content.contains("np_init"),
        "未初始化文案必须点名 np_init：{content}"
    );
    // 幂等清场：未初始化时 stop/shutdown 也应返回 OK。
    assert_eq!(dll.np_stop(), 0);
    assert_eq!(dll.np_shutdown(), 0);
}

#[test]
fn init_rejects_null_and_version_zero_host() {
    let _g = locked();
    let dll = fresh_dll();
    assert_eq!(dll.np_init(std::ptr::null()), -1, "null host → INVALID_ARG");
    let zero = common::HostVtable {
        version: 0,
        ..test_host()
    };
    assert_eq!(dll.np_init(&zero), -1, "version==0 → INVALID_ARG");
}

#[test]
fn init_lifecycle_and_stopped_refusal_via_dll() {
    let _g = locked();
    let dll = fresh_dll();

    let log_before = CAPTURED_LOG.lock().expect("捕获锁").len();
    let dir_before = DATA_DIR_REQUESTS.lock().expect("捕获锁").len();
    assert_eq!(dll.np_init(&test_host()), 0, "合法 host 初始化成功");
    // data-dir 请求恰好一次（日志槽安装走同一次 init）。
    assert_eq!(
        DATA_DIR_REQUESTS.lock().expect("捕获锁").len(),
        dir_before + 1,
        "init 应向宿主要恰好一次 data-dir"
    );
    assert!(
        CAPTURED_LOG.lock().expect("捕获锁").len() > log_before,
        "init 必须打初始化日志"
    );

    let status = dll.status().expect("初始化后 status 非 null");
    let st: serde_json::Value = serde_json::from_str(&status).expect("status JSON");
    assert_eq!(st["phase"], "stopped", "初始阶段=stopped");
    assert_eq!(st["plugin"], "desktoppet");
    assert_eq!(st["frozen"], false);

    // 停机态下工具诚实拒绝（不是假成功）。
    let res: serde_json::Value = serde_json::from_str(&dll.tool_execute(
        "query",
        r#"{"action":"state"}"#,
        r#"{"source":"agent"}"#,
    ))
    .expect("结果 JSON");
    assert_eq!(res["is_error"], true);
    let content = res["content"].as_str().expect("content");
    assert!(
        content.contains("桌宠插件已停机"),
        "停机拒绝文案：{content}"
    );

    // 幂等停机 + 复位。状态槽保留（契约：np_stop 后再 np_start = 全新
    // 监督线程，槽不可清；与 lib_tests「shutdown 保留状态槽」同源）。
    assert_eq!(dll.np_stop(), 0);
    assert_eq!(dll.np_stop(), 0, "np_stop 幂等");
    assert_eq!(dll.np_shutdown(), 0);
    assert_eq!(dll.np_shutdown(), 0, "np_shutdown 幂等");
    let after: serde_json::Value =
        serde_json::from_str(&dll.status().expect("shutdown 保留状态槽")).expect("status JSON");
    assert_eq!(after["frozen"], false, "shutdown 复位急停");
    assert_eq!(after["phase"], "stopped", "shutdown 后阶段=stopped");
}

#[test]
fn estop_freezes_tools_via_dll() {
    let _g = locked();
    let dll = fresh_dll();
    assert_eq!(dll.np_init(&test_host()), 0);
    assert_eq!(dll.emergency_stop(1), 0, "急停置位成功");

    let status: serde_json::Value =
        serde_json::from_str(&dll.status().expect("status")).expect("status JSON");
    assert_eq!(status["frozen"], true, "status 投影 frozen=true");

    // UI 源也冻结（急停无豁免通道）。
    let res: serde_json::Value = serde_json::from_str(&dll.tool_execute(
        "query",
        r#"{"action":"state"}"#,
        r#"{"source":"ui-direct"}"#,
    ))
    .expect("结果 JSON");
    assert_eq!(res["is_error"], true);
    let content = res["content"].as_str().expect("content");
    assert!(content.contains("急停"), "冻结文案必点急停：{content}");

    assert_eq!(dll.emergency_stop(1), 0, "急停置位幂等");
    assert_eq!(dll.emergency_stop(0), 0, "解除成功");
    let after: serde_json::Value =
        serde_json::from_str(&dll.status().expect("status")).expect("status JSON");
    assert_eq!(after["frozen"], false);
    assert_eq!(dll.np_shutdown(), 0);
}

/// 单 dll 融合回归锁：pet_* 宿主 ABI 六导出必须随壳 cdylib 一起出场。
///
/// 机制是两条工具链行为的叠加，任何一条变了都是**静默**丢导出：
/// ① rustc 为 cdylib 生成的 DEF 会列出上游 rlib 的 `#[no_mangle]` 符号；
/// ② 链接器对「DEF 列了、定义却没被拉进链接」的导出不报错直接丢弃。
/// `src/lib.rs` 的 `#[used]` 锚表把六个符号钉成链接根，导出才兑现（对照
/// 实验：锚表去掉后产物只剩 13 个 np_*，链接零告警）。丢了的后果在别的
/// 进程才暴露——nemesisbot pet 进程 LoadLibrary 后取 pet_* 失败、桌宠
/// 起不来。所以这里经 LoadLibrary / GetProcAddress 全链钉在场性；debug
/// 与 release（thin LTO）两 profile 都要过——`ensure_dll` 跟随测试二进制
/// 自身的 profile，CI 以 `--release` 跑的就是出货形态。
#[test]
fn pet_host_abi_exports_live_in_the_fused_dll() {
    let dll = PluginDll::load(&ensure_dll());
    let missing = dll.missing_pet_exports();
    assert!(
        missing.is_empty(),
        "pet_* 导出缺席 {missing:?}（六个应全在场）——核对 src/lib.rs 的 PET_ANCHOR_* \
         锚表是否与 pet/src/ffi.rs 导出面同步、链接器是否丢弃了导出"
    );

    // 握手值：与 pet crate 常量同源，另字面钉 2——nemesisbot pet_worker.rs 的
    // HOST_PET_ABI_VERSION 精确匹配握手，升版必须两侧同步，这里逼改动方路过。
    assert_eq!(dll.pet_abi_version(), desktop_pet::ffi::PET_ABI_VERSION);
    assert_eq!(
        dll.pet_abi_version(),
        2,
        "pet ABI 版本字面钉：升版须同步 nemesisbot/src/pet_worker.rs 的 HOST_PET_ABI_VERSION"
    );

    // 本进程没起过桌宠宿主：未运行 + 命令诚实拒绝（响应串经 pet_free_string 归还）。
    assert!(!dll.pet_is_running(), "未 pet_start 的进程内宿主不应在跑");
    let reply: serde_json::Value = serde_json::from_str(&dll.pet_command(r#"{"action":"state"}"#))
        .expect("pet_command 响应是 JSON");
    assert_eq!(reply, serde_json::json!({ "ok": false, "err": "未启动" }));
}

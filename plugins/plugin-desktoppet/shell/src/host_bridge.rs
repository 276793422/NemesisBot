//! 宿主消费方请求桥：工具面经宿主 `request_consumer` vtable 槽把
//! `desktoppet.*` 命令投递进统一基础通道（B2 迁移——此前直连 pet 行协议
//! TCP）。超时 / 路由 / 断链语义全部住在宿主注入侧（nemesisbot 装配器），
//! 本模块只做 FFI 封装与应答分类。
//!
//! 生产投递入口只有 [`request_pet`]（路由名固定 = 注册名，见其文档的路由名
//! 纪律）；底层 [`request`] 私有。
//!
//! `np_init` 收到的 HostServices 指针只在调用期保证有效——这里只摘出
//! `request_consumer` / `free_string` 两个函数指针存起来（函数指针是宿主
//! 进程内的代码地址，Library 永不 unload，所以长期持有成立），整张 vtable
//! 不留（[`crate::logging`] 同款纪律）。
//!
//! 应答分类与 [`crate::protocol::Reply`] 对齐：`ok:true` = Ok；
//! `err == "timeout"` = Timeout（指令已入队）；其他 `ok:false` = Err；
//! 宿主 -6 信封按前缀分诊：`consumer request timeout`（hub 等待应答超时，
//! 帧已入队）映射 Timeout；`consumer send failed`（send_bounded 拒绝、帧
//! 从未入队，文案自带 timeout 字样但挂起语义不成立）与其余（无连接 / 链路
//! 丢失 / 未注册名）映射 Unreachable——工具面据此决定「挂起」还是「报错
//! + kick」。

use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::sync::RwLock;
use std::time::Duration;

use serde_json::Value;

use crate::host_services::HostServices;
use crate::protocol::Reply;

/// `request_consumer` 契约（真相源：`crates/nemesis-plugin/src/host_services.rs`）：
/// 0 = 成功（`out_response` 指向宿主分配的应答行）；-6 = 请求失败（细节在
/// `out_response` 的 `{"error":...}` 信封）；其余负值 = 槽/参数面错误。
type RequestFn = extern "C" fn(
    plugin_name: *const c_char,
    payload: *const c_char,
    timeout_ms: u32,
    out_response: *mut *mut c_char,
) -> i32;
type FreeFn = extern "C" fn(ptr: *mut c_char);

static HOST_REQUEST: RwLock<Option<RequestFn>> = RwLock::new(None);
static HOST_FREE: RwLock<Option<FreeFn>> = RwLock::new(None);

/// 摘出两个函数指针（`np_init` 调一次；宿主没给槽 = 请求诚实报错）
pub fn install(host: &HostServices) {
    let mut w = HOST_REQUEST.write().unwrap_or_else(|p| p.into_inner());
    *w = host.request_consumer;
    let mut w = HOST_FREE.write().unwrap_or_else(|p| p.into_inner());
    *w = host.free_string;
}

fn request_slot() -> Option<RequestFn> {
    *HOST_REQUEST.read().unwrap_or_else(|p| p.into_inner())
}

fn free_slot() -> Option<FreeFn> {
    *HOST_FREE.read().unwrap_or_else(|p| p.into_inner())
}

/// 归还宿主分配的应答字符串（契约：谁分配谁释放；没装 free_string 时
/// 只能泄漏——宿主侧异常形态，不阻塞请求面）
fn free_host_string(ptr: *mut c_char) {
    if let Some(free) = free_slot() {
        free(ptr);
    }
}

/// 读回宿主填的应答行并归还内存。返回 None = 宿主没填（信封留空形态）。
fn take_response(out: *mut *mut c_char) -> Option<String> {
    if out.is_null() {
        return None;
    }
    let ptr = unsafe { *out };
    if ptr.is_null() {
        return None;
    }
    let s = unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned();
    free_host_string(ptr);
    Some(s)
}

/// 桌宠工具面的**唯一**投递入口：路由名固定 = 本插件注册名
/// [`crate::PLUGIN_FILE_STEM`]。
///
/// # 路由名纪律（2026-12-26 B2 活体验收缺陷的根修）
///
/// 宿主 `request_consumer` 按**插件注册名**校验路由（契约原文见
/// `crates/nemesis-plugin/src/host_services.rs`），gateway 装配消费方枢纽时
/// 登记的也是注册名。裸身份名 `desktoppet`（[`crate::PLUGIN_NAME`]）只是
/// 工具前缀——当路由键传会被宿主以 `no consumer hub for plugin 'desktoppet'`
/// 拒绝，而 pet 的反连连接其实好好的（错误文案「连不上桌宠」会误导排障）。
/// 所以路由名的知识只住这一个函数：底层 [`request`] 刻意私有，crate 内
/// 其他模块无法自行挑名字投递（编译器兜底）。
///
/// 语义同 [`request`]：`Err` = 桥不可用；`Ok(Reply::..)` = 应答四态。
pub fn request_pet(payload: &str, timeout: Duration) -> Result<Reply, String> {
    request(crate::PLUGIN_FILE_STEM, payload, timeout)
}

/// 经宿主统一通道投递一行请求并按 [`Reply`] 四态分类（路由名由调用方给）
/// ——**仅 [`request_pet`] 与本模块测试可调**，生产调用面走 [`request_pet`]。
///
/// `Err` 臂 = 桥不可用（宿主未接线 / 参数无效 / 编码失败）——工具面把它当
/// 「连不上桌宠」呈现并 kick（与行协议时代 Unreachable 的处置同源）。
fn request(plugin_name: &str, payload: &str, timeout: Duration) -> Result<Reply, String> {
    let Some(request) = request_slot() else {
        return Err("宿主未接线（request_consumer 缺席）".to_string());
    };
    let (Ok(name), Ok(line)) = (
        CString::new(plugin_name),
        CString::new(payload.replace('\0', " ")),
    ) else {
        return Err("参数编码失败".to_string());
    };
    let mut out: *mut c_char = std::ptr::null_mut();
    let code = request(
        name.as_ptr(),
        line.as_ptr(),
        timeout.as_millis() as u32,
        &mut out,
    );
    // 无论状态码是什么，宿主交出的应答缓冲都必须归还（谁分配谁释放）——
    // 曾有早退臂（-1/-2/-4/未知码）跳过归还，宿主侧按缓冲泄漏
    //（BUG-20261230-005）。take_response 对空指针诚实返回 None。
    let resp = take_response(&mut out);
    match code {
        0 => {
            let Some(resp) = resp else {
                return Ok(Reply::Unreachable("宿主未回填应答".to_string()));
            };
            match serde_json::from_str::<Value>(&resp) {
                Ok(v) => Ok(Reply::from_frame(v)),
                Err(e) => Ok(Reply::Unreachable(format!("应答不是 JSON：{e}"))),
            }
        }
        -6 => {
            let Some(resp) = resp else {
                return Ok(Reply::Unreachable("宿主未回填错误信封".to_string()));
            };
            let error = serde_json::from_str::<Value>(&resp)
                .ok()
                .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_string))
                .unwrap_or(resp);
            Ok(classify_host_error(&error))
        }
        -1 => Err("参数无效".to_string()),
        -2 => Err("响应编码失败".to_string()),
        -4 => Err("宿主未接线".to_string()),
        other => Err(format!("宿主返回未知状态码 {other}")),
    }
}

/// 宿主 -6 错误消息分类。前缀精确分诊：**只有** hub 等待应答超时
/// （`consumer request timeout after {..}`，帧已入队、桌宠没在限时内应答）
/// 映射 Reply::Timeout——挂起语义成立。hub 投递失败（`consumer send failed:
/// send queue backlog timeout after 3s ...`，send_bounded 拒绝、**帧从未
/// 入队**）的文案自带 "timeout" 字样，曾被子串匹配误判成 Timeout，把「没送
/// 到」谎报成「已入队在等」（BUG-20261230-005）——现在连同 `send queue
/// stopped` 一起落 Unreachable（工具面如实报「连不上桌宠」并 kick）。
fn classify_host_error(error: &str) -> Reply {
    if error.starts_with("consumer request timeout") {
        Reply::Timeout
    } else {
        Reply::Unreachable(error.to_string())
    }
}

/// 测试注入：直接装函数指针（真宿主 = np_init 摘自 vtable）。每个用例
/// 结束必须 [`cleanup`] 还原——静态槽跨测试存活。
#[cfg(test)]
pub(crate) fn install_raw(request: Option<RequestFn>, free: Option<FreeFn>) {
    *HOST_REQUEST.write().unwrap_or_else(|p| p.into_inner()) = request;
    *HOST_FREE.write().unwrap_or_else(|p| p.into_inner()) = free;
}

/// 拔掉两个槽（测试还原用）
#[cfg(test)]
pub(crate) fn cleanup() {
    install_raw(None, None);
}

#[cfg(test)]
mod tests;

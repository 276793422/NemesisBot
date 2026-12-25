//! 平台相关的小件：交互会话判定、无窗拉起旗标。
//!
//! 桌宠执行体只在 Windows 上有意义；非 Windows 编译为桩（壳保持可编译、
//! 单测照跑）。手写 FFI（壳不引 winapi——两个 API 不值一个依赖）。
//! （历史注记：`dll_dir`（本 DLL 所在目录）随进程形态重构移除——执行体
//! 定位改走宿主 `current_exe`，shell dll 自身目录不再是执行体缺省落点。）

/// 当前进程是否处在可交互的桌面会话（有可见窗口站）。
/// `None` = 判定不可用，按可交互处理（不因为探针失灵就把桌宠判死）。
pub fn interactive_session() -> Option<bool> {
    imp::interactive_session()
}

/// 拉起执行体的进程创建旗标（Windows = CREATE_NO_WINDOW；执行体是控制台
/// 子系统程序，不设会冒出一个黑框）
pub fn no_window_flags() -> u32 {
    imp::no_window_flags()
}

#[cfg(windows)]
mod imp {
    type Handle = *mut core::ffi::c_void;

    /// USEROBJECTFLAGS 的查询索引
    const UOI_FLAGS: i32 = 1;
    /// 窗口站对 winsta0 可见（= 有可交互桌面）
    const WSF_VISIBLE: u32 = 0x1;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    #[link(name = "user32")]
    unsafe extern "system" {
        unsafe fn GetProcessWindowStation() -> Handle;
        unsafe fn GetUserObjectInformationW(
            obj: Handle,
            index: i32,
            info: *mut core::ffi::c_void,
            len: u32,
            needed: *mut u32,
        ) -> i32;
    }

    /// USEROBJECTFLAGS（三个 DWORD）
    #[repr(C)]
    struct UserObjectFlags {
        inherit: u32,
        reserved: u32,
        flags: u32,
    }

    pub fn interactive_session() -> Option<bool> {
        // SAFETY: 窗口站句柄是进程级伪句柄（不需关闭）；输出指针均为有效栈变量，
        // 长度与结构体大小一致。
        unsafe {
            let station = GetProcessWindowStation();
            if station.is_null() {
                return None;
            }
            let mut flags = UserObjectFlags {
                inherit: 0,
                reserved: 0,
                flags: 0,
            };
            let mut needed: u32 = 0;
            let ok = GetUserObjectInformationW(
                station,
                UOI_FLAGS,
                (&mut flags as *mut UserObjectFlags).cast(),
                std::mem::size_of::<UserObjectFlags>() as u32,
                &mut needed,
            );
            (ok != 0).then_some(flags.flags & WSF_VISIBLE != 0)
        }
    }

    pub fn no_window_flags() -> u32 {
        CREATE_NO_WINDOW
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn interactive_session() -> Option<bool> {
        None
    }

    pub fn no_window_flags() -> u32 {
        0
    }
}

#[cfg(test)]
mod tests;

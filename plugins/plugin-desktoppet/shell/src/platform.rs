//! 平台相关的小件：本 DLL 自身所在目录、交互会话判定、无窗拉起旗标。
//!
//! 桌宠执行体只在 Windows 上有意义；非 Windows 编译为桩（壳保持可编译、
//! 单测照跑）。手写 FFI（壳不引 winapi——四个 API 不值一个依赖）。

/// 本 DLL 所在目录（执行体缺省位置 = 这里的 `desktop-pet.exe`）。取不到 = None。
pub fn dll_dir() -> Option<std::path::PathBuf> {
    imp::dll_dir()
}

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
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::path::{Path, PathBuf};

    type Hmodule = *mut core::ffi::c_void;
    type Handle = *mut core::ffi::c_void;

    // GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT
    const FROM_ADDRESS: u32 = 0x4;
    const UNCHANGED_REFCOUNT: u32 = 0x2;
    /// USEROBJECTFLAGS 的查询索引
    const UOI_FLAGS: i32 = 1;
    /// 窗口站对 winsta0 可见（= 有可交互桌面）
    const WSF_VISIBLE: u32 = 0x1;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        unsafe fn GetModuleHandleExW(
            flags: u32,
            module_name: *const u16,
            module: *mut Hmodule,
        ) -> i32;
        unsafe fn GetModuleFileNameW(module: Hmodule, filename: *mut u16, size: u32) -> u32;
    }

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

    /// 落在本 DLL 里的静态量：GetModuleHandleExW(FROM_ADDRESS) 的定位锚
    /// （地址属于哪个模块，取到的就是哪个模块——不依赖加载路径与文件名）
    static ANCHOR: u8 = 0;

    /// USEROBJECTFLAGS（三个 DWORD）
    #[repr(C)]
    struct UserObjectFlags {
        inherit: u32,
        reserved: u32,
        flags: u32,
    }

    pub fn dll_dir() -> Option<PathBuf> {
        // SAFETY: 锚地址是本 DLL 数据段里的静态量（生命周期 'static）；
        // 两个输出指针都指向有效的栈变量；句柄引用计数不变（UNCHANGED_REFCOUNT）。
        unsafe {
            let mut module: Hmodule = std::ptr::null_mut();
            if GetModuleHandleExW(
                FROM_ADDRESS | UNCHANGED_REFCOUNT,
                (&ANCHOR as *const u8).cast::<u16>(),
                &mut module,
            ) == 0
            {
                return None;
            }
            let mut buf = vec![0u16; 1024];
            let n = GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) as usize;
            if n == 0 || n >= buf.len() {
                return None;
            }
            buf.truncate(n);
            let path = PathBuf::from(OsString::from_wide(&buf));
            path.parent()
                .filter(|p: &&Path| !p.as_os_str().is_empty())
                .map(Path::to_path_buf)
        }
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
    use std::path::PathBuf;

    pub fn dll_dir() -> Option<PathBuf> {
        None
    }

    pub fn interactive_session() -> Option<bool> {
        None
    }

    pub fn no_window_flags() -> u32 {
        0
    }
}

#[cfg(test)]
mod tests;

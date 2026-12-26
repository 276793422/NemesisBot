//! 平台相关的小件：交互会话判定、无窗拉起旗标、子进程拉起（句柄继承
//! 白名单）。
//!
//! 桌宠执行体只在 Windows 上有意义；非 Windows 编译为桩（壳保持可编译、
//! 单测照跑）。手写 FFI（壳不引 winapi——这点 API 数量不值一个依赖）。
//! （历史注记：`dll_dir`（本 DLL 所在目录）随进程形态重构移除——执行体
//! 定位改走宿主 `current_exe`，shell dll 自身目录不再是执行体缺省落点。）

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;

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

/// 拉起规格（平台无关）：执行体路径 + 环境覆盖 + 工作目录 + stderr 落点。
pub struct SpawnSpec {
    pub exe: PathBuf,
    /// 覆盖到父进程环境之上的键值（键大小写不敏感去重；其余父环境全量继承——
    /// std `Command` 缺省语义同款）
    pub env_overrides: Vec<(OsString, OsString)>,
    pub current_dir: Option<PathBuf>,
    /// stderr 落点（None = 丢弃到 NUL 设备）
    pub err_log: Option<PathBuf>,
}

/// 已拉起的子进程（观察面：退出轮询；句柄随 drop 关闭——std `Child` 同款
/// 语义）。pid 不暴露：壳对执行体只有「拉起 / 观察退出」两个动作（不结束
/// 任何桌宠进程），桌宠在场身份走端口文件协议自报，不走拉起句柄。
pub use imp::SpawnedProcess;

/// 拉起子进程，**句柄继承面 = 白名单内仅三流**（stdin/stdout/stderr）。
///
/// 背景：stable std `Command::spawn` 在 Windows 上以 `bInheritHandles=TRUE`
/// 全量继承父进程的可继承句柄，且 stable 无公开 API 构造
/// `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` 白名单——gateway 进程里 mio 1.2.0
/// 建法可继承的监听套接字会被长寿桌宠子进程带着，gateway 死后仍占端口
/// （幽灵端口，见 BUG 文档「2026-12-26_子进程继承网关监听套接字致幽灵端口」；
/// 双修之 (b)：(a) = 主仓 mio 升 1.2.6 套接字改不可继承建法，(b) = 本函数
/// 把继承面钉死到三流，纵深防御兜底任意其他可继承句柄）。实现：手写
/// `CreateProcessW` + 属性表 `HANDLE_LIST`（stdin/stdout 接 `\\.\NUL`、
/// stderr 接 err_log 或 NUL）；`lpApplicationName=NULL`、命令行为单个引号
/// 全路径——`.bat`/`.cmd` 经 `cmd.exe` 内建路由（std 同款语义）。错误信息
/// 带阶段名（三流打开 / 属性表 / CreateProcessW）。
pub fn spawn_with_stream_only_handles(spec: SpawnSpec) -> io::Result<SpawnedProcess> {
    imp::spawn(spec)
}

/// 按进程号强制结束桌宠执行体（quit 工具超时兜底）。映像名核验防 PID 复用
/// 误杀：句柄打开成功后先读进程映像文件名比对，对不上拒绝终止。
/// 已知边界：比对只到文件名级——同文件名异路径的冒名进程防不住（B3 收尾
/// 核注；PID 复用防护已做，路径级核验挂账远期）。
/// `Err` = 打开/核验/终止失败（细节人话）；`Ok` = 终止请求已送达并等到退出
/// （或回收超时——终止请求已送达，回收交 OS）。
pub fn terminate_pid_verified(pid: u32, image_name: &str) -> Result<(), String> {
    imp::terminate_pid_verified(pid, image_name)
}

#[cfg(windows)]
mod imp {
    use std::ffi::{OsStr, OsString};
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

    type Handle = *mut core::ffi::c_void;

    /// USEROBJECTFLAGS 的查询索引
    const UOI_FLAGS: i32 = 1;
    /// 窗口站对 winsta0 可见（= 有可交互桌面）
    const WSF_VISIBLE: u32 = 0x1;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    // —— 句柄白名单拉起用的旗标（探针 inh_probe 实证配方）——
    /// 启用 STARTUPINFOEXW（属性表形态）
    const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
    /// 环境块是 UTF-16
    const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;
    /// hStdInput/hStdOutput/hStdError 三字段生效
    const STARTF_USESTDHANDLES: u32 = 0x0000_0100;
    /// 属性表槽位：句柄继承白名单（PROC_THREAD_ATTRIBUTE_HANDLE_LIST）
    const PROC_THREAD_ATTRIBUTE_HANDLE_LIST: usize = 0x0002_0002;
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const FILE_SHARE_READ_WRITE: u32 = 0x3;
    const OPEN_EXISTING: u32 = 3;
    /// 存在即截断（= `File::create` 语义）
    const CREATE_ALWAYS: u32 = 2;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
    /// WaitForSingleObject：仍在运行
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_TIMEOUT: u32 = 0x0000_0102;
    const PROCESS_TERMINATE: u32 = 0x0000_0001;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x0000_1000;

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

    #[link(name = "kernel32")]
    unsafe extern "system" {
        unsafe fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            sa: *const SecurityAttributes,
            disposition: u32,
            flags: u32,
            template: Handle,
        ) -> Handle;
        unsafe fn CreateProcessW(
            app: *const u16,
            cmd: *mut u16,
            pa: *const SecurityAttributes,
            ta: *const SecurityAttributes,
            inherit: i32,
            flags: u32,
            env: *const core::ffi::c_void,
            cwd: *const u16,
            si: *const StartupInfoW,
            pi: *mut ProcessInformation,
        ) -> i32;
        unsafe fn CloseHandle(h: Handle) -> i32;
        unsafe fn WaitForSingleObject(h: Handle, ms: u32) -> u32;
        unsafe fn GetExitCodeProcess(h: Handle, code: *mut u32) -> i32;
        unsafe fn InitializeProcThreadAttributeList(
            list: *mut core::ffi::c_void,
            count: u32,
            flags: u32,
            size: *mut usize,
        ) -> i32;
        unsafe fn UpdateProcThreadAttribute(
            list: *mut core::ffi::c_void,
            flags: u32,
            attr: usize,
            value: *mut core::ffi::c_void,
            cb_size: usize,
            prev: *mut core::ffi::c_void,
            ret_size: *mut usize,
        ) -> i32;
        unsafe fn DeleteProcThreadAttributeList(list: *mut core::ffi::c_void);
        unsafe fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
        unsafe fn QueryFullProcessImageNameW(
            h: Handle,
            flags: u32,
            exe: *mut u16,
            size: *mut u32,
        ) -> i32;
        unsafe fn TerminateProcess(h: Handle, code: u32) -> i32;
    }

    /// SECURITY_ATTRIBUTES（三流句柄要带 b_inherit_handle=TRUE）
    #[repr(C)]
    struct SecurityAttributes {
        n_length: u32,
        lp_security_descriptor: Handle,
        b_inherit_handle: i32,
    }

    #[repr(C)]
    struct StartupInfoW {
        cb: u32,
        lp_reserved: *mut u16,
        lp_desktop: *mut u16,
        lp_title: *mut u16,
        dw_x: u32,
        dw_y: u32,
        dw_x_size: u32,
        dw_y_size: u32,
        dw_x_count_chars: u32,
        dw_y_count_chars: u32,
        dw_fill_attribute: u32,
        dw_flags: u32,
        w_show_window: u16,
        cb_reserved2: u16,
        lp_reserved2: *mut u8,
        h_std_input: Handle,
        h_std_output: Handle,
        h_std_error: Handle,
    }

    #[repr(C)]
    struct StartupInfoExW {
        startup_info: StartupInfoW,
        lp_attribute_list: *mut core::ffi::c_void,
    }

    #[repr(C)]
    struct ProcessInformation {
        h_process: Handle,
        h_thread: Handle,
        dw_process_id: u32,
        dw_thread_id: u32,
    }

    /// USEROBJECTFLAGS（三个 DWORD）
    #[repr(C)]
    struct UserObjectFlags {
        inherit: u32,
        reserved: u32,
        flags: u32,
    }

    /// UTF-16（不带结尾 NUL；接 API 的参数用 [`widez`]）
    fn wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().collect()
    }

    /// UTF-16 + 结尾 NUL（WinAPI 宽字符串参数形态）
    fn widez(s: &OsStr) -> Vec<u16> {
        let mut v = wide(s);
        v.push(0);
        v
    }

    fn spawn_err(stage: &str) -> io::Error {
        io::Error::other(format!(
            "句柄白名单拉起 {stage}: {}",
            io::Error::last_os_error()
        ))
    }

    /// 组环境块（CREATE_UNICODE_ENVIRONMENT 形态："KEY=VALUE\0" 序列 + 终结
    /// NUL）：父进程全量环境 + 覆盖项。键按大写形态去重（Windows 环境变量键
    /// 大小写不敏感——不归一会双条目）并按其排序（std 环境块同款大写序）；
    /// 原始键大小写照抄。`std::env::vars_os` 不含「=C:」类隐藏条目。
    fn build_env_block(overrides: &[(OsString, OsString)]) -> Vec<u16> {
        use std::collections::BTreeMap;
        let mut map: BTreeMap<String, (Vec<u16>, Vec<u16>)> = std::env::vars_os()
            .map(|(k, v)| {
                let key = k.to_string_lossy().to_uppercase();
                (key, (wide(k.as_os_str()), wide(v.as_os_str())))
            })
            .collect();
        for (k, v) in overrides {
            let key = k.to_string_lossy().to_uppercase();
            map.insert(key, (wide(k.as_os_str()), wide(v.as_os_str())));
        }
        let mut block: Vec<u16> = Vec::new();
        for (kw, vw) in map.into_values() {
            block.extend_from_slice(&kw);
            block.push(b'=' as u16);
            block.extend_from_slice(&vw);
            block.push(0);
        }
        block.push(0);
        block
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

    /// 已拉起的子进程：持进程句柄（drop 关闭）；`try_wait_code` 零超时轮询
    /// 退出码。259（STILL_ACTIVE）作退出码的进程会被误判仍在运行——std
    /// `Child::try_wait` 同款边界，不另设防。
    pub struct SpawnedProcess {
        handle: OwnedHandle,
    }

    impl SpawnedProcess {
        /// 已退出 = `Some(退出码)`（u32 截断为 i32，std `ExitStatus::code`
        /// 同款形态）；仍在运行 = `None`
        pub fn try_wait_code(&mut self) -> io::Result<Option<i32>> {
            let h = self.handle.as_raw_handle() as Handle;
            // SAFETY: handle 归本结构所有且有效；两 API 均为查询型调用
            unsafe {
                match WaitForSingleObject(h, 0) {
                    WAIT_OBJECT_0 => {
                        let mut code = 0u32;
                        if GetExitCodeProcess(h, &mut code) == 0 {
                            return Err(io::Error::last_os_error());
                        }
                        Ok(Some(code as i32))
                    }
                    WAIT_TIMEOUT => Ok(None),
                    _ => Err(io::Error::last_os_error()),
                }
            }
        }
    }

    pub fn spawn(spec: super::SpawnSpec) -> io::Result<SpawnedProcess> {
        let super::SpawnSpec {
            exe,
            env_overrides,
            current_dir,
            err_log,
        } = spec;

        // 三流：stdin=GENERIC_READ NUL、stdout=GENERIC_WRITE NUL、
        // stderr=err_log（CREATE_ALWAYS 截断）或 NUL。全部
        // bInheritHandle=TRUE（HANDLE_LIST 白名单要求列表内句柄可继承）。
        let sa = SecurityAttributes {
            n_length: std::mem::size_of::<SecurityAttributes>() as u32,
            lp_security_descriptor: std::ptr::null_mut(),
            b_inherit_handle: 1,
        };
        let nul = widez(OsStr::new(r"\\.\NUL"));
        let (err_name, err_disp, err_flags) = match &err_log {
            Some(p) => (widez(p.as_os_str()), CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL),
            None => (nul.clone(), OPEN_EXISTING, 0),
        };
        let exe_w = widez(exe.as_os_str());
        // 命令行 = 单个引号全路径；lpApplicationName=NULL → 引号首 token 决定
        // 执行体，.bat/.cmd 经 cmd.exe 内建路由（std 同款语义）。执行体无
        // CLI 参数（形态经 env 表达）。
        let mut cmdline: Vec<u16> = Vec::with_capacity(exe_w.len() + 3);
        cmdline.push(b'"' as u16);
        cmdline.extend_from_slice(&exe_w[..exe_w.len() - 1]);
        cmdline.push(b'"' as u16);
        cmdline.push(0);
        let cwd = current_dir.as_ref().map(|d| widez(d.as_os_str()));
        let env_block = build_env_block(&env_overrides);

        let mut handles: [Handle; 3] = [std::ptr::null_mut(); 3];
        // 属性表缓冲保活到 CreateProcessW 之后（DeleteProcThreadAttributeList
        // 要求缓冲仍存活）
        let mut list_buf: Vec<usize> = Vec::new();
        let mut list_initialized = false;
        let res = (|| unsafe {
            handles[0] = CreateFileW(
                nul.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ_WRITE,
                &sa,
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );
            handles[1] = CreateFileW(
                nul.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_READ_WRITE,
                &sa,
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );
            handles[2] = CreateFileW(
                err_name.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_READ_WRITE,
                &sa,
                err_disp,
                err_flags,
                std::ptr::null_mut(),
            );
            for (i, h) in handles.iter().enumerate() {
                if h.is_null() || *h as usize == usize::MAX {
                    return Err(spawn_err(&format!("CreateFileW #{i}")));
                }
            }
            // 属性表：先探大小再初始化，随后写入句柄白名单
            let mut size = 0usize;
            InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size);
            if size == 0 {
                return Err(spawn_err("attribute list size probe"));
            }
            list_buf = vec![0usize; size / std::mem::size_of::<usize>() + 4];
            let list = list_buf.as_ptr() as *mut core::ffi::c_void;
            if InitializeProcThreadAttributeList(list, 1, 0, &mut size) == 0 {
                return Err(spawn_err("InitializeProcThreadAttributeList"));
            }
            list_initialized = true;
            // (list, dwFlags, Attribute, lpValue, cbSize, lpPreviousValue, lpReturnSize)
            if UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                handles.as_mut_ptr().cast(),
                std::mem::size_of_val(&handles),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            ) == 0
            {
                return Err(spawn_err("UpdateProcThreadAttribute"));
            }
            let mut si: StartupInfoExW = std::mem::zeroed();
            si.startup_info.cb = std::mem::size_of::<StartupInfoExW>() as u32;
            si.startup_info.dw_flags = STARTF_USESTDHANDLES;
            si.startup_info.h_std_input = handles[0];
            si.startup_info.h_std_output = handles[1];
            si.startup_info.h_std_error = handles[2];
            si.lp_attribute_list = list;
            let mut pi: ProcessInformation = std::mem::zeroed();
            let ok = CreateProcessW(
                std::ptr::null(),
                cmdline.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
                CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
                env_block.as_ptr().cast(),
                cwd.as_ref().map(|c| c.as_ptr()).unwrap_or(std::ptr::null()),
                &si.startup_info,
                &mut pi,
            );
            if ok == 0 {
                return Err(spawn_err("CreateProcessW"));
            }
            Ok(pi)
        })();

        if list_initialized {
            // SAFETY: list_buf 即已成功初始化的属性表缓冲（须在缓冲存活期内
            // 删除；未成功初始化的缓冲删除是 UB，故用旗标门控）
            unsafe { DeleteProcThreadAttributeList(list_buf.as_ptr() as *mut core::ffi::c_void) };
        }
        for h in handles {
            if !h.is_null() && h as usize != usize::MAX {
                // SAFETY: 三流句柄为本函数 CreateFileW 所建，父进程副本关闭，
                // 子进程持继承副本
                unsafe { CloseHandle(h) };
            }
        }
        let pi = res?;
        // SAFETY: h_process 是 CreateProcessW 刚建的新句柄，所有权移交
        // OwnedHandle；h_thread 本函数用不到，立即关闭（std Child 同款只留
        // 进程句柄）
        unsafe {
            CloseHandle(pi.h_thread);
            Ok(SpawnedProcess {
                handle: OwnedHandle::from_raw_handle(pi.h_process),
            })
        }
    }

    /// 见顶层 [`super::terminate_pid_verified`]。权限取最小集（终止 + 查询
    /// 映像名所需的最小查询位）；句柄 RAII 归还；收尸最多 2 秒。
    pub fn terminate_pid_verified(pid: u32, image_name: &str) -> Result<(), String> {
        if image_name.is_empty() {
            return Err("映像名核验参数为空".to_string());
        }
        // SAFETY: 全部为查询/终止型 API。句柄打开成功后由 Handled 结构在
        // 作用域结束时统一 CloseHandle。
        unsafe {
            let h = OpenProcess(
                PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            );
            if h.is_null() {
                return Err(format!(
                    "打开进程失败（可能已退出）：{}",
                    io::Error::last_os_error()
                ));
            }
            let _guard = Handled(h);
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            if QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) == 0 {
                return Err(format!("读进程映像名失败：{}", io::Error::last_os_error()));
            }
            let image = String::from_utf16_lossy(&buf[..len as usize]);
            let file = image.rsplit(['\\', '/']).next().unwrap_or("");
            if !file.eq_ignore_ascii_case(image_name) {
                return Err(format!(
                    "进程 {pid} 的映像名是 {file}，不是预期的 {image_name}——拒绝终止（进程号可能已被复用）"
                ));
            }
            if TerminateProcess(h, 1) == 0 {
                return Err(format!("终止进程失败：{}", io::Error::last_os_error()));
            }
            match WaitForSingleObject(h, 2000) {
                WAIT_OBJECT_0 | WAIT_TIMEOUT => Ok(()),
                _ => Err(format!("等待进程退出失败：{}", io::Error::last_os_error())),
            }
        }
    }

    /// 句柄 RAII（CloseHandle 失败不阻塞终止结果——句柄随进程退出由 OS 回收）
    struct Handled(Handle);
    impl Drop for Handled {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::ffi::OsString;
    use std::io;
    use std::process::{Command, Stdio};

    pub fn interactive_session() -> Option<bool> {
        None
    }

    pub fn no_window_flags() -> u32 {
        0
    }

    pub struct SpawnedProcess {
        child: std::process::Child,
    }

    impl SpawnedProcess {
        /// 已退出 = `Some(退出码)`；仍在运行 = `None`
        pub fn try_wait_code(&mut self) -> io::Result<Option<i32>> {
            Ok(self.child.try_wait()?.and_then(|s| s.code()))
        }
    }

    /// 非 Windows：诚实报错（桌宠执行体只在 Windows 上有意义，quit 强杀
    /// 兜底同样只上 Windows）
    pub fn terminate_pid_verified(_pid: u32, _image_name: &str) -> Result<(), String> {
        Err("本平台无强制结束实现".to_string())
    }

    /// 非 Windows：std 常规拉起（白名单是 Windows 句柄继承议题）
    pub fn spawn(spec: super::SpawnSpec) -> io::Result<SpawnedProcess> {
        let super::SpawnSpec {
            exe,
            env_overrides,
            current_dir,
            err_log,
        } = spec;
        let mut cmd = Command::new(&exe);
        cmd.stdin(Stdio::null()).stdout(Stdio::null());
        for (k, v) in &env_overrides {
            cmd.env(k, v);
        }
        if let Some(d) = &current_dir {
            cmd.current_dir(d);
        }
        cmd.stderr(match &err_log {
            Some(p) => Stdio::from(std::fs::File::create(p)?),
            None => Stdio::null(),
        });
        Ok(SpawnedProcess {
            child: cmd.spawn()?,
        })
    }
}

#[cfg(test)]
mod tests;

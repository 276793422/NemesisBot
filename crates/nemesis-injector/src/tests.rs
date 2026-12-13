//! launch_and_inject shellcode 镜像装配测试。

use super::*;

const DUMMY_BASE: u64 = 0x7F_0000_0000;
const DUMMY_LOADLIB: u64 = 0x1234_5678_9ABC_DEF0;
const DUMMY_GPA: u64 = 0x0FED_CBA9_8765_4321;

/// 255 字节纯 ASCII 路径（数据窗容量上限 = OFF_DATA_NAME - OFF_DATA_DLLPATH - 1）。
fn path_of_len(n: usize) -> String {
    let prefix = r"C:\".len();
    assert!(n >= prefix + 4, "必须留得出 .dll 后缀");
    let mut s = String::from("C:\\");
    s.push_str(&"a".repeat(n - prefix - 4));
    s.push_str(".dll");
    debug_assert_eq!(s.len(), n);
    s
}

/// 合法上限路径：布局逐项钉死（立即数补丁 / NUL / "Run\0" 名字区完好）。
#[test]
fn shellcode_image_happy_path_layout() {
    let p = path_of_len(255);
    let sc = build_shellcode_image(&p, DUMMY_BASE, DUMMY_LOADLIB, DUMMY_GPA)
        .expect("255 字节路径必须装得进数据窗");
    // 指令字节（除四个 imm64 补丁槽外）必须与模板逐字节一致——补丁槽的
    // 期望值由下方逐项断言钉死，这里只锁模板其余指令区不被污染。
    let mut got = sc[..SHCODE_SIZE].to_vec();
    let mut want = SHELLCODE.to_vec();
    for off in [OFF_DLLPATH, OFF_LOADLIB, OFF_NAME, OFF_GPA] {
        got[off..off + 8].fill(0);
        want[off..off + 8].fill(0);
    }
    assert_eq!(got, want, "非立即数区必须与模板逐字节一致");
    let mut q = [0u8; 8];
    q.copy_from_slice(&sc[OFF_DLLPATH..OFF_DLLPATH + 8]);
    assert_eq!(u64::from_le_bytes(q), DUMMY_BASE + OFF_DATA_DLLPATH as u64);
    q.copy_from_slice(&sc[OFF_LOADLIB..OFF_LOADLIB + 8]);
    assert_eq!(u64::from_le_bytes(q), DUMMY_LOADLIB);
    q.copy_from_slice(&sc[OFF_NAME..OFF_NAME + 8]);
    assert_eq!(u64::from_le_bytes(q), DUMMY_BASE + OFF_DATA_NAME as u64);
    q.copy_from_slice(&sc[OFF_GPA..OFF_GPA + 8]);
    assert_eq!(u64::from_le_bytes(q), DUMMY_GPA);
    // 路径字节原样落窗 + NUL 收尾
    assert_eq!(&sc[OFF_DATA_DLLPATH..OFF_DATA_DLLPATH + 255], p.as_bytes());
    assert_eq!(sc[OFF_DATA_DLLPATH + 255], 0);
    // "Run\0" 名字区完好（且不被路径数据侵入）
    assert_eq!(&sc[OFF_DATA_NAME..OFF_DATA_NAME + 4], b"Run\0");
}

/// 边界：路径字节数必须 < 名字区起点（≤255 + NUL）。旧实现不校验——
/// 256 字节路径的尾字节/NUL 覆写 OFF_DATA_NAME 的 "Run\0" → 目标内
/// GetProcAddress 失败 → shellcode `jmp self` 死循环（宿主 100% CPU
/// 永久空转），无任何诚实报错。
#[test]
fn shellcode_image_rejects_overlong_path() {
    let err = build_shellcode_image(&path_of_len(256), DUMMY_BASE, DUMMY_LOADLIB, DUMMY_GPA)
        .expect_err("256 字节路径必须诚实拒绝（旧实现静默覆写名字区）");
    assert!(
        matches!(err, InjectError::DllPathTooLong(256)),
        "诚实报超长: {err}"
    );
}

/// LoadLibraryA 按 ANSI 代码页解读路径——非 ASCII 的 UTF-8 字节序列在
/// CJK 代码页下变成别的字符 → 目标内加载必失败 → 同型 `jmp self` 死
/// 循环。装配前必须诚实拒绝。
#[test]
fn shellcode_image_rejects_non_ascii_path() {
    let p = format!("C:\\临时目录\\{}.dll", "a".repeat(100));
    let err = build_shellcode_image(&p, DUMMY_BASE, DUMMY_LOADLIB, DUMMY_GPA)
        .expect_err("非 ASCII 路径必须诚实拒绝（LoadLibraryA 语义）");
    assert!(
        matches!(err, InjectError::DllPathNotAscii),
        "诚实报非 ASCII: {err}"
    );
}

/// BUG-20261213-036 回归锁：空路径与超长/非 ASCII 同一死亡模式
/// （LoadLibraryA("") 目标内必败 → shellcode jmp self 死循环，宿主 100%
/// CPU 永久空转）——必须 spawn 前诚实拒绝，不得带病启动宿主。
#[test]
fn validate_dll_path_rejects_empty() {
    let err = validate_dll_path("").expect_err("空路径必须诚实拒绝");
    assert!(
        matches!(err, InjectError::DllPathEmpty),
        "诚实报空路径: {err}"
    );
}

/// BUG-20261125-014 回归锁：env 收集必须 vars_os + lossy——构造一个会让
/// `std::env::vars()` 当场 panic 的非 Unicode 环境变量**值**（非配对高代
/// 理项码元，Windows 环境块合法形态），收集后不得 panic 且该值按块的
/// lossy 意图降级为 '?'（非 ASCII → '?' 同源语义）。变量在场断言同时
/// 防真空通过（set_var 失败 = 毒未注入 = 锁不住）。
#[test]
fn collect_env_pairs_survives_non_unicode_env() {
    use std::os::windows::ffi::OsStringExt;
    let name = "NEMESIS_INJECTOR_LOSSY_PROBE";
    let bad_value = std::ffi::OsString::from_wide(&[0xD8_00u16]);
    unsafe { std::env::set_var(name, &bad_value) };
    let pairs = collect_env_pairs();
    let want = format!("{name}=\u{FFFD}");
    assert!(
        pairs.contains(&want),
        "非 Unicode 环境变量值必须以 lossy 形态进块（'?' 降级），实际命中: {:?}",
        pairs.iter().find(|s| s.starts_with(name))
    );
    unsafe { std::env::remove_var(name) };
}

/// BUG-20261129-035 回归锁：WOW64 检查必须 fail-closed——查询失败（此处
/// 用无效句柄制造；实测 NULL 句柄会被 IsWow64Process 宽容接受，故用表外
/// 非零值）诚实拒绝，旧实现 `IsWow64Process(...) != 0 && wow64 != 0`
/// 短路 fail-open：32 位宿主被 x64 shellcode 写 EP 必崩，与本 crate
/// validate_dll_path 的 spawn 前 fail-fast 纪律同族。正向臂用 own-process
/// 伪句柄：本机 x64 Windows 上查询成功且非 WOW64 → Ok。
#[test]
fn wow64_check_fails_closed_on_query_failure() {
    let bogus = 0x0000_DEAD_BEEF_usize as *mut std::ffi::c_void;
    let err = check_target_arch(bogus).expect_err("查询失败（无效句柄）必须 fail-closed 拒绝注入");
    assert!(
        matches!(err, InjectError::Wow64Query(_)),
        "诚实报查询失败: {err}"
    );
    // 正向臂：GetCurrentProcess 伪句柄查询本进程（x64 Windows → 非 WOW64）
    let cur = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcess() };
    check_target_arch(cur).expect("本机 x64 Windows 上 own-process 必须判 x64 通过");
}

/// BUG-20261201-114 回归锁：abandon_suspended_process 必须**真 Resume**——
/// 真集成形态：CREATE_SUSPENDED 挂起 32 位 whoami.exe（SysWOW64，x64
/// Windows 在场；进程跑完即自退），abandon 后独立验证句柄必须能等到
/// WAIT_OBJECT_0 + 退出码 0。旧形态（arch 失败臂只 CloseHandle 不
/// Resume）：挂起进程永不退出 → 等待超时 = 僵尸泄漏。
#[test]
fn abandon_suspended_process_resumes_target() {
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, WaitForSingleObject,
    };
    const WAIT_OBJECT_0: u32 = 0;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // SYNCHRONIZE (0x0010_0000) 在 windows-sys 属 Win32_Storage_FileSystem
    // feature——为不扩依赖面用字面量（OpenProcess 的 access mask 同源语义）。
    const SYNCHRONIZE: u32 = 0x0010_0000;

    let sys = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let whoami = std::path::Path::new(&sys)
        .join("SysWOW64")
        .join("whoami.exe");
    if !whoami.is_file() {
        eprintln!("SKIP: {} 不在场（非 x64 Windows）", whoami.display());
        return;
    }

    unsafe {
        // 挂起启动（对齐 launch_and_inject_with_env 的最小形态）
        let mut cmd: Vec<u8> = Vec::new();
        cmd.push(b'"');
        cmd.extend_from_slice(whoami.to_str().unwrap().as_bytes());
        cmd.push(b'"');
        cmd.push(0);
        let mut si: STARTUPINFOA = std::mem::zeroed();
        si.cb = std::mem::size_of::<STARTUPINFOA>() as u32;
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        assert_ne!(
            CreateProcessA(
                std::ptr::null(),
                cmd.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                CREATE_SUSPENDED | CREATE_NO_WINDOW,
                std::ptr::null(),
                std::ptr::null(),
                &si,
                &mut pi,
            ),
            0,
            "挂起启动 whoami 失败: {}",
            std::io::Error::last_os_error()
        );

        // abandon 关闭双句柄前先按 pid 开独立验证句柄（进程对象引用保持，
        // 排除「句柄全关 + 进程已退 → OpenProcess 失败」竞态）
        let h_verify = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE,
            0,
            pi.dwProcessId,
        );
        assert!(!h_verify.is_null(), "OpenProcess 验证句柄失败");

        abandon_suspended_process(pi.hThread, pi.hProcess);

        // 修复语义断言：Resume 发生 → whoami 跑完退出；旧形态（不 Resume）
        // 此处 WAIT_TIMEOUT 红。
        let wait = WaitForSingleObject(h_verify, 10_000);
        assert_eq!(
            wait, WAIT_OBJECT_0,
            "挂起目标必须在 abandon 后被 Resume 运行至退出（只 CloseHandle = 永久挂起泄漏）"
        );
        let mut code: u32 = 0;
        assert_ne!(GetExitCodeProcess(h_verify, &mut code), 0);
        assert_eq!(code, 0, "whoami 正常跑完退出码 0，实际: {code}");
        CloseHandle(h_verify);
    }
}

/// BUG-20261201-115 回归锁：restore_ep_protection 必须真恢复原保护——
/// own-process 形态：VirtualAlloc RW 页 → 提成 RWX（模拟 EP 劫持写入态，
/// 记录 old_prot）→ 调恢复函数 → VirtualQuery 断言页保护已回到
/// PAGE_READWRITE。旧实现只在 WriteEp 失败路径恢复，成功路径同一特征面
/// 永久残留。
#[test]
fn restore_ep_protection_restores_previous_protection() {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READWRITE,
        PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualQuery,
    };
    unsafe {
        let page = VirtualAlloc(
            std::ptr::null(),
            0x1000,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        );
        assert!(!page.is_null(), "VirtualAlloc 失败");
        let cur = windows_sys::Win32::System::Threading::GetCurrentProcess();

        // 模拟 EP 劫持前提成 RWX，记录 old_prot
        let mut old_prot: u32 = 0;
        assert_ne!(
            VirtualProtectEx(cur, page, 16, PAGE_EXECUTE_READWRITE, &mut old_prot),
            0,
            "提成 RWX 失败"
        );
        assert_eq!(old_prot, PAGE_READWRITE, "old_prot 必须记下原 RW 保护");

        assert!(
            restore_ep_protection(cur, page as u64, old_prot),
            "恢复函数必须成功"
        );

        let mut mbi: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        assert_ne!(
            VirtualQuery(
                page,
                &mut mbi,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>()
            ),
            0,
            "VirtualQuery 失败"
        );
        assert_eq!(
            mbi.Protect, PAGE_READWRITE,
            "页保护必须恢复为原 RWX 前的 PAGE_READWRITE（RWX 残留 = EDR/AV 特征面）"
        );

        VirtualFree(page, 0, MEM_RELEASE);
    }
}

/// BUG-20261211-030 回归锁：tighten_remote_page_rx 必须真收紧——own-process
/// 形态：VirtualAlloc RW 页 → 提成 RWX（模拟注入页写入完成态）→ 收紧 →
/// VirtualQuery 断言页保护 = PAGE_EXECUTE_READ（E 保留执行、W 摘除）。
/// 注入页写完即收紧与 BUG-20261201-115 EP 页恢复同一特征面纪律；旧判词
/// 「shellcode 需要执行」混淆 E 与 W——RX 同样可执行。
#[test]
fn tighten_remote_page_rx_drops_write_access() {
    use windows_sys::Win32::System::Memory::{
        MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_READWRITE,
        VirtualAlloc, VirtualFree, VirtualQuery,
    };
    unsafe {
        let page = VirtualAlloc(
            std::ptr::null(),
            0x1000,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        );
        assert!(!page.is_null(), "VirtualAlloc 失败");
        let cur = windows_sys::Win32::System::Threading::GetCurrentProcess();

        // 模拟注入页写入完成态：提成 RWX
        let mut old_prot: u32 = 0;
        assert_ne!(
            VirtualProtectEx(cur, page, 0x1000, PAGE_EXECUTE_READWRITE, &mut old_prot),
            0,
            "提成 RWX 失败"
        );

        assert!(
            tighten_remote_page_rx(cur, page as u64, 0x1000),
            "收紧必须成功"
        );

        let mut mbi: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        assert_ne!(
            VirtualQuery(
                page,
                &mut mbi,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>()
            ),
            0,
            "VirtualQuery 失败"
        );
        assert_eq!(
            mbi.Protect, PAGE_EXECUTE_READ,
            "页保护必须收紧为 PAGE_EXECUTE_READ（W 残留 = EDR/AV 特征面，执行只需 E）"
        );

        VirtualFree(page, 0, MEM_RELEASE);
    }
}

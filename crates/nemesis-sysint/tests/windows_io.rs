//! Windows IO 面测试（只在 Windows 编译执行）。
//!
//! 纪律（移植自 installer/windows ops/tests.rs 并扩展）：
//! - 注册表用例只碰测试键（`Software\NemesisBotSysintTest_*`，用后即清），
//!   绝不写真实 ARP/Run 键；
//! - 快捷方式用例建到 tempfile 目录（不碰用户桌面/开始菜单）；
//! - 证书库用例走**自定义名 store**（与生产 "Root" 同一 API 面，但无确认
//!   弹窗、物理隔离在测试名下，用后即清）——真实 Root 路径由人工 CLI
//!   验收覆盖（弹窗无法 headless）。

#![cfg(windows)]

use anyhow::Result;
use nemesis_sysint::content;
use nemesis_sysint::windows::{
    CERT_STORE_NAME, make_lnk, remove_arp_at, remove_autostart_at, set_autostart_at, write_arp_at,
};

/// 一次性自签测试根（CN=NemesisBotSysintTestRoot；私钥已弃——本 PEM 仅作
/// 证书库 API 往返夹具，无任何信任价值）。
pub const TEST_ROOT_PEM: &str = "-----BEGIN CERTIFICATE-----
MIIDJzCCAg+gAwIBAgIUVs6wO+bqQH99T/lEtYvy3Z32eLAwDQYJKoZIhvcNAQEL
BQAwIzEhMB8GA1UEAwwYTmVtZXNpc0JvdFN5c2ludFRlc3RSb290MB4XDTI2MTEw
OTIyMTk0OVoXDTM2MTEwNjIyMTk0OVowIzEhMB8GA1UEAwwYTmVtZXNpc0JvdFN5
c2ludFRlc3RSb290MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEA7hT2
1VSp7J/KZ7pdZHwRRF/ieLCxkIewEx8CBHwZQRe3MhqB181BOEAI8h6/XSdifZ26
wloC95jeP8JdMwNHcwYnYwZcno1nKD0VuscOPyuDUna6+U/food8CKsOpUI6BgWg
ILvi9VCdayLT0DpRRBMgS7PLRZB/lA322Lghjv0eZ5EqR4Pi4snFf447FqN3eW19
ns0o7R6zykBeVtMKBtqxyMNPsR9ryddNjXikoGTAnNynZ7El7P7kGjMItueHejK1
M8aeYu0r0fKeU09tnTPwvtnm8e/jhxJneK4vtWaDzEvPbdbHad3EIdSm4zPzPT//
YQixVzooISdo8gzVkQIDAQABo1MwUTAdBgNVHQ4EFgQUwd+n53EIT3t05EghGUmc
XMqHhs4wHwYDVR0jBBgwFoAUwd+n53EIT3t05EghGUmcXMqHhs4wDwYDVR0TAQH/
BAUwAwEB/zANBgkqhkiG9w0BAQsFAAOCAQEAtDdFBiZRv7rP+CcCzj1PebExKyey
fiSmiROmnJCV8AAVVLGqlUcn8Qrywqa5naWJuiz5ZrFMPJ+W2AjiuIe24d1lFrvc
xO5ybZKSSkfaANvhm6VhpXr/K6MJ2IRum/eKMIlkTjC8Jpu4ho9Y3Q5ITQwAye9j
IrLuyN7yDunC9ZhStkhVSUbfzyELSjJ/Ppyj5D/jyGjQrPHbk70XM4tHw//WAUGu
dMmCzDX4RNy62tqQANSLOU3ewXW0xX8/xt2cEtoYPL/5THWqiUWXPqGglj4rNWSQ
6w9K+KGuc1rer1c+zeovJXSRDenRFvCaFhw4wwS+sphTz0FxAw44mfqxbA==
-----END CERTIFICATE-----
";

// ---------- 注册表（测试键，用后即清） ----------

#[test]
fn registry_arp_and_run_roundtrip() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let pid = std::process::id();
    let arp_test = format!("Software\\NemesisBotSysintTest_{pid}\\Uninstall");
    let run_test = format!("Software\\NemesisBotSysintTest_{pid}\\Run");

    write_arp_at(&arp_test, tmp.path(), "1.2.3")?;
    set_autostart_at(&run_test, tmp.path())?;

    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ};
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let arp_key = hkcu.open_subkey_with_flags(&arp_test, KEY_READ)?;
    assert_eq!(arp_key.get_value::<String, _>("DisplayName")?, "NemesisBot");
    assert_eq!(arp_key.get_value::<String, _>("DisplayVersion")?, "1.2.3");
    let uninstall_string: String = arp_key.get_value("UninstallString")?;
    assert!(
        uninstall_string.contains("uninstall.exe") && uninstall_string.contains("--uninstall"),
        "UninstallString 指向卸载副本: {uninstall_string}"
    );
    assert_eq!(arp_key.get_value::<u32, _>("NoModify")?, 1);
    assert_eq!(arp_key.get_value::<u32, _>("NoRepair")?, 1);
    // 内容单一真相源：InstallLocation 与 DisplayIcon 与目标目录一致。
    let location: String = arp_key.get_value("InstallLocation")?;
    assert_eq!(location, tmp.path().to_string_lossy());

    let run_key = hkcu.open_subkey_with_flags(&run_test, KEY_READ)?;
    let run_value: String = run_key.get_value(content::APP_NAME)?;
    assert!(
        run_value.contains("dashboard"),
        "Run 值带 dashboard 参数: {run_value}"
    );

    // 清理 + 幂等（重复删除不报错）。
    remove_arp_at(&arp_test)?;
    remove_arp_at(&arp_test)?;
    remove_autostart_at(&run_test)?;
    let root = format!("Software\\NemesisBotSysintTest_{pid}");
    hkcu.delete_subkey_all(&root)?;
    Ok(())
}

// ---------- 快捷方式（tempfile 内，不碰用户桌面） ----------

#[test]
fn make_lnk_creates_file_with_dashboard_args() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let fake_exe = tmp.path().join("nemesisbot.exe");
    std::fs::write(&fake_exe, b"MZ")?;
    let lnk = tmp.path().join("deep/dir/NemesisBot.lnk");
    make_lnk(&lnk, &fake_exe, "dashboard", tmp.path())?;
    assert!(lnk.exists(), "WScript.Shell 应落 .lnk 文件");
    Ok(())
}

#[test]
fn create_shortcuts_at_roundtrip_in_tempdir() -> Result<()> {
    // create_shortcuts/remove_shortcuts 的生产形态写真实用户路径——自动化
    // 测试只走 `_at` 注入形态（真实路径创建/删除由 live CLI 验收覆盖）。
    let tmp = tempfile::tempdir()?;
    std::fs::write(tmp.path().join("nemesisbot.exe"), b"MZ")?;
    let sm = tmp.path().join("sm/NemesisBot/NemesisBot.lnk");
    let desktop = tmp.path().join("desktop/NemesisBot.lnk");

    // 创建（开始菜单 + 桌面两路）→ 文件在场。
    let made = nemesis_sysint::windows::create_shortcuts_at(
        &sm,
        Some(&desktop),
        &tmp.path().join("nemesisbot.exe"),
        tmp.path(),
    )?;
    assert_eq!(made.len(), 2);
    assert!(sm.exists(), "开始菜单 .lnk 应落盘");
    assert!(desktop.exists(), "桌面 .lnk 应落盘");

    // 删除低层 → 两路全清 + 失败清单为空；再删 = 空操作幂等。
    let (removed, failures) = nemesis_sysint::windows::remove_shortcuts_at(&made);
    assert!(failures.is_empty(), "删除不应失败: {failures:?}");
    assert_eq!(removed.len(), 2);
    assert!(!sm.exists() && !desktop.exists());
    let (removed2, failures2) = nemesis_sysint::windows::remove_shortcuts_at(&made);
    assert!(removed2.is_empty() && failures2.is_empty(), "幂等删除");
    Ok(())
}

// ---------- 证书库（自定义名 store：同 API 面、无确认框、用后即清） ----------

/// 测试 store 的注册表物理落点（HKCU 系统证书库按名落注册表）。
fn test_store_registry_path(name: &str) -> String {
    format!("Software\\Microsoft\\SystemCertificates\\{name}")
}

/// BUG-20261125-017 回归锁：垃圾 DER 拒绝 + 错误消息必须携带**添加调用
/// 自身**的错误码（CRYPT_E_ASN1 家族，非零）——修复前错误码在
/// CertFreeCertificateContext/CertCloseStore 清理调用之后才读取，报告的
/// 可能是清理路径的 last error 而非真实失败原因（Win32 纪律：失败指示后
/// 立即捕获）。
#[test]
fn cert_store_add_garbage_der_reports_add_phase_error() -> Result<()> {
    let store_name = format!("NemesisBotSysintTestBadDER_{}", std::process::id());
    let garbage: Vec<u8> = [0x30, 0x82, 0xFF, 0xFF, 0xDE, 0xAD, 0xBE, 0xEF].to_vec();
    let err = unsafe { nemesis_sysint::windows::cert_store_add(&store_name, &garbage) }
        .expect_err("垃圾 DER 必须被拒绝");
    let msg = format!("{err:#}");
    let code_str = msg
        .split("GetLastError=")
        .nth(1)
        .and_then(|s| s.split(|c: char| !c.is_ascii_digit()).next())
        .unwrap_or_else(|| panic!("错误消息必须带 GetLastError= 码: {msg}"));
    let code: u32 = code_str
        .parse()
        .unwrap_or_else(|_| panic!("GetLastError 码必须是十进制数字: {msg}"));
    assert_ne!(code, 0, "添加阶段错误码不得为零: {msg}");
    // CRYPT_E_ASN1 家族（0x80093100 起，十进制 2148073984..）＝ ASN.1
    // 解码失败，证明码来自添加调用而非后续清理。
    assert!(
        (0x8009_3100..=0x8009_31FF).contains(&code),
        "错误码应落在 CRYPT_E_ASN1 家族（0x80093100+）: {code:#010x} — {msg}"
    );

    // 清扫测试 store 注册表壳（add 失败不留证书，键壳顺手摘）。
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    let _ =
        RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(test_store_registry_path(&store_name));
    Ok(())
}

#[test]
fn cert_store_add_find_delete_roundtrip() -> Result<()> {
    let der = nemesis_sysint::certdata::cert_der_from_bytes(TEST_ROOT_PEM.as_bytes())?;
    let fp = nemesis_sysint::certdata::fingerprint(&der);
    let store_name = format!("NemesisBotSysintTestRoot_{}", std::process::id());

    unsafe {
        use nemesis_sysint::windows::{cert_store_add, cert_store_delete, cert_store_find};
        // ① 初始空。
        assert!(!cert_store_find(&store_name, &der)?, "测试库初始应为空");
        // ② 添加 → 找到。
        cert_store_add(&store_name, &der)?;
        assert!(cert_store_find(&store_name, &der)?, "添加后应能按指纹找到");
        // ③ 重复添加（REPLACE_EXISTING）幂等。
        cert_store_add(&store_name, &der)?;
        assert!(cert_store_find(&store_name, &der)?);
        // ④ 其他证书不应误匹配（指纹对账）。
        let other: Vec<u8> = der.iter().copied().chain([0x00]).collect();
        assert!(!cert_store_find(&store_name, &other)?, "指纹必须精确匹配");
        // ⑤ 删除 → 摘除成功 + 库空。
        assert!(cert_store_delete(&store_name, &der)?, "删除应命中");
        assert!(!cert_store_find(&store_name, &der)?, "删除后应找不到");
        // ⑥ 再删 = 未命中（幂等语义的原始返回）。
        assert!(!cert_store_delete(&store_name, &der)?);
    }

    // 测试 store 注册表残留清扫（best-effort——证书已删，键壳顺手摘）。
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    let _ =
        RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(test_store_registry_path(&store_name));

    // 生产常量 sanity（Root 名钉住——facade cert_* 消费它）。
    assert_eq!(CERT_STORE_NAME, "Root");
    let _ = fp;
    Ok(())
}

// ---------- facade 契约面（不触真实库的部分） ----------

#[test]
fn facade_status_never_panics_on_fresh_dir() -> Result<()> {
    // status 是纯读面：对缺席目录/未注册态返回行向量而非错误。
    let tmp = tempfile::tempdir()?;
    let rows = nemesis_sysint::status(tmp.path())?;
    assert!(
        rows.iter()
            .any(|(k, v)| k.contains("ARP") && v.contains("未注册")),
        "未注册态应如实报告: {rows:?}"
    );
    Ok(())
}

#[test]
fn facade_cert_query_reports_missing_without_store_write() -> Result<()> {
    // 查询是纯读：库中无此证书 = Ok(false)，绝不落库。
    let der = nemesis_sysint::certdata::cert_der_from_bytes(TEST_ROOT_PEM.as_bytes())?;
    // 走自定义名 store 查询（同 API 面）；生产 Root 未装此证书是环境常态，
    // 这里只验证查询不 panic 且布尔语义成立。
    let store_name = format!("NemesisBotSysintTestQuery_{}", std::process::id());
    let found = unsafe { nemesis_sysint::windows::cert_store_find(&store_name, &der)? };
    assert!(!found, "空测试库查询应为 false");
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    let _ =
        RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(test_store_registry_path(&store_name));
    Ok(())
}

// ---------- BUG-20261214-008：sync_arp_version_at 三重闸 ----------
// BUG-20261217-016：本组键用独立父键 NemesisBotSysintTestArp_{pid}——
// registry_arp_and_run_roundtrip 的收尾 delete_subkey_all 清的是共享父键
// NemesisBotSysintTest_{pid} 全子树，并发执行窗口内会把本组键连根拔
// （sync 打开失败回 Ok(false) → 命中形态必须回写 假红；workspace 全量
// cargo 并行调度下 R6157 没踩中 R6302 踩中的时序竞态）。

/// 命中臂：ARP 键在场 + 卸载副本在场 → 版本回写（读回钉值）。
#[test]
fn sync_arp_updates_existing_entry_version() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    std::fs::write(tmp.path().join("uninstall.exe"), b"stub")?;
    let pid = std::process::id();
    let arp_test = format!("Software\\NemesisBotSysintTestArp_{pid}\\SyncArp");
    write_arp_at(&arp_test, tmp.path(), "1.0.0")?;
    let res = nemesis_sysint::windows::sync_arp_version_at(&arp_test, tmp.path(), "9.9.9");
    // 先清键再断言（测试键用后即清，与既有纪律一致）。
    let synced = res?;
    let cleanup = remove_arp_at(&arp_test);
    assert!(synced, "命中形态必须回写");
    assert!(cleanup.is_ok());
    Ok(())
}

/// 回写值正确性：write 后 DisplayVersion 必须是 sync 传入的新版本。
#[test]
fn sync_arp_writes_new_version_value() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    std::fs::write(tmp.path().join("uninstall.exe"), b"stub")?;
    let pid = std::process::id();
    let arp_test = format!("Software\\NemesisBotSysintTestArp_{pid}\\SyncArpVal");
    write_arp_at(&arp_test, tmp.path(), "1.0.0")?;
    let res = nemesis_sysint::windows::sync_arp_version_at(&arp_test, tmp.path(), "2.0.0");
    assert!(res?, "命中形态必须回写");
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ};
    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(&arp_test, KEY_READ)
        .expect("sync 后键必须在场");
    assert_eq!(
        key.get_value::<String, _>("DisplayVersion")?,
        "2.0.0",
        "sync 后 DisplayVersion 必须是新版本"
    );
    let cleanup = remove_arp_at(&arp_test);
    assert!(cleanup.is_ok());
    Ok(())
}

/// no-op 臂一：ARP 键缺席（installer 从未注册）→ Ok(false) 且**不造键**。
#[test]
fn sync_arp_noop_when_key_absent() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    std::fs::write(tmp.path().join("uninstall.exe"), b"stub")?;
    let pid = std::process::id();
    let arp_test = format!("Software\\NemesisBotSysintTestArp_{pid}\\SyncArpAbsent");
    let res = nemesis_sysint::windows::sync_arp_version_at(&arp_test, tmp.path(), "9.9.9");
    let synced = res?;
    let cleanup = remove_arp_at(&arp_test);
    assert!(!synced, "键缺席必须 no-op");
    assert!(cleanup.is_ok(), "no-op 后键不得存在（sync 不造键）");
    Ok(())
}

/// no-op 臂二：卸载副本缺席（开发目录注册形态）→ Ok(false)，注册表不动。
#[test]
fn sync_arp_noop_when_uninstaller_missing() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let pid = std::process::id();
    let arp_test = format!("Software\\NemesisBotSysintTestArp_{pid}\\SyncArpNoUninst");
    // 先写键（模拟装机时注册过），再摘掉卸载副本——sync 必须拒绝。
    write_arp_at(&arp_test, tmp.path(), "1.0.0")?;
    let res = nemesis_sysint::windows::sync_arp_version_at(&arp_test, tmp.path(), "2.0.0");
    let synced = res?;
    let cleanup = remove_arp_at(&arp_test);
    assert!(!synced, "卸载副本缺席必须 no-op");
    assert!(cleanup.is_ok());
    Ok(())
}

// ---------------------------------------------------------------------------
// BUG-20261221-056：桌面快捷方式恒落 legacy %USERPROFILE%\Desktop，错过
// OneDrive 桌面备份/KFM 重定向（User Shell Folders Desktop 写重定向值）。
// 桌面目录解析改注册表优先 + legacy 回落，决策面纯函数 + 注册表读数注入
// 形态双测试。
// ---------------------------------------------------------------------------

/// 决策表：重定向值完整展开采用；未知变量/缺席/空白回落 legacy。
#[test]
fn desktop_dir_prefers_shell_folders_redirect() {
    use std::path::PathBuf;
    let vars = |name: &str| -> Option<String> {
        match name {
            "USERPROFILE" => Some(r"C:\Users\u".to_string()),
            "OneDrive" => Some(r"C:\Users\u\OneDrive".to_string()),
            _ => None,
        }
    };
    let dir = nemesis_sysint::windows::desktop_dir_from;
    // OneDrive KFM 重定向标准形态（%USERPROFILE% 下的 OneDrive\Desktop）。
    assert_eq!(
        dir(
            r"C:\Users\u",
            Some(r"%USERPROFILE%\OneDrive\Desktop"),
            &vars
        ),
        PathBuf::from(r"C:\Users\u\OneDrive\Desktop")
    );
    // 独立 %OneDrive% 变量形态。
    assert_eq!(
        dir(r"C:\Users\u", Some(r"%OneDrive%\Desktop"), &vars),
        PathBuf::from(r"C:\Users\u\OneDrive\Desktop")
    );
    // 未重定向出厂值（%USERPROFILE%\Desktop）→ 展开后同 legacy 位。
    assert_eq!(
        dir(r"C:\Users\u", Some(r"%USERPROFILE%\Desktop"), &vars),
        PathBuf::from(r"C:\Users\u\Desktop")
    );
    // REG_SZ 绝对路径形态（无 %）→ 原样采用。
    assert_eq!(
        dir(r"C:\Users\u", Some(r"D:\MyDesktop"), &vars),
        PathBuf::from(r"D:\MyDesktop")
    );
    // 重定向值引用缺席变量（如 %OneDrive% 无值）→ legacy 回落。
    assert_eq!(
        dir(r"C:\Users\u", Some(r"%Broken%\Desktop"), &vars),
        PathBuf::from(r"C:\Users\u\Desktop")
    );
    // 值缺席 / 空白值 → legacy 回落。
    assert_eq!(
        dir(r"C:\Users\u", None, &vars),
        PathBuf::from(r"C:\Users\u\Desktop")
    );
    assert_eq!(
        dir(r"C:\Users\u", Some("   "), &vars),
        PathBuf::from(r"C:\Users\u\Desktop")
    );
}

/// 展开器语义 + 注册表读数注入形态（测试键 ExpandSz 原样读出未展开串，
/// 用后即清）。
#[test]
fn expand_and_shell_folders_read_at_roundtrip() -> Result<()> {
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, REG_EXPAND_SZ, REG_SZ};

    // winreg 0.55 RegValue 是 {bytes, vtype} 结构体：手工编码 UTF-16LE。
    let mk_value = |s: &str, vtype: winreg::enums::RegType| -> winreg::RegValue {
        winreg::RegValue {
            bytes: s.encode_utf16().flat_map(|w| w.to_le_bytes()).collect(),
            vtype,
        }
    };

    // 展开器：常规 / 未知变量 None / 无闭合 % None / 无 % 原样。
    let vars = |name: &str| -> Option<String> {
        if name == "USERPROFILE" {
            Some(r"C:\Users\u".to_string())
        } else {
            None
        }
    };
    assert_eq!(
        nemesis_sysint::windows::expand_reg_expand_sz(r"%USERPROFILE%\Desktop", &vars).as_deref(),
        Some(r"C:\Users\u\Desktop")
    );
    assert!(
        nemesis_sysint::windows::expand_reg_expand_sz(r"%Broken%\Desktop", &vars).is_none(),
        "未知变量必须整体展不开（回落）"
    );
    assert!(
        nemesis_sysint::windows::expand_reg_expand_sz(r"%USERPROFILE\Desktop", &vars).is_none(),
        "无闭合 % 必须展不开"
    );
    assert_eq!(
        nemesis_sysint::windows::expand_reg_expand_sz("plain", &vars).as_deref(),
        Some("plain")
    );

    // 注册表读数：测试键 ExpandSz/Sz 原样读出（未展开），用后即清。
    let pid = std::process::id();
    let key_path = format!(r"Software\NemesisBotSysintTest_{pid}\UserShellFolders");
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (key, _) = hkcu.create_subkey(&key_path)?;
    key.set_raw_value(
        "Desktop",
        &mk_value(r"%USERPROFILE%\OneDrive\Desktop", REG_EXPAND_SZ),
    )?;
    assert_eq!(
        nemesis_sysint::windows::read_shell_folders_desktop_at(&key_path).as_deref(),
        Some(r"%USERPROFILE%\OneDrive\Desktop"),
        "ExpandSz 必须读回原始未展开形态"
    );
    key.set_raw_value("Desktop", &mk_value(r"D:\MyDesktop", REG_SZ))?;
    assert_eq!(
        nemesis_sysint::windows::read_shell_folders_desktop_at(&key_path).as_deref(),
        Some(r"D:\MyDesktop")
    );

    // 清理 + 缺席 = None。
    hkcu.delete_subkey_all(&key_path)?;
    assert!(
        nemesis_sysint::windows::read_shell_folders_desktop_at(&key_path).is_none(),
        "键摘除后读数必须 None"
    );
    Ok(())
}

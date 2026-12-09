//! Linux IO 面测试（只在 Linux 编译执行，远程 zoo 盒跑）。
//!
//! 纪律（移植自 installer/linux ops/tests.rs 并扩展）：
//! - 路径全部走 `_at` 注入形态或 tempfile 临时 HOME（绝不碰 zoo 真实
//!   ~/.profile / ~/.local/bin）；
//! - 涉环境变量重定向的用例持 [`ENV_LOCK`] 串行（并行测试共享进程 env）；
//! - 证书只测**文件层**（cert_write_file_at / cert_remove_file_at）——
//!   `update-ca-certificates` 系统信任库变更按用户纪律默认永不触发。

#![cfg(target_os = "linux")]

use std::path::Path;
use std::sync::Mutex;

use anyhow::Result;
use nemesis_sysint::content::{PATH_MARKER_BEGIN, PATH_MARKER_END};
use nemesis_sysint::linux::{
    append_path_snippet_at, cert_remove_file_at, cert_write_file_at, install_symlink,
    local_bin_path, write_desktop_entry_at, write_unit_at,
};
use nemesis_sysint::{RegisterRequest, unregister};

/// 环境变量重定向串行锁（env 是进程级全局，并行用例必须互斥）。
static ENV_LOCK: Mutex<()> = Mutex::new(());

/// 把 HOME/XDG 三兄弟重定向进临时目录（守卫存活期间生效）。
struct EnvGuard {
    saved: Vec<(String, String)>,
}

impl EnvGuard {
    fn redirect_home(base: &Path) -> Self {
        let names = ["HOME", "XDG_DATA_HOME", "XDG_CONFIG_HOME"];
        let mut saved = Vec::new();
        for n in names {
            if let Ok(v) = std::env::var(n) {
                saved.push((n.to_string(), v));
            }
            // edition 2024：set_var 是 unsafe（并行测试持 ENV_LOCK 串行保证安全）。
            unsafe { std::env::set_var(n, base) };
        }
        Self { saved }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (n, v) in &self.saved {
            unsafe { std::env::set_var(n, v) };
        }
    }
}

/// PATH 净室守卫（存旧值，Drop 恢复）——把进程 PATH 与宿主环境解耦，
/// 供验证与运行时 PATH 无关的文件层契约使用。
struct PathGuard(Option<String>);

impl PathGuard {
    fn set_to(value: &str) -> Self {
        let saved = std::env::var("PATH").ok();
        // 与 EnvGuard 同款：edition 2024 set_var unsafe，ENV_LOCK 串行兜底。
        unsafe { std::env::set_var("PATH", value) };
        Self(saved)
    }
}

impl Drop for PathGuard {
    fn drop(&mut self) {
        match &self.0 {
            Some(v) => unsafe { std::env::set_var("PATH", v) },
            None => unsafe { std::env::remove_var("PATH") },
        }
    }
}

fn fake_der() -> Vec<u8> {
    let mut v = vec![0x30, 0x82, 0x01, 0x00, 0xAB];
    v.extend(0u8..=250u8);
    v
}

// ---------- 符号链接（幂等重建） ----------

#[test]
fn symlink_install_is_idempotent_and_repointable() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let target1 = tmp.path().join("bin/nemesisbot");
    std::fs::create_dir_all(tmp.path().join("bin"))?;
    std::fs::write(&target1, b"#!/bin/sh\n")?;
    let link = tmp.path().join("links/deep/nemesisbot");

    install_symlink(&link, &target1)?;
    let meta = std::fs::symlink_metadata(&link)?;
    assert!(meta.file_type().is_symlink(), "应为符号链接");
    assert_eq!(std::fs::read_link(&link)?, target1);

    // 幂等：同目标重建 = 无操作不报错。
    install_symlink(&link, &target1)?;
    assert_eq!(std::fs::read_link(&link)?, target1);

    // 换目标：摘旧重建。
    let target2 = tmp.path().join("bin/nemesisbot2");
    std::fs::write(&target2, b"x")?;
    install_symlink(&link, &target2)?;
    assert_eq!(std::fs::read_link(&link)?, target2);
    Ok(())
}

// ---------- .desktop / systemd unit 落盘 ----------

#[test]
fn desktop_entry_and_unit_files_written() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let de = tmp.path().join("applications/nemesisbot.desktop");
    let unit = write_unit_at(
        &tmp.path().join("systemd/user/nemesisbot.service"),
        Path::new("/opt/NemesisBot/nemesisbot"),
    )?;
    write_desktop_entry_at(
        &de,
        Path::new("/opt/NemesisBot/nemesisbot"),
        Path::new("/opt/NemesisBot/share/icon.png"),
    )?;
    assert!(de.exists(), ".desktop 应落盘（含父目录创建）");
    assert!(unit.exists(), "unit 应落盘");
    let de_body = std::fs::read_to_string(&de)?;
    assert!(de_body.starts_with("[Desktop Entry]"));
    assert!(de_body.contains("dashboard"), "Exec 带 dashboard 参数");
    let unit_body = std::fs::read_to_string(&unit)?;
    assert!(unit_body.contains("gateway"), "ExecStart 带 gateway 参数");
    Ok(())
}

// ---------- PATH 哨兵块（幂等追加） ----------

#[test]
fn path_snippet_append_is_idempotent() -> Result<()> {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir()?;
    let profile = tmp.path().join(".profile");
    std::fs::write(&profile, "# user's own shell config\nexport EDITOR=vim\n")?;

    // BUG-20261129-027：019 契约「进程 PATH 已含 ~/.local/bin = 不追加」
    // 在 GitHub 托管 runner 上恒命中（镜像预装该目录进 PATH），首次追加
    // 恒 false——zoo 盒无此环境故本地绿 CI 红。文件层幂等契约与进程
    // 环境无关，净室化 PATH 隔离宿主差异；运行时跳过分支由
    // path_snippet_skip_when_path_env_has_dir 单独钉住。
    let _path = PathGuard::set_to("/usr/bin:/bin");

    // 首次追加 = true；哨兵块 + 保留用户原有内容。
    assert!(append_path_snippet_at(&profile)?, "首次应追加");
    let body = std::fs::read_to_string(&profile)?;
    assert!(body.contains("export EDITOR=vim"), "用户原内容不得破坏");
    assert!(body.contains(".local/bin"), "哨兵块含 .local/bin PATH");

    // 二次 = false（哨兵在册，永不重复写）。
    assert!(!append_path_snippet_at(&profile)?, "哨兵在册应跳过");
    let body2 = std::fs::read_to_string(&profile)?;
    assert_eq!(
        body2.matches(".local/bin").count(),
        body.matches(".local/bin").count(),
        "重复注册不得叠加 PATH 块"
    );
    Ok(())
}

/// BUG-20261207-015 回归锁：末行无换行的 profile 追加哨兵块必须先补分隔
/// 换行——旧形态 `writeln!` 直拼，哨兵行合并进用户末行（`fi# >>> ...`，
/// 词中 # 非注释，fi/done 结尾的 profile 整份语法崩，bash -n exit 2 实证）。
#[test]
fn path_snippet_appends_separator_when_no_trailing_newline() -> Result<()> {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir()?;
    let profile = tmp.path().join(".profile");
    std::fs::write(&profile, "if true; then\n  echo hi\nfi")?; // 末行 `fi` 无换行

    let _path = PathGuard::set_to("/usr/bin:/bin");

    assert!(append_path_snippet_at(&profile)?, "首次应追加");
    let body = std::fs::read_to_string(&profile)?;
    assert!(
        body.contains("fi\n# >>> NemesisBot integration PATH >>>"),
        "哨兵块须另起一行，不得拼进用户末行: {body:?}"
    );
    assert!(
        body.starts_with("if true; then\n  echo hi\nfi\n"),
        "用户原内容原样保留（分隔换行补在末行之后）: {body:?}"
    );
    // 幂等不受影响：哨兵在册二次不追加。
    assert!(!append_path_snippet_at(&profile)?, "哨兵在册应跳过");
    Ok(())
}

/// 019 运行时契约钉（BUG-20261129-027 红现场固化）：profile 无哨兵、
/// 进程 PATH 已精确含 ~/.local/bin 目录 → 跳过追加（Ok(false)）且不落
/// 哨兵块。GitHub 托管 runner 镜像即此环境——把「意外假红」转正为
/// 显式预期。
#[test]
fn path_snippet_skip_when_path_env_has_dir() -> Result<()> {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir()?;
    let profile = tmp.path().join(".profile");
    std::fs::write(&profile, "export EDITOR=vim\n")?;

    let bin = local_bin_path()?; // $HOME/.local/bin/nemesisbot
    let dir = std::path::Path::new(&bin)
        .parent()
        .expect("local_bin_path 必有父目录")
        .to_string_lossy()
        .to_string();
    let _path = PathGuard::set_to(&dir);

    assert!(!append_path_snippet_at(&profile)?, "PATH 已含目录应跳过");
    let body = std::fs::read_to_string(&profile)?;
    assert!(
        !body.contains("NemesisBot integration PATH"),
        "跳过时不得落哨兵块: {body}"
    );
    Ok(())
}

/// BUG-20261122-046 回归锁：读失败（非 NotFound）不得按空默认误判
/// 「哨兵缺席」→ 哨兵块重复追加（幂等承诺破）。目录占位 profile 读取
/// 必失败且非 NotFound → 诚实 Err（错误信息带「读取 profile 失败」，
/// 区别于旧形态走到打开腿的「打开 profile 失败」）。
#[test]
fn path_snippet_read_failure_is_honest() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let profile = tmp.path().join(".profile");
    std::fs::create_dir(&profile)?; // 目录占位：read_to_string 必失败（EISDIR，非 ENOENT）

    let err = append_path_snippet_at(&profile).unwrap_err();
    assert!(
        err.to_string().contains("读取 profile 失败"),
        "错误应来自读腿（防误判重复追加）而非打开腿: {err}"
    );
    Ok(())
}

// ---------- 证书文件层（tempdir 注入，不碰真实信任库） ----------

#[test]
fn cert_file_layer_roundtrip() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let der = fake_der();

    let written = cert_write_file_at(tmp.path(), &der)?;
    assert!(written.exists(), "证书文件应落盘");
    assert!(
        written
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("nemesisbot-")),
        "落名带 nemesisbot- 前缀: {}",
        written.display()
    );
    let body = std::fs::read_to_string(&written)?;
    assert!(body.starts_with("-----BEGIN CERTIFICATE-----"), "PEM 载体");
    assert!(body.contains("-----END CERTIFICATE-----"));

    // 摘除 + 幂等语义（再摘 = Err 显式报）。
    cert_remove_file_at(tmp.path(), &der)?;
    assert!(!written.exists());
    assert!(
        cert_remove_file_at(tmp.path(), &der).is_err(),
        "缺席摘除应报错"
    );
    Ok(())
}

// ---------- facade 全链路（HOME 重定向） ----------

#[test]
fn facade_register_status_unregister_roundtrip() -> Result<()> {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir()?;
    let _guard = EnvGuard::redirect_home(tmp.path());

    let req = RegisterRequest {
        install_dir: Path::new("/opt/NemesisBot").to_path_buf(),
        version: "9.9.9".into(),
        autostart: true,
        shortcuts: true,
        desktop: false,
    };
    let rep = nemesis_sysint::register(&req);
    assert!(
        rep.ok() && !rep.registered.is_empty(),
        "注册应有成功项: {:?} / {:?}",
        rep.registered,
        rep.warnings
    );
    // systemd 激活 best-effort：systemctl 缺席/失败只进 warnings，不算失败。
    assert!(
        rep.warnings.iter().all(|w| w.contains("systemctl")),
        "warnings 只应含 systemctl 激活告警: {:?}",
        rep.warnings
    );

    // 三件套 + unit 落点齐全。symlink 断言走 symlink_metadata（exists() 会
    // 跟随链接——目标 /opt/... 在测试机上不存在，悬空链接也是合法产物）；
    // XDG_DATA_HOME/XDG_CONFIG_HOME 已重定向到 tmp 根，实现正确尊重 XDG
    // （.desktop 落 tmp/applications/、unit 落 tmp/systemd/user/）。
    assert!(
        std::fs::symlink_metadata(tmp.path().join(".local/bin/nemesisbot"))
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false),
        "symlink（悬空也合法）"
    );
    assert!(
        tmp.path().join("applications/nemesisbot.desktop").exists(),
        ".desktop（XDG_DATA_HOME 直指）"
    );
    let profile = std::fs::read_to_string(tmp.path().join(".profile"))?;
    assert!(
        profile.contains(PATH_MARKER_BEGIN) && profile.contains(PATH_MARKER_END),
        "PATH 哨兵"
    );
    assert!(
        tmp.path().join("systemd/user/nemesisbot.service").exists(),
        "unit（XDG_CONFIG_HOME 直指）"
    );

    // status 反映在册。
    let rows = nemesis_sysint::status(Path::new("/opt/NemesisBot"))?;
    assert!(
        rows.iter()
            .any(|(k, v)| k.contains("符号链接") && v.contains("在册")),
        "status 应报在册: {rows:?}"
    );

    // 注销：文件层全清 + PATH 哨兵按设计保留。
    let urep = unregister(Path::new("/opt/NemesisBot"));
    assert!(
        urep.warnings.is_empty(),
        "注销不应有警告: {:?}",
        urep.warnings
    );
    assert!(
        std::fs::symlink_metadata(tmp.path().join(".local/bin/nemesisbot")).is_err(),
        "符号链接应已摘除"
    );
    assert!(!tmp.path().join("applications/nemesisbot.desktop").exists());
    assert!(!tmp.path().join("systemd/user/nemesisbot.service").exists());
    let profile_after = std::fs::read_to_string(tmp.path().join(".profile"))?;
    assert!(
        profile_after.contains(PATH_MARKER_BEGIN),
        "PATH 哨兵按设计保留"
    );
    Ok(())
}

#[test]
fn facade_unregister_is_idempotent_with_empty_home() -> Result<()> {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir()?;
    let _guard = EnvGuard::redirect_home(tmp.path());
    let rep = unregister(Path::new("/opt/NemesisBot"));
    assert!(
        rep.warnings.is_empty(),
        "空 HOME 注销幂等无警告: {:?}",
        rep.warnings
    );
    assert!(
        rep.removed.iter().any(|r| r.contains("PATH")),
        "PATH 保留注记恒在: {:?}",
        rep.removed
    );
    Ok(())
}

// ---------- 删除失败必须说话（BUG-20261111-070 回归锁） ----------

#[test]
fn unregister_removal_failure_goes_to_warnings_not_false_removed() -> Result<()> {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir()?;
    let _guard = EnvGuard::redirect_home(tmp.path());

    // 确定性制造「在场但删不掉」：条目建成目录 → remove_file 撞
    // IsADirectory 必失败。删除失败必须进 warnings 且不得假报 removed
    //（假成功会让卸载链退码 0 + 残留悬挂 symlink 指向已删安装目录）。
    std::fs::create_dir_all(tmp.path().join(".local/bin/nemesisbot"))?;
    std::fs::create_dir_all(tmp.path().join("applications/nemesisbot.desktop"))?;

    let rep = unregister(Path::new("/opt/NemesisBot"));
    assert!(
        rep.warnings.iter().any(|w| w.contains("符号链接")),
        "符号链接删除失败必须进 warnings: {:?}",
        rep.warnings
    );
    assert!(
        rep.warnings.iter().any(|w| w.contains("桌面入口")),
        ".desktop 删除失败必须进 warnings: {:?}",
        rep.warnings
    );
    assert!(
        !rep.removed.iter().any(|r| r.contains("符号链接")),
        "符号链接删除失败不得假报 removed: {:?}",
        rep.removed
    );
    assert!(
        !rep.removed.iter().any(|r| r.contains("桌面入口")),
        ".desktop 删除失败不得假报 removed: {:?}",
        rep.removed
    );
    // 条目原样保留（确实没删成）。
    assert!(tmp.path().join(".local/bin/nemesisbot").is_dir());
    assert!(tmp.path().join("applications/nemesisbot.desktop").is_dir());
    Ok(())
}

//! 执行体抽象测试：能力声明解析、定位决策、预检缓存、真子进程预检与拉起
//! （假执行体 = 批处理 / shell 脚本；不依赖真桌宠二进制）。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use super::*;
use crate::testutil::{TempDir, wait_until, write_fake_exe};

const CAPS_LINE: &str = "desktop-pet caps managed=1 supervisor=1 version=";

#[test]
fn parse_capability_line_accepts_exact_prefix_only() {
    assert_eq!(
        parse_capability_line(&format!("{CAPS_LINE}0.4.0\n")).as_deref(),
        Some("0.4.0")
    );
    // 前后有杂行、CRLF、首尾空白
    assert_eq!(
        parse_capability_line(&format!("loading...\r\n  {CAPS_LINE}1.2.3  \r\nbye\n")).as_deref(),
        Some("1.2.3")
    );
    // 旧版执行体：没有能力声明
    assert_eq!(parse_capability_line("desktop-pet 0.3.0\n"), None);
    assert_eq!(parse_capability_line(""), None);
    // 声明不完整不算（缺 supervisor / managed 不是 1 / 版本为空）
    assert_eq!(
        parse_capability_line("desktop-pet caps managed=1 version=1.0.0"),
        None
    );
    assert_eq!(
        parse_capability_line("desktop-pet caps managed=1 supervisor=0 version=1.0.0"),
        None
    );
    assert_eq!(parse_capability_line(CAPS_LINE), None);
    // 前面多出字符的不算
    assert_eq!(parse_capability_line(&format!("x{CAPS_LINE}1.0.0")), None);
}

#[test]
fn exe_override_env_blank_means_unset() {
    assert_eq!(exe_override_from(None), None);
    assert_eq!(exe_override_from(Some(String::new())), None);
    assert_eq!(exe_override_from(Some("   ".into())), None);
    assert_eq!(
        exe_override_from(Some(" ./pets/desktop-pet.exe ".into())),
        Some(PathBuf::from("./pets/desktop-pet.exe"))
    );
}

#[test]
fn port_file_falls_back_to_the_global_location() {
    let temp = Path::new("/tmp/pet-test");
    let owned = Path::new("/tmp/pet-test/owned");
    // 覆盖路径（首尾空白已剥）优先——连自有目录在场也压不过显式钉死
    assert_eq!(
        port_file_from(Some(" C:/run/pet.port ".into()), Some(owned), temp),
        PathBuf::from("C:/run/pet.port")
    );
    // 没设覆盖 = 自有配置目录下的私有会合文件（地址即身份）
    assert_eq!(
        port_file_from(None, Some(owned), temp),
        owned.join("desktop-pet.port")
    );
    // 宿主连自有目录都没给 = 降级全局落点（与桌宠独立运行时同一个落点）
    assert_eq!(
        port_file_from(None, None, temp),
        temp.join("desktop-pet.port")
    );
    assert_eq!(PORT_FILE_OVERRIDE_ENV, "NEMESIS_DESKTOPPET_PORT_FILE");
}

#[test]
fn ws_config_file_derives_from_owned_dir() {
    let owned = Path::new("/tmp/pet-test/owned");
    // 自有目录在场 = 目录下的契约文件名（gateway build_pet_link 写同一落点）
    assert_eq!(
        ws_config_file_from(Some(owned)),
        Some(PathBuf::from("/tmp/pet-test/owned/desktop-pet.ws.json"))
    );
    // 宿主没给自有目录 = None（不注入 env，pet 无 WS 客户端，兼容窗口）
    assert_eq!(ws_config_file_from(None), None);
    // 跨编译单元契约（真相源：nemesisbot/src/pet_hub.rs）
    assert_eq!(PET_WS_CONNECT_ENV, "NEMESIS_PET_WS_CONNECT");
    assert_eq!(PET_WS_CONFIG_FILE_NAME, "desktop-pet.ws.json");
}

#[test]
fn locate_exe_prefers_override_then_host_exe() {
    let dir = TempDir::new("locate");
    let host = dir.join("nemesisbot.exe");
    std::fs::write(&host, b"MZ").unwrap();

    // 宿主可执行文件（current_exe——gateway 进程内的壳取到 nemesisbot.exe）
    assert_eq!(locate_exe(None, Some(&host)), Locate::Found(host.clone()));
    // 取不到宿主路径（current_exe 失败，极罕见）
    assert!(matches!(locate_exe(None, None), Locate::Missing(_)));

    // 覆盖路径优先于宿主路径
    let other = dir.join("other-pet.bin");
    std::fs::write(&other, b"MZ").unwrap();
    assert_eq!(
        locate_exe(Some(&other), Some(&host)),
        Locate::Found(other.clone())
    );
    // 覆盖路径不存在 = 如实报，不回落宿主路径（人显式指定的路径不能被
    // 悄悄换掉）
    let missing = dir.join("nope.exe");
    match locate_exe(Some(&missing), Some(&host)) {
        Locate::Missing(why) => assert!(why.contains(EXE_OVERRIDE_ENV), "{why}"),
        other => panic!("应报缺席，实际 {other:?}"),
    }
}

#[test]
fn pet_home_prefers_override_then_user_profile() {
    // 覆盖优先
    assert_eq!(
        pet_home_from(
            Some(PathBuf::from("C:/run/pet-home")),
            Some(Path::new("C:/Users/u"))
        ),
        Some(PathBuf::from("C:/run/pet-home"))
    );
    // 无覆盖 = 用户主目录下的固定目录名（独立于托盘 bot 的 .nemesisbot）
    assert_eq!(
        pet_home_from(None, Some(Path::new("C:/Users/u"))),
        Some(PathBuf::from("C:/Users/u").join(PET_HOME_DIR_NAME))
    );
    // 主目录都取不到 = None（调用方诚实报错，不猜落点）
    assert_eq!(pet_home_from(None, None), None);
    assert_eq!(PET_HOME_DIR_NAME, ".nemesisbot-pet");
}

#[test]
fn precheck_cache_caches_final_verdicts_only() {
    let dir = TempDir::new("cache");
    let exe = dir.join("exe.bin");
    std::fs::write(&exe, b"v1").unwrap();
    let mut cache = PrecheckCache::default();
    let runs = AtomicUsize::new(0);
    fn busy(runs: &AtomicUsize) -> Precheck {
        runs.fetch_add(1, Ordering::SeqCst);
        Precheck::Unavailable("机器忙".to_string())
    }

    // 瞬时错误不缓存：每次都重跑
    assert_eq!(
        cache.check(&exe, |_| busy(&runs)),
        Precheck::Unavailable("机器忙".into())
    );
    assert_eq!(
        cache.check(&exe, |_| busy(&runs)),
        Precheck::Unavailable("机器忙".into())
    );
    assert_eq!(runs.load(Ordering::SeqCst), 2);

    // 终局判定缓存：第二次不再跑
    assert_eq!(cache.check(&exe, |_| Precheck::Capable), Precheck::Capable);
    assert_eq!(
        cache.check(&exe, |_| panic!("命中缓存不应重跑")),
        Precheck::Capable
    );

    // 执行体换了（指纹变化）→ 重检；不兼容判定同样缓存
    std::fs::write(&exe, b"v2-longer-content").unwrap();
    assert_eq!(
        cache.check(&exe, |_| Precheck::Incompatible("旧版本".into())),
        Precheck::Incompatible("旧版本".into())
    );
    assert_eq!(
        cache.check(&exe, |_| panic!("命中缓存不应重跑")),
        Precheck::Incompatible("旧版本".into())
    );

    // 人点了唤出 → 作废 → 重检
    cache.invalidate();
    assert_eq!(cache.check(&exe, |_| Precheck::Capable), Precheck::Capable);
    assert_eq!(
        cache.check(&exe, |_| panic!("命中缓存不应重跑")),
        Precheck::Capable
    );

    // 执行体文件没了：指纹取不到 → 永不命中（每轮重跑，如实报瞬时错误）
    std::fs::remove_file(&exe).unwrap();
    assert_eq!(
        cache.check(&exe, |_| busy(&runs)),
        Precheck::Unavailable("机器忙".into())
    );
    assert_eq!(
        cache.check(&exe, |_| busy(&runs)),
        Precheck::Unavailable("机器忙".into())
    );
    assert_eq!(runs.load(Ordering::SeqCst), 4);
}

/// 打印能力声明后退出的假执行体
fn capable_exe(dir: &TempDir) -> PathBuf {
    write_fake_exe(
        &dir.path,
        "capable",
        "@echo off\necho desktop-pet caps managed=1 supervisor=1 version=9.9.9\n",
        "echo 'desktop-pet caps managed=1 supervisor=1 version=9.9.9'\n",
    )
}

#[test]
fn capability_check_accepts_a_capable_executor() {
    let dir = TempDir::new("capable");
    assert_eq!(
        run_capability_check(&capable_exe(&dir), Duration::from_secs(10)),
        Precheck::Capable
    );
}

#[test]
fn capability_check_times_out_and_kills_an_old_executor() {
    // 旧版执行体不认识 --check：不会退出一秒后才落一个标记文件。预检超时
    // 必须收掉这个子进程——标记文件不该出现。
    let dir = TempDir::new("old-exe");
    let marker = dir.join("old-marker.txt");
    let exe = write_fake_exe(
        &dir.path,
        "old",
        "@echo off\nping -n 2 127.0.0.1 >nul\necho late > \"%~dp0old-marker.txt\"\n",
        "sleep 1\necho late > \"$(dirname \"$0\")/old-marker.txt\"\n",
    );
    let started = Instant::now();
    let verdict = run_capability_check(&exe, Duration::from_millis(300));
    assert!(
        matches!(&verdict, Precheck::Incompatible(why) if why.contains("--pet-check")),
        "{verdict:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "预检应按时超时返回"
    );
    // 标记文件最迟在拉起后 1 秒出现；等足 2 秒确认没有
    std::thread::sleep(Duration::from_secs(2));
    assert!(!marker.exists(), "预检子进程没有被收掉");
}

#[test]
fn capability_check_reports_unlaunchable_executor_as_unavailable() {
    let dir = TempDir::new("unlaunchable");
    match run_capability_check(&dir.join("ghost.exe"), Duration::from_secs(5)) {
        Precheck::Unavailable(why) => assert!(!why.is_empty()),
        other => panic!("拉不起来是瞬时错误，实际 {other:?}"),
    }
    // 输出里没有能力声明 = 明确不兼容（跑完了但对不上）
    let quiet = write_fake_exe(
        &dir.path,
        "quiet",
        "@echo off\necho desktop-pet 0.3.0\n",
        "echo 'desktop-pet 0.3.0'\n",
    );
    assert!(matches!(
        run_capability_check(&quiet, Duration::from_secs(10)),
        Precheck::Incompatible(_)
    ));
}

#[test]
fn launch_managed_passes_port_file_and_env_injection() {
    let dir = TempDir::new("launch");
    // 假执行体把五个注入 env 落盘（nemesisbot pet 形态无 CLI 参数——
    // 形态与托管经 env 表达）。分隔符用 `;`：批处理里 `|` 是管道符。
    let fake = write_fake_exe(
        &dir.path,
        "launch-fake",
        "@echo off\necho %DESKTOP_PET_PORT_FILE%;%NEMESISBOT_ROLE%;%NEMESISBOT_PET_MANAGED%;%NEMESIS_PET_WS_CONNECT%;%NEMESISBOT_HOME% > \"%~dp0launch.txt\"\necho oops-from-stderr 1>&2\n",
        "echo \"$DESKTOP_PET_PORT_FILE;$NEMESISBOT_ROLE;$NEMESISBOT_PET_MANAGED;$NEMESIS_PET_WS_CONNECT;$NEMESISBOT_HOME\" > \"$(dirname \"$0\")/launch.txt\"\necho oops-from-stderr 1>&2\n",
    );
    // 端口文件路径带空格与中文：环境变量透传不能被 shell 拆坏
    let port_file = dir.join("端口 文件").join("pet.port");
    let ws_config = dir.join("owned").join("desktop-pet.ws.json");
    let pet_home = dir.join("pet-home");
    let err_log = dir.join("executor.err.log");
    let child = launch_managed(
        &fake,
        &port_file,
        Some(&ws_config),
        &pet_home,
        Some(&err_log),
    )
    .expect("拉起假执行体");

    let mut launched = ChildProcess { child };
    assert!(
        wait_until(Duration::from_secs(15), || {
            launched.try_exit().is_some()
        }),
        "假执行体应自行退出"
    );
    // 批处理按系统代码页落盘——非 ASCII 的目录名读回来不是合法 UTF-8，
    // 所以按字节读、只对 ASCII 部分断言（类 Unix 平台全程 UTF-8，可整串比）
    let recorded = {
        let bytes = std::fs::read(dir.join("launch.txt")).expect("假执行体应落下启动参数记录");
        String::from_utf8_lossy(&bytes).into_owned()
    };
    let port_text = port_file.to_string_lossy().into_owned();
    assert!(
        recorded.contains("pet.port"),
        "记录：{recorded:?} 应含端口文件路径 {port_text:?}"
    );
    assert!(
        recorded.lines().count() == 1
            && recorded.contains("desktoppet")
            && recorded.contains(";1;"),
        "应同一行带角色与托管标记（路径不能被 shell 拆行）：{recorded:?}"
    );
    #[cfg(not(windows))]
    assert!(
        recorded.contains(&port_text) && recorded.contains(&pet_home.to_string_lossy().as_ref()),
        "记录：{recorded:?} 应含端口文件与 pet home 路径"
    );
    // 统一通道反连 WS 配置文件落点（Some = 注入 env）
    assert!(
        recorded.contains("desktop-pet.ws.json"),
        "记录：{recorded:?} 应含 WS 配置文件路径"
    );
    let stderr = std::fs::read_to_string(&err_log).expect("stderr 应落日志文件");
    assert!(stderr.contains("oops-from-stderr"), "{stderr:?}");
}

#[test]
fn launch_managed_without_ws_config_omits_env() {
    let dir = TempDir::new("launch-nows");
    // 假执行体把 WS env 落盘（带方括号哨兵——未注入时展开为空或字面量）
    let fake = write_fake_exe(
        &dir.path,
        "launch-nows-fake",
        "@echo off\necho WS=[%NEMESIS_PET_WS_CONNECT%] > \"%~dp0launch.txt\"\n",
        "echo \"WS=[$NEMESIS_PET_WS_CONNECT]\" > \"$(dirname \"$0\")/launch.txt\"\n",
    );
    let pet_home = dir.join("pet-home");
    let child =
        launch_managed(&fake, &dir.join("pet.port"), None, &pet_home, None).expect("拉起假执行体");
    let mut launched = ChildProcess { child };
    assert!(
        wait_until(Duration::from_secs(15), || {
            launched.try_exit().is_some()
        }),
        "假执行体应自行退出"
    );
    let recorded = std::fs::read_to_string(dir.join("launch.txt")).expect("应落下启动参数记录");
    let line = recorded.trim();
    // cmd 批处理对未定义变量保持字面量；sh 展开为空——两者都 = 未注入
    assert!(
        line == "WS=[]" || line == "WS=[%NEMESIS_PET_WS_CONNECT%]",
        "None 时不得注入 WS env（实际 {line:?}）"
    );
}

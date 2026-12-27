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
        exe_override_from(Some(" ./pets/plugin_desktoppet.dll ".into())),
        Some(PathBuf::from("./pets/plugin_desktoppet.dll"))
    );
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
fn launch_managed_injects_role_managed_and_ws_env() {
    let dir = TempDir::new("launch");
    // 假执行体把注入 env 落盘（nemesisbot pet 形态无 CLI 参数——形态与
    // 托管经 env 表达）。分隔符用 `;`：批处理里 `|` 是管道符。
    let fake = write_fake_exe(
        &dir.path,
        "launch-fake",
        "@echo off\necho %NEMESISBOT_ROLE%;%NEMESISBOT_PET_MANAGED%;%NEMESIS_PET_WS_CONNECT%;%DESKTOP_PET_PORT_FILE%;%NEMESISBOT_HOME% > \"%~dp0launch.txt\"\necho oops-from-stderr 1>&2\n",
        "echo \"$NEMESISBOT_ROLE;$NEMESISBOT_PET_MANAGED;$NEMESIS_PET_WS_CONNECT;$DESKTOP_PET_PORT_FILE;$NEMESISBOT_HOME\" > \"$(dirname \"$0\")/launch.txt\"\necho oops-from-stderr 1>&2\n",
    );
    let ws_config = dir.join("owned").join("desktop-pet.ws.json");
    let err_log = dir.join("executor.err.log");
    let child = launch_managed(&fake, Some(&ws_config), Some(&err_log)).expect("拉起假执行体");

    let mut launched = ChildProcess { child };
    let mut exit_desc = None;
    assert!(
        wait_until(Duration::from_secs(15), || {
            exit_desc = launched.try_exit();
            exit_desc.is_some()
        }),
        "假执行体应自行退出"
    );
    let exit_desc = exit_desc.expect("已退出的观察描述");
    // 干净退出（退出码 0）走单一真相源的观察描述——监督线程按它判用户关闭
    assert_eq!(exit_desc.as_str(), crate::policy::clean_exit_desc());
    // 批处理按系统代码页落盘——非 ASCII 的目录名读回来不是合法 UTF-8，
    // 所以按字节读、只对 ASCII 部分断言（类 Unix 平台全程 UTF-8，可整串比）
    let recorded = {
        let bytes = std::fs::read(dir.join("launch.txt")).expect("假执行体应落下启动参数记录");
        String::from_utf8_lossy(&bytes).into_owned()
    };
    assert!(
        recorded.lines().count() == 1
            && recorded.contains("desktoppet")
            && recorded.contains(";1;"),
        "应同一行带角色与托管标记（路径不能被 shell 拆行）：{recorded:?}"
    );
    #[cfg(not(windows))]
    {
        // sh 展开形态：五个段——已退役的端口文件 / home 两段为空串
        let segs: Vec<&str> = recorded.trim().split(';').collect();
        assert_eq!(segs.len(), 5, "记录：{recorded:?}");
        assert_eq!(segs[0], "desktoppet");
        assert_eq!(segs[1], "1");
        assert_eq!(segs[2], ws_config.to_string_lossy().as_ref());
        assert_eq!(segs[3], "", "端口文件注入已退役，段应为空");
        assert_eq!(segs[4], "", "pet home 注入已退役，段应为空");
    }
    // 历史注入（端口文件 / 独立 home）已退役：不得再出现
    assert!(
        !recorded.contains("pet.port") && !recorded.contains("nemesisbot-pet"),
        "记录：{recorded:?} 不应含端口文件或 pet home 注入"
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
    let child = launch_managed(&fake, None, None).expect("拉起假执行体");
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

#[test]
fn capability_check_survives_chatty_output_before_caps_line() {
    // BUG-20261227-078（BUG-20261221-035 同族）：2000 行 × ~101 字节垃圾输出
    // 先灌满管道缓冲区（~64KB）再落能力声明——原形态轮询 try_wait 全程不读
    // 管道，子进程阻塞在写永不退出 → deadline 误判「无响应」杀掉。修复后
    // spawn 即并行 drain，能力齐全的执行体必须判 Capable。
    let dir = TempDir::new("cap-chatty");
    let filler = "A".repeat(100);
    let exe = write_fake_exe(
        &dir.path,
        "chatty",
        &format!(
            "@echo off\nfor /L %%i in (1,1,2000) do @echo {filler}\necho desktop-pet caps managed=1 supervisor=1 version=9.9.9\n"
        ),
        &format!(
            "i=0; while [ $i -lt 2000 ]; do echo '{filler}'; i=$((i+1)); done\necho 'desktop-pet caps managed=1 supervisor=1 version=9.9.9'\n"
        ),
    );
    assert_eq!(
        run_capability_check(&exe, Duration::from_secs(15)),
        Precheck::Capable
    );
}

use super::*;
use tempfile::TempDir;

fn make_config_path(tmp: &TempDir) -> PathBuf {
    tmp.path().join("config.mcp.json")
}

fn write_config(path: &PathBuf, config: &McpConfig) {
    let content = serde_json::to_string_pretty(config).unwrap();
    std::fs::write(path, content).unwrap();
}

// ---------------------------------------------------------------------------
// Config load/save
// ---------------------------------------------------------------------------

#[test]
fn test_new_with_existing_config() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    write_config(
        &path,
        &McpConfig {
            enabled: true,
            servers: vec![ServerConfig::new("test-srv", "/usr/bin/test")],
            timeout: 60,
        },
    );

    let mgr = McpManager::new(path);
    assert!(mgr.is_enabled());
    assert_eq!(mgr.list_servers().len(), 1);
    assert_eq!(mgr.list_servers()[0].name, "test-srv");
}

#[test]
fn test_new_without_config_file() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    let mgr = McpManager::new(path);
    assert!(!mgr.is_enabled());
    assert!(mgr.list_servers().is_empty());
}

/// per-agent 浏览器 profile setter/getter roundtrip
/// ——默认 None（共享形态零变化）；设置/清除自由往返（discover_tools 是
/// 唯一消费点，本测只锁 manager 载体面）。
#[test]
fn test_browser_profile_setter_roundtrip() {
    let tmp = TempDir::new().unwrap();
    let mut mgr = McpManager::new(make_config_path(&tmp));
    assert!(mgr.browser_profile().is_none(), "默认 None");

    mgr.set_browser_profile(Some(r"C:\ws\agents\a1\home\browser-profile".to_string()));
    assert_eq!(
        mgr.browser_profile(),
        Some(r"C:\ws\agents\a1\home\browser-profile")
    );

    mgr.set_browser_profile(None);
    assert!(mgr.browser_profile().is_none(), "清除回落 env 语义");
}

#[test]
fn test_save_and_reload() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);

    let mut mgr = McpManager::new(path);
    mgr.add_server(ServerConfig::new("srv1", "cmd1")).unwrap();
    mgr.add_server(ServerConfig::new("srv2", "cmd2").arg("--flag"))
        .unwrap();

    // Reload from disk
    let mgr2 = McpManager::new(mgr.config_path().to_path_buf());
    assert!(mgr2.is_enabled());
    assert_eq!(mgr2.list_servers().len(), 2);
    assert_eq!(mgr2.list_servers()[0].name, "srv1");
    assert_eq!(mgr2.list_servers()[1].args, vec!["--flag"]);
}

// ---------------------------------------------------------------------------
// CRUD
// ---------------------------------------------------------------------------

#[test]
fn test_add_server_duplicate() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    let mut mgr = McpManager::new(path);

    mgr.add_server(ServerConfig::new("dup", "cmd")).unwrap();
    let result = mgr.add_server(ServerConfig::new("dup", "cmd2"));
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("already exists"));
}

#[test]
fn test_remove_server() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    let mut mgr = McpManager::new(path);

    mgr.add_server(ServerConfig::new("a", "cmd_a")).unwrap();
    mgr.add_server(ServerConfig::new("b", "cmd_b")).unwrap();

    let removed = mgr.remove_server("a").unwrap();
    assert!(removed);
    assert_eq!(mgr.list_servers().len(), 1);
    assert_eq!(mgr.list_servers()[0].name, "b");
}

#[test]
fn test_remove_nonexistent() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    let mut mgr = McpManager::new(path);

    let removed = mgr.remove_server("ghost").unwrap();
    assert!(!removed);
}

#[test]
fn test_get_server() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    let mut mgr = McpManager::new(path);
    mgr.add_server(ServerConfig::new("target", "cmd")).unwrap();

    assert!(mgr.get_server("target").is_some());
    assert!(mgr.get_server("other").is_none());
    assert_eq!(mgr.get_server("target").unwrap().command, "cmd");
}

// ---------------------------------------------------------------------------
// find_new_servers
// ---------------------------------------------------------------------------

#[test]
fn test_find_new_servers_empty() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    let mgr = McpManager::new(path);
    assert!(mgr.find_new_servers(&[]).is_empty());
}

#[test]
fn test_find_new_servers_filters_registered() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    let mut mgr = McpManager::new(path);
    mgr.add_server(ServerConfig::new("srv-a", "cmd_a")).unwrap();
    mgr.add_server(ServerConfig::new("srv-b", "cmd_b")).unwrap();
    mgr.add_server(ServerConfig::new("srv-c", "cmd_c")).unwrap();

    // srv-a is already registered (note: sanitize lowercases)
    let registered = vec!["mcp_srv_a_".to_string()];
    let new_srvs = mgr.find_new_servers(&registered);
    assert_eq!(new_srvs.len(), 2);
    let names: Vec<&str> = new_srvs.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"srv-b"));
    assert!(names.contains(&"srv-c"));
}

#[test]
fn test_find_new_servers_all_registered() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    let mut mgr = McpManager::new(path);
    mgr.add_server(ServerConfig::new("x", "cmd")).unwrap();

    let registered = vec!["mcp_x_".to_string()];
    assert!(mgr.find_new_servers(&registered).is_empty());
}

// ---------------------------------------------------------------------------
// content-change detection（内容比对不赌 mtime 粒度）
// ---------------------------------------------------------------------------

#[test]
fn test_check_config_changed_no_change() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    let mut mgr = McpManager::new(path);
    // No file was written, so nothing recorded to compare
    assert!(!mgr.check_config_changed());
}

#[test]
fn test_check_config_changed_detects_write() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    let mut mgr = McpManager::new(path.clone());

    // Initially no file
    assert!(!mgr.check_config_changed());

    // Write a config file externally（内容比对，无需 sleep 推 mtime）
    write_config(
        &path,
        &McpConfig {
            enabled: true,
            servers: vec![ServerConfig::new("new", "cmd")],
            timeout: 30,
        },
    );

    assert!(mgr.check_config_changed());
    assert!(mgr.is_enabled());
    assert_eq!(mgr.list_servers().len(), 1);

    // Second check should not trigger again
    assert!(!mgr.check_config_changed());
}

/// 回归钉：同刻改写（mtime 钉回旧值）必须检出——
/// Dashboard `save_mcp_config` 直写与热更检查撞同刻（Windows 毫秒级粒度
/// CI 实证同族）时旧 mtime 闸漏检 = 新 server 永不挂载。
#[test]
fn test_check_config_changed_detects_same_tick_write() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    write_config(
        &path,
        &McpConfig {
            enabled: true,
            servers: vec![ServerConfig::new("srv-a", "cmd_a")],
            timeout: 30,
        },
    );
    let mut mgr = McpManager::new(path.clone());
    assert!(!mgr.check_config_changed());
    let old_mtime = std::fs::metadata(&path).unwrap().modified().unwrap();

    // 同刻外部写：加 srv-b，mtime 钉回旧值。
    write_config(
        &path,
        &McpConfig {
            enabled: true,
            servers: vec![
                ServerConfig::new("srv-a", "cmd_a"),
                ServerConfig::new("srv-b", "cmd_b"),
            ],
            timeout: 30,
        },
    );
    {
        let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        f.set_times(std::fs::FileTimes::new().set_modified(old_mtime))
            .unwrap();
    }
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        old_mtime,
        "mtime 已钉回旧值（前置成立）"
    );

    assert!(
        mgr.check_config_changed(),
        "同刻改写（mtime 不变）也必须检出——内容比对不赌钟"
    );
    assert_eq!(mgr.list_servers().len(), 2, "srv-b 已被热更加载");
    assert!(!mgr.check_config_changed());
}

// ---------------------------------------------------------------------------
// discover_tools (requires actual MCP server — integration test)
// ---------------------------------------------------------------------------

#[test]
fn test_discover_tools_timeout_nonexistent_command() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    let mgr = McpManager::new(path);

    let server = ServerConfig::new("bad", "nonexistent_command_xyz").timeout(1);
    let result = rt.block_on(mgr.discover_tools(&server));
    assert!(result.is_err());
}

// ---------------------------------------------------------------------------
// BUG-20261202-045：自引用防护（discover_tools 单点 guard）
// ---------------------------------------------------------------------------

#[test]
fn test_self_ref_current_exe_is_detected() {
    let exe = std::env::current_exe().unwrap();
    assert!(
        McpManager::is_self_referential_command(&exe.to_string_lossy()),
        "command = 当前进程 exe → 自引用命中（canonicalize 消除形态差异）"
    );
}

#[test]
fn test_self_ref_nonexistent_and_empty_and_other_not_flagged() {
    // 不存在路径：canonicalize 失败 → false（spawn 也会失败，无递归面）
    assert!(!McpManager::is_self_referential_command(
        "nonexistent_command_xyz"
    ));
    // 空串（HTTP 形态）→ false
    assert!(!McpManager::is_self_referential_command(""));
    // 其他真实程序 → false
    assert!(!McpManager::is_self_referential_command("cmd.exe"));
}

// BUG-20261202-049 回归锁：bare-name 形态（`command: "nemesisbot"` 依赖
// PATH 解析）此前 canonicalize 按 cwd 解析必 Err → 防护对该形态无牙
// （fork-bomb 通路）。把 current_exe 所在目录前置进 PATH，用其真实文件名
// 裸名调用——which 解析到的必须就是当前进程同一个文件（不能复制副本：
// 副本 canonicalize 后是不同文件，比较恒 false）。PATH 是进程级全局态，
// 并发测试会竞态——静态锁串行。
#[test]
fn test_self_ref_bare_name_resolved_via_path_is_detected() {
    let _serial = PATH_MUTATION_LOCK.lock().unwrap_or_else(|p| p.into_inner());

    let exe = std::env::current_exe().unwrap();
    let exe_dir = exe.parent().expect("exe 有父目录").to_path_buf();
    let bare_name = exe
        .file_name()
        .expect("exe 有文件名")
        .to_string_lossy()
        .into_owned();

    let sep = if cfg!(windows) { ';' } else { ':' };
    let orig_path = std::env::var("PATH").unwrap_or_default();
    // edition 2024：set_var 为 unsafe（进程级全局态，本测试用静态锁串行）。
    unsafe {
        std::env::set_var("PATH", format!("{}{}{}", exe_dir.display(), sep, orig_path));
    }
    let detected = McpManager::is_self_referential_command(&bare_name);
    // 无扩展名形态（`command: "nemesisbot"` 原文场景）：Windows 靠 PATHEXT
    // 补全命中 <stem>.exe（= 当前进程同一文件）→ detected；unix 下 stem
    // 即全名，等价 PATH 直查。同一次 PATH 布置内复用，省 set_var 往返。
    let bare_stem = exe
        .file_stem()
        .expect("exe 有 stem")
        .to_string_lossy()
        .into_owned();
    let detected_stem = McpManager::is_self_referential_command(&bare_stem);
    unsafe {
        std::env::set_var("PATH", &orig_path);
    }

    assert!(
        detected,
        "bare-name 经 PATH 解析命中本程序 exe 必须判自引用（BUG-20261202-049）"
    );
    assert!(
        detected_stem,
        "无扩展名 bare-name（PATHEXT 补全形态）必须判自引用（BUG-20261202-049）"
    );
}

// BUG-20261208-050 回归锁：部署目录不在 PATH 的裸名形态（双击/解压部署
// 常态）。CreateProcess bare-name 搜索首项是父进程应用目录、PATH 是末项；
// which 只查 PATH → 049 修复对该形态无牙（spawn 经应用目录命中本程序，
// fork bomb 复活；实证 log/r4226_probe_createprocess3.log：唯一命名副本
// 三前提全 false 下 bare-name spawn Ok）。复刻部署形态：从 PATH 剔除
// exe 目录后裸 stem / 裸全名调用，五项镜像解析必须经①应用目录臂命中。
#[cfg(windows)]
#[test]
fn test_self_ref_bare_name_app_dir_detected_bug20261208_050() {
    let _serial = PATH_MUTATION_LOCK.lock().unwrap_or_else(|p| p.into_inner());

    let exe = std::env::current_exe().unwrap();
    let exe_dir = exe.parent().expect("exe 有父目录").to_path_buf();
    let stem = exe
        .file_stem()
        .expect("exe 有 stem")
        .to_string_lossy()
        .into_owned();
    let full = exe
        .file_name()
        .expect("exe 有文件名")
        .to_string_lossy()
        .into_owned();

    // 从 PATH 剔除 exe 目录（canonicalize 归一比对，容 \\?\ 前缀/大小写差异）
    let orig_path = std::env::var("PATH").unwrap_or_default();
    let exe_dir_canon = std::fs::canonicalize(&exe_dir).ok();
    let stripped = std::env::split_paths(&orig_path)
        .filter(|seg| {
            if *seg == exe_dir {
                return false;
            }
            let seg_canon = std::fs::canonicalize(seg).ok();
            seg_canon.is_some() && seg_canon == exe_dir_canon
        })
        .collect::<Vec<_>>();
    let stripped = std::env::join_paths(stripped).unwrap_or_else(|_| orig_path.clone().into());
    unsafe {
        std::env::set_var("PATH", &stripped);
    }
    // 前提断言：剔除后 which 对两个形态都 miss（= 旧 which-only 实现必然
    // 返回 false → 本测试在修复前必红；前提不成立说明环境异常）
    assert!(
        which::which(&stem).is_err(),
        "剔除 deps 后 PATH 不应解析到测试进程 stem（环境异常）"
    );
    assert!(
        which::which(&full).is_err(),
        "剔除 deps 后 PATH 不应解析到测试进程全名（环境异常）"
    );
    let detected_stem = McpManager::is_self_referential_command(&stem);
    let detected_full = McpManager::is_self_referential_command(&full);
    unsafe {
        std::env::set_var("PATH", &orig_path);
    }

    assert!(
        detected_stem,
        "部署目录不在 PATH 时裸 stem 必须经应用目录臂判自引用（BUG-20261208-050）"
    );
    assert!(
        detected_full,
        "部署目录不在 PATH 时裸全名必须经应用目录臂判自引用（BUG-20261208-050）"
    );
}

// R4226 实证记录（BUG-20261208-050 立案依据，探针测试已退役）：
// 唯一命名 exe 副本放父进程应用目录（deps），PATH/cwd/System32 三前提全
// false 下 bare-name spawn Ok exit 0 = CreateProcess 应用目录臂存在而
// which 同名 miss（log/r4226_probe_createprocess3.log）。is_self_referential
// 的 bare-name 解析因此改为镜像 CreateProcess 五项顺序（①应用目录②cwd
// ③System32④Windows⑤PATH），正式回归锁见
// test_self_ref_bare_name_app_dir_detected_bug20261208_050。

// ---------------------------------------------------------------------------
// BUG-20261214-020：包装器形态 args 臂——command 臂只解析 command 字段，
// `cmd /c nemesisbot` / `bash -c "nemesisbot mcp-serve"` / powershell 包装
// 形态 command 指向 shell 本身、自启动嵌在 args 里 → 三轮防护（045/049/
// 050）对该形态无牙，fork bomb 复活通路。args 臂 = 每个 arg 按空白切
// token 逐个走镜像解析（与两侧子进程实际再切命令行的
// 执行形态一致）。PATH 进程级全局态——复用 PATH_MUTATION_LOCK 串行。
// ---------------------------------------------------------------------------

#[test]
fn test_self_ref_wrapper_args_bare_name_detected_bug20261214_020() {
    let _serial = PATH_MUTATION_LOCK.lock().unwrap_or_else(|p| p.into_inner());

    let exe = std::env::current_exe().unwrap();
    let exe_dir = exe.parent().expect("exe 有父目录").to_path_buf();
    let stem = exe
        .file_stem()
        .expect("exe 有 stem")
        .to_string_lossy()
        .into_owned();

    let sep = if cfg!(windows) { ';' } else { ':' };
    let orig_path = std::env::var("PATH").unwrap_or_default();
    unsafe {
        std::env::set_var("PATH", format!("{}{}{}", exe_dir.display(), sep, orig_path));
    }
    // cmd /c 包装形态：command 只指向 shell（非自引用），自启动嵌 args。
    let detected_split = McpManager::is_self_referential_command_with_args(
        "cmd.exe",
        &["/c".to_string(), stem.clone(), "mcp-serve".to_string()],
    );
    // 引号整串形态（`cmd /c "nemesisbot mcp-serve"`）：单 arg 含空白，
    // token 切分覆盖。
    let detected_quoted = McpManager::is_self_referential_command_with_args(
        "cmd.exe",
        &["/c".to_string(), format!("{stem} mcp-serve")],
    );
    // bash -c 包装形态（unix 原生写法；Windows 下 token 解析同样走
    // 五项镜像，应用目录臂命中）。
    let detected_bash = McpManager::is_self_referential_command_with_args(
        if cfg!(windows) { "cmd.exe" } else { "bash" },
        &["-c".to_string(), format!("{stem} mcp-serve")],
    );
    unsafe {
        std::env::set_var("PATH", &orig_path);
    }

    assert!(
        detected_split,
        "args 内嵌裸名自启动（cmd /c <stem> mcp-serve）必须判自引用（BUG-20261214-020）"
    );
    assert!(
        detected_quoted,
        "args 整串引号形态（cmd /c \"<stem> mcp-serve\"）token 切分必须命中（BUG-20261214-020）"
    );
    assert!(
        detected_bash,
        "bash -c 包装形态 args 臂必须命中（BUG-20261214-020）"
    );
}

#[test]
fn test_self_ref_args_data_tokens_not_flagged_bug20261214_020() {
    // 非自启动 token（flag/普通词/不存在名）不误报。
    assert!(!McpManager::is_self_referential_command_with_args(
        "cmd.exe",
        &[
            "/c".to_string(),
            "mcp-serve".to_string(),
            "--flag".to_string(),
            "nonexistent_token_xyz".to_string(),
        ],
    ));
    // command 臂委托语义保持：exe 全路径 + 空 args 仍命中；
    // 非自引用 command + 空 args 不命中。
    let exe = std::env::current_exe().unwrap();
    assert!(McpManager::is_self_referential_command_with_args(
        &exe.to_string_lossy(),
        &[],
    ));
    assert!(!McpManager::is_self_referential_command_with_args(
        "cmd.exe",
        &[],
    ));
}

// ---------------------------------------------------------------------------
// BUG-20261218-002：tilde 前缀形态——BUG-20261206-072 让 stdio command 构造期
// expand_tilde 后可成功 spawn，而 045/049/050/020 防护经 which 解析原文：
// which 6.0.3 的 tilde_expansion 只作用于 PATH 条目，binary_name 自带 `~`
// 前缀落 cwd 相对分支按字面解析必 miss → 闸放行后 spawn 命中自身（fork
// bomb 复活通路）。修复 = 镜像解析与 spawn 侧同序先展开
// （nemesis_config::expand_tilde_with_home 单一真相源）。dirs 6.0 Windows
// 走 SHGetKnownFolderPath 不读 USERPROFILE，env 操作无法重定向真实
// home——_in(home) 注入变体让测试布临时 home，生产路径传
// dirs::home_dir().as_deref()（与 expand_tilde 内部同源，既有 045/020
// 测试走生产 fn 已覆盖该接线）。
// ---------------------------------------------------------------------------

/// 机制锁：`~` 前缀必须先展开再解析。临时 home 放可执行文件，`~/<file>`
/// 必须解析到该文件（修复前 which 按 `<cwd>/~/<file>` 字面 miss → None）。
#[test]
fn test_self_ref_tilde_expansion_in_resolve_bug20261218_002() {
    let home = TempDir::new().unwrap();
    let probe = home.path().join("nmb6327_probe.exe");
    std::fs::write(&probe, b"stub").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let expect = std::fs::canonicalize(&probe).unwrap();
    let resolved = McpManager::resolve_spawn_semantics_in("~/nmb6327_probe.exe", Some(home.path()));
    assert_eq!(
        resolved.as_ref(),
        Some(&expect),
        "`~` 前缀必须先展开成 home 再解析（BUG-20261218-002；修复前 which 对 binary_name 的 `~` 按字面 cwd 相对解析必 miss）"
    );
    #[cfg(windows)]
    {
        let resolved_bs =
            McpManager::resolve_spawn_semantics_in("~\\nmb6327_probe.exe", Some(home.path()));
        assert_eq!(
            resolved_bs.as_ref(),
            Some(&expect),
            "`~\\` 反斜杠形态同族覆盖（expand_tilde_with_home 双分隔符同判）"
        );
    }
    // 负对照：home 下不存在的目标必须 miss（展开不构成误报面）。
    let absent = McpManager::resolve_spawn_semantics_in("~/nmb6327_absent.exe", Some(home.path()));
    assert!(absent.is_none(), "home 下不存在目标必须 miss");
}

/// 全链闸（command 臂）：注入 home = 当前进程 exe 所在目录，`~/<exe 文件名>`
/// 展开后即真实 current_exe → canonicalize 相等 → true。不能复制副本（副本
/// canonicalize 后是不同文件恒 false，与 049 注释同纪律）。
#[test]
fn test_self_ref_tilde_command_detected_bug20261218_002() {
    let exe = std::env::current_exe().unwrap();
    let exe_dir = exe.parent().expect("exe 有父目录");
    let name = exe
        .file_name()
        .expect("exe 有文件名")
        .to_string_lossy()
        .into_owned();
    let detected = McpManager::is_self_referential_command_with_args_in(
        &format!("~/{name}"),
        &[],
        Some(exe_dir),
    );
    assert!(
        detected,
        "`~/<exe>` 形态必须判自引用（BUG-20261218-002：spawn 侧已展开，闸不展开即放行 fork bomb）"
    );
}

/// args 臂同族：`bash -c "~/<exe> mcp-serve"` / 分立 token 形态；
/// 负对照 = tilde token 指向 home 下不存在文件不误报。
#[test]
fn test_self_ref_tilde_args_wrapper_detected_bug20261218_002() {
    let exe = std::env::current_exe().unwrap();
    let exe_dir = exe.parent().expect("exe 有父目录");
    let name = exe
        .file_name()
        .expect("exe 有文件名")
        .to_string_lossy()
        .into_owned();
    let shell = if cfg!(windows) { "cmd.exe" } else { "bash" };
    // 引号整串形态：单 arg 含空白，token 切分后 `~/<name>` 命中。
    let detected_quoted = McpManager::is_self_referential_command_with_args_in(
        shell,
        &["-c".to_string(), format!("~/{name} mcp-serve")],
        Some(exe_dir),
    );
    // 分立 token 形态。
    let detected_split = McpManager::is_self_referential_command_with_args_in(
        shell,
        &[
            "-c".to_string(),
            format!("~/{name}"),
            "mcp-serve".to_string(),
        ],
        Some(exe_dir),
    );
    // 负对照：tilde token 指向 home 下不存在文件 → 不误报。
    let not_detected = McpManager::is_self_referential_command_with_args_in(
        "bash",
        &[
            "-c".to_string(),
            "~/nmb6327_absent.exe mcp-serve".to_string(),
        ],
        Some(exe_dir),
    );
    assert!(
        detected_quoted,
        "args 整串内嵌 `~/<exe>`（token 切分）必须命中（BUG-20261218-002）"
    );
    assert!(
        detected_split,
        "args 分立 token `~/<exe>` 必须命中（BUG-20261218-002）"
    );
    assert!(
        !not_detected,
        "tilde token 指向不存在文件不误报（BUG-20261218-002 负对照）"
    );
}

// PATH 进程级全局态的串行闸：049/050 两个改 PATH 的测试共用同一把
// （函数内 static 各自成锁不互斥，必须模块级共享；unix 侧 049 也改 PATH）。
static PATH_MUTATION_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn test_discover_tools_rejects_self_referential_server() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = TempDir::new().unwrap();
    let mgr = McpManager::new(make_config_path(&tmp));
    // command = 本测试进程自身 exe → guard 在 spawn 前拒绝（秒级确定性）
    let exe = std::env::current_exe().unwrap();
    let server = ServerConfig::new("self", exe.to_string_lossy().to_string());
    let result = rt.block_on(mgr.discover_tools(&server));
    let err = match result {
        Ok(_) => panic!("自引用条目必须被拒绝挂载"),
        Err(e) => e,
    };
    assert!(err.contains("自引用"), "错误必须自解释: {err}");
    assert!(err.contains("mcp test"), "错误必须指路显式驱动: {err}");
}

// ---------------------------------------------------------------------------
// BUG-20261221-032：Dashboard stdio 形态（transport_type="stdio"、command
// 落盘空串、命令存 url——canonical_transport_type 拒空值 → transport_type
// 必显式；前端 payload 不发 command）——旧闸读原始 command 恒空过闸，
// client stdio 臂回落 url→command 照常 spawn → 045 fork-bomb 对唯一生产
// 入口形态无牙。闸入口 is_self_referential_server 改读生效命令
// （McpClient::effective_stdio_command，与 spawn 分派回落单一真相源同源）。
// ---------------------------------------------------------------------------

#[test]
fn test_self_ref_dashboard_url_form_detected_bug20261221_032() {
    let exe = std::env::current_exe().unwrap();
    // Dashboard 原生形态：command=""、url=本程序 exe、args 带启动参数。
    let mut srv = ServerConfig::new("dash", "");
    srv.transport_type = "stdio".to_string();
    srv.url = exe.to_string_lossy().into_owned();
    srv.args = vec!["--local".to_string(), "gateway".to_string()];
    assert!(
        McpManager::is_self_referential_server(&srv),
        "command 空 + url=本程序 exe（Dashboard 形态）必须判自引用（BUG-20261221-032）"
    );

    // 负对照：http 条目 command 空、url 是端点 URL → 不误报
    // （URL 不会解析到本程序 exe；effective_stdio_command 对 http 条目
    // 返回 url 是无害投影）。
    let mut http_srv = ServerConfig::new("web", "");
    http_srv.transport_type = "http".to_string();
    http_srv.url = "http://127.0.0.1:8808/mcp".to_string();
    assert!(
        !McpManager::is_self_referential_server(&http_srv),
        "http 条目（url=端点）不得误报（BUG-20261221-032 负对照）"
    );

    // 兼容形态：命令直填 command 字段（CLI 约定）→ 生效命令 = command，
    // 原判词不变。
    let cmd_srv = ServerConfig::new("cli", exe.to_string_lossy().to_string());
    assert!(McpManager::is_self_referential_server(&cmd_srv));
}

#[tokio::test]
async fn test_discover_tools_rejects_self_referential_url_form_bug20261221_032() {
    let tmp = TempDir::new().unwrap();
    let mgr = McpManager::new(make_config_path(&tmp));
    // Dashboard 形态条目直达 discover_tools：guard 必须在 spawn 前拒绝
    // （修复前 command="" 过闸，回落臂 spawn 本进程 → 挂载面打开 fork-bomb）。
    let exe = std::env::current_exe().unwrap();
    let mut server = ServerConfig::new("self-url", "");
    server.transport_type = "stdio".to_string();
    server.url = exe.to_string_lossy().into_owned();
    let err = match mgr.discover_tools(&server).await {
        Ok(_) => panic!("url 形态自引用条目必须被拒绝挂载"),
        Err(e) => e,
    };
    assert!(err.contains("自引用"), "错误必须自解释: {err}");
}

// ---------------------------------------------------------------------------
// Full content-change → find_new_servers flow
// ---------------------------------------------------------------------------

#[test]
fn test_mtime_detects_new_server_after_add() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);

    // Start with one server
    write_config(
        &path,
        &McpConfig {
            enabled: true,
            servers: vec![ServerConfig::new("srv-a", "cmd_a")],
            timeout: 30,
        },
    );
    let mut mgr = McpManager::new(path);

    // Consume initial content
    assert!(!mgr.check_config_changed());

    // Simulate "mcp add" writing a new server to config
    write_config(
        &mgr.config_path().to_path_buf(),
        &McpConfig {
            enabled: true,
            servers: vec![
                ServerConfig::new("srv-a", "cmd_a"),
                ServerConfig::new("srv-b", "cmd_b"),
            ],
            timeout: 30,
        },
    );

    // change detection picks up external write and reloads config
    assert!(mgr.check_config_changed());
    assert_eq!(mgr.list_servers().len(), 2);

    // Second check should not trigger
    assert!(!mgr.check_config_changed());
}

#[test]
fn test_find_new_servers_after_mtime_reload() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);

    write_config(
        &path,
        &McpConfig {
            enabled: true,
            servers: vec![ServerConfig::new("srv-a", "cmd_a")],
            timeout: 30,
        },
    );
    let mut mgr = McpManager::new(path);

    // Simulate registering tools from srv-a (prefix-based)
    let registered = vec!["mcp_srv_a_".to_string()];
    let new_srvs = mgr.find_new_servers(&registered);
    assert!(new_srvs.is_empty(), "srv-a already registered");

    // Add srv-b externally
    write_config(
        &mgr.config_path().to_path_buf(),
        &McpConfig {
            enabled: true,
            servers: vec![
                ServerConfig::new("srv-a", "cmd_a"),
                ServerConfig::new("srv-b", "cmd_b"),
            ],
            timeout: 30,
        },
    );

    // Detect change and find new servers
    assert!(mgr.check_config_changed());
    let new_srvs = mgr.find_new_servers(&registered);
    assert_eq!(new_srvs.len(), 1);
    assert_eq!(new_srvs[0].name, "srv-b");
}

#[test]
fn test_remove_server_updates_config() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);

    write_config(
        &path,
        &McpConfig {
            enabled: true,
            servers: vec![
                ServerConfig::new("srv-a", "cmd_a"),
                ServerConfig::new("srv-b", "cmd_b"),
            ],
            timeout: 30,
        },
    );
    let mut mgr = McpManager::new(path);

    // Remove one server
    mgr.remove_server("srv-a").unwrap();
    assert_eq!(mgr.list_servers().len(), 1);
    assert_eq!(mgr.list_servers()[0].name, "srv-b");

    // Verify persistence
    let mgr2 = McpManager::new(mgr.config_path().to_path_buf());
    assert_eq!(mgr2.list_servers().len(), 1);
    assert_eq!(mgr2.list_servers()[0].name, "srv-b");
}

// ---------------------------------------------------------------------------
// Additional coverage tests: load/save error paths, hot-reload failure
// ---------------------------------------------------------------------------

#[test]
fn test_load_config_invalid_json_returns_err() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    // Write garbage that is not valid JSON
    std::fs::write(&path, "{ this is not valid json,,,,").unwrap();

    let mut mgr = McpManager::new(path.clone());
    // load_config should surface a parse error
    let result = mgr.load_config();
    assert!(result.is_err());
    assert!(result.unwrap_err().to_lowercase().contains("parse"));
}

#[test]
fn test_load_config_read_error_returns_err() {
    let tmp = TempDir::new().unwrap();
    // Point config_path at a path that exists as a directory (not a file),
    // so read_to_string fails with a read error rather than a parse error.
    let dir_path = tmp.path().join("is_a_dir.mcp.json");
    std::fs::create_dir(&dir_path).unwrap();

    let mut mgr = McpManager::new(dir_path);
    let result = mgr.load_config();
    assert!(result.is_err());
    assert!(result.unwrap_err().to_lowercase().contains("read"));
}

#[test]
fn test_load_config_missing_file_is_ok() {
    // No file on disk — load_config must return Ok and keep empty defaults.
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    let mut mgr = McpManager::new(path);
    assert!(mgr.load_config().is_ok());
    assert!(!mgr.is_enabled());
    assert!(mgr.list_servers().is_empty());
}

#[test]
fn test_save_config_creates_parent_dirs() {
    let tmp = TempDir::new().unwrap();
    // Nest the config file two levels deep under non-existent dirs.
    let nested = tmp.path().join("a").join("b").join("config.mcp.json");

    let mgr = McpManager::new(nested.clone());
    // Saving should create the missing parent directories.
    mgr.save_config().unwrap();
    assert!(nested.exists());

    // The written file must be valid and reloadable.
    let reloaded = McpManager::new(nested);
    assert!(reloaded.list_servers().is_empty());
}

#[test]
fn test_save_config_round_trips_enabled_and_timeout() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);

    let mut mgr = McpManager::new(path.clone());
    mgr.add_server(ServerConfig::new("srv", "cmd").timeout(99))
        .unwrap();
    assert!(mgr.is_enabled());

    // Reload from the same path and confirm enabled flag + server preserved.
    let reloaded = McpManager::new(path);
    assert!(reloaded.is_enabled());
    assert_eq!(reloaded.list_servers().len(), 1);
    assert_eq!(reloaded.list_servers()[0].timeout_secs, 99);
}

#[test]
fn test_check_config_changed_reload_failure_keeps_mtime() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);

    // Start with a valid config and consume the initial mtime.
    write_config(
        &path,
        &McpConfig {
            enabled: true,
            servers: vec![ServerConfig::new("srv-a", "cmd_a")],
            timeout: 30,
        },
    );
    let mut mgr = McpManager::new(path.clone());
    assert!(!mgr.check_config_changed());

    // Corrupt the file on disk (content changes), then ask for changes.
    std::fs::write(&path, "{ broken json").unwrap();

    // Reload fails — check_config_changed must report false AND must NOT
    // update last_content (so the next round retries the broken file).
    assert!(!mgr.check_config_changed());

    // Because the record was not updated, fixing the file makes the next
    // round detect and reload successfully.
    write_config(
        &path,
        &McpConfig {
            enabled: true,
            servers: vec![
                ServerConfig::new("srv-a", "cmd_a"),
                ServerConfig::new("srv-b", "cmd_b"),
            ],
            timeout: 30,
        },
    );
    assert!(mgr.check_config_changed());
    assert_eq!(mgr.list_servers().len(), 2);
}

/// BUG-20261221-033 回归锁：文件被**删除**（而非清空 servers）后热重载
/// 必须收敛。修复前 load_config 对 !exists 早退且保留陈旧 self.config，
/// check_config_changed 落账 None 后 stale_servers/find_new_servers 拿
/// 陈旧列表对账双空——「reloaded」日志照打但 ghost 工具 + 孤儿 stdio
/// 子进程永不摘除。
#[test]
fn r033_deleted_config_file_reloads_to_empty_and_reconciles() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    write_config(
        &path,
        &McpConfig {
            enabled: true,
            servers: vec![ServerConfig::new("srv-a", "cmd_a")],
            timeout: 30,
        },
    );
    let mut mgr = McpManager::new(path);
    assert_eq!(mgr.list_servers().len(), 1);
    assert!(!mgr.check_config_changed(), "初载内容落账，无变化");

    // 模拟已挂载 + ack（BUG-20261217-019 对账记账）。
    mgr.ack_server("srv-a");

    // 用户删除文件（而非清空 servers）。
    std::fs::remove_file(mgr.config_path()).unwrap();

    assert!(mgr.check_config_changed(), "删除文件必须判 changed");
    assert!(
        mgr.list_servers().is_empty(),
        "删除后内存态必须清空（修复前滞留旧列表，对账双空）"
    );
    let (ghosts, changed) = mgr.stale_servers();
    assert_eq!(
        ghosts,
        vec!["srv-a".to_string()],
        "ack 在册 + 配置缺席 = ghost，上层可摘除工具并清 ack"
    );
    assert!(changed.is_empty());
    assert!(!mgr.check_config_changed(), "删除态稳定，不逐轮重复触发");
}

/// BUG-20261229-002 回归锁①：load_config consumed 契约——在盘文件返回
/// `Ok(Some(剥 BOM 原文))`（= 记账读同源真文）；解析失败 Err 上抛且内存
/// 配置不动；删除后 `Ok(None)` + 内存清空（读探测 NotFound 臂，不再前置
/// `exists()` stat——stat 瞬时失败会把在盘文件误判缺席误清内存）。
#[test]
fn r885_load_config_consumed_contract() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    write_config(
        &path,
        &McpConfig {
            enabled: true,
            servers: vec![ServerConfig::new("srv-a", "cmd_a")],
            timeout: 30,
        },
    );
    let mut mgr = McpManager::new(path.clone());
    let consumed = mgr.load_config().unwrap();
    let on_disk = nemesis_utils::fsutil::read_config_string(&path).unwrap();
    assert_eq!(
        consumed.as_deref(),
        Some(on_disk.as_str()),
        "consumed = 盘上真文（记账真相源）"
    );

    std::fs::write(&path, "{ broken json").unwrap();
    assert!(mgr.load_config().is_err(), "解析失败 Err 上抛");
    assert_eq!(mgr.list_servers().len(), 1, "解析失败内存配置不动");

    std::fs::remove_file(&path).unwrap();
    assert_eq!(mgr.load_config().unwrap(), None, "删除态 = Ok(None)");
    assert!(mgr.list_servers().is_empty(), "删除态内存清空");
    assert!(!mgr.is_enabled());
}

/// BUG-20261229-002 回归锁②：记账真相源 = 装载实际消费的内容。
/// 修复前 `check_config_changed` 把外层探测读结果 `current` 落账——外层
/// 单发读瞬时失败（AV 风暴）折叠成 None 且内层装载成功时，None 被烧进
/// 账本；随后用户真删除配置 → None==None 恒 false → ghost 工具与孤儿
/// stdio 子进程永不收敛（BUG-20261221-033 失明形态经记账洞复活）。
/// CI 无法确定性复现「外层读败 + 内层读成」的同调用竞态（R6882 AV 风暴
/// 同款诚实边界），以毒化态字段注入（同模块测试可触私有字段）钉不变量：
/// 正常流记账恒等于盘上真文 + 复检不重触发 + 毒化态自愈归正。
#[test]
fn r885_accounting_records_consumed_content_and_heals_from_poison() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    write_config(
        &path,
        &McpConfig {
            enabled: true,
            servers: vec![ServerConfig::new("srv-a", "cmd_a")],
            timeout: 30,
        },
    );
    let mut mgr = McpManager::new(path.clone());
    assert!(!mgr.check_config_changed(), "初载落账，无变化");

    // 真变更：记账必须精确等于盘上真文（= consumed），立即复检不重触发。
    write_config(
        &path,
        &McpConfig {
            enabled: true,
            servers: vec![
                ServerConfig::new("srv-a", "cmd_a"),
                ServerConfig::new("srv-b", "cmd_b"),
            ],
            timeout: 30,
        },
    );
    assert!(mgr.check_config_changed());
    let on_disk = nemesis_utils::fsutil::read_config_string(&path).unwrap();
    assert_eq!(
        mgr.last_content.as_deref(),
        Some(on_disk.as_str()),
        "记账 = 装载消费内容（修复前落外层读结果，瞬时失败时为 None）"
    );
    assert!(!mgr.check_config_changed(), "正常记账后复检恒 false");

    // 毒化态模拟（旧缺陷终端态：账本 None + 文件在盘）必须自愈：复检判
    // changed、装载成功、记账归正为盘上真文。
    mgr.last_content = None;
    assert!(
        mgr.check_config_changed(),
        "None≠盘上文必判 changed（自愈）"
    );
    assert_eq!(
        mgr.last_content.as_deref(),
        Some(on_disk.as_str()),
        "自愈后记账归正（修复后该态不可由 check_config_changed 产出）"
    );
}

/// BUG-20261229-002 回归锁③：瞬时读失败（AV/索引器独占句柄形态）不得
/// 判「文件变化」、不得污染记账。share_mode(0) 独占打开 = 生产 AV 风暴
/// 的确定性镜像（sharing violation ≠ NotFound，读退避重试耗尽 ~8.8s：
/// 探测读 + load 内层读各 ~4.4s）。释放后记账不变、不补触发，真变更
/// 仍能检出。Windows 形态（OpenOptionsExt 为平台 API）。
#[cfg(windows)]
#[test]
fn r885_locked_config_transient_read_failure_no_false_change() {
    use std::os::windows::fs::OpenOptionsExt;
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    write_config(
        &path,
        &McpConfig {
            enabled: true,
            servers: vec![ServerConfig::new("srv-a", "cmd_a")],
            timeout: 30,
        },
    );
    let mut mgr = McpManager::new(path.clone());
    assert!(!mgr.check_config_changed(), "初载落账，无变化");

    // AV 风暴镜像：独占句柄（share_mode(0) = 不共享读）持住配置文件。
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .unwrap();
    assert!(
        !mgr.check_config_changed(),
        "读失败（非 NotFound）不得判 changed，记账不得落毒"
    );
    drop(lock);

    // 释放后记账不变、不补触发；真变更仍能检出。
    assert!(!mgr.check_config_changed(), "风暴过后不补触发");
    write_config(
        &path,
        &McpConfig {
            enabled: true,
            servers: vec![
                ServerConfig::new("srv-a", "cmd_a"),
                ServerConfig::new("srv-b", "cmd_b"),
            ],
            timeout: 30,
        },
    );
    assert!(mgr.check_config_changed());
    assert_eq!(mgr.list_servers().len(), 2);
}

#[test]
fn test_add_server_enables_mcp() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    let mut mgr = McpManager::new(path);

    // MCP starts disabled by default when no config file exists.
    assert!(!mgr.is_enabled());

    // Adding the first server auto-enables MCP.
    mgr.add_server(ServerConfig::new("first", "cmd")).unwrap();
    assert!(mgr.is_enabled());
}

#[test]
fn test_remove_last_server_keeps_enabled_flag() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    let mut mgr = McpManager::new(path);

    mgr.add_server(ServerConfig::new("only", "cmd")).unwrap();
    assert!(mgr.is_enabled());

    // Removing the last server should still report success; enabled flag
    // is not toggled back off by removal (matches Go behavior).
    let removed = mgr.remove_server("only").unwrap();
    assert!(removed);
    assert!(mgr.list_servers().is_empty());
}

#[test]
fn test_get_server_returns_command_and_args() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    let mut mgr = McpManager::new(path);
    mgr.add_server(
        ServerConfig::new("worker", "/usr/bin/node")
            .arg("index.js")
            .arg("--verbose"),
    )
    .unwrap();

    let srv = mgr.get_server("worker").expect("server should exist");
    assert_eq!(srv.command, "/usr/bin/node");
    assert_eq!(srv.args, vec!["index.js", "--verbose"]);
}

#[test]
fn test_find_new_servers_empty_prefix_matches_none() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    let mut mgr = McpManager::new(path);
    mgr.add_server(ServerConfig::new("alpha", "cmd")).unwrap();
    mgr.add_server(ServerConfig::new("beta", "cmd")).unwrap();

    // No registered prefixes → all servers are "new".
    let new_srvs = mgr.find_new_servers(&[]);
    assert_eq!(new_srvs.len(), 2);
}

#[test]
fn test_config_path_accessor_returns_bound_path() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    let mgr = McpManager::new(path.clone());
    assert_eq!(mgr.config_path(), &path);
}

#[test]
fn test_new_logs_and_recovers_from_corrupt_init_config() {
    // new() calls load_config internally; a corrupt initial file should be
    // swallowed (logged via warn) rather than panicking, leaving empty state.
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    std::fs::write(&path, "not json at all").unwrap();

    let mgr = McpManager::new(path);
    assert!(!mgr.is_enabled());
    assert!(mgr.list_servers().is_empty());
}

#[test]
fn test_default_timeout_value_is_30() {
    // The serde default for McpConfig.timeout is 30 when omitted.
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    // Write a config that omits the timeout field entirely.
    std::fs::write(&path, r#"{"enabled":true,"servers":[]}"#).unwrap();

    let mgr = McpManager::new(path);
    assert!(mgr.is_enabled());
    // Round-trip through save to confirm the default timeout serializes.
    mgr.save_config().unwrap();
    let raw = std::fs::read_to_string(mgr.config_path()).unwrap();
    assert!(raw.contains("\"timeout\": 30"));
}

// ===========================================================================
// 补测：discovery 三函数——discover_tools（成功/起不来/
// init 错误/超时 + 工具执行矩阵）、discover_server_metadata（stdio 成功+超时）、
// discover_server_metadata_http（wiremock 成功/超时/5xx）
// ===========================================================================

/// 完整假 MCP 服务器（newline-delimited JSON-RPC over stdio）。
/// tools/call 按 arguments 分支：fail → isError、img → image 内容、slow → 睡 10s。
const W4C_FAKE_MCP: &str = r#"
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    rid = req.get("id")
    if rid is None:
        continue
    m = req.get("method", "")
    if m == "initialize":
        result = {"protocolVersion": "2024-11-05", "capabilities": {}, "serverInfo": {"name": "fake", "version": "1.2.3"}}
    elif m == "tools/list":
        result = {"tools": [{"name": "echo", "description": "echo tool", "inputSchema": {"type": "object", "properties": {"text": {"type": ["string", "null"]}}}}]}
    elif m == "tools/call":
        args = req.get("params", {}).get("arguments", {})
        if args.get("fail"):
            sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": "boom"}], "isError": True}}) + "\n")
            sys.stdout.flush()
            continue
        if args.get("img"):
            # BUG-20261104-380：规范形态（base64 在 data 字段 + mimeType）——
            # 此前 fixture 用违例形态（text 塞载荷）迁就实现缺陷，恒产空占位。
            result = {"content": [{"type": "image", "data": "b64x", "mimeType": "image/png"}], "isError": False}
        elif args.get("slow"):
            import time
            time.sleep(10)
            result = {"content": [{"type": "text", "text": "late"}], "isError": False}
        else:
            result = {"content": [{"type": "text", "text": "called"}], "isError": False}
    elif m == "resources/list":
        result = {"resources": [{"uri": "file:///x", "name": "x"}]}
    elif m == "prompts/list":
        result = {"prompts": [{"name": "p1", "description": "pd"}]}
    else:
        result = {}
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": rid, "result": result}) + "\n")
    sys.stdout.flush()
"#;

fn w4c_have_python() -> bool {
    std::process::Command::new("python")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn w4c_fake_server_config(name: &str, timeout_secs: u64) -> ServerConfig {
    ServerConfig::new(name, "python")
        .arg("-c")
        .arg(W4C_FAKE_MCP)
        .timeout(timeout_secs)
}

#[tokio::test]
async fn test_w4c_discover_tools_success_and_execute_matrix() {
    if !w4c_have_python() {
        eprintln!("Skipping test: python not available");
        return;
    }
    let tmp = TempDir::new().unwrap();
    let mgr = McpManager::new(tmp.path().to_path_buf().join("config.mcp.json"));
    let cfg = w4c_fake_server_config("Fake Srv", 5);

    let tools = mgr.discover_tools(&cfg).await.unwrap();
    assert_eq!(tools.len(), 1);
    let def = tools[0].definition();
    // 配置名（非自报名 "fake"）用于前缀
    assert_eq!(def.name, "mcp_fake_srv_echo");
    assert!(def.description.contains("[MCP:Fake Srv]"));

    // 正常调用 → text
    let r = tools[0].execute(serde_json::json!({"text": "hi"})).await;
    assert!(!r.is_error);
    assert_eq!(r.content, "called");

    // image 内容分支（规范形态 data+mimeType → 诚实注记）
    let r = tools[0].execute(serde_json::json!({"img": true})).await;
    assert!(!r.is_error);
    assert!(
        r.content
            .contains("[Image: image/png, 4 bytes base64 (data not passed through)]"),
        "actual: {}",
        r.content
    );

    // 服务器侧 isError → "returned error"
    let r = tools[0].execute(serde_json::json!({"fail": true})).await;
    assert!(r.is_error);
    assert!(r.content.contains("returned error"));
    assert!(r.content.contains("boom"));
}

#[tokio::test]
async fn test_w4c_discover_tools_adapter_timeout() {
    if !w4c_have_python() {
        eprintln!("Skipping test: python not available");
        return;
    }
    let tmp = TempDir::new().unwrap();
    let mgr = McpManager::new(tmp.path().to_path_buf().join("config.mcp.json"));
    // timeout_secs=8 → adapter 8s 超时（slow 分支睡 10s，8 < 10 断言仍成立）。
    // 注意不能太小：initialize 里的 notifications/initialized 通知固定等 1s
    // 传输超时，外加 Python 子进程冷启动——workspace 并行全量负载下 3s 预算
    // 会被握手挤爆（discover 失败假红），给足余量。
    let cfg = w4c_fake_server_config("slow-srv", 8);
    let tools = mgr.discover_tools(&cfg).await.unwrap();
    let r = tools[0].execute(serde_json::json!({"slow": true})).await;
    assert!(r.is_error);
    assert!(r.content.contains("timed out after"));
}

#[tokio::test]
async fn test_w4c_discover_tools_spawn_failure() {
    let tmp = TempDir::new().unwrap();
    let mgr = McpManager::new(tmp.path().to_path_buf().join("config.mcp.json"));
    let cfg = ServerConfig::new("nope", "/absolutely/nonexistent/command/xyz");
    let err = match mgr.discover_tools(&cfg).await {
        Ok(_) => panic!("expected error"),
        Err(e) => e,
    };
    assert!(err.contains("nope"), "unexpected: {}", err);
    assert!(err.contains("initialization failed"), "unexpected: {}", err);
}

#[tokio::test]
async fn test_w4c_discover_tools_init_error_response() {
    if !w4c_have_python() {
        eprintln!("Skipping test: python not available");
        return;
    }
    let script = r#"
import sys, json
line = sys.stdin.readline()
req = json.loads(line)
sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": req.get("id"), "error": {"code": -32600, "message": "denied"}}) + "\n")
sys.stdout.flush()
import time
time.sleep(30)
"#;
    let tmp = TempDir::new().unwrap();
    let mgr = McpManager::new(tmp.path().to_path_buf().join("config.mcp.json"));
    let cfg = ServerConfig::new("err-srv", "python")
        .arg("-c")
        .arg(script)
        .timeout(5);
    let err = match mgr.discover_tools(&cfg).await {
        Ok(_) => panic!("expected error"),
        Err(e) => e,
    };
    assert!(err.contains("err-srv"), "unexpected: {}", err);
    assert!(err.contains("initialization failed"), "unexpected: {}", err);
    assert!(err.contains("denied"), "unexpected: {}", err);
}

#[tokio::test]
async fn test_w4c_discover_tools_init_timeout() {
    if !w4c_have_python() {
        eprintln!("Skipping test: python not available");
        return;
    }
    let script = r#"
import time
time.sleep(30)
"#;
    let tmp = TempDir::new().unwrap();
    let mgr = McpManager::new(tmp.path().to_path_buf().join("config.mcp.json"));
    let cfg = ServerConfig::new("hang-srv", "python")
        .arg("-c")
        .arg(script)
        .timeout(1);
    let err = match mgr.discover_tools(&cfg).await {
        Ok(_) => panic!("expected error"),
        Err(e) => e,
    };
    assert!(err.contains("hang-srv"), "unexpected: {}", err);
    assert!(
        err.contains("initialization timed out"),
        "unexpected: {}",
        err
    );
}

#[tokio::test]
async fn test_w4c_discover_server_metadata_success() {
    if !w4c_have_python() {
        eprintln!("Skipping test: python not available");
        return;
    }
    let result = discover_server_metadata(
        "python",
        vec!["-c".into(), W4C_FAKE_MCP.into()],
        vec![],
        5,
        None,
    )
    .await
    .expect("discovery should succeed");
    let info = result.server_info.expect("server_info");
    assert_eq!(info.name, "fake");
    assert_eq!(info.version, "1.2.3");
    assert_eq!(result.tools.len(), 1);
    assert_eq!(result.tools[0].name, "echo");
    assert_eq!(result.resources.len(), 1);
    assert_eq!(result.resources[0].name, "x");
    assert_eq!(result.prompts.len(), 1);
    assert_eq!(result.prompts[0].name, "p1");
}

#[tokio::test]
async fn test_w4c_discover_server_metadata_timeout_hint() {
    if !w4c_have_python() {
        eprintln!("Skipping test: python not available");
        return;
    }
    let script = "import time\ntime.sleep(30)\n";
    let err =
        match discover_server_metadata("python", vec!["-c".into(), script.into()], vec![], 1, None)
            .await
        {
            Ok(_) => panic!("expected error"),
            Err(e) => e,
        };
    assert!(err.contains("timed out after 1s"), "unexpected: {}", err);
    assert!(err.contains("parameter instead"), "unexpected: {}", err);
}

#[tokio::test]
async fn test_w4c_discover_server_metadata_http_success() {
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .and(body_partial_json(serde_json::json!({"method": "initialize"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "jsonrpc": "2.0", "id": 1,
            "result": {"protocolVersion": "2024-11-05", "capabilities": {}, "serverInfo": {"name": "httpfake", "version": "9.9"}}
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .and(body_partial_json(serde_json::json!({"method": "tools/list"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "jsonrpc": "2.0", "id": 2,
            "result": {"tools": [{"name": "ht", "description": "http tool", "inputSchema": {"type": "object"}}]}
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .and(body_partial_json(
            serde_json::json!({"method": "resources/list"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "jsonrpc": "2.0", "id": 3, "result": {"resources": [{"uri": "u://1", "name": "r1"}]}
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .and(body_partial_json(
            serde_json::json!({"method": "prompts/list"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "jsonrpc": "2.0", "id": 4, "result": {"prompts": [{"name": "pp", "description": "pd"}]}
        })))
        .mount(&server)
        .await;

    let url = format!("{}/mcp", server.uri());
    let result = discover_server_metadata_http(&url, 5).await.unwrap();
    assert_eq!(result.server_info.unwrap().name, "httpfake");
    assert_eq!(result.tools.len(), 1);
    assert_eq!(result.tools[0].name, "ht");
    assert_eq!(result.resources[0].name, "r1");
    assert_eq!(result.prompts[0].name, "pp");
}

#[tokio::test]
async fn test_w4c_discover_server_metadata_http_timeout() {
    use std::time::Duration;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"jsonrpc":"2.0","id":1,"result":{}}))
                .set_delay(Duration::from_secs(5)),
        )
        .mount(&server)
        .await;

    let url = format!("{}/mcp", server.uri());
    let err = match discover_server_metadata_http(&url, 1).await {
        Ok(_) => panic!("expected error"),
        Err(e) => e,
    };
    assert!(err.contains("timed out"), "unexpected: {}", err);
}

#[tokio::test]
async fn test_w4c_discover_server_metadata_http_error_status() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(500).set_body_string("backend down"))
        .mount(&server)
        .await;

    let url = format!("{}/mcp", server.uri());
    let err = match discover_server_metadata_http(&url, 5).await {
        Ok(_) => panic!("expected error"),
        Err(e) => e,
    };
    assert!(err.contains("initialization failed"), "unexpected: {}", err);
}

// ===========================================================================
// 补测：timeout_secs=0 的 30s 回退臂；initialize 成功后
// list_tools/list_resources/list_prompts 失败的 warn!/Vec::new() 回退臂
// （stdio + HTTP 两个变体）
// ===========================================================================

#[tokio::test]
async fn test_s1_discover_tools_zero_timeout_uses_default_fallback() {
    // timeout_secs=0 → the `else { 30 }` fallback arm. The command does not
    // exist, so initialize() fails immediately and we never actually wait.
    let tmp = TempDir::new().unwrap();
    let mgr = McpManager::new(tmp.path().to_path_buf().join("config.mcp.json"));
    let cfg = ServerConfig::new("zero-t-srv", "/absolutely/nonexistent/command/xyz").timeout(0);
    let err = match mgr.discover_tools(&cfg).await {
        Ok(_) => panic!("expected error"),
        Err(e) => e,
    };
    assert!(err.contains("zero-t-srv"), "unexpected: {}", err);
    assert!(err.contains("initialization failed"), "unexpected: {}", err);
}

fn s1_sink_subscriber() -> impl tracing::Subscriber + Send + Sync + 'static {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(std::io::sink)
        .finish()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_s1_discover_server_metadata_list_failures_after_init() {
    if !w4c_have_python() {
        eprintln!("Skipping test: python not available");
        return;
    }
    // Answers initialize correctly, then exits: every subsequent list_*
    // request hits EOF and must fall back to an empty vec (warn! arm) while
    // discovery itself still succeeds.
    let script = r#"
import sys, json
line = sys.stdin.readline()
req = json.loads(line)
sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": req.get("id"), "result": {"protocolVersion": "2024-11-05", "capabilities": {}, "serverInfo": {"name": "die-after-init", "version": "0.0.1"}}}) + "\n")
sys.stdout.flush()
sys.exit(0)
"#;
    let handle = tokio::runtime::Handle::current();
    let result = tokio::task::block_in_place(|| {
        tracing::subscriber::with_default(s1_sink_subscriber(), || {
            handle.block_on(discover_server_metadata(
                "python",
                vec!["-c".into(), script.into()],
                vec![],
                5,
                None,
            ))
        })
    })
    .expect("discovery must still succeed (lists are best-effort)");

    let info = result.server_info.expect("server_info");
    assert_eq!(info.name, "die-after-init");
    assert!(result.tools.is_empty());
    assert!(result.resources.is_empty());
    assert!(result.prompts.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_s1_discover_server_metadata_http_list_failures() {
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    // Mount order matters: initialize first, then per-method 500s, then a
    // catch-all 202 (for the fire-and-forget notifications/initialized POST).
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .and(body_partial_json(
            serde_json::json!({"method": "initialize"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "result": {
                "protocolVersion": "2024-11-05", "capabilities": {},
                "serverInfo": {"name": "httpflaky", "version": "9.9.9"}
            }
        })))
        .mount(&server)
        .await;
    for m in ["tools/list", "resources/list", "prompts/list"] {
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .and(body_partial_json(serde_json::json!({"method": m})))
            .respond_with(ResponseTemplate::new(500).set_body_string("backend down"))
            .mount(&server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(202))
        .mount(&server)
        .await;

    let url = format!("{}/mcp", server.uri());
    let handle = tokio::runtime::Handle::current();
    let result = tokio::task::block_in_place(|| {
        tracing::subscriber::with_default(s1_sink_subscriber(), || {
            handle.block_on(discover_server_metadata_http(&url, 5))
        })
    })
    .expect("HTTP discovery must still succeed (lists are best-effort)");

    let info = result.server_info.expect("server_info");
    assert_eq!(info.name, "httpflaky");
    assert!(result.tools.is_empty());
    assert!(result.resources.is_empty());
    assert!(result.prompts.is_empty());
}

// ---------------------------------------------------------------------------
// coverage batch: save_config parent() == None arm (line 93).
// ---------------------------------------------------------------------------

#[test]
#[cfg(windows)]
fn test_s1_save_config_root_drive_parent_none() {
    // "c:\" 的 parent() == None → 跳过建目录分支（行 90 的 else 臂，闭括号
    // 计数落在行 93）；随后 tmp 路径仍为 "c:\"（with_extension 对无 file_name
    // 的路径原样返回）→ fs::write 失败 → "Failed to write MCP config"。
    let mgr = McpManager::new(PathBuf::from("c:\\"));
    let err = mgr.save_config().unwrap_err();
    assert!(
        err.starts_with("Failed to write MCP config"),
        "unexpected error: {err}"
    );
}

// ---------------------------------------------------------------------------
// discover --header 到线 e2e（补锁：此前 43 测试零
// header 覆盖——传递链断裂会静默变成裸探测，「探测能通、安装后 401」
// 断层复活而无测试报警）
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_discover_http_with_headers_sends_auth_header() {
    // 咬合锁：mock 只接受带正确 Authorization 头的 initialize 请求且
    // .expect(1)——header 不发/发错则请求不匹配，验证期即红。
    let server = wiremock::MockServer::start().await;
    let init_ok = wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
        "jsonrpc": "2.0", "id": 1,
        "result": {"protocolVersion": "2024-11-05", "capabilities": {"tools": {}},
                    "serverInfo": {"name": "hdr-fake", "version": "0.1.0"}}
    }));
    // 收窄到 initialize：5 个外发请求（init/notify/tools/resources/prompts）
    // 都带同一认证头，不限 method 会超额命中 expect(1)。
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::header(
            "authorization",
            "Bearer test-token-123",
        ))
        .and(wiremock::matchers::body_string_contains(
            "\"method\":\"initialize\"",
        ))
        .respond_with(init_ok)
        .expect(1)
        .mount(&server)
        .await;

    let result = match discover_server_metadata_http_with_headers(
        &server.uri(),
        vec!["Authorization: Bearer test-token-123".to_string()],
        5,
    )
    .await
    {
        Ok(r) => r,
        Err(e) => panic!("authenticated discovery must succeed: {e}"),
    };

    assert_eq!(
        result.server_info.as_ref().map(|i| i.name.as_str()),
        Some("hdr-fake")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_discover_http_without_matching_header_fails() {
    // 反向臂：服务端要求认证而客户端裸探测 → initialize 失败（诚实报错，
    // 不是「探测成功、安装后 401」的静默断层）。
    let server = wiremock::MockServer::start().await;
    let unauthorized = wiremock::ResponseTemplate::new(401).set_body_string("unauthorized");
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(unauthorized)
        .expect(1)
        .mount(&server)
        .await;

    let err = match discover_server_metadata_http_with_headers(&server.uri(), vec![], 5).await {
        Ok(_) => panic!("bare probe against auth server must fail"),
        Err(e) => e,
    };
    assert!(
        err.contains("initialization failed"),
        "error must surface initialize failure: {err}"
    );
    assert!(
        err.contains("401"),
        "HTTP status must be visible in the error chain: {err}"
    );
}

// --- 缺陷 17：前缀碰撞加载面 warn（可观测，不拒载）-----------

#[test]
fn r17_load_config_with_colliding_names_succeeds_intact() {
    // pet.v2 / pet-v2 同前缀：load_config 走 warn 臂但名单完整保留
    // （碰撞是可观测问题，不升级为拒载——配置本身合法）。
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    let mut config = McpConfig::default();
    config.enabled = true;
    config.servers.push(ServerConfig::new("pet.v2", "python"));
    config.servers.push(ServerConfig::new("pet-v2", "python"));
    write_config(&path, &config);

    let mgr = McpManager::new(path);
    assert_eq!(mgr.list_servers().len(), 2, "warn 不删条目");
    assert!(mgr.get_server("pet.v2").is_some());
    assert!(mgr.get_server("pet-v2").is_some());
    // 检测真相源确实判撞（与 warn 臂同一 helper）
    let groups = crate::adapter::sanitize_prefix_collisions(
        mgr.list_servers().iter().map(|s| s.name.as_str()),
    );
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].0, "mcp_pet_v2_");
}

// ---：save_config 原子写收编回归锁 --------------------
// 旧实现手搓 config.mcp.mcp.tmp + rename（无 sync/cleanup），与同文件
// web 写路径（nemesis_config::save_mcp_config → write_file_atomic）漂移；
// 收编后两条纪律必须同时成立：无.tmp 残留 + 盘上可被权威读侧读回。

#[test]
fn r47_save_config_atomic_no_tmp_residue_and_round_trips() {
    let tmp = TempDir::new().unwrap();
    let path = make_config_path(&tmp);
    let mut config = McpConfig::default();
    config.enabled = true;
    config.timeout = 42;
    config.servers.push(ServerConfig::new("atomic-srv", "node"));
    let mut mgr = McpManager::new(path.clone());
    mgr.config = config.clone();

    mgr.save_config().expect("save_config must succeed");

    // 纪律一：目录里只有目标文件本身，任何.tmp 形态残留都不允许
    // （旧手搓路径失败时留下 config.mcp.mcp.tmp；write_file_atomic 失败即清理）。
    let entries: Vec<String> = std::fs::read_dir(tmp.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        entries.len(),
        1,
        "exactly the target file expected: {entries:?}"
    );
    assert!(entries[0].ends_with("config.mcp.json"), "got: {entries:?}");

    // 纪律二：盘上产物与 nemesis_config 权威读侧互认（同一真相源家族）。
    let reloaded = nemesis_config::load_mcp_config(&path).expect("reload");
    assert!(reloaded.enabled);
    assert_eq!(reloaded.timeout, 42);
    assert_eq!(reloaded.servers.len(), 1);
    assert_eq!(reloaded.servers[0].name, "atomic-srv");
    assert_eq!(reloaded, config, "round-trip must be lossless");
}

// ---------------------------------------------------------------------------
// 回归锁：one-shot 探测的内层逐请求超时必须跟随外层预算
// （+1s 让位宽限）。此前两处 one-shot（stdio / HTTP）走裸 McpClient::new()，
// 内层硬编码 30s——调用方传 timeout>30 放宽预算被内层静默截断（外层形同
// 虚设，报错形态是内层 -3 timeout）。只修了
// from_server_config 注册路径，本位点同族漏配。红证（CLI 实跑）：31s 慢
// server + --timeout 35 → 修复前 32s 失败于内层；修复后 ~31s 成功。
// 行为级区分度需 >30s 墙钟（不可入 CI），接线咬合以纯函数断言钉死：
// 两处 one-shot 构造点消费 one_shot_request_timeout_ms（编译器强制存在），
// 推导值与 from_server_config_with_profile 的「外层+1s」纪律同源。
// ---------------------------------------------------------------------------

#[test]
fn r336_one_shot_budget_defaults_to_15s_on_zero() {
    assert_eq!(super::one_shot_budget(0).as_secs(), 15);
    assert_eq!(super::one_shot_budget(15).as_secs(), 15);
    assert_eq!(super::one_shot_budget(35).as_secs(), 35);
}

#[test]
fn r336_one_shot_inner_timeout_follows_outer_budget_plus_grace() {
    // 缺省/零 → 外层 15s → 内层 16s
    assert_eq!(super::one_shot_request_timeout_ms(0), 16_000);
    assert_eq!(super::one_shot_request_timeout_ms(15), 16_000);
    // 临界：外层 30s（旧硬编码值）→ 内层 31s（恒大于外层，不再平齐）
    assert_eq!(super::one_shot_request_timeout_ms(30), 31_000);
    // 缺陷显形区间：外层 >30s → 内层跟随，不再被旧 30s 硬编码截断
    assert_eq!(super::one_shot_request_timeout_ms(35), 36_000);
    assert_eq!(super::one_shot_request_timeout_ms(120), 121_000);
}

// ---------------------------------------------------------------------------
// BUG-20261117-070：one-shot 换算同族裸 `+ 1_000`——巨值 timeout_secs 下
// debug panic / release 回绕 0。saturating 修复后饱和，常规值精确不变。
// ---------------------------------------------------------------------------

#[test]
fn bug070_one_shot_request_timeout_saturates_not_wraps() {
    assert_eq!(one_shot_request_timeout_ms(u64::MAX), u64::MAX);
    // 常规值不受影响（毫秒换算 + 1s 让位宽限仍精确）。
    assert_eq!(one_shot_request_timeout_ms(30), 31_000);
}

// ---------------------------------------------------------------------------
// BUG-20261123-037：working_dir 槽位（gateway 装配注入 workspace 根，
// discover_tools 构造 stdio transport 时消费）。缺省 None = 旧行为；
// setter/getter roundtrip。
// ---------------------------------------------------------------------------

#[test]
fn test_manager_working_dir_slot_roundtrip() {
    let mut mgr = McpManager::new(std::path::PathBuf::from("nonexistent-config.mcp.json"));
    assert!(mgr.working_dir().is_none(), "缺省必须 None（旧行为）");
    let anchor = std::path::PathBuf::from("some/workspace/root");
    mgr.set_working_dir(Some(anchor.clone()));
    assert_eq!(mgr.working_dir(), Some(anchor.as_path()));
    mgr.set_working_dir(None);
    assert!(mgr.working_dir().is_none());
}

// ===========================================================================
// B63/A4：manager 注入面——elicitation handler / 任务日志槽 + tasks opt-in
// 挂载 e2e（真子进程 fake server；python 缺席诚实 SKIP 同 w4c 纪律）
// ===========================================================================

/// elicitation handler 测试桩（可观测面用，恒 decline）。
struct SlotProbeElicit;

#[async_trait::async_trait]
impl ElicitationHandler for SlotProbeElicit {
    async fn elicit(
        &self,
        _request: crate::client::ElicitRequestView,
    ) -> crate::client::ElicitOutcome {
        crate::client::ElicitOutcome::Decline
    }
}

#[test]
fn m63_manager_elicitation_and_journal_slots_roundtrip() {
    let mut mgr = McpManager::new(std::path::PathBuf::from("nonexistent-config.mcp.json"));
    assert!(mgr.elicitation_handler().is_none(), "缺省必须 None");
    assert!(mgr.task_journal_root().is_none(), "缺省必须 None（旧行为）");
    mgr.set_elicitation_handler(Some(Arc::new(SlotProbeElicit)));
    assert!(mgr.elicitation_handler().is_some());
    let root = std::path::PathBuf::from("some/workspace/logs/mcp_tasks");
    mgr.set_task_journal_root(Some(root.clone()));
    assert_eq!(mgr.task_journal_root(), Some(root.as_path()));
    mgr.set_elicitation_handler(None);
    mgr.set_task_journal_root(None);
    assert!(mgr.elicitation_handler().is_none());
    assert!(mgr.task_journal_root().is_none());
}

/// 完整 fake MCP Tasks server（协议 2025-11-25 + tasks 能力；工具
/// `run` execution.taskSupport=required）。tools/call 带 `task` 增强才建
/// 任务（t-1：working → 第二次 tasks/get 起 completed → tasks/result
/// 回 "task done"）；不带 `task` 回普通 content（no-optin 断言面）。
const M63_FAKE_TASKS_MCP: &str = r#"
import sys, json
POLLS = {"n": 0}
def send(rid, result):
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": rid, "result": result}) + "\n")
    sys.stdout.flush()
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    rid = req.get("id")
    if rid is None:
        continue
    m = req.get("method", "")
    if m == "initialize":
        send(rid, {"protocolVersion": "2025-11-25", "capabilities": {"tasks": {"list": {}, "cancel": {}, "requests": {"tools": {"call": {}}}}}, "serverInfo": {"name": "faket", "version": "1"}})
    elif m == "tools/list":
        send(rid, {"tools": [{"name": "run", "description": "run tool", "inputSchema": {"type": "object", "properties": {}}, "execution": {"taskSupport": "required"}}]})
    elif m == "tools/call":
        params = req.get("params", {})
        if "task" in params:
            send(rid, {"task": {"taskId": "t-1", "status": "working", "createdAt": "2025-01-01T00:00:00Z", "lastUpdatedAt": "2025-01-01T00:00:00Z", "ttl": 3600000}})
        else:
            send(rid, {"content": [{"type": "text", "text": "plain"}], "isError": False})
    elif m == "tasks/get":
        POLLS["n"] += 1
        if POLLS["n"] < 2:
            send(rid, {"taskId": "t-1", "status": "working", "createdAt": "2025-01-01T00:00:00Z", "lastUpdatedAt": "2025-01-01T00:00:00Z", "ttl": 3600000})
        else:
            send(rid, {"taskId": "t-1", "status": "completed", "createdAt": "2025-01-01T00:00:00Z", "lastUpdatedAt": "2025-01-01T00:00:00Z", "ttl": 3600000})
    elif m == "tasks/result":
        send(rid, {"content": [{"type": "text", "text": "task done"}], "isError": False})
    elif m == "tasks/cancel":
        send(rid, {"taskId": "t-1", "status": "cancelled", "createdAt": "2025-01-01T00:00:00Z", "lastUpdatedAt": "2025-01-01T00:00:00Z", "ttl": 3600000})
    else:
        send(rid, {})
"#;

/// resume sweep 用 fake server：任何 taskId 第一次 tasks/get 即 completed，
/// tasks/result 回 "resumed done"。
const M63_FAKE_RESUME_MCP: &str = r#"
import sys, json
def send(rid, result):
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": rid, "result": result}) + "\n")
    sys.stdout.flush()
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    rid = req.get("id")
    if rid is None:
        continue
    m = req.get("method", "")
    if m == "initialize":
        send(rid, {"protocolVersion": "2025-11-25", "capabilities": {"tasks": {"list": {}, "cancel": {}, "requests": {"tools": {"call": {}}}}}, "serverInfo": {"name": "faker", "version": "1"}})
    elif m == "tools/list":
        send(rid, {"tools": [{"name": "run", "description": "run tool", "inputSchema": {"type": "object", "properties": {}}, "execution": {"taskSupport": "required"}}]})
    elif m == "tools/call":
        send(rid, {"task": {"taskId": "t-x", "status": "working", "createdAt": "2025-01-01T00:00:00Z", "lastUpdatedAt": "2025-01-01T00:00:00Z", "ttl": 3600000}})
    elif m == "tasks/get":
        tid = req.get("params", {}).get("taskId", "t-9")
        send(rid, {"taskId": tid, "status": "completed", "createdAt": "2025-01-01T00:00:00Z", "lastUpdatedAt": "2025-01-01T00:00:00Z", "ttl": 3600000})
    elif m == "tasks/result":
        send(rid, {"content": [{"type": "text", "text": "resumed done"}], "isError": False})
    elif m == "tasks/cancel":
        tid = req.get("params", {}).get("taskId", "t-9")
        send(rid, {"taskId": tid, "status": "cancelled", "createdAt": "2025-01-01T00:00:00Z", "lastUpdatedAt": "2025-01-01T00:00:00Z", "ttl": 3600000})
    else:
        send(rid, {})
"#;

#[tokio::test]
async fn m63_tasks_optin_mount_polls_to_completion_and_journals() {
    if !w4c_have_python() {
        eprintln!("Skipping test: python not available");
        return;
    }
    let tmp = TempDir::new().unwrap();
    let journal_root = tmp.path().join("logs").join("mcp_tasks");
    let mut mgr = McpManager::new(tmp.path().join("config.mcp.json"));
    mgr.set_task_journal_root(Some(journal_root.clone()));
    let cfg = ServerConfig::new("task-srv", "python")
        .arg("-c")
        .arg(M63_FAKE_TASKS_MCP)
        .timeout(10)
        .tasks(true);

    let tools = mgr.discover_tools(&cfg).await.unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].definition().name, "mcp_task_srv_run");

    // 带任务面执行：task 增强 → tasks/get 轮询（默认 1s 间隔，两轮）→
    // tasks/result 取终局 → 工具结果 = "task done"。
    let r = tools[0].execute(serde_json::json!({})).await;
    assert!(!r.is_error, "content: {}", r.content);
    assert!(r.content.contains("task done"), "content: {}", r.content);

    // 任务日志：created 先于首次轮询 + 终态 completed 落盘（同一文件）。
    let path = journal_root.join("task-srv.jsonl");
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(raw.contains("\"kind\":\"created\""), "raw: {raw}");
    assert!(raw.contains("\"task_id\":\"t-1\""), "raw: {raw}");
    assert!(raw.contains("\"kind\":\"terminal\""), "raw: {raw}");
    assert!(raw.contains("\"status\":\"completed\""), "raw: {raw}");
}

#[tokio::test]
async fn m63_no_optin_mount_sends_plain_call_and_writes_no_journal() {
    if !w4c_have_python() {
        eprintln!("Skipping test: python not available");
        return;
    }
    let tmp = TempDir::new().unwrap();
    let journal_root = tmp.path().join("logs").join("mcp_tasks");
    let mut mgr = McpManager::new(tmp.path().join("config.mcp.json"));
    // 根槽在场但 server 条目未 opt-in（tasks 缺省 false）→ client 无任务面，
    // tools/call 不带 task 增强，也不落任务日志（普通 MCP 零变化）。
    mgr.set_task_journal_root(Some(journal_root.clone()));
    let cfg = ServerConfig::new("task-srv", "python")
        .arg("-c")
        .arg(M63_FAKE_TASKS_MCP)
        .timeout(10);

    let tools = mgr.discover_tools(&cfg).await.unwrap();
    assert_eq!(tools.len(), 1);
    let r = tools[0].execute(serde_json::json!({})).await;
    assert!(!r.is_error, "content: {}", r.content);
    assert!(r.content.contains("plain"), "content: {}", r.content);
    assert!(
        !journal_root.join("task-srv.jsonl").exists(),
        "未 opt-in 不得落任务日志"
    );
}

#[tokio::test]
async fn m63_resume_sweep_resolves_seeded_pending_entry() {
    if !w4c_have_python() {
        eprintln!("Skipping test: python not available");
        return;
    }
    let tmp = TempDir::new().unwrap();
    let journal_root = tmp.path().join("logs").join("mcp_tasks");
    std::fs::create_dir_all(&journal_root).unwrap();
    // 种一条 pending（模拟上一代进程崩溃时未收尾的任务句柄；时间戳取
    // 现在 = 在 7 天年龄线内，不得被过期回收臂取消）。
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    std::fs::write(
        journal_root.join("task-srv.jsonl"),
        format!(
            "{{\"kind\":\"created\",\"task_id\":\"t-9\",\"server\":\"task-srv\",\"tool\":\"run\",\"created_at_ms\":{now_ms}}}\n"
        ),
    )
    .unwrap();

    let mut mgr = McpManager::new(tmp.path().join("config.mcp.json"));
    mgr.set_task_journal_root(Some(journal_root.clone()));
    let cfg = ServerConfig::new("task-srv", "python")
        .arg("-c")
        .arg(M63_FAKE_RESUME_MCP)
        .timeout(10)
        .tasks(true);
    let tools = mgr.discover_tools(&cfg).await.unwrap();
    assert_eq!(tools.len(), 1, "挂载成功（sweep 在其后台分离运行）");

    // sweep 是分离任务：轮询日志文件直到 t-9 落终态 completed（上限 ~12s；
    // 首次挂载含 python 冷启动 + 握手 + tools/list）。
    let path = journal_root.join("task-srv.jsonl");
    let mut resolved = false;
    let mut tail = String::new();
    for _ in 0..60 {
        if let Ok(raw) = std::fs::read_to_string(&path) {
            tail = raw;
            if tail.contains("\"task_id\":\"t-9\"") && tail.contains("\"status\":\"completed\"") {
                resolved = true;
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert!(resolved, "sweep 未在预算内落终态; journal: {tail}");
}

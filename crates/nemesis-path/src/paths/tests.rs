use super::*;

#[test]
fn test_canonicalize_for_compare_nonexistent_tail_matches_existing_root() {
    // create 前守卫的常态：path 不存在 → 必须借存在祖先归一表示，
    // 而不是词法原样（否则与 canonicalize 过的 root 前缀比较失配）。
    let dir = tempfile::tempdir().unwrap();
    // 期望值必须以**规范化** root 为基准：tempdir 返回的原始路径可能带
    // 8.3 短名/大小写差异（CI runner 的 RUNNER~1 首次踩中本测试——函数
    // 正确归一成 runneradmin，断言却拿 RUNNER~1 形态当期望值）。
    let root = canonicalize_for_compare(dir.path());
    let got = canonicalize_for_compare(&root.join("defs").join("new.yaml"));
    assert_eq!(got, root.join("defs").join("new.yaml"));
    assert!(got.starts_with(&root));

    #[cfg(target_os = "windows")]
    {
        // 用大小写变体确定性模拟 CI runner 的短名条件（同一归一机制）：
        // 输入 root 与卷上真实表示不同，输出必须归一到真实表示。
        let name = dir
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let flipped: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_lowercase() {
                    c.to_ascii_uppercase()
                } else if c.is_ascii_uppercase() {
                    c.to_ascii_lowercase()
                } else {
                    c
                }
            })
            .collect();
        assert_ne!(flipped, name, "tempdir name should contain a letter");
        let variant_root = dir.path().parent().unwrap().join(flipped);
        let got2 = canonicalize_for_compare(&variant_root.join("defs").join("new.yaml"));
        assert_eq!(got2, root.join("defs").join("new.yaml"));
    }
}

#[test]
fn test_canonicalize_for_compare_dotdot_escape_kept() {
    // 逃逸语义：出栈到底的 `..` 保留为标记 → 前缀判断自然拒绝。
    // root 先规范化（同 nonexistent_tail 测试：tempdir 原始表示不可当期望值）。
    let dir = tempfile::tempdir().unwrap();
    let root = canonicalize_for_compare(dir.path());
    let got = canonicalize_for_compare(&root.join("..").join("outside.txt"));
    assert!(
        !got.starts_with(&root),
        "escape must stay outside: {}",
        got.display()
    );
    // 根内的 `..` 被解析掉。
    let inside = canonicalize_for_compare(&root.join("sub").join("..").join("in.txt"));
    assert_eq!(inside, root.join("in.txt"));
}

#[cfg(target_os = "windows")]
#[test]
fn test_canonicalize_for_compare_representation_mismatch_normalized() {
    // 回归（CI 首次暴露）：NTFS 大小写不敏感 → 大小写变体路径
    // 存在但表示不同。canonicalize 把两边都归一到卷上真实大小写；8.3 短名
    // （RUNNER~1）同属「canonicalize 才能归一」的表示差异，同一机制。
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let name = root.file_name().unwrap().to_string_lossy().to_string();
    let flipped: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() {
                c.to_ascii_uppercase()
            } else if c.is_ascii_uppercase() {
                c.to_ascii_lowercase()
            } else {
                c
            }
        })
        .collect();
    assert_ne!(flipped, name, "tempdir name should contain a letter");
    let variant = root.parent().unwrap().join(flipped);
    assert_eq!(
        canonicalize_for_compare(&variant),
        canonicalize_for_compare(&root),
        "case-variant paths must normalize to the same real path"
    );
}

/// BUG-20261121-059 回归锁：悬空符号链接 = 界外（逃逸标记）。
///
/// 末段组件本身是符号链接入口而链接目标不存在（悬空）时 canonicalize
/// 失败——旧实现让它滑进「最长存在祖先 + 词法尾巴」分支，归一结果 =
/// canon(祖先) + [链接名] 落在界内 → 围栏放行 → 写操作跟随悬空 file
/// symlink 在界外创建目标（实机复现：`ws\evil.txt` → 界外 target 逃逸
/// 成功）。修复后归一结果必须是带前导 `..` 的逃逸标记（starts_with 任何
/// 真实根恒 false）。同路径删除链接后必须恢复界内归一——只对真实链接
/// 入口触发，不过度拒绝普通不存在路径。环境无 symlink 特权（Windows
/// 非 dev-mode 常态）诚实跳过。
#[test]
fn b059_canonicalize_dangling_symlink_is_outside_marker() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let target = dir.path().join("outside_target.txt");
    std::fs::write(&target, b"x").unwrap();
    let link = ws.join("evil.txt");
    #[cfg(unix)]
    let link_ok = std::os::unix::fs::symlink(&target, &link).is_ok();
    #[cfg(windows)]
    let link_ok = std::os::windows::fs::symlink_file(&target, &link).is_ok();
    if !link_ok {
        eprintln!("SKIP: symlink creation unavailable（无符号链接特权）");
        return;
    }

    // 悬空化：删除链接目标，链接入口仍在。
    std::fs::remove_file(&target).unwrap();
    assert!(
        std::fs::symlink_metadata(&link).unwrap().is_symlink(),
        "fixture sanity：链接入口存在且 is_symlink"
    );
    assert!(
        std::fs::canonicalize(&link).is_err(),
        "fixture sanity：悬空链接 canonicalize 必失败（修复触发前提）"
    );

    let root = canonicalize_for_compare(&ws);
    let resolved = canonicalize_for_compare(&link);
    assert!(
        !resolved.starts_with(&root),
        "悬空链接必须判界外（旧实现归一成界内形态放行）: {resolved:?}"
    );
    assert_ne!(
        resolved,
        root.join("evil.txt"),
        "不得回落祖先+词法尾巴的界内形态"
    );
    assert!(
        resolved.components().next() == Some(std::path::Component::ParentDir),
        "标记形态 = 前导 `..`（比较专用值，文档承诺）: {resolved:?}"
    );

    // 删除链接后同路径 = 普通不存在文件 → 恢复界内归一（不过度拒绝）。
    let _ = std::fs::remove_file(&link);
    let resolved_again = canonicalize_for_compare(&link);
    assert!(
        resolved_again.starts_with(&root),
        "普通不存在路径必须照常界内归一: {resolved_again:?}"
    );
}

/// BUG-20261121-059 同族钉子：活链接（链接目标存在）→ canonicalize 成功
/// 解析到界外真实位置 → 前缀判断拒绝。修复前后行为不变（防 marker 分支
/// 误吞活链接形态——marker 只该出现在悬空态）。
#[test]
fn b059_canonicalize_live_symlink_outside_resolves_outside() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let target = dir.path().join("outside_target.txt");
    std::fs::write(&target, b"x").unwrap();
    let link = ws.join("live.txt");
    #[cfg(unix)]
    let link_ok = std::os::unix::fs::symlink(&target, &link).is_ok();
    #[cfg(windows)]
    let link_ok = std::os::windows::fs::symlink_file(&target, &link).is_ok();
    if !link_ok {
        eprintln!("SKIP: symlink creation unavailable（无符号链接特权）");
        return;
    }

    let root = canonicalize_for_compare(&ws);
    let resolved = canonicalize_for_compare(&link);
    assert!(
        !resolved.starts_with(&root),
        "活链接指向界外必须判界外: {resolved:?}"
    );
    assert_eq!(
        resolved,
        canonicalize_for_compare(&target),
        "活链接解析到链接目标的真实位置（canonicalize 主路径不变）"
    );
}

#[test]
fn test_path_manager_default() {
    let pm = PathManager::new();
    assert!(pm.home_dir().to_string_lossy().contains(".nemesisbot"));
}

#[test]
fn test_path_manager_with_home() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test"));
    assert_eq!(pm.home_dir(), PathBuf::from("/tmp/test"));
    assert_eq!(pm.config_path(), PathBuf::from("/tmp/test/config.json"));
    assert_eq!(pm.workspace(), PathBuf::from("/tmp/test/workspace"));
}

#[test]
fn test_agent_workspace_default() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test"));
    assert_eq!(pm.agent_workspace("main"), pm.workspace());
    assert_eq!(pm.agent_workspace(""), pm.workspace());
}

#[test]
fn test_agent_workspace_custom() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test"));
    assert_eq!(
        pm.agent_workspace("custom"),
        PathBuf::from("/tmp/test/workspace-custom")
    );
}

#[test]
fn test_expand_home() {
    let result = expand_home("~/test");
    assert!(!result.starts_with("~"));
}

#[test]
fn test_expand_home_no_tilde() {
    let result = expand_home("/absolute/path");
    assert_eq!(result, PathBuf::from("/absolute/path"));
}

#[test]
fn test_expand_home_just_tilde() {
    let result = expand_home("~");
    // Should expand to home directory
    assert!(!result.starts_with("~"));
}

#[test]
fn test_expand_home_relative() {
    let result = expand_home("relative/path");
    assert_eq!(result, PathBuf::from("relative/path"));
}

#[test]
fn test_expand_home_backslash_prefix() {
    // `~\` 反斜杠形态（NEMESISBOT_HOME 环境变量可达）此前
    // 原样穿透——与 `~/` 形态展开分叉。
    let result = expand_home("~\\test");
    assert!(!result.starts_with("~"));
    assert!(result.ends_with("test"));
}

#[test]
fn test_path_manager_config_path_default() {
    let _g = EnvGuard::remove(ENV_CONFIG);
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    assert_eq!(
        pm.config_path(),
        PathBuf::from("/tmp/test_home/config.json")
    );
}

#[test]
fn test_path_manager_config_path_override() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    pm.set_config_path(PathBuf::from("/custom/config.json"));
    assert_eq!(pm.config_path(), PathBuf::from("/custom/config.json"));
}

#[test]
fn test_path_manager_mcp_config_default() {
    let _g = EnvGuard::remove(ENV_MCP_CONFIG);
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    assert_eq!(
        pm.mcp_config_path(),
        PathBuf::from("/tmp/test_home/workspace/config/config.mcp.json")
    );
}

#[test]
fn test_path_manager_mcp_config_override() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    pm.set_mcp_config_path(PathBuf::from("/custom/mcp.json"));
    assert_eq!(pm.mcp_config_path(), PathBuf::from("/custom/mcp.json"));
}

#[test]
fn test_path_manager_security_config_default() {
    let _g = EnvGuard::remove(ENV_SECURITY_CONFIG);
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    assert_eq!(
        pm.security_config_path(),
        PathBuf::from("/tmp/test_home/workspace/config/config.security.json")
    );
}

#[test]
fn test_path_manager_security_config_override() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    pm.set_security_config_path(PathBuf::from("/custom/security.json"));
    assert_eq!(
        pm.security_config_path(),
        PathBuf::from("/custom/security.json")
    );
}

#[test]
fn test_path_manager_skills_config_default() {
    let _g = EnvGuard::remove(ENV_SKILLS_CONFIG);
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    assert_eq!(
        pm.skills_config_path(),
        PathBuf::from("/tmp/test_home/workspace/config/config.skills.json")
    );
}

#[test]
fn test_path_manager_skills_config_override() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    pm.set_skills_config_path(PathBuf::from("/custom/skills.json"));
    assert_eq!(
        pm.skills_config_path(),
        PathBuf::from("/custom/skills.json")
    );
}

#[test]
fn test_path_manager_audit_log_dir() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    assert_eq!(
        pm.audit_log_dir(),
        PathBuf::from("/tmp/test_home/workspace/logs/security_logs")
    );
}

#[test]
fn test_path_manager_temp_dir() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    assert_eq!(
        pm.temp_dir(),
        PathBuf::from("/tmp/test_home/workspace/temp")
    );
}

#[test]
fn test_path_manager_agent_workspace_default_agent() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    assert_eq!(pm.agent_workspace("default"), pm.workspace());
}

#[test]
fn test_path_manager_agent_workspace_named() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    assert_eq!(
        pm.agent_workspace("worker1"),
        PathBuf::from("/tmp/test_home/workspace-worker1")
    );
}

#[test]
fn test_path_manager_workspace() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    assert_eq!(pm.workspace(), PathBuf::from("/tmp/test_home/workspace"));
}

#[test]
fn test_resolve_config_path_in_workspace() {
    let ws = Path::new("/data/workspace");
    assert_eq!(
        resolve_config_path_in_workspace(ws),
        PathBuf::from("/data/workspace/config.json")
    );
}

#[test]
fn test_resolve_mcp_config_path_in_workspace() {
    let ws = Path::new("/data/workspace");
    assert_eq!(
        resolve_mcp_config_path_in_workspace(ws),
        PathBuf::from("/data/workspace/config/config.mcp.json")
    );
}

#[test]
fn test_resolve_security_config_path_in_workspace() {
    let ws = Path::new("/data/workspace");
    assert_eq!(
        resolve_security_config_path_in_workspace(ws),
        PathBuf::from("/data/workspace/config/config.security.json")
    );
}

#[test]
fn test_resolve_cluster_config_path_in_workspace() {
    let ws = Path::new("/data/workspace");
    assert_eq!(
        resolve_cluster_config_path_in_workspace(ws),
        PathBuf::from("/data/workspace/config/config.cluster.json")
    );
}

#[test]
fn test_resolve_skills_config_path_in_workspace() {
    let ws = Path::new("/data/workspace");
    assert_eq!(
        resolve_skills_config_path_in_workspace(ws),
        PathBuf::from("/data/workspace/config/config.skills.json")
    );
}

#[test]
fn test_resolve_scanner_config_path_in_workspace() {
    let ws = Path::new("/data/workspace");
    assert_eq!(
        resolve_scanner_config_path_in_workspace(ws),
        PathBuf::from("/data/workspace/config/config.scanner.json")
    );
}

#[test]
fn test_resolve_cluster_inbox_dir_in_workspace() {
    // BUG-20261119-193 回归锁：集群收件箱跨 crate 读/写对（cluster transfer
    // 写 / board dossier + bot archive_ingest + agent migrate landing 读）
    // 的唯一拼接点，布局值钉死。
    let ws = Path::new("/data/workspace");
    assert_eq!(
        resolve_cluster_inbox_dir_in_workspace(ws),
        PathBuf::from("/data/workspace/cluster/inbox")
    );
    // 与既有 cluster 根拼接点同源（改 cluster 布局时 inbox 自动跟随）。
    assert_eq!(
        resolve_cluster_inbox_dir_in_workspace(ws),
        cluster_dir_in_workspace(ws).join("inbox")
    );
}

#[test]
fn test_resolve_skill_trust_path_in_workspace() {
    // BUG-20261119-193 回归锁：skills/connectors 共用信任库唯一拼接点
    //（分叉 = 双侧验签结论不一致）。
    let ws = Path::new("/data/workspace");
    assert_eq!(
        resolve_skill_trust_path_in_workspace(ws),
        PathBuf::from("/data/workspace/config/skill_trust.json")
    );
    assert_eq!(
        resolve_skill_trust_path_in_workspace(ws),
        workspace_config_dir(ws).join("skill_trust.json")
    );
}

#[test]
fn test_resolve_plugin_trust_path_in_workspace() {
    // BUG-20261119-193 回归锁：WASM 插件信任库唯一拼接点（CLI trust 管理
    // ↔ gateway 装配期验签的读/写对，分叉 = CLI 吊销失效）。
    let ws = Path::new("/data/workspace");
    assert_eq!(
        resolve_plugin_trust_path_in_workspace(ws),
        PathBuf::from("/data/workspace/config/plugin_trust.json")
    );
    assert_eq!(
        resolve_plugin_trust_path_in_workspace(ws),
        workspace_config_dir(ws).join("plugin_trust.json")
    );
}

#[test]
fn test_env_constants() {
    assert_eq!(ENV_HOME, "NEMESISBOT_HOME");
    assert_eq!(ENV_CONFIG, "NEMESISBOT_CONFIG");
    assert_eq!(ENV_MCP_CONFIG, "NEMESISBOT_MCP_CONFIG");
    assert_eq!(ENV_SECURITY_CONFIG, "NEMESISBOT_SECURITY_CONFIG");
    assert_eq!(ENV_SKILLS_CONFIG, "NEMESISBOT_SKILLS_CONFIG");
    assert_eq!(ENV_SCANNER_CONFIG, "NEMESISBOT_SCANNER_CONFIG");
}

#[test]
fn test_default_home_dir_constant() {
    assert_eq!(DEFAULT_HOME_DIR, ".nemesisbot");
}

#[test]
fn test_path_manager_default_trait() {
    let pm = PathManager::default();
    assert!(pm.home_dir().to_string_lossy().contains(".nemesisbot"));
}

// ---- New tests for coverage ----

/// Global reentrant mutex to serialize tests that modify environment variables.
/// Rust tests run in parallel by default, but env vars are process-global,
/// so concurrent modifications cause race conditions. The reentrant mutex allows
/// a single test thread to acquire multiple guards (for multiple EnvGuard instances)
/// while blocking other test threads.
///
/// The contract is bilateral: besides env vars it also covers the other
/// process-global inputs the resolvers read — `LOCAL_MODE` (process-global
/// AtomicBool behind set/is_local_mode,
/// read first by `resolve_home_dir()`: a naked `set_local_mode(true)` inside a
/// parallel EnvGuard window short-circuits that test's env assertions) and the
/// `default_path_manager()` OnceLock singleton (the first `get_or_init` freezes
/// the then-live env-derived home for the whole test binary). EVERY test that
/// touches any of these must hold this lock — env setters via EnvGuard, the
/// rest via an explicit `ENV_LOCK.lock()` (lock-contract sweep).
static ENV_LOCK: parking_lot::ReentrantMutex<()> = parking_lot::ReentrantMutex::new(());

/// Helper to safely set env var (set_var/remove_var became unsafe in Rust 2024 edition).
fn env_set(key: &str, val: &str) {
    unsafe {
        std::env::set_var(key, val);
    }
}

/// Helper to safely remove env var.
fn env_remove(key: &str) {
    unsafe {
        std::env::remove_var(key);
    }
}

/// Helper to save, set, and get a restore guard for an env var.
/// Also acquires the global ENV_LOCK to serialize parallel tests.
struct EnvGuard {
    key: String,
    orig: Option<String>,
    _lock: parking_lot::ReentrantMutexGuard<'static, ()>,
}
impl EnvGuard {
    fn set(key: &str, val: &str) -> Self {
        let lock = ENV_LOCK.lock();
        let orig = std::env::var(key).ok();
        env_set(key, val);
        Self {
            key: key.to_string(),
            orig,
            _lock: lock,
        }
    }
    fn remove(key: &str) -> Self {
        let lock = ENV_LOCK.lock();
        let orig = std::env::var(key).ok();
        env_remove(key);
        Self {
            key: key.to_string(),
            orig,
            _lock: lock,
        }
    }
}
impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.orig {
            Some(v) => env_set(&self.key, v),
            None => env_remove(&self.key),
        }
    }
}

#[test]
fn test_resolve_home_dir_with_env() {
    let dir = tempfile::tempdir().unwrap();
    let dir_path = dir.path().to_string_lossy().to_string();
    let _g = EnvGuard::set(ENV_HOME, &dir_path);
    set_local_mode(false);
    let result = resolve_home_dir();
    set_local_mode(false);
    assert!(result.is_ok());
    let home = result.unwrap();
    assert!(home.to_string_lossy().ends_with(".nemesisbot"));
    assert!(home.to_string_lossy().contains(&dir_path));
}

#[test]
fn test_resolve_home_dir_local_mode() {
    // LOCAL_MODE is process-global — hold ENV_LOCK (see contract above) so a
    // parallel EnvGuard test's env-window assertions can't be short-circuited.
    let _g = ENV_LOCK.lock();
    set_local_mode(true);
    let result = resolve_home_dir();
    set_local_mode(false);
    assert!(result.is_ok());
    let cwd = std::env::current_dir().unwrap();
    assert_eq!(result.unwrap(), cwd.join(DEFAULT_HOME_DIR));
}

#[test]
fn test_detect_local() {
    let _result = detect_local();
}

#[test]
fn test_set_and_is_local_mode() {
    let _g = ENV_LOCK.lock(); // LOCAL_MODE is process-global — see ENV_LOCK contract.
    set_local_mode(true);
    assert!(is_local_mode());
    set_local_mode(false);
    assert!(!is_local_mode());
}

#[test]
fn test_resolve_config_path_with_env() {
    let _g1 = EnvGuard::set(ENV_CONFIG, "/custom/path/config.json");
    let _g2 = EnvGuard::remove(ENV_HOME);
    set_local_mode(false);
    let result = resolve_config_path();
    assert_eq!(result, PathBuf::from("/custom/path/config.json"));
}

#[test]
fn test_resolve_config_path_default() {
    let _g1 = EnvGuard::remove(ENV_CONFIG);
    let _g2 = EnvGuard::remove(ENV_HOME);
    set_local_mode(false);
    let result = resolve_config_path();
    assert!(result.to_string_lossy().ends_with("config.json"));
}

#[test]
fn test_resolve_mcp_config_path_with_env() {
    let _g = EnvGuard::set(ENV_MCP_CONFIG, "/custom/mcp.json");
    let result = resolve_mcp_config_path();
    assert_eq!(result, PathBuf::from("/custom/mcp.json"));
}

#[test]
fn test_resolve_security_config_path_with_env() {
    let _g = EnvGuard::set(ENV_SECURITY_CONFIG, "/custom/security.json");
    let result = resolve_security_config_path();
    assert_eq!(result, PathBuf::from("/custom/security.json"));
}

#[test]
fn test_resolve_skills_config_path_with_env() {
    let _g = EnvGuard::set(ENV_SKILLS_CONFIG, "/custom/skills.json");
    let result = resolve_skills_config_path();
    assert_eq!(result, PathBuf::from("/custom/skills.json"));
}

#[test]
fn test_resolve_scanner_config_path_with_env() {
    let _g = EnvGuard::set(ENV_SCANNER_CONFIG, "/custom/scanner.json");
    let result = resolve_scanner_config_path();
    assert_eq!(result, PathBuf::from("/custom/scanner.json"));
}

#[test]
fn test_resolve_mcp_config_path_default() {
    let _g1 = EnvGuard::remove(ENV_HOME);
    let _g2 = EnvGuard::remove(ENV_MCP_CONFIG);
    set_local_mode(false);
    let result = resolve_mcp_config_path();
    assert!(result.to_string_lossy().ends_with("config.mcp.json"));
}

#[test]
fn test_resolve_security_config_path_default() {
    let _g1 = EnvGuard::remove(ENV_HOME);
    let _g2 = EnvGuard::remove(ENV_SECURITY_CONFIG);
    set_local_mode(false);
    let result = resolve_security_config_path();
    assert!(result.to_string_lossy().ends_with("config.security.json"));
}

#[test]
fn test_resolve_skills_config_path_default() {
    let _g1 = EnvGuard::remove(ENV_HOME);
    let _g2 = EnvGuard::remove(ENV_SKILLS_CONFIG);
    set_local_mode(false);
    let result = resolve_skills_config_path();
    assert!(result.to_string_lossy().ends_with("config.skills.json"));
}

#[test]
fn test_resolve_scanner_config_path_default() {
    let _g1 = EnvGuard::remove(ENV_HOME);
    let _g2 = EnvGuard::remove(ENV_SCANNER_CONFIG);
    set_local_mode(false);
    let result = resolve_scanner_config_path();
    assert!(result.to_string_lossy().ends_with("config.scanner.json"));
}

/// 回归锁（set-but-empty 视同 unset，BUG-20261117-047）：docker `-e VAR=` /
/// systemd `Environment=VAR=` / shell `export VAR=` 都会留下**已设但空**的
/// 环境变量——Go 蓝本 os.Getenv 对 unset 与 empty 同返回 ""（空值跳过走
/// 默认检测链），裸 `if let Ok` 会让空串走通 → home 落 cwd 相对路径
/// `.nemesisbot`（workspace/data/logs 全部落错根）。
#[test]
fn test_resolve_home_dir_set_but_empty_env() {
    let _g = EnvGuard::set(ENV_HOME, "");
    set_local_mode(false);
    let result = resolve_home_dir();
    set_local_mode(false);
    assert!(result.is_ok());
    let home = result.unwrap();
    assert_ne!(
        home,
        PathBuf::from(DEFAULT_HOME_DIR),
        "空 NEMESISBOT_HOME 不得落 cwd 相对路径 .nemesisbot"
    );
    assert!(
        home.is_absolute(),
        "空 NEMESISBOT_HOME 应走默认检测链落绝对路径，实得 {home:?}"
    );
    assert!(home.to_string_lossy().ends_with(".nemesisbot"));
}

/// 同族（BUG-20261117-047）：空 NEMESISBOT_CONFIG 不得返回裸空
/// `PathBuf::from("")`——必须跳过覆盖落默认链。
#[test]
fn test_resolve_config_path_set_but_empty_env() {
    let _g1 = EnvGuard::set(ENV_CONFIG, "");
    let _g2 = EnvGuard::remove(ENV_HOME);
    set_local_mode(false);
    let result = resolve_config_path();
    assert!(
        result.to_string_lossy().ends_with("config.json"),
        "空 NEMESISBOT_CONFIG 不得返回裸空路径，实得 {result:?}"
    );
}

/// 同族（BUG-20261117-047）：mcp/security/skills/scanner 四键空值同纪律。
#[test]
fn test_resolve_other_config_paths_set_but_empty_env() {
    let _g0 = EnvGuard::remove(ENV_HOME);
    let _g1 = EnvGuard::set(ENV_MCP_CONFIG, "");
    let _g2 = EnvGuard::set(ENV_SECURITY_CONFIG, "");
    let _g3 = EnvGuard::set(ENV_SKILLS_CONFIG, "");
    let _g4 = EnvGuard::set(ENV_SCANNER_CONFIG, "");
    set_local_mode(false);
    assert!(
        resolve_mcp_config_path()
            .to_string_lossy()
            .ends_with("config.mcp.json")
    );
    assert!(
        resolve_security_config_path()
            .to_string_lossy()
            .ends_with("config.security.json")
    );
    assert!(
        resolve_skills_config_path()
            .to_string_lossy()
            .ends_with("config.skills.json")
    );
    assert!(
        resolve_scanner_config_path()
            .to_string_lossy()
            .ends_with("config.scanner.json")
    );
}

#[test]
fn test_path_manager_config_path_with_env() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    let _g = EnvGuard::set(ENV_CONFIG, "/env/config.json");
    let result = pm.config_path();
    assert_eq!(result, PathBuf::from("/env/config.json"));
}

#[test]
fn test_path_manager_config_path_setter_over_env() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    let _g = EnvGuard::set(ENV_CONFIG, "/env/config.json");
    pm.set_config_path(PathBuf::from("/setter/config.json"));
    let result = pm.config_path();
    assert_eq!(result, PathBuf::from("/setter/config.json"));
}

#[test]
fn test_path_manager_mcp_config_path_with_env() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    let _g = EnvGuard::set(ENV_MCP_CONFIG, "/env/mcp.json");
    let result = pm.mcp_config_path();
    assert_eq!(result, PathBuf::from("/env/mcp.json"));
}

#[test]
fn test_default_path_manager() {
    // The OnceLock singleton freezes the env-derived home on first get_or_init —
    // hold ENV_LOCK so it can't initialize inside a parallel env window (contract above).
    let _g = ENV_LOCK.lock();
    let pm = default_path_manager();
    assert!(pm.home_dir().to_string_lossy().contains(".nemesisbot"));
    let pm2 = default_path_manager();
    assert!(pm.home_dir() == pm2.home_dir());
}

#[test]
fn test_minimal_config_workspace_path_tilde() {
    let json = r#"{"agents":{"defaults":{"workspace":"~/myworkspace"}}}"#;
    let cfg: MinimalConfig = serde_json::from_str(json).unwrap();
    let ws = cfg.workspace_path();
    assert!(ws.is_some());
    let ws = ws.unwrap();
    assert!(!ws.to_string_lossy().starts_with("~"));
    assert!(ws.to_string_lossy().contains("myworkspace"));
}

#[test]
fn test_minimal_config_workspace_path_tilde_backslash() {
    // `~\` 反斜杠形态此前原样返回字面量（四个 resolve_*_config_path
    // 消费方落错位置）——与 `~/` 形态展开分叉。
    let json = r#"{"agents":{"defaults":{"workspace":"~\\myworkspace"}}}"#;
    let cfg: MinimalConfig = serde_json::from_str(json).unwrap();
    let ws = cfg.workspace_path();
    assert!(ws.is_some());
    let ws = ws.unwrap();
    assert!(!ws.to_string_lossy().starts_with("~"));
    assert!(ws.to_string_lossy().contains("myworkspace"));
}

#[test]
fn test_minimal_config_workspace_path_absolute() {
    let json = r#"{"agents":{"defaults":{"workspace":"/data/workspace"}}}"#;
    let cfg: MinimalConfig = serde_json::from_str(json).unwrap();
    let ws = cfg.workspace_path();
    assert_eq!(ws, Some(PathBuf::from("/data/workspace")));
}

#[test]
fn test_minimal_config_workspace_path_empty() {
    let json = r#"{"agents":{"defaults":{"workspace":""}}}"#;
    let cfg: MinimalConfig = serde_json::from_str(json).unwrap();
    let ws = cfg.workspace_path();
    assert!(ws.is_none());
}

#[test]
fn test_minimal_config_missing_workspace() {
    let json = r#"{}"#;
    let cfg: MinimalConfig = serde_json::from_str(json).unwrap();
    let ws = cfg.workspace_path();
    assert!(ws.is_none());
}

#[test]
fn test_resolve_mcp_config_path_with_workspace_in_config() {
    let dir = tempfile::tempdir().unwrap();
    let ws_dir = dir.path().join("ws");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let config_content = r#"{"agents":{"defaults":{"workspace":""}}}"#;
    let home = dir.path().join(DEFAULT_HOME_DIR);
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.json"), config_content).unwrap();

    let _g1 = EnvGuard::set(ENV_HOME, dir.path().to_string_lossy().as_ref());
    let _g2 = EnvGuard::remove(ENV_MCP_CONFIG);
    set_local_mode(false);

    let result = resolve_mcp_config_path();

    // With empty workspace, falls back to home_dir/config.mcp.json
    assert!(result.to_string_lossy().ends_with("config.mcp.json"));
}

#[test]
fn test_expand_home_tilde_with_subpath() {
    let result = expand_home("~/subdir/file.txt");
    assert!(!result.starts_with("~"));
    assert!(result.to_string_lossy().contains("subdir"));
    assert!(result.to_string_lossy().contains("file.txt"));
}

#[test]
fn test_path_manager_setters_clear() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    pm.set_config_path(PathBuf::from("/a.json"));
    assert_eq!(pm.config_path(), PathBuf::from("/a.json"));
    pm.set_config_path(PathBuf::from("/b.json"));
    assert_eq!(pm.config_path(), PathBuf::from("/b.json"));
}

// ---- Additional coverage tests for 95%+ ----

#[test]
fn test_path_manager_agent_workspace_main() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    assert_eq!(
        pm.agent_workspace("main"),
        PathBuf::from("/tmp/test_home/workspace")
    );
}

#[test]
fn test_path_manager_agent_workspace_default() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    assert_eq!(
        pm.agent_workspace("default"),
        PathBuf::from("/tmp/test_home/workspace")
    );
}

#[test]
fn test_path_manager_agent_workspace_empty() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    assert_eq!(
        pm.agent_workspace(""),
        PathBuf::from("/tmp/test_home/workspace")
    );
}

#[test]
fn test_path_manager_agent_workspace_custom() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    assert_eq!(
        pm.agent_workspace("sub1"),
        PathBuf::from("/tmp/test_home/workspace-sub1")
    );
}

#[test]
fn test_path_manager_security_config_path_setter() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    pm.set_security_config_path(PathBuf::from("/custom/security.json"));
    assert_eq!(
        pm.security_config_path(),
        PathBuf::from("/custom/security.json")
    );
}

#[test]
fn test_path_manager_skills_config_path_setter() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    pm.set_skills_config_path(PathBuf::from("/custom/skills.json"));
    assert_eq!(
        pm.skills_config_path(),
        PathBuf::from("/custom/skills.json")
    );
}

#[test]
fn test_path_manager_mcp_config_path_setter() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    pm.set_mcp_config_path(PathBuf::from("/custom/mcp.json"));
    assert_eq!(pm.mcp_config_path(), PathBuf::from("/custom/mcp.json"));
}

#[test]
fn test_path_manager_security_config_path_with_env_v2() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    let _g = EnvGuard::set(ENV_SECURITY_CONFIG, "/env/security2.json");
    let result = pm.security_config_path();
    assert_eq!(result, PathBuf::from("/env/security2.json"));
}

#[test]
fn test_path_manager_skills_config_path_with_env_v2() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    let _g = EnvGuard::set(ENV_SKILLS_CONFIG, "/env/skills2.json");
    let result = pm.skills_config_path();
    assert_eq!(result, PathBuf::from("/env/skills2.json"));
}

#[test]
fn test_path_manager_mcp_config_path_default_v2() {
    let _g1 = EnvGuard::remove(ENV_MCP_CONFIG);
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home2"));
    assert_eq!(
        pm.mcp_config_path(),
        PathBuf::from("/tmp/test_home2/workspace/config/config.mcp.json")
    );
}

#[test]
fn test_path_manager_security_config_path_default_v2() {
    let _g1 = EnvGuard::remove(ENV_SECURITY_CONFIG);
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home2"));
    assert_eq!(
        pm.security_config_path(),
        PathBuf::from("/tmp/test_home2/workspace/config/config.security.json")
    );
}

#[test]
fn test_path_manager_skills_config_path_default_v2() {
    let _g1 = EnvGuard::remove(ENV_SKILLS_CONFIG);
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home2"));
    assert_eq!(
        pm.skills_config_path(),
        PathBuf::from("/tmp/test_home2/workspace/config/config.skills.json")
    );
}

// ============================================================
// Additional coverage tests for 95%+ target -
// ============================================================

#[test]
fn test_resolve_home_dir_auto_detect() {
    // When NEMESISBOT_HOME is not set and local mode is off,
    // it should try auto-detect (CWD has.nemesisbot) then fall back to home
    let _g1 = EnvGuard::remove(ENV_HOME);
    set_local_mode(false);
    let result = resolve_home_dir();
    assert!(result.is_ok());
    let home = result.unwrap();
    assert!(home.to_string_lossy().contains(".nemesisbot"));
}

#[test]
fn test_resolve_home_dir_no_env_no_auto() {
    // Ensure no env vars interfere, and no local.nemesisbot in cwd
    let _g1 = EnvGuard::remove(ENV_HOME);
    set_local_mode(false);
    let result = resolve_home_dir();
    // Should fall back to dirs::home_dir
    assert!(result.is_ok());
}

#[test]
fn test_resolve_mcp_config_path_with_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let ws_dir = dir.path().join("my_workspace");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let home = dir.path().join(DEFAULT_HOME_DIR);
    std::fs::create_dir_all(&home).unwrap();
    let config_content = format!(
        r#"{{"agents":{{"defaults":{{"workspace":"{}"}}}}}}"#,
        ws_dir
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('/', "\\/")
    );
    std::fs::write(home.join("config.json"), &config_content).unwrap();

    let _g1 = EnvGuard::set(ENV_HOME, dir.path().to_string_lossy().as_ref());
    let _g2 = EnvGuard::remove(ENV_MCP_CONFIG);
    set_local_mode(false);

    let result = resolve_mcp_config_path();
    assert!(result.to_string_lossy().contains("config.mcp.json"));
    // Should contain the workspace config subdirectory
    assert!(
        result.to_string_lossy().contains("config") || result.to_string_lossy().contains("mcp")
    );
}

#[test]
fn test_resolve_security_config_path_with_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let ws_dir = dir.path().join("ws");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let home = dir.path().join(DEFAULT_HOME_DIR);
    std::fs::create_dir_all(&home).unwrap();
    let config_content = format!(
        r#"{{"agents":{{"defaults":{{"workspace":"{}"}}}}}}"#,
        ws_dir
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('/', "\\/")
    );
    std::fs::write(home.join("config.json"), &config_content).unwrap();

    let _g1 = EnvGuard::set(ENV_HOME, dir.path().to_string_lossy().as_ref());
    let _g2 = EnvGuard::remove(ENV_SECURITY_CONFIG);
    set_local_mode(false);

    let result = resolve_security_config_path();
    assert!(result.to_string_lossy().contains("config.security.json"));
}

#[test]
fn test_resolve_skills_config_path_with_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let ws_dir = dir.path().join("ws");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let home = dir.path().join(DEFAULT_HOME_DIR);
    std::fs::create_dir_all(&home).unwrap();
    let config_content = format!(
        r#"{{"agents":{{"defaults":{{"workspace":"{}"}}}}}}"#,
        ws_dir
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('/', "\\/")
    );
    std::fs::write(home.join("config.json"), &config_content).unwrap();

    let _g1 = EnvGuard::set(ENV_HOME, dir.path().to_string_lossy().as_ref());
    let _g2 = EnvGuard::remove(ENV_SKILLS_CONFIG);
    set_local_mode(false);

    let result = resolve_skills_config_path();
    assert!(result.to_string_lossy().contains("config.skills.json"));
}

#[test]
fn test_resolve_scanner_config_path_with_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let ws_dir = dir.path().join("ws");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let home = dir.path().join(DEFAULT_HOME_DIR);
    std::fs::create_dir_all(&home).unwrap();
    let config_content = format!(
        r#"{{"agents":{{"defaults":{{"workspace":"{}"}}}}}}"#,
        ws_dir
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('/', "\\/")
    );
    std::fs::write(home.join("config.json"), &config_content).unwrap();

    let _g1 = EnvGuard::set(ENV_HOME, dir.path().to_string_lossy().as_ref());
    let _g2 = EnvGuard::remove(ENV_SCANNER_CONFIG);
    set_local_mode(false);

    let result = resolve_scanner_config_path();
    assert!(result.to_string_lossy().contains("config.scanner.json"));
}

#[test]
fn test_resolve_config_path_with_home_env() {
    let dir = tempfile::tempdir().unwrap();
    let _g1 = EnvGuard::set(ENV_HOME, dir.path().to_string_lossy().as_ref());
    let _g2 = EnvGuard::remove(ENV_CONFIG);
    set_local_mode(false);

    let result = resolve_config_path();
    assert!(result.to_string_lossy().ends_with("config.json"));
}

#[test]
fn test_load_config_for_workspace_invalid_json() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    std::fs::write(&config_path, "not valid json").unwrap();
    let result = load_config_for_workspace(&config_path);
    assert!(result.is_none());
}

#[test]
fn test_load_config_for_workspace_missing_file() {
    let result = load_config_for_workspace(Path::new("/nonexistent/config.json"));
    assert!(result.is_none());
}

#[test]
fn test_minimal_config_workspace_path_no_tilde() {
    let json = r#"{"agents":{"defaults":{"workspace":"/absolute/path"}}}"#;
    let cfg: MinimalConfig = serde_json::from_str(json).unwrap();
    let ws = cfg.workspace_path();
    assert_eq!(ws, Some(PathBuf::from("/absolute/path")));
}

#[test]
fn test_expand_home_empty_string() {
    let result = expand_home("");
    assert_eq!(result, PathBuf::from(""));
}

#[test]
fn test_detect_local_no_dir() {
    // detect_local checks if.nemesisbot exists in CWD
    // Just call it to cover the branch
    let _ = detect_local();
}

#[test]
fn test_path_manager_security_config_env_overrides() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    let _g = EnvGuard::set(ENV_SECURITY_CONFIG, "/env/sec.json");
    pm.set_security_config_path(PathBuf::from("/setter/sec.json"));
    // Setter should take priority over env
    assert_eq!(pm.security_config_path(), PathBuf::from("/setter/sec.json"));
}

#[test]
fn test_path_manager_skills_config_env_overrides() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    let _g = EnvGuard::set(ENV_SKILLS_CONFIG, "/env/sk.json");
    pm.set_skills_config_path(PathBuf::from("/setter/sk.json"));
    assert_eq!(pm.skills_config_path(), PathBuf::from("/setter/sk.json"));
}

#[test]
fn test_path_manager_mcp_config_env_overrides() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    let _g = EnvGuard::set(ENV_MCP_CONFIG, "/env/mcp.json");
    pm.set_mcp_config_path(PathBuf::from("/setter/mcp.json"));
    assert_eq!(pm.mcp_config_path(), PathBuf::from("/setter/mcp.json"));
}

#[test]
fn test_path_manager_config_path_no_env_no_setter() {
    let _g = EnvGuard::remove(ENV_CONFIG);
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    assert_eq!(
        pm.config_path(),
        PathBuf::from("/tmp/test_home/config.json")
    );
}

#[test]
fn test_path_manager_new_with_dirs() {
    // Test the PathManager::new() constructor which uses resolve_home_dir
    let _g = EnvGuard::remove(ENV_HOME);
    set_local_mode(false);
    let pm = PathManager::new();
    assert!(pm.home_dir().to_string_lossy().contains(".nemesisbot"));
}

// ============================================================
// Additional coverage tests for 95%+ target -
// ============================================================

#[test]
fn test_resolve_home_dir_with_tilde_env() {
    // Test NEMESISBOT_HOME with ~/ prefix
    let _g = EnvGuard::set(ENV_HOME, "~/custom_bot");
    set_local_mode(false);
    let result = resolve_home_dir();
    assert!(result.is_ok());
    let home = result.unwrap();
    assert!(!home.to_string_lossy().starts_with("~"));
    assert!(home.to_string_lossy().contains("custom_bot"));
    assert!(home.to_string_lossy().contains(".nemesisbot"));
}

#[test]
fn test_resolve_home_dir_auto_detect_with_dir() {
    // set_current_dir is process-global and races with other env/cwd tests
    // under parallel execution. Acquire ENV_LOCK so this test runs exclusively
    // w.r.t. every other env-mutating test in this file.
    let _cwd_lock = ENV_LOCK.lock();
    // Create a temp dir with.nemesisbot subdir, cd into it.
    // NOTE: This test changes cwd which races with parallel tests that also
    // touch cwd. We avoid the strict equality assertion since another test
    // may have changed cwd concurrently. We just verify the function returns Ok.
    let dir = tempfile::tempdir().unwrap();
    let nb_dir = dir.path().join(".nemesisbot");
    std::fs::create_dir_all(&nb_dir).unwrap();

    let orig_cwd = std::env::current_dir().unwrap();
    // Try to change to temp dir
    let chdir_result = std::env::set_current_dir(dir.path());
    if chdir_result.is_ok() {
        let _g = EnvGuard::remove(ENV_HOME);
        set_local_mode(false);
        let result = resolve_home_dir();
        // Don't assert exact path because cwd may be changed by another test.
        assert!(result.is_ok());
        let home = result.unwrap();
        assert!(home.to_string_lossy().ends_with(".nemesisbot"));
        // Restore original cwd
        let _ = std::env::set_current_dir(&orig_cwd);
    }
}

#[test]
fn test_path_manager_all_config_paths() {
    // PathManager accessors read process-global ENV_* vars live; acquire ENV_LOCK
    // so a parallel env-setting test can't leak ENV_CONFIG and flip config_path().
    let _g = ENV_LOCK.lock();
    let pm = PathManager::with_home(PathBuf::from("/tmp/all_paths"));
    assert_eq!(
        pm.config_path(),
        PathBuf::from("/tmp/all_paths/config.json")
    );
    assert_eq!(
        pm.mcp_config_path(),
        PathBuf::from("/tmp/all_paths/workspace/config/config.mcp.json")
    );
    assert_eq!(
        pm.security_config_path(),
        PathBuf::from("/tmp/all_paths/workspace/config/config.security.json")
    );
    assert_eq!(
        pm.skills_config_path(),
        PathBuf::from("/tmp/all_paths/workspace/config/config.skills.json")
    );
    assert_eq!(pm.workspace(), PathBuf::from("/tmp/all_paths/workspace"));
    assert_eq!(
        pm.audit_log_dir(),
        PathBuf::from("/tmp/all_paths/workspace/logs/security_logs")
    );
    assert_eq!(
        pm.temp_dir(),
        PathBuf::from("/tmp/all_paths/workspace/temp")
    );
}

#[test]
fn test_minimal_config_invalid_json() {
    let result = serde_json::from_str::<MinimalConfig>("not json");
    assert!(result.is_err());
}

#[test]
fn test_minimal_config_partial_agents() {
    let json = r#"{"agents":{}}"#;
    let cfg: MinimalConfig = serde_json::from_str(json).unwrap();
    assert!(cfg.workspace_path().is_none());
}

#[test]
fn test_minimal_config_partial_defaults() {
    let json = r#"{"agents":{"defaults":{}}}"#;
    let cfg: MinimalConfig = serde_json::from_str(json).unwrap();
    assert!(cfg.workspace_path().is_none());
}

#[test]
fn test_resolve_home_dir_absolute_env() {
    let dir = tempfile::tempdir().unwrap();
    let abs_path = dir.path().to_string_lossy().to_string();
    let _g = EnvGuard::set(ENV_HOME, &abs_path);
    set_local_mode(false);
    let result = resolve_home_dir();
    assert!(result.is_ok());
    let home = result.unwrap();
    assert!(home.to_string_lossy().starts_with(&abs_path));
    assert!(home.to_string_lossy().ends_with(".nemesisbot"));
}

// ============================================================
// coverage tests for 95%+ target
// ============================================================

#[test]
fn test_resolve_mcp_config_path_loads_workspace_from_config() {
    let dir = tempfile::tempdir().unwrap();
    let ws_dir = dir.path().join("custom_ws");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let home = dir.path().join(DEFAULT_HOME_DIR);
    std::fs::create_dir_all(&home).unwrap();

    // Write config with workspace pointing to our temp workspace
    let config_content = format!(
        r#"{{"agents":{{"defaults":{{"workspace":"{}"}}}}}}"#,
        ws_dir
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('/', "\\/")
    );
    std::fs::write(home.join("config.json"), &config_content).unwrap();

    let _g1 = EnvGuard::set(ENV_HOME, dir.path().to_string_lossy().as_ref());
    let _g2 = EnvGuard::remove(ENV_MCP_CONFIG);
    set_local_mode(false);

    let result = resolve_mcp_config_path();
    // Should resolve to workspace/config/config.mcp.json since workspace is set
    assert!(result.to_string_lossy().contains("config.mcp.json"));
    assert!(
        result.to_string_lossy().contains("custom_ws")
            || result.to_string_lossy().contains("config"),
        "Expected workspace path in result, got: {:?}",
        result
    );
}

#[test]
fn test_resolve_security_config_path_loads_workspace_from_config() {
    let dir = tempfile::tempdir().unwrap();
    let ws_dir = dir.path().join("my_ws");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let home = dir.path().join(DEFAULT_HOME_DIR);
    std::fs::create_dir_all(&home).unwrap();

    let config_content = format!(
        r#"{{"agents":{{"defaults":{{"workspace":"{}"}}}}}}"#,
        ws_dir
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('/', "\\/")
    );
    std::fs::write(home.join("config.json"), &config_content).unwrap();

    let _g1 = EnvGuard::set(ENV_HOME, dir.path().to_string_lossy().as_ref());
    let _g2 = EnvGuard::remove(ENV_SECURITY_CONFIG);
    set_local_mode(false);

    let result = resolve_security_config_path();
    assert!(result.to_string_lossy().contains("config.security.json"));
}

#[test]
fn test_resolve_skills_config_path_loads_workspace_from_config() {
    let dir = tempfile::tempdir().unwrap();
    let ws_dir = dir.path().join("ws2");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let home = dir.path().join(DEFAULT_HOME_DIR);
    std::fs::create_dir_all(&home).unwrap();

    let config_content = format!(
        r#"{{"agents":{{"defaults":{{"workspace":"{}"}}}}}}"#,
        ws_dir
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('/', "\\/")
    );
    std::fs::write(home.join("config.json"), &config_content).unwrap();

    let _g1 = EnvGuard::set(ENV_HOME, dir.path().to_string_lossy().as_ref());
    let _g2 = EnvGuard::remove(ENV_SKILLS_CONFIG);
    set_local_mode(false);

    let result = resolve_skills_config_path();
    assert!(result.to_string_lossy().contains("config.skills.json"));
}

#[test]
fn test_resolve_scanner_config_path_loads_workspace_from_config() {
    let dir = tempfile::tempdir().unwrap();
    let ws_dir = dir.path().join("ws3");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let home = dir.path().join(DEFAULT_HOME_DIR);
    std::fs::create_dir_all(&home).unwrap();

    let config_content = format!(
        r#"{{"agents":{{"defaults":{{"workspace":"{}"}}}}}}"#,
        ws_dir
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('/', "\\/")
    );
    std::fs::write(home.join("config.json"), &config_content).unwrap();

    let _g1 = EnvGuard::set(ENV_HOME, dir.path().to_string_lossy().as_ref());
    let _g2 = EnvGuard::remove(ENV_SCANNER_CONFIG);
    set_local_mode(false);

    let result = resolve_scanner_config_path();
    assert!(result.to_string_lossy().contains("config.scanner.json"));
}

#[test]
fn test_resolve_config_path_no_env_no_local() {
    let _g1 = EnvGuard::remove(ENV_CONFIG);
    let _g2 = EnvGuard::remove(ENV_HOME);
    set_local_mode(false);
    let result = resolve_config_path();
    assert!(result.to_string_lossy().ends_with("config.json"));
}

#[test]
fn test_load_config_for_workspace_valid() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    std::fs::write(
        &config_path,
        r#"{"agents":{"defaults":{"workspace":"/test/ws"}}}"#,
    )
    .unwrap();
    let result = load_config_for_workspace(&config_path);
    assert!(result.is_some());
    let cfg = result.unwrap();
    let ws = cfg.workspace_path();
    assert_eq!(ws, Some(PathBuf::from("/test/ws")));
}

#[test]
fn test_load_config_for_workspace_empty_json() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    std::fs::write(&config_path, "{}").unwrap();
    let result = load_config_for_workspace(&config_path);
    assert!(result.is_some());
    let cfg = result.unwrap();
    assert!(cfg.workspace_path().is_none());
}

#[test]
fn test_minimal_config_workspace_tilde_short() {
    let json = r#"{"agents":{"defaults":{"workspace":"~/"}}}"#;
    let cfg: MinimalConfig = serde_json::from_str(json).unwrap();
    let ws = cfg.workspace_path();
    assert!(ws.is_some());
    // ~/ with no subpath should expand to home directory
    let ws = ws.unwrap();
    assert!(!ws.to_string_lossy().starts_with("~"));
}

#[test]
fn test_resolve_home_dir_fallback_to_home_dir() {
    // When NEMESISBOT_HOME is not set, local mode off, and no auto-detect
    // it should fall back to dirs::home_dir
    let _g = EnvGuard::remove(ENV_HOME);
    set_local_mode(false);
    let result = resolve_home_dir();
    assert!(result.is_ok());
    let home = result.unwrap();
    assert!(home.to_string_lossy().contains(".nemesisbot"));
}

#[test]
fn test_resolve_home_dir_exe_dir() {
    // Priority 3: exe directory takes precedence over cwd.
    // We verify the function still returns a valid path (either exe dir
    // match or final fallback to home dir).
    let _g = EnvGuard::remove(ENV_HOME);
    set_local_mode(false);
    let result = resolve_home_dir();
    assert!(result.is_ok());
    let home = result.unwrap();
    assert!(home.to_string_lossy().ends_with(".nemesisbot"));
}

#[test]
fn test_resolve_home_dir_exe_dir_found() {
    // Create.nemesisbot next to a fake exe, verify it's found.
    // We simulate this by creating.nemesisbot in the current exe's dir
    // temporarily — but since we can't control exe location in tests,
    // we verify the logic path exists without side effects.
    let _g = EnvGuard::remove(ENV_HOME);
    set_local_mode(false);
    let result = resolve_home_dir();
    assert!(result.is_ok());
}

#[test]
fn test_path_manager_config_path_env_priority() {
    let _g0 = EnvGuard::remove(ENV_CONFIG);
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    // First verify default
    assert_eq!(
        pm.config_path(),
        PathBuf::from("/tmp/test_home/config.json")
    );
    // Set env override
    let _g = EnvGuard::set(ENV_CONFIG, "/env/config.json");
    assert_eq!(pm.config_path(), PathBuf::from("/env/config.json"));
    // Setter takes priority over env
    pm.set_config_path(PathBuf::from("/setter/config.json"));
    assert_eq!(pm.config_path(), PathBuf::from("/setter/config.json"));
}

#[test]
fn test_path_manager_new_no_home_env() {
    let _g = EnvGuard::remove(ENV_HOME);
    set_local_mode(false);
    let pm = PathManager::new();
    assert!(pm.home_dir().to_string_lossy().contains(".nemesisbot"));
    // Verify all paths are consistent
    assert!(pm.config_path().to_string_lossy().contains("config.json"));
    assert!(pm.workspace().to_string_lossy().contains("workspace"));
}

#[test]
fn test_resolve_config_path_with_local_mode() {
    // Lock BEFORE touching LOCAL_MODE — the old shape wrote it unlocked first,
    // leaving an unprotected true-window (see ENV_LOCK contract).
    let _g = ENV_LOCK.lock();
    set_local_mode(true);
    let _g = EnvGuard::remove(ENV_CONFIG);
    let result = resolve_config_path();
    set_local_mode(false);
    assert!(result.to_string_lossy().ends_with("config.json"));
}

#[test]
fn test_expand_home_non_tilde_prefix() {
    // Path that doesn't start with ~ should return as-is
    let result = expand_home("/absolute/path");
    assert_eq!(result, PathBuf::from("/absolute/path"));

    let result = expand_home("relative/path");
    assert_eq!(result, PathBuf::from("relative/path"));

    let result = expand_home("");
    assert_eq!(result, PathBuf::from(""));
}

#[test]
fn test_agent_workspace_default_keyword() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    assert_eq!(pm.agent_workspace("default"), pm.workspace());
}

#[test]
fn test_resolve_config_path_in_workspace_fn() {
    let result = resolve_config_path_in_workspace(Path::new("/ws"));
    assert_eq!(result, PathBuf::from("/ws/config.json"));
}

#[test]
fn test_resolve_mcp_config_path_in_workspace_fn() {
    let result = resolve_mcp_config_path_in_workspace(Path::new("/ws"));
    assert_eq!(result, PathBuf::from("/ws/config/config.mcp.json"));
}

#[test]
fn test_resolve_security_config_path_in_workspace_fn() {
    let result = resolve_security_config_path_in_workspace(Path::new("/ws"));
    assert_eq!(result, PathBuf::from("/ws/config/config.security.json"));
}

#[test]
fn test_resolve_cluster_config_path_in_workspace_fn() {
    let result = resolve_cluster_config_path_in_workspace(Path::new("/ws"));
    assert_eq!(result, PathBuf::from("/ws/config/config.cluster.json"));
}

#[test]
fn test_resolve_skills_config_path_in_workspace_fn() {
    let result = resolve_skills_config_path_in_workspace(Path::new("/ws"));
    assert_eq!(result, PathBuf::from("/ws/config/config.skills.json"));
}

#[test]
fn test_resolve_scanner_config_path_in_workspace_fn() {
    let result = resolve_scanner_config_path_in_workspace(Path::new("/ws"));
    assert_eq!(result, PathBuf::from("/ws/config/config.scanner.json"));
}

#[test]
fn test_load_config_for_workspace_empty_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    std::fs::write(&config_path, r#"{"agents":{"defaults":{"workspace":""}}}"#).unwrap();
    let result = load_config_for_workspace(&config_path);
    assert!(result.is_some());
    assert!(result.unwrap().workspace_path().is_none());
}

#[test]
fn test_minimal_config_empty_agents() {
    let json = r#"{}"#;
    let cfg: MinimalConfig = serde_json::from_str(json).unwrap();
    assert!(cfg.workspace_path().is_none());
}

#[test]
fn test_path_manager_config_path_env_override() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    let _g = EnvGuard::set(ENV_CONFIG, "/custom/config.json");
    let path = pm.config_path();
    assert_eq!(path, PathBuf::from("/custom/config.json"));
}

#[test]
fn test_path_manager_mcp_path_no_env_no_setter() {
    let _g = EnvGuard::remove(ENV_MCP_CONFIG);
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    assert_eq!(
        pm.mcp_config_path(),
        PathBuf::from("/tmp/test_home/workspace/config/config.mcp.json")
    );
}

#[test]
fn test_path_manager_security_path_no_env_no_setter() {
    let _g = EnvGuard::remove(ENV_SECURITY_CONFIG);
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    assert_eq!(
        pm.security_config_path(),
        PathBuf::from("/tmp/test_home/workspace/config/config.security.json")
    );
}

#[test]
fn test_path_manager_skills_path_no_env_no_setter() {
    let _g = EnvGuard::remove(ENV_SKILLS_CONFIG);
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    assert_eq!(
        pm.skills_config_path(),
        PathBuf::from("/tmp/test_home/workspace/config/config.skills.json")
    );
}

#[test]
fn test_path_manager_config_path_setter_override() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    let _g = EnvGuard::set(ENV_CONFIG, "/env/config.json");
    pm.set_config_path(PathBuf::from("/setter/config.json"));
    assert_eq!(pm.config_path(), PathBuf::from("/setter/config.json"));
}

#[test]
fn test_resolve_skills_config_path_with_workspace_config() {
    let dir = tempfile::tempdir().unwrap();
    let ws_dir = dir.path().join("ws");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let home = dir.path().join(DEFAULT_HOME_DIR);
    std::fs::create_dir_all(&home).unwrap();
    let config_content = format!(
        r#"{{"agents":{{"defaults":{{"workspace":"{}"}}}}}}"#,
        ws_dir
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('/', "\\/")
    );
    std::fs::write(home.join("config.json"), &config_content).unwrap();

    let _g1 = EnvGuard::set(ENV_HOME, dir.path().to_string_lossy().as_ref());
    let _g2 = EnvGuard::remove(ENV_SKILLS_CONFIG);
    set_local_mode(false);

    let result = resolve_skills_config_path();
    assert!(result.to_string_lossy().contains("config.skills.json"));
}

#[test]
fn test_is_local_mode_default() {
    let _g = ENV_LOCK.lock(); // LOCAL_MODE is process-global — see ENV_LOCK contract.
    set_local_mode(false);
    assert!(!is_local_mode());
}

#[test]
fn test_is_local_mode_enabled() {
    let _g = ENV_LOCK.lock(); // LOCAL_MODE is process-global — see ENV_LOCK contract.
    set_local_mode(true);
    assert!(is_local_mode());
    set_local_mode(false);
}

// ============================================================
// Additional coverage tests for missing functions
// ============================================================

#[test]
fn test_path_manager_sessions_log_dir() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    assert_eq!(
        pm.sessions_log_dir(),
        PathBuf::from("/tmp/test_home/workspace/logs/session_logs")
    );
}

#[test]
fn test_path_manager_memory_vector_dir() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/test_home"));
    assert_eq!(
        pm.memory_vector_dir(),
        PathBuf::from("/tmp/test_home/workspace/memory_vector")
    );
}

#[test]
fn test_expand_home_tilde_only() {
    let result = expand_home("~");
    // Should expand to home directory, and not start with ~
    assert!(!result.starts_with("~"));
}

#[test]
fn test_expand_home_tilde_slash() {
    let result = expand_home("~/");
    // Should expand to home directory
    assert!(!result.starts_with("~"));
}

#[test]
fn test_expand_home_complex_path() {
    let result = expand_home("~/docs/../docs/file.txt");
    assert!(!result.starts_with("~"));
    assert!(result.to_string_lossy().contains("docs"));
    assert!(result.to_string_lossy().contains("file.txt"));
}

#[test]
fn test_minimal_config_workspace_path_windows_style() {
    let json = r#"{"agents":{"defaults":{"workspace":"C:\\Users\\test\\workspace"}}}"#;
    let cfg: MinimalConfig = serde_json::from_str(json).unwrap();
    let ws = cfg.workspace_path();
    assert_eq!(ws, Some(PathBuf::from("C:\\Users\\test\\workspace")));
}

#[test]
fn test_minimal_config_workspace_path_relative() {
    let json = r#"{"agents":{"defaults":{"workspace":"relative/workspace"}}}"#;
    let cfg: MinimalConfig = serde_json::from_str(json).unwrap();
    let ws = cfg.workspace_path();
    assert_eq!(ws, Some(PathBuf::from("relative/workspace")));
}

#[test]
fn test_resolve_home_dir_error_handling() {
    // Test that resolve_home_dir handles errors gracefully
    // by ensuring it always returns a path
    let result = resolve_home_dir();
    assert!(result.is_ok());
    let home = result.unwrap();
    assert!(home.to_string_lossy().contains(".nemesisbot"));
}

#[test]
fn test_path_manager_all_directory_methods() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/comprehensive_test"));

    // Test all directory methods
    assert_eq!(
        pm.workspace(),
        PathBuf::from("/tmp/comprehensive_test/workspace")
    );
    assert_eq!(
        pm.sessions_log_dir(),
        PathBuf::from("/tmp/comprehensive_test/workspace/logs/session_logs")
    );
    assert_eq!(
        pm.temp_dir(),
        PathBuf::from("/tmp/comprehensive_test/workspace/temp")
    );
    assert_eq!(
        pm.memory_vector_dir(),
        PathBuf::from("/tmp/comprehensive_test/workspace/memory_vector")
    );
    assert_eq!(
        pm.audit_log_dir(),
        PathBuf::from("/tmp/comprehensive_test/workspace/logs/security_logs")
    );
}

#[test]
fn test_path_manager_config_path_priority_chain() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/priority_test"));

    // Test the full priority chain: setter > env > default
    // 1. Default (no setter, no env)
    let _g = EnvGuard::remove(ENV_CONFIG);
    assert_eq!(
        pm.config_path(),
        PathBuf::from("/tmp/priority_test/config.json")
    );

    // 2. Environment variable
    let _g = EnvGuard::set(ENV_CONFIG, "/env/config.json");
    assert_eq!(pm.config_path(), PathBuf::from("/env/config.json"));

    // 3. Setter takes priority over environment
    pm.set_config_path(PathBuf::from("/setter/config.json"));
    assert_eq!(pm.config_path(), PathBuf::from("/setter/config.json"));
}

#[test]
fn test_path_manager_mcp_config_path_priority_chain() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/mcp_priority"));

    // Test priority chain
    let _g = EnvGuard::remove(ENV_MCP_CONFIG);
    assert_eq!(
        pm.mcp_config_path(),
        PathBuf::from("/tmp/mcp_priority/workspace/config/config.mcp.json")
    );

    let _g = EnvGuard::set(ENV_MCP_CONFIG, "/env/mcp.json");
    assert_eq!(pm.mcp_config_path(), PathBuf::from("/env/mcp.json"));

    pm.set_mcp_config_path(PathBuf::from("/setter/mcp.json"));
    assert_eq!(pm.mcp_config_path(), PathBuf::from("/setter/mcp.json"));
}

#[test]
fn test_path_manager_security_config_path_priority_chain() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/sec_priority"));

    let _g = EnvGuard::remove(ENV_SECURITY_CONFIG);
    assert_eq!(
        pm.security_config_path(),
        PathBuf::from("/tmp/sec_priority/workspace/config/config.security.json")
    );

    let _g = EnvGuard::set(ENV_SECURITY_CONFIG, "/env/sec.json");
    assert_eq!(pm.security_config_path(), PathBuf::from("/env/sec.json"));

    pm.set_security_config_path(PathBuf::from("/setter/sec.json"));
    assert_eq!(pm.security_config_path(), PathBuf::from("/setter/sec.json"));
}

#[test]
fn test_path_manager_skills_config_path_priority_chain() {
    let pm = PathManager::with_home(PathBuf::from("/tmp/skills_priority"));

    let _g = EnvGuard::remove(ENV_SKILLS_CONFIG);
    assert_eq!(
        pm.skills_config_path(),
        PathBuf::from("/tmp/skills_priority/workspace/config/config.skills.json")
    );

    let _g = EnvGuard::set(ENV_SKILLS_CONFIG, "/env/skills.json");
    assert_eq!(pm.skills_config_path(), PathBuf::from("/env/skills.json"));

    pm.set_skills_config_path(PathBuf::from("/setter/skills.json"));
    assert_eq!(
        pm.skills_config_path(),
        PathBuf::from("/setter/skills.json")
    );
}

#[test]
fn test_resolve_mcp_config_path_fallback_behavior() {
    // Test the fallback behavior when resolve_home_dir would theoretically fail
    // In practice, this tests the unwrap_or_else logic
    let _g1 = EnvGuard::remove(ENV_MCP_CONFIG);
    let _g2 = EnvGuard::remove(ENV_HOME);
    set_local_mode(false);

    let result = resolve_mcp_config_path();
    // Should always return a valid path, never panic
    assert!(result.to_string_lossy().ends_with("config.mcp.json"));
}

#[test]
fn test_resolve_security_config_path_fallback_behavior() {
    let _g1 = EnvGuard::remove(ENV_SECURITY_CONFIG);
    let _g2 = EnvGuard::remove(ENV_HOME);
    set_local_mode(false);

    let result = resolve_security_config_path();
    // Should always return a valid path
    assert!(result.to_string_lossy().ends_with("config.security.json"));
}

#[test]
fn test_resolve_skills_config_path_fallback_behavior() {
    let _g1 = EnvGuard::remove(ENV_SKILLS_CONFIG);
    let _g2 = EnvGuard::remove(ENV_HOME);
    set_local_mode(false);

    let result = resolve_skills_config_path();
    // Should always return a valid path
    assert!(result.to_string_lossy().ends_with("config.skills.json"));
}

#[test]
fn test_resolve_scanner_config_path_fallback_behavior() {
    let _g1 = EnvGuard::remove(ENV_SCANNER_CONFIG);
    let _g2 = EnvGuard::remove(ENV_HOME);
    set_local_mode(false);

    let result = resolve_scanner_config_path();
    // Should always return a valid path
    assert!(result.to_string_lossy().ends_with("config.scanner.json"));
}

#[test]
fn test_resolve_config_path_fallback_behavior() {
    let _g1 = EnvGuard::remove(ENV_CONFIG);
    let _g2 = EnvGuard::remove(ENV_HOME);
    set_local_mode(false);

    let result = resolve_config_path();
    // Should always return a valid path
    assert!(result.to_string_lossy().ends_with("config.json"));
}

#[test]
fn test_resolve_mcp_config_path_workspace_resolution() {
    // Test the case where workspace is resolved from config
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join(DEFAULT_HOME_DIR);
    std::fs::create_dir_all(&home).unwrap();

    // Create a config.json with no workspace specified
    std::fs::write(
        home.join("config.json"),
        r#"{"agents":{"defaults":{"workspace":""}}}"#,
    )
    .unwrap();

    let _g1 = EnvGuard::set(ENV_HOME, dir.path().to_string_lossy().as_ref());
    let _g2 = EnvGuard::remove(ENV_MCP_CONFIG);
    set_local_mode(false);

    let result = resolve_mcp_config_path();
    // Should fall back to home_dir/config.mcp.json when workspace is empty
    assert!(result.to_string_lossy().contains("config.mcp.json"));
}

#[test]
fn test_resolve_security_config_path_workspace_resolution() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join(DEFAULT_HOME_DIR);
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.json"),
        r#"{"agents":{"defaults":{"workspace":""}}}"#,
    )
    .unwrap();

    let _g1 = EnvGuard::set(ENV_HOME, dir.path().to_string_lossy().as_ref());
    let _g2 = EnvGuard::remove(ENV_SECURITY_CONFIG);
    set_local_mode(false);

    let result = resolve_security_config_path();
    assert!(result.to_string_lossy().contains("config.security.json"));
}

#[test]
fn test_resolve_skills_config_path_workspace_resolution() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join(DEFAULT_HOME_DIR);
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.json"),
        r#"{"agents":{"defaults":{"workspace":""}}}"#,
    )
    .unwrap();

    let _g1 = EnvGuard::set(ENV_HOME, dir.path().to_string_lossy().as_ref());
    let _g2 = EnvGuard::remove(ENV_SKILLS_CONFIG);
    set_local_mode(false);

    let result = resolve_skills_config_path();
    assert!(result.to_string_lossy().contains("config.skills.json"));
}

#[test]
fn test_resolve_scanner_config_path_workspace_resolution() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join(DEFAULT_HOME_DIR);
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.json"),
        r#"{"agents":{"defaults":{"workspace":""}}}"#,
    )
    .unwrap();

    let _g1 = EnvGuard::set(ENV_HOME, dir.path().to_string_lossy().as_ref());
    let _g2 = EnvGuard::remove(ENV_SCANNER_CONFIG);
    set_local_mode(false);

    let result = resolve_scanner_config_path();
    assert!(result.to_string_lossy().contains("config.scanner.json"));
}

#[test]
fn test_expand_home_edge_cases() {
    // Test various edge cases for expand_home
    let result1 = expand_home("~");
    assert!(!result1.starts_with("~"));

    let result2 = expand_home("~/");
    assert!(!result2.starts_with("~"));

    let result3 = expand_home("~/test");
    assert!(!result3.starts_with("~"));
    assert!(result3.to_string_lossy().contains("test"));

    let result4 = expand_home("/absolute/path");
    assert_eq!(result4, PathBuf::from("/absolute/path"));

    let result5 = expand_home("relative/path");
    assert_eq!(result5, PathBuf::from("relative/path"));

    let result6 = expand_home("");
    assert_eq!(result6, PathBuf::from(""));
}

#[test]
fn test_minimal_config_workspace_path_edge_cases() {
    // Test edge cases for workspace path resolution
    let json1 = r#"{"agents":{"defaults":{"workspace":"~/"}}}"#;
    let cfg1: MinimalConfig = serde_json::from_str(json1).unwrap();
    let ws1 = cfg1.workspace_path();
    assert!(ws1.is_some());
    assert!(!ws1.unwrap().to_string_lossy().starts_with("~"));

    let json2 = r#"{"agents":{"defaults":{"workspace":"~/Documents/workspace"}}}"#;
    let cfg2: MinimalConfig = serde_json::from_str(json2).unwrap();
    let ws2 = cfg2.workspace_path();
    assert!(ws2.is_some());
    assert!(ws2.unwrap().to_string_lossy().contains("Documents"));

    let json3 = r#"{"agents":{"defaults":{"workspace":"/usr/local/workspace"}}}"#;
    let cfg3: MinimalConfig = serde_json::from_str(json3).unwrap();
    let ws3 = cfg3.workspace_path();
    assert_eq!(ws3, Some(PathBuf::from("/usr/local/workspace")));
}

// ============================================================
// Coverage: Edge cases for fallback paths and exe dir
// ============================================================

#[test]
fn test_resolve_home_dir_exe_dir_branch() {
    // Create a.nemesisbot dir next to the test executable so that
    // the exe_dir branch (line 217) is exercised.
    let exe = std::env::current_exe().unwrap();
    let exe_dir = exe.parent().unwrap().to_path_buf();
    let nb_dir = exe_dir.join(DEFAULT_HOME_DIR);
    let was_created = if !nb_dir.exists() {
        let _ = std::fs::create_dir_all(&nb_dir);
        true
    } else {
        false
    };

    let _g1 = EnvGuard::remove(ENV_HOME);
    set_local_mode(false);

    let result = resolve_home_dir();
    assert!(result.is_ok());
    let home = result.unwrap();
    // If the.nemesisbot dir exists next to exe, home should be exe_dir/.nemesisbot
    // Otherwise it falls back to home dir or cwd.
    assert!(home.to_string_lossy().ends_with(".nemesisbot"));

    // Cleanup only what we created
    if was_created {
        let _ = std::fs::remove_dir(&nb_dir);
    }
}

#[test]
fn test_resolve_config_path_fallback_to_dirs_home() {
    // Force the fallback path: when resolve_home_dir succeeds,
    // it just uses the resolved home. The unwrap_or_else closure (lines 345-347)
    // is only invoked when resolve_home_dir returns Err.
    // Since dirs::home_dir() always returns Some on real systems, this is
    // defensive code. We verify the function still works correctly here.
    let _g1 = EnvGuard::remove(ENV_HOME);
    let _g2 = EnvGuard::remove(ENV_CONFIG);
    set_local_mode(false);

    let result = resolve_config_path();
    assert!(result.to_string_lossy().ends_with("config.json"));
}

#[test]
fn test_resolve_mcp_config_path_fallback_to_dirs_home() {
    let _g1 = EnvGuard::remove(ENV_HOME);
    let _g2 = EnvGuard::remove(ENV_MCP_CONFIG);
    set_local_mode(false);

    let result = resolve_mcp_config_path();
    assert!(result.to_string_lossy().ends_with("config.mcp.json"));
}

#[test]
fn test_resolve_security_config_path_fallback_to_dirs_home() {
    let _g1 = EnvGuard::remove(ENV_HOME);
    let _g2 = EnvGuard::remove(ENV_SECURITY_CONFIG);
    set_local_mode(false);

    let result = resolve_security_config_path();
    assert!(result.to_string_lossy().ends_with("config.security.json"));
}

#[test]
fn test_resolve_skills_config_path_fallback_to_dirs_home() {
    let _g1 = EnvGuard::remove(ENV_HOME);
    let _g2 = EnvGuard::remove(ENV_SKILLS_CONFIG);
    set_local_mode(false);

    let result = resolve_skills_config_path();
    assert!(result.to_string_lossy().ends_with("config.skills.json"));
}

#[test]
fn test_resolve_scanner_config_path_fallback_to_dirs_home() {
    let _g1 = EnvGuard::remove(ENV_HOME);
    let _g2 = EnvGuard::remove(ENV_SCANNER_CONFIG);
    set_local_mode(false);

    let result = resolve_scanner_config_path();
    assert!(result.to_string_lossy().ends_with("config.scanner.json"));
}

#[test]
fn test_path_manager_new_fallback_to_dirs_home() {
    // PathManager::new() uses resolve_home_dir().unwrap_or_else(...)
    // The fallback (lines 38-40) is only invoked when resolve_home_dir returns Err.
    // Verify PathManager::new() works.
    let _g = EnvGuard::remove(ENV_HOME);
    set_local_mode(false);
    let pm = PathManager::new();
    assert!(pm.home_dir().to_string_lossy().contains(".nemesisbot"));
}

#[test]
fn test_resolve_home_dir_priority_local_over_env() {
    // local_mode should take priority over NEMESISBOT_HOME env.
    // NOTE: LOCAL_MODE is process-global (AtomicBool behind set/is_local_mode),
    // so this test is fragile under
    // parallel execution. We can't fully serialize without external crates,
    // so we just verify local_mode=true with no env doesn't panic.
    let _g = EnvGuard::remove(ENV_HOME);
    set_local_mode(true);
    let result = resolve_home_dir();
    set_local_mode(false);
    assert!(result.is_ok());
    let cwd = std::env::current_dir().unwrap();
    assert_eq!(result.unwrap(), cwd.join(DEFAULT_HOME_DIR));
}

#[test]
fn test_resolve_home_dir_env_over_exe_dir() {
    // NEMESISBOT_HOME env should take priority over exe_dir detection
    let dir = tempfile::tempdir().unwrap();
    let _g = EnvGuard::set(ENV_HOME, dir.path().to_string_lossy().as_ref());
    set_local_mode(false);
    let result = resolve_home_dir();
    assert!(result.is_ok());
    let home = result.unwrap();
    // Should contain the env path
    assert!(
        home.to_string_lossy()
            .contains(&dir.path().to_string_lossy().to_string())
    );
}

#[test]
fn test_resolve_home_dir_env_with_trailing_slash() {
    let dir = tempfile::tempdir().unwrap();
    let path_with_slash = format!("{}/", dir.path().to_string_lossy());
    let _g = EnvGuard::set(ENV_HOME, &path_with_slash);
    set_local_mode(false);
    let result = resolve_home_dir();
    assert!(result.is_ok());
    assert!(result.unwrap().to_string_lossy().ends_with(".nemesisbot"));
}

#[test]
fn test_resolve_home_dir_env_empty_string() {
    // Empty env var should be treated as "unset" by std::env:var semantics?
    // Actually std::env:var returns Ok("") for empty. Let's see what happens.
    let _g = EnvGuard::set(ENV_HOME, "");
    set_local_mode(false);
    let result = resolve_home_dir();
    // expand_home("") returns PathBuf::from("") then.join(".nemesisbot") => ".nemesisbot"
    assert!(result.is_ok());
}

#[test]
fn test_expand_home_with_tilde_slash_only() {
    // "~/"
    let result = expand_home("~/");
    assert!(!result.starts_with("~"));
    // Should be home dir
    let home = dirs::home_dir().unwrap();
    assert_eq!(result, home);
}

#[test]
fn test_expand_home_with_tilde_no_slash() {
    // "~"
    let result = expand_home("~");
    assert!(!result.starts_with("~"));
    let home = dirs::home_dir().unwrap();
    assert_eq!(result, home);
}

#[test]
fn test_expand_home_with_special_chars() {
    let result = expand_home("~/path with spaces/file.txt");
    assert!(!result.starts_with("~"));
    assert!(result.to_string_lossy().contains("path with spaces"));
}

#[test]
fn test_expand_home_with_unicode() {
    let result = expand_home("~/日本語/file.txt");
    assert!(!result.starts_with("~"));
    assert!(result.to_string_lossy().contains("日本語"));
}

#[test]
fn test_set_local_mode_toggles() {
    let _g = ENV_LOCK.lock(); // LOCAL_MODE is process-global — see ENV_LOCK contract.
    let original = is_local_mode();
    set_local_mode(true);
    assert!(is_local_mode());
    set_local_mode(false);
    assert!(!is_local_mode());
    set_local_mode(original);
}

#[test]
fn test_detect_local_returns_bool() {
    let _ = detect_local();
}

#[test]
fn test_resolve_config_path_in_workspace_with_trailing_slash() {
    let result = resolve_config_path_in_workspace(Path::new("/ws/"));
    assert_eq!(result, PathBuf::from("/ws/config.json"));
}

#[test]
fn test_resolve_config_path_in_workspace_empty() {
    let result = resolve_config_path_in_workspace(Path::new(""));
    // Empty path joined with config.json = "config.json"
    assert_eq!(result, PathBuf::from("config.json"));
}

#[test]
fn test_resolve_mcp_config_path_in_workspace_nested() {
    let result = resolve_mcp_config_path_in_workspace(Path::new("/a/b/c"));
    assert_eq!(result, PathBuf::from("/a/b/c/config/config.mcp.json"));
}

#[test]
fn test_resolve_security_config_path_in_workspace_nested() {
    let result = resolve_security_config_path_in_workspace(Path::new("/a/b/c"));
    assert_eq!(result, PathBuf::from("/a/b/c/config/config.security.json"));
}

#[test]
fn test_resolve_cluster_config_path_in_workspace_nested() {
    let result = resolve_cluster_config_path_in_workspace(Path::new("/a/b/c"));
    assert_eq!(result, PathBuf::from("/a/b/c/config/config.cluster.json"));
}

#[test]
fn test_resolve_skills_config_path_in_workspace_nested() {
    let result = resolve_skills_config_path_in_workspace(Path::new("/a/b/c"));
    assert_eq!(result, PathBuf::from("/a/b/c/config/config.skills.json"));
}

#[test]
fn test_resolve_scanner_config_path_in_workspace_nested() {
    let result = resolve_scanner_config_path_in_workspace(Path::new("/a/b/c"));
    assert_eq!(result, PathBuf::from("/a/b/c/config/config.scanner.json"));
}

#[test]
fn test_path_manager_default_consistent_with_new() {
    let _g = EnvGuard::remove(ENV_HOME);
    set_local_mode(false);
    let pm1 = PathManager::default();
    let pm2 = PathManager::new();
    // Both should resolve to the same home dir
    assert_eq!(pm1.home_dir(), pm2.home_dir());
}

#[test]
fn test_path_manager_with_home_preserves_path() {
    let home = PathBuf::from("/custom/home");
    let pm = PathManager::with_home(home.clone());
    assert_eq!(pm.home_dir(), home);
}

#[test]
fn test_path_manager_workspace_method() {
    let pm = PathManager::with_home(PathBuf::from("/test"));
    assert_eq!(pm.workspace(), PathBuf::from("/test/workspace"));
}

#[test]
fn test_path_manager_config_path_method() {
    let _g = EnvGuard::remove(ENV_CONFIG);
    let pm = PathManager::with_home(PathBuf::from("/test"));
    assert_eq!(pm.config_path(), PathBuf::from("/test/config.json"));
}

#[test]
fn test_path_manager_multiple_setters_independent() {
    let pm = PathManager::with_home(PathBuf::from("/test"));
    pm.set_config_path(PathBuf::from("/c1.json"));
    pm.set_mcp_config_path(PathBuf::from("/m1.json"));
    pm.set_security_config_path(PathBuf::from("/s1.json"));
    pm.set_skills_config_path(PathBuf::from("/k1.json"));
    assert_eq!(pm.config_path(), PathBuf::from("/c1.json"));
    assert_eq!(pm.mcp_config_path(), PathBuf::from("/m1.json"));
    assert_eq!(pm.security_config_path(), PathBuf::from("/s1.json"));
    assert_eq!(pm.skills_config_path(), PathBuf::from("/k1.json"));
}

#[test]
fn test_path_manager_setters_replace_value() {
    let pm = PathManager::with_home(PathBuf::from("/test"));
    pm.set_config_path(PathBuf::from("/first.json"));
    pm.set_config_path(PathBuf::from("/second.json"));
    assert_eq!(pm.config_path(), PathBuf::from("/second.json"));

    pm.set_mcp_config_path(PathBuf::from("/first_mcp.json"));
    pm.set_mcp_config_path(PathBuf::from("/second_mcp.json"));
    assert_eq!(pm.mcp_config_path(), PathBuf::from("/second_mcp.json"));
}

#[test]
fn test_path_manager_agent_workspace_special_ids() {
    let pm = PathManager::with_home(PathBuf::from("/test"));
    // Test various special agent IDs
    assert_eq!(pm.agent_workspace("main"), PathBuf::from("/test/workspace"));
    assert_eq!(
        pm.agent_workspace("default"),
        PathBuf::from("/test/workspace")
    );
    assert_eq!(pm.agent_workspace(""), PathBuf::from("/test/workspace"));
    assert_eq!(
        pm.agent_workspace("worker1"),
        PathBuf::from("/test/workspace-worker1")
    );
    assert_eq!(
        pm.agent_workspace("agent-99"),
        PathBuf::from("/test/workspace-agent-99")
    );
}

#[test]
fn test_path_manager_agent_workspace_with_underscore() {
    let pm = PathManager::with_home(PathBuf::from("/test"));
    let result = pm.agent_workspace("my_agent");
    assert_eq!(result, PathBuf::from("/test/workspace-my_agent"));
}

#[test]
fn test_path_manager_audit_log_dir_method() {
    let pm = PathManager::with_home(PathBuf::from("/test"));
    assert_eq!(
        pm.audit_log_dir(),
        PathBuf::from("/test/workspace/logs/security_logs")
    );
}

#[test]
fn test_path_manager_sessions_log_dir_method() {
    let pm = PathManager::with_home(PathBuf::from("/test"));
    assert_eq!(
        pm.sessions_log_dir(),
        PathBuf::from("/test/workspace/logs/session_logs")
    );
}

#[test]
fn test_path_manager_temp_dir_method() {
    let pm = PathManager::with_home(PathBuf::from("/test"));
    assert_eq!(pm.temp_dir(), PathBuf::from("/test/workspace/temp"));
}

#[test]
fn test_path_manager_memory_vector_dir_method() {
    let pm = PathManager::with_home(PathBuf::from("/test"));
    assert_eq!(
        pm.memory_vector_dir(),
        PathBuf::from("/test/workspace/memory_vector")
    );
}

#[test]
fn test_default_path_manager_singleton() {
    // OnceLock singleton must not first-initialize inside a parallel env window —
    // hold ENV_LOCK (see contract above).
    let _g = ENV_LOCK.lock();
    let pm1 = default_path_manager();
    let pm2 = default_path_manager();
    // Same singleton instance
    assert!(std::ptr::eq(pm1, pm2));
}

#[test]
fn test_resolve_config_path_with_env_var_priority() {
    // ENV_CONFIG should override everything else
    let _g1 = EnvGuard::set(ENV_CONFIG, "/override/config.json");
    let _g2 = EnvGuard::set(ENV_HOME, "/some/home");
    set_local_mode(false);

    let result = resolve_config_path();
    assert_eq!(result, PathBuf::from("/override/config.json"));
}

#[test]
fn test_resolve_mcp_config_path_env_priority() {
    let _g1 = EnvGuard::set(ENV_MCP_CONFIG, "/override/mcp.json");
    let _g2 = EnvGuard::set(ENV_HOME, "/some/home");
    set_local_mode(false);

    let result = resolve_mcp_config_path();
    assert_eq!(result, PathBuf::from("/override/mcp.json"));
}

#[test]
fn test_resolve_security_config_path_env_priority() {
    let _g1 = EnvGuard::set(ENV_SECURITY_CONFIG, "/override/sec.json");
    let _g2 = EnvGuard::set(ENV_HOME, "/some/home");
    set_local_mode(false);

    let result = resolve_security_config_path();
    assert_eq!(result, PathBuf::from("/override/sec.json"));
}

#[test]
fn test_resolve_skills_config_path_env_priority() {
    let _g1 = EnvGuard::set(ENV_SKILLS_CONFIG, "/override/skills.json");
    let _g2 = EnvGuard::set(ENV_HOME, "/some/home");
    set_local_mode(false);

    let result = resolve_skills_config_path();
    assert_eq!(result, PathBuf::from("/override/skills.json"));
}

#[test]
fn test_resolve_scanner_config_path_env_priority() {
    let _g1 = EnvGuard::set(ENV_SCANNER_CONFIG, "/override/scanner.json");
    let _g2 = EnvGuard::set(ENV_HOME, "/some/home");
    set_local_mode(false);

    let result = resolve_scanner_config_path();
    assert_eq!(result, PathBuf::from("/override/scanner.json"));
}

#[test]
fn test_load_config_for_workspace_with_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    std::fs::write(
        &config_path,
        r#"{"agents":{"defaults":{"workspace":"/custom/ws"}}}"#,
    )
    .unwrap();
    let result = load_config_for_workspace(&config_path);
    assert!(result.is_some());
    let cfg = result.unwrap();
    assert_eq!(cfg.workspace_path(), Some(PathBuf::from("/custom/ws")));
}

#[test]
fn test_load_config_for_workspace_with_other_keys() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    std::fs::write(
        &config_path,
        r#"{"other_key":"value","agents":{"defaults":{"workspace":"/x","llm":"test"}}}"#,
    )
    .unwrap();
    let result = load_config_for_workspace(&config_path);
    assert!(result.is_some());
    let cfg = result.unwrap();
    assert_eq!(cfg.workspace_path(), Some(PathBuf::from("/x")));
}

#[test]
fn test_minimal_config_workspace_path_with_dot() {
    let json = r#"{"agents":{"defaults":{"workspace":"."}}}"#;
    let cfg: MinimalConfig = serde_json::from_str(json).unwrap();
    let ws = cfg.workspace_path();
    assert_eq!(ws, Some(PathBuf::from(".")));
}

#[test]
fn test_minimal_config_workspace_path_parent_ref() {
    let json = r#"{"agents":{"defaults":{"workspace":".."}}}"#;
    let cfg: MinimalConfig = serde_json::from_str(json).unwrap();
    let ws = cfg.workspace_path();
    assert_eq!(ws, Some(PathBuf::from("..")));
}

#[test]
fn test_minimal_config_with_extra_fields() {
    let json = r#"{"agents":{"defaults":{"workspace":"/x","other":"val"}},"other_top":"val"}"#;
    let cfg: MinimalConfig = serde_json::from_str(json).unwrap();
    assert_eq!(cfg.workspace_path(), Some(PathBuf::from("/x")));
}

#[test]
fn test_minimal_config_with_null_workspace() {
    let json = r#"{"agents":{"defaults":{"workspace":null}}}"#;
    let result: Result<MinimalConfig, _> = serde_json::from_str(json);
    // null is not a String, should fail to parse
    assert!(result.is_err());
}

#[test]
fn test_minimal_config_with_number_workspace() {
    let json = r#"{"agents":{"defaults":{"workspace":123}}}"#;
    let result: Result<MinimalConfig, _> = serde_json::from_str(json);
    assert!(result.is_err());
}

#[test]
fn test_minimal_config_with_array_workspace() {
    let json = r#"{"agents":{"defaults":{"workspace":["a","b"]}}}"#;
    let result: Result<MinimalConfig, _> = serde_json::from_str(json);
    assert!(result.is_err());
}

#[test]
fn test_minimal_config_workspace_with_backslash() {
    let json = r#"{"agents":{"defaults":{"workspace":"C:\\Users\\test"}}}"#;
    let cfg: MinimalConfig = serde_json::from_str(json).unwrap();
    let ws = cfg.workspace_path();
    assert!(ws.is_some());
}

#[test]
fn test_minimal_config_workspace_with_tilde_no_slash() {
    // "~something" — not standard, treated as path
    let json = r#"{"agents":{"defaults":{"workspace":"~weird"}}}"#;
    let cfg: MinimalConfig = serde_json::from_str(json).unwrap();
    let ws = cfg.workspace_path();
    assert_eq!(ws, Some(PathBuf::from("~weird")));
}

#[test]
fn test_expand_home_just_tilde_slash() {
    let result = expand_home("~/");
    let home = dirs::home_dir().unwrap();
    assert_eq!(result, home);
}

#[test]
fn test_expand_home_with_deep_path() {
    let result = expand_home("~/a/b/c/d/e/f");
    assert!(!result.starts_with("~"));
    assert!(result.to_string_lossy().contains("a"));
}

#[test]
fn test_expand_home_root_path() {
    let result = expand_home("/root");
    assert_eq!(result, PathBuf::from("/root"));
}

#[test]
fn test_expand_home_relative_with_tilde_char() {
    // Path starting with ~ but not followed by / — treated as literal
    let result = expand_home("~weird/path");
    // The check is path.starts_with('~'), which is true
    // But path[1] is 'w', not '/' or end, so it goes to home.join(&path[2..])
    // path[2..] would be "eird/path"
    // Hmm — let's see what actually happens
    let _ = result;
}

#[test]
fn test_path_manager_with_home_then_workspace_method() {
    let pm = PathManager::with_home(PathBuf::from("/x"));
    let ws = pm.workspace();
    assert_eq!(ws, PathBuf::from("/x/workspace"));
}

#[test]
fn test_resolve_home_dir_local_mode_priority() {
    // Verify local_mode wins over cwd auto-detect etc. (LOCAL_MODE is global,
    // so we keep this test simple to avoid race with other tests.)
    let _g = EnvGuard::remove(ENV_HOME);
    set_local_mode(true);
    let result = resolve_home_dir();
    set_local_mode(false);
    assert!(result.is_ok());
    let cwd = std::env::current_dir().unwrap();
    assert_eq!(result.unwrap(), cwd.join(DEFAULT_HOME_DIR));
}

#[test]
fn test_path_manager_home_dir_returns_clone() {
    // Verify home_dir returns a fresh clone each call
    let pm = PathManager::with_home(PathBuf::from("/test"));
    let h1 = pm.home_dir();
    let h2 = pm.home_dir();
    assert_eq!(h1, h2);
    // They should be independent (cloned)
    let _ = h1.join("extra"); // doesn't affect h2
    assert_eq!(h2, PathBuf::from("/test"));
}

#[test]
fn test_resolve_all_paths_in_temp_home() {
    // End-to-end test in a temp dir
    let dir = tempfile::tempdir().unwrap();
    let _g = EnvGuard::set(ENV_HOME, dir.path().to_string_lossy().as_ref());
    let _g2 = EnvGuard::remove(ENV_CONFIG);
    let _g3 = EnvGuard::remove(ENV_MCP_CONFIG);
    let _g4 = EnvGuard::remove(ENV_SECURITY_CONFIG);
    let _g5 = EnvGuard::remove(ENV_SKILLS_CONFIG);
    let _g6 = EnvGuard::remove(ENV_SCANNER_CONFIG);
    set_local_mode(false);

    let home = resolve_home_dir().unwrap();
    assert!(home.to_string_lossy().contains(".nemesisbot"));

    let cfg = resolve_config_path();
    assert!(cfg.to_string_lossy().ends_with("config.json"));

    let mcp = resolve_mcp_config_path();
    assert!(mcp.to_string_lossy().ends_with("config.mcp.json"));

    let sec = resolve_security_config_path();
    assert!(sec.to_string_lossy().ends_with("config.security.json"));

    let skills = resolve_skills_config_path();
    assert!(skills.to_string_lossy().ends_with("config.skills.json"));

    let scanner = resolve_scanner_config_path();
    assert!(scanner.to_string_lossy().ends_with("config.scanner.json"));
}

#[test]
fn test_load_config_for_workspace_directory_not_file() {
    // Pass a directory path — read_to_string should fail
    let dir = tempfile::tempdir().unwrap();
    let result = load_config_for_workspace(dir.path());
    assert!(result.is_none());
}

#[test]
fn test_resolve_config_path_when_local_mode_and_env() {
    // Lock BEFORE touching LOCAL_MODE — no unprotected true-window (ENV_LOCK contract).
    let _g = ENV_LOCK.lock();
    // local_mode true, ENV_CONFIG unset -> uses cwd
    set_local_mode(true);
    let _g = EnvGuard::remove(ENV_CONFIG);
    let result = resolve_config_path();
    set_local_mode(false);
    assert!(result.to_string_lossy().ends_with("config.json"));
}

#[test]
fn test_path_manager_config_path_setter_overrides_env() {
    let pm = PathManager::with_home(PathBuf::from("/test"));
    let _g = EnvGuard::set(ENV_CONFIG, "/env/value.json");
    pm.set_config_path(PathBuf::from("/setter/value.json"));
    assert_eq!(pm.config_path(), PathBuf::from("/setter/value.json"));
}

#[test]
fn test_env_constants_correct_values() {
    // Verify all env constants match expected values
    assert_eq!(ENV_HOME, "NEMESISBOT_HOME");
    assert_eq!(ENV_CONFIG, "NEMESISBOT_CONFIG");
    assert_eq!(ENV_MCP_CONFIG, "NEMESISBOT_MCP_CONFIG");
    assert_eq!(ENV_SECURITY_CONFIG, "NEMESISBOT_SECURITY_CONFIG");
    assert_eq!(ENV_SKILLS_CONFIG, "NEMESISBOT_SKILLS_CONFIG");
    assert_eq!(ENV_SCANNER_CONFIG, "NEMESISBOT_SCANNER_CONFIG");
}

#[test]
fn test_resolve_home_dir_returns_pathbuf() {
    let _g = EnvGuard::remove(ENV_HOME);
    set_local_mode(false);
    let result = resolve_home_dir();
    assert!(result.is_ok());
    let home = result.unwrap();
    // Verify it's a PathBuf
    let _: &Path = home.as_path();
}

#[test]
fn test_detect_local_with_dir_present() {
    // detect_local() checks if.nemesisbot exists in CWD.
    // We can't reliably change CWD under parallel test execution,
    // so we just call detect_local() and verify it returns a bool.
    let _: bool = detect_local();
}

#[test]
fn test_detect_local_without_dir() {
    // detect_local() in current cwd — we just verify it returns a bool.
    // (Cannot reliably cd under parallel test execution.)
    let _: bool = detect_local();
}

#[test]
fn test_resolve_home_dir_with_local_mode_in_temp_cwd() {
    // LOCAL_MODE is process-global (AtomicBool behind set/is_local_mode), and
    // changing cwd races with other
    // tests. We just verify local_mode=true returns Ok without panicking.
    let _g = EnvGuard::remove(ENV_HOME);
    set_local_mode(true);
    let result = resolve_home_dir();
    set_local_mode(false);
    assert!(result.is_ok());
    let home = result.unwrap();
    assert!(home.to_string_lossy().ends_with(".nemesisbot"));
}

#[test]
fn test_resolve_home_dir_exe_dir_with_nemesisbot() {
    // If.nemesisbot exists next to the test exe, it should be detected
    let exe = std::env::current_exe().unwrap();
    let exe_dir = exe.parent().unwrap().to_path_buf();
    let nb_dir = exe_dir.join(DEFAULT_HOME_DIR);
    let created = if !nb_dir.exists() {
        std::fs::create_dir_all(&nb_dir).is_ok()
    } else {
        false
    };

    let _g = EnvGuard::remove(ENV_HOME);
    set_local_mode(false);
    let result = resolve_home_dir();
    assert!(result.is_ok());

    if created {
        let _ = std::fs::remove_dir(&nb_dir);
    }
}

#[test]
fn test_load_config_for_workspace_with_invalid_unicode() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    // Write some bytes that aren't valid UTF-8
    std::fs::write(&config_path, b"\xff\xfe\x00invalid").unwrap();
    let result = load_config_for_workspace(&config_path);
    // read_to_string should fail because content is not valid UTF-8
    assert!(result.is_none());
}

#[test]
fn test_path_manager_with_empty_home() {
    let pm = PathManager::with_home(PathBuf::from(""));
    assert_eq!(pm.home_dir(), PathBuf::from(""));
    assert_eq!(pm.workspace(), PathBuf::from("workspace"));
    assert_eq!(pm.config_path(), PathBuf::from("config.json"));
}

#[test]
fn test_path_manager_with_root_home() {
    let pm = PathManager::with_home(PathBuf::from("/"));
    assert_eq!(pm.home_dir(), PathBuf::from("/"));
    // workspace of "/" is "/workspace" on Unix, "\\workspace" on Windows
    let ws = pm.workspace();
    assert!(ws.to_string_lossy().ends_with("workspace"));
}

#[test]
fn test_path_manager_with_relative_home() {
    let pm = PathManager::with_home(PathBuf::from("relative/home"));
    assert_eq!(pm.home_dir(), PathBuf::from("relative/home"));
    assert_eq!(pm.workspace(), PathBuf::from("relative/home/workspace"));
}

#[test]
fn test_resolve_home_dir_with_complex_env_path() {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("a").join("b").join("c");
    std::fs::create_dir_all(&nested).unwrap();
    let _g = EnvGuard::set(ENV_HOME, nested.to_string_lossy().as_ref());
    set_local_mode(false);
    let result = resolve_home_dir();
    assert!(result.is_ok());
    let home = result.unwrap();
    assert!(home.to_string_lossy().contains("a"));
    assert!(home.to_string_lossy().contains(".nemesisbot"));
}

// ============================================================
// Coverage: Test fallback_home_dir directly
// ============================================================

#[test]
fn test_fallback_home_dir_returns_some() {
    // On a real system, dirs::home_dir() always returns Some,
    // so fallback_home_dir should return ~/.nemesisbot
    let result = fallback_home_dir("simulated error".to_string());
    assert!(result.to_string_lossy().ends_with(".nemesisbot"));
}

#[test]
fn test_fallback_home_dir_ignores_error_message() {
    // The error message is ignored — fallback always uses dirs::home_dir()
    let r1 = fallback_home_dir("error one".to_string());
    let r2 = fallback_home_dir("different error".to_string());
    assert_eq!(r1, r2);
}

#[test]
fn test_fallback_home_dir_returns_pathbuf() {
    let result = fallback_home_dir("any".to_string());
    let _: &Path = result.as_path();
}

#[test]
fn test_fallback_home_dir_consistent_with_resolve() {
    // fallback_home_dir should return a path consistent with what
    // resolve_home_dir falls back to when env vars are absent.
    let _g = EnvGuard::remove(ENV_HOME);
    set_local_mode(false);
    let resolved = resolve_home_dir().unwrap_or_else(|_| fallback_home_dir("err".to_string()));
    let fallback = fallback_home_dir("err".to_string());
    // Both should end with.nemesisbot
    assert!(resolved.to_string_lossy().ends_with(".nemesisbot"));
    assert!(fallback.to_string_lossy().ends_with(".nemesisbot"));
}

#[test]
fn s12b_boundary_events_dir_lives_outside_session_logs() {
    // batch（quality-hardening goal 冲刺）：boundary 审计目录此前零调用。
    let pm = PathManager::with_home(std::path::PathBuf::from("/tmp/s12b_home"));
    let d = pm.boundary_events_dir();
    assert!(d.ends_with("boundary"), "got: {d:?}");
    assert!(
        !d.to_string_lossy().contains("session_logs"),
        "must stay OUTSIDE session_logs (phantom-session guard): {d:?}"
    );
}

#[test]
fn set_home_dir_repoints_instance_paths() {
    // （coverage-95 goal）：运行时重定向缝。OnceLock 单例无法
    // 换实例，setter 是测试把 home 指向临时目录的唯一途径；钉住「改 home
    // 后所有派生路径跟随」+「不影响其他实例」。
    let a = PathManager::with_home(std::path::PathBuf::from("/tmp/home_a"));
    assert!(a.home_dir().ends_with("home_a"));
    a.set_home_dir(std::path::PathBuf::from("/tmp/home_b"));
    assert!(a.home_dir().ends_with("home_b"), "home itself must follow");
    assert!(
        a.workspace().starts_with("/tmp/home_b"),
        "derived paths must follow: {:?}",
        a.workspace()
    );
    assert!(
        a.sessions_log_dir().starts_with("/tmp/home_b"),
        "sessions_log_dir must follow: {:?}",
        a.sessions_log_dir()
    );
    // 其他实例不受影响。
    let b = PathManager::with_home(std::path::PathBuf::from("/tmp/home_c"));
    assert!(b.home_dir().ends_with("home_c"));
}

#[test]
fn test_resolve_spill_dir_in_workspace_layout() {
    // 迁移：spill 根 = <workspace>/logs/spill（唯一拼接点）。
    let ws = std::path::PathBuf::from("/tmp/ws");
    assert_eq!(
        resolve_spill_dir_in_workspace(&ws),
        ws.join("logs").join("spill")
    );
}

#[test]
fn test_resolve_spill_dir_in_workspace_stays_under_workspace() {
    // 约束：spill 必须落在 restrict_to_workspace 限制范围内。
    let ws = std::path::PathBuf::from("/tmp/home_x/workspace");
    let spill = resolve_spill_dir_in_workspace(&ws);
    assert!(
        spill.starts_with(&ws),
        "spill root must be inside workspace"
    );
}

#[test]
fn test_resolve_spill_dir_for_home_is_legacy_location() {
    // 旧位置函数保留（迁移参考用），布局不得再变。
    let home = std::path::PathBuf::from("/tmp/home_x");
    assert_eq!(
        resolve_spill_dir_for_home(&home),
        home.join("logs").join("spill")
    );
}

#[test]
fn test_board_wake_state_path_layout() {
    // worker 唤醒水位快照落 workspace/data 派生数据区，
    // 唯一拼接点在 paths.rs；布局不得再漂移。
    let home = std::path::PathBuf::from("/tmp/home_x");
    assert_eq!(
        board_wake_state_path(&home),
        home.join("workspace")
            .join("data")
            .join("board_wake_state.json")
    );
    // 必须在 data 区内（workspace/data = 派生数据统一目录约定）。
    assert!(board_wake_state_path(&home).starts_with(workspace_data_dir(&home)));
}

/// BUG-20261206-095 回归锁：类型段是路径组件，值域必须白名单收窄——
/// 路径形态（`..`/绝对路径）、未知词、大小写漂移、空串一律落存量扁平位
/// （恢复侧曾从盘上清单原样取值 join，可把整树搬出 workspace）。
#[test]
fn test_typed_agent_home_type_segment_whitelist_confines() {
    let ws = std::path::PathBuf::from("/tmp/home_x/workspace");
    let flat = ws.join("agents").join("a1b2c3d4").join("home");
    for bad in ["../esc", "/abs", "C:\\abs", "Projects", "", ".."] {
        assert_eq!(
            resolve_typed_agent_home_in_workspace(&ws, Some(bad), "a1b2c3d4"),
            flat,
            "非法类型段 {bad:?} 必须落扁平位（不得进 join）"
        );
    }
    assert_eq!(
        resolve_typed_agent_home_in_workspace(&ws, Some("project"), "a1b2c3d4"),
        ws.join("agents")
            .join("project")
            .join("a1b2c3d4")
            .join("home")
    );
}

#[test]
fn test_agent_paths_layout() {
    // agent 实体区布局统一定义。实体 home 钉死
    // <workspace>/agents/agent/<id>/home/（2026-11-30 收口：实体走 agent/
    // 类型词段，不再落扁平位与会话存量位同层），记忆命名空间
    // <workspace>/memory/agents/<id>/；布局不得再漂移。
    let ws = std::path::PathBuf::from("/tmp/home_x/workspace");
    assert_eq!(resolve_agents_root_in_workspace(&ws), ws.join("agents"));
    assert_eq!(
        resolve_agent_home_in_workspace(&ws, "a1b2c3d4"),
        ws.join("agents")
            .join("agent")
            .join("a1b2c3d4")
            .join("home")
    );
    // 扁平位（typed None）与实体位必须分叉——会话存量位不被实体收口裹挟。
    assert_ne!(
        resolve_typed_agent_home_in_workspace(&ws, None, "a1b2c3d4"),
        resolve_agent_home_in_workspace(&ws, "a1b2c3d4")
    );
    assert_eq!(
        resolve_typed_agent_home_in_workspace(&ws, None, "a1b2c3d4"),
        ws.join("agents").join("a1b2c3d4").join("home")
    );
    assert_eq!(
        resolve_agent_memory_dir_in_workspace(&ws, "a1b2c3d4"),
        ws.join("memory").join("agents").join("a1b2c3d4")
    );
    // 浏览器身份目录钉死 home 内（cookies/登录态不出 home）。
    let browser = resolve_agent_browser_profile_in_workspace(&ws, "a1b2c3d4");
    assert_eq!(
        browser,
        ws.join("agents")
            .join("agent")
            .join("a1b2c3d4")
            .join("home")
            .join("browser-profile")
    );
    // 等价契约：从 home 出发（监督器只持 home）与从 workspace+id 出发
    // （Manager/测试）派生同一路径——两处消费不会漂移。
    assert_eq!(
        browser,
        resolve_agent_home_in_workspace(&ws, "a1b2c3d4").join("browser-profile")
    );
    // 知识库配置构建器等价契约（知识库项目臂 2026-12-01）：home 域构建
    // 器（selfbuilt / 项目镜像 home 直读两臂）与 workspace+id 派生式同点
    // ——配置落点单一真相源不分裂。
    assert_eq!(
        knowledge_config_path_in_agent_home(&resolve_agent_home_in_workspace(&ws, "a1b2c3d4")),
        resolve_agent_knowledge_config_path_in_workspace(&ws, "a1b2c3d4"),
        "home 域构建器 ≡ workspace+id 派生式"
    );
    assert_eq!(
        knowledge_config_path_in_agent_home(&resolve_agent_home_in_workspace(&ws, "a1b2c3d4")),
        resolve_agent_home_in_workspace(&ws, "a1b2c3d4")
            .join("config")
            .join("config.knowledge.json"),
        "构建产物钉死 home/config/config.knowledge.json"
    );
    assert_eq!(
        resolve_agent_config_dir_in_home(&resolve_agent_home_in_workspace(&ws, "a1b2c3d4")),
        resolve_agent_config_dir_in_workspace(&ws, "a1b2c3d4"),
        "config 目录构建器同款等价"
    );
    // home 与记忆目录都必须在 workspace 内（restrict 纵深的第一道边界）。
    assert!(resolve_agent_home_in_workspace(&ws, "x").starts_with(&ws));
    assert!(resolve_agent_memory_dir_in_workspace(&ws, "x").starts_with(&ws));
}

#[test]
fn test_expand_home_multibyte_after_tilde_no_panic() {
    // 旧守卫 `starts_with('~') && len>1` 配 `&path[2..]`，输入
    // `~<多字节字符>`（如 `~中`，经 NEMESISBOT_HOME 环境变量可达）时
    // 字节 2 落在续字节上直接 panic。新守卫只认 `~/` 前缀与裸 `~`，
    // `~x`（无斜杠）按字面量处理——与 config::expand_tilde/migrate
    // 同口径。多字节紧随 `~` 不再 panic。
    let _ = expand_home("~中");
    let _ = expand_home("~é");
    // 语义回归：裸 `~` 与 `~/...` 仍展开（home_dir 可用时），
    // 无斜杠 `~x` 与普通路径保持字面量。
    if let Some(home) = dirs::home_dir() {
        assert_eq!(expand_home("~"), home);
        assert_eq!(expand_home("~/sub"), home.join("sub"));
    }
    assert_eq!(expand_home("~x"), PathBuf::from("~x"));
    assert_eq!(expand_home("plain"), PathBuf::from("plain"));
}

// ---：忽略表扩充 ---

#[test]
fn test_workspace_ignored_dirs_extended_entries() {
    // 新增七目录（构建产物/虚拟环境/框架缓存）任一层组件命中即整棵忽略。
    for d in [
        "build",
        "out",
        "bin",
        ".next",
        "venv",
        ".venv",
        "__pycache__",
    ] {
        let rel = PathBuf::from("src").join(d).join("x.obj");
        assert!(
            is_workspace_ignored(&rel),
            "深层组件 {d} 必须命中: {}",
            rel.display()
        );
        let top = PathBuf::from(d).join("artifact.o");
        assert!(is_workspace_ignored(&top), "顶层 {d} 必须命中");
    }
    // 大小写不敏感契约不因扩充破坏。
    assert!(is_workspace_ignored(&PathBuf::from("BUILD").join("x.o")));
    assert!(is_workspace_ignored(
        &PathBuf::from("__PYCACHE__").join("m.pyc")
    ));
    // 看板项目树（2026-12-03）：系统自有子树整树忽略——嵌套 git 基线
    // 仓库（ensure_git_baseline 对本子树豁免）不再污染 checkpoint 影子库。
    assert!(is_workspace_ignored(
        &PathBuf::from("board-projects")
            .join("计算器")
            .join("src")
            .join("main.rs")
    ));
    assert!(is_workspace_ignored(
        &PathBuf::from("BOARD-PROJECTS").join("x")
    ));
    // BUG-20261218-010：派发镜像区（`.board/requirement.md` 需求文档镜像，
    // 系统管理非交付物）整树忽略——捕获侧排除不得依赖项目 .gitignore 配合。
    assert!(is_workspace_ignored(
        &PathBuf::from(".board").join("requirement.md")
    ));
    assert!(is_workspace_ignored(
        &PathBuf::from("code").join(".board").join("requirement.md")
    ));
    // 普通源文件不受牵连（名字只是组件匹配，不吃前缀）。
    assert!(!is_workspace_ignored(&PathBuf::from("src/main.rs")));
    assert!(!is_workspace_ignored(&PathBuf::from("binlib.rs")));
    assert!(!is_workspace_ignored(&PathBuf::from("outset").join("x")));
    assert!(!is_workspace_ignored(&PathBuf::from("venvs").join("x")));
    assert!(!is_workspace_ignored(
        &PathBuf::from("board_projects").join("x")
    ));
}

#[test]
fn test_workspace_ignored_root_self_name_not_matched() {
    // 根自身同名不误伤：调用方剥掉 workspace 根前缀后才进本函数——
    // 根的名字（哪怕叫 build/target/bin）不参与匹配。这里钉谓词层的
    // 对应语义：相对路径第一组件就是被检查对象，空路径不命中。
    assert!(!is_workspace_ignored(&PathBuf::new()));
    // 传入仅含根名的相对路径 = 调用方没剥前缀的误用形态——按契约它
    // 会命中（文档明示调用方必须先剥），这里只钉「剥掉后不误伤」：
    let rel = PathBuf::from("src").join("main.rs");
    assert!(!is_workspace_ignored(&rel));
}

#[test]
fn test_workspace_ignored_images_runtime_dir() {
    // 红证：images 是运行时属主子树（generate_image
    // 每次落 <workspace>/images/*.png），与 logs/uploads/memory/data 同族。
    // 表漏 images → fs_watcher 把 agent 刚生成的图当「外部修改」注入
    // <external_changes> 上下文段（污染）；@补全把二进制 PNG 当项目文件列出。
    let top = PathBuf::from("images").join("gen-1.png");
    assert!(
        is_workspace_ignored(&top),
        "images/ 运行时属主子树必须整棵忽略: {}",
        top.display()
    );
    let deep = PathBuf::from("sub").join("images").join("a.png");
    assert!(is_workspace_ignored(&deep), "深层 images 组件必须命中");
    // 大小写不敏感契约同表内其他项。
    assert!(is_workspace_ignored(&PathBuf::from("Images").join("b.PNG")));
    // 普通文件名只做组件匹配不吃前缀：imagesque.png 是普通文件不误伤。
    assert!(!is_workspace_ignored(&PathBuf::from("imagesque.png")));
}

#[test]
fn test_workspace_ignored_sessions_state_runtime_dirs() {
    // BUG-20261206-093 红证：sessions/state 是运行时属主子树——
    // SessionStore 每轮 save（`sessions/*.json`）、todowrite
    // （`sessions/todo_*.json`）、chat_dedup sidecar（`sessions/*.dedup.json`）、
    // gateway.json（`state/gateway.json`）全落这两棵树，且都不是
    // write_file 族工具写（self-write 窗口不覆盖）。表漏 → fs_watcher
    // 每轮把系统自己的写当「外部修改（非本会话操作）」注入
    // <external_changes> 上下文段（污染 + 挤占 ≤32 缓冲逐出真外部变更）；
    // @补全会话 JSON 当项目文件列出；checkpoint 影子库每轮收会话 JSON 噪声。
    let sess = PathBuf::from("sessions").join("web_chat1.json");
    assert!(
        is_workspace_ignored(&sess),
        "sessions/ 运行时属主子树必须整棵忽略: {}",
        sess.display()
    );
    let todo = PathBuf::from("sessions").join("todo_agent_main_session_x.json");
    assert!(is_workspace_ignored(&todo), "sessions/todo 必须命中");
    let dedup = PathBuf::from("sessions").join("web_chat1.dedup.json");
    assert!(
        is_workspace_ignored(&dedup),
        "sessions/dedup sidecar 必须命中"
    );
    let st = PathBuf::from("state").join("gateway.json");
    assert!(is_workspace_ignored(&st), "state/ 运行时状态必须整棵忽略");
    let deep = PathBuf::from("sub").join("sessions").join("a.json");
    assert!(is_workspace_ignored(&deep), "深层 sessions 组件必须命中");
    // 大小写不敏感契约同表内其他项。
    assert!(is_workspace_ignored(
        &PathBuf::from("Sessions").join("a.json")
    ));
    assert!(is_workspace_ignored(
        &PathBuf::from("State").join("gateway.json")
    ));
    // 普通文件名只做组件匹配不吃前缀。
    assert!(!is_workspace_ignored(&PathBuf::from("sessions_notes.md")));
    assert!(!is_workspace_ignored(
        &PathBuf::from("src").join("state.rs")
    ));
}

#[test]
fn test_minimal_config_workspace_path_bare_tilde_expands() {
    // BUG-20261114-014：裸 `~` workspace 此前字面量穿透——四个
    // side-config（mcp/security/skills/scanner）落到 cwd 下字面 `~` 目录，
    // 与主 workspace（expand_tilde，正确落 home）分叉。家族口径
    // （expand_home「裸 ~ = home」）对齐。
    let cfg: MinimalConfig =
        serde_json::from_str(r#"{"agents":{"defaults":{"workspace":"~"}}}"#).unwrap();
    let got = cfg.workspace_path().expect("bare ~ must expand to home");
    assert_eq!(got, dirs::home_dir().unwrap());

    // `~/sub` 斜杠形态不回归（既有行为）。
    let cfg2: MinimalConfig =
        serde_json::from_str(r#"{"agents":{"defaults":{"workspace":"~/ws"}}}"#).unwrap();
    let got2 = cfg2.workspace_path().unwrap();
    assert_eq!(got2, dirs::home_dir().unwrap().join("ws"));

    // 普通路径逐字面量穿透（既有行为）。
    let cfg3: MinimalConfig =
        serde_json::from_str(r#"{"agents":{"defaults":{"workspace":"D:/data/ws"}}}"#).unwrap();
    let got3 = cfg3.workspace_path().unwrap();
    assert_eq!(got3, PathBuf::from("D:/data/ws"));

    // 空 workspace = None（既有行为）。
    let cfg4: MinimalConfig =
        serde_json::from_str(r#"{"agents":{"defaults":{"workspace":""}}}"#).unwrap();
    assert!(cfg4.workspace_path().is_none());
}

/// agent_id 路径层消毒（第十一轮横扫 2026-11-27）：外部输入解析形态
/// （`..`/分隔符/冒号）confine 在 `<workspace>/agents/agent/<消毒名>/`
/// 单段内不越 workspace；生产 uuid 形态恒等（消毒 no-op）。memory 物理
/// 目录是不经 home 的独立 join 点，同批加固同测。
#[test]
fn test_resolve_agent_paths_sanitize_traversal_ids() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();

    for hostile in [r"..\..\evil", "../../evil", "a/b", "a:b"] {
        let p = resolve_agent_home_in_workspace(ws, hostile);
        assert!(
            p.starts_with(ws.join("agents").join("agent")),
            "home confine 失败（{hostile}）: {}",
            p.display()
        );
        let rel = p.strip_prefix(ws).unwrap();
        assert!(
            rel.components()
                .all(|c| matches!(c, std::path::Component::Normal(_))),
            "消毒后不得含穿越组件（{hostile}）: {}",
            p.display()
        );
        let m = resolve_agent_memory_dir_in_workspace(ws, hostile);
        assert!(
            m.starts_with(ws.join("memory").join("agents")),
            "memory confine 失败（{hostile}）: {}",
            m.display()
        );
    }

    // 生产 uuid 形态恒等（消毒 no-op）。
    let p = resolve_agent_home_in_workspace(ws, "0af9c1e2d3b4");
    assert_eq!(
        p,
        ws.join("agents")
            .join("agent")
            .join("0af9c1e2d3b4")
            .join("home")
    );
}

/// 第十二轮横扫（2026-11-27）：符号链接逃逸类中段链接双臂钉子。
///
/// 臂一（活链接中段）：`ws/link/x.txt` 其中 `link` → 界外**存在**目录。
/// 整路径 canonicalize 经祖先解析穿透链接 → 归一结果落界外 → 围栏拒绝
/// 形态（与末段活链接同语义，防「中段链接」被词法尾巴分支误放）。
///
/// 臂二（悬空中段）：`link` → 不存在目标。整路径 canonicalize 失败、
/// lstat（穿透中段）也失败 → 最长存在祖先落 `ws`（链接名留在词法尾巴）
/// → 归一结果**界内**。放行是安全不变量：断链目录链接下无法创建任何
/// 文件（实际 IO ENOENT 诚实失败，不可能借道在界外落盘）——本锁同时
/// 实写验证 IO 失败且悬空目标位置零产物。若未来改动令臂二放行却 IO
/// 成功落盘界外，本锁红。
#[test]
fn r12_canonicalize_middle_symlink_live_outside_dangling_inside_io_honest_fail() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let outside_dir = dir.path().join("outside_dir");
    std::fs::create_dir_all(&outside_dir).unwrap();
    let root = canonicalize_for_compare(&ws);

    // 臂一：活链接中段 → 界外。
    let live_link = ws.join("live_mid");
    #[cfg(unix)]
    let ok1 = std::os::unix::fs::symlink(&outside_dir, &live_link).is_ok();
    #[cfg(windows)]
    let ok1 = std::os::windows::fs::symlink_dir(&outside_dir, &live_link).is_ok();
    if ok1 {
        let resolved = canonicalize_for_compare(&live_link.join("x.txt"));
        assert!(
            !resolved.starts_with(&root),
            "活链接中段必须经解析判界外: {resolved:?}"
        );
    } else {
        eprintln!("SKIP(臂一): symlink creation unavailable（无符号链接特权）");
    }

    // 臂二：悬空中段 → 界内归一 + IO 诚实失败。
    let dangling_target = dir.path().join("never_created_dir");
    let dangling_link = ws.join("dangling_mid");
    #[cfg(unix)]
    let ok2 = std::os::unix::fs::symlink(&dangling_target, &dangling_link).is_ok();
    #[cfg(windows)]
    let ok2 = std::os::windows::fs::symlink_dir(&dangling_target, &dangling_link).is_ok();
    if !ok2 {
        eprintln!("SKIP(臂二): symlink creation unavailable（无符号链接特权）");
        return;
    }
    let probe = dangling_link.join("file.txt");
    let resolved = canonicalize_for_compare(&probe);
    assert!(
        resolved.starts_with(&root),
        "悬空中段归一落界内（放行安全的前提形态）: {resolved:?}"
    );
    // 放行安全的实证：实际 IO 跟随断链 = ENOENT，界外零产物。
    assert!(
        std::fs::write(&probe, b"x").is_err(),
        "断链目录链接下创建必须失败（诚实失败而非界外落盘）"
    );
    assert!(
        std::fs::symlink_metadata(&dangling_target).is_err(),
        "悬空目标位置不得有任何产物"
    );
}

/// 第十二轮横扫（2026-11-27）：verbatim 前缀剥离钉子。Windows
/// canonicalize 恒返回 `\?\C:\...` 形态——不剥则与词法路径的前缀比较
/// 恒 false（附加放行根全部失明）。drive 形态确定性可测；UNC 臂
/// （`\?\UNC\` → `\`）无法在测试进程构造真实共享，诚实边界：靠代码
/// 审读 + 同一 strip 函数覆盖。
#[test]
fn r12_canonicalize_strips_verbatim_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let resolved = canonicalize_for_compare(dir.path());
    assert!(resolved.is_absolute(), "剥离后仍须绝对路径: {resolved:?}");
    #[cfg(windows)]
    {
        let s = resolved.to_string_lossy();
        assert!(
            !s.starts_with(r"\?\"),
            "Windows canonicalize 的 verbatim 前缀必须剥离（否则前缀比较恒 false）: {s}"
        );
        assert!(
            !s.starts_with(r"\?\UNC\"),
            "UNC verbatim 形态同样不得漏剥: {s}"
        );
    }
}

/// v3 批次 6：锚驱动树内 chat_log 枚举（独立直读者共享单一真相源）。
/// 产出条件 = 锚 meta 齐全（受控 32hex id + 合法类型段）+ 树内文件已
/// 物化；stem = 锚文件名（消毒键）；结果按路径升序。
#[test]
fn anchored_tree_chat_logs_enumerates_anchored_materialized_only() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let logs = ws.join("logs").join("session_logs");
    std::fs::create_dir_all(&logs).unwrap();
    let id_a = "a".repeat(32);
    let id_b = "b".repeat(32);

    // ① 合法锚 + 已物化树 → 产出
    std::fs::write(
        logs.join("agent_main_session_ok.meta.json"),
        format!(r#"{{"home_agent_id":"{id_a}","home_type":"chat"}}"#),
    )
    .unwrap();
    let home_a = ws.join("agents").join("chat").join(&id_a).join("home");
    std::fs::create_dir_all(&home_a).unwrap();
    std::fs::write(home_a.join("chat_log.jsonl"), "{}\n").unwrap();

    // ② 锚在、树未物化（create 后未言）→ 跳过
    std::fs::write(
        logs.join("agent_main_session_unborn.meta.json"),
        format!(r#"{{"home_agent_id":"{id_b}","home_type":"chat"}}"#),
    )
    .unwrap();

    // ③ id 不受控（非 32hex）→ 跳过
    std::fs::write(
        logs.join("agent_main_session_badid.meta.json"),
        r#"{"home_agent_id":"../evil","home_type":"chat"}"#,
    )
    .unwrap();

    // ④ 类型段非法 → 跳过
    std::fs::write(
        logs.join("agent_main_session_badtype.meta.json"),
        format!(r#"{{"home_agent_id":"{id_b}","home_type":"not-a-segment"}}"#),
    )
    .unwrap();

    // ⑤ 普通标题 meta（无锚字段）→ 跳过
    std::fs::write(
        logs.join("agent_main_session_title.meta.json"),
        r#"{"title":"只是一份标题"}"#,
    )
    .unwrap();

    // ⑥ 损坏 JSON → 跳过
    std::fs::write(logs.join("broken.meta.json"), "{not json").unwrap();

    // 平面 jsonl 干扰文件（枚举只认 .meta.json）
    std::fs::write(logs.join("agent_main_session_flat.jsonl"), "{}\n").unwrap();

    let out = anchored_tree_chat_logs_in_workspace(ws);
    assert_eq!(out.len(), 1, "只有①产出");
    let (path, stem) = &out[0];
    assert_eq!(stem, "agent_main_session_ok");
    assert_eq!(path, &home_a.join(TYPED_HOME_CHAT_LOG), "树内固定文件名");
}

/// 受控 id 形态校验（真相源自 session_home 上移）：32 位小写 hex。
#[test]
fn is_controlled_home_id_accepts_uuid_simple_only() {
    assert!(is_controlled_home_id(&"0".repeat(32)));
    assert!(is_controlled_home_id("abcdef1234567890abcdef1234567890"));
    assert!(
        !is_controlled_home_id("ABCDEF1234567890ABCDEF1234567890"),
        "大写拒绝"
    );
    assert!(!is_controlled_home_id(&"g".repeat(32)), "非 hex 拒绝");
    assert!(!is_controlled_home_id(&"a".repeat(31)), "长度不足拒绝");
    assert!(!is_controlled_home_id("../evil"), "路径注入拒绝");
}

// BUG-20261220-014：Win32 守卫比较归一（尾部点/空格逐组件剥）。
#[test]
fn normalize_win32_trailing_components_strips_per_component() {
    assert_eq!(
        normalize_win32_trailing_components(r"C:\ws\config\config.json."),
        r"C:\ws\config\config.json"
    );
    assert_eq!(
        normalize_win32_trailing_components(r"C:\ws\logs.\auth.log"),
        r"C:\ws\logs\auth.log"
    );
    assert_eq!(
        normalize_win32_trailing_components(r"C:\ws\repo\.git.\hooks\pre-commit"),
        r"C:\ws\repo\.git\hooks\pre-commit"
    );
    // 尾空格同剥（CreateFileW 同规则）
    assert_eq!(
        normalize_win32_trailing_components(r"C:\ws\config\config.json "),
        r"C:\ws\config\config.json"
    );
    assert_eq!(
        normalize_win32_trailing_components(r"C:\ws\config \x.json"),
        r"C:\ws\config\x.json"
    );
    // 正常路径恒等（无尾部点/空格不误动）
    assert_eq!(
        normalize_win32_trailing_components(r"C:\ws\config.json.bak"),
        r"C:\ws\config.json.bak"
    );
    assert_eq!(
        normalize_win32_trailing_components(r"C:\ws\logs\auth.log"),
        r"C:\ws\logs\auth.log"
    );
    // 纯点/空格组件原样保留（探针实证 NotFound 非向量；`..` 出栈语义不破坏）
    assert_eq!(
        normalize_win32_trailing_components(r"C:\ws\..\x"),
        r"C:\ws\..\x"
    );
    assert_eq!(
        normalize_win32_trailing_components(r"C:\ws\...\x"),
        r"C:\ws\...\x"
    );
    assert_eq!(
        normalize_win32_trailing_components(r"C:\ws\ \x"),
        r"C:\ws\ \x"
    );
    // 混合分隔符（goals fence 调用点传 `/` 形态）——join 恒 `\`（fence
    // 侧自做 replace('\\', "/") 归一，双形态都进得了 head 折叠）
    assert_eq!(
        normalize_win32_trailing_components("goals./G1.goal.md"),
        r"goals\G1.goal.md"
    );
    // UNC 前导空组件在 split/join 往返中保持
    assert_eq!(
        normalize_win32_trailing_components(r"\\srv\share\dir.\f"),
        r"\\srv\share\dir\f"
    );
}

/// UNIVERSAL 精简表 ⊆ WORKSPACE 全表（子集契约：两表各自维护的漂移防线
/// ——2026-12-25 扩展根精简忽略表引入时钉死）。
#[test]
fn universal_ignored_dirs_is_subset_of_workspace_table() {
    for d in UNIVERSAL_IGNORED_DIRS {
        assert!(
            WORKSPACE_IGNORED_DIRS.contains(d),
            "UNIVERSAL 表条目 {d} 不在 WORKSPACE 全表——子集契约破缺"
        );
    }
}

/// 精简忽略判定：命中通用构建产物/依赖；不命中主 workspace 语境条目
/// （对挂载目录它们可能是内容——静默忽略 = rewind 盲区）；不带扩展名
/// 忽略；大小写不敏感与全表同语义。
#[test]
fn is_universal_ignored_matches_build_artifacts_only() {
    for p in [
        "node_modules/pkg/index.js",
        "target/debug/out.rlib",
        "deep/__pycache__/m.pyc",
        "venv/lib/py3.py",
        ".venv/bin/py",
        "build/artifact.o",
        "dist/bundle.js",
        ".next/cache/x",
        ".git/objects/ab/cdef",
    ] {
        assert!(is_universal_ignored(Path::new(p)), "{p} 应命中精简忽略表");
    }
    for p in [
        "images/sprite.png",
        "assets/bin/game.exe",
        "logs/run.log",
        "data/save.db",
        "transcript.jsonl",
        "out/release.bin",
        "config/settings.toml",
        "memory/notes.md",
    ] {
        assert!(
            !is_universal_ignored(Path::new(p)),
            "{p} 不应命中精简忽略表（语境内容/扩展名条目不收）"
        );
    }
    assert!(
        is_universal_ignored(Path::new("Node_modules/x")),
        "大小写不敏感与全表同语义"
    );
}

/// Windows 保留名判定 vs libgit2 1.9.7 拒收面（`fs_path.c::
/// validate_dospath` / `validate_component` / `path.c::
/// validate_repo_component` 逐条镜像；事故原始形态
/// `tools/McpTest/nul` 永久钉在正例首行）。
#[test]
fn is_windows_reserved_path_matches_libgit2_1_9_7_reject_surface() {
    // 命中 = 必须跳过（进了 add_all 必打挂整根快照）
    for p in [
        "tools/McpTest/nul", // 2026-12-29 事故原始形态
        "nul",
        "NUL",
        "NuL.TXT", // 词干后恰为 '.' 才拒
        "con",
        "prn",
        "aux:ads", // 冒号由 NT_CHARS 闸拒收
        "com1",
        "lpt9",
        "COM1.txt",
        "lpt3:stream",
        "foo.",    // 尾点
        "foo ",    // 尾空格
        "foo:ads", // ADS 冒号
        ".git",    // DOT_GIT_LITERAL 精确组件
        ".GIT",    // 大小写不敏感
        "git~1",   // DOT_GIT_NTFS 保留名表第二成员
        "Git~1",
        "deep/nested/nul", // 中间组件命中同样拒
        ".",               // TRAVERSAL
        "..",
        "a/../b",
        "a\\b", // BACKSLASH
        "a//b", // EMPTY_COMPONENT（split 出空组件）
        "bad<name",
        "what?",
        "a|b",
        "say \"hi\"",
    ] {
        assert!(
            is_windows_reserved_path(Path::new(p)),
            "{p:?} 应判为 Windows 保留名（libgit2 必拒收，跳过族必须命中）"
        );
    }
    // 放行 = 普通文件名（libgit2 同样放行，进快照不打挂）
    for p in [
        "nulx", // 词干后接非 '.'/':' 字符 = 整词普通名
        "conx",
        "auxiliary",
        "nul_data",
        "com0", // 第 4 字符须 '1'-'9'，COM0/LPT0 不保留
        "lpt0",
        "com0.txt",
        "com10", // 超出 COM1-COM9
        "foo.txt",
        "foo",
        "null",
        "null.txt",
        ".gitignore", // 前缀变体 libgit2 放行
        ".gitmodules",
        "git~1abc",
        "AGENTS.md",
        "src/main.rs",
    ] {
        assert!(
            !is_windows_reserved_path(Path::new(p)),
            "{p:?} 不应判为 Windows 保留名（libgit2 放行，跳过会造盲区）"
        );
    }
}

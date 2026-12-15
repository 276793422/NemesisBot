//! vault CLI 测试：口令来源优先级、别名存在性判断等纯逻辑部分。

use super::*;

/// argon2 模式：环境变量存在 → 直接使用（不触发交互输入）。
#[test]
fn passphrase_from_env_var() {
    // env 是进程单例：持 crate 级串行锁防踩其他 env 触及测试群（横向同款纪律）。
    let _env_guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // 本测试进程内设置环境变量，验证取用路径（临时键避免污染）。
    unsafe {
        std::env::set_var("NEMESISBOT_VAULT_PASSPHRASE", "env-passphrase-test");
    }
    let got = passphrase_for_mode(VaultMode::Argon2id).unwrap();
    unsafe {
        std::env::remove_var("NEMESISBOT_VAULT_PASSPHRASE");
    }
    assert_eq!(
        got.as_ref().map(|p| p.as_str()),
        Some("env-passphrase-test")
    );
}

/// dpapi 模式：永远不需要口令。
#[cfg(windows)]
#[test]
fn dpapi_needs_no_passphrase() {
    assert_eq!(passphrase_for_mode(VaultMode::Dpapi).unwrap(), None);
}

/// （缺陷 A）回归锁：prompt 空口令必须拒——运行时解锁面把
/// 空 NEMESISBOT_VAULT_PASSPHRASE 视作未设置，空口令 vault 会在 gateway/run
/// 等消费面永久锁死（CLI 手动 unlock 除外）。仅空白（非空）口令放行：
/// 运行时 filter 只滤真空串，两侧语义对称。prompt 本体不可自动化
/// （Windows 带控制台时 rpassword 直开 CONIN$ 不吃 stdin 重定向），
/// 以纯函数形态锁行为。
#[test]
fn empty_prompt_passphrase_is_rejected() {
    let err = reject_empty_passphrase(String::new()).unwrap_err();
    assert!(err.to_string().contains("口令不能为空"), "实际：{err}");
    assert_eq!(
        reject_empty_passphrase("real-pw".into()).unwrap().as_str(),
        "real-pw",
        "非空口令照常放行"
    );
    assert_eq!(
        reject_empty_passphrase("  ".into()).unwrap().as_str(),
        "  ",
        "仅空白（非空）口令放行：与运行时 filter 只滤真空串对称"
    );
}

/// CLI 侧 vault 路径解析与 nemesis-path 单一拼接点一致。
#[test]
fn vault_path_matches_path_helper() {
    let home = std::env::temp_dir().join("nemesisbot-vault-cli-path-test");
    let ws = common::workspace_path(&home);
    assert_eq!(
        nemesis_path::resolve_vault_path_in_workspace(&ws),
        ws.join("config").join("vault.enc")
    );
}

// ---------------------------------------------------------------------------
// vault migrate（模型 key 迁移）
// ---------------------------------------------------------------------------

use std::path::Path;

/// migrate 测试经 test_store 触碰 env 口令（argon2 平台）——互斥防踩。
static MIGRATE_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// 写一个最小 config.json + credentials.yaml 到临时 home。
fn seed_config(home: &Path, model_entries: &str) -> std::path::PathBuf {
    std::fs::create_dir_all(home).unwrap();
    let cfg = format!(r#"{{"model_list":[{model_entries}],"session":{{}},"gateway":{{}}}}"#);
    let p = home.join("config.json");
    std::fs::write(&p, cfg).unwrap();
    p
}

/// 明文 key → vault:<alias>，值入 vault，配置回写（raw round-trip）。
#[test]
fn migrate_inline_plaintext_key() {
    let _g = MIGRATE_LOCK.lock();
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let config_path = seed_config(
        home,
        r#"{"model_name":"gpt-main","model":"openai/gpt-4o","api_key":"sk-plain-123"}"#,
    );
    let cred_path = home.join("config").join("credentials.yaml");
    std::fs::create_dir_all(cred_path.parent().unwrap()).unwrap();

    let mut store = test_store(home);
    let report = super::migrate_model_keys(&config_path, &cred_path, &mut store).unwrap();

    assert_eq!(report.migrated.len(), 1);
    assert_eq!(report.migrated[0].1, "gpt-main");
    // 配置回写为引用，明文不在 config.json。
    let cfg_text = std::fs::read_to_string(&config_path).unwrap();
    assert!(cfg_text.contains("vault:gpt-main"), "got: {cfg_text}");
    assert!(!cfg_text.contains("sk-plain-123"));
    // 值在 vault 里（内存 store 可读），不在磁盘明文。
    assert_eq!(store.get("gpt-main").unwrap().as_str(), "sk-plain-123");
    let vp = nemesis_path::resolve_vault_path_in_workspace(&crate::common::workspace_path(home));
    assert!(
        !vp.exists()
            || !std::fs::read_to_string(&vp)
                .unwrap()
                .contains("sk-plain-123")
    );
}

/// yaml: 引用：值搬进 vault（别名不变），配置回写 vault:，credentials.yaml
/// 条目移除——明文彻底离盘。
#[test]
fn migrate_yaml_reference_moves_value_out_of_yaml() {
    let _g = MIGRATE_LOCK.lock();
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let config_path = seed_config(
        home,
        r#"{"model_name":"claude-main","model":"anthropic/claude","api_key":"yaml:sk-claude"}"#,
    );
    let cred_path = home.join("config").join("credentials.yaml");
    std::fs::create_dir_all(cred_path.parent().unwrap()).unwrap();
    std::fs::write(&cred_path, "keys:\n  sk-claude: \"sk-ant-real\"\n").unwrap();

    let mut store = test_store(home);
    let report = super::migrate_model_keys(&config_path, &cred_path, &mut store).unwrap();

    assert_eq!(report.migrated.len(), 1);
    assert_eq!(report.migrated[0].1, "sk-claude");
    assert_eq!(store.get("sk-claude").unwrap().as_str(), "sk-ant-real");
    let cfg_text = std::fs::read_to_string(&config_path).unwrap();
    assert!(cfg_text.contains("vault:sk-claude"));
    let creds: nemesis_config::credentials::CredentialsFile =
        nemesis_config::credentials::load_credentials_file(&cred_path).unwrap();
    assert!(!creds.keys.contains_key("sk-claude"), "yaml 条目应已移除");
}

/// 幂等：第二次运行不再动已迁移条目；env: 引用保持原样。
#[test]
fn migrate_is_idempotent_and_keeps_env_refs() {
    let _g = MIGRATE_LOCK.lock();
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let config_path = seed_config(
        home,
        r#"{"model_name":"a","model":"openai/a","api_key":"env:MY_KEY"},
{"model_name":"b","model":"openai/b","api_key":"vault:existing"}"#,
    );

    let mut store = test_store(home);
    let report = super::migrate_model_keys(
        &config_path,
        &home.join("config").join("credentials.yaml"),
        &mut store,
    )
    .unwrap();
    assert!(report.is_noop());
    assert_eq!(report.skipped_env, 1);
    assert_eq!(report.already_vault, 1);
    let cfg_text = std::fs::read_to_string(&config_path).unwrap();
    assert!(cfg_text.contains("env:MY_KEY"));
}

/// 残留清扫经 CLI 壳全链（BUG-20261130-081 回归锁）：config 已指 vault: +
/// creds 留同名明文 + vault 在场 → 壳层真实回写 credentials.yaml（明文
/// 离盘），且 report 不是 no-op。修复前 is_noop() 漏计 creds_changed，
/// CLI 早退臂谎报「没有需要迁移的 key」——credentials.yaml 被改写却对
/// 用户零交代。
#[test]
fn migrate_residue_cleanup_rewrites_creds_and_reports_non_noop() {
    let _g = MIGRATE_LOCK.lock();
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let config_path = seed_config(
        home,
        r#"{"model_name":"m1","model":"openai/m1","api_key":"vault:legacy"}"#,
    );
    let cred_path = home.join("config").join("credentials.yaml");
    std::fs::create_dir_all(cred_path.parent().unwrap()).unwrap();
    std::fs::write(&cred_path, "keys:\n  legacy: \"sk-legacy-real\"\n").unwrap();

    let mut store = test_store(home);
    store.set("legacy", "sk-legacy-real", "model", "").unwrap();

    let report = super::migrate_model_keys(&config_path, &cred_path, &mut store).unwrap();

    assert_eq!(report.already_vault, 1);
    assert!(report.creds_changed, "残留明文清扫照常");
    assert!(
        !report.is_noop(),
        "清扫改写 creds 文件 = 非 no-op（BUG-20261130-081）"
    );
    // 壳层持久化：credentials.yaml 的明文别名已物理移除。
    let creds: nemesis_config::credentials::CredentialsFile =
        nemesis_config::credentials::load_credentials_file(&cred_path).unwrap();
    assert!(!creds.keys.contains_key("legacy"), "明文彻底离盘");
    // config 不动（已是 vault: 引用）。
    let cfg_text = std::fs::read_to_string(&config_path).unwrap();
    assert!(cfg_text.contains("vault:legacy"));
}

/// 别名冲突：同名异值加后缀，绝不覆盖；同值复用。
#[test]
fn migrate_conflict_suffix_never_overwrites() {
    let _g = MIGRATE_LOCK.lock();
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let config_path = seed_config(
        home,
        r#"{"model_name":"dup","model":"openai/dup","api_key":"sk-new-value"}"#,
    );

    let mut store = test_store(home);
    store.set("dup", "sk-old-value", "model", "").unwrap();
    let report = super::migrate_model_keys(
        &config_path,
        &home.join("config").join("credentials.yaml"),
        &mut store,
    )
    .unwrap();
    assert_eq!(report.migrated[0].1, "dup__2");
    assert_eq!(
        store.get("dup").unwrap().as_str(),
        "sk-old-value",
        "原值未被覆盖"
    );
    assert_eq!(store.get("dup__2").unwrap().as_str(), "sk-new-value");

    // 同值复用：再跑一次同值条目 → reused。
    store.set("same", "sk-same", "model", "").unwrap();
    let config_path = seed_config(
        home,
        r#"{"model_name":"same","model":"openai/same","api_key":"sk-same"}"#,
    );
    let mut store2 = store;
    let rep = super::migrate_model_keys(
        &config_path,
        &home.join("config").join("credentials.yaml"),
        &mut store2,
    )
    .unwrap();
    assert_eq!(rep.reused, 1);
    assert_eq!(rep.migrated[0].1, "same");
}

/// 断引 yaml: 引用：不迁移不丢引用，报告里指名。
#[test]
fn migrate_reports_broken_yaml_reference() {
    let _g = MIGRATE_LOCK.lock();
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let config_path = seed_config(
        home,
        r#"{"model_name":"ghost","model":"openai/ghost","api_key":"yaml:no-such-alias"}"#,
    );
    std::fs::create_dir_all(home.join("config")).unwrap();
    let mut store = test_store(home);
    let report = super::migrate_model_keys(
        &config_path,
        &home.join("config").join("credentials.yaml"),
        &mut store,
    )
    .unwrap();
    assert!(report.migrated.is_empty());
    assert_eq!(report.yaml_broken.len(), 1);
    // 配置未被改动（引用保留，等用户处理）。
    let cfg_text = std::fs::read_to_string(&config_path).unwrap();
    assert!(cfg_text.contains("yaml:no-such-alias"));
}

/// 持久化顺序（回归锁）：`migrate_model_keys` 返回时 vault 必须**已落盘**
/// ——vault 落盘先于 config/yaml 回写（旧顺序在「config 回写成功、vault
/// 落盘失败/进程中断」窗口内留下「配置指 vault:<alias> 但盘上 vault 无此
/// 别名」的断链态，且明文已离盘）。
#[test]
fn migrate_persists_vault_before_config_writeback() {
    let _g = MIGRATE_LOCK.lock();
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let config_path = seed_config(
        home,
        r#"{"model_name":"ord","model":"openai/ord","api_key":"sk-order-1"}"#,
    );
    let cred_path = home.join("config").join("credentials.yaml");
    std::fs::create_dir_all(cred_path.parent().unwrap()).unwrap();

    let mut store = test_store(home);
    let report = super::migrate_model_keys(&config_path, &cred_path, &mut store).unwrap();
    assert_eq!(report.migrated.len(), 1);

    // 关键断言：函数返回时重开盘上 vault 文件，新别名已在内。
    let vp = nemesis_path::resolve_vault_path_in_workspace(&crate::common::workspace_path(home));
    let mut on_disk = VaultStore::open(&vp).unwrap();
    if on_disk.mode() == VaultMode::Argon2id {
        on_disk.unlock("migrate-test-pw").unwrap();
    }
    assert_eq!(
        on_disk.get("ord").unwrap().as_str(),
        "sk-order-1",
        "vault 必须先于 config 回写落盘"
    );
}

/// 测试用 vault store（默认模式；argon2 走固定口令）。
fn test_store(home: &Path) -> VaultStore {
    let vp = nemesis_path::resolve_vault_path_in_workspace(&crate::common::workspace_path(home));
    std::fs::create_dir_all(vp.parent().unwrap()).unwrap();
    let mode = VaultStore::default_mode();
    let pw = if mode == VaultMode::Argon2id {
        Some("migrate-test-pw")
    } else {
        None
    };
    VaultStore::create(&vp, mode, pw).unwrap()
}

// ---------------------------------------------------------------------------
// wave_a：run() 各子命令臂（此前只有 migrate 核心与纯逻辑
// 被测，run() 的 Set/List/Remove/Migrate 分支 0 覆盖）。
// 纪律：
// - NEMESISBOT_HOME 指向临时目录 + crate::GLOBAL_STATE_LOCK 互斥；
// - NEMESISBOT_VAULT_PASSPHRASE 固定为 "migrate-test-pw"（与 test_store 的
//   argon2 口令一致，保证 run() 重开 test_store 建的 vault 能解锁）；
// - 交互输入一律走 stdin EOF（跑套件须 `cargo test... < /dev/null`，
//   与 eval_rules cmd_reset_non_force_aborts_on_eof_stdin 同约定）；
// - run() 是 async，但全程无真正异步点——用独立 runtime block_on 包住，
//   避免跨 await 持锁问题。
// ---------------------------------------------------------------------------

mod run_arms {
    use super::super::{VaultAction, VaultMode, VaultStore};
    use super::test_store;

    /// env/home 夹具：持 GLOBAL_STATE_LOCK，drop 时清 env。
    struct RunArmEnv {
        _guard: std::sync::MutexGuard<'static, ()>,
        _tmp: tempfile::TempDir,
        home: std::path::PathBuf,
    }

    impl Drop for RunArmEnv {
        fn drop(&mut self) {
            unsafe { std::env::remove_var("NEMESISBOT_HOME") };
            unsafe { std::env::remove_var("NEMESISBOT_VAULT_PASSPHRASE") };
        }
    }

    fn run_arm_env() -> RunArmEnv {
        let guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join(".nemesisbot");
        // workspace/config 预建（vault 落点；VaultStore::create 不建父目录）。
        std::fs::create_dir_all(home.join("workspace").join("config")).unwrap();
        unsafe { std::env::set_var("NEMESISBOT_HOME", tmp.path()) };
        unsafe { std::env::set_var("NEMESISBOT_VAULT_PASSPHRASE", "migrate-test-pw") };
        RunArmEnv {
            _guard: guard,
            _tmp: tmp,
            home,
        }
    }

    fn block_on<F: std::future::Future>(f: F) -> <F as std::future::Future>::Output {
        tokio::runtime::Runtime::new().unwrap().block_on(f)
    }

    fn vault_file(home: &std::path::Path) -> std::path::PathBuf {
        nemesis_path::resolve_vault_path_in_workspace(&crate::common::workspace_path(home))
    }

    /// 预置一个含单别名的已存盘 vault，返回别名值供回读。
    fn seed_vault(home: &std::path::Path, alias: &str, value: &str) {
        let mut store = test_store(home);
        store.set(alias, value, "model", "seeded-desc").unwrap();
        store.save().unwrap();
    }

    /// 重开已存在的 vault（test_store 只能建一次；二次 create 会 FileExists）。
    fn reopen_store(home: &std::path::Path) -> VaultStore {
        let vp = vault_file(home);
        let mut s = VaultStore::open(&vp).unwrap();
        if s.mode() == VaultMode::Argon2id {
            s.unlock("migrate-test-pw").unwrap();
        }
        s
    }

    #[test]
    fn list_on_missing_vault_creates_it_and_reports_empty() {
        let th = run_arm_env();
        assert!(!vault_file(&th.home).exists());
        block_on(super::super::run(VaultAction::List, false)).unwrap();
        // open_or_create 走 create 分支：vault 文件落盘。
        assert!(
            vault_file(&th.home).exists(),
            "List 于缺失 vault 时应创建空 vault"
        );
    }

    #[test]
    fn list_with_entries_prints_table_and_footer() {
        let th = run_arm_env();
        seed_vault(&th.home, "alpha-main", "v-alpha");
        let mut store = reopen_store(&th.home);
        store.set("beta-alt", "v-beta", "telegram", "d2").unwrap();
        store.save().unwrap();
        block_on(super::super::run(VaultAction::List, false)).unwrap();
        // 值与别名仍在（List 只读）。
        let store = reopen_store(&th.home);
        assert!(store.aliases().iter().any(|a| a == "alpha-main"));
        assert!(store.aliases().iter().any(|a| a == "beta-alt"));
    }

    #[test]
    fn remove_missing_alias_bails() {
        let th = run_arm_env();
        seed_vault(&th.home, "real-alias", "v");
        let err = block_on(super::super::run(
            VaultAction::Remove {
                alias: "ghost".into(),
            },
            false,
        ))
        .unwrap_err();
        assert!(err.to_string().contains("别名不存在"), "实际：{err}");
    }

    #[test]
    fn remove_existing_cancelled_on_eof_stdin_keeps_alias() {
        let th = run_arm_env();
        seed_vault(&th.home, "keep-me", "v-keep");
        // prompt_confirm 读到 EOF → false → 「已取消」路径。
        block_on(super::super::run(
            VaultAction::Remove {
                alias: "keep-me".into(),
            },
            false,
        ))
        .unwrap();
        let store = reopen_store(&th.home);
        assert!(
            store.aliases().iter().any(|a| a == "keep-me"),
            "取消后别名必须仍在"
        );
    }

    #[test]
    fn set_stdin_eof_empty_secret_bails() {
        let _th = run_arm_env();
        // --stdin + EOF ⇒ 空 secret ⇒ bail（不写不存）。
        let err = block_on(super::super::run(
            VaultAction::Set {
                alias: "new-alias".into(),
                domain: None,
                description: None,
                force: false,
                stdin: true,
            },
            false,
        ))
        .unwrap_err();
        assert!(err.to_string().contains("secret 为空"), "实际：{err}");
    }

    #[test]
    fn set_existing_alias_cancelled_on_eof_confirm() {
        let th = run_arm_env();
        seed_vault(&th.home, "dup-alias", "old-value");
        // existed && !force → 确认提示读 EOF → 取消。
        block_on(super::super::run(
            VaultAction::Set {
                alias: "dup-alias".into(),
                domain: Some("model".into()),
                description: None,
                force: false,
                stdin: true,
            },
            false,
        ))
        .unwrap();
        let store = reopen_store(&th.home);
        assert_eq!(
            store.get("dup-alias").unwrap().as_str(),
            "old-value",
            "取消不轮换"
        );
    }

    /// （缺陷 B）红证：List 永不见值——核心设计要点是
    /// 「元数据明文可读，未解锁也能列」（nemesis-security vault.rs 模块注释）。
    /// 此前 List 走 open_or_create 强制解锁：口令不对 → 整个 list 直接失败——
    /// 忘口令的用户连别名清单都看不到。红证用「env 指向错口令」确定性走
    /// unlock 失败路径（env 缺失会走 rpassword prompt——Windows 带控制台时
    /// rpassword 直开 CONIN$ 不吃 stdin 重定向，测试会挂死而非失败）。
    /// 强制 argon2 造锁定态（Windows DPAPI 默认平台同样覆盖）。
    #[test]
    fn list_works_on_locked_vault_without_passphrase() {
        let th = run_arm_env();
        let vp = vault_file(&th.home);
        let mut store = VaultStore::create(&vp, VaultMode::Argon2id, Some("real-pw")).unwrap();
        store.set("locked-alias", "v-locked", "model", "d").unwrap();
        store.save().unwrap();
        unsafe { std::env::set_var("NEMESISBOT_VAULT_PASSPHRASE", "totally-wrong-pw") };
        block_on(super::super::run(VaultAction::List, false))
            .expect("锁定 vault 也必须能列（list 永不见值，解锁不该是列的前置）");
    }

    /// （缺陷 A）不对称实证（缺陷边界锁，修复前后恒绿）：
    /// 核心层接受空口令创建（Some("") 只查 None），而运行时解锁面
    /// （vault_runtime::open_unlocked）把空 NEMESISBOT_VAULT_PASSPHRASE
    /// 视作未设置——空口令 vault 在 gateway/run 等消费面永久锁死。
    /// CLI 侧修复（prompt 拒空）见 empty_prompt_passphrase_is_rejected。
    #[test]
    fn empty_passphrase_vault_is_runtime_deadlock() {
        let th = run_arm_env();
        let vp = vault_file(&th.home);
        // CLI prompt 空输入曾直达这里：create(Some("")) 成功建 vault。
        let mut store = VaultStore::create(&vp, VaultMode::Argon2id, Some("")).unwrap();
        store.set("doomed-alias", "v", "model", "").unwrap();
        store.save().unwrap();
        // 用户把空口令写进 env 也无用：运行时把空值视作未设置 → 永远报锁定。
        unsafe { std::env::set_var("NEMESISBOT_VAULT_PASSPHRASE", "") };
        let err = crate::security::vault_runtime::open_unlocked_at(&vp).unwrap_err();
        assert!(err.contains("已锁定"), "空口令 vault 运行时永久锁死：{err}");
    }

    #[test]
    fn migrate_via_run_writes_refs_and_full_report_then_noop_rerun() {
        let th = run_arm_env();
        // 种 config.json（两条明文）+ 空 credentials.yaml。
        std::fs::write(
            th.home.join("config.json"),
            r#"{"model_list":[
                {"model_name":"m1","model":"openai/m1","api_key":"sk-one"},
                {"model_name":"m2","model":"openai/m2","api_key":"env:KEEP"}],
                "session":{},"gateway":{}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(th.home.join("config")).unwrap();
        // 第一次：迁移 1 条（sk-one），env: 跳过。
        block_on(super::super::run(VaultAction::Migrate, false)).unwrap();
        let cfg_text = std::fs::read_to_string(th.home.join("config.json")).unwrap();
        assert!(cfg_text.contains("vault:m1"), "实际：{cfg_text}");
        assert!(cfg_text.contains("env:KEEP"), "env 引用必须原样");
        assert!(!cfg_text.contains("sk-one"));
        assert!(vault_file(&th.home).exists(), "迁移后 vault 落盘");
        // 第二次：全部已迁移/跳过 → is_noop 早退臂。
        block_on(super::super::run(VaultAction::Migrate, false)).unwrap();
        let cfg_text2 = std::fs::read_to_string(th.home.join("config.json")).unwrap();
        assert_eq!(cfg_text, cfg_text2, "幂等：二次迁移不得改配置");
    }
}

// ---------------------------------------------------------------------------
// wave6：run() 层吃剩的报告臂——List 行级 domain/description
// 非空臂、Migrate 的 conflicts/reused/yaml_broken 打印臂。
// 纪律同 run_arms：NEMESISBOT_HOME + NEMESISBOT_VAULT_PASSPHRASE 重定向 +
// GLOBAL_STATE_LOCK 互斥；vault 以 test_store 库 API 预置（绕 stdin）。
// ---------------------------------------------------------------------------
mod wave6 {
    use super::super::{VaultAction, VaultMode, VaultStore};
    use super::test_store;
    use std::path::Path;

    struct W6Env {
        _guard: std::sync::MutexGuard<'static, ()>,
        _tmp: tempfile::TempDir,
        home: std::path::PathBuf,
    }
    impl Drop for W6Env {
        fn drop(&mut self) {
            unsafe { std::env::remove_var("NEMESISBOT_HOME") };
            unsafe { std::env::remove_var("NEMESISBOT_VAULT_PASSPHRASE") };
        }
    }
    fn w6_env() -> W6Env {
        let guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join(".nemesisbot");
        std::fs::create_dir_all(home.join("workspace").join("config")).unwrap();
        unsafe { std::env::set_var("NEMESISBOT_HOME", tmp.path()) };
        unsafe { std::env::set_var("NEMESISBOT_VAULT_PASSPHRASE", "migrate-test-pw") };
        W6Env {
            _guard: guard,
            _tmp: tmp,
            home,
        }
    }
    fn block_on<F: std::future::Future>(f: F) -> <F as std::future::Future>::Output {
        tokio::runtime::Runtime::new().unwrap().block_on(f)
    }
    fn write_model_config(home: &Path, api_key: &str) -> std::path::PathBuf {
        let p = home.join("config.json");
        std::fs::write(
            &p,
            r#"{"model_list":[{"model_name":"gpt-main","model":"openai/gpt-4o","api_key":"KEY"}],"session":{},"gateway":{}}"#
                .replace("KEY", api_key),
        )
        .unwrap();
        p
    }

    /// List：vault 已有条目（domain/description 非空）→ 表格行打印走
    /// 非空臂（"-" 空臂的镜像）。
    #[test]
    fn w6_list_rows_print_domain_and_description_arms() {
        let th = w6_env();
        let mut store = test_store(&th.home);
        store
            .set("w6-alias", "w6-value", "model", "w6-desc")
            .unwrap();
        store.save().unwrap();
        drop(store);
        block_on(super::super::run(VaultAction::List, false)).expect("List Ok");
    }

    /// Migrate：config 明文 key 撞上 vault 里已有**异值**别名 →
    /// conflicts 打印臂（原值不覆盖，改用后缀别名）。
    #[test]
    fn w6_migrate_conflicting_alias_prints_warning_and_suffixes() {
        let th = w6_env();
        {
            let mut store = test_store(&th.home);
            store
                .set("gpt-main", "sk-OTHER-value", "model", "seeded")
                .unwrap();
            store.save().unwrap();
        }
        write_model_config(&th.home, "sk-plain-123");
        block_on(super::super::run(VaultAction::Migrate, false)).expect("Migrate Ok");
        // 回读：原别名值保持不变（绝不覆盖）。
        let vp =
            nemesis_path::resolve_vault_path_in_workspace(&crate::common::workspace_path(&th.home));
        let mut s = VaultStore::open(&vp).unwrap();
        if s.mode() == VaultMode::Argon2id {
            s.unlock("migrate-test-pw").unwrap();
        }
        assert_eq!(
            s.get("gpt-main").unwrap().as_str(),
            "sk-OTHER-value",
            "异值绝不覆盖"
        );
        let cfg_text = std::fs::read_to_string(th.home.join("config.json")).unwrap();
        assert!(
            cfg_text.contains("vault:gpt-main__"),
            "配置必须改用后缀别名：{cfg_text}"
        );
    }

    /// Migrate：config 明文 key 与 vault 已有别名**同值** → reused 复用臂
    ///（不新建别名，配置回写既有别名）。
    #[test]
    fn w6_migrate_same_value_alias_reused() {
        let th = w6_env();
        {
            let mut store = test_store(&th.home);
            store
                .set("gpt-main", "sk-plain-123", "model", "seeded")
                .unwrap();
            store.save().unwrap();
        }
        write_model_config(&th.home, "sk-plain-123");
        block_on(super::super::run(VaultAction::Migrate, false)).expect("Migrate Ok");
        let cfg_text = std::fs::read_to_string(th.home.join("config.json")).unwrap();
        assert!(
            cfg_text.contains("vault:gpt-main"),
            "配置回写既有别名：{cfg_text}"
        );
        assert!(!cfg_text.contains("sk-plain-123"), "明文必须离盘");
    }

    /// Migrate：config 引用 yaml:ghost 但 credentials.yaml 无此条目 →
    /// yaml_broken 打印臂（未迁移、诚实报告）。
    #[test]
    fn w6_migrate_broken_yaml_reference_prints_warning() {
        let th = w6_env();
        write_model_config(&th.home, "yaml:ghost-alias");
        block_on(super::super::run(VaultAction::Migrate, false)).expect("Migrate Ok");
        let cfg_text = std::fs::read_to_string(th.home.join("config.json")).unwrap();
        assert!(
            cfg_text.contains("yaml:ghost-alias"),
            "断裂引用必须原样保留：{cfg_text}"
        );
    }
}

// ---------------------------------------------------------------------------
// ②（三期）：vault 别名域绑定 CLI（Bind/Unbind/Bindings）。
// 绑定面是明文策略文件 `<workspace>/config/config.vault.json`——不触
// vault.enc，无需口令；仍走 NEMESISBOT_HOME + GLOBAL_STATE_LOCK 夹具
// （run() 落 home 解析与既有人马同一纪律）。断言一律盘上真相回读
// （VaultDomainConfig::load_at），不解析 stdout。
// ---------------------------------------------------------------------------
mod domain_bindings {
    use super::super::VaultAction;

    struct DmEnv {
        _guard: std::sync::MutexGuard<'static, ()>,
        _tmp: tempfile::TempDir,
        home: std::path::PathBuf,
    }
    impl Drop for DmEnv {
        fn drop(&mut self) {
            unsafe { std::env::remove_var("NEMESISBOT_HOME") };
            unsafe { std::env::remove_var("NEMESISBOT_VAULT_PASSPHRASE") };
        }
    }
    fn dm_env() -> DmEnv {
        let guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join(".nemesisbot");
        unsafe { std::env::set_var("NEMESISBOT_HOME", tmp.path()) };
        unsafe { std::env::set_var("NEMESISBOT_VAULT_PASSPHRASE", "migrate-test-pw") };
        DmEnv {
            _guard: guard,
            _tmp: tmp,
            home,
        }
    }
    fn block_on<F: std::future::Future>(f: F) -> <F as std::future::Future>::Output {
        tokio::runtime::Runtime::new().unwrap().block_on(f)
    }
    /// 绑定配置盘上真相（gate 侧 load_at 同源）。
    fn domain_config(home: &std::path::Path) -> nemesis_config::VaultDomainConfig {
        let ws = crate::common::workspace_path(home);
        let p =
            nemesis_path::workspace_config_dir(&ws).join(nemesis_config::VAULT_DOMAIN_CONFIG_FILE);
        nemesis_config::VaultDomainConfig::load_at(&p)
            .expect("绑定配置必须可读")
            .expect("绑定操作后文件必须存在")
    }
    fn bind(alias: &str, tool: &str, slot: &str) -> VaultAction {
        VaultAction::Bind {
            alias: alias.into(),
            tool: tool.into(),
            slot: slot.into(),
        }
    }
    fn unbind(alias: &str, tool: Option<String>, slot: Option<String>) -> VaultAction {
        VaultAction::Unbind {
            alias: alias.into(),
            tool,
            slot,
        }
    }

    /// 绑定落盘：缺席文件自动建（含 config 目录），内容可被 gate 侧 loader 读回。
    #[test]
    fn bind_creates_file_and_persists() {
        let th = dm_env();
        block_on(super::super::run(
            bind("corp", "web_fetch", "headers"),
            false,
        ))
        .unwrap();
        let cfg = domain_config(&th.home);
        assert_eq!(
            cfg.bindings.get("corp").map(|v| v.as_slice()),
            Some(
                &[nemesis_config::DomainBinding {
                    tool: "web_fetch".into(),
                    slot: "headers".into()
                }][..]
            ),
            "绑定应原样落盘"
        );
    }

    /// 幂等：完全相同的 (tool, slot) 重复绑定不追加。
    #[test]
    fn bind_is_idempotent() {
        let th = dm_env();
        block_on(super::super::run(
            bind("corp", "web_fetch", "headers"),
            false,
        ))
        .unwrap();
        block_on(super::super::run(
            bind("corp", "web_fetch", "headers"),
            false,
        ))
        .unwrap();
        let cfg = domain_config(&th.home);
        assert_eq!(cfg.bindings["corp"].len(), 1, "重复绑定不得追加");
    }

    /// 同别名多条绑定累积（多域白名单形态）。
    #[test]
    fn bind_accumulates_distinct_entries() {
        let th = dm_env();
        block_on(super::super::run(
            bind("corp", "web_fetch", "headers"),
            false,
        ))
        .unwrap();
        block_on(super::super::run(
            bind("corp", "rpc_call", "credential"),
            false,
        ))
        .unwrap();
        let cfg = domain_config(&th.home);
        assert_eq!(cfg.bindings["corp"].len(), 2);
    }

    /// Unbind 三形态：精确 (tool,slot) / 按 tool（该工具全部槽位）/ 全删。
    #[test]
    fn unbind_three_forms() {
        let th = dm_env();
        block_on(super::super::run(bind("a1", "t1", "s1"), false)).unwrap();
        block_on(super::super::run(bind("a1", "t1", "s2"), false)).unwrap();
        block_on(super::super::run(bind("a1", "t2", "s1"), false)).unwrap();

        // 精确：只删 t1:s1。
        block_on(super::super::run(
            unbind("a1", Some("t1".into()), Some("s1".into())),
            false,
        ))
        .unwrap();
        let cfg = domain_config(&th.home);
        assert_eq!(cfg.bindings["a1"].len(), 2, "精确删后剩 t1:s2 + t2:s1");

        // 按 tool：删 t1 剩余槽位。
        block_on(super::super::run(
            unbind("a1", Some("t1".into()), None),
            false,
        ))
        .unwrap();
        let cfg = domain_config(&th.home);
        assert_eq!(cfg.bindings["a1"].len(), 1, "按 tool 删后只剩 t2:s1");

        // 全删：别名条目整体移除。
        block_on(super::super::run(unbind("a1", None, None), false)).unwrap();
        let cfg = domain_config(&th.home);
        assert!(!cfg.bindings.contains_key("a1"), "全删后别名条目应移除");
    }

    /// --slot 无 --tool 组合：前置 guard bail（槽位是工具作用域的）。
    #[test]
    fn unbind_slot_without_tool_bails() {
        let th = dm_env();
        block_on(super::super::run(bind("a2", "t1", "s1"), false)).unwrap();
        let err = block_on(super::super::run(
            unbind("a2", None, Some("s1".into())),
            false,
        ))
        .unwrap_err();
        assert!(
            err.to_string().contains("--slot 需要与 --tool 同给"),
            "实际：{err}"
        );
        // 拒改后盘上原样。
        assert_eq!(domain_config(&th.home).bindings["a2"].len(), 1);
    }

    /// 无匹配绑定可删 → bail（诚实报错，不静默成功）。
    #[test]
    fn unbind_no_match_bails() {
        let _th = dm_env();
        block_on(super::super::run(bind("a3", "t1", "s1"), false)).unwrap();
        let err = block_on(super::super::run(
            unbind("a3", Some("nope".into()), None),
            false,
        ))
        .unwrap_err();
        assert!(err.to_string().contains("没有匹配的绑定"), "实际：{err}");
        // 别名不存在的 Unbind 同样 bail。
        let err = block_on(super::super::run(unbind("ghost", None, None), false)).unwrap_err();
        assert!(err.to_string().contains("没有域绑定"), "实际：{err}");
    }

    /// 损坏绑定文件：CLI loud 拒改（不静默重置用户手编内容）。
    #[test]
    fn corrupt_file_loud_rejects() {
        let th = dm_env();
        let p = nemesis_path::workspace_config_dir(&crate::common::workspace_path(&th.home))
            .join(nemesis_config::VAULT_DOMAIN_CONFIG_FILE);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "{broken json").unwrap();
        let err = block_on(super::super::run(bind("corp", "t", "s"), false)).unwrap_err();
        assert!(
            err.to_string().contains("请修正或删除该文件"),
            "实际：{err}"
        );
        // 拒改后盘上损坏内容原样（未被覆盖）。
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{broken json");
    }

    /// Bindings 列举臂：空（文件缺席）与有绑定两形态都 Ok（盘上真相另断）。
    #[test]
    fn bindings_lists_both_states() {
        let th = dm_env();
        block_on(super::super::run(VaultAction::Bindings, false)).unwrap();
        block_on(super::super::run(
            bind("corp", "web_fetch", "headers"),
            false,
        ))
        .unwrap();
        block_on(super::super::run(
            bind("other", "rpc_call", "credential"),
            false,
        ))
        .unwrap();
        block_on(super::super::run(VaultAction::Bindings, false)).unwrap();
        let cfg = domain_config(&th.home);
        assert_eq!(cfg.bindings.len(), 2);
        assert!(cfg.bindings.contains_key("corp"));
        assert!(cfg.bindings.contains_key("other"));
    }
}

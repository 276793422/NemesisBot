//! proxy_file 单测（临时目录隔离；纯读不落盘钉子 + RMW 语义 + 校验规则）。

use crate::proxy_file::*;
use std::path::PathBuf;
use std::sync::Mutex;

// 写路径走 config_write_lock（进程级串行锁）；本组测试各自独占临时目录，
// SERIAL 仅保证同进程多测试的写序卫生（plugin_wasm_tests 同款）。
static SERIAL: Mutex<()> = Mutex::new(());

fn temp_config_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nb_proxy_file_{}_{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn missing_file_loads_none_and_never_writes() {
    let dir = temp_config_dir("missing");
    let _g = SERIAL.lock().unwrap();
    // 文件缺失 = 未配置：读路径静默 None，纯读不得落盘（用户裁决：无文件
    // 不自动生成，首次保存才落盘）。
    assert!(load(&dir).unwrap().is_none());
    assert_eq!(load_env(&dir), EnvProxyConfig::default());
    assert_eq!(load_selfupdate_proxy(&dir), None);
    assert!(
        !proxy_config_path(&dir).exists(),
        "纯读不得落盘（不自动生成配置文件）"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn first_save_creates_file_and_roundtrips() {
    let dir = temp_config_dir("roundtrip");
    let _g = SERIAL.lock().unwrap();
    let env = EnvProxyConfig {
        http_proxy: "http://127.0.0.1:7890".into(),
        https_proxy: "http://127.0.0.1:7890".into(),
        all_proxy: String::new(),
        no_proxy: "localhost,127.0.0.1".into(),
    };
    let path = save_env(&dir, &env).unwrap();
    assert_eq!(path, proxy_config_path(&dir));
    assert!(path.exists(), "首次保存创建文件");
    let loaded = load(&dir).unwrap().unwrap();
    assert_eq!(loaded.env, env);
    assert_eq!(loaded.selfupdate, SelfupdateProxyConfig::default());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sections_save_independently_no_clobber() {
    let dir = temp_config_dir("rmw");
    let _g = SERIAL.lock().unwrap();
    save_env(
        &dir,
        &EnvProxyConfig {
            http_proxy: "http://p1:1".into(),
            ..Default::default()
        },
    )
    .unwrap();
    save_selfupdate(&dir, "socks5://p2:2").unwrap();
    // selfupdate 保存不抹 env 段；反向亦然。
    let after_second = load(&dir).unwrap().unwrap();
    assert_eq!(after_second.env.http_proxy, "http://p1:1");
    assert_eq!(after_second.selfupdate.proxy, "socks5://p2:2");
    save_env(
        &dir,
        &EnvProxyConfig {
            https_proxy: "https://p3:3".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let after_third = load(&dir).unwrap().unwrap();
    assert_eq!(after_third.env.https_proxy, "https://p3:3");
    assert_eq!(
        after_third.selfupdate.proxy, "socks5://p2:2",
        "env 保存不抹 selfupdate 段"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn corrupt_file_load_is_err_and_save_rebuilds() {
    let dir = temp_config_dir("corrupt");
    std::fs::write(proxy_config_path(&dir), "{ not valid json !!!").unwrap();
    // 损坏 = Err 带原因（调用方 WARN + 按未配置走，不阻断启动）。
    assert!(load(&dir).is_err());
    // 损坏文件上保存 = 以空底重建（无从解析保留）。
    save_selfupdate(&dir, "http://p:1").unwrap();
    let rebuilt = load(&dir).unwrap().unwrap();
    assert_eq!(rebuilt.selfupdate.proxy, "http://p:1");
    assert_eq!(rebuilt.env, EnvProxyConfig::default());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn half_schema_missing_keys_default() {
    let dir = temp_config_dir("half");
    std::fs::write(
        proxy_config_path(&dir),
        r#"{"env": {"http_proxy": "http://h:1"}}"#,
    )
    .unwrap();
    let c = load(&dir).unwrap().unwrap();
    assert_eq!(c.env.http_proxy, "http://h:1");
    assert_eq!(c.env.https_proxy, "", "缺键 serde default 兜底");
    assert_eq!(c.selfupdate.proxy, "");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn validation_prefix_rules() {
    // 合法前缀族（BUG-20261114-064：socks:// 已除名——reqwest/hyper-util
    // 都不认这个 scheme，env 路径静默直连、显式路径连接期按 HTTP CONNECT
    // 打 SOCKS 端口失败；保存期必须 loud 拒绝而不是让用户配置静默失效）。
    for p in ["http://a:1", "https://a:1", "socks5://a:1", "socks5h://a:1"] {
        assert!(validate_proxy_value(p, false).is_ok(), "{p} 应合法");
    }
    // 非法：裸 host:port / 其它 scheme（含 socks://——reqwest Proxy::all
    // 构造期解析 Ok 但 hyper-util env 路径 parse_env_uri 对 "socks" scheme
    // return None 静默忽略，显式路径 connect_via_proxy 落 HTTP CONNECT
    // 隧道打 SOCKS 端口；两者都不是用户想要的语义）。
    assert!(validate_proxy_value("127.0.0.1:7890", false).is_err());
    assert!(validate_proxy_value("ftp://a:1", false).is_err());
    assert!(validate_proxy_value("socks://a:1", false).is_err());
    // 空 = 合法（不设置该项）；no_proxy 豁免（自由文本）
    assert!(validate_proxy_value("", false).is_ok());
    assert!(validate_proxy_value("   ", false).is_ok());
    assert!(validate_proxy_value("localhost,127.0.0.1,.internal", true).is_ok());
    // 校验不过 = 保存 loud 拒绝不落盘
    let dir = temp_config_dir("reject");
    let _g = SERIAL.lock().unwrap();
    let err = save_env(
        &dir,
        &EnvProxyConfig {
            http_proxy: "127.0.0.1:7890".into(),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(err.contains("http://"), "错误信息带合法前缀提示：{err}");
    assert!(!proxy_config_path(&dir).exists(), "校验拒绝不得落盘");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn env_vars_to_apply_pairs_and_skips_empty() {
    let env = EnvProxyConfig {
        http_proxy: " http://p:1 ".into(),
        https_proxy: String::new(),
        all_proxy: "socks5://a:2".into(),
        no_proxy: "localhost".into(),
    };
    let pairs = env_vars_to_apply(&env);
    // 非空键 = 大小写双对；空键不产出。
    assert_eq!(
        pairs,
        vec![
            ("HTTP_PROXY", "http://p:1".to_string()),
            ("http_proxy", "http://p:1".to_string()),
            ("ALL_PROXY", "socks5://a:2".to_string()),
            ("all_proxy", "socks5://a:2".to_string()),
            ("NO_PROXY", "localhost".to_string()),
            ("no_proxy", "localhost".to_string()),
        ]
    );
    // 全空 = 零注入（不碰任何变量）。
    assert!(env_vars_to_apply(&EnvProxyConfig::default()).is_empty());
}

#[test]
fn selfupdate_proxy_empty_is_none() {
    let dir = temp_config_dir("empty-selfupdate");
    let _g = SERIAL.lock().unwrap();
    save_selfupdate(&dir, "  ").unwrap();
    assert_eq!(
        load(&dir).unwrap().unwrap().selfupdate.proxy,
        "",
        "保存时 trim"
    );
    // 空白 = 直连（load_selfupdate_proxy trim 后判空）。
    assert_eq!(load_selfupdate_proxy(&dir), None);
    let _ = std::fs::remove_dir_all(&dir);
}

// ==================== 回归锁 ====================
//
// save_env/save_selfupdate 旧形态的 config_write_lock 只罩 write 落盘段，
// RMW 的 read_for_write 在锁外——两个并发 proxy.save 请求（WSAPI 每帧独立
// spawn）交错时后写者以自己读的旧底整体覆盖先写者（CONFIG_WRITE_LOCK 纪律
// 注释明文描述的丢失更新形态）。修复 = 锁提到 save 臂首行覆盖整段 RMW
// （对齐 plugin_wasm::set_enabled 形态）。两线程并发各保存一段，断言两段
// 最终值都是各自线程的最后写入。

#[test]
fn concurrent_section_saves_do_not_lose_updates() {
    let dir = temp_config_dir("concurrent");
    let rounds = 200u32;
    let env_handle = std::thread::spawn({
        let dir = dir.clone();
        move || {
            for i in 0..rounds {
                save_env(
                    &dir,
                    &EnvProxyConfig {
                        http_proxy: format!("http://e{i}:1"),
                        ..Default::default()
                    },
                )
                .unwrap();
            }
        }
    });
    let su_handle = std::thread::spawn({
        let dir = dir.clone();
        move || {
            for i in 0..rounds {
                save_selfupdate(&dir, &format!("socks5://s{i}:2")).unwrap();
            }
        }
    });
    env_handle.join().unwrap();
    su_handle.join().unwrap();
    let final_cfg = load(&dir).unwrap().unwrap();
    assert_eq!(
        final_cfg.env.http_proxy,
        format!("http://e{}:1", rounds - 1),
        "BUG-20261103-333: env 段最后写入不得被并发 selfupdate 保存的旧底覆盖"
    );
    assert_eq!(
        final_cfg.selfupdate.proxy,
        format!("socks5://s{}:2", rounds - 1),
        "BUG-20261103-333: selfupdate 段最后写入不得被并发 env 保存的旧底覆盖"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ============================================================================
// BUG-20261114-064：socks:// scheme 除名回归锁。reqwest 0.12.28/hyper-util
// 0.1.21 都不支持 "socks" scheme：env 路径（hyper-util parse_env_uri）对未知
// scheme `return None` 静默忽略→本进程 reqwest 客户端静默直连零诊断；显式
// 路径（Proxy::all 构造期 into_proxy 只解析 URL 不校验 scheme）在连接期
// connect_via_proxy 落 HTTP CONNECT 隧道打 SOCKS 端口→每请求迷惑性失败。
// 保存期 loud 拒绝 + 自更新读侧诚实降级直连，是唯一的诚实闸口。
// ============================================================================

#[test]
fn socks_scheme_rejected_everywhere() {
    // 保存面三入口全部 loud 拒绝（白名单单一真相源 PROXY_PREFIXES）。
    let dir = temp_config_dir("socks_reject");
    let _g = SERIAL.lock().unwrap();
    let err = save_env(
        &dir,
        &EnvProxyConfig {
            all_proxy: "socks://a:1".into(),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(err.contains("http://"), "错误信息带合法前缀提示：{err}");
    let err = save_selfupdate(&dir, "socks://a:1").unwrap_err();
    assert!(err.contains("http://"), "错误信息带合法前缀提示：{err}");
    assert!(!proxy_config_path(&dir).exists(), "校验拒绝不得落盘");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn legacy_socks_selfupdate_degrades_to_direct() {
    // 兼容既有盘上配置（load 不校验历史值）：socks:// 在读侧诚实降级直连
    // + WARN（显式 Proxy::all 会解析成功但每请求失败，直连至少可预期）。
    let dir = temp_config_dir("socks_legacy");
    let _g = SERIAL.lock().unwrap();
    save_selfupdate(&dir, "socks5://fallback-ok:1080").unwrap();
    // 直接改写文件造出历史 socks:// 值（绕过新保存校验）。
    let mut raw = std::fs::read_to_string(proxy_config_path(&dir)).unwrap();
    raw = raw.replace("socks5://fallback-ok:1080", "socks://legacy:1080");
    std::fs::write(proxy_config_path(&dir), raw).unwrap();
    assert_eq!(
        load_selfupdate_proxy(&dir),
        None,
        "socks:// 历史值读侧降级直连，不把每请求失败的代理交给下载链路"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn scheme_supported_helper_pins_reqwest_surface() {
    // 助手单一真相源：与 reqwest/hyper-util 实际支持的 scheme 对齐。
    assert!(scheme_supported("http://a:1"));
    assert!(scheme_supported("https://a:1"));
    assert!(scheme_supported("socks5://a:1"));
    assert!(scheme_supported("socks5h://a:1"));
    assert!(scheme_supported("  http://a:1  "), "trim 后判定");
    assert!(!scheme_supported("socks://a:1"), "reqwest 不支持的 scheme");
    assert!(!scheme_supported("ftp://a:1"));
    assert!(!scheme_supported(""), "空 = 未配置（调用方先判空）");
    assert!(
        !scheme_supported("localhost,127.0.0.1"),
        "no_proxy 豁免表不是代理值"
    );
}

#[test]
fn validate_model_proxy_write_pins_value_set() {
    // BUG-20261210-017：per-model add 面 proxy 写入闸（update_field 臂同源）。
    assert!(validate_model_proxy_write("").is_ok());
    assert!(
        validate_model_proxy_write("   ").is_ok(),
        "trim 后空 = 清除/直连"
    );
    for ok in ["http://a:1", "https://a:1", "socks5://a:1", "socks5h://a:1"] {
        assert!(validate_model_proxy_write(ok).is_ok(), "{ok}");
    }
    for bad in [
        "socks://a:1",
        "ftp://a:1",
        "localhost:1080",
        "127.0.0.1:1080",
    ] {
        let err = validate_model_proxy_write(bad).unwrap_err();
        assert!(err.contains("http://"), "错误信息带合法前缀提示：{err}");
    }
}

#[test]
fn validate_model_api_base_write_pins_value_set() {
    // BUG-20261210-017：per-model add 面 api_base 写入闸（update_field 臂同源）。
    assert!(validate_model_api_base_write("").is_ok());
    assert!(
        validate_model_api_base_write("   ").is_ok(),
        "trim 后空 = 未设"
    );
    assert!(validate_model_api_base_write("http://127.0.0.1:1/v1").is_ok());
    assert!(validate_model_api_base_write("https://api.example.com").is_ok());
    for bad in [
        "localhost:8080/v1",
        "socks5://a:1",
        "ftp://a:1",
        "127.0.0.1:8080",
    ] {
        let err = validate_model_api_base_write(bad).unwrap_err();
        assert!(err.contains("http://"), "错误信息带合法前缀提示：{err}");
    }
}

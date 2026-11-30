use super::*;
use std::time::Duration;

#[test]
fn format_duration_zero() {
    assert_eq!(format_duration(Duration::from_secs(0)), "0s");
}

#[test]
fn format_duration_seconds_only() {
    assert_eq!(format_duration(Duration::from_secs(45)), "45s");
}

#[test]
fn format_duration_minutes() {
    assert_eq!(format_duration(Duration::from_secs(125)), "2m 5s");
}

#[test]
fn format_duration_hours() {
    assert_eq!(format_duration(Duration::from_secs(3725)), "1h 2m");
}

#[test]
fn format_duration_days() {
    assert_eq!(format_duration(Duration::from_secs(90061)), "1d 1h");
}

#[test]
fn format_ago_branches() {
    assert_eq!(format_ago(Duration::from_secs(5)), "5s ago");
    assert_eq!(format_ago(Duration::from_secs(120)), "2m ago");
    assert_eq!(format_ago(Duration::from_secs(7200)), "2h ago");
    assert_eq!(format_ago(Duration::from_secs(86400 * 3)), "3d ago");
}

#[test]
fn format_bytes_units() {
    assert_eq!(format_bytes(512), "512B");
    assert_eq!(format_bytes(2048), "2KB");
    assert_eq!(format_bytes(1024 * 1024 * 5), "5.0MB");
}

#[test]
fn truncate_str_no_truncation_when_short_enough() {
    assert_eq!(truncate_str("hello", 10), "hello");
    assert_eq!(truncate_str("hello", 5), "hello");
}

#[test]
fn truncate_str_ascii_truncates_with_ellipsis() {
    assert_eq!(truncate_str("hello world", 5), "hello...");
}

#[test]
fn truncate_str_utf8_lands_on_char_boundary() {
    // Each emoji is 4 bytes; max_len=6 must not split a multi-byte char.
    let out = truncate_str("🎯🎯🎯🎯", 6);
    assert!(out.ends_with("..."));
    // Should contain exactly one full emoji before the ellipsis (4 bytes ≤ 6).
    assert_eq!(out, "🎯...");
}

#[test]
fn test_broadcast_flag_passes_on_any_platform() {
    // Binding 0.0.0.0:0 always succeeds; setting SO_BROADCAST is universally
    // supported. This verifies the success-shape of the diagnostic helper.
    let r = test_broadcast_flag();
    assert_eq!(r["name"], "broadcast_flag");
    assert_eq!(r["pass"], true);
}

// iroh 跨网漫游开关面（config 闸 + enable/disable） ---

#[test]
fn test_roaming_config_write_and_gate_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let cfg_path = cluster_config_path(ws.to_str().unwrap());
    // 初始：无 config = 关
    assert!(!Cluster::roaming_enabled_in_config(&cfg_path));
    // 写 true → 闸读回 true
    update_cluster_config_roaming(ws.to_str().unwrap(), true).unwrap();
    assert!(Cluster::roaming_enabled_in_config(&cfg_path));
    // 写 false → 闸读回 false（且文件其余键保留）
    update_cluster_config_roaming(ws.to_str().unwrap(), false).unwrap();
    assert!(!Cluster::roaming_enabled_in_config(&cfg_path));
    let raw = std::fs::read_to_string(&cfg_path).unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(v["roaming"]["enabled"], serde_json::json!(false));
}

#[tokio::test]
async fn test_roaming_status_payload_default_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let payload =
        roaming_status_payload(dir.path().to_str().unwrap(), None, serde_json::Value::Null)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(payload["available"], serde_json::json!(true));
    assert_eq!(payload["enabled"], serde_json::json!(false));
    assert_eq!(payload["active"], serde_json::json!(false));
    assert_eq!(payload["requires_restart"], serde_json::json!(false));
    assert_eq!(payload["key_present"], serde_json::json!(false));
    assert!(payload["node_id"].is_null());
    assert_eq!(payload["trust"]["enabled"], serde_json::json!(false));
}

#[tokio::test]
async fn test_roaming_status_payload_requires_restart_consistency() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_str().unwrap();
    update_cluster_config_roaming(ws, true).unwrap();
    // config 开了但运行态未知（None→false）：requires_restart=true
    let p = roaming_status_payload(ws, None, serde_json::Value::Null)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(p["requires_restart"], serde_json::json!(true));
    // 运行态跟上（active=true）：requires_restart=false
    let p = roaming_status_payload(ws, Some(true), serde_json::Value::Null)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(p["requires_restart"], serde_json::json!(false));
    assert_eq!(p["active"], serde_json::json!(true));
}

#[tokio::test]
async fn test_roaming_status_payload_carries_rendezvous_state() {
    // rendezvous 段透传：同步状态原样进 payload；Null = 循环未挂（形态）。
    // QUIC 插件化：node_id 读走桥（测试环境插件缺席 = null 诚实降级）。
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_str().unwrap();
    let state = nemesis_cluster::roaming::rendezvous::RendezvousClientState {
        registry_url: "http://vps.example.com:3341".into(),
        last_sync_ok: true,
        last_sync_ms: 1_760_000_000_000,
        member_count: 4,
        last_error: String::new(),
    };
    let rv = serde_json::to_value(&state).unwrap();
    let p = roaming_status_payload(ws, Some(true), rv)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        p["rendezvous"]["registry_url"],
        serde_json::json!("http://vps.example.com:3341")
    );
    assert_eq!(p["rendezvous"]["last_sync_ok"], serde_json::json!(true));
    assert_eq!(p["rendezvous"]["member_count"], serde_json::json!(4));
    let p = roaming_status_payload(ws, Some(true), serde_json::Value::Null)
        .await
        .unwrap()
        .unwrap();
    assert!(
        p["rendezvous"].is_null(),
        "循环未挂 = null（前端据此显示未启用）"
    );
}

#[test]
fn test_cluster_gate_payload_reads_both_config_layers() {
    // 集群闸链快照：与 gateway cluster_should_start 同源两道闸的读面回归。
    // 用户只开叠加层（roaming.enabled）而本体闸未开时
    // 重启永远不生效——payload 必须把闸链原值带出来，前端才能区分
    // 「待重启」与「集群未启用」。
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let ws = dir.path().join("workspace");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&ws).unwrap();
    let home_s = home.to_str().unwrap();
    let ws_s = ws.to_str().unwrap();

    // 双闸全关（两配置文件都缺）：open=false、原值 false、token_broken 透传
    let g = cluster_gate_payload(Some(home_s), ws_s, false);
    assert_eq!(g["main_enabled"], serde_json::json!(false));
    assert_eq!(g["cluster_enabled"], serde_json::json!(false));
    assert_eq!(g["open"], serde_json::json!(false));
    assert_eq!(g["token_broken"], serde_json::json!(false));

    // 只开子系统闸（config.cluster.json enabled=true，实际形态）：
    // 闸链仍关——重启不生效的根因形态
    let cfg_path = cluster_config_path(ws_s);
    std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    std::fs::write(
        &cfg_path,
        serde_json::json!({"enabled": true, "roaming": {"enabled": true}}).to_string(),
    )
    .unwrap();
    let g = cluster_gate_payload(Some(home_s), ws_s, false);
    assert_eq!(g["cluster_enabled"], serde_json::json!(true));
    assert_eq!(g["main_enabled"], serde_json::json!(false));
    assert_eq!(g["open"], serde_json::json!(false));

    // 补开主开关（config.json cluster.enabled）：闸链全开
    std::fs::write(
        home.join("config.json"),
        serde_json::json!({"cluster": {"enabled": true}}).to_string(),
    )
    .unwrap();
    let g = cluster_gate_payload(Some(home_s), ws_s, true);
    assert_eq!(g["main_enabled"], serde_json::json!(true));
    assert_eq!(g["open"], serde_json::json!(true));
    assert_eq!(g["token_broken"], serde_json::json!(true));

    // home 缺席（None）= 主闸诚实 false，不 panic、不臆测
    let g = cluster_gate_payload(None, ws_s, false);
    assert_eq!(g["main_enabled"], serde_json::json!(false));
    assert_eq!(g["open"], serde_json::json!(false));
}

#[tokio::test]
async fn test_roaming_set_enabled_gate_write_and_plugin_absent_note() {
    // QUIC 插件化 语义：身份备料面（keygen）在 plugin_roaming——闸写是
    // 主操作照常落盘；插件缺席（测试环境桥空）= key_created=false + node_id
    // null + identity_note 诚实注记（闸写不回滚，gateway 启动时叠加层诚实
    // 降级）。插件在场的备料语义由 live 形态覆盖（本处是宿主面回归锁）。
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    // enable：闸写生效 + 插件缺席诚实注记
    let p = roaming_set_enabled_impl(ws.to_str().unwrap(), true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(p["key_created"], serde_json::json!(false));
    assert!(p["node_id"].is_null());
    assert!(
        p["identity_note"]
            .as_str()
            .unwrap()
            .contains("plugin_roaming"),
        "缺席注记要点名插件: {:?}",
        p["identity_note"]
    );
    assert!(!roaming_key_path(ws).exists());
    // config 闸同步为 true
    assert!(Cluster::roaming_enabled_in_config(&cluster_config_path(
        ws.to_str().unwrap()
    )));
    // 二次 enable：闸幂等、注记稳定
    let p2 = roaming_set_enabled_impl(ws.to_str().unwrap(), true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(p2["key_created"], serde_json::json!(false));
    assert!(p2["node_id"].is_null());
    // disable：只落闸，requires_restart=true
    let p3 = roaming_set_enabled_impl(ws.to_str().unwrap(), false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(p3["enabled"], serde_json::json!(false));
    assert_eq!(p3["requires_restart"], serde_json::json!(true));
    assert!(!Cluster::roaming_enabled_in_config(&cluster_config_path(
        ws.to_str().unwrap()
    )));
}

// QUIC 自建中继管理面 ---

#[test]
fn test_roaming_enabled_write_preserves_relay_siblings() {
    // 回归锁：roaming.enabled 单键写曾整段替换 roaming 对象，把段内兄弟键
    // 静默抹掉（relay WSAPI 面上线前修复）。 解耦后
    // QUIC 键真相源迁 config.quic.json，cluster.json 段内残留 = 无害遗留
    //（首读迁移只拷贝不删除）——单键写依旧不碰它们。
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_str().unwrap();
    let cfg_path = cluster_config_path(ws);
    std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    std::fs::write(
        &cfg_path,
        r#"{
  "enabled": true,
  "token": "cluster-tok",
  "roaming": {
    "enabled": true,
    "relay_url": "http://vps.example.com:3340",
    "relay_token": "client-tok",
    "relay": { "enabled": true, "http_port": 3340, "tls": "manual" }
  }
}"#,
    )
    .unwrap();

    update_cluster_config_roaming(ws, false).unwrap();
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    // 单键翻转生效
    assert_eq!(v["roaming"]["enabled"], serde_json::json!(false));
    // 段内兄弟键 + 顶层兄弟键全保留
    assert_eq!(
        v["roaming"]["relay_url"],
        serde_json::json!("http://vps.example.com:3340")
    );
    assert_eq!(v["roaming"]["relay_token"], serde_json::json!("client-tok"));
    assert_eq!(v["roaming"]["relay"]["tls"], serde_json::json!("manual"));
    assert_eq!(v["roaming"]["relay"]["enabled"], serde_json::json!(true));
    assert_eq!(v["enabled"], serde_json::json!(true));
    assert_eq!(v["token"], serde_json::json!("cluster-tok"));
}

// BUG-20261201-126：config 写臂存量形状非对象（手改坏形状，JSON 解析合法
// 绕过损坏拒绝闸）此前静默假成功——闸没写进去、原样写回 + Ok、零线索。
// 修复后 loud 拒绝（写拒绝、文件不动）。 ---

#[test]
fn b126_roaming_write_refuses_non_object_shapes() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_str().unwrap();
    let cfg_path = cluster_config_path(ws);
    std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();

    // 臂1：顶层标量（解析合法、形状不对）。
    std::fs::write(&cfg_path, r#""hello""#).unwrap();
    let err = update_cluster_config_roaming(ws, true).expect_err("顶层标量必须 loud 拒");
    assert!(err.contains("顶层不是对象"), "{err}");
    // 写拒绝：文件逐字节不动。
    assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), r#""hello""#);

    // 臂2：roaming 段非对象（or_insert_with 不替换已存在值——旧代码同样
    // 静默跳过 insert 假成功）。
    std::fs::write(&cfg_path, r#"{"enabled": true, "roaming": "oops"}"#).unwrap();
    let err = update_cluster_config_roaming(ws, true).expect_err("roaming 段标量必须 loud 拒");
    assert!(err.contains("roaming 段不是对象"), "{err}");
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(v["roaming"], serde_json::json!("oops"), "文件未动");
    assert_eq!(v["enabled"], serde_json::json!(true), "文件未动");
}

#[test]
fn b126_enabled_write_refuses_non_object_top_level() {
    // runtime_start/runtime_stop 的 enabled 持久化臂：顶层标量此前静默
    // 跳过 insert → 原样写回 + Ok（best-effort 调用方零 warn），重启后
    // 集群不自启/自启且零线索。修复后 loud Err + 文件不动。
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_str().unwrap();
    let cfg_path = cluster_config_path(ws);
    std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    std::fs::write(&cfg_path, r#""hello""#).unwrap();

    let err =
        ClusterHandler::update_cluster_config_enabled(ws, true).expect_err("顶层标量必须 loud 拒");
    assert!(err.contains("顶层不是对象"), "{err}");
    // 写拒绝：文件逐字节不动。
    assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), r#""hello""#);

    // 正常对象路径行为不变（合法形状照常写入）。
    std::fs::write(&cfg_path, r#"{"enabled": false, "token": "tok-1"}"#).unwrap();
    ClusterHandler::update_cluster_config_enabled(ws, true).unwrap();
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(v["enabled"], serde_json::json!(true));
    assert_eq!(v["token"], serde_json::json!("tok-1"), "兄弟键保留");
}

// BUG-20261201-127：防火墙诊断文本判定假 pass 族（Windows contains("ON")
// 语言依赖 + netsh 失败落「未启用」；Linux ufw Anywhere 宽松兜底）。修复 =
// 纯函数三态/精确匹配，fail-safe 向「已启用/继续查规则」。 ---

#[test]
fn b127_fw_state_parser_language_fail_safe() {
    use FwState::*;
    // en：肯定/否定词。
    assert_eq!(parse_fw_state_output(Some("State ON")), Enabled);
    assert_eq!(parse_fw_state_output(Some("State OFF")), Disabled);
    // zh-CN（GBK 解码后）：「启用」不含 "ON"——旧逻辑恒假 pass 的根因形态；
    // 「禁用」命中否定词表。
    assert_eq!(parse_fw_state_output(Some("状态: 启用")), Enabled);
    assert_eq!(parse_fw_state_output(Some("状态: 禁用")), Disabled);
    // zh-TW。
    assert_eq!(parse_fw_state_output(Some("狀態: 停用")), Disabled);
    // 命令失败（None）/ 空输出 → Unknown（不再落「未启用」假 pass）。
    assert_eq!(parse_fw_state_output(None), Unknown);
    assert_eq!(parse_fw_state_output(Some("   \n")), Unknown);
    // 未知语言非空输出 → Enabled（fail-safe：继续查规则，最坏多提示，
    // 绝不假 pass「未启用」）。
    assert_eq!(parse_fw_state_output(Some("État: activé")), Enabled);
}

#[test]
fn b127_ufw_ports_allowed_precise_match_no_anywhere_fallback() {
    // 真实 ufw status 形态：仅一条 22/tcp 全放行规则（Anywhere 目标列）。
    // 旧逻辑 `|| contains("Anywhere")` 让 11949/udp + 21949/tcp 双真假 pass。
    let stdout = "To                         Action      From\n\
                  --                         ------      ----\n\
                  22/tcp                     ALLOW       Anywhere\n\
                  22/tcp                     ALLOW       Anywhere (v6)\n";
    let (udp_ok, tcp_ok) = parse_ufw_ports_allowed(stdout, 11949, 21949);
    assert!(!udp_ok, "无关端口的 Anywhere 规则不得让 udp 假放行");
    assert!(!tcp_ok, "22/tcp ≠ 21949/tcp，不得假放行");

    // 精确命中形态（含 v6 行）照常放行。
    let stdout = "11949/udp                 ALLOW       Anywhere\n\
                  11949/udp                 ALLOW       Anywhere (v6)\n\
                  21949/tcp                 ALLOW       Anywhere\n";
    let (udp_ok, tcp_ok) = parse_ufw_ports_allowed(stdout, 11949, 21949);
    assert!(udp_ok);
    assert!(tcp_ok);
}

// （三期）：roaming.trust.* 互信 allowlist 管理面（表面契约） ---

/// 测试身份：真实 ed25519 派生（管理面入参走 node_id_from_hex on-curve
/// 校验——与生产同口径）。递增 seed：多次调用互异。
fn valid_iroh_hex(seed: u64) -> String {
    let mut s = [0u8; 32];
    s[..8].copy_from_slice(&seed.to_le_bytes());
    hex::encode(
        ed25519_dalek::SigningKey::from_bytes(&s)
            .verifying_key()
            .as_bytes(),
    )
}

/// 真「非曲线点」编码：随机 32 字节约 50% 过 on-curve（0xAA×32 实证通过），
/// 固定魔数不可靠——运行时从计数器 seed 找一个 node_id_from_hex 明确拒绝
/// 的形态（找不到 = 校验器本身坏了，测试自爆）。
fn invalid_iroh_hex() -> String {
    for seed in 1..1000u64 {
        let mut s = [0u8; 32];
        s[..8].copy_from_slice(&seed.to_le_bytes());
        let candidate = hex::encode(s);
        if nemesis_cluster::roaming::node_id_from_hex(&candidate).is_err() {
            return candidate;
        }
    }
    panic!("1000 个候选里找不到非曲线点编码——on-curve 校验器疑似失效");
}

#[test]
fn test_roaming_trust_mutate_surface_contract() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_str().unwrap();

    // 簿缺席快照：enabled=false 空列表（regime 未激活）。
    let snap = roaming_trust_payload(Path::new(ws)).unwrap();
    assert_eq!(snap["enabled"], serde_json::json!(false));
    assert_eq!(snap["trusted"], serde_json::json!([]));
    assert_eq!(snap["revoked"], serde_json::json!([]));

    // add：首次写入即激活（文件出现）+ `iroh:` 前缀/大写归一入簿。
    let a = valid_iroh_hex(1);
    let p = roaming_trust_mutate_impl(ws, &format!("iroh:{}", a.to_uppercase()), TrustOp::Add)
        .unwrap()
        .unwrap();
    assert_eq!(p["added"], serde_json::json!(a));
    assert_eq!(p["trust"]["enabled"], serde_json::json!(true));
    assert_eq!(p["trust"]["trusted"], serde_json::json!([a]));
    let tp = nemesis_cluster::roaming::trust::trust_book_path(Path::new(ws));
    assert!(tp.exists(), "首次写盘 = regime 激活唯一路径");

    // revoke：从 trusted 移除 + revoked 入册留痕（响应双列表如实反映）。
    let b = valid_iroh_hex(2);
    roaming_trust_mutate_impl(ws, &b, TrustOp::Add)
        .unwrap()
        .unwrap();
    let p = roaming_trust_mutate_impl(ws, &b, TrustOp::Revoke)
        .unwrap()
        .unwrap();
    assert_eq!(p["revoked"], serde_json::json!(b));
    assert_eq!(p["trust"]["trusted"], serde_json::json!([a]), "a 不受影响");
    assert_eq!(p["trust"]["revoked"], serde_json::json!([b]));

    // unrevoke：移出 revoked，不自动恢复 trusted（重信是显式 add）。
    let p = roaming_trust_mutate_impl(ws, &b, TrustOp::Unrevoke)
        .unwrap()
        .unwrap();
    assert_eq!(p["unrevoked"], serde_json::json!(b));
    assert_eq!(p["trust"]["revoked"], serde_json::json!([]));
    assert_eq!(p["trust"]["trusted"], serde_json::json!([a]));

    // 幂等：重复 add 不产生重复条目。
    roaming_trust_mutate_impl(ws, &a, TrustOp::Add)
        .unwrap()
        .unwrap();
    let snap = roaming_trust_payload(Path::new(ws)).unwrap();
    assert_eq!(snap["trusted"], serde_json::json!([a]));

    // 垃圾 hex（非 hex 字符 / 非曲线点编码）loud 拒——管理面入簿条目影响
    // 插件 accept 闸，垃圾条目 = 无声死区，必须在门口拦。
    let err = roaming_trust_mutate_impl(ws, &invalid_iroh_hex(), TrustOp::Add)
        .expect_err("非曲线点必须拒");
    assert!(err.contains("node_id 非法"), "{err}");
    let err = roaming_trust_mutate_impl(ws, "zz", TrustOp::Add).expect_err("非 hex 必须拒");
    assert!(err.contains("node_id 非法"), "{err}");
    // 拒绝路径不得落盘变更。
    let snap = roaming_trust_payload(Path::new(ws)).unwrap();
    assert_eq!(snap["trusted"], serde_json::json!([a]));
}

fn make_task(
    id: &str,
    created_at: &str,
    completed_at: Option<&str>,
) -> nemesis_types::cluster::Task {
    nemesis_types::cluster::Task {
        id: id.into(),
        status: TaskStatus::Completed,
        action: String::new(),
        peer_id: String::new(),
        payload: serde_json::Value::Null,
        result: None,
        original_channel: String::new(),
        original_chat_id: String::new(),
        created_at: created_at.into(),
        completed_at: completed_at.map(Into::into),
    }
}

#[test]
fn avg_completed_duration_secs_normal_mean() {
    let a = make_task(
        "a",
        "2026-11-09T10:00:00+08:00",
        Some("2026-11-09T10:00:30+08:00"),
    );
    let b = make_task(
        "b",
        "2026-11-09T10:00:00+08:00",
        Some("2026-11-09T10:01:00+08:00"),
    );
    let avg = avg_completed_duration_secs(&[&a, &b]).unwrap();
    assert!(
        (avg - 45.0).abs() < 0.001,
        "mean of 30s and 60s = 45s, got {avg}"
    );
}

#[test]
fn avg_completed_duration_secs_negative_sample_skipped_clock_rollback() {
    // 回归锁（BUG-20261109-019）：时钟回拨（NTP 阶跃 / VM 挂起恢复）会让
    // completed_at 早于 created_at——负均值进 Duration::from_secs_f64 是
    // std 明确 panic 行为，panic 在概览页渲染 handler 里。负样本 skip
    // （与 cluster/tasks.rs record_peer_task_stats 的 u64::try_from(ms).ok()
    // 同语义），正样本照常参与均值。
    let good = make_task(
        "good",
        "2026-11-09T10:00:00+08:00",
        Some("2026-11-09T10:00:40+08:00"),
    );
    let rolled = make_task(
        "rolled",
        "2026-11-09T10:00:00+08:00",
        Some("2026-11-09T09:59:50+08:00"), // 回拨 10s：done < created
    );
    let avg = avg_completed_duration_secs(&[&good, &rolled]).unwrap();
    assert!(
        (avg - 40.0).abs() < 0.001,
        "negative sample skipped, got {avg}"
    );
}

#[test]
fn avg_completed_duration_secs_all_negative_or_missing_is_none() {
    let rolled = make_task(
        "r",
        "2026-11-09T10:00:00+08:00",
        Some("2026-11-09T09:59:00+08:00"),
    );
    assert!(
        avg_completed_duration_secs(&[&rolled]).is_none(),
        "all-negative → None (caller shows \"--\")"
    );

    let pending = make_task("p", "2026-11-09T10:00:00+08:00", None);
    assert!(
        avg_completed_duration_secs(&[&pending]).is_none(),
        "missing completed_at → None"
    );

    let garbage = make_task("g", "not-a-timestamp", Some("also-bad"));
    assert!(
        avg_completed_duration_secs(&[&garbage]).is_none(),
        "unparseable timestamps → None"
    );

    // 混合：垃圾样本 skip，不阻断其余样本。
    let good = make_task(
        "g2",
        "2026-11-09T10:00:00+08:00",
        Some("2026-11-09T10:00:10+08:00"),
    );
    assert!((avg_completed_duration_secs(&[&garbage, &good]).unwrap() - 10.0).abs() < 0.001);
}

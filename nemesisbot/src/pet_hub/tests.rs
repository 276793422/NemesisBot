use super::*;

/// 测试用枢纽槽（落盘面指空路径——不触盘的用例用）。
fn test_hub_slot(plugin_name: &str) -> PetHubSlot {
    PetHubSlot {
        plugin_name: plugin_name.to_string(),
        hub: Arc::new(ConsumerHub::new()),
        link: PetLinkFile {
            ws_config_path: PathBuf::new(),
            token: String::new(),
        },
    }
}

// ---- 契约常量锁名（壳 executor 注入 env 名 / pet 侧文件名跨编译单元硬编码
// 同名——本测试是名字漂移的单侧守卫）----

#[test]
fn contract_constants_are_stable() {
    assert_eq!(PET_WS_CONNECT_ENV, "NEMESIS_PET_WS_CONNECT");
    assert_eq!(PET_WS_CONFIG_FILE, "desktop-pet.ws.json");
    assert_eq!(PET_CONSUMER_ROLE, "desktoppet");
    assert_eq!(PET_REQUEST_TIMEOUT, Duration::from_secs(3));
    // 注册名字面量：壳投递侧常量 PLUGIN_FILE_STEM（嵌套 workspace 无法共享）
    // 的测试钉同一字面量——任一侧改动即红（跨 workspace 接缝）
    assert_eq!(PET_PLUGIN_NAME, "plugin_desktoppet");
}

/// 注册名 ≠ role 名（2026-12-26 B2 活体验收缺陷的守卫）：壳曾把与 role 同值
/// 的裸身份名 `desktoppet` 当 `request_consumer` 路由键，本侧路由校验拒 →
/// `no consumer hub`（pet 反连其实好好的）。两个名字各有用途（role = auth
/// 帧匹配键；注册名 = 枢纽路由键 / 开关键 / 数据目录名）。关系钉死 =
/// 注册名恒为 `plugin_<role>`，且 role 名当路由键必被拒——既有
/// `dispatch_to_slot_rejects_foreign_plugin` 只测了明显的外来名，漏了这
/// 个真实缺陷形态。
#[test]
fn pet_plugin_name_is_distinct_from_role_and_role_is_rejected_as_route_key() {
    assert_eq!(PET_PLUGIN_NAME, format!("plugin_{PET_CONSUMER_ROLE}"));
    assert_ne!(PET_PLUGIN_NAME, PET_CONSUMER_ROLE);
    let slot = test_hub_slot(PET_PLUGIN_NAME);
    let err = dispatch_to_slot(
        Some(&slot),
        PET_CONSUMER_ROLE,
        "PING",
        Duration::from_millis(50),
    )
    .unwrap_err();
    assert!(
        err.contains("no consumer hub"),
        "role 名不得当路由键（与壳实际传错的名字同形态）: {err}"
    );
    // 对照：注册名通过路由校验（走到枢纽层——无连接 = 诚实连接类错误，
    // 不是路由拒绝）
    let ok_route = dispatch_to_slot(
        Some(&slot),
        PET_PLUGIN_NAME,
        "PING",
        Duration::from_millis(50),
    )
    .unwrap_err();
    assert!(
        !ok_route.contains("no consumer hub"),
        "注册名必须通过路由校验: {ok_route}"
    );
}

// ---- 纯函数面 ----

#[test]
fn pet_ws_url_derives_from_real_bound_addr() {
    let url = |s: &str| pet_ws_url(s.parse::<std::net::SocketAddr>().unwrap()).unwrap();
    // 未指定地址 → 回环（同机恒可达）。
    assert_eq!(url("0.0.0.0:49000"), "ws://127.0.0.1:49000/ws");
    assert_eq!(url("[::]:49000"), "ws://[::1]:49000/ws");
    // 回环/具体地址 → bind 到哪个连哪个。
    assert_eq!(url("127.0.0.1:1"), "ws://127.0.0.1:1/ws");
    assert_eq!(url("192.168.1.5:65535"), "ws://192.168.1.5:65535/ws");
    assert_eq!(url("[::1]:49000"), "ws://[::1]:49000/ws");
    assert_eq!(url("[fe80::1]:49000"), "ws://[fe80::1]:49000/ws");
}

#[test]
fn pet_ws_url_rejects_port_zero() {
    let err = pet_ws_url("0.0.0.0:0".parse().unwrap()).unwrap_err();
    assert!(err.contains("0"), "端口 0 = bind 结果异常必须拒绝: {err}");
}

#[test]
fn pet_ws_config_json_has_url_and_token() {
    let v: serde_json::Value =
        serde_json::from_str(&pet_ws_config_json("ws://127.0.0.1:49000/ws", "abc")).unwrap();
    assert_eq!(v["ws"], "ws://127.0.0.1:49000/ws");
    assert_eq!(v["token"], "abc");
    assert_eq!(
        v.as_object().map(|o| o.len()),
        Some(2),
        "只允许 ws/token 两键"
    );
}

#[test]
fn pet_ws_config_path_derives_from_owned_config_dir() {
    let p = pet_ws_config_path(Path::new("/ws"), "plugin_desktoppet");
    assert!(
        p.ends_with(std::path::Path::new(
            "config/plugins/plugin_desktoppet/desktop-pet.ws.json"
        )),
        "路径派生必须落在插件自有配置目录: {}",
        p.display()
    );
}

#[test]
fn random_hex_token_is_64_hex_chars_and_unique() {
    let t = random_hex_token().unwrap();
    assert_eq!(t.len(), 64, "32B = 64 hex 字符");
    assert!(t.chars().all(|c| c.is_ascii_hexdigit()));
    assert_ne!(random_hex_token().unwrap(), t, "两次生成必须不同");
}

// ---- PetConsumer ----

#[test]
fn pet_consumer_role_is_desktoppet() {
    let c = PetConsumer::new("t".to_string(), Arc::new(ConsumerHub::new()));
    assert_eq!(c.role(), "desktoppet");
}

#[test]
fn pet_consumer_authenticate_matches_only_expected_token() {
    let c = PetConsumer::new("tok-a".to_string(), Arc::new(ConsumerHub::new()));
    assert!(c.authenticate("tok-a"));
    assert!(!c.authenticate("tok-b"));
    assert!(!c.authenticate(""));
    assert!(!c.authenticate("TOK-A"), "大小写敏感（恒时比较不宽松匹配）");
}

#[test]
fn pet_consumer_on_disconnect_without_connection_is_safe() {
    let c = PetConsumer::new("t".to_string(), Arc::new(ConsumerHub::new()));
    c.on_disconnect("sess-1"); // 无连接 = no-op 不 panic
    c.on_disconnect(""); // 空 session 同样安全
}

// ---- dispatch_to_slot（路由校验 + 枢纽诚实错误）----

#[test]
fn dispatch_to_slot_requires_assembled_hub() {
    let err =
        dispatch_to_slot(None, "plugin_desktoppet", "PING", Duration::from_millis(50)).unwrap_err();
    assert!(err.contains("not assembled"), "未装配诚实报错: {err}");
}

#[test]
fn dispatch_to_slot_rejects_foreign_plugin() {
    let slot = test_hub_slot("plugin_desktoppet");
    let err = dispatch_to_slot(
        Some(&slot),
        "plugin_other",
        "PING",
        Duration::from_millis(50),
    )
    .unwrap_err();
    assert!(
        err.contains("plugin_other"),
        "未注册名点名拒绝，不跨消费方误路由: {err}"
    );
}

// 注意：必须普通 #[test]（非 #[tokio::test]）——dispatch_to_slot 内部自建
// current-thread runtime block_on，外层再有 runtime = 「cannot start a
// runtime from within a runtime」panic。
#[test]
fn dispatch_to_slot_reports_no_connection_honestly() {
    let slot = test_hub_slot("plugin_desktoppet");
    let err = dispatch_to_slot(
        Some(&slot),
        "plugin_desktoppet",
        "PING",
        Duration::from_millis(50),
    )
    .unwrap_err();
    assert!(
        err.contains("no active consumer connection"),
        "正确路由 + 无连接 = 枢纽诚实报错（不是未接线/未装配文案）: {err}"
    );
}

// ---- build_pet_link / write_pet_link_file / publish_to_slot ----

#[test]
fn build_pet_link_wires_registry_without_touching_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let comps = build_pet_link(tmp.path(), "plugin_desktoppet").unwrap();

    // 装配期不落盘——端点此刻未知（bind 后才发布），文件必须缺席。
    assert!(
        !comps.ws_config_path.exists(),
        "装配期不得写反连配置: {}",
        comps.ws_config_path.display()
    );
    assert_eq!(comps.token.len(), 64, "32B hex token");

    // 注册表接线：role 可查 + token 校验通过（build 未触静态槽——registry
    // 是产物自有实例）。
    let consumer = comps.registry.find(PET_CONSUMER_ROLE).unwrap();
    assert!(consumer.authenticate(&comps.token));
    assert!(!consumer.authenticate("wrong"));
}

#[test]
fn write_pet_link_file_uses_bound_addr_and_keeps_token() {
    let tmp = tempfile::tempdir().unwrap();
    let link = PetLinkFile {
        ws_config_path: pet_ws_config_path(tmp.path(), "plugin_desktoppet"),
        token: "abc123".to_string(),
    };
    // 端口走查场景：配置 49000 被占、真实落 49002——文件必须是真实端口。
    let url = write_pet_link_file(&link, "0.0.0.0:49002".parse().unwrap()).unwrap();
    assert_eq!(url, "ws://127.0.0.1:49002/ws");

    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&link.ws_config_path).unwrap()).unwrap();
    assert_eq!(v["ws"], "ws://127.0.0.1:49002/ws");
    assert_eq!(v["token"], "abc123");
    assert_eq!(
        v.as_object().map(|o| o.len()),
        Some(2),
        "只允许 ws/token 两键"
    );
}

#[test]
fn write_pet_link_file_rejects_port_zero_without_writing() {
    let tmp = tempfile::tempdir().unwrap();
    let link = PetLinkFile {
        ws_config_path: pet_ws_config_path(tmp.path(), "plugin_desktoppet"),
        token: "abc123".to_string(),
    };
    let err = write_pet_link_file(&link, "0.0.0.0:0".parse().unwrap()).unwrap_err();
    assert!(err.contains("0"), "端口闸先于落盘: {err}");
    assert!(
        !link.ws_config_path.exists(),
        "拒绝路径不得落盘: {}",
        link.ws_config_path.display()
    );
}

#[test]
fn publish_to_slot_without_assembled_hub_is_noop() {
    // 桌宠通道禁用 = 未装配 = 非错误（gateway 不被可选件绑架）。
    assert!(!publish_to_slot(None, "0.0.0.0:49000".parse().unwrap()).unwrap());
}

#[test]
fn publish_to_slot_writes_config_for_assembled_hub() {
    let tmp = tempfile::tempdir().unwrap();
    let mut slot = test_hub_slot("plugin_desktoppet");
    slot.link.ws_config_path = pet_ws_config_path(tmp.path(), "plugin_desktoppet");
    slot.link.token = "tok".to_string();

    assert!(publish_to_slot(Some(&slot), "127.0.0.1:49123".parse().unwrap()).unwrap());
    let raw = std::fs::read_to_string(&slot.link.ws_config_path).unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(v["ws"], "ws://127.0.0.1:49123/ws");
    assert_eq!(v["token"], "tok");
}

// ---- install_pet_link（进程级槽接线；gateway 装配路径（init_web）也会调用——
//      本测试只断言自身 install 生效，不与进程入口做端到端组合）----

#[test]
fn install_pet_link_wires_static_slots() {
    let tmp = tempfile::tempdir().unwrap();
    let comps = build_pet_link(tmp.path(), "plugin_desktoppet").unwrap();
    install_pet_link(&comps, "plugin_desktoppet");

    // 枢纽槽在场可取（OnceLock set 失败会静默丢失——本断言守住）。
    assert!(pet_hub().is_some(), "枢纽槽必须已装配");
    // 发布的 token 与注册表校验源同源（pet 读文件拿到的 token 必能过鉴权）。
    assert!(
        comps
            .registry
            .find(PET_CONSUMER_ROLE)
            .unwrap()
            .authenticate(&comps.token)
    );
    // 进程槽发布→落盘链路归 publish_to_slot_writes_config_for_assembled_hub
    // （显式注入槽，无进程态）——本测试不再走 publish_pet_link 进程入口：
    // 全量套件里 gateway 装配矩阵测试并行 install 同一 OnceLock，先到先得
    // 会让本测试读到别人的装配产物（NotFound 假红），端到端组合由生产
    // services.rs Step 17 路径自身保证。
}

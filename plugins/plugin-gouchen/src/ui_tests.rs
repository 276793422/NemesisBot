//! GCUI 勾陈 UI 框架——插件侧契约自证测试。
//!
//! 钉的是「插件自报的东西自洽」：manifest 过契约校验器（宿主装载期还会按
//! 同一副本再验一遍，这里是第二道闸）、资源三件套名字合法/信封可解、
//! index.html 服务端渲染两占位符落位、framework.js 与宿主桥接协议的字符串
//! 契约（握手/兑换/直调/事件流端点 + 五分区注册表与 manifest 分区集一致）。
//! 协议字符串测试是**漂移警报**：宿主 shell / WSAPI / SSE 端点任一侧改名，
//! 这里先红，提示同步框架 JS。

use crate::native_plugin::{
    UiToolScope, parse_tools_list, parse_ui_manifest, validate_ui_resource_name,
};
use crate::{
    TOOLS_LIST_JSON, UI_FRAMEWORK_CSS, UI_FRAMEWORK_JS, UI_MANIFEST_JSON, ui_index_html,
    ui_resource_payload, ui_version,
};

/// manifest 过契约校验器 + 关键字段（P1 批次 D 15 分区 + 回连页 16 分区版面）。
#[test]
fn ui_manifest_parses_and_matches_growth_table() {
    let m = parse_ui_manifest(UI_MANIFEST_JSON).expect("UI_MANIFEST_JSON 必须过契约校验器");
    assert_eq!(m.title, "勾陈上宫天皇大帝系统");
    assert_eq!(m.version, "0.7.0");
    assert_eq!(
        m.nav_label.as_deref(),
        Some("勾陈系统"),
        "侧栏短名（标签列空间有限；宿主前端 nav_label || title 回落链）"
    );
    assert!(
        matches!(m.ui_tool_scope, UiToolScope::Write),
        "写类子动作在场，scope 必须 write（诚实声明）"
    );
    let ids: Vec<&str> = m.sections.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "home",
            "overview",
            "web_recon",
            "web_detect",
            "web_action",
            "web_flag",
            "web_cs",
            "web_records",
            "defense_monitor",
            "defense_traffic",
            "defense_handle",
            "defense_harden",
            "defense_backup",
            "defense_asset",
            "defense_hook",
            "defense_judge",
            "settings",
        ],
        "分区集 = 批次版面（顺序即导航序；WEB/防守组连续排列）"
    );
    assert_eq!(
        m.sections.iter().filter(|s| s.entry).count(),
        1,
        "entry 唯一"
    );
    assert_eq!(m.sections[0].id, "home");
    assert_eq!(m.sections[0].label, "首页");
    assert_eq!(m.sections[3].label, "检测研判", "P1 活体分区");
    assert_eq!(m.sections.last().unwrap().label, "设置");
    // 批次角标（灰置分区注记批次，点亮分区空——D4 契约）：
    // web_action 批次三点亮（批次三 E 收口）= 空；web_flag 批次二点亮 = 空；
    // 防守批次四 A/B/C/D/E 点亮八枚（文件监控/流量与日志/备份恢复/防守研判
    // 视图/处置/加固/现场件/hook）= 空，防守组无灰置余量。
    let badge_of = |id: &str| -> &str {
        m.sections
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.badge.as_str())
            .unwrap_or("?")
    };
    assert_eq!(badge_of("web_action"), "");
    assert_eq!(badge_of("defense_monitor"), "", "文件监控批次四 A 点亮");
    assert_eq!(badge_of("defense_traffic"), "", "流量与日志批次四 B 点亮");
    assert_eq!(badge_of("defense_backup"), "", "备份恢复批次四 A 点亮");
    assert_eq!(badge_of("defense_judge"), "", "防守研判视图批次四 C 点亮");
    assert_eq!(badge_of("defense_handle"), "", "处置批次四 D 点亮");
    assert_eq!(badge_of("defense_harden"), "", "加固批次四 D 点亮");
    assert_eq!(badge_of("defense_asset"), "", "现场件批次四 E 点亮");
    assert_eq!(badge_of("defense_hook"), "", "hook 批次四 E 点亮");
    for id in [
        "home",
        "overview",
        "web_recon",
        "web_detect",
        "web_action",
        "web_flag",
        "web_cs",
        "settings",
    ] {
        assert_eq!(badge_of(id), "", "点亮分区 {id} 无角标");
    }
}

/// 宿主 shell 分组语义（同 group 字段连续分区归一组，组序 = 首现序）：
/// 同名 group 的分区必须各自连续排列，独立分区（group 空）不夹在组中间。
#[test]
fn ui_manifest_groups_are_consecutive() {
    let m = parse_ui_manifest(UI_MANIFEST_JSON).expect("manifest 必须可解析");
    let mut seen_groups: Vec<&str> = Vec::new();
    let mut current: Option<&str> = None;
    for s in &m.sections {
        let g = if s.group.is_empty() {
            None
        } else {
            Some(s.group.as_str())
        };
        if g != current {
            if let Some(name) = g {
                assert!(
                    !seen_groups.contains(&name),
                    "分组 {name} 分区不连续（宿主 shell 会拆成两组）"
                );
                seen_groups.push(name);
            }
            current = g;
        }
    }
    assert_eq!(seen_groups, vec!["WEB", "防守", "配置"], "组序 = 首现序");
    // 组内成员数（WEB 六枚 / 防守八项 / settings 独立）。
    let count = |name: &str| m.sections.iter().filter(|s| s.group == name).count();
    assert_eq!(count("WEB"), 6);
    assert_eq!(count("防守"), 8);
}

/// nav_label 契约边界：缺席 = None（旧清单形态零迁移）；越界（空/超 16
/// 字符）诚实拒载。
#[test]
fn ui_manifest_nav_label_contract_edges() {
    let base =
        r#"{"version":"1","title":"工作台","sections":[{"id":"a","label":"A","entry":true}]}"#;
    let m = parse_ui_manifest(base).expect("无 nav_label 旧形态必须可解析");
    assert!(m.nav_label.is_none(), "缺席 = None");

    for bad in [
        r#"{"version":"1","title":"工作台","nav_label":"","sections":[{"id":"a","label":"A","entry":true}]}"#,
        r#"{"version":"1","title":"工作台","nav_label":"这个侧栏短名实在太长了肯定放不下来","sections":[{"id":"a","label":"A","entry":true}]}"#,
    ] {
        let e = parse_ui_manifest(bad).expect_err("越界 nav_label 必须拒载");
        assert!(e.contains("nav_label"), "拒载原因点名字段: {e}");
    }
    let ok = r#"{"version":"1","title":"工作台","nav_label":"勾陈系统","sections":[{"id":"a","label":"A","entry":true}]}"#;
    assert_eq!(
        parse_ui_manifest(ok)
            .expect("16 字符内必须可解析")
            .nav_label
            .as_deref(),
        Some("勾陈系统")
    );
}

/// 资源三件套：名字过契约校验、存在、mime 合法、base64 可解、非空。
#[test]
fn ui_resources_are_valid_contract_envelopes() {
    for name in ["index.html", "framework.css", "framework.js"] {
        validate_ui_resource_name(name).unwrap_or_else(|e| panic!("资源名 {name} 不过契约: {e}"));
        let json = ui_resource_payload(name).unwrap_or_else(|| panic!("资源 {name} 缺席"));
        let env: crate::native_plugin::NpUiResource =
            serde_json::from_str(&json).unwrap_or_else(|e| panic!("资源 {name} 信封不可解: {e}"));
        assert!(
            env.mime.contains('/'),
            "资源 {name} mime 必须 type/subtype 形态: {}",
            env.mime
        );
        use base64::Engine as _;
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&env.data_base64)
            .unwrap_or_else(|e| panic!("资源 {name} base64 不可解: {e}"));
        assert!(!decoded.is_empty(), "资源 {name} 载荷为空");
    }
}

/// 未知名诚实 None（宿主 404 路径）。
#[test]
fn ui_resource_unknown_name_is_none() {
    assert!(ui_resource_payload("nope.js").is_none());
    assert!(ui_resource_payload("../escape.html").is_none());
}

/// index.html 服务端渲染：版本占位符 = manifest version 单一真相源；快照
/// 脚本落位（测试进程无 np_init → 快照 = null 诚实形态）。
#[test]
fn ui_index_render_binds_version_and_snapshot() {
    let html = ui_index_html();
    assert!(
        html.contains(&format!("window.GCUI_VERSION = \"{}\";", ui_version())),
        "版本占位符必须替换为 manifest version（cache-bust 单一真相源）"
    );
    assert!(!html.contains("__GCUI_VER__"), "版本占位符不得残留");
    assert!(
        html.contains("window.__NP_STATUS__ = null;"),
        "未初始化态嵌 null（诚实占位）"
    );
    assert!(!html.contains("__NP_SNAPSHOT__"), "快照占位符不得残留");
    // 引用面：样式与框架脚本两子资源在页面上可达。
    assert!(html.contains("framework.css"));
    assert!(html.contains("framework.js"));
}

/// 快照嵌入脚本转义：`</script>` 形态的路径值不得断开脚本标签（XSS 纵深）。
#[test]
fn ui_snapshot_script_escapes_lt() {
    let out = crate::snapshot_script(r#"{"config_dir":"C:\\a</script><b>"}"#);
    assert!(
        !out.contains("</script>"),
        "转义后不得出现字面 </script>: {out}"
    );
    assert!(
        out.contains("\\u003c/script>"),
        "开尖括号必须转义为 JSON unicode 形态: {out}"
    );
    // 转义产物仍是合法 JSON（\u003c 是合法转义，语义不变）。
    let parsed: serde_json::Value = serde_json::from_str(
        out.trim_start_matches("window.__NP_STATUS__ = ")
            .trim_end_matches(';'),
    )
    .expect("转义后的快照必须仍是合法 JSON");
    assert_eq!(
        parsed["config_dir"], r#"C:\a</script><b>"#,
        "转义不得改变 JSON 语义"
    );
}

/// 双工具分区纪律（2026-12-06 单工具拍板 → 批次四 D1 升双工具：防守翼子
/// 动作集加入后单 description 撞 4000 字节帽，分 `action`（攻击翼 86 子
/// 动作）/ `defense`（防守翼子动作）两工具按子动作分发；能力生长各走各的
/// 枚举不走工具数量；宿主 dispatch_tool 按裸名路由——零宿主 diff）。
/// 批次 D 得分物八子动作 + 批次二目标六/数据集四 + 批次 B 侦察五/探测二 +
/// 批次 C 入口八/缴获三 + P1 八子动作 = 44 子动作枚举 + operation_type 升
/// write + 参数全句柄化（无自由载荷文本槽）。目标六 = 计划表五动作 +
/// target_enable（禁用的逆转移——入口/缴获/得分物按 target_id 归属，禁用
/// 后若只能移除重接会丢身份关联，故补）；侦察五 = 计划四动作 + recon_tables
/// （数据面直读——UI 渲染命令表/端口族表单命令拉全，免四命令拼装）。
/// 防守翼批次四 A 九子动作 = 监控五（mon_baseline/scan/status/watch/changes）
/// + 备份四（bk_take/list/restore/policy）。
#[test]
fn tools_list_is_dual_tool_partition() {
    let list = parse_tools_list(TOOLS_LIST_JSON).expect("TOOLS_LIST_JSON 必须过契约校验器");
    assert_eq!(list.len(), 2, "双工具分区：恰好 action + defense 两工具");
    // —— 攻击翼 action（95 子动作枚举不变）——
    let t = list
        .iter()
        .find(|t| t.name == "action")
        .expect("action 工具在场");
    assert_eq!(t.operation_type, "write", "写类子动作在场——诚实升 write");
    assert_eq!(t.mode, "sync");
    let required = t
        .parameters
        .get("required")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>())
        .unwrap_or_default();
    assert!(
        required.contains(&"action"),
        "parameters schema 必填 action（单工具入口缺它无法分发）"
    );
    let actions = t
        .parameters
        .get("properties")
        .and_then(|p| p.get("action"))
        .and_then(|a| a.get("enum"))
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>())
        .unwrap_or_default();
    assert_eq!(
        actions,
        vec![
            "status",
            "scan_start",
            "scan_status",
            "scan_cancel",
            "issue_list",
            "issue_get",
            "issue_feedback",
            "issue_rejudge",
            "target_list",
            "target_add",
            "target_disable",
            "target_enable",
            "target_remove",
            "target_select",
            "dataset_status",
            "dataset_init",
            "dataset_archive",
            "dataset_clear",
            "recon_run",
            "recon_list",
            "recon_get",
            "recon_diff",
            "recon_tables",
            "probe_run",
            "probe_get",
            "entry_add",
            "entry_list",
            "entry_get",
            "entry_update",
            "entry_probe",
            "entry_send",
            "entry_note",
            "entry_delete",
            "entry_exec",
            "act_list",
            "act_get",
            "act_run",
            "act_runs",
            "act_run_get",
            "pipe_list",
            "pipe_get",
            "pipe_save",
            "pipe_run",
            "pipe_runs",
            "pipe_run_get",
            "pipe_cancel",
            "plan_save",
            "plan_approve",
            "plan_revoke",
            "plan_list",
            "schedule_save",
            "schedule_enable",
            "schedule_disable",
            "schedule_remove",
            "schedule_list",
            "schedule_get",
            "schedule_run_now",
            "capture_add",
            "capture_list",
            "capture_confirm",
            "flag_add",
            "flag_list",
            "flag_submit",
            "flag_backfill",
            "channel_get",
            "channel_set",
            "channel_test",
            "rule_test",
            "rule_stats",
            "payload_add",
            "payload_list",
            "payload_remove",
            "payload_serve",
            "payload_status",
            "script_run",
            "intel_add",
            "intel_list",
            "intel_search",
            "intel_match",
            "intel_remove",
            "lang_list",
            "bd_site_eval",
            "bd_deploy",
            "capture_leverage",
            "diag_run",
            "recap_run",
            "dossier_export",
            "event_list",
            "cs_listen",
            "cs_status",
            "cs_list",
            "cs_wait",
            "cs_exec",
            "cs_kill",
            "cs_render",
            "cs_launch",
        ],
        "action 枚举 = 96 子动作全量（P1 八 + 批次二目标六/数据集四 + 批次 B 侦察五/探测二 + 批次 C 入口八/缴获三 + 批次 D 得分物四/通道/规则面八 + 批次三 A 执行通道一/动作五 + 批次三 B 流水线七 + 批次三 C 计划五/调度七 + 批次三 D 载荷五/脚本一/情报五 + 批次三 E 后门三/利用一 + 批次五 B 诊断一 + 批次五 C 复盘一/战报导出一/行动记录一 + CS 回连八）"
    );
    // 清单自洽：description 逐子动作带说明（枚举里有名字、说明里缺席 =
    // 模型无从得知语义）。分发臂全覆盖归 tool_tests.rs（要真 PluginState）。
    let desc = &t.description;
    for a in &actions {
        assert!(
            desc.contains(&format!("{a}=")),
            "description 缺子动作 {a} 的说明"
        );
    }
    // —— 防守翼 defense（批次四 A/B/C/D/E 三十子动作枚举）——
    let d = list
        .iter()
        .find(|t| t.name == "defense")
        .expect("defense 工具在场");
    assert_eq!(d.operation_type, "write", "写类子动作在场——诚实升 write");
    assert_eq!(d.mode, "sync");
    let dreq = d
        .parameters
        .get("required")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>())
        .unwrap_or_default();
    assert!(dreq.contains(&"action"), "defense schema 必填 action");
    let dactions = d
        .parameters
        .get("properties")
        .and_then(|p| p.get("action"))
        .and_then(|a| a.get("enum"))
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>())
        .unwrap_or_default();
    assert_eq!(
        dactions,
        vec![
            "mon_baseline",
            "mon_scan",
            "mon_status",
            "mon_watch",
            "mon_changes",
            "bk_take",
            "bk_list",
            "bk_restore",
            "bk_policy",
            "log_listen",
            "log_events",
            "tap_listen",
            "tap_events",
            "listen_status",
            "exfil_watch",
            "exfil_scan",
            "dj_summary",
            "disp_suspend",
            "disp_resume",
            "disp_repush",
            "disp_list",
            "hd_audit",
            "hd_perms",
            "hd_firewall",
            "hd_check",
            "asset_push",
            "asset_remove",
            "asset_list",
            "hook_set",
            "hook_events",
        ],
        "defense 枚举 = 批次四 A/B/C/D/E 三十子动作（监控五 + 备份四 + 监听五 + 外流研判三 + 处置四 + 加固四 + 现场件三 + hook 两）"
    );
    let ddesc = &d.description;
    for a in &dactions {
        assert!(
            ddesc.contains(&format!("{a}=")),
            "defense description 缺子动作 {a} 的说明"
        );
    }
}

/// 参数句柄化断言（计划 §七.5）：两工具入参 schema 的 properties 恰好是
/// 句柄集——无自由载荷文本槽（payload 类自由文本一律不进 schema）。
/// 防守翼批次四 A/B/C/D/E 独立句柄集二十二键：action/root/paths/enabled/
/// interval_secs/limit/offset/version/keep/bind/listen_port/upstream/pattern/
/// ttl_secs/dry_run/ports/allow_ports/lang/recon_id/name/mode/rules——
/// 都是受控句柄场（root 缺省走档案扫描根、paths 是条目/路径表、
/// interval/version/keep 有档位闸、bind/listen_port/upstream 是 tap 受控三键、
/// pattern 是外流形态正则——启用时必须可编译的受控场、ttl_secs 到期恢复、
/// dry_run 权限臂欲态、ports/allow_ports 防火墙显式端口表、
/// lang/recon_id/name 是现场件受控三键（语言在册/快照探测/裸名基名）、
/// mode/rules 是 hook 受控两键（两档策略/kind:needle 复合规则表））。
/// 批次五 A 增 allow_takeover（AI 代班臂运行期授权——攻击翼句柄，
/// 缺省 false=停步告警永不接管；契约 takeover_ack 确认标记是另一道闸）。
#[test]
fn tools_list_params_are_handle_only() {
    let list = parse_tools_list(TOOLS_LIST_JSON).expect("TOOLS_LIST_JSON 必须过契约校验器");
    let props = list
        .iter()
        .find(|t| t.name == "action")
        .expect("action 工具在场")
        .parameters
        .get("properties")
        .and_then(|v| v.as_object())
        .expect("parameters.properties 必须是对象");
    let mut names: Vec<&str> = props.keys().map(|k| k.as_str()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        vec![
            "action",
            "action_id",
            "allow_takeover",
            "args",
            "baseline_id",
            "before_seq",
            "body",
            "callback_host",
            "callback_port",
            "capture_id",
            "claim",
            "cmd",
            "content",
            "content_b64",
            "cookies",
            "enabled",
            "end_ms",
            "entry",
            "entry_id",
            "entry_ids",
            "exec",
            "expect_host",
            "ext",
            "feedback",
            "field",
            "filename",
            "fingerprints",
            "flag_id",
            "flag_ids",
            "headers",
            "host",
            "intel_id",
            "interp",
            "issue_id",
            "issue_ids",
            "keep",
            "kind",
            "label",
            "lang",
            "layer",
            "limit",
            "method",
            "name",
            "note",
            "obf",
            "obf_key",
            "offset",
            "operator",
            "pass",
            "path",
            "payload_id",
            "pipe",
            "pipe_id",
            "plan",
            "plan_id",
            "port",
            "ports",
            "profile_id",
            "query",
            "reason",
            "recon_id",
            "round",
            "rule_id",
            "rules_json",
            "run_id",
            "sample",
            "scan_id",
            "sched_id",
            "schedule",
            "selfcheck_submit",
            "session_id",
            "shell",
            "source",
            "state",
            "status",
            "target_id",
            "target_ids",
            "timeout_secs",
            "title",
            "token",
            "trigger_template",
            "trigger_url",
            "type",
            "url",
            "vars",
            "vault_alias",
        ],
        "句柄集固定——新增子动作参数必须显式进 schema 与本断言"
    );
    // 受控载荷面豁免键（计划 §四句柄键表点名，都是带帽受控场不是自由
    // payload 槽）：批次 C 三键 body（请求体模板）/ content_b64（缴获内容
    // base64）/ trigger_template（触发模板）；批次 D 一键 content（得分物
    // 内容——短串 ≤256 引擎帽的结构化句柄，非自由 blob）；批次三 D 三键
    // content_b64（载荷内容 ≤1MB 内容寻址）/ args（脚本参数模板——占位符
    // 渲染后空白切分）/ entry（情报条目 JSON——schema 校验对象）。
    // 其余 payload/data/text 类自由文本槽照旧禁止。
    for banned in ["payload", "data", "text"] {
        assert!(!props.contains_key(banned), "禁止自由载荷槽: {banned}");
    }
    // —— defense 翼句柄集（二十二键固定——新子动作参数同样必须显式进本断言）。
    let dprops = list
        .iter()
        .find(|t| t.name == "defense")
        .expect("defense 工具在场")
        .parameters
        .get("properties")
        .and_then(|v| v.as_object())
        .expect("defense parameters.properties 必须是对象");
    let mut dnames: Vec<&str> = dprops.keys().map(|k| k.as_str()).collect();
    dnames.sort_unstable();
    assert_eq!(
        dnames,
        vec![
            "action",
            "allow_ports",
            "bind",
            "dry_run",
            "enabled",
            "interval_secs",
            "keep",
            "lang",
            "limit",
            "listen_port",
            "mode",
            "name",
            "offset",
            "paths",
            "pattern",
            "ports",
            "recon_id",
            "root",
            "rules",
            "ttl_secs",
            "upstream",
            "version",
        ],
        "defense 句柄集固定——都是受控场（root 缺省走档案扫描根、paths 条目表、档位键有闸、tap 三键受控、pattern 外流形态、ttl_secs 到期恢复、dry_run 权限臂欲态、ports/allow_ports 防火墙显式端口表、lang/recon_id/name 现场件三键、mode/rules hook 两键）"
    );
    for banned in ["payload", "data", "text"] {
        assert!(
            !dprops.contains_key(banned),
            "defense 禁止自由载荷槽: {banned}"
        );
    }
}

/// framework.js 与宿主桥接协议的字符串契约（漂移警报——宿主侧改名先红这里）。
#[test]
fn ui_framework_js_pins_host_protocol() {
    let js = UI_FRAMEWORK_JS;
    // 握手协议（shell postMessage：iframe 发起，防票据早于页面就绪丢失）。
    assert!(js.contains("'npui-ready'"), "缺 npui-ready 握手");
    assert!(js.contains("'npui-ticket'"), "缺 npui-ticket 票据接收");
    assert!(js.contains("plugin_gouchen"), "ready 帧必须携带宿主注册名");
    // 票据兑换端点（plugins_ui 兑换路由形态）。
    assert!(js.contains("/ui/exchange"), "缺票据兑换端点");
    // WS 首帧 auth（作用域凭据）+ 请求帧形态。
    assert!(js.contains("/ws"), "缺 WS 端点");
    assert!(js.contains("type: 'auth'"), "缺首帧 auth");
    assert!(js.contains("type: 'request'"), "缺请求帧形态");
    // 直调数据面 + 作用域自证。
    assert!(js.contains("'plugins.native'"), "缺直调模块");
    assert!(js.contains("'plugins.ui'"), "缺 whoami 自证模块");
    assert!(js.contains("'whoami'"), "缺作用域自证命令");
    // 每插件事件流端点（fetch + x-auth-token 头——EventSource 设不了自定义头）。
    assert!(js.contains("/events/stream"), "缺每插件事件流端点");
    assert!(js.contains("x-auth-token"), "缺 SSE 凭据头");
    assert!(js.contains("last-event-id"), "缺断点续传游标头");
    assert!(
        js.contains("native_tool.finished"),
        "事件流渲染必须消费工具完成事件"
    );
    // 响应裁决按 error 字段（宿主 ProtocolMessage：成功不带 error、失败
    // error 字符串，没有 ok 字段）——按 ok===false 判失败会把失败当成功。
    assert!(
        js.contains("m.error !== undefined && m.error !== null"),
        "响应失败裁决必须按 error 字段在场与否"
    );
    assert!(
        !js.contains("m.ok === false"),
        "宿主响应没有 ok 字段——不得按 ok 判失败（失败会被 resolve 吞掉）"
    );
    // 握手收帧只认父窗口 + 同源（同源兄弟 iframe 可伪造票据）。
    assert!(
        js.contains("ev.source !== parent || ev.origin !== location.origin"),
        "npui-ticket 收帧必须校验 source=父窗口 + 同源"
    );
    // 双工具分区（批次四 D1）：攻击页 call() 恒发裸名 action、防守页
    // dcall() 恒发裸名 defense，两者都把子动作名并入 args.action。
    assert!(
        js.contains("tool: 'action'"),
        "攻击翼直调必须走裸名 action 路由"
    );
    assert!(
        js.contains("tool: 'defense'"),
        "防守翼直调必须走裸名 defense 路由（dcall）"
    );
    assert!(
        js.contains("function dcall(action, args)"),
        "防守翼直调必须经 dcall 包装（缺它防守页没数据面）"
    );
    assert!(
        js.contains("merged.action = action"),
        "子动作名必须并入 args.action"
    );
    // 页面品牌名与 manifest title 同步（TITLE 常量，顶栏自绘部分）。
    assert!(
        js.contains("勾陈上宫天皇大帝系统"),
        "页面顶栏品牌名必须是勾陈上宫天皇大帝系统"
    );
}

/// 自回声闸 + 行动记录页契约（P0 回归锁，2026-12-08 网关打满事故）：
/// native_tool.finished 事件对本页自身直调也会广播（session_key =
/// `ui-native:<plugin>`），事件驱动刷新若对它再发起调用即成「调用→事件
/// →再调用」自激励环——打开任一分区就把 ui-native 串行通道打满（实录：
/// 每秒 ~26 次调用指数增长、网关日志 20 分钟 2GB）。回归锁两层：①订阅
/// 面（isEchoEvent / onForeignToolFinished 必须在场且回声判定按
/// ui-native: 前缀）；②结构锁（任何 onEvent 监听体内不得直接发起
/// call()/dcall()——现存两处合法形态：总览实时流纯 DOM 追加、闸自身转发）。
#[test]
fn ui_framework_js_echo_gate_and_records_pins() {
    let js = UI_FRAMEWORK_JS;
    assert!(
        js.contains("function isEchoEvent(ev)"),
        "缺自回声判定（isEchoEvent）"
    );
    assert!(
        js.contains("function onForeignToolFinished(fn)"),
        "缺过滤订阅面（onForeignToolFinished）"
    );
    assert!(
        js.contains("indexOf('ui-native:') === 0"),
        "回声判定必须按 session_key 的 ui-native: 前缀"
    );
    assert!(
        js.contains("写后显式刷新（自回声闸"),
        "entry_update 落入口必须写后显式刷新（唯一曾依赖回声刷新的写点）"
    );
    assert!(
        js.contains("call('event_list'"),
        "行动记录页必须有 event_list 数据面"
    );
    // SECTIONS 注册表与 manifest 各多一枚（行多空格对齐——去空白比对）。
    let normalized: String = js.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        normalized.contains("web_records:{title:'行动记录',render:renderWebRecords}"),
        "SECTIONS 注册表缺行动记录分区"
    );
    // 结构锁：配对花括号提取全部 onEvent 监听体，逐体断言无直接调用。
    let bodies = on_event_bodies(js);
    assert!(
        bodies.len() >= 2,
        "onEvent 监听提取异常（实时流 + 闸自身至少两处）: {}",
        bodies.len()
    );
    for b in &bodies {
        assert!(
            !b.contains("call("),
            "onEvent 监听体内直接发起调用 = 自激励环回归（统一改走 onForeignToolFinished）: {}",
            &b[..b.len().min(200)]
        );
    }
}

/// 页内分区导航契约（GCUI.navigate）的回归锁：hash 变更只换分区体、桥接
/// 会话不重放。onWsReady 是全部数据分区的首载挂钩——只挂 ws 步进监听时，
/// 侧栏切进来的分区等不到第二个 ws ok 步进，整页空壳（2026-12-08 真浏览器
/// 实录：21 处调用点无一幸免，首载分区有数据、页内切进来的全是空壳，须
/// 手动点刷新）。锁三层：①已就绪桥必须延后一拍立即补拍；②步进监听仍在
/// （首载 + 断线重连后的再刷新）；③全文件只许 onWsReady 一处监听 ws 步进
/// ——分区渲染器私挂同类监听 = 同款空壳回归。
#[test]
fn ui_framework_js_in_doc_navigation_catch_up_pin() {
    let js = UI_FRAMEWORK_JS;
    let body = fn_body(js, "function onWsReady(fn)");
    assert!(!body.is_empty(), "缺 onWsReady（数据分区首载挂钩）");
    assert!(
        body.contains("if (bridge.wsReady) setTimeout(safe, 0);"),
        "桥已就绪时 onWsReady 必须立即补拍（页内分区导航下握手不重放）"
    );
    assert!(
        body.contains("m.step === 'ws' && m.state === 'ok'"),
        "ws ok 步进监听必须在场（首载 + 断线重连后的再刷新）"
    );
    assert_eq!(
        js.matches("step === 'ws'").count(),
        1,
        "ws 步进监听只许住在 onWsReady 一处（分区私挂 = 页内切换空壳回归）"
    );
    assert!(
        js.contains("window.addEventListener('hashchange'"),
        "页内分区导航必须由 hashchange 驱动"
    );
}

/// 行动记录页正文面：账本即内容面——cs.exec 输出 / 提交回执随行入账，
/// 详情必须先出人读正文再附原始 JSON；输出随行入账之前落盘的旧记录如实
/// 注记「只留字节数」。他人驱动的变更自动重拉，但读详情 / 翻过页时让位
/// （徽标催手动查询——不收回读者正在看的内容）。
#[test]
fn ui_framework_js_records_detail_pins() {
    let js = UI_FRAMEWORK_JS;
    let page = fn_body(js, "function renderWebRecords(root)");
    assert!(!page.is_empty(), "缺行动记录分区渲染器");
    assert!(
        page.contains("onWsReady("),
        "行动记录页首载必须走 onWsReady（页内切进来即有数据）"
    );
    assert!(
        page.contains("onForeignToolFinished("),
        "行动记录页必须订阅他人驱动的工具完成（agent 干活后自动跟上）"
    );
    assert!(
        page.contains("if (hasOpenDetail() || deepLoaded)"),
        "读详情 / 翻过页时自动重拉必须让位"
    );
    let detail = fn_body(js, "function recordDetail(ev)");
    assert!(!detail.is_empty(), "缺记录详情构造（recordDetail）");
    assert!(
        detail.contains("class: 'gc-record-output'"),
        "带正文的记录必须先出人读正文"
    );
    assert!(
        detail.contains("class: 'gc-record-json'"),
        "记录详情必须附原始 JSON"
    );
    assert!(
        detail.contains("账本只留了字节数"),
        "输出随行入账之前的旧记录必须如实注记（不伪造正文）"
    );
    for sel in [
        ".gc-records-sum",
        ".gc-record-row",
        ".gc-record-detail",
        ".gc-record-output",
        ".gc-record-json",
    ] {
        assert!(
            UI_FRAMEWORK_CSS.contains(sel),
            "framework.css 缺行动记录样式 {sel}"
        );
    }
}

/// 行动记录页跟拍：finished 事件只到「工具返回」那一刻——工具返回之后才
/// 落盘的后续记录（cs_launch 返回 → 握手线程异步入册 → cs.connected 晚
/// ~0.2-1s；账本实录 29→30 相隔 227ms）与不经工具调用的落盘（周期巡逻
/// 计划 / 载荷敲门 / 断链清扫）都听不到事件，页子停在旧样子。锁：①重拉后
/// 尾随两拍 + 常驻 5s 一拍，同走「阅读让位」闸（与 finished 来路共用
/// onGrowth——让位规则不分来路）；②探测只比总条数，定时器驱动不在监听体
/// 里发调用（自回声闸纪律）；③分区切走自停；④带过滤时重拉不碰基线。
#[test]
fn ui_framework_js_records_growth_probe_pins() {
    let js = UI_FRAMEWORK_JS;
    let page = fn_body(js, "function renderWebRecords(root)");
    assert!(!page.is_empty(), "缺行动记录分区渲染器");
    assert!(
        page.contains("function pollGrowth()"),
        "缺账本增量探测（pollGrowth）"
    );
    assert!(
        page.contains("call('event_list', { limit: 1 })"),
        "增量探测必须是 limit:1 的轻拍（整页拉取归 reload）"
    );
    assert!(
        page.contains("var grew = ledgerTotal !== null && total > ledgerTotal;"),
        "探测只比总条数（不过滤）——没长不动页面"
    );
    assert!(
        page.contains("if (grew) onGrowth();"),
        "探测到增长必须走与 finished 同一道闸"
    );
    assert!(
        page.contains("trailAfterReload();"),
        "重拉后必须尾随探测（工具返回之后才落盘的后续记录）"
    );
    assert!(
        page.contains("var waits = [1500, 2500];"),
        "尾随两拍节奏被改（1.5s / 再 2.5s）——慢握手会漏"
    );
    assert!(page.contains("}, 5000);"), "常驻探测 5s 一拍必须在场");
    assert!(
        page.contains("clearInterval(tick);"),
        "分区切走常驻探测必须自停（不留空转定时器）"
    );
    assert!(
        page.contains("if (!filterEl.value.trim()) ledgerTotal = v.total_matched || 0;"),
        "不带过滤时重拉总数即探测基线；带过滤时不得把命中数当总数"
    );
    // 让位规则不分来路：finished 订阅必须挂同一个 onGrowth（不许私挂第二套）。
    assert!(
        page.contains("onForeignToolFinished(onGrowth);"),
        "finished 来路必须与探测共用 onGrowth 闸"
    );
    assert_eq!(
        page.matches("onForeignToolFinished(").count(),
        1,
        "行动记录页 finished 订阅只许一处"
    );
    // 自回声闸：监听体内不得直接发调用（三条来路都走定时器/显式刷新）。
    for b in on_event_bodies(js) {
        assert!(
            !b.contains("call("),
            "onEvent 监听体内直接发起调用 = 自激励环回归: {}",
            &b[..b.len().min(200)]
        );
    }
}

/// 回连页跟拍（2026-12-08 真浏览器实录）：页面投放成功、账本已记
/// cs.connected，在册会话表却停在「暂无在册会话」直到手点刷新——触发确认体
/// （GCOK）先于握手线程入册，投放返回那一刻 cs_list 还是 0 条，页内没有任何
/// 后续跟拍。锁：①投放后数秒内连拍四拍；②有在册会话才 5s 保活（断链出册 /
/// 空闲走字 / 最近拒绝都是不经页面事件的异步态），空表零轮询；③弹窗开着
/// 不重绘、分区切走自停；④投放注记按引擎回执分档如实转述——确认体 / 已拉起
/// / 触发失败或非确认体（跟拍）/ 未触发（不跟拍、不报投放完成）；⑤空表不剩
/// 光表头；⑥断开回执暂存（紧随的表重绘不冲掉）；⑦表格样式在场（13 处表格
/// 此前无规则裸奔）。
#[test]
fn ui_framework_web_cs_follow_up_pins() {
    let js = UI_FRAMEWORK_JS;
    let page = fn_body(js, "function renderWebCs(root)");
    assert!(!page.is_empty(), "缺回连分区渲染器");
    // ① 投放后连拍。
    assert!(
        page.contains("if (oc.fired) settleSessions([400, 800, 1600, 3200]);"),
        "投放已触发后必须数秒内连拍会话表（回连入册是异步的）"
    );
    // ② 保活：有在册会话才 5s 一拍，空表停。
    assert!(
        page.contains("if (sessionCount > 0 && keepAlive === null)"),
        "保活跟拍必须以「有在册会话」为条件（空表零轮询）"
    );
    assert!(page.contains("}, 5000);"), "保活跟拍 5s 一拍");
    assert!(
        page.contains("} else if (sessionCount === 0) {"),
        "会话清空后保活必须自停"
    );
    // ③ 弹窗不重绘 + 分区切走自停。
    assert!(
        page.contains("if (document.querySelector('.gc-modal-backdrop')) return;"),
        "弹窗开着（会话执行中）保活不得重绘"
    );
    assert!(
        page.contains("if (!document.body.contains(seCard)) {"),
        "分区切走后保活/连拍必须自停"
    );
    // ④ 投放注记分档。
    let outcome = fn_body(js, "function launchOutcome(v)");
    assert!(!outcome.is_empty(), "缺投放注记分档（launchOutcome）");
    for tier in [
        "if (v.launch) {",
        "if (trig.skipped) {",
        "if (trig.error || !trig.stager_ack) {",
        "return { fired: false, kind: 'err', text: '✗ ' + notes };",
        "return { fired: true, kind: 'warn', text: '⚠ ' + notes",
    ] {
        assert!(outcome.contains(tier), "投放注记分档缺臂: {tier}");
    }
    assert!(
        outcome.contains("回连入册是异步的"),
        "确认体档必须声明回连入册异步（不替 cs_wait 下结论）"
    );
    assert!(
        outcome.contains("拉起 ≠ 回连成功"),
        "exec-drop 档必须声明拉起不等于回连成功"
    );
    assert!(
        !js.contains("会话表已刷"),
        "「会话表已刷」是假回执（投放返回时会话多半还没入册）"
    );
    // ⑤ 空表不剩光表头。
    assert!(
        page.contains("tbl.style.display = 'none';"),
        "空表必须藏掉光表头（空态横幅说话）"
    );
    // ⑥ 断开回执暂存。
    assert!(
        page.contains("var held = seHold && Date.now() < seHold.until ? seHold : null;"),
        "会话表重绘不得冲掉暂存的断开回执"
    );
    // ⑦ 表格样式。
    for sel in [".gc-table th", ".gc-table td", ".gc-table tbody tr:hover"] {
        assert!(
            UI_FRAMEWORK_CSS.contains(sel),
            "framework.css 缺表格样式 {sel}（在册会话 + 防守各台账共用）"
        );
    }
}

/// 提取全部 `onEvent(function …)` 监听体（配对花括号——字符串/注释/转义
/// 逃逸感知；与验证脚本同源逻辑）。
fn on_event_bodies(js: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(rel) = js[from..].find("onEvent(function") {
        let marker = from + rel;
        let Some(open_rel) = js[marker..].find('{') else {
            break;
        };
        let open = marker + open_rel;
        let Some(close) = matching_brace_byte(js, open) else {
            break;
        };
        out.push(js[marker..=close].to_string());
        from = close + 1;
    }
    out
}

/// 取 `head`（函数签名片段，如 `function onWsReady(fn)`）之后首个配对花括号
/// 包住的函数体（签名到闭括号，含两端）；找不到 = 空串。
fn fn_body(js: &str, head: &str) -> String {
    let Some(marker) = js.find(head) else {
        return String::new();
    };
    let Some(open_rel) = js[marker..].find('{') else {
        return String::new();
    };
    let open = marker + open_rel;
    match matching_brace_byte(js, open) {
        Some(close) => js[marker..=close].to_string(),
        None => String::new(),
    }
}

/// 从 `open`（'{' 的字节下标）起扫描配对闭括号——跳过单/双引号字符串、
/// 模板串、行注释与块注释，反斜杠转义感知。
fn matching_brace_byte(s: &str, open: usize) -> Option<usize> {
    let b = s.as_bytes();
    let mut depth = 0usize;
    let mut in_str: Option<u8> = None;
    let mut i = open;
    while i < b.len() {
        let c = b[i];
        if let Some(q) = in_str {
            if c == b'\\' {
                i += 2;
                continue;
            }
            if c == q {
                in_str = None;
            }
            i += 1;
            continue;
        }
        match c {
            b'\'' | b'"' | b'`' => in_str = Some(c),
            b'/' if i + 1 < b.len() && b[i + 1] == b'*' => {
                // 块注释：跳到 */ 之后
                let mut j = i + 2;
                while j + 1 < b.len() && !(b[j] == b'*' && b[j + 1] == b'/') {
                    j += 1;
                }
                i = (j + 2).min(b.len());
                continue;
            }
            b'/' if i + 1 < b.len() && b[i + 1] == b'/' => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// 批次五 A：降级链 v2 与 AI 代班红线的前端面钉（契约编辑器提示 /
/// 发起模态代班授权勾选透传 / run 详情 taken_over 待修徽标）。
#[test]
fn ui_framework_js_pins_pipe_degrade_v2() {
    let js = UI_FRAMEWORK_JS;
    // 契约编辑器提示降级链 v2 逐臂语法 + 代班默认禁红线。
    assert!(
        js.contains("降级链 v2") && js.contains("retry:N") && js.contains("entry:alt"),
        "契约编辑器提示必须覆盖 v2 臂清单"
    );
    assert!(
        js.contains("ai:takeover") && js.contains("takeover_ack"),
        "契约编辑器提示必须点名代班臂与契约确认标记"
    );
    assert!(
        js.contains("永不静默接管"),
        "代班红线措辞必须在前端提示在场（缺省不批 = 停步告警）"
    );
    // 发起模态：契约带代班臂时出授权勾选并透传 allow_takeover。
    assert!(
        js.contains("允许 AI 代班") && js.contains("args.allow_takeover = true"),
        "发起模态必须有当场批勾选并透传 allow_takeover"
    );
    assert!(
        js.contains("indexOf('ai:takeover')"),
        "发起模态必须按契约臂声明条件出现勾选"
    );
    // run 详情：降级尝试计数 + 代班待修徽标。
    assert!(
        js.contains("降级尝试 ×"),
        "run 详情尝试计数措辞须与 v2 对齐（重试/切入口/代班都计入）"
    );
    assert!(
        js.contains("s.taken_over") && js.contains("AI 代班·待修"),
        "run 详情必须有代班待修徽标（红线：标记待修）"
    );
}

/// framework.js SECTIONS 注册表与 manifest 分区集一致（hash 路由键单源）。
#[test]
fn ui_framework_sections_match_manifest() {
    let m = parse_ui_manifest(UI_MANIFEST_JSON).expect("manifest 必须可解析");
    // 去空白比对——JS 源里键名冒号后是多空格对齐，匹配对空白形态不敏感。
    let normalized = UI_FRAMEWORK_JS.replace(' ', "");
    for s in &m.sections {
        assert!(
            normalized.contains(&format!("{}:{{title:", s.id)),
            "framework.js SECTIONS 缺分区渲染器: {}（页面 hash 路由会落 home 兜底）",
            s.id
        );
    }
    // 缺省分区 = home（entry 分区——未知 hash 不落黑屏也不落旧 overview）。
    assert!(
        normalized.contains("SECTIONS[raw]?raw:'home'"),
        "parseSection 缺省必须落 home"
    );
}

/// 批次四 A 防守两页契约（renderDefenseMonitor/renderDefenseBackup 字符串钉
/// ——漂移警报）：两分区点亮 + 九子动作直调面全接（监控五 + 备份四，全走
/// dcall）+ 欲态真相源/estop 冻结/quiet 事件纪律/版本化语义文案钉。
#[test]
fn ui_framework_defense_batch4a_monitor_backup_surface() {
    let js = UI_FRAMEWORK_JS;
    let normalized = js.replace(' ', "");
    // 两分区挂真渲染器（SECTIONS 行多空格对齐——去空白比对）。
    assert!(
        normalized.contains("defense_monitor:{title:'文件监控',render:renderDefenseMonitor}"),
        "defense_monitor 分区必须挂 renderDefenseMonitor"
    );
    assert!(
        normalized.contains("defense_backup:{title:'备份恢复',render:renderDefenseBackup}"),
        "defense_backup 分区必须挂 renderDefenseBackup"
    );
    // 九子动作直调面全接，且全部经 dcall（dcall 发 defense 工具面；裸 call
    // 会把防守子动作发去攻击翼 action——分区纪律漂移警报）。
    for action in [
        "mon_baseline",
        "mon_scan",
        "mon_status",
        "mon_watch",
        "mon_changes",
        "bk_take",
        "bk_list",
        "bk_restore",
        "bk_policy",
    ] {
        let needle = format!("call('{action}'");
        let dcall_hits = js.matches(&format!("d{needle}")).count();
        assert!(dcall_hits > 0, "防守页缺子动作直调: {action}");
        assert_eq!(
            js.matches(&needle).count(),
            dcall_hits,
            "防守子动作 {action} 出现了非 dcall 直调（会发错工具面 action）"
        );
    }
    // 语义文案钉（面板上的诚实声明面）。
    assert!(
        js.contains("watch.json 欲态真相源"),
        "自动巡逻卡必须声明 watch.json 欲态真相源语义"
    );
    assert!(
        js.contains("estop 冻结周期"),
        "自动巡逻卡必须声明 estop 冻结语义"
    );
    assert!(
        js.contains("零变化不发事件"),
        "自动巡逻卡必须声明 quiet 事件纪律"
    );
    assert!(
        js.contains("版本 = 备份时刻毫秒"),
        "备份落库卡必须声明版本化语义"
    );
    assert!(
        js.contains("同根重采覆盖"),
        "基线卡必须声明同根重采覆盖语义"
    );
    assert!(
        js.contains("存量版本不回溯收缩"),
        "轮转策略卡必须声明存量不回溯语义"
    );
}

/// 批次四 B 流量与日志页契约（renderDefenseTraffic 字符串钉——漂移警报）：
/// 分区点亮 + 五子动作直调面全接（日志两 + tap 三，全走 dcall）+
/// tail-only/半行/轮转/非内核抓包/estop 停听语义文案钉。
#[test]
fn ui_framework_defense_batch4b_traffic_surface() {
    let js = UI_FRAMEWORK_JS;
    let normalized = js.replace(' ', "");
    // 分区挂真渲染器。
    assert!(
        normalized.contains("defense_traffic:{title:'流量与日志',render:renderDefenseTraffic}"),
        "defense_traffic 分区必须挂 renderDefenseTraffic"
    );
    // 五子动作直调面全接，且全部经 dcall（同批次四 A 分区纪律）。
    for action in [
        "log_listen",
        "log_events",
        "tap_listen",
        "tap_events",
        "listen_status",
    ] {
        let needle = format!("call('{action}'");
        let dcall_hits = js.matches(&format!("d{needle}")).count();
        assert!(dcall_hits > 0, "流量与日志页缺子动作直调: {action}");
        assert_eq!(
            js.matches(&needle).count(),
            dcall_hits,
            "防守子动作 {action} 出现了非 dcall 直调（会发错工具面 action）"
        );
    }
    // 语义文案钉（面板上的诚实声明面）。
    assert!(
        js.contains("历史不回放"),
        "日志监听卡必须声明 tail-only 历史不回放语义"
    );
    assert!(
        js.contains("半行不消费到换行齐"),
        "日志监听卡必须声明半行纪律"
    );
    assert!(
        js.contains("轮转从新末尾续起"),
        "日志监听卡必须声明轮转重置语义"
    );
    assert!(
        js.contains("非内核抓包"),
        "tap 卡必须声明非内核抓包诚实边界"
    );
    assert!(js.contains("estop 停听"), "tap 卡必须声明 estop 停听语义");
    assert!(
        js.contains("对外可见显式给 0.0.0.0"),
        "tap 卡必须声明默认回环绑定语义"
    );
}

/// 批次四 C 防守研判视图页契约（renderDefenseJudge 字符串钉——漂移警报）：
/// 三卡骨架（外流告警/来源聚合/待处理清单）+ 三子动作 dcall 纪律 +
/// issue_feedback 动作面豁免（反馈经 call 合法——研判主工具） +
/// 跨面升格注记与去重语义文案钉。
#[test]
fn ui_framework_defense_batch4c_judge_surface() {
    let js = UI_FRAMEWORK_JS;
    let normalized = js.replace(' ', "");
    // 分区挂真渲染器。
    assert!(
        normalized.contains("defense_judge:{title:'防守研判视图',render:renderDefenseJudge}"),
        "defense_judge 分区必须挂 renderDefenseJudge"
    );
    // 三子动作直调面全接，且全部经 dcall（防守翼分区纪律）。
    for action in ["exfil_watch", "exfil_scan", "dj_summary"] {
        let needle = format!("call('{action}'");
        let dcall_hits = js.matches(&format!("d{needle}")).count();
        assert!(dcall_hits > 0, "防守研判视图缺子动作直调: {action}");
        assert_eq!(
            js.matches(&needle).count(),
            dcall_hits,
            "防守子动作 {action} 出现了非 dcall 直调（会发错工具面 action）"
        );
    }
    // 反馈面豁免钉：issue_feedback 走 call（动作工具面主工具——合法唯一例外）。
    assert!(
        js.contains("call('issue_feedback',"),
        "待处理清单反馈必须走 issue_feedback（动作工具面）"
    );
    assert!(
        js.contains("issue_feedback 在动作工具面"),
        "反馈调用必须带工具面注记（dcall 纪律的显式豁免说明）"
    );
    // 语义文案钉（面板上的诚实声明面）。
    assert!(js.contains("同内容窗口去重"), "外流告警卡必须声明去重语义");
    assert!(js.contains("补扫只看行史"), "外流告警卡必须声明补扫边界");
    assert!(
        js.contains("否决（false_positive）不升格"),
        "待处理清单必须声明否认不升格语义"
    );
    assert!(js.contains("升格台账"), "来源聚合卡必须带升格台账计数");
}

/// 批次四 D 处置页契约（renderDefenseHandle 字符串钉——漂移警报）：
/// 挂真渲染器（不再灰置）+ 处置四子动作直调面全接 + 维护模式语义文案钉。
#[test]
fn ui_framework_defense_batch4d_handle_surface() {
    let js = UI_FRAMEWORK_JS;
    let normalized = js.replace(' ', "");
    // 分区挂真渲染器。
    assert!(
        normalized.contains("defense_handle:{title:'处置',render:renderDefenseHandle}"),
        "defense_handle 分区必须挂 renderDefenseHandle"
    );
    // 处置四子动作直调面全接，且全部经 dcall（防守翼分区纪律）。
    for action in ["disp_suspend", "disp_resume", "disp_repush", "disp_list"] {
        let needle = format!("call('{action}'");
        let dcall_hits = js.matches(&format!("d{needle}")).count();
        assert!(dcall_hits > 0, "处置页缺子动作直调: {action}");
        assert_eq!(
            js.matches(&needle).count(),
            dcall_hits,
            "处置子动作 {action} 出现了非 dcall 直调（会发错工具面 action）"
        );
    }
    // 维护模式语义文案钉。
    assert!(js.contains(".gch_suspended"), "挂起卡必须声明改名隔离后缀");
    assert!(js.contains("仅手动恢复"), "挂起卡必须声明 ttl 缺省语义");
    assert!(
        js.contains("原路径被占诚实拒不覆盖"),
        "处置卡必须声明防覆盖语义"
    );
    assert!(js.contains("按备份版本写回"), "复现重推卡必须声明写回语义");
}

/// 批次四 D 加固页契约（renderDefenseHarden 字符串钉——漂移警报）：
/// 挂真渲染器 + 加固四子动作直调面全接 + D5 边界语义文案钉（只读审计 /
/// 默认 dry-run / advisory-only / 防自锁）。
#[test]
fn ui_framework_defense_batch4d_harden_surface() {
    let js = UI_FRAMEWORK_JS;
    let normalized = js.replace(' ', "");
    // 分区挂真渲染器。
    assert!(
        normalized.contains("defense_harden:{title:'加固',render:renderDefenseHarden}"),
        "defense_harden 分区必须挂 renderDefenseHarden"
    );
    // 加固四子动作直调面全接，且全部经 dcall（防守翼分区纪律）。
    for action in ["hd_audit", "hd_perms", "hd_firewall", "hd_check"] {
        let needle = format!("call('{action}'");
        let dcall_hits = js.matches(&format!("d{needle}")).count();
        assert!(dcall_hits > 0, "加固页缺子动作直调: {action}");
        assert_eq!(
            js.matches(&needle).count(),
            dcall_hits,
            "加固子动作 {action} 出现了非 dcall 直调（会发错工具面 action）"
        );
    }
    // D5 边界语义文案钉（面板上的诚实声明面）。
    assert!(js.contains("报告不落任何改动"), "审计卡必须声明只读边界");
    assert!(js.contains("默认 dry-run"), "权限臂卡必须声明 dry-run 缺省");
    assert!(js.contains("advisory-only"), "防火墙卡必须声明只建议不执行");
    assert!(js.contains("防自锁"), "防火墙卡必须声明防自锁护栏");
}

/// 批次四 E 现场件页契约（renderDefenseAsset 字符串钉——漂移警报）：
/// 挂真渲染器 + 现场件三子动作直调面全接 + 语义文案钉（升级覆盖/外来不覆盖/
/// 读回探活/在册自愈/摘行免自愈）。
#[test]
fn ui_framework_defense_batch4e_asset_surface() {
    let js = UI_FRAMEWORK_JS;
    let normalized = js.replace(' ', "");
    // 分区挂真渲染器。
    assert!(
        normalized.contains("defense_asset:{title:'现场件',render:renderDefenseAsset}"),
        "defense_asset 分区必须挂 renderDefenseAsset"
    );
    // 现场件三子动作直调面全接，且全部经 dcall（防守翼分区纪律）。
    for action in ["asset_push", "asset_remove", "asset_list"] {
        let needle = format!("call('{action}'");
        let dcall_hits = js.matches(&format!("d{needle}")).count();
        assert!(dcall_hits > 0, "现场件页缺子动作直调: {action}");
        assert_eq!(
            js.matches(&needle).count(),
            dcall_hits,
            "现场件子动作 {action} 出现了非 dcall 直调（会发错工具面 action）"
        );
    }
    // 语义文案钉（面板上的诚实声明面）。
    assert!(
        js.contains("按台账升级覆盖"),
        "下发卡必须声明在册同落点升级语义"
    );
    assert!(
        js.contains("外来文件不覆盖"),
        "下发卡必须声明外来文件占位拒不覆盖"
    );
    assert!(js.contains("读回字节比对探活"), "下发卡必须声明读回探活");
    assert!(
        js.contains("由调度 sweep 自动重下发"),
        "台账卡必须声明在册即自愈对象"
    );
    assert!(js.contains("摘行即免自愈"), "卸载必须声明摘行免自愈语义");
}

/// 批次四 E hook 页契约（renderDefenseHook 字符串钉——漂移警报）：
/// 挂真渲染器 + hook 两子动作直调面全接 + 语义文案钉（重渲染写回/两档策略/
/// 显式清空/kind 复合串/事件档进语料路径）。
#[test]
fn ui_framework_defense_batch4e_hook_surface() {
    let js = UI_FRAMEWORK_JS;
    let normalized = js.replace(' ', "");
    // 分区挂真渲染器。
    assert!(
        normalized.contains("defense_hook:{title:'hook',render:renderDefenseHook}"),
        "defense_hook 分区必须挂 renderDefenseHook"
    );
    // hook 两子动作直调面全接，且全部经 dcall（防守翼分区纪律）。
    for action in ["hook_set", "hook_events"] {
        let needle = format!("call('{action}'");
        let dcall_hits = js.matches(&format!("d{needle}")).count();
        assert!(dcall_hits > 0, "hook 页缺子动作直调: {action}");
        assert_eq!(
            js.matches(&needle).count(),
            dcall_hits,
            "hook 子动作 {action} 出现了非 dcall 直调（会发错工具面 action）"
        );
    }
    // 语义文案钉（面板上的诚实声明面）。
    assert!(
        js.contains("下发即按台账重渲染哨兵写回"),
        "规则表卡必须声明 D7 重渲染写回语义"
    );
    assert!(
        js.contains("策略两档 record / block"),
        "规则表卡必须声明两档策略"
    );
    assert!(
        js.contains("勾选清空 = 显式清空规则表"),
        "规则表卡必须声明显式清空语义"
    );
    assert!(
        js.contains("kind ∈ path|param"),
        "规则输入必须声明 kind 复合串形态"
    );
    assert!(
        js.contains("进语料走 log_listen 挂事件档路径"),
        "事件视图必须声明进语料路径"
    );
    assert!(
        js.contains("新在前回看最近窗"),
        "事件视图必须声明回看顺序语义"
    );
}

/// 批次 C 攻击行动子页契约（renderWebAction 字符串钉——漂移警报）：
/// 六子页签骨架 + 资产点亮 + 11 子动作直调面全接 + 缴获转入口流。
#[test]
fn ui_framework_web_action_batch_c_surface() {
    let js = UI_FRAMEWORK_JS;
    // web_action 挂真渲染器（不再是灰置占位；SECTIONS 行多空格对齐——去空白比对）。
    let normalized = js.replace(' ', "");
    assert!(
        normalized.contains("web_action:{title:'攻击行动',render:renderWebAction}"),
        "web_action 分区必须挂 renderWebAction"
    );
    // 子页签骨架六枚全点亮（动作/编排/调度/载荷库/情报各有专项钉）。
    for tab in [
        "assets",
        "orchestrate",
        "moves",
        "schedule",
        "payloads",
        "intel",
    ] {
        assert!(
            normalized.contains(&format!("id:'{tab}'")),
            "缺子页签 {tab}"
        );
    }
    assert!(
        normalized.contains("{id:'assets',title:'资产',ghost:false}"),
        "资产子页必须点亮（ghost=false）"
    );
    // 入口八臂直调面全接（编辑器/台账/探活/注记/删除）。
    for action in [
        "entry_add",
        "entry_list",
        "entry_get",
        "entry_update",
        "entry_probe",
        "entry_send",
        "entry_note",
        "entry_delete",
    ] {
        assert!(
            js.contains(&format!("call('{action}'")),
            "攻击行动页缺子动作直调: {action}"
        );
    }
    // 缴获三臂直调面全接（入库/清单/确认转入口）。
    for action in ["capture_add", "capture_list", "capture_confirm"] {
        assert!(
            js.contains(&format!("call('{action}'")),
            "缴获区缺子动作直调: {action}"
        );
    }
    // 探活绑定场编辑失效提示（操作员知情面——「编辑即失效」文案在场）。
    assert!(
        js.contains("探活指纹重算，探活态重置未探"),
        "编辑模态必须带绑定场变更失效提示"
    );
    // 请求编辑器诚实声明（临时编排面——不写台账不改探活态）。
    assert!(
        js.contains("不写台账、不改探活态"),
        "请求编辑器必须声明临时编排语义"
    );
    // 一缴获一入口（转入口模态 URL 必填校验）。
    assert!(
        js.contains("缴获是证据，入口是行动句柄"),
        "转入口模态必须带 URL 必填提示"
    );
}

/// 批次三 A 攻击行动子页契约（renderWebAction 字符串钉——漂移警报）：
/// 动作子页点亮 + act_* 六臂直调面 + 执行通道表单组 + 目标交互终端。
#[test]
fn ui_framework_web_action_batch3a_moves_surface() {
    let js = UI_FRAMEWORK_JS;
    let normalized = js.replace(' ', "");
    // 动作子页点亮（ghost=false——不再是灰置占位）。
    assert!(
        normalized.contains("{id:'moves',title:'动作',ghost:false}"),
        "动作子页必须点亮（ghost=false）"
    );
    assert!(
        !js.contains("待批次三点亮"),
        "灰置占位文案里的「动作」语义已随点亮移除（其余子页文案改为批次三 B-E）"
    );
    // act_* 五臂 + 终端底层 entry_exec 直调面全接。
    for action in [
        "act_list",
        "act_get",
        "act_run",
        "act_runs",
        "act_run_get",
        "entry_exec",
    ] {
        assert!(
            js.contains(&format!("call('{action}'")),
            "动作子页缺子动作直调: {action}"
        );
    }
    // 动作库卡：数据文件语义 + 坏包诚实列（errors 不静默）。
    assert!(
        js.contains("动作即数据文件"),
        "动作库卡必须声明数据文件语义"
    );
    assert!(
        js.contains("坏包不炸清单也不静默"),
        "动作库卡必须声明坏包诚实列语义"
    );
    // 运行表单：exec 步按需出入口/命令参数（has_exec 过滤 + {cmd} 检测）。
    assert!(
        js.contains("仅列已声明执行通道的入口"),
        "运行表单必须声明入口过滤语义"
    );
    assert!(
        js.contains("调用方变量"),
        "运行表单必须带调用方变量行（user/pass 种子契约）"
    );
    // 执行通道字段组（add/edit 共用）——三态语义 + marker 成对声明提示。
    assert!(
        js.contains("未声明执行通道——该入口不能发命令"),
        "执行通道字段组必须带未声明语义提示"
    );
    assert!(
        js.contains("取消勾选=清除声明"),
        "编辑模态必须带执行通道三态（null 清除）提示"
    );
    assert!(
        js.contains("双marker 切取命令输出"),
        "执行通道字段组必须带输出切取 marker 提示"
    );
    // 目标交互终端：回显面 + Enter 发送 + Cookie 持态回传语义。
    assert!(js.contains("gc-term-scroll"), "终端回显面样式类必须在场");
    assert!(js.contains("Enter 发送"), "终端必须带 Enter 发送语义");
    assert!(
        js.contains("会话连续性——本端持态回传"),
        "终端必须声明 Cookie 持态回传语义（引擎无会话状态）"
    );
    assert!(
        js.contains("⌨ 终端"),
        "入口详情必须带终端按钮（en.exec 条件出）"
    );
    // CSS：终端回显面 token 化配色（主题两态都要可读）。
    assert!(
        UI_FRAMEWORK_CSS.contains(".gc-term-scroll"),
        "framework.css 缺终端回显面样式"
    );
    assert!(
        UI_FRAMEWORK_CSS.contains(".gc-term-line.is-err"),
        "framework.css 缺终端错误行样式"
    );
}

/// 批次三 B 编排子页契约（renderWebAction 字符串钉——漂移警报）：
/// 编排子页点亮 + pipe_* 七臂直调面 + JSON 编辑器（保存即校验）+
/// 运行实例取消面。
#[test]
fn ui_framework_web_action_batch3b_orchestrate_surface() {
    let js = UI_FRAMEWORK_JS;
    let normalized = js.replace(' ', "");
    // 编排子页点亮（ghost=false——不再是灰置占位）。
    assert!(
        normalized.contains("{id:'orchestrate',title:'编排',ghost:false}"),
        "编排子页必须点亮（ghost=false）"
    );
    // pipe_* 七臂直调面全接。
    for action in [
        "pipe_list",
        "pipe_get",
        "pipe_save",
        "pipe_run",
        "pipe_runs",
        "pipe_run_get",
        "pipe_cancel",
    ] {
        assert!(
            js.contains(&format!("call('{action}'")),
            "编排子页缺子动作直调: {action}"
        );
    }
    // 契约库卡：数据文件语义 + 保存即校验 + 坏包诚实列 + 扇出语义。
    assert!(
        js.contains("契约即数据文件"),
        "契约库卡必须声明数据文件语义"
    );
    assert!(
        js.contains("保存即校验非法拒存"),
        "契约库卡必须声明保存即校验语义"
    );
    assert!(
        js.contains("坏包不炸清单"),
        "契约库卡必须声明坏包诚实列语义"
    );
    assert!(
        js.contains("扇出 = 契约 × 目标清单"),
        "契约库卡必须声明扇出语义"
    );
    assert!(
        js.contains("harvest 未接线步型 pipe_run 前置诚实拒"),
        "契约库卡必须声明未接线步型诚实边界"
    );
    assert!(
        js.contains("script 已接线批次 D"),
        "契约库卡必须声明 script 接线态（批次 D 起可执行）"
    );
    // JSON 编辑器：模板骨架 + 校验拒存错误面。
    assert!(js.contains("JSON 解析失败"), "编辑器必须带 JSON 解析错误面");
    assert!(js.contains("校验拒存"), "编辑器必须带校验拒存错误面");
    // 运行实例面：状态徽标（running/done/failed/cancelled）+ 活动实例取消钮。
    for st in ["running", "done", "failed", "cancelled"] {
        assert!(js.contains(&format!("{st}:")), "运行实例状态徽标缺 {st}");
    }
    assert!(
        js.contains("✕ 取消"),
        "运行实例行必须带取消按钮（active 条件出）"
    );
    assert!(
        !js.contains("操作员取消"),
        "取消语义注记在引擎侧 notes——UI 不复写"
    );
    // 运行表单：目标清单 + {cmd} 命令行 + 调用方变量行。
    assert!(
        js.contains("目标 id，一行一个"),
        "扇出表单必须带目标清单输入（一行一个）"
    );
    assert!(
        js.contains("调用方变量"),
        "扇出表单必须带调用方变量行（collect_url 种子契约）"
    );
}

/// 批次三 C 调度子页契约（renderWebAction 字符串钉——漂移警报）：
/// 调度子页点亮 + plan_*/schedule_* 十臂直调面 + 计划批准闸红线文案 +
/// 调度器状态条（时钟依赖）+ 账本语义（发车点一次性消费）+ 两枚 JSON 编辑器。
#[test]
fn ui_framework_web_action_batch3c_schedule_surface() {
    let js = UI_FRAMEWORK_JS;
    let normalized = js.replace(' ', "");
    // 调度子页点亮（ghost=false——不再是灰置占位）+ 分发臂挂真渲染器。
    assert!(
        normalized.contains("{id:'schedule',title:'调度',ghost:false}"),
        "调度子页必须点亮（ghost=false）"
    );
    assert!(
        js.contains("if (t.id === 'schedule') { paintSchedule(pane); return; }"),
        "paintPane 缺调度分发臂"
    );
    // 批次三 D 起六枚全点亮——ghost 渲染分支退役（灰置文案与 is-ghost 类
    // 不得残留）。
    assert!(
        !js.contains("子页待批次三 D-E 点亮"),
        "载荷库/情报点亮后灰置占位文案必须退役"
    );
    assert!(
        !js.contains("is-ghost"),
        "ghost 渲染机制退役后 is-ghost 类不得残留"
    );
    // plan_* 四臂 + schedule_* 七臂直调面全接。
    for action in [
        "plan_save",
        "plan_approve",
        "plan_revoke",
        "plan_list",
        "schedule_save",
        "schedule_get",
        "schedule_enable",
        "schedule_disable",
        "schedule_remove",
        "schedule_list",
        "schedule_run_now",
    ] {
        assert!(
            js.contains(&format!("call('{action}'")),
            "调度子页缺子动作直调: {action}"
        );
    }
    // 详情模态走 schedule_get 全量记录（列表投影是行级——目标清单/偏移/
    // 命令/变量在详情核对），编辑入口从全量记录预填（disabled 限定）。
    assert!(
        js.contains("call('schedule_get', { sched_id: schedId })"),
        "调度详情模态必须经 schedule_get 取全量记录"
    );
    assert!(
        js.contains("openSchedEditor(full)"),
        "调度编辑入口必须从 schedule_get 全量记录预填编辑器"
    );
    assert!(
        js.contains("启用中的调度不可改——先禁用"),
        "调度编辑入口必须保留 disabled 限定护栏"
    );
    // 词表徽标与 model 同步（计划四态 + 触发三型——词表漂移警报）。
    for pair in [
        "proposed: ['待批', 'warn']",
        "approved: ['已批', 'ok']",
        "revoked: ['已撤', 'danger']",
        "invalid: ['失效', 'danger']",
        "round_anchored: '轮次锚定'",
        "interval: '固定间隔'",
        "event_reset: '事件触发'",
    ] {
        assert!(js.contains(pair), "调度子页词表徽标漂移: {pair}");
    }
    // 红线文案：启用必须挂批准计划 / operator 署名必填 / 撤销 reason 必填。
    assert!(
        js.contains("启用必须挂 approved 计划"),
        "调度清单卡必须声明计划批准闸红线"
    );
    assert!(
        js.contains("operator 署名必填"),
        "计划卡必须声明批准署名必填"
    );
    assert!(
        js.contains("撤销 reason 必填"),
        "计划卡必须声明撤销理由必填"
    );
    // 调度语义注记：时钟依赖（NTP）/ 防风暴下限 / 装载即重臂 / 错过不补。
    assert!(
        js.contains("开赛前 NTP 对时"),
        "状态条必须声明本机时钟依赖（NTP 对时）"
    );
    assert!(
        js.contains("固定间隔 30s 下限防风暴"),
        "调度清单卡必须声明间隔下限防风暴"
    );
    assert!(
        js.contains("装载即重臂"),
        "调度清单卡必须声明装载即重臂语义"
    );
    assert!(
        js.contains("错过轮次不补发只留痕"),
        "调度清单卡必须声明错过轮次语义"
    );
    // 账本语义：发车点一次性消费（闸拒不逐秒重试）+ 手动发车不占记账。
    assert!(
        js.contains("发车点一次性消费、成败同记"),
        "调度详情必须声明发车点消费语义"
    );
    assert!(
        js.contains("手动立即发车不走计划闸"),
        "调度详情必须声明手动发车语义"
    );
    assert!(
        js.contains("不占轮次记账"),
        "调度清单卡必须声明手动发车不占记账"
    );
    // 两枚 JSON 编辑器：计划提案 / 调度草稿（草稿恒 false——启用走计划闸）。
    assert!(
        js.contains("call('plan_save', { plan: obj })"),
        "计划 JSON 编辑器必须走 plan_save"
    );
    assert!(
        js.contains("call('schedule_save', { schedule: obj })"),
        "调度 JSON 编辑器必须走 schedule_save"
    );
    assert!(
        js.contains("enabled 省略恒 false（草稿）"),
        "调度编辑器必须声明草稿恒 false 语义"
    );
    // 批准/撤销是署名/理由表单（非一键）。
    assert!(
        js.contains("call('plan_approve', { plan_id: p.plan_id, operator: op })"),
        "批准必须带 operator 署名入参"
    );
    assert!(
        js.contains("call('plan_revoke', { plan_id: p.plan_id, reason: reason })"),
        "撤销必须带 reason 入参"
    );
    // CSS：注记行错误态着色（上次发车失败 / 校验拒存如实显示）。
    assert!(
        UI_FRAMEWORK_CSS.contains(".gc-note.is-err"),
        "framework.css 缺注记错误态样式"
    );
}

/// 批次三 D 载荷库/情报子页契约（renderWebAction 字符串钉——漂移警报）：
/// 两子页点亮 + ghost 渲染机制退役 + payload_* 五臂与 script_run、intel_*
/// 五臂直调面 + 内容寻址/knocker 双闸红线文案 + script_run CRITICAL 档 +
/// 指纹双向子串匹配语义 + 两枚 JSON 编辑器。
#[test]
fn ui_framework_web_action_batch3d_payload_intel_surface() {
    let js = UI_FRAMEWORK_JS;
    let normalized = js.replace(' ', "");
    // 两子页点亮 + 分发臂挂真渲染器（ghost 字段留钉：false = 已点亮）。
    assert!(
        normalized.contains("{id:'payloads',title:'载荷库',ghost:false}"),
        "载荷库子页必须点亮（ghost=false）"
    );
    assert!(
        normalized.contains("{id:'intel',title:'情报',ghost:false}"),
        "情报子页必须点亮（ghost=false）"
    );
    assert!(
        js.contains("if (t.id === 'payloads') { paintPayloads(pane); return; }"),
        "paintPane 缺载荷库分发臂"
    );
    assert!(
        js.contains("if (t.id === 'intel') { paintIntel(pane); return; }"),
        "paintPane 缺情报分发臂"
    );
    // 十一臂直调面全接（payload 五 + script_run + intel 五）。
    for action in [
        "payload_add",
        "payload_list",
        "payload_remove",
        "payload_serve",
        "payload_status",
        "script_run",
        "intel_add",
        "intel_list",
        "intel_search",
        "intel_match",
        "intel_remove",
    ] {
        assert!(
            js.contains(&format!("call('{action}'")),
            "载荷/情报子页缺子动作直调: {action}"
        );
    }
    // 载荷清单卡：内容寻址 + 幂等覆盖 + 共享 blob 引用计数 + script 缝诚实边界。
    assert!(
        js.contains("入库即算 sha256"),
        "载荷清单卡必须声明内容寻址语义"
    );
    assert!(
        js.contains("同 id 幂等覆盖"),
        "载荷清单卡必须声明幂等覆盖语义"
    );
    assert!(
        js.contains("同内容多 id 共享 blob（引用计数回收）"),
        "载荷清单卡必须声明共享 blob 引用计数语义"
    );
    assert!(
        js.contains("args 空白切分（无引号语义）"),
        "script 缝必须声明 args 空白切分诚实边界"
    );
    // 分发状态条：knocker 双闸 + 窗口语义 + 急停/重启语义。
    assert!(
        js.contains("先敲门（/k/<knock_token> 开窗）再带 token 拉（/p/<sha256>?t=<token>）"),
        "分发状态条必须声明敲门+token 双闸拉取链"
    );
    assert!(
        js.contains("窗口过期需重敲门"),
        "分发状态条必须声明窗口过期语义"
    );
    assert!(
        js.contains("急停即时解绑（状态保留，release 恢复）"),
        "分发状态条必须声明急停语义"
    );
    assert!(
        js.contains("重启自动接管上次启停态"),
        "分发状态条必须声明重启恢复语义"
    );
    // script_run 模态：CRITICAL 档 + {payload_path} 注入位 + 与契约步共用执行臂。
    assert!(
        js.contains("{payload_path} 注入实际路径"),
        "script_run 模态必须声明 {{payload_path}} 注入语义"
    );
    assert!(
        js.contains("契约 script 步共用本执行臂"),
        "script_run 模态必须声明与契约步同源"
    );
    assert!(
        js.contains("风险档 CRITICAL——宿主安全闸/审批照过"),
        "script_run 模态必须声明风险档与宿主闸语义"
    );
    // 情报卡：数据文件语义 + 双向子串 + 命中降序 + 坏条目诚实拒。
    assert!(
        js.contains("config/intel.json"),
        "情报清单卡必须声明数据文件语义"
    );
    assert!(
        js.contains("手编热重载"),
        "情报清单卡必须声明手编热重载语义"
    );
    assert!(
        js.contains("坏条目不炸库——装载诚实拒并指明条目需人工修复"),
        "情报清单卡必须声明坏条目诚实拒语义"
    );
    assert!(
        js.contains("指纹双向子串（输入含指纹或指纹含输入都算命中）"),
        "指纹匹配卡必须声明双向子串语义"
    );
    assert!(
        js.contains("候选按命中数降序"),
        "指纹匹配卡必须声明降序语义"
    );
    assert!(
        js.contains("fingerprints 1..=16 条是匹配键"),
        "情报清单卡必须声明匹配键约束"
    );
    // 两枚 JSON 编辑器：载荷入库 / 情报入库。
    assert!(
        js.contains("call('payload_add', obj)"),
        "载荷 JSON 编辑器必须走 payload_add"
    );
    assert!(
        js.contains("call('intel_add', { entry: obj })"),
        "情报 JSON 编辑器必须走 intel_add（entry 包裹）"
    );
}

/// 批次三 E 契约（字符串钉——漂移警报）：总览执行面聚合卡（调度器/载荷/
/// 编排/哨兵现场件四臂拉取，批次四 E 扩第四臂）+ 动作面板后门工作区（语言包/
/// 落点评估/部署+探活）+ 缴获区利用候选（LLM/机械兜底来源徽标 + 一键落入口
/// entry_update）+ web_action 徽标「三」摘除（批次三收口点亮）。
#[test]
fn ui_framework_web_action_batch3e_bd_leverage_execface() {
    let js = UI_FRAMEWORK_JS;
    let normalized = js.replace(' ', "");

    // 总览执行面聚合卡：四类状态各一臂拉取 + 卡题（批次四 E 扩哨兵现场件第四臂）。
    assert!(
        normalized.contains("card('执行面','调度器/载荷分发/编排实例/哨兵现场件四类状态聚合"),
        "总览缺执行面聚合卡"
    );
    for action in ["schedule_list", "payload_status", "pipe_runs", "asset_list"] {
        assert!(
            js.contains(&format!("call('{action}')")),
            "执行面聚合卡缺 {action} 拉取臂"
        );
    }

    // 后门工作区卡：语言包消费 + 落点评估 + 部署探活全链 + 诚实边界文案。
    assert!(js.contains("card('后门工作区'"), "动作面板缺后门工作区卡");
    assert!(
        js.contains("参考位非已验证可写"),
        "后门卡必须声明落点评估诚实边界"
    );
    assert!(
        js.contains("language/<lang>/bd.tmpl"),
        "后门卡必须指路语言包位置"
    );
    for action in ["lang_list", "bd_site_eval", "bd_deploy"] {
        assert!(
            js.contains(&format!("call('{action}'")),
            "后门工作区缺 {action} 直调"
        );
    }
    assert!(js.contains("◎ 落点评估"), "后门卡缺落点评估按钮");
    assert!(js.contains("⇩ 部署后门"), "后门卡缺部署按钮");
    assert!(js.contains("用此落点"), "落点候选行缺一键带填按钮");
    assert!(js.contains("探活通过"), "部署结果缺探活徽标");
    assert!(js.contains("探活未过"), "部署结果缺探活未过徽标");
    assert!(
        js.contains("写入与探活命令按壳派生"),
        "壳选择行必须声明双壳命令形态语义"
    );

    // 缴获区利用候选：per-row 按钮 + 模态生成 + 来源徽标 + 一键落入口
    // （entry_update 触发模板）+ 未确认诚实注记。
    assert!(js.contains("⚔ 利用候选"), "缴获行缺利用候选按钮");
    assert!(
        js.contains("call('capture_leverage'"),
        "利用候选模态缺 capture_leverage 直调"
    );
    assert!(
        js.contains("v.source === 'llm' ? 'LLM 臂' : '机械兜底'"),
        "候选必须区分 LLM/机械来源徽标"
    );
    assert!(
        js.contains("call('entry_update', {"),
        "一键落入口必须走 entry_update"
    );
    assert!(
        js.contains("绑定场变更 → 探活态重置，记得重探"),
        "落入口必须提示探活态重置"
    );
    assert!(
        js.contains("缴获未确认转入口——先「转入口」再一键落地（候选字段可手动复制）"),
        "未确认缴获必须给诚实注记"
    );
}

/// 批次二得分物页契约（renderWebFlag 字符串钉——漂移警报）：
/// 四卡（提交通道 / 收割 / 台账 / 批量提交）+ settings 四补全
/// （使用说明 / 数据集管理 / 规则试跑 / 规则调优统计）。
#[test]
fn ui_framework_web_flag_batch2_surface() {
    let js = UI_FRAMEWORK_JS;
    // web_flag 挂真渲染器（不再是灰置占位；SECTIONS 行多空格对齐——去空白比对）。
    let normalized = js.replace(' ', "");
    assert!(
        normalized.contains("web_flag:{title:'得分物',render:renderWebFlag}"),
        "web_flag 分区必须挂 renderWebFlag"
    );
    assert!(
        !js.contains("得分物随批次二装配"),
        "web_flag 灰置占位文案必须随点亮移除"
    );
    // 四卡直调面全接（通道三臂 / 收割 / 台账 / 批量提交）。
    for action in [
        "channel_get",
        "channel_set",
        "channel_test",
        "flag_add",
        "flag_list",
        "flag_submit",
    ] {
        assert!(
            js.contains(&format!("call('{action}'")),
            "得分物页缺子动作直调: {action}"
        );
    }
    // 提交通道卡：{flag} 占位符提示 + 金丝雀自检语义 + vault 注入说明。
    assert!(
        js.contains("url 或 body 至少一处带 {flag} 占位符"),
        "通道表单必须带占位符硬约束提示"
    );
    assert!(
        js.contains("金丝雀 GOUCHEN_SELFCHECK_*"),
        "试提交自检必须声明金丝雀语义（不碰台账）"
    );
    assert!(js.contains("保存即试提交"), "保存即试提交勾选行必须在场");
    // 台账卡：五段状态徽标映射（FLAG_STATE_CLS 键 = 未引号 JS 键形态）。
    for state in ["pending", "submitted", "accepted", "rejected", "failed"] {
        assert!(
            js.contains(&format!("{state}: '")),
            "得分物页缺状态词表渲染: {state}"
        );
    }
    // 批量提交卡：pending 一键 + 失败告警行 + 平台裁定人工回填语义。
    assert!(js.contains("提交全部 pending"), "缺 pending 一键按钮");
    assert!(js.contains("失败告警"), "缺失败告警行");
    assert!(js.contains("裁定归平台"), "提交语义必须声明裁定归平台");
    // settings 补全四件：使用说明 / 数据集管理（危险动作二次确认）/ 规则试跑 / 调优统计。
    for action in [
        "dataset_status",
        "dataset_init",
        "dataset_archive",
        "dataset_clear",
        "rule_test",
        "rule_stats",
    ] {
        assert!(
            js.contains(&format!("call('{action}'")),
            "设置页缺子动作直调: {action}"
        );
    }
    assert!(
        js.contains("确认赛后归档？调度闸自此全关"),
        "赛后归档必须带二次确认"
    );
    assert!(
        js.contains("所有历史赛季数据不可恢复"),
        "归档区全清必须带不可恢复警告"
    );
    assert!(
        js.contains("window.confirm"),
        "数据集危险动作必须走二次确认"
    );
    // 首页接入目标点亮（注册表接线——P1 占位卡与占位横幅移除）。
    // target_add 走接入模态直调（call），其余四个走 actTarget 复用面。
    assert!(
        js.contains("call('target_add'"),
        "首页缺接入目标直调: target_add"
    );
    for action in [
        "target_select",
        "target_disable",
        "target_enable",
        "target_remove",
    ] {
        assert!(
            js.contains(&format!("actTarget('{action}'")),
            "首页缺目标生命周期动作直调: {action}"
        );
    }
    assert!(
        !js.contains("接入目标待批次二点亮"),
        "首页 P1 占位横幅必须随点亮移除"
    );
    assert!(
        !js.contains("远端节点接入随批次二开放"),
        "首页 P1 接入占位卡文案必须随点亮移除"
    );
    assert!(
        js.contains("移除是终态（软删留档）"),
        "移除动作必须带终态确认提示"
    );
    // 顶栏当前目标徽标（renderShell 常驻——数据过滤全局锚点）。
    assert!(js.contains("paintTopTarget"), "缺顶栏当前目标徽标绘制函数");
    // 总览倒计时 tick（1s interval——边界到点诚实警示）。
    assert!(js.contains("本轮剩余"), "总览缺本轮剩余时间倒计时");
    assert!(js.contains("本轮已到边界"), "总览缺边界到点警示");
}

/// 回连页契约（renderWebCs 字符串钉——漂移警报）：三卡（监听 / 在册会话 /
/// 渲染投放）+ cs 八子动作全直调 + 诚实语义钉（超时硬帽 / token 失配静默拒 /
/// 无 flag 交付面宣言 / 触发三电平）。
#[test]
fn ui_framework_web_cs_surface() {
    let js = UI_FRAMEWORK_JS;
    // web_cs 挂真渲染器（SECTIONS 行多空格对齐——去空白比对）。
    let normalized = js.replace(' ', "");
    assert!(
        normalized.contains("web_cs:{title:'回连',render:renderWebCs}"),
        "web_cs 分区必须挂 renderWebCs"
    );
    // 八子动作全直调（监听/状态/清单/等新/执行/断开/渲染/投放）。
    for action in [
        "cs_listen",
        "cs_status",
        "cs_list",
        "cs_wait",
        "cs_exec",
        "cs_kill",
        "cs_render",
        "cs_launch",
    ] {
        assert!(
            js.contains(&format!("call('{action}'")),
            "回连页缺子动作直调: {action}"
        );
    }
    // 诚实语义钉。
    assert!(
        js.contains("页面链路 15s 硬帽"),
        "cs_wait 表单必须声明超时硬帽（WS request 15s）"
    );
    assert!(
        js.contains("token 失配静默拒"),
        "监听卡必须声明 token 失配静默拒语义"
    );
    assert!(
        js.contains("靶站无得分物时交付面是回连执行件"),
        "投放卡必须带无 flag 交付面宣言"
    );
    assert!(
        js.contains("缺省 = 按上传回显拼") || js.contains("按上传回显拼"),
        "触发地址必须声明回显派生缺省"
    );
    assert!(
        js.contains("等新回连") && js.contains("期望对端"),
        "阻塞等新会话面（expect_host 点名）必须在场"
    );
    // 渲染预览只读 + 投放结果投影（上传回码/触发确认/解释器/写后验证）。
    assert!(
        js.contains("ta.readOnly = true"),
        "渲染预览必须只读（文本自取投送）"
    );
    for key in ["upload", "trigger", "interp_ok", "probe_ok", "stager_chars"] {
        assert!(js.contains(&format!("v.{key}")), "投放结果缺投影键: {key}");
    }
    // exec-drop 语义钉（落盘路径无引号 + sh/cmd 两壳）。
    assert!(js.contains("不含引号"), "落盘路径必须声明无引号约束");
    assert!(
        js.contains("selectOf(['sh', 'cmd']"),
        "拉起壳必须是 sh/cmd 两选项"
    );
}

/// framework.css 主题形态：data-theme token + 系统偏好兜底都在。
#[test]
fn ui_framework_css_has_theme_tokens() {
    assert!(
        UI_FRAMEWORK_CSS.contains("data-theme=\"light\""),
        "缺亮色主题 token"
    );
    assert!(
        UI_FRAMEWORK_CSS.contains("prefers-color-scheme"),
        "缺系统偏好兜底"
    );
    assert!(UI_FRAMEWORK_CSS.contains("--gc-accent"), "缺主色 token");
}

/// 桥接自愈结构锁（2026-12-08 重写的三条不变量）：常驻页签在网关重启 /
/// 网络抖动 / 睡眠唤醒后自愈回「会话 + 事件流双就绪」；恢复链自身不得成为
/// 风暴源（单飞 / 预算 / 退避封顶 / owner 判废）；顶栏灯如实反映传输态。
/// 逐函数钉关键判定行——换句文案灯就错位的旧病（按 failReason 前缀猜步骤）
/// 与「设计注释里有重连、代码里没有」的旧病都靠这里兜底。
#[test]
fn ui_framework_js_bridge_self_heal() {
    let js = UI_FRAMEWORK_JS;

    // ---- 第 1 步：要票握手——单飞 + 预算 + 节流地板 + 迟到票据丢弃 ----
    let hs = fn_body(js, "function startHandshake(fresh)");
    assert!(!hs.is_empty(), "startHandshake 缺席");
    assert!(hs.contains("if (hsRunning()) return;"), "握手缺单飞闸");
    assert!(
        hs.contains("if (++hsTries >= HS_MAX_TRIES) {") && hs.contains("handshakeGiveUp("),
        "单轮要票缺预算上限（宿主 shell 无应答会无限拍）"
    );
    assert!(
        hs.contains("var wait = Math.max(0, hsGap - (Date.now() - hsLastRound));"),
        "两轮要票缺节流地板（连续失败会打满宿主）"
    );
    let give_up = fn_body(js, "function handshakeGiveUp(msg)");
    assert!(
        give_up.contains("bridge.failReason = ") && give_up.contains("state: 'fail'"),
        "预算耗尽必须转终止态（红灯），不得静默继续拍"
    );
    assert_eq!(
        js.matches("window.addEventListener('message', onHostMessage)")
            .count(),
        1,
        "收帧监听随文档只挂一次（重入握手重复挂 = 多票据竞态）"
    );
    let host_msg = fn_body(js, "function onHostMessage(ev)");
    assert!(
        host_msg.contains("ev.source !== parent || ev.origin !== location.origin"),
        "收帧必须验宿主身份（同源兄弟 iframe 伪造票据）"
    );
    assert!(
        host_msg.contains("if (hsTimer === null) return;"),
        "迟到/重复票据必须丢弃（拿去兑换会拆活连接）"
    );

    // ---- 第 2 步：兑换失败回握手不再终止；换凭据先拆旧传输再连新的 ----
    let ex = fn_body(js, "function exchange(ticket)");
    assert!(
        ex.contains("fetchWithWatchdog(") && ex.contains("recoverFailed("),
        "兑换必须有连接看门狗且失败回握手（不再一票定生死）"
    );
    let adopt = fn_body(js, "function adoptCredential(cred)");
    assert!(!adopt.is_empty(), "adoptCredential 缺席");
    let teardown_off = adopt
        .find("teardownTransports();")
        .expect("换凭据必须先拆旧传输");
    let cred_off = adopt.find("bridge.credential = cred;").expect("换凭据落位");
    assert!(
        teardown_off < cred_off,
        "旧传输必须先拆后连（不拆 = 新旧双流重复派发事件）"
    );
    assert!(
        adopt.contains("wsBackoff = BACKOFF_MIN;") && adopt.contains("sseBackoff = BACKOFF_MIN;"),
        "新凭据落位重置两条传输的退避"
    );

    // ---- 恢复链：预算记账 / 双就绪清账 / 终止态出口 ----
    let rf = fn_body(js, "function recoverFailed(msg)");
    assert!(
        rf.contains("hsFails += 1;")
            && rf.contains("if (hsFails >= HS_MAX_FAILS)")
            && rf.contains("hsGap = Math.min(hsGap * 2, HS_GAP_MAX);"),
        "恢复失败必须有连续失败预算 + 轮间隔翻倍（不设限 = 自风暴）"
    );
    let rec = fn_body(js, "function maybeRecovered()");
    assert!(
        rec.contains("if (!bridge.wsReady || !bridge.sseReady) return;")
            && rec.contains("emit('bridge', { step: 'recovered', state: 'ok' });"),
        "双就绪才算恢复完成（单通就绪清账 = 半愈态假绿）"
    );
    let td = fn_body(js, "function teardownTransports()");
    for pin in [
        "stopHeartbeat();",
        "t.alive = false;",
        "cancelStream(t.reader);",
        "failPending('作用域会话已断开');",
    ] {
        assert!(td.contains(pin), "拆传输缺 {pin}");
    }

    // ---- WS：owner 判废 + 掉线结算 + 指数退避排程 + 凭据失效回握手 ----
    let wsc = fn_body(js, "function wsConnect(cred)");
    assert_eq!(
        wsc.matches("if (bridge.ws !== ws) return;").count(),
        2,
        "onopen/onmessage 都要 owner 判定（被取代的旧连接迟到回调一律作废）"
    );
    assert!(
        wsc.contains("CONNECT_TIMEOUT_MS") && wsc.contains("wsLost(ws, '会话连接超时');"),
        "WS 缺连接看门狗（黑洞路由下浏览器自身超时以分钟计）"
    );
    assert!(
        wsc.contains("rehandshake('会话凭据失效——重新要票');"),
        "auth_err 必须回握手重新要票（不是终止态）"
    );
    assert!(
        wsc.contains("ws.onclose = function () { wsLost(ws, '连接断开'); };"),
        "WS 掉线必须走统一结算"
    );
    let wsl = fn_body(js, "function wsLost(ws, reason)");
    assert!(
        wsl.contains("if (!ws || bridge.ws !== ws) return;"),
        "掉线结算缺 owner 判定（旧连接的 close 会拆掉新连接）"
    );
    assert!(
        wsl.contains("Date.now() - bridge.wsReadyAt >= STABLE_MS"),
        "退避归零判据：稳住才算健康（连上即断的抖动持续退避）"
    );
    assert!(
        wsl.contains("failPending('作用域会话已断开');") && wsl.contains("scheduleWs();"),
        "掉线必须落败在途请求并排程重连（不设限等待 = 白等 15s 超时）"
    );
    let sws = fn_body(js, "function scheduleWs()");
    assert!(
        sws.contains("if (wsTimer !== null) return;")
            && sws.contains("Math.min(wsBackoff * 2, BACKOFF_MAX);"),
        "WS 重连排程缺单飞闸或退避封顶"
    );

    // ---- 心跳：半开连接按应答裁定；探针走作用域内 plugins.ui.whoami ----
    let hbt = fn_body(js, "function heartbeatTick()");
    assert!(
        hbt.contains("sseStaleCheck();"),
        "心跳拍必须带事件流静默检查"
    );
    assert!(
        hbt.contains("probeTimer = setTimeout(probeVerdict, PROBE_GRACE_MS);"),
        "探针缺裁决拍（发出去没下文 = 永远假绿）"
    );
    assert!(
        hbt.contains("}, function () { /* 失败交裁决拍判——提前清账 = 请求超时反成免检 */ }"),
        "探针失败回调不得提前清裁决（提前清 = 超时反成免检）"
    );
    assert_eq!(
        js.matches("request('plugins.ui', 'whoami', {})").count(),
        2,
        "whoami 恰两处（auth_ok 自证 + 心跳探针）——换探针命令必须同步本锁"
    );
    assert!(
        !js.contains("request('system.heartbeat"),
        "探针不得用作用域外命令（作用域会话会被拒）"
    );
    let pv = fn_body(js, "function probeVerdict()");
    assert!(
        pv.contains("if (bridge.wsLastRx >= sentAt) return;")
            && pv.contains("wsLost(bridge.ws, '会话无响应（半开连接）');"),
        "半开裁定：宽限内无任何帧才判死（应答慢是排队不是断线）"
    );

    // ---- SSE：单飞 + 断点续传 + 401 回握手 + 断流重排（不终止）----
    let ssc = fn_body(js, "function sseConnect(cred)");
    assert!(ssc.contains("if (sseToken) return;"), "SSE 连接缺单飞闸");
    assert!(
        ssc.contains("'last-event-id'"),
        "每次 SSE 连接必须回传断点游标（服务端按 id 补拉，缺口不丢）"
    );
    assert!(
        ssc.contains("r.status === 401 || r.status === 403")
            && ssc.contains("rehandshake('事件流凭据失效——重新要票');"),
        "SSE 401 必须回握手（不是终止态）"
    );
    assert!(
        ssc.contains("sseFail(token, '事件流关闭', false);")
            && ssc.contains("'事件流首块超时'")
            && ssc.contains("if (!token.alive) return;")
            && ssc.contains("maybeRecovered();"),
        "断流/首块超时必须重排不终止；被取代的旧流静默退出；首块就绪进恢复裁决"
    );
    let ssf = fn_body(js, "function sseFail(token, reason, reauth)");
    assert!(
        ssf.contains("if (sseToken !== token) return;")
            && ssf.contains("cancelStream(token.reader);")
            && ssf.contains("if (reauth) rehandshake(reason); else scheduleSse();"),
        "SSE 结算缺 owner 判定 / 流取消 / 双路排程"
    );
    let sst = fn_body(js, "function sseStaleCheck()");
    assert!(
        sst.contains("SSE_STALE_MS") && sst.contains("sseFail(sseToken, '事件流静默超时', false);"),
        "事件流缺静默判死（读 Promise 挂着不等于活着）"
    );
    let sss = fn_body(js, "function scheduleSse()");
    assert!(
        sss.contains("if (sseTimer !== null) return;")
            && sss.contains("Math.min(sseBackoff * 2, BACKOFF_MAX);"),
        "SSE 重连排程缺单飞闸或退避封顶"
    );

    // ---- 顶栏：灯按传输态如实亮；终止态自带重试钮；旧前缀猜测形态已死 ----
    let pb = fn_body(js, "function paintBridge(bar)");
    assert!(
        pb.contains("var dead = !!bridge.failReason;")
            && pb.contains("state(bridge.ticketed)")
            && pb.contains("state(bridge.wsReady)")
            && pb.contains("state(bridge.sseReady)"),
        "四盏灯必须按桥接状态字段如实亮（不许按文案前缀猜）"
    );
    assert!(
        pb.contains("startHandshake(true)") && pb.contains("'重试'"),
        "终止态必须自带重试入口（宿主 shell 没有刷新钮）"
    );
    let boot = fn_body(js, "function boot()");
    assert!(
        boot.contains("visibilitychange")
            && boot.contains("if (bridge.failReason) { startHandshake(true); return; }")
            && boot.contains("startHandshake(true);"),
        "回前台：终止态自动开新一轮；非终止态立即补拍心跳"
    );

    // ---- 旧单发实现已整体退役（回归即红）----
    for dead in [
        "'WS 认证被拒'",
        "indexOf('WS') === 0",
        "step('sse', 'fail')",
        "step('exchanged', 'fail')",
        "setTimeout(function () { wsConnect(cred); }, 3000);",
    ] {
        assert!(!js.contains(dead), "旧桥接形态复辟：{dead}");
    }
}

/// 分区级定时器纪律锁：检测页扫描进度轮询随分区离场自停；行动记录页跟拍
/// tick 单飞（重连重放 onWsReady 不重复挂拍）。
#[test]
fn ui_framework_js_section_pollers_disciplined() {
    let js = UI_FRAMEWORK_JS;

    // 检测页：scanCard 不在文档（分区切走）→ 轮询自停。
    let detect = fn_body(js, "function renderWebDetect(root)");
    assert!(
        detect.contains("if (!document.body.contains(scanCard)) { clearInterval(pollTimer); pollTimer = null; return; }"),
        "检测页扫描进度轮询缺分区离场自停闸（离场后无限空拍）"
    );

    // 行动记录页：tick 单飞 + 离场自停（重连每次重放 onWsReady）。
    let records = fn_body(js, "function renderWebRecords(root)");
    for pin in [
        "var tick = null;",
        "if (tick === null) {",
        "if (!document.body.contains(ledgerCard)) {",
        "clearInterval(tick);",
        "tick = null;",
    ] {
        assert!(records.contains(pin), "行动记录页跟拍缺 {pin}");
    }
    assert_eq!(
        js.matches("tick = setInterval(").count(),
        1,
        "全文件只有一个 tick 跟拍（重连重放不得重复挂）"
    );
}

/// 桥接恢复 UI 的样式面：病因文本单行截断（全文在 title）、容器可折行、
/// 顶栏重试钮紧凑形态——病因再长也不把四盏状态灯挤出顶栏。
#[test]
fn ui_framework_css_bridge_recovery_styles() {
    for sel in [
        ".gc-bridge { flex-wrap: wrap; justify-content: flex-end; }",
        ".gc-bridge .gc-step-text",
        ".gc-bridge .gc-btn",
    ] {
        assert!(
            UI_FRAMEWORK_CSS.contains(sel),
            "framework.css 缺桥接恢复样式 {sel}"
        );
    }
}

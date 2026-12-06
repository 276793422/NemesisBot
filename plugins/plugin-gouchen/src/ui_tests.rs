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

/// manifest 过契约校验器 + 关键字段（P1 批次 D 15 分区版面）。
#[test]
fn ui_manifest_parses_and_matches_growth_table() {
    let m = parse_ui_manifest(UI_MANIFEST_JSON).expect("UI_MANIFEST_JSON 必须过契约校验器");
    assert_eq!(m.title, "勾陈上宫天皇大帝系统");
    assert_eq!(m.version, "0.6.0");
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
        "分区集 = P1 批次 D 版面（顺序即导航序；WEB/防守组连续排列）"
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
    // web_action 批次三点亮（批次三 E 收口）= 空；防守八项「四」；web_flag
    // 批次二点亮 = 空。
    let badge_of = |id: &str| -> &str {
        m.sections
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.badge.as_str())
            .unwrap_or("?")
    };
    assert_eq!(badge_of("web_action"), "");
    let defense = [
        "defense_monitor",
        "defense_traffic",
        "defense_handle",
        "defense_harden",
        "defense_backup",
        "defense_asset",
        "defense_hook",
        "defense_judge",
    ];
    for id in defense {
        assert_eq!(badge_of(id), "四", "防守分区 {id} 批次角标");
    }
    for id in [
        "home",
        "overview",
        "web_recon",
        "web_detect",
        "web_action",
        "web_flag",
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
    // 组内成员数（WEB 四枚 / 防守八项 / settings 独立）。
    let count = |name: &str| m.sections.iter().filter(|s| s.group == name).count();
    assert_eq!(count("WEB"), 4);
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

/// 单工具纪律（2026-12-06 拍板）：工具面恰好一个裸名 `action`，入参 schema
/// 必填 `action`（能力生长走 action 枚举不走工具数量）。批次 D 得分物八
/// 子动作 + 批次二目标六/数据集四 + 批次 B 侦察五/探测二 + 批次 C 入口八/
/// 缴获三 + P1 八子动作 = 44 子动作枚举 + operation_type 升 write + 参数
/// 全句柄化（无自由载荷文本槽）。目标六 = 计划表五动作 + target_enable
/// （禁用的逆转移——入口/缴获/得分物按 target_id 归属，禁用后若只能移除
/// 重接会丢身份关联，故补）；侦察五 = 计划四动作 + recon_tables（数据面
/// 直读——UI 渲染命令表/端口族表单命令拉全，免四命令拼装）。
#[test]
fn tools_list_is_single_action_tool() {
    let list = parse_tools_list(TOOLS_LIST_JSON).expect("TOOLS_LIST_JSON 必须过契约校验器");
    assert_eq!(list.len(), 1, "单工具纪律：恰好一个工具");
    let t = &list[0];
    assert_eq!(t.name, "action", "唯一工具裸名必须是 action");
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
        ],
        "action 枚举 = 83 子动作全量（P1 八 + 批次二目标六/数据集四 + 批次 B 侦察五/探测二 + 批次 C 入口八/缴获三 + 批次 D 得分物/通道/规则面八 + 批次三 A 执行通道一/动作五 + 批次三 B 流水线七 + 批次三 C 计划五/调度七 + 批次三 D 载荷五/脚本一/情报五 + 批次三 E 后门三/利用一）"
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
}

/// 参数句柄化断言（计划 §七.5）：入参 schema 的 properties 恰好是句柄集
/// ——无自由载荷文本槽（payload 类自由文本一律不进 schema）。
#[test]
fn tools_list_params_are_handle_only() {
    let list = parse_tools_list(TOOLS_LIST_JSON).expect("TOOLS_LIST_JSON 必须过契约校验器");
    let props = list[0]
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
            "args",
            "baseline_id",
            "body",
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
            "ext",
            "feedback",
            "fingerprints",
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
            "shell",
            "source",
            "status",
            "target_id",
            "target_ids",
            "timeout_secs",
            "title",
            "trigger_template",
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
    // 单工具 action 纪律：直调恒发裸名 action、子动作并入 args.action。
    assert!(
        js.contains("tool: 'action'"),
        "直调必须走单工具 action（裸名）路由"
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
/// 编排三臂拉取）+ 动作面板后门工作区（语言包/落点评估/部署+探活）+ 缴获
/// 区利用候选（LLM/机械兜底来源徽标 + 一键落入口 entry_update）+
/// web_action 徽标「三」摘除（批次三收口点亮）。
#[test]
fn ui_framework_web_action_batch3e_bd_leverage_execface() {
    let js = UI_FRAMEWORK_JS;
    let normalized = js.replace(' ', "");

    // 总览执行面聚合卡：三类状态各一臂拉取 + 卡题 + 刷新按钮。
    assert!(
        normalized.contains("card('执行面','调度器/载荷分发/编排实例三类状态聚合"),
        "总览缺执行面聚合卡"
    );
    for action in ["schedule_list", "payload_status", "pipe_runs"] {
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

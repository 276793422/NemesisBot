//! host_env 回归锁（标准有效性闸批 1/批 2）。

use super::{
    HostEnvFacts, detect_filler_artifact_tree, detect_undeclared_output_paths,
    host_env_feasibility_scan, render_host_env_facts,
};

fn windows_no_admin() -> HostEnvFacts {
    HostEnvFacts {
        os: "windows".into(),
        arch: "x86_64".into(),
        is_elevated: false,
        has_gui_session: true,
        network_isolation_available: false,
        available_toolchains: vec!["cargo".into(), "node".into()],
        allow_out_of_env_criteria: false,
        scope_note: String::new(),
    }
}

fn linux_admin_bwrap() -> HostEnvFacts {
    HostEnvFacts {
        os: "linux".into(),
        arch: "aarch64".into(),
        is_elevated: true,
        has_gui_session: false,
        network_isolation_available: true,
        available_toolchains: vec!["python3".into()],
        allow_out_of_env_criteria: false,
        scope_note: String::new(),
    }
}

// ---------- render ----------

#[test]
fn render_contains_facts_and_defaults() {
    let s = render_host_env_facts(&windows_no_admin());
    assert!(s.contains("# 宿主执行环境事实"));
    assert!(s.contains("windows（x86_64）"));
    assert!(s.contains("管理员权限：无"));
    assert!(s.contains("GUI 会话：有"));
    assert!(s.contains("网络隔离能力：无"));
    assert!(s.contains("cargo, node"));
    assert!(s.contains("禁止"));
    // 缺省范围说明行。
    assert!(s.contains("范围说明"));
}

#[test]
fn render_allow_switch_and_scope_note_and_admin() {
    let mut env = linux_admin_bwrap();
    env.allow_out_of_env_criteria = true;
    env.scope_note = "仅内网部署".into();
    let s = render_host_env_facts(&env);
    assert!(s.contains("管理员权限：有"));
    assert!(s.contains("GUI 会话：无"));
    assert!(s.contains("网络隔离能力：有"));
    assert!(s.contains("允许"));
    assert!(!s.contains("禁止"));
    assert!(s.contains("仅内网部署"));
}

#[test]
fn fallback_is_conservative() {
    let f = HostEnvFacts::fallback();
    assert!(!f.is_elevated);
    assert!(!f.network_isolation_available);
    assert!(f.available_toolchains.is_empty());
    assert!(!f.allow_out_of_env_criteria);
}

// ---------- scan：命中面 ----------

#[test]
fn firewall_rerun_on_no_admin_windows_is_violation() {
    // 计算器9 现场：非管理员 Windows 主机要求防火墙真断网重跑。
    let ac = "AC-21: 在防火墙阻断网络的条件下重跑全部验收用例，验证零网络依赖。";
    let r = host_env_feasibility_scan(&[ac], &windows_no_admin(), None);
    assert_eq!(r.violations.len(), 1);
    assert_eq!(r.violations[0].pattern_id, "net_isolation");
    assert!(r.violations[0].evidence.contains("防火墙"));
    assert!(r.user_explicit_gaps.is_empty());
}

#[test]
fn linux_real_machine_on_windows_is_violation() {
    let ac = "在 Linux 实机上验证 .deb 安装包安装成功。";
    let r = host_env_feasibility_scan(&[ac], &windows_no_admin(), None);
    assert_eq!(r.violations.len(), 1);
    assert_eq!(r.violations[0].pattern_id, "foreign_os");
}

#[test]
fn foreign_os_clean_on_matching_host() {
    // 宿主就是 linux：Linux 实机验证不是异构 OS。
    let ac = "在 Linux 实机上验证服务自启。";
    let r = host_env_feasibility_scan(&[ac], &linux_admin_bwrap(), None);
    assert!(r.is_clean(), "violations={:?}", r.violations);
}

#[test]
fn admin_marker_with_verb_is_violation() {
    let ac = "以管理员身份运行安装包，验证系统服务注册成功。";
    let r = host_env_feasibility_scan(&[ac], &windows_no_admin(), None);
    assert_eq!(r.violations.len(), 1);
    assert_eq!(r.violations[0].pattern_id, "admin_required");
}

// ---------- scan：防误报面（正常细化零误报） ----------

#[test]
fn offline_ux_scenario_is_not_flagged() {
    // 应用层离线场景测试（无机制词/无真断网）不拦。
    let acs = [
        "AC-3: 断网提示——无网络连接时主界面显示友好错误提示。",
        "AC-4: 离线模式下缓存数据可正常浏览。",
    ];
    let r = host_env_feasibility_scan(&acs, &windows_no_admin(), None);
    assert!(r.is_clean(), "violations={:?}", r.violations);
}

#[test]
fn uac_prompt_test_is_not_flagged() {
    // 测 UAC 弹窗行为本身不需要提权主机（无「以管理员」标记词）。
    let ac = "验证程序请求管理员权限时正确弹出 UAC 确认框。";
    let r = host_env_feasibility_scan(&[ac], &windows_no_admin(), None);
    assert!(r.is_clean(), "violations={:?}", r.violations);
}

#[test]
fn os_compat_statement_is_not_flagged() {
    // 纯兼容声明（无实机/真机强制词）不拦。
    let acs = [
        "产品需兼容 Windows 与 Linux 平台路径分隔符差异。",
        "支持 iOS 风格圆角图标主题。",
    ];
    let r = host_env_feasibility_scan(&acs, &windows_no_admin(), None);
    assert!(r.is_clean(), "violations={:?}", r.violations);
}

#[test]
fn ios_word_boundary_no_false_positive() {
    // 「radios」含「ios」子串——词边界检查必须不误报。
    let ac = "界面上所有 radios 单选控件对齐。";
    let r = host_env_feasibility_scan(&[ac], &windows_no_admin(), None);
    assert!(r.is_clean(), "violations={:?}", r.violations);
}

#[test]
fn normal_functional_refinement_22_acs_clean() {
    // AC-19 类正常功能/精度/布局细化批量零误报。
    let acs: Vec<String> = [
        "标准四则运算与括号优先级正确。",
        "浮点除法保留 12 位精度，0.1+0.2 显示 0.3（舍入后）。",
        "键盘 VK 0x30-0x39 数字键直接输入。",
        "Ctrl+C 复制当前结果到剪贴板。",
        "AC-19: 窗口缩到最小时长文本不截断、出现横向滚动条。",
        "除以 0 显示「除数不能为零」错误态，不清空历史。",
        "历史记录最多保留 50 条，超出丢弃最旧。",
        "百分比按钮按当前语义规则换算。",
        "内存 MS/MR/M+ 功能完整。",
        "退出前窗口位置持久化到用户配置目录。",
        "深浅色主题跟随系统设置。",
        "启动耗时 < 500ms（本机 cargo run --release 实测）。",
    ]
    .iter()
    .enumerate()
    .map(|(i, s)| format!("AC-{}: {s}", i + 1))
    .collect();
    let refs: Vec<&str> = acs.iter().map(|s| s.as_str()).collect();
    let r = host_env_feasibility_scan(&refs, &windows_no_admin(), None);
    assert!(r.is_clean(), "violations={:?}", r.violations);
}

// ---------- scan：开关与用户豁免 ----------

#[test]
fn allow_switch_passes_everything() {
    let mut env = windows_no_admin();
    env.allow_out_of_env_criteria = true;
    let r = host_env_feasibility_scan(
        &["在防火墙阻断下重跑；Linux 实机验证；以管理员身份安装服务。"],
        &env,
        None,
    );
    assert!(r.is_clean());
}

#[test]
fn user_explicit_firewall_word_routes_to_gap() {
    // 用户原话明确要求断网 → 不判 AI 臆造，进 user_explicit_gaps。
    let origin = "我需要你验证软件在断网环境下也能运行。";
    let ac = "AC-21: 在防火墙阻断网络的条件下重跑全部用例。";
    let r = host_env_feasibility_scan(&[ac], &windows_no_admin(), Some(origin));
    assert!(r.violations.is_empty());
    assert_eq!(r.user_explicit_gaps.len(), 1);
    assert!(r.user_explicit_gaps[0].contains("标准确认闸"));
}

#[test]
fn user_explicit_foreign_os_word_routes_to_gap() {
    // 用户原话点名 Ubuntu（linux 族），AC 写 Linux 实机 → 同族豁免，进确认闸。
    let origin = "必须能在 Ubuntu 上部署。";
    let ac = "在 Linux 实机上验证部署脚本。";
    let r = host_env_feasibility_scan(&[ac], &windows_no_admin(), Some(origin));
    assert!(r.violations.is_empty());
    assert_eq!(r.user_explicit_gaps.len(), 1);
}

#[test]
fn render_lists_both_violations_and_gaps() {
    let origin = "我需要真断网验证。";
    let acs = ["AC-1: 防火墙隔离重跑。", "AC-2: 在 Linux 实机验证。"];
    let r = host_env_feasibility_scan(&acs, &windows_no_admin(), Some(origin));
    assert!(
        !r.violations.is_empty(),
        "foreign_os 应拦（用户没提 Linux）"
    );
    let s = r.render();
    assert!(s.contains("net_isolation") || s.contains("用户未提出"));
    assert!(s.contains("标准确认闸"));
}

// ---------- JSON 产物树 ----------

#[test]
fn filler_tree_detected() {
    let text = "PRD §10.1：测试须生成 artifacts/acceptance/ac-01.json 至 \
                artifacts/acceptance/ac-22.json（22 个文件），另需输出 \
                artifacts/env.json 与 artifacts/assets.json。";
    let hit = detect_filler_artifact_tree(text);
    assert!(hit.is_some());
    let hit = hit.unwrap();
    assert!(hit.contains("artifacts"));
    assert!(hit.contains("JSON"));
}

#[test]
fn root_level_or_two_json_files_not_flagged() {
    // 根目录裸 json + 不足 3 个：都不判。
    assert!(detect_filler_artifact_tree("构建时生成 package.json 与 tsconfig.json。").is_none());
    assert!(
        detect_filler_artifact_tree("生成 docs/report.json 与 docs/summary.json 两个交付物。")
            .is_none()
    );
}

#[test]
fn runtime_log_paths_not_flagged() {
    let text = "运行时输出保存到 logs/app-2026.json、logs/usage.json、logs/trace.json。";
    assert!(detect_filler_artifact_tree(text).is_none());
}

// ---------- [TOUCH] 越界产物 ----------

#[test]
fn undeclared_artifacts_flagged_declared_report_clean() {
    // 计算器9 NB-16 现场：[TOUCH] 只有测试代码/报告/截图。
    let touch = [
        "code/tests/blackbox.rs",
        "code/docs/test-report-blackbox.md",
        "code/docs/evidence/gui-launch.png",
    ];
    let prd = "测试交付：生成 code/docs/test-report-blackbox.md；\
交付截图 code/docs/evidence/gui-launch.png；\
另需生成 artifacts/acceptance/ac-01.json 与 artifacts/assets.json 与 docs/prd.md。";
    let hits = detect_undeclared_output_paths(prd, &touch);
    assert!(
        hits.contains(&"artifacts/acceptance/ac-01.json".to_string()),
        "hits={hits:?}"
    );
    assert!(hits.contains(&"artifacts/assets.json".to_string()));
    // 已声明的报告与截图不误报（含 code/ 前缀等价）。
    assert!(!hits.iter().any(|h| h.contains("test-report")));
    assert!(!hits.iter().any(|h| h.contains("gui-launch")));
}

#[test]
fn no_touch_declared_means_no_opinion() {
    // 无 [TOUCH] 声明面（如拆解期）不判越界——只判产物树。
    let hits = detect_undeclared_output_paths("生成 artifacts/a.json 与 docs/b.md。", &[]);
    assert!(hits.is_empty());
}

#[test]
fn directory_declaration_covers_child_paths() {
    // 契约允许 [TOUCH] 声明目录（「文件/目录」）——目录声明必须盖住
    // 子路径，否则 PRD 要求产目录内文件被误报越界（标准有效性闸批 2
    // PRD 硬对账接入时实证）。
    let touch = ["assets/screens/", "docs/reports"];
    let prd = "输出 assets/screens/home.png 主界面截图；\
               生成 docs/reports/summary.md 测试报告。";
    let hits = detect_undeclared_output_paths(prd, &touch);
    assert!(hits.is_empty(), "目录声明必须覆盖子路径：hits={hits:?}");

    // 目录声明不外溢：声明目录之外的路径照报。
    let hits = detect_undeclared_output_paths("生成 docs/other/leak.md。", &touch);
    assert_eq!(hits, vec!["docs/other/leak.md".to_string()]);
}

#[test]
fn htm_ext_does_not_match_inside_html_path() {
    // BUG-20261213-044：`.htm` 扩展名不得命中 `.html` 路径的内部前缀——
    // 短扩展名在长扩展名路径上提取幽灵 token（`X.htm`），对已声明的
    // `.html` 产物同时误报一条未声明的 `.htm`。边界规则与 contains_word
    // 的 ASCII 词边界同教义：扩展名后随字母 = 是更长扩展名的一部分。
    let touch = ["web/report.html"];
    let hits = detect_undeclared_output_paths("输出 web/report.html 验收页面。", &touch);
    assert!(
        hits.is_empty(),
        "已声明的 .html 不得被幽灵 .htm token 误报：hits={hits:?}"
    );

    // 真 .htm 文件照常覆盖（边界规则不吞合法短扩展名）。
    let touch = ["web/report.htm"];
    let hits = detect_undeclared_output_paths("输出 web/report.htm 验收页面。", &touch);
    assert!(hits.is_empty(), "合法 .htm 照常覆盖：hits={hits:?}");

    // 边界规则不吞真实越界检测：未声明的 .htm 照报。
    let touch = ["web/report.html"];
    let hits = detect_undeclared_output_paths("输出 web/leak.htm 越界文件。", &touch);
    assert_eq!(hits, vec!["web/leak.htm".to_string()]);
}

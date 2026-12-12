//! PRD 定稿硬对账回归锁（标准有效性闸批 2）。

use super::{is_prd_issue, read_final_prd, run_prd_gate};
use nemesis_board::HostEnvFacts;

/// 本机（Windows 开发机）能力面回落事实：非提权 + 无网络隔离——宿主
/// 可行性扫描的违规臂（网络隔离/管理员）在此事实下必触发。
fn non_elevated_env() -> HostEnvFacts {
    let mut env = HostEnvFacts::fallback();
    env.is_elevated = false;
    env.network_isolation_available = false;
    env.allow_out_of_env_criteria = false;
    env
}

#[test]
fn prd_issue_identity_by_profession_family() {
    assert!(is_prd_issue(Some("product")));
    assert!(is_prd_issue(Some("product:prd")));
    assert!(!is_prd_issue(Some("dev")));
    assert!(!is_prd_issue(Some("dev:cpp")));
    assert!(!is_prd_issue(Some("test-blackbox")));
    assert!(!is_prd_issue(None));
    assert!(!is_prd_issue(Some("products")));
}

#[test]
fn final_prd_project_dir_takes_precedence_over_workspace() {
    let dir = std::env::temp_dir().join(format!("nb-prd-gate-read-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let project_docs = dir.join("project").join("docs");
    let ws_docs = dir.join("ws").join("docs");
    std::fs::create_dir_all(&project_docs).unwrap();
    std::fs::create_dir_all(&ws_docs).unwrap();
    std::fs::write(project_docs.join("prd.md"), "项目档案形态 PRD").unwrap();
    std::fs::write(ws_docs.join("prd.md"), "主工作区形态 PRD").unwrap();

    let got = read_final_prd(&dir.join("ws"), Some(&dir.join("project"))).unwrap();
    assert_eq!(got, "项目档案形态 PRD");

    // 无项目目录 = 主工作区兜底命中。
    let got = read_final_prd(&dir.join("ws"), None).unwrap();
    assert_eq!(got, "主工作区形态 PRD");

    // 项目目录 prd.md 为空文件 = 视同缺席，双根 OR 回落主工作区。
    let empty_docs = dir.join("empty-prj").join("docs");
    std::fs::create_dir_all(&empty_docs).unwrap();
    std::fs::write(empty_docs.join("prd.md"), "   \n").unwrap();
    let got = read_final_prd(&dir.join("ws"), Some(&dir.join("empty-prj"))).unwrap();
    assert_eq!(got, "主工作区形态 PRD");

    // 两处都缺席/为空 = None（闸诚实跳过）。
    let bare_docs = dir.join("bare-prj").join("docs");
    std::fs::create_dir_all(&bare_docs).unwrap();
    std::fs::write(bare_docs.join("prd.md"), "\n").unwrap();
    assert!(read_final_prd(&dir.join("nowhere-ws"), Some(&dir.join("bare-prj"))).is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn invented_out_of_env_criterion_is_rejected_on_site() {
    let env = non_elevated_env();
    // 计算器9 同款臆造：非管理员机器要求防火墙真断网重跑。
    let prd = "# 计算器 PRD\n\n- AC-19：窗口置顶快捷键生效\n\
               - AC-21：开启防火墙后真断网重跑，验证离线提示\n";
    let hits = run_prd_gate(&env, prd, None, &[]);
    assert!(
        hits.iter().any(|h| h.kind == "host_env"),
        "臆造超宿主硬实测必须当场命中：{hits:?}"
    );
}

#[test]
fn user_origin_criterion_is_not_ai_invention() {
    let env = non_elevated_env();
    let prd = "- 需在管理员权限下安装并验证驱动加载\n";
    // 用户原话明确点名管理员 = 用户自己要的，改入 user_explicit_gaps，
    // 不进拦截面（批 3 确认闸裁决面）。
    let hits = run_prd_gate(&env, prd, Some("请务必用管理员权限安装测试"), &[]);
    assert!(
        !hits.iter().any(|h| h.kind == "host_env"),
        "用户原话明确要求的项不得判 AI 臆造：{hits:?}"
    );
}

#[test]
fn filler_artifact_tree_is_rejected() {
    let env = non_elevated_env();
    let prd = "# PRD\n\n- 每条验收标准生成 artifacts/acceptance/ac-01.json\n\
               - 生成 artifacts/acceptance/ac-02.json\n\
               - 生成 artifacts/acceptance/ac-03.json\n\
               - AC-1：求和正确\n";
    let hits = run_prd_gate(&env, prd, None, &[]);
    assert!(
        hits.iter().any(|h| h.kind == "filler_tree"),
        "凑数 JSON 清单树必须当场命中：{hits:?}"
    );
}

#[test]
fn undeclared_output_path_is_rejected_but_declared_one_passes() {
    let env = non_elevated_env();
    let prd = "# PRD\n\n- 生成 docs/reports/summary.md 汇总测试报告\n\
               - 输出 assets/screens/home.png 主界面截图\n";
    // 下游单只声明了截图目录——报告路径越界命中。
    let declared = vec!["docs/prd.md".to_string(), "assets/screens/".to_string()];
    let hits = run_prd_gate(&env, prd, None, &declared);
    let undeclared: Vec<&str> = hits
        .iter()
        .filter(|h| h.kind == "undeclared_path")
        .map(|h| h.detail.as_str())
        .collect();
    assert_eq!(undeclared.len(), 1, "仅未声明路径命中：{undeclared:?}");
    assert!(undeclared[0].contains("docs/reports/summary.md"));

    // 补齐声明后同文全绿（正常 [TOUCH] 契约覆盖形态零误报）。
    let declared = vec![
        "docs/prd.md".to_string(),
        "assets/screens/".to_string(),
        "docs/reports/summary.md".to_string(),
    ];
    let hits = run_prd_gate(&env, prd, None, &declared);
    assert!(
        !hits.iter().any(|h| h.kind == "undeclared_path"),
        "声明覆盖的产物不得误报：{hits:?}"
    );
}

#[test]
fn clean_functional_ac_passes_gate_with_zero_false_positives() {
    let env = non_elevated_env();
    // 计算器9 的 22 条正常功能/精度/快捷键/GUI/布局判据形态——零误报是
    // 本闸的硬要求（挡臆造不挡合理细化）。
    let prd = "# 计算器 PRD\n\n\
               - AC-1：输入 1+2 显示 3，浮点精度保留两位\n\
               - AC-2：Ctrl+M 置顶窗口，再按取消\n\
               - AC-3：除以零显示错误提示不崩溃\n\
               - AC-4：窗口缩放后按钮布局不错位\n\
               - AC-5：历史记录保存到 docs/history.md\n\
               - 生成 docs/reports/acceptance.md 验收报告\n";
    let declared = vec![
        "docs/prd.md".to_string(),
        "docs/history.md".to_string(),
        "docs/reports/acceptance.md".to_string(),
    ];
    let hits = run_prd_gate(&env, prd, None, &declared);
    assert!(hits.is_empty(), "正常功能/布局细化零误报：{hits:?}");
}

#[test]
fn allow_flag_releases_the_whole_gate() {
    let mut env = non_elevated_env();
    env.allow_out_of_env_criteria = true;
    let prd = "- 开启防火墙后真断网重跑验证\n\
              - 生成 artifacts/acceptance/ac-1.json\n\
              - 生成 artifacts/acceptance/ac-2.json\n\
              - 生成 artifacts/acceptance/ac-3.json\n";
    let hits = run_prd_gate(&env, prd, None, &[]);
    assert!(
        hits.is_empty(),
        "用户开关放行 = 整闸跳过（含凑数树检测）：{hits:?}"
    );
}

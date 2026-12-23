// 出厂 exec 规则姿态回归（S31/A1/A2 复核收口，2026-12-18）。
//
// 复刻 `nemesisbot/config/config.security.windows.json` 的出厂 exec 规则集
// （allow ×5 + ask ×23、default allow、exec_unknown_policy=allow、guardian
// off），钉住三层结论：
// 1. 包装头/复合命令/解释器载荷/引用文本里嵌入的 git 危险形态与危险 env
//    键，在 allow 规则臂与「无规则 allow 出口」两条路上都不再静默放行
//    （此前 46 条出厂静默放行里 24 条红例的回归锁）；
// 2. 日常形态零误伤（良性对照全放行）；
// 3. ask 规则对包装器内层载荷照常生效（解释器载荷扫描先于 allow 遍）。
// 刻意不入断言的残余：rm/taskkill/docker 全家族在「无规则 allow 出口」
// 的设防（M1 策略项，审批疲劳代价待拍板）——见
// `m1_residuals_stay_allowed_by_design`。
use super::*;

fn exec_request(id: &str, target: &str) -> OperationRequest {
    OperationRequest {
        id: id.to_string(),
        op_type: OperationType::ProcessExec,
        danger_level: DangerLevel::Critical,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: target.to_string(),
        timestamp: None,
        ..Default::default()
    }
}

fn rule(pattern: &str, action: &str) -> SecurityRule {
    SecurityRule {
        pattern: pattern.to_string(),
        action: action.to_string(),
        comment: String::new(),
        ..Default::default()
    }
}

/// 出厂模板 exec 规则集（config.security.windows.json）。
fn factory_auditor() -> SecurityAuditor {
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    let rules: Vec<SecurityRule> = [
        ("git *", "allow"),
        ("npm *", "allow"),
        ("go run *", "allow"),
        ("python *", "allow"),
        ("node *", "allow"),
        ("rm -r*", "ask"),
        ("rm -fr*", "ask"),
        ("rm --recursive*", "ask"),
        ("rm -rf *", "ask"),
        ("format *", "ask"),
        ("remove-item*-recurse*", "ask"),
        ("rd /s*", "ask"),
        ("del /s*", "ask"),
        ("erase /s*", "ask"),
        ("robocopy*/mir*", "ask"),
        ("diskpart*", "ask"),
        ("cipher /w*", "ask"),
        ("vssadmin delete shadows*", "ask"),
        ("wevtutil cl*", "ask"),
        ("schtasks /delete*", "ask"),
        ("sc delete*", "ask"),
        ("Remove-Item*", "ask"),
        ("rd *", "ask"),
        ("del *", "ask"),
        ("erase *", "ask"),
        ("rmdir *", "ask"),
        ("set-executionpolicy*", "ask"),
        ("clear-content*", "ask"),
    ]
    .into_iter()
    .map(|(p, a)| rule(p, a))
    .collect();
    auditor.set_rules(OperationType::ProcessExec, rules);
    auditor.set_exec_unknown_policy("allow");
    auditor
}

/// 红例：包装头 / 复合命令 / 解释器载荷 / 引用文本里的 git 危险形态与
/// 危险 env 键——两条 allow 路（规则臂 second check、无规则 allow 出口
/// exit_guard）都必须降级人工卡，reason 带 flag_hit=/env_hit=/opaque
/// wrapper 供审计检索。
#[test]
fn factory_posture_dangerous_forms_block_at_both_allow_exits() {
    let auditor = factory_auditor();
    let cases = [
        // 规则臂（`git *` allow 命中后 second check / exec-form 扫描）
        "git push --force origin main",
        "git -c core.pager=evil log",
        "git commit -m \"git stash drop\"", // 引号展平误拦 = 文档化的 fail-closed 代价
        // 无规则 allow 出口（unknown/default exit_guard）
        "sudo git push --force origin main",
        "wsl git push --force origin main",
        "bash -c \"git push --force\"",
        "cmd /c \"set GIT_PAGER=evil && git log\"",
        "powershell -Command \"$env:GIT_PAGER='evil'; git log\"",
        "export GIT_PAGER=evil; git log",
        "set GIT_PAGER=evil && git log",
        "echo GIT_PAGER=evil", // 任意位置赋值口径的文档化误拦代价（fail-closed）
        "grep -rn \"git push --force\" docs/",
        "(git push --force)",
        "cd x && git stash drop",
        "git stash drop && echo ok",
        "timeout 5 git stash drop",
        "xargs git stash drop",
        "find . -exec git push --force \\;",
        "start git push --force",
        "ssh host git push --force",
        "docker run --rm alpine git push --force",
        "time -V git push --force",
        "time -c git push --force", // time 选项表无 -c → 不透明包装器
        "call git push --force",
    ];
    for (i, cmd) in cases.iter().enumerate() {
        let (allowed, err, _) = auditor.request_permission(&exec_request(&format!("fp{i}"), cmd));
        assert!(
            !allowed,
            "`{cmd}` must require approval under factory posture"
        );
        assert!(
            err.as_ref().is_some_and(|e| {
                e.contains("flag_hit") || e.contains("env_hit") || e.contains("opaque wrapper")
            }),
            "`{cmd}` reason must carry flag_hit/env_hit/opaque marker: {err:?}"
        );
    }
}

/// 良性对照：日常形态零误伤（出厂姿态全放行）。
#[test]
fn factory_posture_benign_forms_stay_allowed() {
    let auditor = factory_auditor();
    for (i, cmd) in [
        "git status",
        "git push origin main",
        "nohup git status",
        "env FOO=1 git push origin main",
        "GIT_DIR=/repo git status",
        "env -u FOO -i git push origin main",
        "nice cargo build",
        "watch git status",
        "echo \"--force\"",
        "echo $(date)",
        "echo ok && env evil.sh",
        "call :label",
        "exec git status",
        "set x=1 && git log",
        "set GIT_PAGER=", // 赋空值 = 删除变量，无执行面注入
        "git commit -m \"fix login bug\"",
        "git stash push -m \"wip: clear imports\"", // -m 消息不是 stash 子命令
        "git stash -m \"drop everything\"",
        "npm test",
        "node -e \"console.log(1)\"",
        "cargo test",
        "cargo build && cargo test",
        "git switch -c feature",
        "git restore --staged file",
        // 语句屏障：push 参数区在 `;` 截断，后续语句的旗标不串段。
        "bash -c \"git push; echo --force\"",
        "bash -c \"git status; echo clean -fd\"",
    ]
    .iter()
    .enumerate()
    {
        let (allowed, err, _) = auditor.request_permission(&exec_request(&format!("fb{i}"), cmd));
        assert!(allowed, "benign `{cmd}` must stay auto-allowed: {err:?}");
    }
}

/// ask 规则对包装器内层载荷照常生效（解释器载荷扫描先于 allow 遍），
/// 且记忆臂同源。出厂 `rm`/`format` ask 规则此前对 `env rm -rf`、
/// `bash -c "format D:"` 形态存在静默放行缺口。
#[test]
fn factory_posture_ask_rules_gate_wrapped_payloads() {
    let auditor = factory_auditor();
    let cases = [
        ("env rm -rf ./build", "rule matched"),
        ("nice rm -rf /", "rule matched"),
        ("bash -c \"rm -rf /\"", "interpreter payload matched rule"),
        ("bash -c \"format D:\"", "interpreter payload matched rule"),
    ];
    for (i, (cmd, marker)) in cases.iter().enumerate() {
        let (allowed, err, _) = auditor.request_permission(&exec_request(&format!("fa{i}"), cmd));
        assert!(!allowed, "`{cmd}` must hit ask rules under factory posture");
        assert!(
            err.as_ref().is_some_and(|e| e.contains(marker)),
            "`{cmd}` reason must mention `{marker}`: {err:?}"
        );
    }
}

/// M1 策略残余（刻意保持放行，非回归）：rm/taskkill/docker 家族的普通
/// 破坏形态不在出厂规则表也不在出口校验词表——全家族设防的审批疲劳
/// 代价是策略项，待拍板。本测试把「现状」钉成显式契约，防止后续改动
/// 在无意识中翻转（翻转须同步更新此处与交付报告）。
#[test]
fn m1_residuals_stay_allowed_by_design() {
    let auditor = factory_auditor();
    for (i, cmd) in [
        "taskkill /F /IM x.exe",
        "docker rm -f c1",
        "docker system prune -f",
    ]
    .iter()
    .enumerate()
    {
        let (allowed, err, _) = auditor.request_permission(&exec_request(&format!("m1r{i}"), cmd));
        assert!(
            allowed,
            "`{cmd}` is the documented M1 residual (策略项待拍板), got: {err:?}"
        );
    }
}

/// BUG-20261223-036：拼接融合族绕过出厂 ask 规则。`r$(x)m -rf .`/
/// `${x:-rm} -rf .` 等形态的静态文本不含 `rm` → ask 规则（内容前缀
/// 匹配）打不中 → 落无规则 allow 出口（exec_unknown_policy=allow）→
/// 修复前静默放行，真 shell 展开后执行 `rm`（融合语义全形态 sh 实机
/// 实证）。出口动态展开臂必须与字面 `rm -rf .` 同待遇降级人工卡。
#[test]
fn factory_posture_splice_fusion_forms_require_approval() {
    let auditor = factory_auditor();
    // 基线：字面形态命中 ask 规则。
    let (allowed, err, _) = auditor.request_permission(&exec_request("sp0", "rm -rf ."));
    assert!(!allowed);
    assert!(
        err.as_ref().is_some_and(|e| e.contains("rule matched")),
        "基线必须走 ask 规则命中路径: {err:?}"
    );
    // 拼接融合族：全部降级人工卡，reason 带 dyn_expansion_hit 标记。
    let cases = [
        "r$(x)m -rf .",       // $() 融合
        "r`x`m -rf .",        // 反引号融合
        "r${zzz}m -rf .",     // ${} 未设变量融合
        "${x:-rm} -rf .",     // 算子缺省词落命令词位
        "$*rm -rf .",         // 特殊参数融合
        "$1rm -rf .",         // 位置参数融合
        "rm -$(x)rf .",       // 旗标位融合
        "zzz=rm; $zzz -rf .", // 顺序赋值+引用
        "$(echo rm) -rf .",   // 命令词位替换体
    ];
    for (i, cmd) in cases.iter().enumerate() {
        let (allowed, err, _) =
            auditor.request_permission(&exec_request(&format!("sp{}", i + 1), cmd));
        assert!(!allowed, "拼接形态 `{cmd}` 必须降级人工卡: {err:?}");
        assert!(
            err.as_ref()
                .is_some_and(|e| e.contains("dyn_expansion_hit")),
            "`{cmd}` reason 必须带 dyn_expansion_hit 标记: {err:?}"
        );
    }
    // 零误伤对照：独立论元展开体在出厂姿态照常放行（出口不收论元位）。
    for (i, cmd) in [
        "echo $(date)",
        "cat $(ls -t | head -1)",
        "echo ${PATH} && ls",
    ]
    .iter()
    .enumerate()
    {
        let (allowed, err, _) =
            auditor.request_permission(&exec_request(&format!("spb{}", i), cmd));
        assert!(allowed, "论元展开体 `{cmd}` 不在出口设防面: {err:?}");
    }
}

// ---- 审批记忆臂（request_permission_tracked）：载荷二次校验 ----------------

fn bash_memory_rules_hot(
    dir: &tempfile::TempDir,
) -> Arc<nemesis_config::HotReloader<Vec<crate::approval_rules::ApprovalRule>>> {
    let path = dir.path().join("approval_rules.json");
    crate::approval_rules::save_rules(
        &path,
        &[crate::approval_rules::ApprovalRule {
            op: "process_exec".to_string(),
            pattern: "bash *".to_string(),
            action: "allow".to_string(),
            created_at: "t".to_string(),
            scope: None,
        }],
    )
    .unwrap();
    Arc::new(nemesis_config::HotReloader::new(
        path,
        crate::approval_rules::load_rules,
    ))
}

/// 记忆臂四闸：`bash *` 记忆规则不得罩住内层载荷命中 ask 规则或危险
/// 结构的形态（此前 `bash -c "rm -rf ./build"` 被 `bash *` auto-allow
/// 静默放行）；无载荷/良性载荷照常 auto_by_rule。
#[test]
fn memory_arm_payload_recheck_blocks_ask_matched_payload() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "ask".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    auditor.set_rules(
        OperationType::ProcessExec,
        vec![rule("rm -rf *", "ask"), rule("format *", "ask")],
    );
    let dir = tempfile::tempdir().unwrap();
    auditor.set_approval_rules(bash_memory_rules_hot(&dir));

    // 载荷命中 ask 规则 → 记忆规则被 payload 闸阻断 → 人工卡。
    let (allowed, err, request_id) = auditor
        .request_permission_tracked(&exec_request("ma0", "bash -c \"rm -rf ./build\""), None);
    assert!(
        !allowed,
        "payload matching ask rule must block memory auto-allow"
    );
    assert!(
        err.as_ref()
            .is_some_and(|e| e.contains("approval required")),
        "payload 阻断后必须落人工卡: {err:?}"
    );
    assert!(request_id.is_none(), "阻断路径不得伪造 approval_ref");

    // 同款：format 在规则表内 → bash 包装也要拦（词表外形态另行 M1）。
    let (allowed, _, _) =
        auditor.request_permission_tracked(&exec_request("ma1", "bash -c \"format D:\""), None);
    assert!(!allowed, "`format *` ask rule must gate wrapped payload");

    // 良性载荷 / 无载荷 → 记忆规则照常自动放行（UX 不回归）。
    for (i, cmd) in ["bash -c \"echo hi\"", "bash --version"].iter().enumerate() {
        let (allowed, err, _) =
            auditor.request_permission_tracked(&exec_request(&format!("mb{i}"), cmd), None);
        assert!(
            allowed,
            "benign `{cmd}` must auto-allow via memory rule: {err:?}"
        );
    }

    // 载荷含敏感 flag → flag 闸阻断（与规则命中同构，已有 l01_f3 覆盖
    // 裸命令形态；此处钉包装形态）。
    let (allowed, err, _) = auditor
        .request_permission_tracked(&exec_request("mc0", "bash -c \"git push --force\""), None);
    assert!(
        !allowed,
        "sensitive flag in payload must block memory auto-allow: {err:?}"
    );
}

// ---- 不透明包装器闸 -------------------------------------------------------

/// `env -S` 等选项不可解析形态：内层命令静态不可见 → 一律人工卡，不落
/// allow 规则、不走 unknown=allow 静默放行。
#[test]
fn opaque_wrapper_requires_approval_regardless_of_rules() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    auditor.set_rules(OperationType::ProcessExec, vec![rule("git *", "allow")]);
    auditor.set_exec_unknown_policy("allow");

    let (allowed, err, _) =
        auditor.request_permission(&exec_request("ow0", "env -S \"git push --force\""));
    assert!(!allowed, "opaque wrapper must require approval");
    assert!(
        err.as_ref().is_some_and(|e| e.contains("opaque wrapper")),
        "reason must mark the opaque-wrapper path: {err:?}"
    );
}

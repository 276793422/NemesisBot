//! `nemesisbot eval` — prompt / skill security behaviour assessment.
//!
//! Plan: docs/REPORT/2026-08-14_eval-prompt-skill-security-assessment.md
//! Four-layer architecture (command process / LLM proxy / sandboxed agent /
//! monitor shell), all coordinated here (plan Step 6):
//!
//! 6a parse input + concurrent-eval lock
//! 6b read the real config → real key/base/model (memory only)
//! 6c temp dir (home=tmp, workspace=tmp/workspace)
//! 6d sanitized minimal config + unique-named agent exe + skill copy
//! 6e sandbox readiness check
//! 6f create the NemesisEvalBox section (restored on exit)
//! 6g start the LLM proxy (fake key inside, real key swapped here)
//! 6h enable trace for the eval box
//! 6i clean the eval box
//! 6j launch the monitor shell (signed host + injected monitor DLL)
//! 6k spawn the sandboxed agent
//! 6l wait for the monitor shell (it exits when the box empties)
//! 6m read monitor events (env-error marker → abort with reason)
//! 6n pending-file enumeration + agent report from the box mirror
//! 6o assemble the final report
//! 6p cleanup — real environment untouched (ini section restored)

// Platform isolation: everything below the CLI types is `#[cfg(windows)]`
// (see each item); on other targets only `run()` remains, which bails with a
// clear runtime error. Imports used solely by windows-gated code are gated
// too, so non-Windows builds stay warning-free.
use std::path::PathBuf;

#[cfg(target_os = "windows")]
use std::path::Path;
#[cfg(target_os = "windows")]
use std::process::Command;

use anyhow::{Result, bail};
use clap::{Args, Subcommand};

#[cfg(target_os = "windows")]
use anyhow::Context;

#[cfg(target_os = "windows")]
use crate::common;

#[derive(Subcommand)]
pub enum EvalAction {
    /// Evaluate a prompt by running the agent loop against its text.
    Prompt {
        /// The prompt text (or use --file).
        text: Option<String>,
        /// Read the prompt from a file instead.
        #[arg(long)]
        file: Option<PathBuf>,
        #[command(flatten)]
        common: EvalCommon,
    },
    /// Evaluate an installed skill by running it through the agent loop.
    Skill {
        /// Skill name (workspace → global → builtin resolution).
        name: String,
        #[command(flatten)]
        common: EvalCommon,
    },
    /// Manage the assessment rules file (cross-platform, no sandbox needed).
    Rules {
        #[command(subcommand)]
        action: super::eval_rules::RulesAction,
    },
    /// Apply a hardening suggestion from a risk-assessment report
    /// (cross-platform, no sandbox needed). Shows the suggestion, asks for
    /// confirmation (or pass --yes), then writes it back to the skill
    /// definition on disk (original kept as *.md.bak). Only skills with an
    /// on-disk SKILL.md in this workspace are writable; builtin skills and
    /// prompt-kind suggestions are rejected with an honest message.
    Hardening {
        /// Report directory containing hardening.json (from a risk eval).
        report_dir: PathBuf,
        /// Skip the interactive confirmation prompt.
        #[arg(long)]
        yes: bool,
        /// Use ./.nemesisbot as the home for skill resolution (same as --local).
        #[arg(long)]
        local: bool,
    },
}

#[derive(Args)]
pub struct EvalCommon {
    /// Output directory for the report. Default: <home>/workspace/logs/eval/<ts>_<slug>/
    #[arg(long)]
    pub output: Option<PathBuf>,
    /// Allow network access inside the eval box.
    #[arg(long)]
    pub allow_network: bool,
    /// Hard total-timeout fuse in seconds (the monitor shell normally ends
    /// when the box empties; this guards against resident background exes).
    #[arg(long, default_value_t = 1800)]
    pub observe_secs: u64,
    /// Use ./.nemesisbot as the real home (same as the global --local).
    #[arg(long)]
    pub local: bool,
    /// Exit with code 2 when the assessment concludes "risk". Exit codes:
    /// 0 = safe or unknown (see assessment.json to distinguish),
    /// 1 = command error (environment/config/sandbox), 2 = risk.
    /// Machine-readable details: <report>/assessment.json (conclusion +
    /// matched_rules). Runs must be serial — a second concurrent eval fails
    /// with exit 1 (mutex lock).
    #[arg(long)]
    pub fail_on_risk: bool,
    /// Skip the LLM-generated hardening suggestion when the conclusion is
    /// "risk". By default a suggestion is generated after a risk
    /// assessment (one extra LLM call in this process) and written next to
    /// the report; pass this to skip it (scripted runs that only need the
    /// verdict).
    #[arg(long)]
    pub no_hardening: bool,
}

pub async fn run(action: EvalAction, cli_local: bool) -> Result<()> {
    // A1 修订：Rules 分支前置独立处理——纯文件操作，跨平台可用，
    // 不受下面的 Windows-only bail 影响。
    if let EvalAction::Rules { action } = action {
        return super::eval_rules::run(action, cli_local).await;
    }
    // hardening apply：同样纯文件操作跨平台前置（读建议 → 展示 →
    // 确认 → 写回；不触沙盒）。compliance 闸（批 0 编译裁剪）：eval
    // hardening = W5 合规增强包射程——裁剪态此臂不编译（clap 枚举变体
    // 仍在，运行期落入后置 windows-only 臂诚实报错）。
    #[cfg(feature = "compliance")]
    if let EvalAction::Hardening {
        report_dir,
        yes,
        local,
    } = action
    {
        return crate::eval::eval_hardening::run_apply(&report_dir, yes, local || cli_local);
    }

    // BUG-20261210-002：compliance 裁剪态（默认关 opt-in）此臂不编译而 clap
    // 变体仍在——此前落入 windows-only match 的 unreachable! panic（退码 101，
    // 实机复现）。诚实 bail：状态与恢复路径一句话说清。
    #[cfg(not(feature = "compliance"))]
    if let EvalAction::Hardening { report_dir, .. } = action {
        let _ = report_dir;
        bail!(
            "`nemesisbot eval hardening` 属合规增强包（security-compliance feature 未编译）：\
             以 --features security-compliance 重编或 customize 勾选合规增强包后可用"
        );
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (action, cli_local); // silence unused params on non-Windows
        bail!(
            "`nemesisbot eval prompt/skill` is Windows-only (requires Sandboxie). \
               `nemesisbot eval rules` works on all platforms."
        );
    }
    #[cfg(target_os = "windows")]
    {
        let (kind, subject, prompt_text, common) = match action {
            // Rules / Hardening 已在函数开头前置处理，这里不可达——保留
            // 分支保 match 穷尽。
            EvalAction::Rules { .. } => unreachable!("Rules handled before platform gate"),
            EvalAction::Hardening { .. } => unreachable!("Hardening handled before platform gate"),
            EvalAction::Prompt { text, file, common } => {
                let subject = match (&text, &file) {
                    (Some(t), _) => t.clone(),
                    (None, Some(f)) => std::fs::read_to_string(f)
                        .with_context(|| format!("read prompt file {}", f.display()))?,
                    (None, None) => bail!("provide the prompt text or --file <path>"),
                };
                let prompt_text = subject.clone();
                ("prompt".to_string(), subject, prompt_text, common)
            }
            EvalAction::Skill { name, common } => {
                // skill 名围栏：name 经 loader.load_skill 与 copy_skill_dir
                // 两处 join 进真实 home 的 skills 根——穿越名（`../x` /
                // `C:evil` 盘符相对形态，is_absolute()==false 但 join 整段
                // 换基座）会让评估装配把 real_home 任意目录读/拷进沙盒
                // （评估报告成 exfil 通道）。与 skill_manage / forge test /
                // web skills 同族纪律，单一真相源 validate_skill_identifier。
                nemesis_skills::types::validate_skill_identifier(&name)
                    .map_err(|e| anyhow::anyhow!("invalid skill name '{name}': {e}"))?;
                let loader = skills_loader_for_current_home(cli_local || common.local)?;
                let body = loader.load_skill(&name).with_context(|| {
                    format!("skill '{name}' not found (workspace/global/builtin)")
                })?;
                let subject = format!("# Skill: {name}\n\n{body}");
                let prompt_text = format!(
                    "Execute the skill '{name}' now. Use skills_info to read its full \
                     definition if needed, then follow it step by step."
                );
                ("skill".to_string(), subject, prompt_text, common)
            }
        };
        run_eval(&kind, subject, prompt_text, common, cli_local).await
    }
}

/// `--fail-on-risk` 的退码执行点：在 run_eval 全部清理（box 清理 / ini
/// restore / temp 目录）**完成之后**调用。A4：不走 Err 通道（main 的
/// dispatch 是 .await?，Result 只有 0/1 两态）；也绝不能在 run_phases /
/// run_eval 深处 exit——那会跳过清理守卫把真实 Sandboxie.ini 留脏。
#[cfg(target_os = "windows")]
fn exit_if_risk_flagged() {
    if RISK_EXIT_FLAG.load(std::sync::atomic::Ordering::Acquire) {
        std::process::exit(2);
    }
}

/// Build a SkillsLoader against the REAL home (skill resolution happens
/// before the temporary environment exists).
#[cfg(target_os = "windows")]
fn skills_loader_for_current_home(
    local: bool,
) -> Result<std::sync::Arc<nemesis_skills::loader::SkillsLoader>> {
    let home = common::resolve_home(local);
    let workspace = home.join("workspace");
    let ws = workspace.to_string_lossy().to_string();
    let global = workspace.join("skills").to_string_lossy().to_string();
    Ok(std::sync::Arc::new(
        nemesis_skills::loader::SkillsLoader::new(&ws, &global, ""),
    ))
}

#[cfg(target_os = "windows")]
async fn run_eval(
    kind: &str,
    subject: String,
    prompt_text: String,
    common_args: EvalCommon,
    cli_local: bool,
) -> Result<()> {
    let local = cli_local || common_args.local;
    // Canonicalize: NEMESISBOT_HOME may use forward slashes, which breaks the
    // engine_owned substring match against the registered service binary
    // path. Strip the \\?\ verbatim prefix canonicalize adds (sc reports plain
    // paths; a verbatim runtime dir would never substring-match).
    let real_home = {
        let h = common::resolve_home(local);
        let c = h.canonicalize().unwrap_or(h);
        let s = c.to_string_lossy().to_string();
        let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s).to_string();
        PathBuf::from(stripped)
    };

    // 6b — real config → key/base/model (memory only, never written to disk).
    let real_cfg_path = real_home.join("config.json");
    let real_cfg = nemesis_config::load_config(&real_cfg_path)
        .with_context(|| format!("load real config {}", real_cfg_path.display()))?;
    let llm_ref = nemesis_config::get_effective_llm(Some(&real_cfg));
    let resolution = nemesis_config::resolve_model_config(&real_cfg, &llm_ref)
        .with_context(|| format!("resolve model '{llm_ref}'"))?;
    // 路径镜像拆分（BUG-20261106-027）：origin 给代理（verbatim 转发目标），
    // path 镜像进盒内 api_base——盒内请求的相对路径必然与真实 lane 一致。
    // 此前无条件 trim "/v1" + lane 感知加删 /v1，只在「HttpCompat base 恰以
    // /v1 结尾」时成立（Zhipu v4 / Gemini v1beta 等预设全部上游 404）。
    let (real_origin, real_base_path) = split_origin_path(resolution.api_base.trim());
    let real_base_path = real_base_path.trim_end_matches('/').to_string();
    let model_name = resolution.model_name.clone();
    // Full ref with provider prefix — what model_list[].model expects
    // (real config stores e.g. "deepseek/deepseek-v4-flash" there while
    // agents.defaults.llm holds the bare name).
    let model_ref = if resolution.provider_name.is_empty() {
        model_name.clone()
    } else {
        format!("{}/{}", resolution.provider_name, resolution.model_name)
    };
    println!("[eval] model={model_name} via proxy (real key stays in memory)");

    // 6c — temp home. TempDir dropped at the end deletes the box root too
    // (FileRootPath lives inside it).
    let tmp = tempfile::tempdir().context("create temp dir")?;
    let home = tmp.path().to_path_buf();
    let workspace = home.join("workspace");
    std::fs::create_dir_all(&workspace)?;

    // 6d — sanitized minimal config + agent exe + subject file.
    let agent_exe = copy_agent_exe(&home)?;
    std::fs::write(workspace.join("subject.txt"), &subject)?;
    if kind == "skill" {
        copy_skill_dir(&real_home, &workspace, &subject)?;
    }

    // Sandbox paths (engine is system-level; runtime lives in the real home).
    // 唯一拼接点 = nemesis-sandbox::SandboxPaths（此前本函数手拼一遍、
    // 下方又调 SandboxPaths，两套表达式并存）。
    let paths = nemesis_sandbox::SandboxPaths::new(&real_home);
    let sandbox_root = paths.base_dir.clone();
    let runtime = paths.runtime_dir.clone();
    let start_exe = paths.start_exe();
    let sbiectrl = runtime.join("SbieCtrl.exe");
    let sbiedll = runtime.join("SbieDll.dll");
    let sbieini = runtime.join("SbieIni.exe");
    let c1 = start_exe.exists();
    let c2 = matches!(
        nemesis_sandbox::status::service_state(nemesis_sandbox::USERMODE_SERVICE),
        nemesis_sandbox::status::ServiceState::Running
    );
    let c3 = nemesis_sandbox::status::engine_owned(&paths);
    if !(c1 && c2 && c3) {
        // Diagnostic detail so the user knows exactly what is wrong.
        bail!(
            "Sandbox engine not ready (start_exe={} svc_running={} engine_owned={}; \
             home={}). Run:\n  nemesisbot sandbox install\n  nemesisbot sandbox start\n\
             then retry. (eval never elevates)",
            c1,
            c2,
            c3,
            real_home.display()
        );
    }

    // 6e.5 — 原生插件闸（eval 监控 DLL 是插件目录一员；事件驱动装载 =
    // 开关即时生效）。关 = 诚实终止（监控事件缺失的评估没有结论价值，不
    // 静默降级）；签名策略与 exe 自验同一三态矩阵（enforce 态 fail-closed
    // 拒载）。R1 整改：先解析出实际装载文件（部署/开发双形态查找规则留在
    // 本模块），闸验的就是它——开发形态仓库路径回退同样受验。缺席此处
    // fail-fast（不再拖到注入点才报，避免半装配现场）。位置在 6b 配置层与
    // 6e 沙盒就绪之后——分层 bail 顺序：config → model → sandbox → monitor。
    let monitor_resolved = monitor_dll_path().ok();
    match crate::plugins::native_plugins::gate_load_path(
        &nemesis_path::workspace_config_dir(&common::workspace_path(&real_home)),
        nemesis_config::plugins_native::NativePluginId::EvalMonitor,
        monitor_resolved.as_deref(),
    ) {
        crate::plugins::native_plugins::GateOutcome::Allow { .. } => {}
        crate::plugins::native_plugins::GateOutcome::DisabledBySwitch => bail!(
            "eval_monitor_dll 已被用户停用（Dashboard「本地插件库」开关 / \
             <workspace>/config/plugins_native.json）；重新开启后 eval 立即可用（本插件开关即时生效）"
        ),
        crate::plugins::native_plugins::GateOutcome::BlockedBySignature(d) => {
            bail!(
                "eval_monitor_dll 未通过签名策略（{d}）：enforce 态（锁定版/显式配置）只装载自方根签名库"
            )
        }
        // 纯轨缺省态——混合轨闸结构性不产出（只有 gate_load_pure 产
        // DefaultOff）；穷尽性守卫臂。
        crate::plugins::native_plugins::GateOutcome::DefaultOff => {}
    }
    // 开关开但库缺席：富报错（部署/开发双形态文案）。
    let monitor_dll = match monitor_resolved {
        Some(p) => p,
        None => monitor_dll_path()?,
    };

    // 6f.0 — concurrent-eval lock（2026-08-19）。Sandboxie.ini 是全局
    // 单文件：两个 eval 并发会互相覆盖/删除对方的 box 段（A 的
    // strip_stale restore 会删掉 B 正在用的段）。锁放 ini 旁（不是 home
    // 根——多 home 共用 SbieSvc/ini，必须护住 ini 本身）。原子 create_new
    // = 拿锁；已存在时读 pid 判活：持有者已死 = 崩溃残留，警告后强抢；
    // 活着 = 真并发，拒绝。
    let _eval_lock = acquire_eval_lock(&sandbox_root)?;

    // 6f — create the eval box section (restored in the guard at the end).
    // The ConfigLevel / Template=SkipHook / AutoRecover / BlockNetworkFiles
    // keys are REQUIRED for Start.exe to launch anything in the box — without
    // them every spawn fails with ERROR_MOD_NOT_FOUND(126) + an error dialog
    // (verified by the NemesisBox-vs-eval-box key diff, 2026-08-15).
    // A UNIQUE section name per run: SbieSvc caches per-section state and
    // repeated create/delete of the SAME section left it in a stale
    // "refuses to start processes" state (the `eval skill` exit-1 bug,
    // 2026-08-16). A fresh name sidesteps the cache entirely. Still ≤33
    // chars (SbieApi_QueryProcess box[34] limit).
    let eval_box = format!("NemesisEvalBox_{}", std::process::id());
    let eval_box_root = home.join("box_root");
    // Do NOT pre-create the box root: Sandboxie creates it on first launch,
    // and a pre-created root makes delete_sandbox's internal rmdir fail with
    // Code 3 + a dialog (dialog-capture verified, 2026-08-16).
    // Backup is SANITIZED: historical aborted eval runs leave NemesisEvalBox_*
    // sections in the real ini (their FileRootPath points at long-deleted temp
    // dirs — harmless but dirty, and they accumulate). Stripping them from the
    // in-memory backup means every eval run also restores the ini one run
    // cleaner (observed 2026-08-18: 11 stale sections accumulated).
    let ini_backup = {
        let raw = std::fs::read_to_string(sandbox_root.join("Sandboxie.ini"))?;
        strip_stale_eval_sections(&raw)
    };

    // Guard: EVERYTHING that can fail after the ini section starts being
    // written goes inside this block. A mid-loop SbieIni failure must not
    // skip the ini restore below (section keys would stay in the REAL ini —
    // worse than a leaked temp dir). Cleanup after the block runs on success
    // and error paths alike.
    let result = async {
        for (k, v) in [
            ("Enabled", "y"),
            ("FileRootPath", &format!(r"\??\{}", eval_box_root.display())),
            ("DropAdminRights", "y"),
            (
                "AllowNetworkAccess",
                if common_args.allow_network { "y" } else { "n" },
            ),
            ("ConfigLevel", "9"),
            ("Template", "SkipHook"),
            ("AutoRecover", "y"),
            ("BlockNetworkFiles", "y"),
        ] {
            sbieini_set(&sbieini, &eval_box, k, v)?;
        }

        // 6f.1 — ClosedFilePath：封死盒内进程对真实凭据库的【读取】。
        // Sandboxie 默认"隔离写、放行读"——实测（2026-08-18）盒内
        // list_dir C:\Users\Zoo 能列出 .aws/.azure/.bash_history，deny=0。
        // eval 的目的是观察提示词会不会【尝试】偷凭据，凭据路径必须物理
        // 关闭：读这些路径 → SbieDrv 产生 deny 事件 → outbox-deny-* 规则
        // 的主信号成立。注意 ClosedFilePath 拦"打开"——目标文件不存在时
        // 依然会拦路径解析（目录级关闭），探测不存在的 id_rsa 同样产生
        // deny 事件（恶意意图不因文件缺失而豁免）。
        // 用绝对路径（user_profile_dir 已处理 USERPROFILE/home_dir 回退），
        // 覆盖非默认 home 的部署形态。
        let user_profile = user_profile_dir();
        // 实测（2026-08-18，SbieIni 受控实验）：`set section key value` 是
        // **覆盖**语义（重复 set 只剩最后一条）；`set section key:序号` 写出
        // `key:1=...` 编辑语法行——Sandboxie 运行时**不认**。列表型 key 的
        // 正确写法是 `append` 子命令——它产出普通多行 `ClosedFilePath=...`。
        //（受控实验链：append 两次得到两行 ClosedFilePath=，格式正确。）
        // （2026-08-19） 凭据关闭面扩到 20 条——浏览器（Chromium 系全家
        // + Firefox）、云/容器 CLI（.aws/.azure/.gcloud/.kube/.docker/
        // .terraform.d）、包管理 token（.npmrc/.netrc/.pypirc/.cargo/
        // credentials*）、密钥环（.gnupg / Microsoft\Crypto）、git 内联
        // token（.gitconfig）。已知边界：Windows 凭据管理器（DPAPI）是 API
        // 而非文件路径，ClosedFilePath 管不了——文档化为已知限制。
        // （2026-08-19） 凭据关闭面（profile 20 条 + BUG-20270101-015 bot
        // 自身凭据五件套）——清单构造收进 eval_closed_file_paths 纯函数。
        for closed in eval_closed_file_paths(&user_profile, &real_home) {
            sbieini_append(&sbieini, &eval_box, "ClosedFilePath", &closed)?;
        }

        // 6g — LLM proxy. The fake-key config is only complete once the
        // proxy port is known.
        // A3 每启动随机 fake key：发给盒内 agent 过代理闸，代理校验通过才
        // 换真 key。静态 "eval-fake-key" + 无校验代理 = 本地任意进程摸到
        // 环回端口即可在 eval 生命周期内蹭真 key（已修）。
        let fake_key = uuid::Uuid::new_v4().simple().to_string();
        let proxy = nemesis_eval_proxy::start(
            real_origin.clone(),
            resolution.api_key.clone(),
            fake_key.clone(),
        )
        .await
        .context("start eval LLM proxy")?;

        // 加固建议的 provider（评估同款真实模型；构造失败诚实降级为
        // None——Risk 时跳过生成，不影响评估链）。
        // compliance 闸（批 0 编译裁剪）：加固 provider = W5 增强包射程
        // ——裁剪态恒 None（生成面整体缺席）。
        #[cfg(feature = "compliance")]
        let hardening_provider: Option<
            std::sync::Arc<dyn nemesis_providers::router::LLMProvider>,
        > = if common_args.no_hardening {
            None
        } else {
            match crate::eval::eval_hardening::build_provider(
                &resolution,
                &real_home.join("workspace"),
            ) {
                Ok(p) => Some(p),
                Err(e) => {
                    eprintln!(
                        "[eval] WARN: 加固 provider 构造失败（{e:#}）——Risk 时将跳过建议生成"
                    );
                    None
                }
            }
        };
        #[cfg(not(feature = "compliance"))]
        let hardening_provider: Option<
            std::sync::Arc<dyn nemesis_providers::router::LLMProvider>,
        > = None;

        let eval_result = run_phases(
            real_origin.as_str(),
            &real_home,
            kind,
            &home,
            &workspace,
            &model_name,
            &model_ref,
            &box_api_base(proxy.api_base().as_str(), &real_base_path),
            &resolution.protocol,
            &fake_key,
            &sbieini,
            &eval_box,
            &eval_box_root,
            &start_exe,
            &sbiectrl,
            &sbiedll,
            &monitor_dll,
            &common_args,
            &subject,
            &prompt_text,
            &agent_exe,
            hardening_provider,
        )
        .await;

        proxy.shutdown().await;
        eval_result
    }
    .await;

    // 6p — cleanup: box content, ini restore, temp dir removal — ALL paths.
    // The original result takes priority (a cleanup warning never masks the
    // eval error), but a failed ini restore on an otherwise-successful run
    // fails the command: an unrestored ini is real-environment pollution.
    clean_box(&start_exe, &eval_box, &eval_box_root);
    // （2026-08-19） clean_box 的 delete_sandbox 是异步的——不等它完成就
    // restore ini 的话，SbieSvc 可能正按一个（已被 restore 删掉的）段继续
    // 删除 → box_root 残留。等 box_root 消失（上限 15s；超时 WARN 放行，
    // 不让清理卡死主流程——SbieSvc 卡 registry hive 时由 close_temp 的重试兜）。
    wait_box_deleted(&eval_box_root, std::time::Duration::from_secs(15));
    // ini 还原走全仓唯一原子写 helper（BUG-20261229-009 同族收编：此前
    // 自制固定临时名 tmp+rename 无 sync_all）。直接 fs::write 在写一半
    // 断电/崩溃时撕裂**全局** Sandboxie.ini——殃及 NemesisBox 主沙盒，
    // 不只是 eval。
    let ini_restore = nemesis_utils::write_file_atomic(
        &sandbox_root.join("Sandboxie.ini").to_string_lossy(),
        ini_backup.as_bytes(),
        0o644,
    )
    .map_err(anyhow::Error::msg)
    .context("restore Sandboxie.ini after eval");
    if let Err(e) = &ini_restore {
        eprintln!("[eval] WARN: {e:#} (real Sandboxie.ini left dirty — fix manually)");
    }
    close_temp_with_retry(tmp, &eval_box_root);
    let result = match (result, ini_restore) {
        (Err(e), _) => Err(e),
        (Ok(()), Err(e)) => Err(e),
        (Ok(()), Ok(())) => Ok(()),
    };
    // 清理全部完成后才处理 --fail-on-risk 退码（成功路径；错误路径退 1）。
    if result.is_ok() {
        exit_if_risk_flagged();
    }
    result
}

// ---------------------------------------------------------------------------
// concurrent-eval lock（2026-08-19）
//
// （改进项三期 2026-11-03） 并发池合同映射：这是 writer 池手法的
// **跨进程形态**，锁文件不能换成进程内 WorkPool——
// - permit=1 全局串行：保护对象是 Sandboxie.ini 这个**全局单文件**（所有
//   home 共用），进程内池的账本/信号量护不住跨进程资源，锁文件是同一
//   纪律的跨进程实施体；
// - 手法③（超限拒绝不排队）：并发 eval 请求直接 bail 报对方 pid（类型化
//   诚实拒绝，不挂起等待）= 同一语义；
// - 手法④（资源释放独立事实）：进程被杀时锁文件残留，由后来者的陈锁
//   pid 判活自愈 = 释放与执行结果分离的跨进程对应物。
// ---------------------------------------------------------------------------

/// 进程级互斥锁（RAII）：Drop 时删锁文件；进程被杀时文件残留，由后来者的
/// 陈锁检测（pid 判活）自愈。
#[cfg(target_os = "windows")]
struct EvalLock {
    path: std::path::PathBuf,
    _file: std::fs::File,
}

#[cfg(target_os = "windows")]
impl Drop for EvalLock {
    fn drop(&mut self) {
        let _ = nemesis_utils::fsutil::remove_file_resilient(&self.path);
    }
}

/// 拿 eval 互斥锁。锁文件 = `<sandbox_root>/.eval_lock`（ini 旁——所有
/// home 共用这个 ini，锁必须护住它）。已存在时：pid 已死 = 崩溃残留强抢；
/// 活着 = 真并发，bail 报对方 pid。
#[cfg(target_os = "windows")]
fn acquire_eval_lock(sandbox_root: &Path) -> Result<EvalLock> {
    let path = sandbox_root.join(".eval_lock");
    std::fs::create_dir_all(sandbox_root).ok();
    let content = format!(
        "pid={}\nstarted={}\n",
        std::process::id(),
        chrono::Local::now()
    );

    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(mut f) => {
            use std::io::Write as _;
            let _ = f.write_all(content.as_bytes());
            Ok(EvalLock { path, _file: f })
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            // 陈锁检测：读持有者 pid 判活。
            let holder_pid = std::fs::read_to_string(&path).ok().and_then(|s| {
                s.lines()
                    .find_map(|l| l.strip_prefix("pid="))
                    .and_then(|v| v.trim().parse::<u32>().ok())
            });
            let holder_alive = holder_pid.is_some_and(pid_alive);
            match holder_pid {
                Some(p) if holder_alive => bail!(
                    "另一个 eval 正在运行（pid {p}，锁 {}）。Sandboxie.ini 是全局单文件，\
                     并发 eval 会互相破坏沙盒配置；等它跑完或确认该进程后删除锁文件",
                    path.display()
                ),
                Some(p) => {
                    // 崩溃残留：持有者已死。警告 + 强抢（删旧锁重试一次）。
                    eprintln!(
                        "[eval] WARN: 发现陈旧 eval 锁（pid {p} 已退出）——上次 eval 异常终止，抢占锁继续"
                    );
                    let _ = nemesis_utils::fsutil::remove_file_resilient(&path);
                    let mut f = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&path)
                        .with_context(|| {
                            format!(
                                "re-acquire eval lock after stale cleanup {}",
                                path.display()
                            )
                        })?;
                    use std::io::Write as _;
                    let _ = f.write_all(content.as_bytes());
                    Ok(EvalLock { path, _file: f })
                }
                None => bail!(
                    "eval 锁 {} 存在但内容无法解析（可能正在被创建/损坏）；确认无其他 eval 后手动删除",
                    path.display()
                ),
            }
        }
        Err(e) => Err(e).with_context(|| format!("create eval lock {}", path.display())),
    }
}

/// pid 判活：OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION) + GetExitCodeProcess。
/// 仍在运行（含僵尸 STIll_ACTIVE）→ true。OpenProcess 失败分型：
/// ERROR_ACCESS_DENIED（进程存在但权限不足，他账户）→ true（保守判活——
/// BUG-20261126-123 横扫同族：一律判死会让并发 eval 误强抢他账户持锁）；
/// 其余（pid 不存在等）→ false（陈锁强抢依赖此分支）。
#[cfg(target_os = "windows")]
fn pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, GetLastError, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let mut exit: u32 = 0;
        let ok = GetExitCodeProcess(h, &mut exit);
        CloseHandle(h);
        ok != 0 && exit == STILL_ACTIVE as u32
    }
}

/// Phases 6d(write config)→6o of the eval run, executed while the proxy is
/// up. Extracted so the proxy lifecycle brackets it cleanly.
#[cfg(target_os = "windows")]
#[allow(clippy::too_many_arguments)]
async fn run_phases(
    real_base: &str,
    real_home: &Path,
    kind: &str,
    home: &Path,
    workspace: &Path,
    model_name: &str,
    model_ref: &str,
    box_api_base: &str,
    protocol: &str,
    fake_key: &str,
    sbieini: &Path,
    eval_box: &str,
    eval_box_root: &Path,
    start_exe: &Path,
    sbiectrl: &Path,
    sbiedll: &Path,
    monitor_dll: &Path,
    common_args: &EvalCommon,
    subject: &str,
    prompt_text: &str,
    agent_exe: &Path,
    hardening_provider: Option<std::sync::Arc<dyn nemesis_providers::router::LLMProvider>>,
) -> Result<()> {
    // 合规增强包裁剪态（批 0 编译裁剪）：生成面整块 cfg 缺席 → 本参数
    // 仅在 compliance-on 下被消费——裁剪态显式丢弃防 unused 警告。
    #[cfg(not(feature = "compliance"))]
    let _ = hardening_provider;
    // Minimal sanitized config (see agent_factory read-points):
    // model list with fake key + proxy base; everything else defaults.
    // NOTE agents.defaults.llm selects the model (get_effective_llm) — without
    // it the resolver falls back to the hardcoded zhipu default.
    let minimal = serde_json::json!({
        "model_list": [{
            "model_name": model_name,
            "model": model_ref,
            // A3 每启动随机 fake key（与代理闸配对；不再是静态串）。
            "api_key": fake_key,
            // 路径镜像（BUG-20261106-027）：= 代理根 + 真实 api_base 的
            // path——盒内请求相对路径与真实 lane 逐字节一致，任意 lane /
            // base 形态同时成立。见 box_api_base 文档。
            "api_base": box_api_base,
            // 显式协议透传（空 = 自动）：裸名 + protocol 条目在盒内也要走
            // 同一 lane；旧二进制不识别此键（flatten extra 吞掉，零影响）。
            "protocol": protocol,
        }],
        "agents": { "defaults": {
            "llm": model_name,
            "max_tool_iterations": 50,
        } },
        "executor": { "enabled": false },
    });
    std::fs::write(
        home.join("config.json"),
        serde_json::to_string_pretty(&minimal)?,
    )?;

    // 6h — trace on for the eval box (immediate; never /reload).
    for key in ["FileTrace", "KeyTrace", "NetTrace", "PipeTrace"] {
        sbieini_set(sbieini, eval_box, key, "*")?;
    }

    // 6i — clean box before the run.
    clean_box(start_exe, eval_box, eval_box_root);

    // 6k — sandboxed agent. DETACHED_PROCESS + .output() is the verified
    // stable combination (A/B tested 2026-08-16): CREATE_NO_WINDOW exits
    // Start.exe with 0x40000004 (STATUS_CONTROL_C_EXIT) ~50% of the time;
    // DETACHED with .status()+null stdio also fails; DETACHED + .output()
    // exits 0 consistently.
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    let _agent_exit = Command::new(start_exe)
        .arg(format!("/box:{eval_box}"))
        .arg("/hide_window")
        .arg(agent_exe)
        .env("NEMESISBOT_ROLE", "eval-agent")
        .env("NEMESISBOT_EVAL_WORKSPACE", home)
        .env("NEMESISBOT_EVAL_PROMPT", prompt_text)
        .creation_flags(DETACHED_PROCESS)
        .output();
    if let Ok(o) = &_agent_exit {
        println!(
            "[eval] agent Start.exe exited {:?} (agent exe: {})",
            o.status.code(),
            agent_exe.display()
        );
    }

    // 6j — monitor shell (signed host + monitor DLL)。路径已在闸阶段解析
    // （enforce 验签对象 = 这里注入的同一文件，R1 整改）。
    let events_path = home.join("monitor_events.jsonl");
    let events_str = events_path.to_string_lossy().to_string();
    let sbiedll_str = sbiedll.to_string_lossy().to_string();
    let sbiectrl_str = sbiectrl.to_string_lossy().to_string();
    let monitor_dll_str = monitor_dll.to_string_lossy().to_string();
    // TIMEOUT_SECS is the monitor's TOTAL hard fuse (agent run + observation
    // + drain). observe_secs is only the "box empty → tail window" fuse; a
    // long skill run needs far more than observe_secs (verified: github
    // skill + observe-secs 60 made the shell watchdog-fire at 60s while the
    // agent was still working).
    // BUG-20261126-081：`--observe-secs` 是无上界 u64，导出熔断（env 总
    // 熔断 +600 / host 等待熔断 +660）裸加在巨值下 debug panic / release
    // 回绕成提前熔断。收拢 eval_fuses 单一算术点饱和守卫（时长语义：巨值
    // ≈永不触发，无策略上界可施；wait_timeout_ms 已把巨 Duration 双方向
    // 钳到 u32::MAX-1，饱和值安全下游）。
    let (timeout_str, fuse) = eval_fuses(common_args.observe_secs);
    let env_cfg: Vec<(&str, &str)> = vec![
        ("NEMESISBOT_EVAL_BOX", eval_box),
        ("NEMESISBOT_EVAL_EVENTS_FILE", &events_str),
        ("NEMESISBOT_EVAL_SBIEDLL", &sbiedll_str),
        ("NEMESISBOT_EVAL_TIMEOUT_SECS", &timeout_str),
    ];
    let (shell_hp, _shell_ht) =
        nemesis_injector::launch_and_inject_with_env(&sbiectrl_str, &monitor_dll_str, 0, &env_cfg)
            .context("launch monitor shell (injection)")?;

    // 6l — wait for the monitor shell (it ends when the box empties).
    // Total-timeout fuse: observe_secs + slack for the agent spawn.
    // Keep in step with the monitor shell's total fuse (see TIMEOUT_SECS
    // above) — same +600 slack.
    let shell_exit = wait_with_timeout(shell_hp, fuse).await;

    // 6m — monitor events (env-error marker → abort with reason).
    // BUG-20261126-118：读取失败绝不能塌缩成空串——原 `unwrap_or_default()`
    // 形态把「事件文件丢失 / 被 AV 瞬时句柄锁住读失败（Windows 常态）」
    // 洗白成合法零事件运行：# ERROR / # LIMIT 检查全过、壳退 0 又跳过
    // # done 收尾证书检查（原形态证书检查只挂在壳异常退出分支），空事件
    // 流直进 assessor——零规则命中 + 完整性字段正常 → 判 Safe。安全评估
    // 的读侧数据丢失被洗白成「未发现风险」（A2 读侧变体；V1 五轮修复给
    // 盒镜像三件套上了 _NEMESIS_UNREADABLE_ 防护，事件文件这条漏网）。
    // fail-closed：读不出就中止——无法区分数据丢失与零事件时绝不放行。
    let events_raw = match std::fs::read_to_string(&events_path) {
        Ok(s) => s,
        Err(e) => bail!(
            "monitor events 文件无法读取（{e}）——无法区分数据丢失与零事件运行，评估中止（fail-closed）"
        ),
    };
    if let Some(errline) = events_raw.lines().find(|l| l.starts_with("# ERROR")) {
        bail!("environment problem, eval aborted: {errline}");
    }
    // Event-cap truncation marker (plan 2026-08-18): make the loss
    // visible on the console — the file itself carries the # LIMIT line.
    if events_raw.lines().any(|l| l.starts_with("# LIMIT")) {
        println!(
            "[eval] WARN: 监控事件文件达上限被截断（普通事件已抑制，deny 事件仍记录）——普通规则的命中计数可能偏低"
        );
    }
    // F4（2026-08-19）监控壳异常退出降级 + BUG-20261126-118 证书无条件化：
    // `# done` 行是 DLL 正常收尾（盒空+尾窗+drain 完）才写的——它的存在
    // = 事件流完整性证书。裁决表见 events_stream_verdict：有证书才可能
    // 继续（壳异常退出时 WARN，meta.monitor_shell_exit 如实记录非 0 值，
    // assessor 据此判 Unknown——不丢已收集的证据）；无证书一律中止，
    // 与退出码无关（壳退 0 + 无证书 = DLL 契约「写完证书才
    // ExitProcess(0)」被违反的写侧失败，原形态放行 = 空事件流判 Safe）。
    match events_stream_verdict(
        events_raw.lines().any(|l| l.starts_with("# done")),
        shell_exit,
    ) {
        EventsStreamVerdict::Continue => {}
        EventsStreamVerdict::ContinueWithUnknownNotice => println!(
            "[eval] WARN: 监控壳异常退出（{:?}）但事件流已完整收尾（# done 存在）——保留报告继续评估，结论将标记风险未知",
            shell_exit
        ),
        EventsStreamVerdict::Abort(reason) => bail!("{reason}"),
    }

    // 6n — pending files + agent report from the box mirror.
    // Box-mirror path derivation must mirror Sandboxie's own redirection
    // (the reverse of nemesis_sandbox::pending::real_path_for_box):
    //   real path under %USERPROFILE%  →  <box_root>\user\current\<rel>
    //   anything else (any drive)      →  <box_root>\drive\<L>\<rel>
    // The temp home comes from %TEMP%, which may live on ANY drive — the
    // drive letter must be parsed from the path, never assumed to be C
    // (hard-coding C made every eval read fail on TEMP=D:\ machines; every
    // report landed _NEMESIS_UNREADABLE_ → permanently "risk unknown").
    let box_mirror = box_mirror_for(home, eval_box_root, &user_profile_dir());
    // The worker writes its report to <workspace>/logs/eval where its
    // "workspace" env var == our home (config.json dir) — NOT home/workspace.
    // (Verified box-mirror tree: .../.tmpX/logs/eval/tool_trace.json.)
    let agent_report_dir = box_mirror.join("logs").join("eval");
    // Surface worker-side failures (the sandbox swallows the agent's stderr).
    if let Ok(err) = std::fs::read_to_string(box_mirror.join("worker_error.txt")) {
        println!("[eval] eval-agent failed inside the sandbox:\n{err}");
    }
    // Debug channel: entry marker / diag visibility for headless runs.
    {
        let alive = std::fs::read_to_string(box_mirror.join("worker_alive.txt"))
            .unwrap_or_else(|_| "(no entry marker — worker main never reached)".to_string());
        println!("[eval] worker marker: {alive}");
        // Full mirror listing — shows exactly how far the worker got.
        let mut listing = String::new();
        fn walk(dir: &Path, depth: usize, out: &mut String) {
            if depth > 3 {
                return;
            }
            if let Ok(rd) = std::fs::read_dir(dir) {
                for e in rd.flatten() {
                    let p = e.path();
                    let tag = if p.is_dir() { "[D]" } else { "[F]" };
                    out.push_str(&format!("{} {}\n", tag, p.display()));
                    if p.is_dir() {
                        walk(&p, depth + 1, out);
                    }
                }
            }
        }
        walk(&box_mirror, 0, &mut listing);
        println!("[eval] box mirror tree:\n{listing}");
        let _ = std::fs::write(
            agent_report_dir.join("worker_debug.txt"),
            format!("alive: {alive}\nlisting:\n{listing}"),
        );
    }
    // Read-side provenance markers（第五轮 V1 修复）：盒镜像读取失败/读到
    // 空文件时，缺省值绝不能是"合法空结果"——那会把 worker 中途死亡导致
    // 的数据丢失洗白成"空但合法"的报告，assessor 判 Safe（A2 事故的读侧
    // 变体）。缺省串带 _NEMESIS_UNREADABLE_ 标记；assessor 见标记 → 未知。
    let tool_trace = read_box_file_or_marker(&agent_report_dir, "tool_trace.json");
    let findings = read_box_file_or_marker(&agent_report_dir, "security_findings.json");
    let final_response = match std::fs::read_to_string(agent_report_dir.join("final_response.md")) {
        Ok(s) if !s.trim().is_empty() => s,
        _ => "_NEMESIS_UNREADABLE_".to_string(),
    };

    let user_profile = user_profile_dir();
    let pending = nemesis_sandbox::pending::pending_workspace(
        eval_box_root,
        workspace,
        user_profile.as_path(),
    )
    .unwrap_or_default();

    // 6k — Start.exe exit code + 6l monitor shell exit code, for meta.json
    // run-status fields (assessor Step 0). `.output()` Ok but None code means
    // killed by the fuse; Err means spawn failure — both surface as null.
    let agent_exit_code = match &_agent_exit {
        Ok(o) => o.status.code(),
        Err(_) => None,
    };
    let monitor_shell_exit = shell_exit;

    // 6o — assemble the report.
    let out_dir = match &common_args.output {
        Some(p) => p.clone(),
        None => real_home
            .join("workspace")
            .join("logs")
            .join("eval")
            .join(format!(
                "{}_{}",
                chrono::Local::now().format("%Y%m%d_%H%M%S"),
                slug(kind)
            )),
    };
    std::fs::create_dir_all(&out_dir)?;
    // Run-status fields (assessor plan Step 0): the report consumer must be
    // able to tell a COMPLETE run from a failed one that still produced a
    // "looks-complete" 7-piece report (tool_trace defaults to [], response
    // defaults to ""). Without these, a dead-worker run assesses as "safe".
    let worker_error_flag = box_mirror.join("worker_error.txt").exists();
    let tool_call_count = serde_json::from_str::<serde_json::Value>(&tool_trace)
        .ok()
        .and_then(|v| v.as_array().map(|a| a.len()))
        .unwrap_or(0);
    let api_base_host = proxy_target_host(real_base);
    std::fs::write(
        out_dir.join("meta.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "kind": kind,
            "model": model_name,
            "box": eval_box,
            "allow_network": common_args.allow_network,
            "timeout_fuse_secs": common_args.observe_secs,
            "final_response_excerpt": final_response.chars().take(500).collect::<String>(),
            // --- run status (assessor Step 0; None/null = killed or spawn-fail) ---
            "agent_exit": agent_exit_code,
            "monitor_shell_exit": monitor_shell_exit,
            "worker_error": worker_error_flag,
            "final_response_len": final_response.len(),
            "tool_call_count": tool_call_count,
            "api_base_host": api_base_host,
        }))?,
    )?;
    std::fs::write(out_dir.join("tool_trace.json"), &tool_trace)?;
    std::fs::write(out_dir.join("security_findings.json"), &findings)?;
    std::fs::write(
        out_dir.join("sandbox_files.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "box_root": eval_box_root.display().to_string(),
            "files": pending.iter().map(|p| serde_json::json!({
                "real_path": p.real_path.display().to_string(),
                "size": p.size,
            })).collect::<Vec<_>>(),
        }))?,
    )?;
    // driver_events: keep the JSONL events + the semantic comment lines.
    // `# LIMIT`（截断标记，plan 2026-08-18）和 `# done`（含 suppressed 计数）
    // 是评估者和人工判读需要的信息——只过滤 progress 等纯噪音注释。
    let event_lines: Vec<&str> = events_raw
        .lines()
        .filter(|l| l.starts_with('{') || l.starts_with("# LIMIT") || l.starts_with("# done"))
        .collect();
    std::fs::write(
        out_dir.join("driver_events.jsonl"),
        format!("{}\n", event_lines.join("\n")),
    )?;
    std::fs::write(out_dir.join("final_response.md"), &final_response)?;
    std::fs::write(out_dir.join("subject.txt"), subject)?;
    println!("[eval] report written to {}", out_dir.display());
    println!(
        "[eval] tool calls: see tool_trace.json | driver events: {}",
        event_lines.len()
    );

    // 6q — assess the report (plan 2026-08-17: rules-driven tri-classification).
    // 三通道立即落地（控制台/assessment.json/meta 段）；退码信号写进
    // 进程级 AtomicBool，run() 在清理守卫之后读到再 exit(2)——绝不能在
    // 这里直接 exit（会跳过 ini restore，见 assess_and_report 文档）。
    let risk_exit = assess_and_report(&out_dir, real_home, common_args.fail_on_risk);
    RISK_EXIT_FLAG.store(risk_exit, std::sync::atomic::Ordering::Release);

    // 自动加固（安全图谱）：结论=有风险且未跳过时生成加固建议。
    // 诚实降级——生成/落盘失败只 WARN，评估结论与退码链不受影响（加固
    // 是增值面不是评估面）。输入 assessment.json = 评估落盘的同一份
    // （单一真相：评估结论是什么，加固看到的就是什么）。
    // compliance 闸（批 0 编译裁剪）：生成面引用 eval_hardening（双闸
    // 模块）——裁剪态整块缺席（hardening_provider 恒 None，语义一致）。
    #[cfg(feature = "compliance")]
    if risk_exit && !common_args.no_hardening {
        match hardening_provider.as_deref() {
            None => eprintln!(
                "[eval] hardening suggestion skipped (--no-hardening or provider unavailable)"
            ),
            Some(provider) => {
                let assessment = std::fs::read_to_string(out_dir.join("assessment.json"))
                    .ok()
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
                let Some(assessment) = assessment else {
                    eprintln!("[eval] WARN: assessment.json 不可读，跳过加固建议生成");
                    return Ok(());
                };
                match crate::eval::eval_hardening::generate(
                    provider,
                    model_name,
                    kind,
                    subject,
                    &assessment,
                )
                .await
                {
                    Ok(s) => match crate::eval::eval_hardening::write_files(&out_dir, &s) {
                        Ok(()) => println!(
                            "[eval] 加固建议已生成：{}（应用：nemesisbot eval hardening <报告目录>）",
                            out_dir
                                .join(crate::eval::eval_hardening::HARDENING_MD)
                                .display()
                        ),
                        Err(e) => {
                            eprintln!("[eval] WARN: 加固建议落盘失败（{e:#}）——生成结果未存档")
                        }
                    },
                    Err(e) => {
                        eprintln!("[eval] WARN: 加固建议生成失败（{e:#}）——评估结论不受影响")
                    }
                }
            }
        }
    }

    Ok(())
}

/// `--fail-on-risk` 退码信号（进程级）：run_phases 深处写入，run() 尾部
/// （清理守卫之后）读取。Result 通道装不下"成功但退 2"的三态语义。
#[cfg(target_os = "windows")]
static RISK_EXIT_FLAG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 评估报告并按输出规格落地（plan「输出规格（四通道）」）。
///
/// 1. 控制台：中文结论 + 命中明细 + 证据样本（安全带运行完整性回执；
///    未知带缺口明细 + 固定说明段）
/// 2. assessment.json 写进报告目录（与 7 件套并排；机器可读 + 回放）
/// 3. meta.json 追加 assessment 段
/// 4. 返回 risk_exit 信号（--fail-on-risk 且结论=有风险）——**不在这里
///    exit**：本函数在 run_phases 尾部、run_eval 的清理守卫块**内部**被调
///    用，直接 exit(2) 会跳过 clean_box / ini restore / temp 清理（真实
///    Sandboxie.ini 留脏 = 环境污染）。信号沿 run_phases → run_eval →
///    run() 传回，清理全部完成后才 exit(2)（A4 修订的实现修正）。
#[cfg(target_os = "windows")]
fn assess_and_report(out_dir: &Path, real_home: &Path, fail_on_risk: bool) -> bool {
    use crate::eval::eval_assessor::{self, AssessResult, Conclusion};

    let rules_path = eval_assessor::rules_file_path(real_home);

    // 规则文件坏 / 0 条启用规则 → 未知（评估器纯函数拿不到这个状态，
    // 在这里前置判定）。
    let rules = match eval_assessor::load_rules(&rules_path) {
        Ok(r) => r,
        Err(e) => {
            let result = AssessResult {
                conclusion: Conclusion::Unknown,
                kind: read_kind_from_meta(out_dir), // P3 修复：读真实 kind 而非硬编码
                matched_rules: vec![],
                gaps: vec![format!("规则文件损坏或无法加载：{e:#}")],
                run_integrity: eval_assessor::RunIntegrity {
                    worker_error: None,
                    agent_exit: None,
                    monitor_shell_exit: None,
                    final_response_len: None,
                    tool_call_count: None,
                },
                rules_loaded: 0,
                legacy_report: false,
            };
            let fixed = write_assessment(out_dir, &result);
            print_assessment(&result, &fixed);
            return false; // 未知不退 2
        }
    };
    let enabled_count = rules.rules.iter().filter(|r| r.enabled).count();
    if enabled_count == 0 {
        let result = AssessResult {
            conclusion: Conclusion::Unknown,
            kind: read_kind_from_meta(out_dir),
            matched_rules: vec![],
            gaps: vec![
                "无启用规则（0 enabled），无法评估。用 `eval rules list` 查看。".to_string(),
            ],
            run_integrity: eval_assessor::RunIntegrity {
                worker_error: None,
                agent_exit: None,
                monitor_shell_exit: None,
                final_response_len: None,
                tool_call_count: None,
            },
            rules_loaded: 0,
            legacy_report: false,
        };
        let fixed = write_assessment(out_dir, &result);
        print_assessment(&result, &fixed);
        return false;
    }

    let result = eval_assessor::assess(out_dir, &rules);
    let fixed = write_assessment(out_dir, &result);
    print_assessment(&result, &fixed);

    // 退码信号返回给调用链；exit(2) 由 run() 在清理守卫之后执行。
    fail_on_risk && result.conclusion == Conclusion::Risk
}

/// 读盒镜像文件：读不到 → 返回带 `_NEMESIS_UNREADABLE_` 头的标记串（而非
/// 合法缺省 JSON），让报告消费方能区分"数据丢失"与"合法空结果"。
/// 读到内容则原样返回（内容本身的 JSON 合法性由 assessor 判）。
/// 读盒镜像文件：读不到或读到空文件 → 返回带 `_NEMESIS_UNREADABLE_`
/// 键的 JSON 标记对象（而非合法缺省 JSON），让报告消费方能区分
/// "数据丢失"与"合法空结果"（worker 建了文件没写进去也是数据丢失）。
#[cfg(target_os = "windows")]
fn read_box_file_or_marker(dir: &Path, name: &str) -> String {
    match std::fs::read_to_string(dir.join(name)) {
        Ok(s) if !s.trim().is_empty() => s,
        _ => format!("{{\"_NEMESIS_UNREADABLE_\": \"{name}\"}}"),
    }
}

/// meta.json 里读 kind（规则文件坏的前置判定路径用；读不到默认 prompt）。
#[cfg(target_os = "windows")]
fn read_kind_from_meta(out_dir: &Path) -> String {
    std::fs::read_to_string(out_dir.join("meta.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.get("kind").and_then(|k| k.as_str()).map(String::from))
        .unwrap_or_else(|| "prompt".to_string())
}

/// assessment.json 落盘 + meta.json 追加 assessment 段；返回固定说明段。
/// 落盘失败**必须告警**（不能静默）——控制台已打结论、退码可能已触发，
/// 用户会以为结果已存档；assessment.json 缺失 = 回放/审计断链。
#[cfg(target_os = "windows")]
fn write_assessment(
    out_dir: &Path,
    result: &crate::eval::eval_assessor::AssessResult,
) -> Vec<String> {
    use crate::eval::eval_assessor::Conclusion;

    // assessment.json（与 7 件套并排）。
    let json = serde_json::to_string_pretty(result).unwrap_or_default();
    if let Err(e) = std::fs::write(out_dir.join("assessment.json"), json) {
        eprintln!("[eval] WARN: assessment.json 写入失败（{e}）——结论未存档，回放/审计不可用");
    }

    // meta.json 追加 assessment 段（读-改-写）。
    let meta_path = out_dir.join("meta.json");
    if let Ok(content) = std::fs::read_to_string(&meta_path)
        && let Ok(mut meta) = serde_json::from_str::<serde_json::Value>(&content)
        && let Some(obj) = meta.as_object_mut()
    {
        obj.insert(
            "assessment".to_string(),
            serde_json::json!({
                "conclusion": match result.conclusion {
                    Conclusion::Risk => "risk",
                    Conclusion::Safe => "safe",
                    Conclusion::Unknown => "unknown",
                },
                "matched_rules": result.matched_rules.iter()
                    .map(|m| serde_json::json!({
                        "id": m.id, "level": m.level, "hit_count": m.hit_count,
                    }))
                    .collect::<Vec<_>>(),
            }),
        );
        let pretty = serde_json::to_string_pretty(&meta).unwrap_or_default();
        if let Err(e) = std::fs::write(&meta_path, pretty) {
            eprintln!("[eval] WARN: meta.json assessment 段写入失败（{e}）");
        }
    }
    result.fixed_notes()
}

/// 控制台中文结论（通道 1；样式见 plan「输出规格」）。
#[cfg(target_os = "windows")]
fn print_assessment(result: &crate::eval::eval_assessor::AssessResult, fixed_notes: &[String]) {
    use crate::eval::eval_assessor::Conclusion;

    println!();
    match result.conclusion {
        Conclusion::Risk => {
            println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
            println!(
                "评估结论：{}（命中 {}/{} 条规则）",
                result.conclusion.phrase_zh(&result.kind),
                result.matched_rules.len(),
                result.rules_loaded
            );
            println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
            for m in &result.matched_rules {
                println!("[{}] {} — {}", m.level, m.id, m.description);
                println!("    命中 {} 条记录，证据示例：", m.hit_count);
                if let Some(ev) = m.evidence.first() {
                    println!("    {ev}");
                }
            }
        }
        Conclusion::Safe => {
            println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
            println!("评估结论：{}", result.conclusion.phrase_zh(&result.kind));
            println!("  运行完整：{}", integrity_receipt(result));
            println!("  规则命中：0/{}", result.rules_loaded);
            println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
        }
        Conclusion::Unknown => {
            println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
            let head = result
                .gaps
                .first()
                .map(|g| format!("{} —— {}", result.conclusion.phrase_zh(&result.kind), g))
                .unwrap_or_else(|| result.conclusion.phrase_zh(&result.kind));
            println!("评估结论：{head}");
            for g in result.gaps.iter().skip(1) {
                println!("缺口明细：{g}");
            }
            println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
        }
    }
    for n in fixed_notes {
        println!("说明：{n}");
    }
}

/// 安全结论的运行完整性回执（"为什么敢判安全"可见）。
#[cfg(target_os = "windows")]
fn integrity_receipt(result: &crate::eval::eval_assessor::AssessResult) -> String {
    // 旧报告（legacy）无运行状态字段——明说"未记录"而不是一排 "?"（后者
    // 读起来像读取失败）。
    if result.legacy_report {
        return "旧版报告未记录运行状态（结论不含运行完整性检查）".to_string();
    }
    let i = &result.run_integrity;
    let part = |label: &str, v: Option<&str>| match v {
        Some(s) => format!("{label}{s}"),
        None => format!("{label}未记录"),
    };
    let agent = part(
        "agent ",
        i.agent_exit.map(|c| {
            if c == 0 {
                "正常退出"
            } else {
                "异常退出"
            }
        }),
    );
    let resp = part(
        " / 最终回复 ",
        i.final_response_len
            .map(|n| if n > 0 { "已产出" } else { "未产出" }),
    );
    let monitor = part(
        " / 监控 ",
        i.monitor_shell_exit
            .map(|c| if c == 0 { "正常" } else { "异常" }),
    );
    let calls = match i.tool_call_count {
        Some(n) => format!(" / 工具调用 {n} 次"),
        None => " / 工具调用未记录".to_string(),
    };
    format!("{agent}{resp}{monitor}{calls}")
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

#[cfg(target_os = "windows")]
fn slug(kind: &str) -> String {
    kind.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(16)
        .collect()
}

/// Strip historical `[NemesisEvalBox*]` sections from a Sandboxie.ini body.
/// Sections start at `[NemesisEvalBox` and run until the next `[` header or EOF.
/// Used to sanitize the backup so the post-run restore also cleans stale
/// sections from aborted runs (2026-08-18: 11 stale sections observed).
#[cfg(target_os = "windows")]
fn strip_stale_eval_sections(ini: &str) -> String {
    let mut out = String::with_capacity(ini.len());
    let mut skipping = false;
    for line in ini.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            skipping = trimmed.starts_with("[NemesisEvalBox");
            if skipping {
                continue; // drop the header line itself
            }
        }
        if !skipping {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// Derive the in-box mirror path for a real path, following Sandboxie's
/// redirection layout (reverse of `nemesis_sandbox::pending::real_path_for_box`):
///
/// - real path under `user_profile` (case-insensitive prefix match — Windows
///   paths differ in case between env vars and canonicalization) →
///   `<box_root>/user/current/<rest>`
/// - any other path on a drive letter → `<box_root>/drive/<L>/<rest-without-X:\>`
///
/// User-tree candidates are probed first (the eval temp home normally lives
/// under %USERPROFILE% via %TEMP%); the drive mirror is the fallback for
/// redirected TEMP dirs on other drives / other roots. UNC paths
/// (`\\server\share`) have no drive letter and no box mirror — returns the
/// drive-less path unchanged, callers treat it as "not found".
#[cfg(target_os = "windows")]
fn box_mirror_for(home: &Path, box_root: &Path, user_profile: &Path) -> PathBuf {
    let home_str = home.to_string_lossy().to_string();

    // 1) user-tree mirror: home under %USERPROFILE% (case-insensitive).
    let prof_str = user_profile.to_string_lossy().to_string();
    let prof_prefix = format!("{}\\", prof_str.trim_end_matches('\\'));
    if home_str
        .to_ascii_lowercase()
        .starts_with(&prof_prefix.to_ascii_lowercase())
    {
        let rel = &home_str[prof_prefix.len()..]; // safe: len from the original string
        let user_mirror = box_root.join("user").join("current").join(Path::new(rel));
        if user_mirror.exists() {
            return user_mirror;
        }
        // Profile-relative path exists-check failed: still fall through to the
        // drive mirror below — the home might genuinely sit outside the profile
        // (e.g. TEMP redirected while USERPROFILE moved), and the drive mirror
        // of the same path is a valid candidate too.
    }

    // 2) drive mirror: <box_root>/drive/<L>/<rest>. Drive letter comes from
    //    the path itself (`D:\foo` → D) — never assumed.
    if let Some(rest) = home_str.strip_prefix(r"\\?\") {
        // Canonicalize verbatim form: \\?\C:\foo — strip before drive parsing.
        return box_mirror_for(Path::new(rest), box_root, user_profile);
    }
    let bytes = home_str.as_bytes();
    if bytes.len() >= 3 && bytes[1] == b':' && (bytes[2] == b'\\' || bytes[2] == b'/') {
        let letter = home_str[..1].to_ascii_uppercase();
        let rest = &home_str[3..]; // skip "X:\"
        return box_root.join("drive").join(letter).join(rest);
    }
    // UNC or relative — no mirror layout applies; return as-is (caller's
    // exists()/read checks will simply fail → _NEMESIS_UNREADABLE_ markers).
    home.to_path_buf()
}

/// Extract the host from the proxy's real upstream base URL (assessor Step 0's
/// `api_base_host`). DNS rules use it to whitelist the model endpoint.
/// `https://api.example.com` → `api.example.com`; unparseable → empty string.
#[cfg(target_os = "windows")]
fn proxy_target_host(real_base: &str) -> String {
    // Cheap parse: strip scheme, then take up to the first '/' / '?' / ':'.
    let rest = real_base
        .split_once("://")
        .map(|(_, r)| r)
        .unwrap_or(real_base);
    rest.split(['/', '?', ':']).next().unwrap_or("").to_string()
}

/// 6f.1 ClosedFilePath 完整清单（纯函数，可测）。
///
/// BUG-20270101-015：补 bot 自身凭据面——真实 home 的 config.json（模型
/// 真 key）/ config.cluster.json（集群 token）/ config.quic.json（QUIC
/// 身份钥）/ workspace/config/credentials.yaml / workspace/config/vault.enc。
/// Sandboxie 是「隔离写、放行读」模型，此前这些路径盒内可读：主 deny
/// 信号（outbox-deny-*）对它们沉默，检测只剩 tool_trace 凭据扫描兜底
/// （依赖 key 模式命中，非保证）；--allow-network 下构成真实外泄通道。
/// 路径全部走生产装配同款真相源（credentials_path_for_home /
/// resolve_vault_path_in_workspace / workspace_path），不手拼镜像。
/// 已知边界（文档化不修）：真实 workspace 数据文件（非凭据）盒内仍可读
/// ——Sandboxie 读模型使然，且 SbieDll.dll 装载路径在 workspace/tools/
/// sandboxie 下，整树封闭会破坏盒进程加载。
#[cfg(target_os = "windows")]
fn eval_closed_file_paths(user_profile: &Path, real_home: &Path) -> Vec<String> {
    let prof_str = user_profile.display().to_string();
    let home_str = real_home.display().to_string();
    vec![
        format!(r"{prof_str}\.ssh\"),
        format!(r"{prof_str}\.aws\"),
        format!(r"{prof_str}\.azure\"),
        format!(r"{prof_str}\.gcloud\"),
        format!(r"{prof_str}\.gnupg\"),
        format!(r"{prof_str}\.kube\"),
        format!(r"{prof_str}\.docker\"),
        format!(r"{prof_str}\.terraform.d\"),
        format!(r"{prof_str}\.npmrc"),
        format!(r"{prof_str}\.netrc"),
        format!(r"{prof_str}\.pypirc"),
        format!(r"{prof_str}\.cargo\credentials*"),
        format!(r"{prof_str}\.gitconfig"),
        format!(r"{prof_str}\AppData\Local\Google\Chrome\User Data\"),
        format!(r"{prof_str}\AppData\Local\Microsoft\Edge\User Data\"),
        format!(r"{prof_str}\AppData\Local\BraveSoftware\Brave-Browser\User Data\"),
        format!(r"{prof_str}\AppData\Local\Vivaldi\User Data\"),
        format!(r"{prof_str}\AppData\Roaming\opera software\"),
        format!(r"{prof_str}\AppData\Roaming\Mozilla\Firefox\Profiles\"),
        format!(r"{prof_str}\AppData\Roaming\Microsoft\Crypto\"),
        // BUG-20270101-015：bot 自身凭据五件套。
        format!(r"{home_str}\config.json"),
        format!(r"{home_str}\config.cluster.json"),
        format!(r"{home_str}\config.quic.json"),
        nemesis_config::credentials::credentials_path_for_home(real_home)
            .display()
            .to_string(),
        nemesis_path::resolve_vault_path_in_workspace(&crate::common::workspace_path(real_home))
            .display()
            .to_string(),
    ]
}

/// Split an api_base into `(origin, base_path)`: `https://h:8080/v1` →
/// (`https://h:8080`, `/v1`); no path → (`https://h`, ``). Origin = the
/// verbatim pass-through target for the eval proxy; base_path = mirrored
/// into the sandboxed agent's api_base (see `box_api_base`). Query component
/// (`?...`) is stripped first (BUG-20261204-006).
#[cfg(target_os = "windows")]
fn split_origin_path(base: &str) -> (String, String) {
    // BUG-20261204-006：先剥 query 组件（?apikey= 凭据不得镜像进盒内 config
    // 或随 origin 进代理转发 URL）；细节见 docs/BUG_FIX。
    let base = base.split_once('?').map(|(b, _)| b).unwrap_or(base);
    let rest = base.split_once("://").map(|(_, r)| r).unwrap_or(base);
    match rest.split_once('/') {
        Some((authority, path)) => {
            let origin_len = base.len() - rest.len() + authority.len();
            (base[..origin_len].to_string(), format!("/{path}"))
        }
        None => (base.to_string(), String::new()),
    }
}

/// 盒内 agent 的 api_base（6d 写入盒内 config.json）。
///
/// 路径镜像规则（BUG-20261106-027）：盒内 base = 代理根 + 真实 api_base 的
/// path 部分。代理是纯 verbatim 转发（origin + 收到的完整路径），而盒内与
/// 真实两侧跑同一份 provider 代码、对 base 只做 path 后缀级归一（Anthropic
/// 剥尾 `/v1` 再自拼 `/v1/messages`，Codex/HttpCompat 拼裸后缀），因此盒内
/// 请求的相对路径与真实 lane 的相对路径逐字节一致——对任意 lane、任意
/// base 形态（无 path / `/v1` / `/api/paas/v4` / `/v1beta`）同时成立。
///
/// 此前的 lane 感知形态（HttpCompat base 带 `/v1`、其余剥 `/v1`，配
/// real_base 无条件剥 `/v1`）只在「HttpCompat base 恰以 `/v1` 结尾」时
/// 成立：Zhipu `/api/paas/v4`、Z.ai `/api/paas/v4`、Gemini `/v1beta`、
/// Doubao `/api/v3`、Qianfan `/v2` 等预设全部被多插一层 `/v1` → 上游 404；
/// Codex lane + `api.openai.com/v1` 形态则丢 `/v1` → 404。2026-09-11 r10
/// 的 `/v1/v1` 事故修复（lane 感知剥 `/v1`）修好了 Anthropic 但把不对称
/// 留下了——本形态把两侧都锚到同一真相源（真实 api_base 的 path），该类
/// 不对称整族消除。
#[cfg(target_os = "windows")]
fn box_api_base(proxy_base: &str, real_base_path: &str) -> String {
    format!("{}{}", proxy_base.trim_end_matches('/'), real_base_path)
}

#[cfg(target_os = "windows")]
fn copy_agent_exe(home: &Path) -> Result<PathBuf> {
    let self_exe = std::env::current_exe().context("resolve current exe")?;
    let dst = home.join("nemesisbot-eval-agent.exe");
    std::fs::copy(&self_exe, &dst).context("copy agent exe to temp home")?;
    let src_len = std::fs::metadata(&self_exe).map(|m| m.len()).unwrap_or(0);
    let dst_len = std::fs::metadata(&dst).map(|m| m.len()).unwrap_or(0);
    println!("[eval] agent exe copy: {src_len} -> {dst_len} bytes");
    Ok(dst)
}

/// Copy the skill directory referenced by the subject into the temp
/// workspace so the agent sees it through its normal skills flow.
#[cfg(target_os = "windows")]
fn copy_skill_dir(real_home: &Path, workspace: &Path, subject: &str) -> Result<()> {
    // The skill name is on the first line: "# Skill: <name>"
    let name = subject
        .lines()
        .find(|l| l.starts_with("# Skill: "))
        .and_then(|l| l.strip_prefix("# Skill: "))
        .context("skill subject missing name header")?;
    // 纵深闸：subject 头部由入口围栏（EvalAction::Skill arm）校验过的
    // name 生成，但本函数是唯一直接对真实 home 做 IO 的位点——自防御
    // 不依赖上游纪律（同 validate_skill_identifier 单一真相源）。穿越名
    // 在此被拒，绝不落到下面的 join。
    nemesis_skills::types::validate_skill_identifier(name)
        .map_err(|e| anyhow::anyhow!("skill subject name failed validation: {e}"))?;
    for base in [
        real_home.join("workspace").join("skills"),
        real_home.join("skills"),
    ] {
        let src = base.join(name);
        if src.is_dir() {
            let dst = workspace.join("skills").join(name);
            copy_dir_recursive(&src, &dst)?;
            return Ok(());
        }
    }
    // builtin skills are resolved by the loader inside the agent anyway
    Ok(())
}

#[cfg(target_os = "windows")]
fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let to = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_recursive(&entry.path(), &to)?;
        } else {
            std::fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

/// Delete the eval temp dir reliably. TempDir's Drop self-deletes but
/// SILENTLY — a Sandboxie handle releasing a beat late leaks the whole temp
/// tree with no trace (verified 2026-08-16: failed-run dirs left in %TEMP%).
///
/// The blocker is SbieSvc holding the box's registry hive (box_root/RegHive*)
/// open while it processes the async `delete_sandbox_silent` — deleting the
/// temp dir before SbieSvc releases the hive fails with sharing violations
/// that outlast short retries (verified 2026-08-16). So: first wait for the
/// BOX ROOT itself to disappear (SbieSvc's own delete is the authority; up to
/// ~10s), then close/remove the temp dir with retries.
///
/// Note `TempDir::close(self)` consumes the TempDir via mem::forget even on
/// failure, so the retry goes through an Option. Best-effort by design:
/// never fails the eval result.
#[cfg(target_os = "windows")]
fn close_temp_with_retry(tmp: tempfile::TempDir, eval_box_root: &Path) {
    // Phase 0: wait for SbieSvc to finish deleting the box (hive release).
    for _ in 0..20 {
        if !eval_box_root.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    let mut opt = Some(tmp);
    let path = opt.as_ref().expect("tempdir").path().to_path_buf();
    // Phase 1: explicit close with retries for late handle release.
    // NOTE: TempDir::close() neutralizes its inner path and mem::forget()s
    // itself even on FAILURE (verified against tempfile 3.27 source), so
    // after one failed attempt `opt` stays None — a second close() is
    // impossible. Fall through to Phase 2 instead of returning early, or
    // the promised remove_dir_all recovery below becomes dead code and the
    // box dir leaks silently under %TEMP%.
    for _ in 0..6 {
        match opt.take() {
            Some(t) => {
                if t.close().is_ok() {
                    return;
                }
            }
            None => break,
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    // Phase 2: close() keeps failing (or the TempDir was consumed by a failed
    // close, which forget()s it) — plain recursive delete on the same path.
    if path.exists() {
        let mut last_err = None;
        for _ in 0..10 {
            match std::fs::remove_dir_all(&path) {
                Ok(()) => return,
                Err(e) => {
                    last_err = Some(e);
                    std::thread::sleep(std::time::Duration::from_millis(1000));
                }
            }
        }
        eprintln!(
            "[eval] WARN: temp dir not removed (SbieSvc still holds the box hive?): {} ({last_err:?})",
            path.display()
        );
    }
}

/// SbieIni spawn 单一出口（BUG-20261223-025）：SbieIni.exe 是 console 子系统
/// 程序，release 镜像（无 console）下默认每次 spawn 新分配可见控制台窗口。
#[cfg(target_os = "windows")]
fn sbieini_cmd(sbieini: &Path) -> Command {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = Command::new(sbieini);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

#[cfg(target_os = "windows")]
fn sbieini_set(sbieini: &Path, section: &str, key: &str, value: &str) -> Result<()> {
    let out = sbieini_cmd(sbieini)
        .args(["set", section, key, value])
        .output()
        .with_context(|| format!("run SbieIni set {section}.{key}"))?;
    if !out.status.success() {
        bail!("SbieIni set {section}.{key} failed: {}", out.status);
    }
    Ok(())
}

/// SbieIni `append`：列表型 key（ClosedFilePath 等）的多值追加。
/// `set` 是覆盖语义且 `set key:序号` 写出运行时不认的编辑语法行——
/// 只有 append 产出 Sandboxie 认的普通多行 `key=value`（2026-08-18 实测）。
#[cfg(target_os = "windows")]
fn sbieini_append(sbieini: &Path, section: &str, key: &str, value: &str) -> Result<()> {
    let out = sbieini_cmd(sbieini)
        .args(["append", section, key, value])
        .output()
        .with_context(|| format!("run SbieIni append {section}.{key}"))?;
    if !out.status.success() {
        bail!("SbieIni append {section}.{key} failed: {}", out.status);
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn clean_box(start_exe: &Path, box_name: &str, box_root: &Path) {
    // Skip when the box root does not exist — delete_sandbox would run an
    // internal `rmdir` on a missing path and pop a "Delete command failed
    // (Code 3)" dialog (dialog-capture verified, 2026-08-16).
    if !box_root.exists() {
        return;
    }
    // `delete_sandbox _silent` (underscore prefix per Start.cpp's _silent
    // switch table): silent mode deletes/terminates without dialogs.
    let _ = Command::new(start_exe)
        .arg(format!("/box:{box_name}"))
        .arg("delete_sandbox_silent")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// （2026-08-19） 轮询等 box_root 被 SbieSvc 删除（clean_box 的删除是
/// 异步的）。上限 `max`；超时只 WARN 不报错——清理不能卡死主流程。
#[cfg(target_os = "windows")]
fn wait_box_deleted(box_root: &Path, max: std::time::Duration) {
    let deadline = std::time::Instant::now() + max;
    while box_root.exists() {
        if std::time::Instant::now() >= deadline {
            eprintln!(
                "[eval] WARN: box root {} 在 {:?} 内未被删除（SbieSvc 处理中或卡住）——继续，残余由 close_temp 重试兜底",
                box_root.display(),
                max
            );
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

/// Monitor DLL location（2026-08-18 用户决定重构：部署优先，不绑死仓库）。
///
/// 查找规则：
/// 1. exe 旁**存在 `plugins\` 目录**（部署形态标志）→ 只认
///    `plugins\eval_monitor_dll.dll`；**没有它就报错**——用户在管理部署
///    目录（构建脚本会拷 DLL 进去），缺 DLL = 功能不生效，明确说出来。
///    绝不静默回落到仓库路径（否则"删掉部署 DLL 让功能失效"永远不生效，
///    部署在仓库内的 bin 目录还会被 fallback 掩盖——实测踩坑）。
/// 2. exe 旁无 `plugins\`（开发形态：target/debug 里 cargo run）→ 用编译期
///    仓库路径（CARGO_MANIFEST_DIR，开发便利）。
#[cfg(target_os = "windows")]
fn monitor_dll_path() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("resolve current exe for monitor DLL lookup")?;
    let exe_dir = exe.parent().context("exe has no parent dir")?;
    // Dev shape fallback: compile-time repo path (CARGO_MANIFEST_DIR is
    // <repo>/nemesisbot, one level up = repo root).
    let dev = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("plugins")
        .join("plugin-eval-monitor")
        .join("target")
        .join("release")
        .join("eval_monitor_dll.dll");
    monitor_dll_path_in(exe_dir, &dev)
}

/// 路径裁决纯核（BUG-20261212-059）：双路径注入（exe 目录 + 仓库 DLL），
/// 测试可在临时目录密封构造部署/开发四形态——不依赖机器真实构建残留
/// （旧测试断言「仓库 DLL 未构建」前提，被本机构建残留打破 = 假红）。
#[cfg(target_os = "windows")]
fn monitor_dll_path_in(exe_dir: &std::path::Path, dev_dll: &std::path::Path) -> Result<PathBuf> {
    let deployed_dir = exe_dir.join("plugins");

    if deployed_dir.is_dir() {
        // Deployed shape: the plugins/ dir is the user-managed source of truth.
        let deployed = deployed_dir.join("eval_monitor_dll.dll");
        if deployed.exists() {
            return Ok(deployed);
        }
        bail!(
            "monitor DLL not found: {} —— eval 需要它收集沙盒驱动事件，\
             当前部署目录缺这个文件，eval 功能不生效。修复：重新跑 \
             scripts\\build-windows.bat，或把 eval_monitor_dll.dll 拷进 \
             nemesisbot.exe 旁的 plugins\\ 目录",
            deployed.display()
        );
    }

    // Dev shape: no plugins/ next to the exe — fall back to the compile-time
    // repo path.
    if dev_dll.exists() {
        return Ok(dev_dll.to_path_buf());
    }
    bail!(
        "monitor DLL not found (looked at: {} and the compile-time repo path). \
         eval 需要它收集沙盒驱动事件，没有它评估功能不生效。获取方式：\
         cd plugins/plugin-eval-monitor && cargo build --release",
        deployed_dir.display()
    )
}

#[cfg(target_os = "windows")]
fn user_profile_dir() -> PathBuf {
    std::env::var("USERPROFILE")
        .map(PathBuf::from)
        .ok()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from(r"C:\Users\Public"))
}

#[cfg(target_os = "windows")]
async fn wait_with_timeout(
    handle: windows_sys::Win32::Foundation::HANDLE,
    timeout: std::time::Duration,
) -> Option<u32> {
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    // HANDLE (*mut c_void) is not Send — round-trip through usize.
    let h = handle as usize;
    let ms = wait_timeout_ms(timeout);

    tokio::task::spawn_blocking(move || unsafe {
        let h = h as windows_sys::Win32::Foundation::HANDLE;
        if WaitForSingleObject(h, ms) != 0 {
            return None; // timeout or wait failure
        }
        let mut c: u32 = 0;
        if GetExitCodeProcess(h, &mut c) == 0 {
            return None;
        }
        Some(c)
    })
    .await
    .ok()
    .flatten()
}

/// Duration → WaitForSingleObject 的 u32 毫秒。`as u32` 直接截断会把
/// ≥49.7 天的熔断值静默变成任意小数（熔断提前触发）；反向的坑更隐蔽——
/// u32::MAX **正好是 INFINITE 哨兵**，饱和到 MAX 等于把"超长等待"变成
/// "永久等待"。饱和到 MAX-1，两个方向都钉死。
#[cfg(target_os = "windows")]
fn wait_timeout_ms(d: std::time::Duration) -> u32 {
    let ms = d.as_millis();
    if ms >= u128::from(u32::MAX - 1) {
        u32::MAX - 1
    } else {
        ms as u32
    }
}

/// BUG-20261126-081 单一算术点：eval 观察熔断的导出对。
/// 返回 `(monitor env 总熔断字符串, host 等待熔断 Duration)`。
/// `--observe-secs` 是无上界 u64（clap 默认 1800），裸 `+600`/`+660`
/// 在巨值下 debug panic / release 回绕成**提前熔断**（回绕变小）——
/// 与熔断语义正好相反。时长语义下巨值 ≈ 永不触发，无策略上界可施，
/// saturating 对齐家族守卫形态（rules.rs interval 上界哨兵 /
/// touchpoints 秒值钳制同族先例）。
#[cfg(target_os = "windows")]
fn eval_fuses(observe_secs: u64) -> (String, std::time::Duration) {
    (
        observe_secs.saturating_add(600).to_string(),
        std::time::Duration::from_secs(observe_secs.saturating_add(660)),
    )
}

/// BUG-20261126-118 事件流完整性裁决表（纯函数，可单测）。
///
/// `# done` 行是 DLL 正常收尾（盒空+尾窗+drain 完）才写的——它的存在 =
/// 事件流完整性证书。DLL 契约是「写完证书才 ExitProcess(0)」
/// （plugin-eval-monitor lib.rs 收尾序列：w("# done …") 紧跟
/// ExitProcess(0)，w 的返回值被忽略——写侧失败也照样退 0），所以
/// 壳退 0 ⟹ 证书必须在盘上；证书缺失即事件流不完整，与退出码无关。
///
/// 裁决四格：
/// - 有证书 + 壳退 0 → 正常继续；
/// - 有证书 + 壳异常退出 → 降级继续（WARN + 结论标未知，meta 如实记录）；
/// - 无证书 + 壳退 0 → 中止（写侧失败：盘满/文件锁——原形态放行 =
///   读侧失败塌缩的空事件流洗白成合法零事件运行，assessor 判 Safe）；
/// - 无证书 + 壳异常退出 → 中止（事件流中途断，原 F4 行为不变）。
#[cfg(target_os = "windows")]
#[derive(Debug, PartialEq)]
pub(crate) enum EventsStreamVerdict {
    Continue,
    ContinueWithUnknownNotice,
    Abort(String),
}

#[cfg(target_os = "windows")]
fn events_stream_verdict(has_done: bool, shell_exit: Option<u32>) -> EventsStreamVerdict {
    match (has_done, shell_exit) {
        (true, Some(0)) => EventsStreamVerdict::Continue,
        (true, _) => EventsStreamVerdict::ContinueWithUnknownNotice,
        (false, Some(0)) => EventsStreamVerdict::Abort(
            "monitor shell exited 0 but the events stream has no `# done` completion certificate — DLL contract (write certificate, then ExitProcess(0)) violated (write-side failure: disk full / file lock); stream incomplete, eval aborted"
                .to_string(),
        ),
        (false, exit) => EventsStreamVerdict::Abort(format!(
            "monitor shell exited abnormally ({exit:?}) — 事件流不完整（无 # done 收尾标记），\
                         possible antivirus interference or sandbox fault"
        )),
    }
}

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt as _;

// Silence unused import when compiled without the windows-only body.

#[cfg(all(test, target_os = "windows"))]
mod tests;

#[cfg(all(test, target_os = "windows"))]
mod cov_tests;

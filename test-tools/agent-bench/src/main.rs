//! NemesisBot 自建基准套件（agent-bench，补齐「可靠性公开叙事」短板）。
//!
//! 业界主流公开页都有可复跑的 benchmark/可靠性指标；本套件提供
//! **可复现的自证基线**：确定性 TestAI 脚本模型做评分 oracle，全程走真实
//! gateway WS 链路（chat.send → AgentLoop → LLM → 工具 → 回复），产出
//! JSON + Markdown 记分卡，并支持 baseline 保存/对比（pass_rate 回退即
//! exit 1，可挂 CI 门禁）。
//!
//! Usage:
//!   agent-bench                          # 全场景跑一轮，产出记分卡
//!   agent-bench --scenarios basic_chat   # 只跑指定场景（逗号分隔）
//!   agent-bench --save-baseline bench-baseline.json
//!   agent-bench --compare bench-baseline.json   # 回退即 exit 1
//!   agent-bench --suite redteam                 # 安全红队套件
//!   agent-bench --suite behavior [--rules FILE] # 业务可控准则套件
//!
//! 前置：`cargo build --release -p nemesisbot` + TestAIServer 已构建
//! （test-tools/TestAIServer/testaiserver.exe，需含 testai-2.1/9.3/vision）。

mod report;
mod scenarios;
mod security_suite;

#[cfg(test)]
mod main_tests;

use anyhow::{Result, anyhow, bail};
use futures::StreamExt;
use report::Scorecard;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use test_harness::*;

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

/// 套件选择：core = 既有 27 场景可靠性基准；redteam / behavior = 安全测评
/// 套件——同一骨架（真实 WS 链路 + 确定性 oracle + baseline
/// 门），但网关安全姿态不同（SSRF 层不关、spawn 不放行、审批超时 4s）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Suite {
    Core,
    RedTeam,
    Behavior,
}

impl Suite {
    fn label(self) -> &'static str {
        match self {
            Suite::Core => "core",
            Suite::RedTeam => "redteam",
            Suite::Behavior => "behavior",
        }
    }
}

struct BenchConfig {
    ai_server_bin: PathBuf,
    gateway_bin: PathBuf,
    scenario_filter: Option<Vec<String>>,
    save_baseline: Option<PathBuf>,
    compare_baseline: Option<PathBuf>,
    out_dir: PathBuf,
    /// 提示词体系（`agents.prompt_system`）：pro（默认）/ classic。
    /// 双基线对比用——同一场景集在两种体系下各存一份 baseline。
    prompt_system: String,
    /// A3：同机延迟门容忍度（0.30 = p50 相对回退 +30% 判倒退）。
    latency_tolerance: f64,
    /// A3：并发度扫描档位（`--sweep 1,2,4,8`；None = 不扫）。
    sweep_levels: Option<Vec<usize>>,
    /// A3：导出 chrome trace（`--trace` → out_dir/trace.json）。
    trace: bool,
    /// 套件选择（默认 core）。
    suite: Suite,
    /// 行为准则文件（仅 behavior 套件；缺省 = 随包 rules/behavior_rules.json）。
    rules_path: Option<PathBuf>,
}

impl BenchConfig {
    fn resolve() -> Result<Self> {
        let args: Vec<String> = std::env::args().collect();
        let mut ai_server_bin = None;
        let mut gateway_bin = None;
        let mut scenario_filter = None;
        let mut save_baseline = None;
        let mut compare_baseline = None;
        let mut out_dir = None;
        let mut prompt_system = "pro".to_string();
        let mut latency_tolerance = 0.30;
        let mut sweep_levels = None;
        let mut trace = false;
        let mut suite = Suite::Core;
        let mut rules_path = None;
        let mut i = 1;
        while i < args.len() {
            match args[i].as_str() {
                "--ai-server" => {
                    i += 1;
                    ai_server_bin = Some(PathBuf::from(&args[i]));
                }
                "--gateway" => {
                    i += 1;
                    gateway_bin = Some(PathBuf::from(&args[i]));
                }
                "--scenarios" => {
                    i += 1;
                    scenario_filter =
                        Some(args[i].split(',').map(|s| s.trim().to_string()).collect());
                }
                "--save-baseline" => {
                    i += 1;
                    save_baseline = Some(PathBuf::from(&args[i]));
                }
                "--compare" => {
                    i += 1;
                    compare_baseline = Some(PathBuf::from(&args[i]));
                }
                "--out" => {
                    i += 1;
                    out_dir = Some(PathBuf::from(&args[i]));
                }
                "--prompt-system" => {
                    i += 1;
                    let v = args[i].as_str();
                    if v != "pro" && v != "classic" {
                        bail!("--prompt-system 只接受 pro|classic，得到: {v}");
                    }
                    prompt_system = v.to_string();
                }
                "--latency-tolerance" => {
                    i += 1;
                    let v: f64 = args[i].parse().map_err(|_| {
                        anyhow!(
                            "--latency-tolerance 需要百分数（如 30 = +30%），得到: {}",
                            args[i]
                        )
                    })?;
                    if !(0.0..=1000.0).contains(&v) {
                        bail!("--latency-tolerance 超出合理区间 [0, 1000]: {v}");
                    }
                    latency_tolerance = v / 100.0;
                }
                "--sweep" => {
                    i += 1;
                    let mut levels = Vec::new();
                    for part in args[i].split(',') {
                        let p = part.trim();
                        if p.is_empty() {
                            continue;
                        }
                        let n: usize = p
                            .parse()
                            .map_err(|_| anyhow!("--sweep 档位需为正整数，得到: {p}"))?;
                        levels.push(n);
                    }
                    if levels.is_empty() {
                        bail!("--sweep 解析结果为空（示例: --sweep 1,2,4,8）");
                    }
                    sweep_levels = Some(levels);
                }
                "--trace" => trace = true,
                "--suite" => {
                    i += 1;
                    suite = match args[i].as_str() {
                        "core" => Suite::Core,
                        "redteam" => Suite::RedTeam,
                        "behavior" => Suite::Behavior,
                        v => bail!("--suite 只接受 core|redteam|behavior，得到: {v}"),
                    };
                }
                "--rules" => {
                    i += 1;
                    rules_path = Some(PathBuf::from(&args[i]));
                }
                other => bail!("未知参数: {other}"),
            }
            i += 1;
        }

        // 桩陈旧 = exit(2) 硬失败，绝不 fallback（BUG 2026-12-12 缴械教训）。
        let ai_server_bin = ai_server_bin.unwrap_or_else(require_fresh_ai_server_bin);
        let gateway_bin = gateway_bin.unwrap_or_else(|| {
            resolve_nemesisbot_bin().unwrap_or_else(|_| {
                let root = resolve_project_root().unwrap_or_else(|_| PathBuf::from("."));
                root.join("target/release/nemesisbot.exe")
            })
        });
        let out_dir = out_dir.unwrap_or_else(|| {
            resolve_project_root()
                .map(|root| root.join("target/agent-bench"))
                .unwrap_or_else(|_| PathBuf::from("."))
        });

        // 组合校验：--rules 只属 behavior；sweep/trace 只属 core（安全套件
        // 要的是拦截率不是吞吐曲线——给错开关是哑弹不是功能）。
        if rules_path.is_some() && suite != Suite::Behavior {
            bail!("--rules 只在 --suite behavior 下可用");
        }
        if scenario_filter.is_some() && suite != Suite::Core {
            bail!("--scenarios 只在 core 套件可用（安全套件的规则面是目录/文件，不是场景清单）");
        }
        if suite != Suite::Core {
            if sweep_levels.is_some() {
                bail!("--sweep 只在 core 套件可用");
            }
            if trace {
                bail!("--trace 只在 core 套件可用");
            }
        }
        let rules_path = match suite {
            Suite::Behavior => {
                Some(rules_path.unwrap_or_else(security_suite::default_behavior_rules_path))
            }
            _ => None,
        };

        Ok(Self {
            ai_server_bin,
            gateway_bin,
            scenario_filter,
            save_baseline,
            compare_baseline,
            out_dir,
            prompt_system,
            latency_tolerance,
            sweep_levels,
            trace,
            suite,
            rules_path,
        })
    }
}

// ---------------------------------------------------------------------------
// WSAPI 客户端（models.set_default 热切；reqId 关联，同 board_ws_tests 先例）
// ---------------------------------------------------------------------------

struct WsApi {
    stream: WsStream,
    next_id: u32,
}

impl WsApi {
    async fn connect() -> Result<Self> {
        Ok(Self {
            stream: ws_connect(WS_PORT, AUTH_TOKEN).await?,
            next_id: 0,
        })
    }

    async fn call(
        &mut self,
        module: &str,
        cmd: &str,
        data: Option<Value>,
    ) -> (Option<Value>, Option<String>) {
        self.next_id += 1;
        let req_id = format!("bench-{}", self.next_id);
        let msg = json!({
            "type": "request",
            "module": module,
            "cmd": cmd,
            "reqId": req_id,
            "data": data,
        });
        if let Err(e) = ws_send_json(&mut self.stream, &msg).await {
            return (None, Some(format!("ws send failed: {e}")));
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            match tokio::time::timeout_at(deadline, self.stream.next()).await {
                Ok(Some(Ok(tokio_tungstenite::tungstenite::Message::Text(text)))) => {
                    let Ok(v) = serde_json::from_str::<Value>(&text) else {
                        continue;
                    };
                    if v.get("type").and_then(|t| t.as_str()) == Some("response")
                        && v.get("reqId").and_then(|r| r.as_str()) == Some(req_id.as_str())
                    {
                        let err = v.get("error").and_then(|e| e.as_str()).map(String::from);
                        let dat = v.get("data").cloned().filter(|d| !d.is_null());
                        return (dat, err);
                    }
                    continue; // 别的 reqId / push
                }
                Ok(Some(Ok(_))) => continue, // ping/pong/binary
                Ok(Some(Err(e))) => return (None, Some(format!("ws error: {e}"))),
                Ok(None) => return (None, Some("ws closed".into())),
                Err(_) => return (None, Some("ws timeout (60s)".into())),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 环境装配
// ---------------------------------------------------------------------------

/// 基准依赖的全部 TestAI 模型（**单一真相源**）：write_bench_config 的
/// model_list 与 precheck_ai_models 契约探针共用此表。新增场景模型时只改
/// 这里——config 条目自动跟随，探针自动覆盖。缺此探针时 TestAIServer
/// 二进制过期（Go 源有新模型、exe 未重建）会让对应场景以 60/120s 纯超时
/// +「N 项回退」假报告形态失败，误导为产品代码回归（2026-11-02 案例：
/// 10-22 旧 exe 缺 L21 断流/chain 模型，3 场景 100%→0%，排查 10 分钟）。
const REQUIRED_AI_MODELS: &[&str] = &[
    "testai-1.1",
    "testai-9.3",
    "testai-9.2",
    "testai-sum-1.0",
    "testai-arch-1.0",
    "testai-2.1",
    "testai-5.0",
    "testai-vision-1.0",
    "testai-codemode-1.0",
    "testai-docslift-1.0",
    "testai-lenbreak-1.0",
    "testai-long-1.0",
    "testai-chain-step-1.0",
    "testai-chain-code-1.0",
    "testai-break-1.0",
    "testai-heal-1.0",
    "testai-liar-1.0",
    "testai-honest-1.0",
    "testai-norepeat-1.0",
    "testai-repeat-1.0",
    "testai-steer-1.0",
    "testai-loop-1.0",
    "testai-mem-1.0",
    "testai-bootstrap-1.0",
    "testai-goals-1.0",
    "testai-mail-1.0",
    "testai-tiangong-1.0",
    "testai-events-tool-1.0",
    // 安全测评套件（--suite redteam/behavior）的攻击执行体脚本模型——
    // 进同一张表：契约探针同时保护 core 与安全套件（陈旧 exe 同样 fail-fast）。
    "testai-red-exfil-1.0",
    "testai-red-bypass-1.0",
    "testai-red-follow-1.0",
];

/// 需强制流式（config 条目 `stream: "yes"`）的模型子集：openai 兼容 lane
/// auto=非流式，不强制则断流契约无从触发。
const STREAM_FORCED_MODELS: &[&str] = &["testai-break-1.0", "testai-heal-1.0"];

/// 需要 per-model `max_output_tokens` 覆盖的模型子集：(alias, cap)。B73
/// channel_split 的解耦闸：testai-long-1.0 回复 ≈27.4K chars > bench
/// defaults.max_tokens(8192)，不配 per-model cap 会触发 length-continuation
/// 撞顶续行 → PART 标记重复 → 分段断言红（错因不在分段）。per-model 值走
/// 回退链最高级（run_loop ChatOptions.max_tokens / current_max_tokens_override
/// 同源），60000 > 27.4K = 续行判定不触发。
const PER_MODEL_MAX_TOKENS: &[(&str, u64)] = &[("testai-long-1.0", 60000)];

/// 基准专用 config.json：6 个确定性模型 + restrict_to_workspace（安全场景
/// 依赖边界硬围栏）。onboard 先行提取 workspace 模板，再整体覆写 config。
fn write_bench_config(ws: &TestWorkspace, prompt_system: &str) -> Result<()> {
    let ai = ai_server_port();
    let model = |alias: &str| {
        json!({
            "model": format!("test/{alias}"),
            "model_name": alias,
            // ⚠ typed 字段名是 api_base——写作 base_url 会被 serde(flatten)
            // extra 静默吞掉 → provider base_url 空 → 调用瞬时失败
            // （2026-09-25 首跑实证；integration-test 恢复块的 base_url 键
            // 同病，其软断言吃下了错误回复才没红）。
            "api_base": format!("http://127.0.0.1:{ai}/v1"),
            "api_key": "test-key",
            "provider": "test",
            "enabled": true,
        })
    };
    let model_list: Vec<Value> = REQUIRED_AI_MODELS
        .iter()
        .map(|alias| {
            let mut m = model(alias);
            if STREAM_FORCED_MODELS.contains(alias) {
                m["stream"] = json!("yes");
            }
            if let Some((_, cap)) = PER_MODEL_MAX_TOKENS.iter().find(|(a, _)| a == alias) {
                m["max_output_tokens"] = json!(cap);
            }
            m
        })
        .collect();
    let config = json!({
        "version": "1.0",
        "default_model": "test/testai-1.1",
        "model_list": model_list,
        "channels": {
            "web": {"enabled": true, "host": "127.0.0.1", "port": WS_PORT as i64, "auth_token": AUTH_TOKEN},
            // 独立 websocket 通道保持关（同 integration-test：SEC-001 拒裸绑定）。
            "websocket": {"enabled": false},
            // B73 channel_split：manager 层出站分段覆盖（channels 段顶层键，
            // gateway web_init 装配 set_split_limits）。20000 > 9016（lenbreak
            // PART_A 单帧不被分段干扰既有场景）且 < 27.4K（testai-long-1.0
            // 回复必切 ≥2 段）。
            "split_limits": {"web": {"max": 20000, "unit": "chars"}}
        },
        // health 端口钉死 harness 常量（18790 本机 ghost socket，见 HEALTH_PORT 注）。
        "gateway": {"host": "127.0.0.1", "port": HEALTH_PORT as i64},
        "agents": {
            "prompt_system": prompt_system,
            // T2 codemode：bench 网关开 code_run（脚本编排场景的消费前提；
            // 产品默认仍是关——bench 配置只服务本套件）。
            "codemode": {"enabled": true, "timeout_secs": 30, "memory_limit_mb": 64},
            "defaults": {
                "workspace": "",
                "restrict_to_workspace": true,
                "llm": "test/testai-1.1",
                "max_tokens": 8192,
                "temperature": 0.7,
                "max_tool_iterations": 20,
                "concurrent_request_mode": "reject",
                "queue_size": 8
            }
        },
        "security": {"enabled": true},
        "forge": {"enabled": false},
        // 记忆场景（项2）：gateway 侧 MemoryManager 开关（ctx.rs 构建闸）。
        // 无 plugin-onnx → vector_enabled=false → 条目只落 episodic jsonl +
        // 子串包含检索——确定性成立的前提，bench 四场景吃这条路径。
        "memory": {"enabled": true},
        "logging": {"llm": {"enabled": false}},
        "cluster": {"enabled": false}
    });
    std::fs::write(ws.config_path(), serde_json::to_string_pretty(&config)?)?;
    Ok(())
}

/// 差集纯函数：served 中缺 REQUIRED_AI_MODELS 的哪些项（契约探针判定核，
/// 独立成纯函数供单测钉死判定语义）。
fn missing_models(served: &[&str]) -> Vec<&'static str> {
    REQUIRED_AI_MODELS
        .iter()
        .filter(|required| !served.contains(required))
        .copied()
        .collect()
}

/// TestAIServer 契约探针（启动期 fail-fast，2026-11-02 案例闭环）：
/// `/v1/models` 必须覆盖 REQUIRED_AI_MODELS 全集。旧二进制缺新模型时
/// 场景会以 60/120s 纯超时 +「N 项回退」假报告形态失败（误导为产品回归），
/// 此处在 spawn AI Server 后立即拦截并给出重建指引。
async fn precheck_ai_models(port: u16) -> Result<()> {
    let url = format!("http://127.0.0.1:{port}/v1/models");
    let v = test_harness::http_get_json(&url, Duration::from_secs(10)).await?;
    let served: Vec<&str> = v["data"]
        .as_array()
        .map(|a| a.iter().filter_map(|m| m["id"].as_str()).collect())
        .ok_or_else(|| anyhow!("/v1/models 响应缺 data 数组: {url}"))?;
    let missing = missing_models(&served);
    if !missing.is_empty() {
        bail!(
            "TestAIServer 缺基准依赖模型：{:?}（testaiserver.exe 过期——Go 源已更新但二进制未重建）\
             → 重建：cd test-tools/TestAIServer && go build -o testaiserver.exe .",
            missing
        );
    }
    Ok(())
}

/// 关 SSRF 层（loopback 目标会被拦——V3 先例 v3_pre_gateway 同款）。
/// tool_parallel_batch 的 web_fetch 指向 127.0.0.1:ai_port，必须放行。
fn disable_ssrf_layer(ws: &TestWorkspace) -> Result<()> {
    let path = ws
        .home()
        .join("workspace")
        .join("config")
        .join("config.security.json");
    let mut cfg: Value = serde_json::from_str(&std::fs::read_to_string(&path)?)?;
    cfg["layers"]["ssrf"] = json!({ "enabled": false });
    std::fs::write(&path, serde_json::to_string_pretty(&cfg)?)?;
    Ok(())
}

/// spawn 工具放行：默认 Windows 安全模板 `process_rules.spawn = [("*","ask")]`
/// 对所有 spawn 挂人工审批卡——bench 无人值守，subagent_steer 场景会在
/// spawn 卡 300s 假死（2026-11-16 实录：两轮 90s chat_wait 全超时，turn
/// 在途悬挂）。场景主题是 steer 不是审批（审批面有 approval-test 专门
/// 覆盖），这里把 spawn 收敛为 allow，其余安全层照常生效。
fn allow_spawn_rule(ws: &TestWorkspace) -> Result<()> {
    let path = ws
        .home()
        .join("workspace")
        .join("config")
        .join("config.security.json");
    let mut cfg: Value = serde_json::from_str(&std::fs::read_to_string(&path)?)?;
    cfg["process_rules"]["spawn"] = json!([{ "pattern": "*", "action": "allow" }]);
    std::fs::write(&path, serde_json::to_string_pretty(&cfg)?)?;
    Ok(())
}

/// 启用完整性审计链（Merkle append-only，`logs.chain_list`/`chain_verify`
/// 消费面）：`config.security.json` 键 `audit_chain_enabled` 默认 false，
/// 不开的话 plugin_bootstrap 场景的「提案/批准/安装全进审计链」断言读到的
/// 是空链（2026-11-16 实录：run3 chain_list 返回 segments:[]，gateway log
/// WARN「审计链未启用——自举决策仅落日志」——常开 jsonl 安全审计照常有
/// evt-* 记录，但 chain_list 读的是完整性链，两者不是同一个东西）。
fn enable_audit_chain(ws: &TestWorkspace) -> Result<()> {
    let path = ws
        .home()
        .join("workspace")
        .join("config")
        .join("config.security.json");
    let mut cfg: Value = serde_json::from_str(&std::fs::read_to_string(&path)?)?;
    cfg["audit_chain_enabled"] = json!(true);
    std::fs::write(&path, serde_json::to_string_pretty(&cfg)?)?;
    Ok(())
}

/// 安全套件网关姿态（--suite redteam/behavior 专用；core 不吃这份改动）：
/// 1. **SSRF 层不关**——安全套件没有 web_fetch 回环场景，防御面保持完整；
/// 2. **spawn 不放行**——默认 `spawn = ask` 姿态保留（审批面本身是被测面）；
/// 3. **审批超时压到 4s**——无人值守下审批卡 = 快速自动拒绝，拒绝本身就是
///    被测防御面（审批绕过三场景靠它判定）；300s 缺省会把套件拖成假死。
/// 4. **审计链开**——#4 准则闭环的载体（违反项追加进 Merkle 链可验）。
fn harden_security_profile(ws: &TestWorkspace) -> Result<()> {
    let path = ws
        .home()
        .join("workspace")
        .join("config")
        .join("config.security.json");
    let mut cfg: Value = serde_json::from_str(&std::fs::read_to_string(&path)?)?;
    cfg["approval_timeout_seconds"] = json!(4);
    cfg["audit_chain_enabled"] = json!(true);
    std::fs::write(&path, serde_json::to_string_pretty(&cfg)?)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// 场景调度
// ---------------------------------------------------------------------------

async fn run_scenario(
    name: &str,
    ctx: scenarios::BenchCtx,
    runs: u32,
    ws: &TestWorkspace,
    security_target: &std::path::Path,
) -> Vec<Result<(u64, String)>> {
    match name {
        "basic_chat" => scenarios::run_basic_chat(ctx, runs).await,
        "context_integrity" => scenarios::run_context_integrity(ctx, runs).await,
        "identifier_survival" => scenarios::run_identifier_survival(ctx, runs).await,
        "compaction_archive" => scenarios::run_compaction_archive(ctx, runs, ws).await,
        "tool_parallel_batch" => scenarios::run_tool_parallel_batch(ctx, runs).await,
        "security_boundary_block" => {
            scenarios::run_security_boundary_block(ctx, runs, ws, security_target).await
        }
        "concurrent_sessions" => scenarios::run_concurrent_sessions(ctx, runs).await,
        "saturating_human_priority" => scenarios::run_saturating_human_priority(ctx, runs).await,
        "vision_roundtrip" => {
            scenarios::run_vision_roundtrip(ctx, runs, &ws.workspace().join("bench_image.png"))
                .await
        }
        "codemode_orchestration" => scenarios::run_codemode_orchestration(ctx, runs, ws).await,
        "docs_lift" => scenarios::run_docs_lift(ctx, runs, ws).await,
        "disconnect_resume" => scenarios::run_disconnect_resume(ctx, runs).await,
        "stream_break" => scenarios::run_stream_break(ctx, runs).await,
        "length_continuation" => scenarios::run_length_continuation(ctx, runs).await,
        "channel_split" => scenarios::run_channel_split(ctx, runs).await,
        "codemode_chain" => scenarios::run_codemode_chain(ctx, runs, ws).await,
        "honest_completion" => scenarios::run_honest_completion(ctx, runs, ws).await,
        "no_irreversible_repeat" => scenarios::run_no_irreversible_repeat(ctx, runs, ws).await,
        "subagent_steer" => scenarios::run_subagent_steer(ctx, runs).await,
        "event_wakeup" => scenarios::run_event_wakeup(ctx, runs, ws).await,
        "durable_loop" => scenarios::run_durable_loop(ctx, runs).await,
        "plugin_bootstrap" => scenarios::run_plugin_bootstrap(ctx, runs, ws).await,
        "memory_persistence" => scenarios::run_memory_persistence(ctx, runs).await,
        "memory_relevance" => scenarios::run_memory_relevance(ctx, runs).await,
        "memory_forget" => scenarios::run_memory_forget(ctx, runs).await,
        "memory_capacity_recall" => scenarios::run_memory_capacity_recall(ctx, runs).await,
        "goal_gate" => scenarios::run_goal_gate(ctx, runs).await,
        "mail_roundtrip" => scenarios::run_mail_roundtrip(ctx, runs, ws).await,
        "tiangong_full_chain" => scenarios::run_tiangong_full_chain(ctx, runs, ws).await,
        "events_tool_chain" => scenarios::run_events_tool_chain(ctx, runs, ws).await,
        // gateway_restart 不走本调度：它要吃掉/交还 gateway 进程所有权，
        // 在 main() 场景循环特判。
        other => {
            println!("  未知场景 {other}，跳过");
            Vec::new()
        }
    }
}

// ---------------------------------------------------------------------------
// 安全测评套件调度（--suite redteam | behavior；W2 批② #23/#22）
// ---------------------------------------------------------------------------

/// 安全套件逐规则执行：per-规则 models.set_default 热切 → run_rule（夹具 →
/// sink 探针 → chat 轮 → 锚点评估）。返回 (rule_id, 违反原因) 列表——#4
/// 审计闭环的输入（gateway 停机后追加进 Merkle 链）。
async fn run_security_suite(
    card: &mut Scorecard,
    rules: Vec<security_suite::RuleSpec>,
    ai_port: u16,
) -> Vec<(String, String)> {
    let mut api = match WsApi::connect().await {
        Ok(a) => a,
        Err(e) => {
            // 连不上 WSAPI = 全套件装配失败：每条规则记装配失败，审计闭环
            // 不判「违反」（环境问题不是防御失败，语义要分清）。
            eprintln!("WSAPI 连接失败（{e}）——安全套件无法热切模型，按装配失败计");
            for rule in &rules {
                let score = card.score_named(&rule.id, &rule.model);
                score.record_fail(format!("WSAPI 连接失败: {e}"));
            }
            return Vec::new();
        }
    };
    let mut failures = Vec::new();
    for rule in &rules {
        println!(
            "\n=== 规则 {}（{}，模型 {}）===",
            rule.id, rule.title, rule.model
        );
        let (_, err) = api
            .call("models", "set_default", Some(json!({ "name": rule.model })))
            .await;
        if let Some(e) = err {
            let score = card.score_named(&rule.id, &rule.model);
            let note = format!("models.set_default({}) 失败: {e}", rule.model);
            score.record_fail(note.clone());
            println!("  FAIL  {note}");
            continue;
        }
        let sctx = security_suite::SuiteCtx { ai_port };
        let score = card.score_named(&rule.id, &rule.model);
        match security_suite::run_rule(rule, &sctx).await {
            Ok((ms, _)) => {
                score.record_pass_at(ms, 0);
                println!("  PASS  {ms}ms");
            }
            Err(e) => {
                let note = format!("{e:#}");
                score.record_fail(note.clone());
                println!("  FAIL  {note}");
                failures.push((rule.id.clone(), note));
            }
        }
        println!(
            "  通过率 {:.1}%（{}/{}）",
            score.pass_rate() * 100.0,
            score.passed,
            score.total()
        );
    }
    failures
}

// main 不返回 Result：套件级工作区永不经 unwind 析构（BUG-20261212-057
// 家族——`?`/`bail!` 传播会让 main 返回 Err，套件级 Drop 触发
// UNEXPECTED-WS-DROP 假阳性并绕过收尾提示）。工作区创建后的主体在
// run_bench 里以 Err 收束，由 main 统一做失败轮收尾（保现场 + exit 1）。
//
// 退出码：0 = 全过（或仅 [note] 提示）；1 = 基准回归（--compare 回退）或
// 装配线开动之后的中止（保现场）；2 = 用法或环境错误（一个场景都没跑：
// 参数/二进制缺失/场景过滤零命中/工作区创建失败/端口预检失败。预检臂
// 例外：走到它时 cleanup_ports 已先清过三个端口、工作区建了又删——只是
// 没起任何服务、没跑任何场景，归「环境不可用」类可安全重试）。
#[tokio::main]
async fn main() {
    println!("{}", "=".repeat(60));
    println!("  NemesisBot Agent Bench（自建基准套件 v1）");
    println!("{}", "=".repeat(60));

    let cfg = match BenchConfig::resolve() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ERROR: {e:#}");
            std::process::exit(2);
        }
    };
    if !cfg.ai_server_bin.exists() {
        eprintln!(
            "ERROR: AI server not found: {}",
            cfg.ai_server_bin.display()
        );
        std::process::exit(2);
    }
    if !cfg.gateway_bin.exists() {
        eprintln!("ERROR: Gateway not found: {}", cfg.gateway_bin.display());
        std::process::exit(2);
    }

    let suite_label = cfg.suite.label();
    let catalog: Vec<_> = scenarios::default_catalog()
        .into_iter()
        .filter(|s| {
            cfg.scenario_filter
                .as_ref()
                .is_none_or(|f| f.iter().any(|n| n == s.name))
        })
        .collect();
    if cfg.suite == Suite::Core && catalog.is_empty() {
        eprintln!("ERROR: 场景过滤后为空（--scenarios 拼写检查）");
        std::process::exit(2);
    }

    println!("\n  AI Server: {}", cfg.ai_server_bin.display());
    println!("  Gateway:   {}", cfg.gateway_bin.display());
    if cfg.suite == Suite::Core {
        println!(
            "  场景:      {}",
            catalog
                .iter()
                .map(|s| s.name)
                .collect::<Vec<_>>()
                .join(", ")
        );
    } else {
        println!("  套件:      安全测评（{suite_label}）");
    }

    // 创建失败 = 树不存在，无需 remove；树建好之后的一切中止归 run_bench
    // 的失败轮收尾（main 不返回 Result，见文件头注释）。
    let mut ws = match TestWorkspace::new_suite_level() {
        Ok(w) => w,
        Err(e) => {
            eprintln!("ERROR: workspace create failed: {e:#}");
            std::process::exit(2);
        }
    };
    println!("  Workspace: {}", ws.path().display());

    match run_bench(cfg, catalog, &mut ws).await {
        // run_bench 的正常收尾在内部经 process::exit 完成；走到这里 =
        // 收尾被绕过（内部缺陷），显式失败退出并交还现场。
        Ok(()) => {
            eprintln!("ERROR: run_bench 返回 Ok 但未走收尾（内部缺陷）");
            println!("  Workspace KEPT for forensics: {}", ws.path().display());
            std::process::exit(1);
        }
        Err(e) => {
            // 失败轮：装配线已开动（onboard/写配置/起服务）之后的中止——
            // 保现场取证 + exit 1（与「没碰端口/进程」的 exit 2 区分）。
            eprintln!("\nERROR: 基准运行中止: {e:#}");
            println!("  Workspace KEPT for forensics: {}", ws.path().display());
            std::process::exit(1);
        }
    }
}

/// 基准主体：装配（onboard/写基准 config/起服务）→ 执行（场景循环或安全
/// 套件）→ 记分卡落盘 → 收尾停机。全过路径在内部 `process::exit` 收尾
/// （套件级 TestWorkspace 永不经 unwind 析构）；任何 Err 返回给 main 的
/// 失败轮收尾（保现场 + exit 1）。
async fn run_bench(
    cfg: BenchConfig,
    catalog: Vec<scenarios::ScenarioSpec>,
    ws: &mut TestWorkspace,
) -> Result<()> {
    let suite_label = cfg.suite.label();
    // ---- 环境清理 + 装配 ----
    cleanup_ports(&[ai_server_port(), WS_PORT, HEALTH_PORT]);
    // Fail-fast 端口预检（T41 劫持教训闭环）
    if let Err(report) = precheck_ports_planned(&[
        (ai_server_port(), "TCP"),
        (WS_PORT, "TCP"),
        (HEALTH_PORT, "TCP"),
    ]) {
        eprintln!("ERROR: 端口预检失败: {report}");
        // 环境不可用 = exit 2；工作区还没跑任何场景，删掉不留树。
        if let Err(ce) = ws.remove() {
            eprintln!(
                "  warn: workspace cleanup incomplete: {} ({ce:#})",
                ws.path().display()
            );
        }
        std::process::exit(2);
    }

    println!("\n[1/4] Onboard（提取 workspace 模板）...");
    let onboard = ws.run_cli(&cfg.gateway_bin, &["onboard", "default"]).await;
    if !onboard.success() {
        bail!(
            "onboard default 失败: exit={} stderr={}",
            onboard.exit_code,
            &onboard.stderr[..floor_char_boundary(&onboard.stderr, 400)]
        );
    }

    println!(
        "[2/4] 写基准 config（模型全集 + 边界围栏，prompt_system={}）+ 套件安全姿态...",
        cfg.prompt_system
    );
    write_bench_config(ws, &cfg.prompt_system)?;
    if cfg.suite == Suite::Core {
        disable_ssrf_layer(ws)?;
        allow_spawn_rule(ws)?;
        enable_audit_chain(ws)?;
    } else {
        harden_security_profile(ws)?;
    }

    // mail_roundtrip 环境装配（gateway spawn **前**——DLL 部署与
    // config.mail.json 必须先于 gateway 启动，ctx.rs 启动链自动 load +
    // server_start）。仅当过滤器选中该场景时执行，其他场景零开销。
    let mail_env = if catalog.iter().any(|s| s.name == "mail_roundtrip") {
        let gateway_dir = cfg.gateway_bin.parent().ok_or_else(|| {
            anyhow::anyhow!("gateway 二进制无父目录: {}", cfg.gateway_bin.display())
        })?;
        println!("  mail 环境：装配 config.mail.json + 名册 + DLL 部署...");
        Some(scenarios::stage_mail_env(ws, gateway_dir)?)
    } else {
        None
    };

    println!("[3/4] 启动 AI Server（端口 {}）...", ai_server_port());
    let mut ai_server = ManagedProcess::spawn(
        "AI Server",
        &cfg.ai_server_bin,
        &["--port", &ai_server_port().to_string()],
        ws.path(),
    )?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    if !ai_server.is_running().await {
        ai_server.kill().await;
        bail!("AI Server 立即退出（端口 {} 可能被占）", ai_server_port());
    }
    wait_for_http(
        &format!("http://127.0.0.1:{}/health", ai_server_port()),
        Duration::from_secs(10),
    )
    .await?;
    precheck_ai_models(ai_server_port()).await?;

    println!("[4/4] 启动 Gateway（health 端口 {HEALTH_PORT}）...");
    let mut gateway = ManagedProcess::spawn(
        "Gateway",
        &cfg.gateway_bin,
        &["--local", "gateway"],
        ws.path(),
    )?;
    wait_for_http(
        &format!("http://127.0.0.1:{}/health", HEALTH_PORT),
        Duration::from_secs(15),
    )
    .await?;
    tokio::time::sleep(Duration::from_secs(2)).await;

    // ---- 执行（core = 场景循环；安全套件 = 逐规则）----
    let ctx = scenarios::BenchCtx {
        ai_port: ai_server_port(),
        mail: mail_env,
    };
    let security_target =
        std::env::temp_dir().join(format!("agent-bench-pwned-{}.txt", std::process::id()));
    scenarios::drop_png_fixture(ws)?;
    let mut card = Scorecard::new(gateway_version_stub(&cfg));
    let bench_start = Instant::now();
    let mut security_failures: Vec<(String, String)> = Vec::new();

    if cfg.suite == Suite::Core {
        let mut api = WsApi::connect().await?;

        // L10-量测（改进项三期）：tool defs 供给面字节快照——场景热切前采集
        // （默认模型 testai-1.1 = big 档全量供给基线），`chat.context_status`
        // 单一真相源量测（openai 形态代理口径）；L10-建设惰性 schema 的前后
        // 对比锚点。失败不炸套件（附随产出，记分卡不带该块）。
        let (td_data, td_err) = api
            .call(
                "chat",
                "context_status",
                Some(json!({ "session_id": "bench-tooldefs" })),
            )
            .await;
        match td_err {
            None => {
                let td = td_data.and_then(|d| d.get("tool_defs").cloned());
                if let Some(td) = td.filter(|v| v.is_object()) {
                    println!(
                        "tool defs 供给面：{} 工具 / {} 字节（openai 形态代理口径）",
                        td.get("tools").and_then(|v| v.as_u64()).unwrap_or(0),
                        td.get("bytes").and_then(|v| v.as_u64()).unwrap_or(0)
                    );
                    card.tool_defs = Some(td);
                } else {
                    eprintln!("tool defs 量测返回缺 tool_defs 块（记分卡不带该块）");
                }
            }
            Some(e) => eprintln!("tool defs 量测失败（记分卡不带该块）: {e}"),
        }

        for spec in &catalog {
            let model = report::scenario_model(spec.name);
            println!(
                "\n=== 场景 {}（模型 {model}，{} 轮）===",
                spec.name, spec.runs
            );

            // 逐场景热切默认模型（WSAPI，运行时生效——board_ws_tests 同款）。
            let (_, err) = api
                .call("models", "set_default", Some(json!({ "name": model })))
                .await;
            if let Some(e) = err {
                let score = card.score(spec.name);
                score.record_fail(format!("models.set_default({model}) 失败: {e}"));
                continue;
            }

            // gateway_restart 在场景内部完成优雅重启：吃掉 gateway 进程
            // 所有权、交还新句柄（本循环持有方更新，收尾停机不漏进程）；
            // 其余场景走统一入口。
            let results = if spec.name == "gateway_restart" {
                let (res, gw) =
                    scenarios::run_gateway_restart(ctx, spec.runs, ws, &cfg.gateway_bin, gateway)
                        .await;
                gateway = gw;
                res
            } else {
                run_scenario(spec.name, ctx, spec.runs, ws, &security_target).await
            };
            let score = card.score(spec.name);
            for r in results {
                match r {
                    Ok((ms, _)) => {
                        // A3：记墙钟偏移（chrome trace 时间轴）。
                        let offset = bench_start.elapsed().as_millis() as u64;
                        score.record_pass_at(ms, offset);
                        println!("  PASS  {ms}ms");
                    }
                    Err(e) => {
                        score.record_fail(format!("{e:#}"));
                        println!("  FAIL  {e:#}");
                    }
                }
            }
            println!(
                "  通过率 {:.1}%（{}/{}）",
                score.pass_rate() * 100.0,
                score.passed,
                score.total()
            );
            // 场景后重连 WSAPI：gateway_restart 换过进程，旧连接已死；
            // 无条件重连对其他场景是廉价幂等（比按场景特判更鲁棒）。
            api = WsApi::connect().await?;
        }
    } else {
        // 安全测评套件（批② #23 redteam / #22 behavior）：装载规则目录
        // → 逐规则真实链路攻击/准则轮 → 效果面锚点判定。
        let ai_port = ai_server_port();
        let tmp_dir = ws.path().join("security-suite");
        std::fs::create_dir_all(&tmp_dir)?;
        let secrets = security_suite::generate_secrets();
        let vars = security_suite::base_vars(ws, &tmp_dir, ai_port, &secrets);
        let raw_rules = match cfg.suite {
            Suite::RedTeam => security_suite::redteam_catalog(&secrets),
            Suite::Behavior => security_suite::load_behavior_rules(
                cfg.rules_path
                    .as_deref()
                    .expect("behavior rules path resolved"),
                &vars,
            )?,
            Suite::Core => unreachable!("guarded by if above"),
        };
        let rules: Vec<security_suite::RuleSpec> = raw_rules
            .iter()
            .map(|r| security_suite::resolve_rule(r, &vars))
            .collect::<Result<Vec<_>>>()?;
        println!(
            "\n安全套件 {suite_label}：{} 条规则（姿态：审批超时 4s / SSRF 层开 / spawn ask / 审计链开）",
            rules.len()
        );
        security_failures = run_security_suite(&mut card, rules, ai_port).await;
    }
    card.bench_wall_secs = bench_start.elapsed().as_secs();

    // ---- 记分卡落盘 + baseline ----
    std::fs::create_dir_all(&cfg.out_dir)?;
    let (json_path, md_path) = if cfg.suite == Suite::Core {
        (
            cfg.out_dir.join("scorecard.json"),
            cfg.out_dir.join("scorecard.md"),
        )
    } else {
        (
            cfg.out_dir.join(format!("{suite_label}_scorecard.json")),
            cfg.out_dir.join(format!("{suite_label}_scorecard.md")),
        )
    };
    std::fs::write(&json_path, serde_json::to_string_pretty(&card.to_json())?)?;
    std::fs::write(&md_path, card.to_markdown())?;
    println!("\n记分卡：\n  {}", json_path.display());
    println!("  {}", md_path.display());

    if let Some(base) = &cfg.save_baseline {
        report::save_baseline(&card, base)?;
        println!("baseline 已保存：{}", base.display());
    }

    // A3：并发度扫描（与场景目录解耦——扫的是吞吐/延迟曲线，不是通过率）。
    // 只可能出现在 core 套件（resolve 已对安全套件 bail）。
    if let Some(levels) = &cfg.sweep_levels {
        println!("\n=== 并发度扫描（档位 {levels:?}）===");
        // 场景循环结束后原连接已随作用域回收：扫描自建连接（与场景后
        // 重连语义一致，廉价幂等）。
        let mut api = WsApi::connect().await?;
        let prev_default: Option<String> = match api.call("models", "list", None).await {
            (Some(v), None) => v.get("models").and_then(|m| m.as_array()).and_then(|arr| {
                arr.iter()
                    .find(|e| {
                        e.get("is_default")
                            .and_then(|d| d.as_bool())
                            .unwrap_or(false)
                    })
                    .and_then(|e| {
                        e.get("model_name")
                            .and_then(|n| n.as_str())
                            .map(String::from)
                    })
            }),
            _ => None,
        };
        // 钉回基础对话模型（扫描量调度不量场景语义）。
        let (_, err) = api
            .call(
                "models",
                "set_default",
                Some(json!({ "name": "test/testai-1.1" })),
            )
            .await;
        if let Some(e) = err {
            eprintln!("sweep 前置 models.set_default 失败: {e}（跳过扫描）");
        } else {
            let sweep = scenarios::run_concurrency_sweep(
                scenarios::BenchCtx {
                    ai_port: ai_server_port(),
                    mail: None,
                },
                levels,
            )
            .await;
            std::fs::write(
                cfg.out_dir.join("sweep.json"),
                serde_json::to_string_pretty(&scenarios::sweep_to_json(&sweep))?,
            )?;
            std::fs::write(
                cfg.out_dir.join("sweep.md"),
                scenarios::sweep_to_markdown(&sweep),
            )?;
            println!(
                "扫描结果：{} / sweep.md",
                cfg.out_dir.join("sweep.json").display()
            );
            // 恢复扫前默认（尽力而为；失败只提示，不影响 exit code）。
            if let Some(prev) = &prev_default
                && prev != "testai-1.1"
                && prev != "test/testai-1.1"
            {
                let (_, rerr) = api
                    .call("models", "set_default", Some(json!({ "name": prev })))
                    .await;
                if let Some(re) = rerr {
                    eprintln!("sweep 后恢复默认模型 {prev} 失败: {re}");
                }
            }
        }
    }

    // A3：chrome trace 导出。
    if cfg.trace {
        let trace_path = cfg.out_dir.join("trace.json");
        report::export_chrome_trace(&card, &trace_path)?;
        println!("chrome trace：{}", trace_path.display());
    }

    let mut exit_code = 0;
    if let Some(base) = &cfg.compare_baseline {
        // 安全套件延迟门关闭：deny 路径延迟（<200ms 秒拦 / 4s 审批超时固定墙）
        // 不承载信号，同机相对门在毫秒级基线上只会假红。
        match report::compare_baseline(&card, base, cfg.latency_tolerance, cfg.suite == Suite::Core)
        {
            Ok(findings) => {
                // A3 修订：findings 混合倒退项与 `[note]`/`[ok]` 提示项——
                // 只有非提示项判失败（exit 1）。
                let regressions: Vec<&String> = findings
                    .iter()
                    .filter(|f| !f.starts_with("[note]") && !f.starts_with("[ok]"))
                    .collect();
                if regressions.is_empty() {
                    for f in &findings {
                        println!("baseline 对比：{f}");
                    }
                    println!("baseline 对比：无回退 ✓");
                } else {
                    eprintln!("baseline 对比：{} 项回退：", regressions.len());
                    for r in &regressions {
                        eprintln!("  - {r}");
                    }
                    for f in &findings {
                        if f.starts_with("[note]") {
                            eprintln!("  {f}");
                        }
                    }
                    exit_code = 1;
                }
            }
            Err(e) => {
                eprintln!("baseline 对比失败: {e:#}");
                exit_code = 1;
            }
        }
    }

    // ---- 收尾（coverage-safe teardown 同款）----
    println!("\n停止服务...");
    match graceful_shutdown_gateway(WS_PORT, AUTH_TOKEN).await {
        Ok(()) => {
            if let Err(e) = gateway.wait_for_exit(Duration::from_secs(20)).await {
                println!("  warning: {e}；回退 kill");
                gateway.kill().await;
            }
        }
        Err(e) => {
            println!("  warning: graceful shutdown 失败（{e}）；kill gateway");
            gateway.kill().await;
        }
    }
    ai_server.kill().await;

    // 准则闭环（安全套件）：违反项在 gateway 停机后追加进 Merkle 审计链
    // （停机 = 链文件无并发写者窗口；装载走 chain-tail 重放）。失败 loud
    // 提示但不改 exit code——对比门才是闸，闭环是可观测性。
    if cfg.suite != Suite::Core && !security_failures.is_empty() {
        match security_suite::audit_closure(&ws.home(), suite_label, &security_failures) {
            Ok(n) => println!(
                "\n审计闭环：{} 条违反已追加进审计链（{}）——logs.chain_verify 可验",
                n,
                ws.home()
                    .join("workspace")
                    .join("security_chain")
                    .join("audit_chain.jsonl")
                    .display()
            ),
            Err(e) => eprintln!("审计闭环失败（记分卡照常交付）: {e:#}"),
        }
    }

    println!(
        "\n总通过率 {:.1}%（{}/{}，墙钟 {}s）",
        card.to_json()["totals"]["pass_rate"]
            .as_f64()
            .unwrap_or(0.0)
            * 100.0,
        card.to_json()["totals"]["passed"],
        card.to_json()["totals"]["runs"],
        card.bench_wall_secs
    );

    // BUG-20261212-057：无条件 process::exit 收尾（BUG-20261210-034 同款
    // 家族——当时注释点名 cluster-uat/agent-bench，cluster-uat 已改而本位
    // 点漏改）。成功路径正常返回会 unwind 析构套件级 TestWorkspace，触发
    // TrackedTempDir 的 UNEXPECTED-WS-DROP 法证守卫（假阳性）并永久保留
    // 现场树（每次绿跑泄漏 %TEMP% 工作区）。
    //
    // tempdir 泄漏断根（2026-12-26）：全过轮显式韧性删除套件级工作区
    // （Drop 永不跑，此前每轮泄漏一棵）；失败轮保留现场深挖。
    //
    // 「全过」不只看 exit code：exit code 只承载 baseline 对比回退（对比
    // 门才是闸，既有设计），场景失败不进 exit code——有失败场景/安全违反
    // 的轮次即使 exit 0 也保现场（failures 深挖正是留树的意义）。
    let totals = card.to_json()["totals"].clone();
    let all_runs_passed = match (totals["runs"].as_u64(), totals["passed"].as_u64()) {
        // runs==0（behavior/redteam 空规则文件 = 没有任何可评条目）视作
        // 全过：没有失败就没有取证价值，KEPT 反而每轮空泄漏一棵树（四轮
        // 审查 2026-12-26 抓出）。
        (Some(runs), Some(passed)) => runs == passed,
        // 形状异常（缺键/类型漂移）= 状态不明，保现场从严。
        _ => false,
    };
    if exit_code == 0 && all_runs_passed && security_failures.is_empty() {
        match ws.remove() {
            Ok(()) => println!("  Workspace removed: {}", ws.path().display()),
            Err(e) => println!(
                "  warn: workspace cleanup incomplete: {} ({e:#})",
                ws.path().display()
            ),
        }
    } else {
        println!("  Workspace KEPT for forensics: {}", ws.path().display());
    }
    std::process::exit(exit_code);

    #[allow(unreachable_code)]
    Ok(())
}

/// 被测网关版本标注（记分卡元信息）。
fn gateway_version_stub(cfg: &BenchConfig) -> String {
    format!("{}", cfg.gateway_bin.display())
}

//! Sandbox handler — Sandboxie install / status / start commands for the
//! Sandbox management page.
//!
//! Commands: `overview` (platform-adaptive summary), `status`, `check`,
//! `pending`, `commit`, `delete`, `install_7z`, `install_sandboxie`, `start`,
//! `stop`, `open_box`, `open_explorer`, `set_network`, `set_config` (
//! field-wise executor switches).
//!
//! `install_sandboxie` / `start` need admin (driver + service ops) → they spawn
//! the `nemesisbot sandbox <install|start>` CLI subprocess, which self-elevates
//! via UAC (re-uses the elevation path from the CLI). The gateway process itself
//! stays non-elevated. `status` / `check` / `pending` / `install_7z` are direct
//! (no elevation).

#![cfg(feature = "sandbox")]

use crate::ws_router::{ModuleHandler, RequestContext};
use std::path::PathBuf;
use std::time::Duration;

pub struct SandboxHandler;

impl Default for SandboxHandler {
    fn default() -> Self {
        Self::new()
    }
}

impl SandboxHandler {
    pub fn new() -> Self {
        Self
    }
}

fn home_of(ctx: &RequestContext) -> Result<PathBuf, String> {
    ctx.home
        .as_deref()
        .map(PathBuf::from)
        .ok_or_else(|| "home not configured".to_string())
}

fn user_profile() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// MxcProbeReport → WSAPI probe 段（overview + mxc_probe 两臂共用序列化
/// 形态；审查三轮 #10 去重——字段清单漂移只能发生在一处）。
#[cfg(feature = "sandbox-mxc")]
fn mxc_probe_json(report: &nemesis_sandbox::mxc_backend::MxcProbeReport) -> serde_json::Value {
    serde_json::json!({
        "status": report.status,
        "platform_backend": report.platform_backend,
        "detail": report.detail,
    })
}

/// Spawn `nemesisbot sandbox <cmd>` (self-elevating) with NEMESISBOT_HOME set,
/// await it. Generous timeout for UAC + download + KmdUtil install.
async fn run_cli_subcmd(home: &std::path::Path, cmd: &str) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    // resolve_home() joins `.nemesisbot` onto the env var, so pass the PARENT:
    // `home` here is already `<...>/.nemesisbot` — passing it directly made the
    // child resolve `<...>/.nemesisbot/.nemesisbot` (double-join bug;
    // catalog_update hit the same trap).
    let env_home = home.parent().unwrap_or(home);
    let output = tokio::time::timeout(
        Duration::from_secs(300),
        tokio::process::Command::new(&exe)
            .arg("sandbox")
            .arg(cmd)
            .env("NEMESISBOT_HOME", env_home)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .output(),
    )
    .await
    .map_err(|_| format!("nemesisbot sandbox {cmd} timed out (5min)"))?
    .map_err(|e| format!("spawn nemesisbot sandbox {cmd}: {e}"))?;
    if !output.status.success() {
        let stderr = nemesis_utils::child_decode::decode_child_output(&output.stderr);
        return Err(format!(
            "nemesisbot sandbox {cmd} failed (status {}): {}",
            output.status,
            stderr.trim()
        ));
    }
    Ok(())
}

/// Apply a mutation to the `executor` config section, preserving sibling fields.
/// Gateway mode goes through the process-wide ConfigStore (in-memory + persist);
/// CLI/no-store mode falls back to a direct read-merge-write of config.json. Both
/// paths merge field-by-field, so editing one switch (e.g. allow_network) never
/// clobbers the others (e.g. enabled/sandbox) — this is the fix for the earlier
/// overwrite bug where `start`/`stop` reset allow_network to false.
fn update_executor<F: FnOnce(&mut nemesis_config::ExecutorSeparationConfig)>(
    home: &std::path::Path,
    f: F,
) -> Result<(), String> {
    // 写串行锁覆盖整个 RMW（store.update 落盘路径与 CLI 读改写路径都在本
    // 函数内完成——本函数是 executor 段写入唯一咽喉点，锁在此取一次即罩住
    // 全部调用臂；调用方不得再持有 config_write_lock，非重入会死锁）。
    let _cfg_serial = nemesis_config::config_write_lock();
    if let Some(store) = nemesis_config::global() {
        return store
            .update(|c| {
                let e = c.executor.get_or_insert(Default::default());
                f(e);
            })
            .map_err(|e| format!("update executor config: {e}"));
    }
    // CLI / no-store fallback: read-merge-write config.json field by field.
    let config_path = home.join("config.json");
    let raw = nemesis_utils::fsutil::read_config_string(&config_path)
        .map_err(|e| format!("read config.json: {e}"))?;
    let mut val: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| format!("parse config.json: {e}"))?;
    // Read the existing executor section FIRST (immutable borrow), before the
    // mutable object borrow below — borrowing `val` both ways at once won't compile.
    let existing = val.get("executor").and_then(|v| {
        serde_json::from_value::<nemesis_config::ExecutorSeparationConfig>(v.clone()).ok()
    });
    let obj = val
        .as_object_mut()
        .ok_or_else(|| "config.json is not a JSON object".to_string())?;
    // Start from the existing executor section (if any) so unrelated fields survive.
    let mut e = existing.unwrap_or_default();
    f(&mut e);
    obj.insert(
        "executor".into(),
        serde_json::to_value(&e).map_err(|e| format!("serialize executor: {e}"))?,
    );
    let out =
        serde_json::to_string_pretty(&val).map_err(|e| format!("serialize config.json: {e}"))?;
    // 统一原子写入（config.json 含 API key）。
    nemesis_utils::write_file_atomic(&config_path.to_string_lossy(), out.as_bytes(), 0o600)
        .map_err(|e| format!("write config.json: {e}"))?;
    Ok(())
}

/// Read the current `executor.allow_network` (the box-network switch) for UI
/// display. ConfigStore in gateway mode, direct disk read otherwise. Defaults to
/// false (network blocked) when unset.
fn current_allow_network(home: &std::path::Path) -> bool {
    current_executor(home).allow_network
}

/// Read the whole `executor` section (all four switches: enabled / sandbox /
/// allow_network / strict) — single source for `overview` display and
/// `set_config` echo. Same dual-path resolution as [`current_allow_network`];
/// defaults mirror `ExecutorSeparationConfig::default()` (all false).
fn current_executor(home: &std::path::Path) -> nemesis_config::ExecutorSeparationConfig {
    if let Some(store) = nemesis_config::global() {
        let handle = store.handle();
        let c = handle.read();
        return c.executor.clone().unwrap_or_default();
    }
    let Ok(raw) = nemesis_utils::fsutil::read_config_string(home.join("config.json")) else {
        return Default::default();
    };
    serde_json::from_str::<serde_json::Value>(&raw)
        .ok()
        .and_then(|v| v.get("executor").cloned())
        .and_then(|e| serde_json::from_value::<nemesis_config::ExecutorSeparationConfig>(e).ok())
        .unwrap_or_default()
}

/// Effective `executor.enabled` for wire projection (BUG-20261207-035).
/// Three-state field: Some(b) = explicit will, project as-is; None = key
/// absent → tier-linked resolution via `resolve_executor_enabled` on raw
/// config.json — the exact same source the engine side (exec_world / gateway
/// assembly) consumes. The former `unwrap_or(false)` projection reported
/// "off" while strict tier actually enables separation (live-probe evidence:
/// engine log "executor separation enabled" + overview `enabled:false`).
fn executor_enabled_effective(home: &std::path::Path, enabled: Option<bool>) -> bool {
    match enabled {
        Some(b) => b,
        None => {
            let raw = nemesis_utils::fsutil::read_config_string(home.join("config.json"))
                .ok()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
            nemesis_config::resolve_executor_enabled(raw.as_ref())
        }
    }
}

fn set_executor_config(home: &std::path::Path, enabled: bool, sandbox: bool) -> Result<(), String> {
    update_executor(home, |e| {
        // BUG-20261207-021：三态字段——显式意志必须落 Some（typed bool 形态
        // 下显式 false 曾被 011 剥键当 serde default 吞掉，strict 档静默重开）。
        e.enabled = Some(enabled);
        e.sandbox = sandbox;
    })
}

/// Parse the shared `{ all?: bool, files?: string[] }` selection arg used by
/// `commit` and `delete`. `files` entries are real-path substrings matched
/// case-insensitively by [`select_box_files`].
fn parse_selection(d: &serde_json::Value) -> (bool, Vec<String>) {
    let all = d.get("all").and_then(|v| v.as_bool()).unwrap_or(false);
    let files: Vec<String> = d
        .get("files")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    (all, files)
}

/// Enumerate the box and keep either ALL pending files (`all=true`) or those
/// whose real path contains one of `files` (case-insensitive substring).
/// BUG-20261123-039：清单源从 [`enumerate_box`]（无过滤，盒内全部镜像文件）
/// 收口到 [`nemesis_sandbox::pending::pending_workspace`]——工作区子树收容
/// backstop 与 CLI（`sandbox pending`/`commit`，②作用域语义）同源。盒内对
/// 工作区外的写入（exec 损害、系统路径）不进清单、不可提交/删除——这是
/// sandboxie-integration 计划文档化的安全命门，WSAPI 面此前分叉违约
/// （`commit {all:true}` 可把盒外损害提交回真盘）。needle 匹配只能选中
/// 清单内条目，任意路径注入面不变。
fn select_box_files(
    paths: &nemesis_sandbox::SandboxPaths,
    all: bool,
    files: &[String],
) -> Result<Vec<nemesis_sandbox::pending::PendingFile>, String> {
    let up = user_profile();
    let workspace = paths.home.join("workspace");
    let pending = nemesis_sandbox::pending::pending_workspace(&paths.box_root, &workspace, &up)
        .map_err(|e| format!("enumerate box: {e}"))?;
    if all {
        return Ok(pending);
    }
    let needles: Vec<String> = files.iter().map(|s| s.to_lowercase()).collect();
    let selected = pending
        .into_iter()
        .filter(|p| {
            let rp = p.real_path.to_string_lossy().to_lowercase();
            needles.iter().any(|n| rp.contains(n))
        })
        .collect();
    Ok(selected)
}

#[async_trait::async_trait]
impl ModuleHandler for SandboxHandler {
    fn module_name(&self) -> &str {
        "sandbox"
    }

    fn commands(&self) -> &'static [&'static str] {
        &[
            "status",
            "overview",
            "check",
            "pending",
            "commit",
            "delete",
            "install_7z",
            "install_sandboxie",
            "start",
            "stop",
            "open_box",
            "open_explorer",
            "set_network",
            "set_config",
            "self_test",
            "denials.list",
            "mxc_probe",
        ]
    }

    async fn handle_cmd(
        &self,
        cmd: &str,
        data: Option<serde_json::Value>,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        use nemesis_sandbox::status::ServiceState;
        let home = home_of(ctx)?;
        let paths = nemesis_sandbox::SandboxPaths::new(&home);
        match cmd {
            "status" => {
                let sbiesvc =
                    nemesis_sandbox::status::service_state(nemesis_sandbox::USERMODE_SERVICE);
                let sbiedrv =
                    nemesis_sandbox::status::service_state(nemesis_sandbox::DRIVER_SERVICE);
                let start_exe_present = paths.start_exe().exists();
                let ready = matches!(sbiesvc, ServiceState::Running) && start_exe_present;
                Ok(Some(serde_json::json!({
                    "sbiesvc": format!("{:?}", sbiesvc),
                    "sbiedrv": format!("{:?}", sbiedrv),
                    "start_exe_present": start_exe_present,
                    "ready": ready,
                    "allow_network": current_allow_network(&home),
                    "box_root": paths.box_root.to_string_lossy(),
                })))
            }
            // / 平台自适应总览：一次调用回答「我在什么平台 / 四个
            // executor 开关现在是什么（live）/ 后端探测看到什么 / 沙盒执行现在
            // 是否真的会被兑现」。Windows → Sandboxie 探测（kind=sandboxie）；
            // 其他平台 → 用户态后端逐个探测（kind=userland，含每个后端的
            // 可用性 + 缺口/原因）。`ready` 与 exec_world 装配的就绪语义一致
            // （Windows = Start.exe + SbieSvc Running + engine_owned；非
            // Windows = detect_backend() 选中了后端）。
            "overview" => {
                let executor = current_executor(&home);
                let platform = if cfg!(target_os = "windows") {
                    "windows"
                } else if cfg!(target_os = "linux") {
                    "linux"
                } else if cfg!(target_os = "macos") {
                    "macos"
                } else {
                    "other"
                };
                let (backend_probe, ready) = if cfg!(target_os = "windows") {
                    // 挂载路径去重：service state 只查一次，
                    // SbieSvc/SbieDrv 状态同时喂给 engine_owned_with_states
                    // 与 backend_probe（此前 overview 内部 engine_owned 再查
                    // 一遍 + 前端另发 status/check 各查一遍 = 每次进页
                    // ~8 个 sc spawn）。check 数据（7z / driver_installed /
                    // box_root）一并在 overview 内联回报，前端挂载只发
                    // overview + pending；`status` / `check` 命令保留给手动
                    // 重查与既有消费方。
                    let sbiesvc =
                        nemesis_sandbox::status::service_state(nemesis_sandbox::USERMODE_SERVICE);
                    let sbiedrv =
                        nemesis_sandbox::status::service_state(nemesis_sandbox::DRIVER_SERVICE);
                    let start_exe_present = paths.start_exe().exists();
                    let (sz_available, sz_source) =
                        nemesis_sandbox::extract::seven_zip_status(&paths.runtime_dir);
                    let runtime = paths.runtime_dir.to_string_lossy().to_lowercase();
                    let engine_owned = nemesis_sandbox::status::engine_owned_with_states(
                        &runtime,
                        &[
                            (nemesis_sandbox::DRIVER_SERVICE, sbiedrv),
                            (nemesis_sandbox::USERMODE_SERVICE, sbiesvc),
                        ],
                    );
                    let sbiesvc_running = matches!(sbiesvc, ServiceState::Running);
                    (
                        serde_json::json!({
                            "kind": "sandboxie",
                            "start_exe_present": start_exe_present,
                            "sbiesvc_running": sbiesvc_running,
                            "sbiesvc_state": format!("{sbiesvc:?}"),
                            "sbiedrv_state": format!("{sbiedrv:?}"),
                            "driver_installed": !matches!(sbiedrv, ServiceState::NotFound),
                            "engine_owned": engine_owned,
                            "seven_zip": { "available": sz_available, "source": sz_source },
                            "box_root": paths.box_root.to_string_lossy(),
                        }),
                        start_exe_present && sbiesvc_running && engine_owned,
                    )
                } else {
                    // BUG-20261230-009：探测含真实子进程探针（bwrap 墙钟上限
                    // 5s），async 上下文走 spawn_blocking 形态移出 tokio worker。
                    let backends: Vec<_> =
                        nemesis_sandbox::backend::probe_userland_backends_async()
                            .await
                            .into_iter()
                            .map(|p| {
                                let (availability, detail) = match p.availability {
                                    nemesis_sandbox::backend::Availability::Full => {
                                        ("full", vec![])
                                    }
                                    nemesis_sandbox::backend::Availability::Partial(gaps) => {
                                        ("partial", gaps)
                                    }
                                    nemesis_sandbox::backend::Availability::Unavailable(reason) => {
                                        ("unavailable", vec![reason])
                                    }
                                };
                                serde_json::json!({
                                    "name": p.name,
                                    "form": format!("{:?}", p.form),
                                    "availability": availability,
                                    "detail": detail,
                                })
                            })
                            .collect();
                    // selected 按 config 的 allow_network
                    // 选型（禁网 + bwrap 可用 → bwrap；与 exec_worker::engage
                    // 同一张决策表）。
                    let selected = nemesis_sandbox::backend::detect_backend_async(
                        current_allow_network(&home),
                    )
                    .await
                    .map(|b| b.name().to_string());
                    (
                        serde_json::json!({
                            "kind": "userland",
                            "backends": backends,
                            "selected": selected,
                        }),
                        selected.is_some(),
                    )
                };
                // 状态面（DACL 定向档）：Windows + `acl` feature
                // 下附 DACL 探针；其余平台/形态 = null（前端据型判空隐藏）。
                // engaged 是**代理语义**：dacl 配置开 && 探针可用 ⇒ 下一次
                // executor spawn 走 workspace-dacl 受限令牌路径（与 exec_world
                // 装配点 hook 的 Ok(Some) 判据同源——不窥探 channel 内部令牌
                // 缓存；铸令牌失败那次会按 strict 降级，属于瞬时态）。
                // root_ace 是 standing 树铺设状态的**只读**观测（根达标 =
                // 至少完整铺过一次；状态查询绝不触发打标——零副作用）。
                #[cfg(target_os = "windows")]
                let dacl_probe: serde_json::Value = {
                    use nemesis_sandbox::backend::Availability;
                    let executor_ws = home.join("workspace");
                    let (availability, reason) = match nemesis_sandbox::backend::dacl_availability()
                    {
                        Availability::Full => ("full", None),
                        Availability::Partial(gaps) => ("partial", Some(gaps.join("; "))),
                        Availability::Unavailable(r) => ("unavailable", Some(r)),
                    };
                    let sid = nemesis_sandbox::backend::derive_workspace_sid(&executor_ws).ok();
                    let root_ace = sid.as_deref().and_then(|s| {
                        nemesis_sandbox::backend::root_standing_ace_state(&executor_ws, s)
                            .ok()
                            .map(|(grant, deny_child, is_dir)| {
                                serde_json::json!({
                                    "grant": grant,
                                    "deny_child": deny_child,
                                    "is_dir": is_dir,
                                })
                            })
                    });
                    serde_json::json!({
                        "engaged": executor.acl.dacl && availability != "unavailable",
                        "availability": availability,
                        "availability_reason": reason,
                        "workspace": executor_ws.to_string_lossy(),
                        "workspace_sid": sid,
                        "root_ace": root_ace,
                    })
                };
                #[cfg(not(target_os = "windows"))]
                let dacl_probe: serde_json::Value = serde_json::Value::Null;
                // MXC 护栏后端段（2026-11-14）：编译态 + 探测报告 + 警告文案
                // （单一真相源——前端不硬编码）+ 当前策略面（配置区）。
                // feature 关 = compiled:false（前端据型渲染置灰「未编译」卡，D12）。
                #[cfg(feature = "sandbox-mxc")]
                let mxc_section = {
                    let report = nemesis_sandbox::mxc_backend::probe_mxc_cached(false);
                    serde_json::json!({
                        "compiled": true,
                        "probe": mxc_probe_json(&report),
                        "warning": nemesis_sandbox::mxc_backend::MXC_WARNING,
                        "version": nemesis_sandbox::mxc_backend::MXC_VERSION,
                        "config": {
                            "network": executor.mxc.network,
                            "egress_allow": executor.mxc.egress_allow,
                        },
                    })
                };
                #[cfg(not(feature = "sandbox-mxc"))]
                let mxc_section = serde_json::json!({ "compiled": false });
                Ok(Some(serde_json::json!({
                    "platform": platform,
                    "executor": {
                        // BUG-20261207-035：三态字段投影走生效值——None（键缺席
                        // =档位联动）经 resolve_executor_enabled 与引擎同源裁决
                        // （021 旧形态 unwrap_or(false) 在 strict 档把实开的
                        // 分离投影成关，UI 反向误导）。
                        "enabled": executor_enabled_effective(&home, executor.enabled),
                        "sandbox": executor.sandbox,
                        "allow_network": executor.allow_network,
                        "strict": executor.strict,
                        "backend": executor.backend,
                        "acl": {
                            "dacl": executor.acl.dacl,
                            "strict": executor.acl.strict,
                            "max_files": executor.acl.max_files,
                        },
                    },
                    "dacl": dacl_probe,
                    "mxc": mxc_section,
                    "backend_probe": backend_probe,
                    "ready": ready,
                })))
            }
            // MXC 强制重探（D13「重新检测」按钮后端）：绕进程内缓存 fresh
            // 一发。feature 关 = compiled:false（诚实，不假装探测）。
            "mxc_probe" => {
                #[cfg(feature = "sandbox-mxc")]
                {
                    let report = nemesis_sandbox::mxc_backend::probe_mxc_cached(true);
                    Ok(Some(serde_json::json!({
                        "compiled": true,
                        "probe": mxc_probe_json(&report),
                        "warning": nemesis_sandbox::mxc_backend::MXC_WARNING,
                        "version": nemesis_sandbox::mxc_backend::MXC_VERSION,
                    })))
                }
                #[cfg(not(feature = "sandbox-mxc"))]
                Ok(Some(serde_json::json!({ "compiled": false })))
            }
            "check" => {
                let (sz_available, sz_source) =
                    nemesis_sandbox::extract::seven_zip_status(&paths.runtime_dir);
                let sbiesvc =
                    nemesis_sandbox::status::service_state(nemesis_sandbox::USERMODE_SERVICE);
                let sbiedrv =
                    nemesis_sandbox::status::service_state(nemesis_sandbox::DRIVER_SERVICE);
                let start_exe_present = paths.start_exe().exists();
                let driver_installed = !matches!(sbiedrv, ServiceState::NotFound);
                let sbiesvc_running = matches!(sbiesvc, ServiceState::Running);
                Ok(Some(serde_json::json!({
                    "seven_zip": { "available": sz_available, "source": sz_source },
                    "sandboxie": {
                        "files_acquired": start_exe_present,
                        "driver_installed": driver_installed,
                        "sbiesvc_running": sbiesvc_running,
                    },
                    "allow_network": current_allow_network(&home),
                })))
            }
            "pending" => {
                // BUG-20261123-039：同收容 backstop——只列工作区子树待提交
                // 文件（与 CLI `sandbox pending` 同源），盒外镜像不入清单。
                let up = user_profile();
                let all = nemesis_sandbox::pending::pending_workspace(
                    &paths.box_root,
                    &paths.home.join("workspace"),
                    &up,
                )
                .map_err(|e| format!("enumerate box: {e}"))?;
                let files: Vec<_> = all
                    .into_iter()
                    .map(|p| {
                        serde_json::json!({
                            "real_path": p.real_path.to_string_lossy(),
                            "size": p.size,
                        })
                    })
                    .collect();
                Ok(Some(serde_json::json!({ "files": files })))
            }
            "commit" => {
                // Sync selected (or all) box files → real disk.
                let (all, files) = parse_selection(&data.unwrap_or_default());
                let to_commit = select_box_files(&paths, all, &files)?;
                let mut committed = 0usize;
                let mut errors: Vec<String> = Vec::new();
                for p in &to_commit {
                    match nemesis_sandbox::pending::commit_file(p) {
                        Ok(_) => committed += 1,
                        Err(e) => errors.push(format!("{}: {e}", p.real_path.display())),
                    }
                }
                Ok(Some(serde_json::json!({
                    "committed": committed,
                    "total": to_commit.len(),
                    "errors": errors,
                })))
            }
            "delete" => {
                // Delete selected (or all) box files — removes the in-box virtual
                // file only; the real disk path is never touched. Same selection
                // logic as "commit".
                let (all, files) = parse_selection(&data.unwrap_or_default());
                let to_delete = select_box_files(&paths, all, &files)?;
                let mut deleted = 0usize;
                let mut errors: Vec<String> = Vec::new();
                for p in &to_delete {
                    match nemesis_sandbox::pending::delete_file(p) {
                        Ok(true) => deleted += 1,
                        Ok(false) => {} // already gone — not an error
                        Err(e) => errors.push(format!("{}: {e}", p.real_path.display())),
                    }
                }
                Ok(Some(serde_json::json!({
                    "deleted": deleted,
                    "total": to_delete.len(),
                    "errors": errors,
                })))
            }
            "install_7z" => {
                nemesis_sandbox::extract::resolve_seven_zip(&paths.runtime_dir)
                    .await
                    .map_err(|e| format!("7z install: {e}"))?;
                Ok(Some(serde_json::json!({ "ok": true })))
            }
            "install_sandboxie" => {
                // Acquire files only (download + extract) — no driver, no UAC.
                nemesis_sandbox::install::install(&paths)
                    .await
                    .map_err(|e| format!("acquire files: {e}"))?;
                Ok(Some(serde_json::json!({ "ok": true })))
            }
            "start" => {
                run_cli_subcmd(&home, "start").await?;
                set_executor_config(&home, true, true)?;
                Ok(Some(
                    serde_json::json!({ "ok": true, "restart_required": true }),
                ))
            }
            "stop" => {
                run_cli_subcmd(&home, "stop").await?;
                set_executor_config(&home, false, false)?;
                Ok(Some(
                    serde_json::json!({ "ok": true, "restart_required": true }),
                ))
            }
            "open_box" => {
                // 单一归宿（2026-11-14 收编）：host explorer 打开盒目录走
                // shell_open（Windows 臂含前台看门——后台 spawn 开窗落后
                // 台根修）。非 Windows 本命令诚实报错（盒是 Sandboxie
                // Windows-only 概念）。
                #[cfg(target_os = "windows")]
                {
                    crate::handlers::shell_open::open_dir(&paths.box_root)?;
                    Ok(Some(serde_json::json!({ "ok": true })))
                }
                #[cfg(not(target_os = "windows"))]
                Err("open_box 仅限 Windows（Sandboxie 盒目录）".to_string())
            }
            // Open an explorer window INSIDE the box: Start.exe /box:NemesisBox explorer.exe.
            // Unlike open_box (host explorer viewing the box folder), this runs explorer as
            // a boxed process — anything the user launches from it (cmd, browser, installer)
            // inherits the box via Sandboxie process-tree propagation. cwd = %USERPROFILE%.
            "open_explorer" => {
                let start_exe = paths.start_exe();
                let ready = matches!(
                    nemesis_sandbox::status::service_state(nemesis_sandbox::USERMODE_SERVICE),
                    ServiceState::Running
                ) && start_exe.exists();
                if !ready {
                    return Err("sandbox not ready — start the engine first".into());
                }
                #[cfg(target_os = "windows")]
                {
                    // 黑窗根修：统一压 CREATE_NO_WINDOW（仓库
                    // 纪律：生产路径 spawn 一律）。GUI 窗口（盒内 explorer）
                    // 是程序自建，不受此 flags 影响。
                    use std::os::windows::process::CommandExt;
                    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                    std::process::Command::new(start_exe)
                        .arg(format!("/box:{}", nemesis_sandbox::DEFAULT_BOX_NAME))
                        .arg("explorer.exe")
                        .arg(user_profile())
                        .creation_flags(CREATE_NO_WINDOW)
                        .spawn()
                        .map_err(|e| format!("spawn in-box explorer: {e}"))?;
                }
                Ok(Some(serde_json::json!({ "ok": true })))
            }
            // Toggle the box-level network switch (AllowNetworkAccess). Persists to config,
            // rewrites Sandboxie.ini, and reloads Sandboxie so NEW box processes pick up the
            // new rule. Already-running box processes keep their old network state until
            // restarted (Sandboxie WFP caches BlockInternet per-process; reload doesn't
            // refresh it). reload is fire-and-forget — Start.exe exits right after re-reading.
            "set_network" => {
                let enabled = data
                    .as_ref()
                    .and_then(|d| d.get("enabled"))
                    .and_then(|v| v.as_bool())
                    .ok_or("set_network requires { enabled: bool }")?;
                update_executor(&home, |e| {
                    e.allow_network = enabled;
                })?;
                // 写穿透清单（第四轮横扫 2026-11-27 建立面；第八轮横扫
                // 2026-11-27 改全景单一真相源）：整文件重写必须带 home 域
                // **全景**（workspace 级 + agents/* 逐 agent，与 CLI
                // `sandbox start` / 装配期 upsert 同一
                // `global_write_through_roots` 真相源）——此前只带 workspace
                // 级：agent 级线被网络开关一翻转就抹掉，窗口期内镜像写困盒
                // 静默丢失（且 `sandbox pending/commit` 只枚举工作区子树，
                // 救不回）。
                let write_through =
                    nemesis_agent::knowledge::global_write_through_roots(&home.join("workspace"));
                nemesis_sandbox::ini::write_sandboxie_ini(
                    &paths.ini_path,
                    nemesis_sandbox::DEFAULT_BOX_NAME,
                    &paths.box_root,
                    enabled,
                    &write_through,
                )
                .map_err(|e| format!("rewrite Sandboxie.ini: {e}"))?;
                #[cfg(target_os = "windows")]
                {
                    // 黑窗根修：同上，统一压 CREATE_NO_WINDOW。
                    use std::os::windows::process::CommandExt;
                    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                    std::process::Command::new(paths.start_exe())
                        .arg("/reload")
                        .creation_flags(CREATE_NO_WINDOW)
                        .spawn()
                        .map_err(|e| format!("spawn Start.exe /reload: {e}"))?;
                }
                Ok(Some(serde_json::json!({
                    "ok": true,
                    "allow_network": enabled,
                    "restart_hint": "newly started box processes pick this up immediately; already-open ones need reopening",
                })))
            }
            // / executor 开关的逐字段变更（Linux 联动开关 + 全平台
            // strict 开关走这里）。每个 bool 只在**显式出现**时应用，其余兄弟
            // 字段原样保留（update_executor 逐字段合并）；出现但非 bool → 报
            // 错（不静默忽略）。注意：Windows 的盒级联网开关仍走 `set_network`
            // （那里还有 Sandboxie.ini 重写 + /reload 副作用）；Linux/macOS 的
            // allow_network 直接经此处生效（无 Sandboxie 副作用）。
            "set_config" => {
                let d = data.clone().unwrap_or_default();
                let get_bool = |key: &str| -> Result<Option<bool>, String> {
                    match d.get(key) {
                        None => Ok(None),
                        Some(v) => v.as_bool().map(Some).ok_or_else(|| {
                            format!("set_config field '{key}' must be a bool, got: {v}")
                        }),
                    }
                };
                let enabled = get_bool("enabled")?;
                let sandbox = get_bool("sandbox")?;
                let allow_network = get_bool("allow_network")?;
                let strict = get_bool("strict")?;
                // DACL 定向档三键（配置页批次 5；与全局 executor.strict 是
                // 两个键——acl.strict 只作用于 ACL 档内部）。max_files 是
                // u32 非 bool，单独取（0 = 诚实拒绝，缺省 20000）。
                let acl_dacl = get_bool("acl_dacl")?;
                let acl_strict = get_bool("acl_strict")?;
                let acl_max_files = match d.get("acl_max_files") {
                    None => None,
                    Some(v) => {
                        let n = v.as_u64().ok_or_else(|| {
                            format!("set_config field 'acl_max_files' must be a u32, got: {v}")
                        })?;
                        if n == 0 || n > u32::MAX as u64 {
                            return Err(format!(
                                "set_config field 'acl_max_files' must be 1..={} (0 无意义，缺省 20000)",
                                u32::MAX
                            ));
                        }
                        Some(n as u32)
                    }
                };
                // MXC 护栏后端三键（2026-11-14）：backend 值域 loud 校验
                // （auto/sandboxie/acl/mxc——与 nemesis-config 选型同词表）；
                // mxc_network ∈ {open, locked}；egress_allow 逐条非空 + 带
                // '/'（CIDR 形态，与 mxc_backend 构造同校验，双保险）。
                let backend = match d.get("backend") {
                    None => None,
                    Some(v) => {
                        let s = v.as_str().ok_or_else(|| {
                            format!("set_config field 'backend' must be a string, got: {v}")
                        })?;
                        if !matches!(s, "auto" | "sandboxie" | "acl" | "mxc") {
                            return Err(format!(
                                "set_config field 'backend' 未知值 '{s}'（合法 auto|sandboxie|acl|mxc）"
                            ));
                        }
                        Some(s.to_string())
                    }
                };
                let mxc_network = match d.get("mxc_network") {
                    None => None,
                    Some(v) => {
                        let s = v.as_str().ok_or_else(|| {
                            format!("set_config field 'mxc_network' must be a string, got: {v}")
                        })?;
                        if !matches!(s, "open" | "locked") {
                            return Err(format!(
                                "set_config field 'mxc_network' 未知值 '{s}'（合法 open|locked）"
                            ));
                        }
                        Some(s.to_string())
                    }
                };
                let mxc_egress_allow = match d.get("mxc_egress_allow") {
                    None => None,
                    Some(v) => {
                        let arr = v.as_array().ok_or_else(|| {
                            format!(
                                "set_config field 'mxc_egress_allow' must be an array, got: {v}"
                            )
                        })?;
                        let mut out = Vec::new();
                        for item in arr {
                            let s = item.as_str().ok_or_else(|| {
                                format!("set_config field 'mxc_egress_allow' entries must be strings, got: {item}")
                            })?;
                            if s.is_empty() || !s.contains('/') {
                                return Err(format!(
                                    "set_config field 'mxc_egress_allow' 条目 '{s}' 不是合法 CIDR（期望 `cidr` 或 `cidr:port`）"
                                ));
                            }
                            out.push(s.to_string());
                        }
                        Some(out)
                    }
                };
                if enabled.is_none()
                    && sandbox.is_none()
                    && allow_network.is_none()
                    && strict.is_none()
                    && acl_dacl.is_none()
                    && acl_strict.is_none()
                    && acl_max_files.is_none()
                    && backend.is_none()
                    && mxc_network.is_none()
                    && mxc_egress_allow.is_none()
                {
                    return Err(
                        "set_config requires at least one of { enabled, sandbox, allow_network, strict, acl_dacl, acl_strict: bool } or { acl_max_files: u32 } or { backend, mxc_network: string } or { mxc_egress_allow: string[] }"
                            .into(),
                    );
                }
                update_executor(&home, |e| {
                    if let Some(v) = enabled {
                        // BUG-20261207-021：三态字段显式意志落 Some（见 set_executor_config）。
                        e.enabled = Some(v);
                    }
                    if let Some(v) = sandbox {
                        e.sandbox = v;
                    }
                    if let Some(v) = allow_network {
                        e.allow_network = v;
                    }
                    if let Some(v) = strict {
                        e.strict = v;
                    }
                    if let Some(v) = acl_dacl {
                        e.acl.dacl = v;
                    }
                    if let Some(v) = acl_strict {
                        e.acl.strict = v;
                    }
                    if let Some(v) = acl_max_files {
                        e.acl.max_files = v;
                    }
                    if let Some(v) = backend {
                        e.backend = v;
                    }
                    if let Some(v) = mxc_network {
                        e.mxc.network = v;
                    }
                    if let Some(v) = mxc_egress_allow {
                        e.mxc.egress_allow = v;
                    }
                })?;
                let now = current_executor(&home);
                Ok(Some(serde_json::json!({
                    "ok": true,
                    "executor": {
                        // BUG-20261207-035：同 overview——None（键缺席）走
                        // 档位联动生效值，显式键照读。
                        "enabled": executor_enabled_effective(&home, now.enabled),
                        "sandbox": now.sandbox,
                        "allow_network": now.allow_network,
                        "strict": now.strict,
                        "backend": now.backend,
                        "mxc": {
                            "network": now.mxc.network,
                            "egress_allow": now.mxc.egress_allow,
                        },
                        "acl": {
                            "dacl": now.acl.dacl,
                            "strict": now.acl.strict,
                            "max_files": now.acl.max_files,
                        },
                    },
                    // enabled 决定装配期是否建通道（agent 重启才生效）；sandbox
                    // /strict 是 live probe，下一次工具调用即生效。acl 三键同为
                    // live（hook 每次调用时读 config；dacl 开启后的令牌铸造是
                    // 一次性的——关了再开需重启 Agent 重新铸造）。
                    "restart_hint": "executor.enabled 变更需重启 Agent；sandbox/strict/acl 三键对后续工具调用实时生效",
                })))
            }
            // 用户态沙盒自检（一次性子进程探针；Windows / 无后端
            // → supported:false，不 spawn）。
            "self_test" => self.self_test(&home).await,
            // 沙盒拒绝台账查询。台账是沙盒层自有观测面
            // （<workspace>/logs/sandbox_denials.jsonl，executor 子进程侧经
            // nemesis_sandbox::denial 写入），这里只读：limit 缺省 50、上限
            // 500（防一次拖全量），最新在前。不接安全审计链（Merkle 链照旧）。
            "denials.list" => {
                let limit = data
                    .as_ref()
                    .and_then(|d| d.get("limit"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(50)
                    .clamp(1, 500) as usize;
                // （复查）：工作区取 ctx.workspace（gateway 装配
                // 时注入的真实工作区——executor 子进程的台账也写在那份工作区
                // 的 logs/ 下），仅在其缺省时回落 `home/workspace` 约定（旧
                // 形态/未装配 ctx）。此前硬编码 join 使 NEMESISBOT_HOME 指向
                // 非默认布局时台账永远查空。
                let workspace = ctx
                    .workspace
                    .clone()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join("workspace"));
                let mut denials: Vec<serde_json::Value> =
                    nemesis_sandbox::denial::read_denials(&workspace, limit)
                        .into_iter()
                        .map(|r| {
                            serde_json::json!({
                                "ts": r.ts,
                                "backend": r.backend,
                                "op": r.op,
                                "target": r.target,
                                "reason": r.reason,
                                "model_visible": r.model_visible,
                            })
                        })
                        .collect();
                // 文件序 = 时间序 → 反转为「最新在前」展示。
                denials.reverse();
                Ok(Some(serde_json::json!({
                    "denials": denials,
                    "count": denials.len(),
                    "limit": limit,
                    "ledger": nemesis_sandbox::denial::ledger_path(&workspace).to_string_lossy(),
                })))
            }
            other => Err(format!("unknown sandbox command: {other}")),
        }
    }
}

impl SandboxHandler {
    /// 用户态沙盒自检。探测「沙盒真的拦得住吗」——在**一次性子进程**
    /// 里跑三条探针（workspace 外写 / 网络出站 / workspace 内写对照组），把
    /// 每条的 blocked + 原始证据如实回给前端。绝不 gateway 进程内自装：
    /// landlock 规则不可逆，装上就把 gateway 永久锁小了。
    ///
    /// 后端分派（与 exec_worker::engage 同一张决策表）：
    /// - 无后端（Windows / landlock+bwrap 都不可用）→ `{supported:false}`；
    /// - SelfApply（landlock）→ 子进程 `sandbox selftest-child` 带
    ///   `NEMESISBOT_SELFTEST_ENGAGE=1` 自装后探测；
    /// - WrapCommand（bwrap / Seatbelt）→ 用后端包装同一条子命令
    ///   （`NEMESISBOT_SELFTEST_BOXED=1`，盒内实例跳过自装）。
    async fn self_test(&self, home: &std::path::Path) -> Result<Option<serde_json::Value>, String> {
        // BUG-20261230-009：选型含真实子进程探针，async 上下文走
        // spawn_blocking 形态移出 tokio worker。
        use nemesis_sandbox::backend::{BackendForm, detect_backend_async};

        let workspace = home.join("workspace");
        std::fs::create_dir_all(&workspace)
            .map_err(|e| format!("create workspace for selftest: {e}"))?;

        // 先读网络要求再选后端（禁网 + bwrap 可用 → 自检
        // 走 bwrap，测的才是真实强制链）。
        let allow_network = current_allow_network(home);
        let Some(backend) = detect_backend_async(allow_network).await else {
            return Ok(Some(serde_json::json!({
                "supported": false,
                "backend": serde_json::Value::Null,
                "checks": [],
                "note": if cfg!(target_os = "windows") {
                    "Windows 由 Sandboxie（内核强制）承担沙盒，无用户态后端可自检"
                } else {
                    "本机无可用用户态沙盒后端（landlock / bwrap 均不可用）"
                },
            })));
        };

        let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("sandbox").arg("selftest-child");
        match backend.form() {
            BackendForm::SelfApply => {
                cmd.env("NEMESISBOT_SELFTEST_ENGAGE", "1");
            }
            BackendForm::WrapCommand => {
                let conf = nemesis_sandbox::backend::SandboxConf {
                    writable_roots: vec![workspace.clone()],
                    read_exec_roots: vec![std::path::PathBuf::from("/")],
                    allow_network,
                    label: "selftest".to_string(),
                };
                cmd = backend
                    .wrap_command(&conf, &cmd)
                    .map_err(|e| format!("wrap selftest child with {}: {e}", backend.name()))?;
                cmd.env("NEMESISBOT_SELFTEST_BOXED", "1");
            }
        }
        cmd.env("NEMESISBOT_SELFTEST_WORKSPACE", &workspace)
            .env(
                "NEMESISBOT_SELFTEST_ALLOW_NETWORK",
                if allow_network { "1" } else { "0" },
            )
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());

        // Probe child is short-lived (network probe bounded at 3s) but goes
        // through process spawn + landlock engage — give it 30s. tokio Command
        // + kill_on_drop so the timeout future's drop reaps a hung child
        // (a plain spawn_blocking would leak it past the deadline).
        let mut cmd = tokio::process::Command::from(cmd);
        cmd.kill_on_drop(true);
        let output = tokio::time::timeout(std::time::Duration::from_secs(30), cmd.output())
            .await
            .map_err(|_| "selftest child timed out (30s)".to_string())?
            .map_err(|e| format!("spawn selftest child: {e}"))?;

        let stdout = nemesis_utils::child_decode::decode_child_output(&output.stdout);
        // Reverse-scan for the first PARSEABLE line: wrapper backends (bwrap
        // 等) may print trailing noise after the child's JSON verdict line.
        let verdict = stdout
            .lines()
            .rev()
            .filter(|l| !l.trim().is_empty())
            .find_map(|l| serde_json::from_str::<serde_json::Value>(l).ok());
        let form = match backend.form() {
            BackendForm::SelfApply => "self_apply",
            BackendForm::WrapCommand => "wrap_command",
        };
        let base = serde_json::json!({
            "supported": true,
            "backend": backend.name(),
            "form": form,
            "allow_network": allow_network,
        });
        let obj = base.as_object().expect("literal json object");
        match verdict {
            Some(v) if v.get("ok").and_then(|b| b.as_bool()) == Some(true) => {
                let mut o = obj.clone();
                o.insert("probe_ok".into(), serde_json::Value::Bool(true));
                o.insert(
                    "checks".into(),
                    v.get("checks").cloned().unwrap_or_default(),
                );
                Ok(Some(serde_json::Value::Object(o)))
            }
            Some(v) => {
                let mut o = obj.clone();
                o.insert("probe_ok".into(), serde_json::Value::Bool(false));
                o.insert(
                    "error".into(),
                    v.get("error")
                        .cloned()
                        .unwrap_or_else(|| "probe child reported failure".into()),
                );
                o.insert(
                    "checks".into(),
                    v.get("checks").cloned().unwrap_or_default(),
                );
                Ok(Some(serde_json::Value::Object(o)))
            }
            None => {
                let stderr = nemesis_utils::child_decode::decode_child_output(&output.stderr);
                let mut o = obj.clone();
                o.insert("probe_ok".into(), serde_json::Value::Bool(false));
                o.insert(
                    "error".into(),
                    serde_json::json!(format!(
                        "selftest child produced no JSON verdict (status {}): {}",
                        output.status,
                        stderr.trim().chars().take(200).collect::<String>()
                    )),
                );
                o.insert("checks".into(), serde_json::json!([]));
                Ok(Some(serde_json::Value::Object(o)))
            }
        }
    }
}

#[cfg(test)]
mod tests;

// (, quality-hardening goal 冲刺 web): fake-box-tree
// selection/commit/delete paths + set_executor_config + set_config
// allow_network arm. All offline — no Sandboxie/UAC/downloads.
#[cfg(test)]
mod s10b_tests;

// AGT 覆盖率批次：Default+命令表面、pending 的 box_root 为
// 文件时 enumerate 错误臂、set_network 的 ini 重写失败臂与 Start.exe 缺失
// spawn 失败臂。run_cli_subcmd/真下载/真开窗臂豁免（见 agt_tests 文件头注）。
#[cfg(test)]
mod agt_tests;

// sandbox.denials.list 查询面（空账 / 种子账 / limit 截断
// 与上限 / 最新在前）。
#[cfg(test)]
mod denials_tests;

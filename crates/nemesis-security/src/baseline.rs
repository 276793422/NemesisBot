//! #12 环境基线核查（W3 批二，2026-12-05）。
//!
//! 环境漂移的可观测面：五族检查项纯函数化（每项 pass/warn/fail/info +
//! 明细），汇总成报告落 `<workspace>/logs/security_baseline/<ts>.json`，
//! WARN 级偏离接入 #53 事件流（kind=`baseline_drift`，批一预留枚举）。
//!
//! **触发三路**：
//! - gateway 启动异步跑（spawn_blocking，不阻塞装配；首跑带 15s 端口
//!   宽限——web/cluster 端口 bind 晚于本模块装配点，不宽限会假警）；
//! - 周期循环（间隔可配缺省 24h，`security.baseline.interval_secs`）；
//! - WSAPI `security.baseline.run` / CLI `security baseline` 手动触发
//!   （不受 `enabled` 闸——显式意志）。
//!
//! **五族检查**（计划 §五）：
//! 1. OS 版本（report-only，不做版本强制闸）；
//! 2. 敏感文件 ACL：config.json / credentials.yaml / auth.json / vault.enc /
//!    IDENTITY.md——Windows icacls 检查非所有者授权项，POSIX mode 非 owner-only
//!    WARN（cfg 分平台）；
//! 3. 声明端口对照：config 声明的 web/cluster 端口实际监听探测（声明了没
//!    监听 = WARN；反向「未声明却在监听」的枚举 v1 不做——诚实边界注记）；
//! 4. 外部依赖版本线：git/curl/7z 与编译期内置已知版本线比对，低于线 WARN
//!    （**不做在线 CVE 拉取**，离线自托管语义）；
//! 5. 沙盒健康度：经 `Option` 探针闭包注入（本 crate **不依赖**
//!    nemesis-sandbox——customize 明文「不建强制依赖」，{security,无sandbox}
//!    是合法组合）。探针缺省 = Info（宿主未接沙盒子系统）。
//!
//! `fail` 只用于「探测本身失败」（如 icacls 输出不可解析）——不能判定 ≠
//! 有偏离；偏离一律 WARN（进度纪律：fail 是环境噪声不是漂移证据）。

use std::io::Write as _;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// 报告目录名（`<workspace>/logs/` 之下，与 security_alerts 同级模式）。
pub const REPORT_DIR: &str = "security_baseline";
/// 周期间隔缺省（`interval_secs` 0/缺席归一）。24h。
pub const DEFAULT_INTERVAL_SECS: u64 = 86_400;
/// 子进程超时（版本探测/icacls 都是毫秒级命令；5s 已是数倍裕量）。
const CMD_TIMEOUT: Duration = Duration::from_secs(5);
/// 端口 TCP connect 探测超时（本机回环，1.5s 裕量足够）。
const PORT_PROBE_TIMEOUT: Duration = Duration::from_millis(1_500);
/// 启动触发轮的端口重试等待（web server bind 晚于装配点的残余竞态）。
const STARTUP_PORT_RETRY_WAIT: Duration = Duration::from_secs(2);
/// Windows 子进程隐藏控制台窗口（gateway 常驻无窗口，子进程不抢焦点）。
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// ---------------------------------------------------------------------------
// 类型
// ---------------------------------------------------------------------------

/// 检查项四态。`fail` = 探测本身失败（不能判定）；偏离一律 `warn`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
    Info,
}

impl CheckStatus {
    /// 探针字符串词表映射（nemesis-sandbox `baseline_probe` 返回
    /// `&'static str` 解耦态；未知值落 Info 不 panic）。
    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "pass" => Self::Pass,
            "warn" => Self::Warn,
            "fail" => Self::Fail,
            _ => Self::Info,
        }
    }
}

/// 单个检查项。`family` ∈ os / acl / ports / deps / sandbox。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckItem {
    pub id: String,
    pub family: String,
    pub status: CheckStatus,
    pub detail: String,
}

impl CheckItem {
    fn new(id: &str, family: &str, status: CheckStatus, detail: impl Into<String>) -> Self {
        Self {
            id: id.to_string(),
            family: family.to_string(),
            status,
            detail: detail.into(),
        }
    }
}

/// 汇总计数。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BaselineSummary {
    pub pass: u32,
    pub warn: u32,
    pub fail: u32,
    pub info: u32,
}

/// 一轮基线核查报告（JSON 落盘形态）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaselineReport {
    /// RFC3339 UTC。
    pub ts: String,
    pub ts_ms: u64,
    /// startup / periodic / manual。
    pub trigger: String,
    pub summary: BaselineSummary,
    pub items: Vec<CheckItem>,
}

/// 沙盒健康探针闭包形态（宿主注入，见模块文档第 5 族）。
pub type SandboxProbe = dyn Fn() -> (CheckStatus, String) + Send + Sync;

// ---------------------------------------------------------------------------
// 主入口
// ---------------------------------------------------------------------------

/// 跑一轮基线核查：执行五族检查 → WARN 接入 #53 事件流 → 报告落盘。
/// 全程同步阻塞（进程 spawn + TCP connect）——调用方放 `spawn_blocking`。
pub fn run_baseline(
    workspace: &Path,
    home: &Path,
    raw_config: &serde_json::Value,
    trigger: &str,
    sandbox_probe: Option<&SandboxProbe>,
) -> BaselineReport {
    let mut items = Vec::new();
    items.push(check_os());
    items.extend(check_sensitive_acls(home, workspace));
    items.extend(check_declared_ports(raw_config, trigger));
    items.extend(check_external_deps());
    items.push(match sandbox_probe {
        Some(p) => {
            let (status, detail) = p();
            CheckItem::new("sandbox.engine", "sandbox", status, detail)
        }
        None => CheckItem::new(
            "sandbox.engine",
            "sandbox",
            CheckStatus::Info,
            "探针未注入（宿主未接沙盒子系统；nemesisbot 为 sandbox feature 闸下注入）",
        ),
    });
    let report = BaselineReport::new(trigger, items);
    emit_baseline_warns(&report);
    match write_report(workspace, &report) {
        Ok(path) => tracing::info!(
            "[security-baseline] 报告落盘 {}（pass={} warn={} fail={} info={}）",
            path.display(),
            report.summary.pass,
            report.summary.warn,
            report.summary.fail,
            report.summary.info
        ),
        Err(e) => tracing::warn!("[security-baseline] 报告落盘失败（观测降级，不阻断）: {e}"),
    }
    report
}

impl BaselineReport {
    fn new(trigger: &str, items: Vec<CheckItem>) -> Self {
        let now = chrono::Utc::now();
        let mut summary = BaselineSummary::default();
        for it in &items {
            match it.status {
                CheckStatus::Pass => summary.pass += 1,
                CheckStatus::Warn => summary.warn += 1,
                CheckStatus::Fail => summary.fail += 1,
                CheckStatus::Info => summary.info += 1,
            }
        }
        Self {
            ts: now.to_rfc3339(),
            // 1970 后毫秒，现役时钟非负——cast 安全。
            ts_ms: now.timestamp_millis().max(0) as u64,
            trigger: trigger.to_string(),
            summary,
            items,
        }
    }
}

/// WARN 级偏离 → #53 事件流（单一发射漏斗；手动测试可直接调）。
/// 内置规则只放 critical——默认部署 WARN 只进报告不进 jsonl/出口，与
/// estop release=Low 同款「报告文件是主产物」语义；要路由需显式规则。
pub fn emit_baseline_warns(report: &BaselineReport) {
    for item in &report.items {
        if item.status == CheckStatus::Warn {
            crate::alert::emit(
                crate::alert::AlertKind::BaselineDrift,
                crate::alert::AlertLevel::Medium,
                "",
                "baseline",
                format!("[{}::{}] {}", item.family, item.id, item.detail),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 报告落盘与读取
// ---------------------------------------------------------------------------

/// 报告落盘：`<workspace>/logs/security_baseline/<YYYYMMDD_HHMMSS_mmm>.json`
///（毫秒后缀保证同秒多轮文件名不撞）。写失败 = 观测降级（调用方 WARN）。
/// 留存归 logs_sweeper `security_baseline` 族 TTL 清扫（BUG-20261219-011）。
pub fn write_report(workspace: &Path, report: &BaselineReport) -> std::io::Result<PathBuf> {
    let dir = workspace.join("logs").join(REPORT_DIR);
    std::fs::create_dir_all(&dir)?;
    let now = chrono::Utc::now();
    let name = format!("{}.json", now.format("%Y%m%d_%H%M%S_%3f"));
    let path = dir.join(name);
    let mut body = serde_json::to_string_pretty(report)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    body.push('\n');
    let mut f = std::fs::File::create(&path)?;
    f.write_all(body.as_bytes())?;
    Ok(path)
}

/// 读最新报告（文件名倒序首个 = 时间最新，与 alert jsonl 同款扫描纪律）。
pub fn latest_report(workspace: &Path) -> Option<(PathBuf, serde_json::Value)> {
    let dir = workspace.join("logs").join(REPORT_DIR);
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    // 显式排序（NTFS/ext4 字典序差异是平台实现细节——CLAUDE.md 纪律）。
    files.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    for path in files {
        if let Ok(text) = std::fs::read_to_string(&path)
            && let Ok(v) = serde_json::from_str::<serde_json::Value>(&text)
        {
            return Some((path, v));
        }
    }
    None
}

// ---------------------------------------------------------------------------
// 子进程超时 helper（std Command 无超时——spawn + try_wait 轮询）
// ---------------------------------------------------------------------------

fn run_cmd_timeout(program: &str, args: &[&str], timeout: Duration) -> Result<Output, String> {
    let mut cmd = Command::new(program);
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| format!("spawn {program}: {e}"))?;
    // BUG-20261227-078（BUG-20261221-035 同族）：spawn 后立刻并行 drain 两管道；
    // 轮询 try_wait 全程不读管道时，输出超管道缓冲区即子进程阻塞在写 → 假超时。
    // post-exit 也不再走 wait_with_output 的无界 EOF 读（孙进程继承管道挂死族），
    // 改 drain 线程收敛后手工组装 Output。
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_drain = std::thread::spawn(move || {
        use std::io::Read as _;
        let mut buf = Vec::new();
        if let Some(mut s) = stdout_pipe {
            let _ = s.read_to_end(&mut buf);
        }
        buf
    });
    let stderr_drain = std::thread::spawn(move || {
        use std::io::Read as _;
        let mut buf = Vec::new();
        if let Some(mut s) = stderr_pipe {
            let _ = s.read_to_end(&mut buf);
        }
        buf
    });
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    // kill 后管道 EOF，drain 线程收敛；join 回收（不 detach）。
                    let _ = stdout_drain.join();
                    let _ = stderr_drain.join();
                    return Err(format!("{program} 超时（{:?}）", timeout));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                // wait Err：句柄状态不明，kill 兜底收敛 EOF 后回收 drain
                // （原形态直接上抛 = 子进程 + drain 线程双泄漏）。
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_drain.join();
                let _ = stderr_drain.join();
                return Err(format!("wait {program}: {e}"));
            }
        }
    };
    Ok(Output {
        status,
        stdout: stdout_drain.join().unwrap_or_default(),
        stderr: stderr_drain.join().unwrap_or_default(),
    })
}

fn output_text(out: &Output) -> String {
    // BUG-20261231-006：cmd /c ver（OEM 码页「版本」label）与 icacls 主体名
    // （CJK 用户名）都依赖 OEM 码页回落——单一入口接线 child_decode。
    nemesis_utils::child_decode::decode_child_output(&out.stdout)
}

// ---------------------------------------------------------------------------
// 第 1 族：OS 版本（report-only）
// ---------------------------------------------------------------------------

fn check_os() -> CheckItem {
    let (status, detail) = if cfg!(windows) {
        match run_cmd_timeout("cmd", &["/c", "ver"], CMD_TIMEOUT) {
            Ok(out) => {
                let text = output_text(&out);
                let line = text.lines().map(str::trim).find(|l| !l.is_empty());
                match line {
                    Some(l) => (CheckStatus::Pass, l.to_string()),
                    None => (
                        CheckStatus::Info,
                        "ver 输出为空（report-only，不影响结论）".to_string(),
                    ),
                }
            }
            Err(e) => (CheckStatus::Info, format!("无法获取 Windows 版本: {e}")),
        }
    } else {
        match run_cmd_timeout("uname", &["-s", "-r"], CMD_TIMEOUT) {
            Ok(out) => {
                let text = output_text(&out).trim().to_string();
                if text.is_empty() {
                    (
                        CheckStatus::Info,
                        "uname 输出为空（report-only，不影响结论）".to_string(),
                    )
                } else {
                    (CheckStatus::Pass, text)
                }
            }
            Err(e) => (CheckStatus::Info, format!("无法获取内核版本: {e}")),
        }
    };
    CheckItem::new("os.version", "os", status, detail)
}

// ---------------------------------------------------------------------------
// 第 2 族：敏感文件 ACL
// ---------------------------------------------------------------------------

/// 敏感文件清单（单一真相源：credentials 路径走
/// `nemesis_config::credentials_path_for_home`，vault 路径走
/// `nemesis_path::resolve_vault_path_in_workspace`——不手搓）。
/// identity.json 形态在本仓不存在（人格是 IDENTITY.md），按计划口径
/// 以 IDENTITY.md + auth.json 替代。
fn sensitive_files(home: &Path, workspace: &Path) -> Vec<(&'static str, PathBuf)> {
    let creds = nemesis_config::credentials::credentials_path_for_home(home);
    let auth = creds
        .parent()
        .map(|d| d.join("auth.json"))
        .unwrap_or_else(|| workspace.join("config").join("auth.json"));
    vec![
        ("acl.config_json", home.join("config.json")),
        ("acl.credentials_yaml", creds),
        ("acl.auth_json", auth),
        (
            "acl.vault_enc",
            nemesis_path::resolve_vault_path_in_workspace(workspace),
        ),
        ("acl.identity_md", workspace.join("IDENTITY.md")),
    ]
}

fn check_sensitive_acls(home: &Path, workspace: &Path) -> Vec<CheckItem> {
    sensitive_files(home, workspace)
        .into_iter()
        .map(|(id, path)| check_acl_item(id, &path))
        .collect()
}

fn check_acl_item(id: &str, path: &Path) -> CheckItem {
    if !path.exists() {
        return CheckItem::new(
            id,
            "acl",
            CheckStatus::Info,
            "文件不存在（尚未生成，缺席不判）",
        );
    }
    #[cfg(windows)]
    {
        check_acl_item_windows(id, path)
    }
    #[cfg(unix)]
    {
        check_acl_item_unix(id, path)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = path;
        CheckItem::new(
            id,
            "acl",
            CheckStatus::Info,
            "平台无 ACL 探测实现（诚实降级）",
        )
    }
}

/// Windows：icacls 全量授权行解析——任何「非所有者白名单」主体拿到
/// 读/写能力 = WARN（Everyone/Users/Authentic-Users 及本机其他账户）。
#[cfg(windows)]
fn check_acl_item_windows(id: &str, path: &Path) -> CheckItem {
    let path_str = path.to_string_lossy().into_owned();
    match run_cmd_timeout("icacls", &[&path_str], CMD_TIMEOUT) {
        Err(e) => CheckItem::new(
            id,
            "acl",
            CheckStatus::Fail,
            format!("icacls 探测失败: {e}"),
        ),
        Ok(out) => {
            let text = output_text(&out);
            let owner = std::env::var("USERNAME").unwrap_or_default();
            match parse_icacls_grants(&text, &owner) {
                Ok(offenders) if offenders.is_empty() => {
                    CheckItem::new(id, "acl", CheckStatus::Pass, "仅所有者/系统/管理员可访问")
                }
                Ok(offenders) => CheckItem::new(
                    id,
                    "acl",
                    CheckStatus::Warn,
                    format!("非所有者授权: {}", offenders.join("; ")),
                ),
                Err(e) => CheckItem::new(
                    id,
                    "acl",
                    CheckStatus::Fail,
                    format!("icacls 输出不可解析: {e}"),
                ),
            }
        }
    }
}

/// icacls 输出解析。行形态：`PRINCIPAL:(RIGHTS)` / `PRINCIPAL:(RIGHTS) (I)`。
/// 返回拿到读/写能力的非白名单主体清单；无任何可解析授权行 = Err
///（输出形态意外，调用方落 Fail「不能判定」）。
#[cfg(windows)]
fn parse_icacls_grants(output: &str, current_user: &str) -> Result<Vec<String>, String> {
    // 白名单（后缀不区分大小写匹配）：当前用户 / 系统 / 管理员 / 创建者。
    const ALLOWED: [&str; 4] = ["system", "administrators", "creator owner", "owner"];
    let mut offenders = Vec::new();
    let mut saw_grant = false;
    for line in output.lines() {
        let Some(idx) = line.find(":(") else {
            continue;
        };
        let principal = line[..idx].trim();
        if principal.is_empty() {
            continue;
        }
        saw_grant = true;
        // 权限码：真实形态 `PRINCIPAL:(F)` / `PRINCIPAL:(I)(F)`（继承标记可
        // 在前）。含 F/M/RX/R/W/C 任一能力码 = 具备读或写（暴露面判定不
        // 细分；`(I)` 单独出现只匹配 "I)" 不入能力词表）。
        let rights = &line[idx + 2..];
        let capable = ["F)", "M)", "RX)", "R)", "W)", "C)"]
            .iter()
            .any(|c| rights.contains(c));
        if !capable {
            continue;
        }
        // 主体名去掉 DOMAIN\machine 前缀后比对白名单；前缀保留进 offender
        // 明细（信息量更大）。
        let short = principal.rsplit('\\').next().unwrap_or(principal);
        let ok = (!current_user.is_empty() && short.eq_ignore_ascii_case(current_user))
            || ALLOWED.iter().any(|a| short.eq_ignore_ascii_case(a));
        if !ok {
            offenders.push(principal.to_string());
        }
    }
    if !saw_grant {
        return Err("未发现任何授权行".to_string());
    }
    Ok(offenders)
}

/// POSIX：mode 非 owner-only（group/other 位存在）= WARN。
#[cfg(unix)]
fn check_acl_item_unix(id: &str, path: &Path) -> CheckItem {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::metadata(path) {
        Ok(md) => {
            let mode = md.permissions().mode() & 0o777;
            if mode & 0o077 != 0 {
                CheckItem::new(
                    id,
                    "acl",
                    CheckStatus::Warn,
                    format!("group/other 权限位存在（mode {:o}，建议 0600）", mode),
                )
            } else {
                CheckItem::new(
                    id,
                    "acl",
                    CheckStatus::Pass,
                    format!("owner-only（mode {:o}）", mode),
                )
            }
        }
        Err(e) => CheckItem::new(
            id,
            "acl",
            CheckStatus::Fail,
            format!("metadata 读取失败: {e}"),
        ),
    }
}

// ---------------------------------------------------------------------------
// 第 3 族：声明端口对照
// ---------------------------------------------------------------------------

/// config 声明端口提取。web 段 `enabled` 缺席 = 开（runtime raw 语义同向）；
/// cluster 段 `enabled` 显式 true 才探（缺省关，与装配语义一致）。
fn declared_ports(raw: &serde_json::Value) -> Vec<(&'static str, u16)> {
    fn port_at(raw: &serde_json::Value, ptr: &str) -> Option<u16> {
        raw.pointer(ptr)
            .and_then(|v| v.as_u64())
            .filter(|p| *p > 0 && *p <= 65535)
            .map(|p| p as u16)
    }
    let mut out = Vec::new();
    let web_enabled = raw
        .pointer("/channels/web/enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    if web_enabled && let Some(p) = port_at(raw, "/channels/web/port") {
        out.push(("port.web", p));
    }
    if raw
        .pointer("/cluster/enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        if let Some(p) = port_at(raw, "/cluster/port") {
            out.push(("port.cluster", p));
        }
        if let Some(p) = port_at(raw, "/cluster/rpc_port") {
            out.push(("port.cluster_rpc", p));
        }
    }
    out
}

fn probe_port(port: u16) -> bool {
    let addr: SocketAddr = format!("127.0.0.1:{port}").parse().expect("字面回环地址");
    TcpStream::connect_timeout(&addr, PORT_PROBE_TIMEOUT).is_ok()
}

fn check_declared_ports(raw: &serde_json::Value, trigger: &str) -> Vec<CheckItem> {
    let startup = trigger == "startup";
    declared_ports(raw)
        .into_iter()
        .map(|(id, port)| {
            let mut ok = probe_port(port);
            if !ok && startup {
                // 启动轮：bind 晚于装配点的残余竞态——一次宽限重试。
                std::thread::sleep(STARTUP_PORT_RETRY_WAIT);
                ok = probe_port(port);
            }
            if ok {
                CheckItem::new(
                    id,
                    "ports",
                    CheckStatus::Pass,
                    format!("127.0.0.1:{port} 监听中"),
                )
            } else {
                CheckItem::new(
                    id,
                    "ports",
                    CheckStatus::Warn,
                    format!("声明端口 127.0.0.1:{port} 未监听（ghost socket / 未启动 / 崩溃）"),
                )
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// 第 4 族：外部依赖版本线
// ---------------------------------------------------------------------------

/// 已知版本线（编译期内置；**不做在线 CVE 拉取**——离线自托管语义，
/// 随版本更新递增）。git 2.30 / curl 7.68（curl 7.68 = 2020 LTS 线）。
const MIN_GIT: (u64, u64, u64) = (2, 30, 0);
const MIN_CURL: (u64, u64, u64) = (7, 68, 0);

fn check_external_deps() -> Vec<CheckItem> {
    vec![
        version_tool_item("deps.git", "git", &["--version"], MIN_GIT),
        version_tool_item("deps.curl", "curl", &["--version"], MIN_CURL),
        presence_tool_item(
            "deps.7z",
            "7z",
            &["i"],
            "可选组件；缺失时相关安装路径不可用，核心功能不受影响",
        ),
    ]
}

/// 版本探测：`<program> <args>` 输出中抠首个点分版本号，与下线比对。
/// 不可用 = Info（可选依赖不阻断）；低于线 = WARN（漂移）。
fn version_tool_item(id: &str, program: &str, args: &[&str], min: (u64, u64, u64)) -> CheckItem {
    match run_cmd_timeout(program, args, CMD_TIMEOUT) {
        Err(e) => CheckItem::new(
            id,
            "deps",
            CheckStatus::Info,
            format!("{program} 不可用（{e}）——可选依赖，缺失不阻断"),
        ),
        Ok(out) => {
            let text = output_text(&out);
            match parse_leading_version(&text) {
                None => CheckItem::new(
                    id,
                    "deps",
                    CheckStatus::Info,
                    format!("{program} 版本输出不可解析（{}）", preview(&text)),
                ),
                Some((v, vstr)) => {
                    if version_below(&v, min) {
                        CheckItem::new(
                            id,
                            "deps",
                            CheckStatus::Warn,
                            format!("版本 {vstr} 低于建议版本线 {min:?}"),
                        )
                    } else {
                        CheckItem::new(id, "deps", CheckStatus::Pass, format!("版本 {vstr}"))
                    }
                }
            }
        }
    }
}

/// 存在性探测（无版本线的可选组件）。
fn presence_tool_item(id: &str, program: &str, args: &[&str], note: &str) -> CheckItem {
    match run_cmd_timeout(program, args, CMD_TIMEOUT) {
        Err(_) => CheckItem::new(
            id,
            "deps",
            CheckStatus::Info,
            format!("不在 PATH（{note}）"),
        ),
        Ok(out) => {
            let first = output_text(&out)
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or_default()
                .chars()
                .take(80)
                .collect::<String>();
            CheckItem::new(id, "deps", CheckStatus::Pass, format!("在 PATH（{first}）"))
        }
    }
}

/// 文本中首个点分版本号（`git version 2.51.0.windows.1` → [2,51,0]；
/// `curl 8.5.0 (x86_64 ...)` → [8,5,0]）。返回 (版本段, 原文形态)。
///
/// 优先取**首个 ≥2 段**的数字游程：`7-Zip 7z 19.00` 的首段数字是产品名
/// 前缀不是版本——单段游程直接取会把版本抠成 [7]（低于任何版本线 = 假
/// WARN）。全部游程都单段时回落首个（单段版本号形态兜底）。
fn parse_leading_version(text: &str) -> Option<(Vec<u64>, String)> {
    let bytes = text.as_bytes();
    let mut runs: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            runs.push(text[start..i].trim_end_matches('.'));
        } else {
            i += 1;
        }
    }
    // 游程字符全为数字/点，段解析不可能失败——失败形态回落 0（不可达）。
    let to_segs = |r: &str| -> Vec<u64> {
        r.split('.')
            .filter(|s| !s.is_empty())
            .map(|s| s.parse::<u64>().unwrap_or(0))
            .collect()
    };
    let segs_list: Vec<(Vec<u64>, String)> = runs
        .into_iter()
        .map(|r| {
            let segs = to_segs(r);
            (segs, r.to_string())
        })
        .collect();
    let chosen = segs_list
        .iter()
        .find(|(s, _)| s.len() >= 2)
        .or_else(|| segs_list.first())?;
    if chosen.0.is_empty() {
        return None;
    }
    Some(chosen.clone())
}

/// 词典序比较（缺段 = 0）：cur < min → true。
fn version_below(cur: &[u64], min: (u64, u64, u64)) -> bool {
    let mins = [min.0, min.1, min.2];
    for (i, m) in mins.iter().enumerate() {
        let c = cur.get(i).copied().unwrap_or(0);
        if c < *m {
            return true;
        }
        if c > *m {
            return false;
        }
    }
    false
}

fn preview(text: &str) -> String {
    let t = text.trim();
    let mut s: String = t.chars().take(60).collect();
    if t.chars().count() > 60 {
        s.push('…');
    }
    s
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;

//! 事件规则层：`<workspace>/config/events.json` 的 schema、加载与校验。
//!
//! 规则形态（项1 计划钦定 + 2026-11-16 事件源扩展）：
//! ```json
//! [{"id": "build-done", "watch": {"kind": "fs", "path": "C:/logs/build",
//!    "glob": "*.log", "content_pattern": "(?i)fatal|panic"},
//!   "deliver": {"session_key": "agent:main:session:<uuid>", "prompt": "构建日志有更新：{paths}",
//!               "cooldown_secs": 60, "merge_window_secs": 5, "max_per_hour": 10,
//!               "enabled": true}},
//!  {"id": "ci-hook", "watch": {"kind": "webhook", "token": "s3cret"},
//!   "deliver": {"session_key": "agent:main:session:<uuid>", "prompt": "外部推送：{payload}"}},
//!  {"id": "build-err", "watch": {"kind": "proc", "job_id": 7, "pattern": "(?i)error|FAILED",
//!    "notify_start": true},
//!   "deliver": {"session_key": "...", "prompt": "后台任务 #{job_id} 命中：{line}"}},
//!  {"id": "cpu-hot", "watch": {"kind": "sys", "metric": "cpu", "above": 90.0, "below": 80.0},
//!   "deliver": {"session_key": "...", "prompt": "{payload}"}},
//!  {"id": "api-down", "watch": {"kind": "probe", "probe_type": "http",
//!    "target": "https://api.example.com/health", "interval_secs": 60, "timeout_secs": 10},
//!   "deliver": {"session_key": "...", "prompt": "{payload}"}}]
//! ```
//!
//! 投递占位符按 kind 分派（deliver.render）：
//! - `fs`：`{count}` / `{path}` / `{paths}`；
//! - `proc`：`{count}` / `{line}`（本轮命中行合并）/ `{job_id}`；
//! - `webhook` / `sys` / `probe`：`{count}` / `{payload}`（外部原文 / 预渲染摘要 /
//!   翻转语句）。
//!
//! 校验纪律（加载期诚实剔除 + warning 收集，不让一条坏规则拖垮全部）：
//! - `id` 非空且唯一（重复保留首条）；
//! - `watch.kind` 放行面：fs/webhook/proc/sys/probe（cron 已砍单——nemesis-cron
//!   已覆盖到点唤醒，events.json 再做 = 同一件事换机制；未知 kind 剔除）；
//! - 各 kind 必填字段见 [`WatchSpec`] 注释；正则加载期编译校验；
//! - `deliver.session_key` 必须是 preset 形态（`agent:` / `agents:` 前缀）——裸会话 id
//!   会被 admission 路由进默认主会话（静默错路由），加载期直接拒绝。

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// 单条事件唤醒规则（events.json 数组元素）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventRule {
    pub id: String,
    pub watch: WatchSpec,
    pub deliver: DeliverSpec,
}

/// 监视源。kind 分派（2026-11-16 事件源扩展计划）：
/// - `"fs"`：文件系统变化（notify 推送）——`path` / `glob` / `debounce_ms` /
///   `content_pattern`（变更文件新增行正则，命中才触发；缺省 = 路径变化即触发）；
/// - `"webhook"`：外部 POST 推送——`token`（规则私有凭据）；
/// - `"proc"`：后台任务输出行匹配——`job_id` + `pattern`（正则）+ `notify_start`；
/// - `"sys"`：系统指标阈值——`metric`（cpu|mem|disk）+ `above` + `below`
///   （滞回回落阈值，缺省 above-10；disk 语义 = 使用率%，可选 `path` 定位挂载点）；
/// - `"probe"`：外部端点存活翻转——`probe_type`（http|tcp|command）+ `target` +
///   `interval_secs`（缺省 60，最小 5）+ `timeout_secs`（缺省 10）；状态翻转触发，
///   首探只定基态。管理员配置面（command 型=本机执行命令，非模型发起）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WatchSpec {
    pub kind: String,
    /// fs：监视根；sys+disk：定位挂载点的任意路径（最长前缀匹配挂载点；
    /// 缺省 = 任一盘过阈即算，取使用率最高盘）；其余 kind 可空。
    #[serde(default)]
    pub path: PathBuf,
    /// 文件名通配（`*` / `?`；对变更条目的 file_name 匹配）。缺省 = 全收。
    /// 含路径分隔符的模式加载期剔除（BUG-20261215-019：file_name 按平台
    /// 路径语义永不包含分隔符，此类模式永不命中 = 静默死规则；子目录过滤
    /// 请用 watch.path 收窄）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glob: Option<String>,
    /// 同路径事件去重窗口（毫秒，缺省 500）——编辑器一次保存常发多个事件，
    /// 窗口内同路径重复折叠为 1 次（计数诚实，不虚报「共 N 个」）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debounce_ms: Option<u64>,
    /// fs 可选：变更文件**新增行**正则——新增段命中才触发，不命中静默丢弃
    /// （外部程序写的日志文件过滤；proc 源够不着外部写文件，此字段是唯一机制）。
    /// 首见文件 = 读尾部 64KB 基线窗匹配；此后增量（行边界对齐，残段留给
    /// 下次）；文件截断（len < 已消费 offset）= 重新基线；含 NUL 字节 = 按
    /// 二进制跳过。加载期编译校验。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_pattern: Option<String>,
    /// webhook：规则私有 token（HTTP 调用方凭据；明文存 config，与
    /// credentials.yaml 同级信任，文档声明）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// proc：后台任务 id（background_registry 坐标；spawn 结果里拿）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<u64>,
    /// proc：输出行匹配正则（加载期编译校验）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    /// proc：首次观测到任务运行中时补一条启动通知（缺省 false）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_start: Option<bool>,
    /// sys：指标名（cpu / mem / disk，使用率口径统一——disk = 已用% 非剩余%）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metric: Option<String>,
    /// sys：触发阈值（使用率 ≥ above 触发一次）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub above: Option<f64>,
    /// sys：滞回回落阈值（< below 才回 normal 可再触发；缺省 above-10，
    /// above ≤ 10 时取 above 的一半——钳 0 会让滞回永不回落，见
    /// BUG-20261121-033；须在 (0, above) 开区间，越界加载期剔除）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub below: Option<f64>,
    /// probe：探测形态（http | tcp | command）。http up = 2xx；tcp up = 连接
    /// 成功；command up = 退出码 0。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_type: Option<String>,
    /// probe：目标（http=完整 URL；tcp=host:port；command=命令行，按空白切
    /// program+args，不经过 shell）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// probe：探测周期秒（缺省 60，最小 5——防把外部端点打成压力测试）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_secs: Option<u64>,
    /// probe：单次探测超时秒（缺省 10）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

/// probe 探测周期下限（秒）——低于此值的 interval 加载期剔除。
pub const PROBE_MIN_INTERVAL_SECS: u64 = 5;

/// probe 单次探测超时上界（秒）：0 与超大值同为「永不超时」——探测任务会被
/// 静默端点永久吊死且按周期无界堆积（BUG-20261205-015，interval 上下界
/// BUG-20261117-053 同族算术护栏）。细节见 docs/BUG_FIX 同编号文档。
pub const PROBE_MAX_TIMEOUT_SECS: u64 = 3600;

const DEFAULT_PROBE_INTERVAL_SECS: u64 = 60;
const DEFAULT_PROBE_TIMEOUT_SECS: u64 = 10;

/// 投递目标与防风暴参数。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeliverSpec {
    /// 目标会话（必须 preset 形态 `agent:main:session:<id>`）。
    pub session_key: String,
    /// 注入模板；占位符 `{count}` / `{path}` / `{paths}`。
    pub prompt: String,
    /// 冷却秒数（缺省 60；0=关）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_secs: Option<u64>,
    /// burst 合并静默窗（秒，缺省 5；0=立即投）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_window_secs: Option<u64>,
    /// per-rule 每小时投递上限（缺省 10；0=不限）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_per_hour: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

const DEFAULT_DEBOUNCE_MS: u64 = 500;
const DEFAULT_COOLDOWN_SECS: u64 = 60;
const DEFAULT_MERGE_WINDOW_SECS: u64 = 5;
const DEFAULT_MAX_PER_HOUR: u32 = 10;

impl WatchSpec {
    pub fn debounce_ms_or_default(&self) -> u64 {
        self.debounce_ms.unwrap_or(DEFAULT_DEBOUNCE_MS)
    }

    /// sys 滞回回落阈值。缺省 above-10；above ≤ 10 时旧实现的 `(above-10)
    /// .max(0.0)` 钳到 0——「value < below」对使用率口径（值域 [0,100]，
    /// 负值不可达，0 < 0 恒假）永不成立，规则首次触发后永久卡 firing、
    /// 事实死亡（BUG-20261121-033）。缺省解析改为：above-10 > 0 用
    /// above-10（above > 10 行为零变化），否则取 above 的一半（恒 > 0 且
    /// < above，滞回可回落、可再触发）。
    pub fn sys_below_or_default(&self) -> Option<f64> {
        match self.below {
            Some(b) => Some(b),
            None => self
                .above
                .map(|a| if a - 10.0 > 0.0 { a - 10.0 } else { a * 0.5 }),
        }
    }

    /// probe 探测周期（缺省 60s；加载期拦 < [`PROBE_MIN_INTERVAL_SECS`]）。
    pub fn probe_interval_or_default(&self) -> u64 {
        self.interval_secs.unwrap_or(DEFAULT_PROBE_INTERVAL_SECS)
    }

    /// probe 单次超时（缺省 10s）。
    pub fn probe_timeout_or_default(&self) -> u64 {
        self.timeout_secs.unwrap_or(DEFAULT_PROBE_TIMEOUT_SECS)
    }
}

impl DeliverSpec {
    pub fn cooldown_secs_or_default(&self) -> u64 {
        self.cooldown_secs.unwrap_or(DEFAULT_COOLDOWN_SECS)
    }
    pub fn merge_window_secs_or_default(&self) -> u64 {
        self.merge_window_secs.unwrap_or(DEFAULT_MERGE_WINDOW_SECS)
    }
    pub fn max_per_hour_or_default(&self) -> u32 {
        self.max_per_hour.unwrap_or(DEFAULT_MAX_PER_HOUR)
    }
    pub fn enabled_or_default(&self) -> bool {
        self.enabled.unwrap_or(true)
    }
}

/// 事件规则是否命中一条 fs 变更路径：监视根（component 级前缀）+ 文件名 glob。
///
/// glob 只对 file_name 匹配（`*` 不跨路径分隔符的语义由此天然成立）；
/// 无 glob = 全收。
///
/// BUG-20261213-037：Windows FS 大小写不敏感（NTFS 默认）——事件路径的
/// 叶名恒为盘上真实大小写（ReadDirectoryChangesW），配置根/glob 是手输
/// 形态，逐字节比较对大小写差异恒假 = 规则装载零告警永不命中（静默死
/// 规则家族，同 039/040 纪律：致死形态按文件系统语义收口）。cfg(windows)
/// 下前缀做组件级小写归一比较、glob 双侧小写后匹配；Linux（ext4 大小写
/// 敏感）保持逐字节原语义。
pub fn rule_matches(rule: &EventRule, path: &Path) -> bool {
    if rule.watch.kind != "fs" {
        return false;
    }
    let root = Path::new(&rule.watch.path);
    let prefix_ok = if cfg!(windows) {
        let pc: Vec<String> = path
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect();
        let rc: Vec<String> = root
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect();
        pc.len() >= rc.len() && pc.iter().zip(&rc).all(|(a, b)| a == b)
    } else {
        path.starts_with(root)
    };
    if !prefix_ok {
        return false;
    }
    match rule.watch.glob.as_deref() {
        None => true,
        Some(pattern) => path
            .file_name()
            .map(|n| {
                let name = n.to_string_lossy();
                if cfg!(windows) {
                    super::glob::wildcard_match(&pattern.to_lowercase(), &name.to_lowercase())
                } else {
                    super::glob::wildcard_match(pattern, &name)
                }
            })
            .unwrap_or(false),
    }
}

/// 加载结果：有效规则 + 剔除/异常 warning 明细（调用方决定怎么留痕）。
#[derive(Debug, Default, Clone)]
pub struct LoadedRules {
    pub rules: Vec<EventRule>,
    pub warnings: Vec<String>,
}

/// rules.json 写者互斥锁（进程内静态 mutex）：WSAPI `events.rules.save`
///（整档替换）与 agent 工具 `events` add/delete（load→改→save RMW）并发
/// 写同一文件时的串行化点——后写者整档覆盖会静默吞掉先写者的规则，两路
/// 写面共持同锁才成立（hooks `cc_hooks::lock_hooks_file` 同款先例，锁住
/// 本体收在 crate 内让两个消费面无障碍共取）。读侧不需锁——save_rules
/// 原子写，读者只见完整旧档或完整新档。
pub fn lock_rules_file() -> std::sync::MutexGuard<'static, ()> {
    static RULES_FILE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    RULES_FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

/// 解析不校验（BUG-20261212-040）：读 + serde 反序列化，**不做语义校验**
/// （坏规则原样返回）。RMW 写面（events 工具 add/delete）用它保住盘上
/// 既有坏规则——管理面 WSAPI `rules.save` 契约是「坏规则留盘 + 装载
/// 告警」（泵每次装载 WARN，用户自修材料不丢）；agent 面 RMW 若走
/// [`load_rules`]（合法子集）再保存，会把坏规则静默从盘上抹掉——违反
/// 文件锁注释自己的原则（「后写者不再静默吞掉先写者的规则」）。文件
/// 不存在 = 空集；读取/解析失败 = Err（调用方诚实失败，绝不整档覆盖）。
pub fn parse_rules(path: &Path) -> Result<Vec<EventRule>, String> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    // BUG-20261221-028：走 read_config_string 剥 BOM（裸读时记事本保存的
    // events.json → parse 失败 → 启动旧集为空 = 规则静默永不加载）。
    let raw = nemesis_utils::fsutil::read_config_string(path)
        .map_err(|e| format!("read {}: {e}", path.display()))?;
    serde_json::from_str(&raw).map_err(|e| format!("parse {}: {e}", path.display()))
}

/// 加载 + 校验。文件不存在 = 空规则集（首次启动正常态，非错误）；
/// 读取/解析失败 = Err（调用方实施「保留旧规则」的重载策略）。
pub fn load_rules(path: &Path) -> Result<LoadedRules, String> {
    Ok(validate(parse_rules(path)?))
}

/// [`parse_rules`] 的文本入参变体：调用方已持有盘上原始文本（剥 BOM）时用
/// 它解析，保证「记账游标」与「解析消费」是同一份文本（BUG-20261229-003
/// 同族纪律，BUG-20261229-002 先例：探测读与消费读分离会把「记的」与
/// 「消费的」劈开）。语义与 [`parse_rules`] 一致：不做语义校验（坏规则
/// 原样返回）。
pub fn parse_rules_str(raw: &str) -> Result<Vec<EventRule>, String> {
    serde_json::from_str(raw).map_err(|e| format!("parse events rules: {e}"))
}

/// 校验（去重 id / kind 白名单 / 非空必填 / session_key preset 形态），
/// 坏规则剔除并收集 warning，好规则全部保留。
pub fn validate(rules: Vec<EventRule>) -> LoadedRules {
    let mut out = LoadedRules::default();
    let mut seen = HashSet::new();
    for (idx, r) in rules.into_iter().enumerate() {
        let tag = format!("rules[{idx}] (id={:?})", r.id);
        if r.id.trim().is_empty() {
            out.warnings.push(format!("{tag}: id 为空，剔除"));
            continue;
        }
        if !seen.insert(r.id.clone()) {
            out.warnings
                .push(format!("{tag}: id 重复，保留首条，本条剔除"));
            continue;
        }
        // kind 分派校验（2026-11-16 事件源扩展：fs/webhook/proc/sys/probe 放行；
        // cron 已砍单——nemesis-cron 已覆盖到点唤醒，不重复做通道；其余未知）。
        let supported = match r.watch.kind.as_str() {
            "fs" => {
                if r.watch.path.as_os_str().is_empty() {
                    out.warnings.push(format!("{tag}: watch.path 为空，剔除"));
                    continue;
                }
                // glob 空白校验：`Some("")`/纯空白 pattern 对任何非空
                // file_name 恒不匹配（wildcard_match 空模式只匹配空文本，
                // 文件名永非空）——规则装载成功、零告警、永不命中 = 静默
                // 死规则。与本文件「坏规则剔除 + warning」纪律同族
                // （path/session_key/prompt 空都拦），加载期 loud 剔除。
                // None（无 glob = 全收）与内嵌空白（文件名可含空格）不拦。
                if r.watch.glob.as_deref().map(str::trim) == Some("") {
                    out.warnings.push(format!(
                        "{tag}: watch.glob 为空白（空 pattern 对任何文件名都不匹配，规则会静默死亡），剔除"
                    ));
                    continue;
                }
                // BUG-20261215-019：含路径分隔符的 glob 是保证死规则——glob
                // 只对变更条目的 file_name 匹配（WatchSpec.glob 文档 +
                // rule_matches），而 file_name 按平台路径语义永不包含分隔符
                // （`/` 全平台都不可能出现在文件名里；`\` 在 Windows 是分隔
                // 符，Linux 上是合法文件名字符不拦——BUG-20261213-037 同款
                // 平台语义分界）。模式里的字面分隔符对任何 file_name 都无法
                // 对齐（`*` 只能覆盖文本里实际存在的子串），wildcard_match
                // 恒 false——规则装载成功、零告警、永不命中 = 静默死规则
                // （BUG-20261130-076 空白 glob 同族：致死形态按文件系统语义
                // loud 剔除）。子目录过滤的正道 = watch.path 收窄。
                if r.watch.glob.as_deref().is_some_and(|g| g.contains('/')) {
                    out.warnings.push(format!(
                        "{tag}: watch.glob 含路径分隔符 `/`（glob 只对 file_name 匹配，文件名永不包含分隔符——模式永不命中；子目录过滤请改用 watch.path 收窄），剔除"
                    ));
                    continue;
                }
                #[cfg(windows)]
                if r.watch.glob.as_deref().is_some_and(|g| g.contains('\\')) {
                    out.warnings.push(format!(
                        "{tag}: watch.glob 含路径分隔符 `\\`（glob 只对 file_name 匹配，Windows 文件名永不包含分隔符——模式永不命中；子目录过滤请改用 watch.path 收窄），剔除"
                    ));
                    continue;
                }
                match r.watch.content_pattern.as_deref().map(regex::Regex::new) {
                    Some(Err(e)) => {
                        out.warnings.push(format!(
                            "{tag}: watch.content_pattern 非法正则（{e}），剔除"
                        ));
                        continue;
                    }
                    _ => true,
                }
            }
            "webhook" => {
                if r.watch
                    .token
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
                    .is_empty()
                {
                    out.warnings.push(format!(
                        "{tag}: webhook 规则须 watch.token（调用方凭据），剔除"
                    ));
                    continue;
                }
                // BUG-20261212-039：空白包裹 token 通过上面的非空校验，但
                // 运行期 ingest_webhook 按原值常量时间精确比对
                // （verify_token）——调用方送 trim 形态必 401，规则装载
                // 零告警永不命中 = 静默死规则（glob 空白同纪律 loud 剔除）。
                if let Some(t) = r.watch.token.as_deref()
                    && t.trim() != t
                {
                    out.warnings.push(format!(
                        "{tag}: watch.token 含首尾空白（运行期按原值精确比对，空白包裹永不命中），剔除"
                    ));
                    continue;
                }
                true
            }
            "proc" => {
                if r.watch.job_id.is_none() {
                    out.warnings.push(format!(
                        "{tag}: proc 规则须 watch.job_id（后台任务 id），剔除"
                    ));
                    continue;
                }
                match r.watch.pattern.as_deref().map(regex::Regex::new) {
                    None => {
                        out.warnings.push(format!(
                            "{tag}: proc 规则须 watch.pattern（输出行正则），剔除"
                        ));
                        continue;
                    }
                    Some(Err(e)) => {
                        out.warnings
                            .push(format!("{tag}: watch.pattern 非法正则（{e}），剔除"));
                        continue;
                    }
                    Some(Ok(_)) => true,
                }
            }
            "sys" => {
                let metric_ok = matches!(
                    r.watch.metric.as_deref(),
                    Some("cpu") | Some("mem") | Some("disk")
                );
                // above > 0（BUG-20261121-033）：使用率口径下 above=0 = 恒触发
                // 且滞回永不可回落——规则触发一次后永久卡 firing，事实死亡。
                let above_ok = r.watch.above.is_some_and(|v| v > 0.0 && v <= 100.0);
                if !metric_ok || !above_ok {
                    out.warnings.push(format!(
                        "{tag}: sys 规则须 watch.metric（cpu|mem|disk）+ watch.above（0-100 使用率%，须 >0），剔除"
                    ));
                    continue;
                }
                if let (Some(above), Some(below)) = (r.watch.above, r.watch.below)
                    && (below >= above || below <= 0.0)
                {
                    // below ≥ above 与 below ≤ 0 同族（BUG-20261121-033）：使用率
                    // 值域 [0,100]，「value < below」在两种形态下都不可达——滞回
                    // 永不回 normal，规则首次触发后死亡。校验按自身声明的不变量
                    // 收口：below 须在 (0, above) 开区间。
                    out.warnings.push(format!(
                        "{tag}: watch.below（{below}）须在 (0, {above}) 开区间内（≤0 与 ≥above 都会让滞回永不回 normal，规则触发一次后死亡），剔除"
                    ));
                    continue;
                }
                true
            }
            "probe" => {
                let type_ok = matches!(
                    r.watch.probe_type.as_deref(),
                    Some("http") | Some("tcp") | Some("command")
                );
                // BUG-20261212-039：tcp 目标按原值连接（TcpStream::connect），
                // 空白包裹必连接失败恒 down（首探只定基态 → 永无翻转 = 静默
                // 死规则）。http 臂 URL 解析器自 trim、command 臂空白切分自
                // 忽略——两臂空白无害放行（宽容面刻意收窄到致死形态，既有
                // 可用配置零回归）。
                if let Some(t) = r.watch.target.as_deref()
                    && r.watch.probe_type.as_deref() == Some("tcp")
                    && t.trim() != t
                {
                    out.warnings.push(format!(
                        "{tag}: watch.target 含首尾空白（tcp 按原值连接，空白包裹恒 down 永无翻转），剔除"
                    ));
                    continue;
                }
                let target = r.watch.target.as_deref().map(str::trim).unwrap_or("");
                let target_ok = match r.watch.probe_type.as_deref() {
                    Some("http") => target.starts_with("http://") || target.starts_with("https://"),
                    Some("tcp") => target.rsplit_once(':').is_some_and(|(host, port)| {
                        !host.is_empty() && port.parse::<u16>().map(|p| p > 0).unwrap_or(false)
                    }),
                    Some("command") => !target.is_empty(),
                    _ => false,
                };
                let interval = r.watch.interval_secs.unwrap_or(60);
                // 上界 = 毫秒可表示性哨兵（BUG-20261117-053）：manager 消费面
                // 做 `interval_secs * 1000` 换算，超出 u64::MAX/1000 的输入在
                // release 回绕（可构造出毫秒级 busy 探测）、debug panic——下界
                // 防 interval(0)，上界防回绕，同位点是同一族算术护栏。
                let interval_ok = (PROBE_MIN_INTERVAL_SECS..=u64::MAX / 1000).contains(&interval);
                if !type_ok || !target_ok || !interval_ok {
                    out.warnings.push(format!(
                        "{tag}: probe 规则须 watch.probe_type（http|tcp|command）+ 合法 watch.target（http=URL/tcp=host:port/command=命令行）+ watch.interval_secs ∈ [{PROBE_MIN_INTERVAL_SECS}, {}]（缺省 60），剔除",
                        u64::MAX / 1000
                    ));
                    continue;
                }
                if r.watch
                    .timeout_secs
                    .is_some_and(|t| t == 0 || t > PROBE_MAX_TIMEOUT_SECS)
                {
                    // 0 与超大值同为「永不超时」（BUG-20261205-015）
                    out.warnings.push(format!(
                        "{tag}: watch.timeout_secs ∈ [1, {PROBE_MAX_TIMEOUT_SECS}]（0 与超大值同为「永不超时」——探测任务会吊死且无界堆积），剔除"
                    ));
                    continue;
                }
                true
            }
            "cron" => {
                out.warnings.push(format!(
                    "{tag}: watch.kind=cron 已砍单（nemesis-cron 已覆盖到点唤醒，不重复做通道），剔除"
                ));
                continue;
            }
            other => {
                out.warnings.push(format!(
                    "{tag}: watch.kind={other:?} 未知（放行集 fs/webhook/proc/sys/probe 之外），剔除"
                ));
                continue;
            }
        };
        let _ = supported;
        // content_pattern 是 fs 专属过滤字段——挂在别的 kind 上是死字段，
        // 不静默吞（语义混淆），loud 剔除。
        if r.watch.content_pattern.is_some() && r.watch.kind != "fs" {
            out.warnings.push(format!(
                "{tag}: watch.content_pattern 是 fs 专属字段（kind={}），剔除",
                r.watch.kind
            ));
            continue;
        }
        if r.deliver.session_key.trim().is_empty() {
            out.warnings
                .push(format!("{tag}: deliver.session_key 为空，剔除"));
            continue;
        }
        if !r.deliver.session_key.starts_with("agent:")
            && !r.deliver.session_key.starts_with("agents:")
        {
            out.warnings.push(format!(
                "{tag}: session_key={:?} 非 preset 形态（须 agent:/agents: 前缀，裸 id 会错路由进默认会话），剔除",
                r.deliver.session_key
            ));
            continue;
        }
        if r.deliver.prompt.trim().is_empty() {
            out.warnings
                .push(format!("{tag}: deliver.prompt 为空，剔除"));
            continue;
        }
        out.rules.push(r);
    }
    out
}

/// 保存（美化 JSON + 原子落盘）。测试与 P2 管理面共用。
///
/// BUG-20261119-176：此前裸 `std::fs::write`（截断直写）背离家族纪律
/// （config.json / eval_rules.json / approval_rules.json / user_profile.json
/// 全走 [`nemesis_utils::write_file_atomic`]）——(a) 写中段进程死亡 =
/// events.json 撕裂，半截 JSON 下次启动规则静默清空；(b) 泵每 tick / 每
/// channel 事件都跑 mtime 检查，截断写的 mtime 变化会让泵在半写窗口读到
/// 坏文件 → 解析失败钉住游标（BUG-20261117-063 语义）→ 写完成 mtime 与
/// 截断时同粒度时泵永久停在旧规则集（保存假成功）。原子写保证泵要么看到
/// 完整旧文件要么看到完整新文件。0o600：webhook 规则 token 是明文凭据
/// （与 credentials.yaml 同级信任，见 `WatchSpec::token` 注释）。
pub fn save_rules(path: &Path, rules: &[EventRule]) -> Result<(), String> {
    let text = serde_json::to_string_pretty(rules).map_err(|e| e.to_string())?;
    // write_file_atomic 内部自含 create_dir_all(parent)（唯一临时名
    // .tmp-{pid}-{seq}-{nanos} + sync_all 先于 rename + 失败清理）。
    nemesis_utils::write_file_atomic(&path.to_string_lossy(), text.as_bytes(), 0o600)
}

#[cfg(test)]
mod tests;

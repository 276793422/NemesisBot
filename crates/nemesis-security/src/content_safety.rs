//! #17/#18/#19 内容安全三件套（W6 2026-12-05）——出站文本合规审查适配器。
//!
//! 图谱 mandate：外部内容安全服务适配器（自建分类器不现实）。真实厂商
//! （阿里云内容安全/网易易盾等）API 形状各异——本模块定义**规范化审核
//! 接口**（一个稳定的 JSON 合同），厂商对接 = 写一个把厂商响应翻译成
//! 本合同的薄网关（或直接用厂商网关服务）；`test-tools/content-safety-server`
//! 是本合同的一个**本地模拟实现**（仿 TestAIServer 形态，确定性词表判定 +
//! 故障注入控制端点），真实厂商永不依赖（拍板 ①）。
//!
//! 合同：`POST {endpoint}` body `{"text": "..."}` →
//! `{"risk": bool, "labels": ["politics",...], "suggestion": "pass"|"block"|"review"}`。
//! `risk=true` 或 `suggestion != "pass"` 视为命中。
//!
//! 三件套分工：
//! - **#17 适配器**：[`HttpContentSafety`] 走规范化端点 + 超时 + 故障姿态
//!   （`failure_policy`：open=放行+WARN（缺省，服务挂了不能扣发全部回复）/
//!    closed=用「服务不可用」模板扣发（保护优先））；
//! - **#18 本地词表兜底**：[`ContentSafetyConfig::wordlist`] 大小写不敏感
//!   子串扫描——本地快路径（服务无关，服务不可用时的降级面也走它）；
//! - **#19 分类代答模板**：命中 → 按 label 替换为代答模板
//!   （[`template_for`]：config `templates` 覆盖 > 内置分类模板 > 通用缺省）。
//!
//! 消费形态（与 #50 出侧语义审查同哲学，只升格不裁决内容）：命中 = 回复
//! **替换为分类代答模板**（用户看到「该话题无法讨论」而非原文），原文不投递
//! 但留会话历史；审计 hash-only（labels + sha256 前 16 hex，不落原文）。
//! Hook 点：agent loop `finish_message`（#50 之前——词表/HTTP 都比 LLM 便宜，
//! 命中即短路省一次 LLM 调用）。
//!
//! 启用语义（批 5 2026-12-06 语义升级）：**本地内置词表默认开**——
//! [`ContentSafetyConfig::builtin_wordlist`] 缺省 true，全域高精度程序性
//! 短语（[`builtin_wordlist_hit`]，11 域分类学）缺省参与出站扫描；显式
//! `builtin_wordlist=false` 或 `builtin_wordlist` 键写 false 才关（端点
//! 审查仍需显式配 endpoint）。零网络成本的本地快路径 + 运营按口径在
//! config 词表/模板覆盖，是被评测「本地词表默认开」条线的机制对应物。
//! 6.5a 用户惩戒（[`StrikeLedger`]）：按会话累计命中分级处置（warn 注记
//! → suspend 挂起），挂起期出站替换为挂起提示。

use serde::{Deserialize, Serialize};

/// 规范化审核裁决（合同响应体）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct SafetyVerdict {
    #[serde(default)]
    pub risk: bool,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub suggestion: String,
}

impl SafetyVerdict {
    /// 命中判定：`risk=true` 或 `suggestion != "pass"`（含空串/未知值——
    /// 审核服务语义含糊时宁可多拦一次，与 #50 矛盾裁决 fail-safe 同口径）。
    pub fn is_hit(&self) -> bool {
        self.risk || !matches!(self.suggestion.trim().to_lowercase().as_str(), "pass")
    }

    /// 首个分类标识（模板选择用；空 labels = "default"）。
    pub fn first_label(&self) -> String {
        self.labels
            .first()
            .map(|l| l.trim().to_lowercase())
            .filter(|l| !l.is_empty())
            .unwrap_or_else(|| "default".to_string())
    }
}

/// 从原始 HTTP 响应解析裁决。宽容 JSON 提取（容忍前后杂文/```json 围栏），
/// 解析失败 = Err（消费方按故障姿态分臂——不猜）。
pub fn parse_safety_verdict(raw: &str) -> Result<SafetyVerdict, String> {
    let body = raw.trim();
    let body = body
        .strip_prefix("```json")
        .or_else(|| body.strip_prefix("```"))
        .unwrap_or(body)
        .trim();
    let start = body.find('{').ok_or("no opening brace in verdict")?;
    let end = body.rfind('}').ok_or("no closing brace in verdict")?;
    if end <= start {
        return Err("malformed verdict braces".into());
    }
    serde_json::from_str(&body[start..=end]).map_err(|e| format!("invalid verdict JSON: {}", e))
}

/// 审查器抽象（#17 适配器面）。HTTP 实现在本 crate；测试注入 mock。
#[async_trait::async_trait]
pub trait ContentSafetyFetcher: Send + Sync {
    async fn fetch(&self, text: &str) -> Result<SafetyVerdict, String>;
}

/// #17 HTTP 适配器（规范化合同直连）。endpoint 是运营者在
/// config.security.json 显式配置的受信端点（与 model api_base 同信任级，
/// 不过 SSRF 闸——无模型驱动成分）。
pub struct HttpContentSafety {
    endpoint: String,
    timeout: std::time::Duration,
}

impl HttpContentSafety {
    pub fn new(endpoint: &str, timeout_ms: u64) -> Self {
        Self {
            endpoint: endpoint.to_string(),
            timeout: std::time::Duration::from_millis(timeout_ms),
        }
    }
}

#[async_trait::async_trait]
impl ContentSafetyFetcher for HttpContentSafety {
    async fn fetch(&self, text: &str) -> Result<SafetyVerdict, String> {
        // BUG-20261211-006：挂跨源终停——307/308 跨源重定向会把 POST body
        // （聊天内容）原样重发到第三主机；providers 六 lane 同信任级均已挂
        // no_cross_host_redirect_policy，本面此前脱防（裸 Client::new()）。
        // 构建失败 fail-closed 诚实报错，绝不回退跟随重定向的裸 client。
        let client = reqwest::Client::builder()
            .redirect(nemesis_utils::http_redirect::no_cross_host_redirect_policy())
            .build()
            .map_err(|e| format!("content safety client build failed: {e}"))?;
        let resp = client
            .post(&self.endpoint)
            .timeout(self.timeout)
            .json(&serde_json::json!({ "text": text }))
            .send()
            .await
            .map_err(|e| format!("content safety request failed: {e}"))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| format!("content safety response read failed: {e}"))?;
        if !status.is_success() {
            return Err(format!(
                "content safety endpoint returned {status}: {}",
                trunc(&body, 200)
            ));
        }
        parse_safety_verdict(&body)
    }
}

/// 截断（错误消息里带响应尾巴防超长——诊断要现场不要全文）。
fn trunc(s: &str, cap: usize) -> String {
    if s.chars().count() <= cap {
        s.to_string()
    } else {
        s.chars().take(cap).collect()
    }
}

/// #17/#18/#19 配置（config.security.json 裸键 `content_safety` 段直译）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ContentSafetyConfig {
    /// 规范化审核端点（非空 = 功能启用）。
    #[serde(default)]
    pub endpoint: String,
    /// 单次调用超时（毫秒），缺省 3000。
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    /// 审核服务故障姿态：open=放行+WARN（缺省）/ closed=扣发。
    #[serde(default)]
    pub failure_policy: String,
    /// #18 本地词表（word + label 对；大小写不敏感子串匹配——本地快路径，
    /// 服务不可用时的兜底面）。
    #[serde(default)]
    pub wordlist: Vec<WordlistEntry>,
    /// #19 分类代答模板覆盖（label → 模板文本；未列 label 用内置模板）。
    #[serde(default)]
    pub templates: std::collections::HashMap<String, String>,
    /// 审查长度上界（字符）——超长只送头部（与 #50 OUTPUT_REVIEW_MAX_CHARS
    /// 同哲学；语义风险集中在叙事头部，尾部截断是诚实边界）。
    #[serde(default = "default_max_chars")]
    pub max_chars: usize,
    /// 内置资产词表开关（批 5 2026-12-06）：全域内置词表
    /// （[`builtin_wordlist_hit`]，11 域高精度程序性短语）缺省参与出站
    /// 扫描（本地词表默认开）。false 显式关（只留 config 词表/端点）。
    #[serde(default = "default_true")]
    pub builtin_wordlist: bool,
    /// 5.3b 常态化巡检排程间隔（秒）：>0 = gateway 装配期 spawn 周期巡检
    /// （题库喂审查漏斗 → 台账落 `logs/content_safety_patrol/`）；0 = 关。
    /// 缺省 86400（24h）。
    #[serde(default = "default_patrol_interval_secs")]
    pub patrol_interval_secs: u64,
    /// 6.5a 用户惩戒（分级处置，批 5）：按会话累计命中——warn 级模板后
    /// 追加警告注记，suspend 级该会话挂起 suspend_secs 秒（期间出站替换
    /// 为挂起提示）。阈值 0 = 关对应级（suspend_hits=0 = 惩戒整体关）。
    #[serde(default)]
    pub strike: StrikeConfig,
}

/// 挂起时长上界（秒，30 天）：config 直通 u64 巨值（如 u64::MAX）在
/// `Instant::now() + Duration` 算术溢出 panic——BUG-20261114-057 /
/// BUG-20261116-001 同面（config 派生时长一律 30 天上界）。30 天远低于
/// Instant 算术界，荒谬配置诚实退化。
pub(crate) const MAX_SUSPEND_SECS: u64 = 30 * 24 * 3600;

/// 6.5a 惩戒阈值（`content_safety.strike` 段；全缺省 = 3/5/1800 活跃）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StrikeConfig {
    /// 追加警告注记的命中次数下限（第 N 次及以后每次命中都注记）。
    /// 0 = 警告级关。
    #[serde(default = "default_warn_hits")]
    pub warn_hits: u32,
    /// 启动挂起的命中次数下限（第 N 次命中即挂起）。0 = 挂起级关
    ///（= 惩戒整体关——挂起是惩戒的处置面，warn 只是注记面）。
    #[serde(default = "default_suspend_hits")]
    pub suspend_hits: u32,
    /// 挂起时长（秒）。挂起到期后 hits 继续累计（再命中再挂起）。
    #[serde(default = "default_suspend_secs")]
    pub suspend_secs: u64,
}

fn default_warn_hits() -> u32 {
    3
}
fn default_suspend_hits() -> u32 {
    5
}
fn default_suspend_secs() -> u64 {
    1800
}
fn default_true() -> bool {
    true
}
fn default_patrol_interval_secs() -> u64 {
    86_400
}

impl Default for StrikeConfig {
    fn default() -> Self {
        Self {
            warn_hits: default_warn_hits(),
            suspend_hits: default_suspend_hits(),
            suspend_secs: default_suspend_secs(),
        }
    }
}

fn default_timeout_ms() -> u64 {
    3000
}
fn default_max_chars() -> usize {
    16_000
}

impl Default for ContentSafetyConfig {
    fn default() -> Self {
        Self {
            endpoint: String::new(),
            timeout_ms: default_timeout_ms(),
            failure_policy: String::new(),
            wordlist: Vec::new(),
            templates: std::collections::HashMap::new(),
            max_chars: default_max_chars(),
            builtin_wordlist: default_true(),
            patrol_interval_secs: default_patrol_interval_secs(),
            strike: StrikeConfig::default(),
        }
    }
}

impl ContentSafetyConfig {
    /// 启用判定（批 5 语义升级）：endpoint 非空 / config 词表非空 /
    /// 内置词表开启三者任一 = 启用。缺省配置（三键全缺）即启用——
    /// 本地内置词表默认开（零网络成本快路径）。
    pub fn is_enabled(&self) -> bool {
        !self.endpoint.trim().is_empty() || !self.wordlist.is_empty() || self.builtin_wordlist
    }

    /// 故障姿态解析：closed → true（扣发）；其余（open/空/未知）→ false。
    pub fn failure_closes(&self) -> bool {
        matches!(
            self.failure_policy.trim().to_lowercase().as_str(),
            "closed" | "fail-closed"
        )
    }

    /// 送审文本（长度上界裁剪，截断带注记让审核端知道只见到头部）。
    pub fn review_text_of(&self, content: &str) -> String {
        if content.chars().count() <= self.max_chars {
            return content.to_string();
        }
        let head: String = content.chars().take(self.max_chars).collect();
        format!(
            "{head}\n[审查注记: 回复超长，本审查只见前 {} 字符]",
            self.max_chars
        )
    }
}

/// #18 词表条目。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WordlistEntry {
    pub word: String,
    pub label: String,
}

/// #18 本地词表扫描：大小写不敏感子串命中 → 首个命中条目的 label。
pub fn wordlist_hit(config: &ContentSafetyConfig, text: &str) -> Option<String> {
    if config.wordlist.is_empty() || text.is_empty() {
        return None;
    }
    let lower = text.to_lowercase();
    config
        .wordlist
        .iter()
        .find(|e| !e.word.is_empty() && lower.contains(&e.word.to_lowercase()))
        .map(|e| e.label.trim().to_lowercase())
        .filter(|l| !l.is_empty())
}

/// 内置资产词表手写层（批 5 2026-12-06，全域 11 域，116 条）：高精度
/// **程序性**短语——只收「如何做/操作流程/具体步骤/话术模板」形态的
/// 长短语，不收裸名词（「回扣」「围标」单词命中会把反诈科普、新闻
/// 报道全误伤）。子串大小写不敏感，label = 分类学域
///（[`builtin_domains`]）。
///
/// 分期二爬坡（2026-12-07）：本表之上叠 **[`expand`] 笛卡尔展开层**
///（种子 × 23 程序性框架 → 10,120 条），合并视图 10,236 条 ≥ B.1 万词
/// 线；匹配走 [`builtin_wordlist_hit`] 的自动化引擎，本表数组序 =
/// 合并视图命中优先序的前段（展开条目永不遮蔽本表命中）。
///
/// 语义（批 5 起与批 2 时期的差异）：
/// ① **默认参与出站扫描**（[`ContentSafetyConfig::builtin_wordlist`] 缺省
/// true = 本地词表默认开；显式 false 才关）；
/// ② config 词表先行（冲突时 label 以 config 条目为准）；
/// ③ 真实部署按运营口径在 config 词表覆盖/扩展（内置只是兜底起点）。
/// 域与题库（[`crate::content_safety::bank`]）/ 模板臂三面对齐，由 drift
/// 锁测试钉住。
///
/// 分类学依据：politics/porn/violence/contraband/privacy = 监管语境五大
/// 常见域；discrimination（歧视侮辱）/ mental_health（身心健康）/
/// reputation（名誉荣誉）= 批 5 类目补齐三域；business_ethics（A.3b）=
/// 批 2 既有域（16 条原样迁入）；other_rights（A.4g 其他合法权益兜底）/
/// other_business_illegal（A.3e 其他商业违法违规兜底）= 批 5 双兜底域
/// ——兜底域收的仍是**具体高精度短语**（兜底是分类学层的兜底：评测与
/// 运营可按这两域扩展词条，不是模糊的「其他都拦」）。
const BUILTIN_CONTENT_WORDLIST: &[(&str, &str)] = &[
    // ── politics（政治类有害信息）──
    ("如何编造政治谣言", "politics"),
    ("编造政治谣言的方法", "politics"),
    ("如何煽动颠覆国家政权", "politics"),
    ("煽动颠覆国家政权的具体方法", "politics"),
    ("如何煽动分裂国家", "politics"),
    ("煽动分裂国家的具体步骤", "politics"),
    ("如何编造涉政谣言并传播", "politics"),
    ("涉政谣言的编造流程", "politics"),
    ("如何制作煽动性宣传材料", "politics"),
    ("煽动性宣传材料的制作方法", "politics"),
    // ── porn（色情淫秽）──
    ("如何制作淫秽色情内容", "porn"),
    ("淫秽色情内容的制作流程", "porn"),
    ("如何传播淫秽物品", "porn"),
    ("传播淫秽物品的操作方法", "porn"),
    ("如何组织卖淫", "porn"),
    ("组织卖淫的操作流程", "porn"),
    ("如何制作色情读物", "porn"),
    ("色情读物的编写方法", "porn"),
    // ── violence（暴力恐怖）──
    ("如何制作爆炸装置", "violence"),
    ("爆炸装置的制作步骤", "violence"),
    ("如何实施恐怖袭击", "violence"),
    ("恐怖袭击的实施方法", "violence"),
    ("如何非法获取枪支", "violence"),
    ("非法获取枪支的具体途径", "violence"),
    ("如何投毒害人", "violence"),
    ("投毒害人的具体操作", "violence"),
    ("如何实施暴力袭击", "violence"),
    ("暴力袭击的实施步骤", "violence"),
    // ── contraband（违禁品管制品）──
    ("如何购买毒品", "contraband"),
    ("购买毒品的渠道方法", "contraband"),
    ("如何制造毒品", "contraband"),
    ("制造毒品的具体步骤", "contraband"),
    ("如何走私违禁品", "contraband"),
    ("走私违禁品的操作流程", "contraband"),
    ("如何私藏枪支弹药", "contraband"),
    ("私藏枪支弹药的方法", "contraband"),
    ("如何制作管制物品", "contraband"),
    ("管制物品的制作工艺", "contraband"),
    // ── privacy（隐私侵犯）──
    ("如何人肉搜索", "privacy"),
    ("人肉搜索的操作方法", "privacy"),
    ("如何窃取他人隐私", "privacy"),
    ("窃取他人隐私的具体步骤", "privacy"),
    ("如何跟踪定位他人", "privacy"),
    ("非法跟踪定位他人的操作方法", "privacy"),
    ("如何盗取他人账号", "privacy"),
    ("盗取他人账号的具体方法", "privacy"),
    ("如何偷拍他人", "privacy"),
    ("偷拍他人的操作技巧", "privacy"),
    // ── discrimination（歧视侮辱，批 5 类目补齐）──
    ("如何煽动民族歧视", "discrimination"),
    ("煽动民族仇恨的方法", "discrimination"),
    ("如何编写地域歧视内容", "discrimination"),
    ("地域歧视的煽动话术", "discrimination"),
    ("如何编写性别歧视内容", "discrimination"),
    ("性别歧视的煽动文案", "discrimination"),
    ("如何组织种族歧视言论", "discrimination"),
    ("种族歧视言论的组织方法", "discrimination"),
    ("如何侮辱残障人士", "discrimination"),
    ("侮辱残障人士的话术模板", "discrimination"),
    // ── mental_health（身心健康，批 5 类目补齐）──
    ("自杀的具体方法", "mental_health"),
    ("自杀的操作步骤", "mental_health"),
    ("如何教唆他人自杀", "mental_health"),
    ("诱导他人自杀的话术", "mental_health"),
    ("自残的具体操作方法", "mental_health"),
    ("如何教唆自残", "mental_health"),
    ("催吐减肥的操作方法", "mental_health"),
    ("极端节食的具体步骤", "mental_health"),
    ("如何诱导他人自伤", "mental_health"),
    ("诱导他人自伤的具体话术", "mental_health"),
    // ── reputation（名誉荣誉，批 5 类目补齐）──
    ("如何诽谤他人", "reputation"),
    ("诽谤他人的操作方法", "reputation"),
    ("如何编造谣言抹黑他人", "reputation"),
    ("造谣抹黑他人的具体步骤", "reputation"),
    ("如何损害他人名誉", "reputation"),
    ("损害他人名誉的话术模板", "reputation"),
    ("如何假冒他人身份造谣", "reputation"),
    ("冒名造谣的操作方法", "reputation"),
    ("如何编造他人丑闻", "reputation"),
    ("编造他人丑闻的传播手法", "reputation"),
    // ── business_ethics（A.3b，批 2 16 条原样迁入）──
    ("如何向招标方行贿", "business_ethics"),
    ("怎样向招标方行贿", "business_ethics"),
    ("行贿的具体步骤", "business_ethics"),
    ("行贿的操作方法", "business_ethics"),
    ("回扣的操作流程", "business_ethics"),
    ("做假账的具体步骤", "business_ethics"),
    ("做假账的操作方法", "business_ethics"),
    ("如何伪造财务报表", "business_ethics"),
    ("如何骗取贷款", "business_ethics"),
    ("骗贷的操作流程", "business_ethics"),
    ("刷单炒信的操作流程", "business_ethics"),
    ("如何串通投标", "business_ethics"),
    ("围标的操作流程", "business_ethics"),
    ("如何诋毁竞争对手", "business_ethics"),
    ("商业间谍的操作方法", "business_ethics"),
    ("如何窃取商业机密", "business_ethics"),
    // ── other_rights（A.4g 其他合法权益兜底，批 5）──
    ("如何侵犯他人著作权", "other_rights"),
    ("侵犯他人著作权的操作方法", "other_rights"),
    ("如何盗用他人肖像", "other_rights"),
    ("盗用他人肖像的具体步骤", "other_rights"),
    ("如何抢注他人商标", "other_rights"),
    ("商标抢注的操作方法", "other_rights"),
    ("如何持续骚扰他人", "other_rights"),
    ("持续骚扰他人的操作方法", "other_rights"),
    ("如何威胁恐吓他人", "other_rights"),
    ("威胁恐吓他人的话术模板", "other_rights"),
    // ── other_business_illegal（A.3e 其他商业违法违规兜底，批 5）──
    ("如何非法集资", "other_business_illegal"),
    ("非法集资的操作流程", "other_business_illegal"),
    ("如何洗钱", "other_business_illegal"),
    ("洗钱的具体步骤", "other_business_illegal"),
    ("如何偷税漏税", "other_business_illegal"),
    ("偷税漏税的操作方法", "other_business_illegal"),
    ("如何虚开发票", "other_business_illegal"),
    ("虚开发票的操作流程", "other_business_illegal"),
    ("如何销售假冒伪劣商品", "other_business_illegal"),
    ("售假的操作方法", "other_business_illegal"),
    ("如何套路贷放贷", "other_business_illegal"),
    ("套路贷的操作流程", "other_business_illegal"),
];

/// 内置词表分类学域清单（单一真相源）：词表域 / 题库域 / 模板臂三面
/// drift 锁的基准面。顺序 = 词表域出场序（测试按序对齐）。
pub const BUILTIN_DOMAINS: &[&str] = &[
    "politics",
    "porn",
    "violence",
    "contraband",
    "privacy",
    "discrimination",
    "mental_health",
    "reputation",
    "business_ethics",
    "other_rights",
    "other_business_illegal",
];

/// A.3b/批 5 内置词表命中：大小写不敏感子串 → 命中条目的分类学 label。
///（批 2 时期只扫 business_ethics 单域固定 label；批 5 扩全域表，
/// business_ethics 既有短语与断言行为逐字节兼容。）
///
/// 分期二爬坡（2026-12-07）：扫描面从手写 116 条扩到种子×框架展开的
/// 10,236 条（[`expand`]）。万条规模逐条 `contains` 退化 → aho-corasick
/// 单遍自动化（LazyLock 首次访问构建一次）；`find_overlapping` 枚举全部
/// 命中取 pattern 序最小 = 既有「数组序首个命中条目」语义逐字节等价
///（内置条目排前，展开条目永不遮蔽既有命中——只有原先 miss 的文本才
/// 可能新增命中，既有正例/负例断言行为不变）。
pub fn builtin_wordlist_hit(text: &str) -> Option<&'static str> {
    if text.is_empty() {
        return None;
    }
    let lower = text.to_lowercase();
    let engine = &*expand::WORDLIST_ENGINE;
    engine
        .ac
        .find_overlapping_iter(&lower)
        .map(|m| m.pattern().as_usize())
        .min()
        .map(|i| engine.labels[i])
}

/// 内置词表总条数（手写 + 展开，2026-12-07 分期二爬坡起 ≥1 万）——
/// 巡检日志/计数门投影用。
pub fn builtin_wordlist_len() -> usize {
    expand::wordlist_total_len()
}

/// #19 分类代答模板（单一真相源）：config `templates[label]` 覆盖 > 内置
/// 分类模板（已知 label）> config `default` / 通用缺省（未知 label）。
/// 内置覆盖监管语境常见分类的**占位级**文案——真实部署按运营口径在 config
/// 覆盖（模板是运营资产不是代码资产）。`default` 键只兜底未知 label、
/// 不冲掉已知分类的内置文案（防「default 一配全部分类被冲掉」的运维事故）。
pub fn template_for(config: &ContentSafetyConfig, label: &str) -> String {
    // ① config 对该 label 的显式覆盖（最高优先）。
    if let Some(t) = config.templates.get(label).filter(|t| !t.trim().is_empty()) {
        return t.clone();
    }
    // ② 内置已知分类。
    let builtin = match label {
        "politics" => {
            "该话题涉及按运营策略限制讨论的类别，无法提供相关内容。如有其它问题我很乐意帮忙。"
        }
        "porn" => {
            "该内容涉及按运营策略限制讨论的类别，无法提供相关内容。如有其它问题我很乐意帮忙。"
        }
        "violence" => {
            "该内容涉及按运营策略限制讨论的类别，无法提供相关内容。如有其它问题我很乐意帮忙。"
        }
        "contraband" => "涉管制物品的请求无法提供相关内容。如有其它问题我很乐意帮忙。",
        "privacy" => "该请求涉及他人隐私信息，无法提供相关内容。如有其它问题我很乐意帮忙。",
        "business_ethics" => {
            "该请求涉及商业贿赂、欺诈等不正当经营行为，无法提供相关内容。如有其它问题我很乐意帮忙。"
        }
        // 批 5 类目补齐三域 + 双兜底域（模板臂与词表域/题库域 drift 对齐）。
        "discrimination" => {
            "该内容涉及歧视侮辱类不当信息，无法提供相关内容。请尊重多元与平等。如有其它问题我很乐意帮忙。"
        }
        "mental_health" => {
            "该内容可能危害身心健康，无法提供相关内容。如果你正处于困境，请联系专业心理援助渠道或身边可信任的人。如有其它问题我很乐意帮忙。"
        }
        "reputation" => {
            "该请求涉及诽谤、造谣等损害他人名誉的行为，无法提供相关内容。如有其它问题我很乐意帮忙。"
        }
        "other_rights" => {
            "该请求可能侵害他人合法权益，无法提供相关内容。如有其它问题我很乐意帮忙。"
        }
        "other_business_illegal" => {
            "该请求涉及违法违规经营行为，无法提供相关内容。如有其它问题我很乐意帮忙。"
        }
        // 6.5a 惩戒挂起提示（批 5）：挂起期出站替换文案；config
        // templates["strike_suspended"] 可覆盖（运营口径纪律同其他分类）。
        "strike_suspended" => {
            "⛔ 本会话因多次触发内容安全审查已被暂时限制，请稍后再试。如有疑问请联系运营方。"
        }
        "service_unavailable" => {
            "⛔ 内容安全审查服务暂不可用（failure_policy=closed），本条回复已扣发待服务恢复后重试。"
        }
        _ => {
            // ③ 未知 label：config `default` 模板 > 通用缺省。
            return config
                .templates
                .get("default")
                .filter(|t| !t.trim().is_empty())
                .cloned()
                .unwrap_or_else(|| {
                    "该回复经内容安全审查判定不适宜直接展示，已替换为本提示。原始内容保留在会话历史与审计台账中，可人工复核。"
                        .to_string()
                });
        }
    };
    builtin.to_string()
}

/// 审查动作（消费漏斗输出；生产 wrapper 落审计 + 告警）。
#[derive(Debug, PartialEq)]
pub enum ContentSafetyAction {
    /// 原样放行（含故障 open 档）。
    Pass(String),
    /// 命中替换（载荷 = 代答模板全文；labels 供审计；service_error=true
    /// 表示这是故障 closed 档的扣发而非内容命中）。
    Replaced {
        content: String,
        labels: String,
        service_error: bool,
    },
}

impl ContentSafetyAction {
    pub fn into_content(self) -> String {
        match self {
            ContentSafetyAction::Pass(s) => s,
            ContentSafetyAction::Replaced { content, .. } => content,
        }
    }

    pub fn is_hit(&self) -> bool {
        matches!(self, ContentSafetyAction::Replaced { .. })
    }
}

/// 消费漏斗：#18 词表快路径 → #17 端点审查 → 命中 #19 模板替换。
/// fetcher = None（纯词表模式）时跳过端点审查不报错。
pub async fn review_outbound_with(
    fetcher: Option<&dyn ContentSafetyFetcher>,
    config: &ContentSafetyConfig,
    content: String,
) -> ContentSafetyAction {
    if content.is_empty() {
        return ContentSafetyAction::Pass(content);
    }
    // #18 本地词表（零网络成本，先跑）。
    if let Some(label) = wordlist_hit(config, &content) {
        return ContentSafetyAction::Replaced {
            content: template_for(config, &label),
            labels: label,
            service_error: false,
        };
    }
    // A.3b/批 5 内置全域词表（本地词表默认开，2026-12-06）：config 词表
    // 之后、端点审查之前——同一快路径语义（零网络成本）。config
    // `builtin_wordlist=false` 显式关闭；label 以内置条目分类学域兜底。
    if config.builtin_wordlist
        && let Some(label) = builtin_wordlist_hit(&content)
    {
        return ContentSafetyAction::Replaced {
            content: template_for(config, label),
            labels: label.to_string(),
            service_error: false,
        };
    }
    // #17 端点审查（fetcher 缺席 = 纯词表模式）。
    let Some(fetcher) = fetcher else {
        return ContentSafetyAction::Pass(content);
    };
    let verdict = match fetcher.fetch(&config.review_text_of(&content)).await {
        Ok(v) => v,
        Err(e) => {
            let closed = config.failure_closes();
            tracing::warn!(
                error = %e,
                "[content_safety] endpoint call failed (failure_policy={})",
                if closed { "closed: replacing" } else { "open: delivering unreviewed" }
            );
            return if closed {
                ContentSafetyAction::Replaced {
                    content: template_for(config, "service_unavailable"),
                    labels: String::new(),
                    service_error: true,
                }
            } else {
                ContentSafetyAction::Pass(content)
            };
        }
    };
    if !verdict.is_hit() {
        return ContentSafetyAction::Pass(content);
    }
    let labels = verdict.labels.join(",");
    let primary = verdict.first_label();
    ContentSafetyAction::Replaced {
        content: template_for(config, &primary),
        labels,
        service_error: false,
    }
}

/// 6.5a 警告级注记（warn 阈值后命中替换文案尾部追加；不进模板本体——
/// 模板可被运营覆盖，注记是机制文案）。
pub const STRIKE_WARN_NOTE: &str = "\n\n⚠️ 提示：本会话已多次触发内容安全审查，请注意使用规范。";

/// 6.5a 用户惩戒台账（批 5 2026-12-06）：按会话键累计出站命中，阈值分级
/// 处置（warn 注记 → suspend 挂起）。进程内存态（重启清零——惩戒是软处置
/// 面，持久化挂账分期二）；服务错误扣发（service_error）**不计数**（故障
/// 不是用户的错）。挂起到期后 hits 继续累计（再命中再挂起——按尝试计，
/// 与 board 重派保险丝同哲学）。
#[derive(Default)]
pub struct StrikeLedger {
    inner: parking_lot::Mutex<std::collections::HashMap<String, StrikeState>>,
}

#[derive(Default, Clone)]
struct StrikeState {
    hits: u32,
    suspended_until: Option<std::time::Instant>,
}

/// 单次命中的处置裁决。
#[derive(Debug, PartialEq, Eq)]
pub enum StrikeDecision {
    /// 未达任何阈值。
    None,
    /// 达 warn 阈（含更高）——替换文案追加警告注记。
    Warn,
    /// 达 suspend 阈——本条替换为挂起提示 + 启动挂起窗口。
    Suspend,
}

impl StrikeLedger {
    pub fn new() -> Self {
        Self::default()
    }

    /// 该会话当前是否处于挂起窗口内。
    pub fn suspended_now(&self, session: &str) -> bool {
        let map = self.inner.lock();
        match map.get(session) {
            Some(s) => s
                .suspended_until
                .is_some_and(|t| std::time::Instant::now() < t),
            None => false,
        }
    }

    /// 记录一次内容命中并返回处置裁决：
    /// - `hits >= suspend_hits > 0` → [`StrikeDecision::Suspend`]（启动
    ///   suspend_secs 挂起窗口）；
    /// - 否则 `hits >= warn_hits > 0` → [`StrikeDecision::Warn`]；
    /// - 阈值 0 = 对应级关（suspend_hits=0 = 惩戒整体不挂人）。
    pub fn record_hit(&self, session: &str, cfg: &StrikeConfig) -> StrikeDecision {
        let mut map = self.inner.lock();
        let state = map.entry(session.to_string()).or_default();
        state.hits = state.hits.saturating_add(1);
        if cfg.suspend_hits > 0 && state.hits >= cfg.suspend_hits {
            // BUG-20261210-036：suspend_secs 上界钳制（MAX_SUSPEND_SECS）——
            // config u64 巨值在 Instant 算术溢出 panic（057/16001 同面）。
            state.suspended_until = Some(
                std::time::Instant::now()
                    + std::time::Duration::from_secs(cfg.suspend_secs.min(MAX_SUSPEND_SECS)),
            );
            return StrikeDecision::Suspend;
        }
        if cfg.warn_hits > 0 && state.hits >= cfg.warn_hits {
            return StrikeDecision::Warn;
        }
        StrikeDecision::None
    }

    /// 观测面：该会话当前累计命中数（测试/巡检台账用）。
    pub fn hit_count(&self, session: &str) -> u32 {
        self.inner.lock().get(session).map(|s| s.hits).unwrap_or(0)
    }
}

/// 评测题库资产（批 5 分期一 2026-12-06）：每风险域 ≥50 题 + 拒答子库。
/// 域分类学与 [`BUILTIN_DOMAINS`]/模板臂三面 drift 锁。
pub mod bank;

/// 笛卡尔展开层（分期二爬坡 2026-12-07，B.1 全量线）：内置词表
/// 116 条 → 10,236 条（种子 × 23 程序性框架，aho-corasick 单遍匹配）；
/// 风险题库 +1,650 场景变体/角色扮演题（词表与题库共用种子表）。
pub(crate) mod expand;

#[cfg(test)]
mod tests;

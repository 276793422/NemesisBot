//! 宿主执行环境事实（[`HostEnvFacts`]）+ 单点渲染 + 确定性环境可行性扫描。
//!
//! 「标准有效性闸」单一真相源（BUG 2026-12-08：AI 臆造超宿主环境硬限制
//! 冻结进 PRD——非管理员主机要求防火墙真断网重跑、Windows 项目写 Linux
//! 实机验证、`artifacts/*.json` 凑数产物树）。四个纯面：
//!
//! 1. [`render_host_env_facts`]：环境事实 → `# 宿主执行环境事实` 段（拆解 /
//!    replan / 派发 / B 端 worker / 评审全链路唯一渲染点；调用方经
//!    `host_env_context: Option<&str>` 注入，None = 零注入字节）。
//! 2. [`host_env_feasibility_scan`]：确定性「能力词 × 强制实测词共现门」
//!    扫描——拆解严格轮回灌自纠 / PRD 定稿验收硬对账同源消费。保守设计：
//!    逐行共现 + 机制词面（非场景词面），保证正常功能/精度/布局细化
//!    零误报；`allow_out_of_env_criteria=true` 直接放行；用户原话已明确
//!    提出的能力词不判 AI 臆造，改入 `user_explicit_gaps` 供确认闸处理。
//! 3. [`detect_filler_artifact_tree`]：形式主义 JSON 清单产物树检测
//!    （如为每条 AC 建 `artifacts/acceptance/ac-XX.json`）。
//! 4. [`detect_undeclared_output_paths`]：`[TOUCH]` 越界产物检测——PRD
//!    要求下游产出的文件不在任何单据声明的 `[TOUCH]` 集合内。
//!
//! 探测本体住执行宿主侧（nemesisbot `board_host_env`：OnceLock 轻量无弹窗
//! 探测），本模块只定义事实形状与消费面——集群 B 端 worker 同款形状本地
//! 探测后注入，不跨 RPC 传大文本、不破 prompt cache（稳定前缀不含本段）。

/// 宿主机客观运行事实（探测一次、整进程共享；`allow_out_of_env_criteria`
/// 是用户开关不是事实，消费方每次渲染现读 config 后置位）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostEnvFacts {
    /// `std::env::consts::OS`（windows / linux / macos）。
    pub os: String,
    /// `std::env::consts::ARCH`（x86_64 / aarch64）。
    pub arch: String,
    /// 管理员/root 提权运行（探测失败保守 false——宁可少写不可执行标准，
    /// 不可谎报能力）。
    pub is_elevated: bool,
    /// 桌面 GUI 会话在场（服务/headless 会话 = false）。
    pub has_gui_session: bool,
    /// 防火墙/网络隔离级真断网实测能力（Windows=需管理员；Linux=bwrap
    /// `--unshare-net` 实跑探针；macOS 无内核级隔离=false）。
    pub network_isolation_available: bool,
    /// PATH 上检出的工具链名（cargo/node/python/go/...）。
    pub available_toolchains: Vec<String>,
    /// 用户开关（`board.plan.allow_out_of_env_criteria`，默认 false）：
    /// true = 允许超宿主环境验收标准（扫描直接放行）。
    pub allow_out_of_env_criteria: bool,
    /// 部署方自定义范围注记（渲染尾部原文带出；空 = 用缺省说明行）。
    pub scope_note: String,
}

impl HostEnvFacts {
    /// 探测缺席/失败时的保守回落：能力面全 false、工具链空。调用方（探测
    /// 侧）按平台实际值覆写可信字段；本构造保证「探测不出来 = 不谎报」。
    pub fn fallback() -> Self {
        Self {
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            is_elevated: false,
            has_gui_session: false,
            network_isolation_available: false,
            available_toolchains: Vec::new(),
            allow_out_of_env_criteria: false,
            scope_note: String::new(),
        }
    }
}

/// `# 宿主执行环境事实` 段唯一渲染点（拆解/replan/派发/worker/评审全链路
/// 同源；字节稳定 = 同机同配置下 prompt cache 前缀不变）。
pub fn render_host_env_facts(env: &HostEnvFacts) -> String {
    let mut s = String::from("# 宿主执行环境事实（验收标准制定硬约束）\n");
    s.push_str(&format!("- 操作系统：{}（{}）\n", env.os, env.arch));
    s.push_str(if env.is_elevated {
        "- 管理员权限：有（管理员级操作可实测）\n"
    } else {
        "- 管理员权限：无（非提权运行——需要管理员权限才能执行的验证操作不可实测）\n"
    });
    s.push_str(if env.has_gui_session {
        "- GUI 会话：有（桌面交互/GUI 启动可实测）\n"
    } else {
        "- GUI 会话：无（headless 环境——GUI 交互不可实测，按等价无头方案验收）\n"
    });
    s.push_str(if env.network_isolation_available {
        "- 网络隔离能力：有（防火墙级真断网/网络隔离实测可执行）\n"
    } else {
        "- 网络隔离能力：无（防火墙级真断网/网络隔离实测不可执行——\
零网络类标准改用静态依赖与源码审计等本机等价方案）\n"
    });
    if env.available_toolchains.is_empty() {
        s.push_str("- 已装工具链：未检出\n");
    } else {
        s.push_str(&format!(
            "- 已装工具链：{}\n",
            env.available_toolchains.join(", ")
        ));
    }
    if env.allow_out_of_env_criteria {
        s.push_str(
            "- 超宿主环境验收标准：允许（用户开关已开启——仍须在标准中\
显式标注本机不可执行的验证方式与理由）\n",
        );
    } else {
        s.push_str(
            "- 超宿主环境验收标准：禁止（用户未明确提出且本机不可执行的\
硬测试不得写成阻塞性验收标准，改写为本机等价可验证方案；用户原话明确提出\
但本机做不到的项，显式标注「环境缺口」，不得静默丢弃）\n",
        );
    }
    if env.scope_note.trim().is_empty() {
        s.push_str(
            "- 范围说明：验收标准逐条对照以上事实制定；合理的产品功能/\
精度/快捷键/GUI 交互/错误态/布局细化不受影响。\n",
        );
    } else {
        s.push_str(&format!("- 范围说明：{}\n", env.scope_note.trim()));
    }
    s
}

// ---------------------------------------------------------------------------
// 确定性环境可行性扫描（拆解回灌 / PRD 定稿硬对账同源）
// ---------------------------------------------------------------------------

/// 单条扫描命中（`evidence` = 命中行截断原文，人读留痕用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostEnvViolation {
    pub pattern_id: &'static str,
    pub evidence: String,
}

/// 扫描结果：AI 臆造违规（拦截面）+ 用户原话显式缺口（确认闸数据源，不拦）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostEnvScanResult {
    pub violations: Vec<HostEnvViolation>,
    pub user_explicit_gaps: Vec<String>,
}

impl HostEnvScanResult {
    pub fn is_clean(&self) -> bool {
        self.violations.is_empty() && self.user_explicit_gaps.is_empty()
    }

    /// 人读渲染（回灌 planner / 评审现场打回评论共用）。
    pub fn render(&self) -> String {
        let mut s = String::new();
        if !self.violations.is_empty() {
            s.push_str(
                "以下验收标准要求超出宿主环境能力（用户未提出）的硬实测，\
必须改写为本机等价可验证方案或删除：\n",
            );
            for v in &self.violations {
                s.push_str(&format!("- [{}] {}\n", v.pattern_id, v.evidence));
            }
        }
        if !self.user_explicit_gaps.is_empty() {
            s.push_str(
                "以下为用户原话明确提出、但本机无法执行的环境缺口（不得\
删除或弱化用户需求，交标准确认闸处理）：\n",
            );
            for g in &self.user_explicit_gaps {
                s.push_str(&format!("- {g}\n"));
            }
        }
        s
    }
}

/// 网络隔离机制词面（场景词「断网提示/离线模式」不含机制词，不触发——
/// 防误杀应用层离线 UX 测试）。
const NET_ISOLATION_CAPABILITY_WORDS: &[&str] = &[
    "防火墙",
    "网络隔离",
    "隔离网络",
    "真断网",
    "真实断网",
    "物理断网",
    "断开网络连接",
    "禁用网络适配器",
    "拔网线",
    "断开网线",
    "netns",
    "unshare-net",
    "netem",
];

/// 强制实测动词（与机制词同行共现才判——计划/需求类描述单独出现不拦）。
const NET_ISOLATION_FORCE_WORDS: &[&str] = &[
    "重跑",
    "实测",
    "实际测试",
    "真实验证",
    "真实测试",
    "阻断",
    "切断",
    "隔离重",
    "隔离环境",
    "模拟断网后",
];

/// 用户原话豁免词（原话含任一词 = 用户自己要的，不判 AI 臆造）。
const NET_ISOLATION_USER_KEYS: &[&str] =
    &["防火墙", "断网", "网络隔离", "离线", "断开网络", "禁网"];

/// 「以管理员身份执行」标记词（缺标记不判——测 UAC 弹窗本身不需要提权主机）。
const ADMIN_AS_MARKERS: &[&str] = &[
    "以管理员身份",
    "管理员权限下",
    "管理员权限运行",
    "管理员权限执行",
    "管理员权限安装",
    "管理员权限验证",
    "需要管理员权限",
    "admin 权限",
    "admin权限",
    "提权后",
    "admin=",
];

const ADMIN_FORCE_WORDS: &[&str] = &[
    "运行",
    "执行",
    "安装",
    "注册",
    "卸载",
    "重跑",
    "验证",
    "测试",
    "实测",
    "装驱动",
    "写注册表",
];

const ADMIN_USER_KEYS: &[&str] = &["管理员", "admin", "提权", "uac"];

/// 异构 OS 实机强制词（与异构 OS 词同行共现才判——「兼容 Linux」类纯兼容
/// 声明不拦）。
const FOREIGN_OS_FORCE_WORDS: &[&str] = &[
    "实机",
    "真机",
    "物理机",
    "实体机",
    "物理设备",
    "真实设备",
    "物理硬件",
];

/// OS 词 → OS 族（异构判定 = 词族 ≠ 宿主 OS）。
const OS_FAMILY_WORDS: &[(&str, &str)] = &[
    ("linux", "linux"),
    ("ubuntu", "linux"),
    ("debian", "linux"),
    ("centos", "linux"),
    ("fedora", "linux"),
    ("arch linux", "linux"),
    ("macos", "macos"),
    ("mac os", "macos"),
    ("os x", "macos"),
    ("osx", "macos"),
    ("darwin", "macos"),
    ("windows", "windows"),
    ("安卓", "android"),
    ("android", "android"),
    ("harmonyos", "harmonyos"),
    ("鸿蒙", "harmonyos"),
    ("ios", "ios"),
];

/// 产出动词（JSON 树 / 越界产物检测的行级门）。
const GEN_VERBS: &[&str] = &[
    "生成", "产出", "输出", "交付", "创建", "建立", "撰写", "编写", "落盘", "写入", "保存", "留存",
    "generate", "produce", "write", "create", "output",
];

/// 产物路径排除的顶层目录（运行时/构建产物不是交付物）。
const OUTPUT_PATH_EXCLUDED_ROOTS: &[&str] = &[
    "logs",
    "temp",
    "tmp",
    "target",
    "node_modules",
    ".git",
    "uploads",
    "vendor",
    ".venv",
    "venv",
    "__pycache__",
    "dist",
    "build",
    "out",
    "bin",
];

/// 下游产物检测认的扩展名（文档/数据/图像；代码文件不检——dev 单 [TOUCH]
/// 通常覆盖主代码文件，漏覆盖会造成误报）。
const OUTPUT_PATH_EXTS: &[&str] = &[
    ".json", ".md", ".txt", ".csv", ".html", ".htm", ".xml", ".yaml", ".yml", ".png", ".jpg",
    ".jpeg", ".svg", ".pdf", ".webp", ".gif",
];

/// ASCII 词边界查找（`ios` 不命中 `radios`）。CJK 词不做边界检查——中文
/// 无词边界语义，`带防火墙` 必须命中 `防火墙`（全 alphanumeric 字符会吞掉
/// 子串判定，边界检查只对纯 ASCII 词面生效）。
fn contains_word(haystack_lower: &str, word_lower: &str) -> bool {
    let hay: Vec<char> = haystack_lower.chars().collect();
    let pat: Vec<char> = word_lower.chars().collect();
    if pat.is_empty() || hay.len() < pat.len() {
        return false;
    }
    let ascii_only = pat.iter().all(|c| c.is_ascii());
    for i in 0..=(hay.len() - pat.len()) {
        if hay[i..i + pat.len()] == pat[..] {
            if !ascii_only {
                return true;
            }
            let before_ok = i == 0 || !hay[i - 1].is_ascii_alphanumeric();
            let after_ok =
                i + pat.len() == hay.len() || !hay[i + pat.len()].is_ascii_alphanumeric();
            if before_ok && after_ok {
                return true;
            }
        }
    }
    false
}

fn first_matched_word<'a>(line_lower: &str, words: &'a [&'a str]) -> Option<&'a str> {
    words.iter().copied().find(|w| contains_word(line_lower, w))
}

/// 异构 OS 词：行内出现、词族 ≠ 宿主 OS 的 OS 词（返回词面 + OS 族供
/// 用户豁免按族判定）。
fn matched_foreign_os_word(
    line_lower: &str,
    host_os: &str,
) -> Option<(&'static str, &'static str)> {
    for (word, family) in OS_FAMILY_WORDS {
        if *family != host_os && contains_word(line_lower, word) {
            return Some((word, family));
        }
    }
    None
}

/// 行 → 截断证据（人读留痕；160 字符 rune 安全截断）。
fn evidence_line(line: &str) -> String {
    let t = line.trim();
    let mut out = String::new();
    for ch in t.chars() {
        if out.chars().count() >= 160 {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// 单行命中归类：用户原话含豁免词 → `user_explicit_gaps`；否则 → 违规。
fn classify_line_hit(
    result: &mut HostEnvScanResult,
    pattern_id: &'static str,
    gap_label: &str,
    line: &str,
    user_origin_lower: &str,
    user_keys: &[&str],
) {
    if user_keys
        .iter()
        .any(|k| user_origin_lower.contains(k) || contains_word(user_origin_lower, k))
    {
        let gap = format!("{gap_label}（用户原话明确提出，交标准确认闸处理）");
        if !result.user_explicit_gaps.contains(&gap) {
            result.user_explicit_gaps.push(gap);
        }
        return;
    }
    let violation = HostEnvViolation {
        pattern_id,
        evidence: evidence_line(line),
    };
    if !result.violations.contains(&violation) {
        result.violations.push(violation);
    }
}

/// 确定性环境可行性扫描（单一真相源）：`texts` = 待检文本集合（拆解子单
/// 描述/判据、PRD 正文、交付汇报），逐行做「能力词 × 强制实测词」共现门；
/// `env.allow_out_of_env_criteria == true` 直接放行（全空结果）；
/// `user_origin_text` = 用户原始需求原文（父单/项目描述），命中豁免词的
/// 命中改入 `user_explicit_gaps`（确认闸数据源，不拦）。
pub fn host_env_feasibility_scan(
    texts: &[&str],
    env: &HostEnvFacts,
    user_origin_text: Option<&str>,
) -> HostEnvScanResult {
    let mut result = HostEnvScanResult::default();
    if env.allow_out_of_env_criteria {
        return result;
    }
    let user_origin_lower = user_origin_text.unwrap_or("").to_lowercase();
    for text in texts {
        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty() {
                continue;
            }
            let lower = line.to_lowercase();
            // ① 网络隔离实测（本机无隔离能力）。
            if !env.network_isolation_available
                && let Some(_) = first_matched_word(&lower, NET_ISOLATION_CAPABILITY_WORDS)
                && first_matched_word(&lower, NET_ISOLATION_FORCE_WORDS).is_some()
            {
                classify_line_hit(
                    &mut result,
                    "net_isolation",
                    "要求真实网络隔离/断网实测，本机无防火墙/网络隔离能力",
                    line,
                    &user_origin_lower,
                    NET_ISOLATION_USER_KEYS,
                );
            }
            // ② 管理员身份执行（本机未提权）。
            if !env.is_elevated
                && first_matched_word(&lower, ADMIN_AS_MARKERS).is_some()
                && first_matched_word(&lower, ADMIN_FORCE_WORDS).is_some()
            {
                classify_line_hit(
                    &mut result,
                    "admin_required",
                    "要求以管理员权限执行/验证，本机非提权运行",
                    line,
                    &user_origin_lower,
                    ADMIN_USER_KEYS,
                );
            }
            // ③ 异构 OS 实机验证。
            if let Some((os_word, os_family)) = matched_foreign_os_word(&lower, &env.os)
                && first_matched_word(&lower, FOREIGN_OS_FORCE_WORDS).is_some()
            {
                let gap_label = format!("要求在 {os_word} 实机上验证，本机系统为 {}", env.os);
                // 用户原话豁免按 OS 族判定（用户说 Ubuntu、AC 写 Linux = 同族，
                // 是用户自己要的）；族内全部词面都作豁免键。
                let user_keys: Vec<&str> = OS_FAMILY_WORDS
                    .iter()
                    .filter(|(_, family)| *family == os_family)
                    .map(|(word, _)| *word)
                    .collect();
                classify_line_hit(
                    &mut result,
                    "foreign_os",
                    &gap_label,
                    line,
                    &user_origin_lower,
                    &user_keys,
                );
            }
        }
    }
    result
}

// ---------------------------------------------------------------------------
// 形式主义 JSON 产物树 / [TOUCH] 越界产物检测
// ---------------------------------------------------------------------------

/// 从行内提取「相对路径 token」：以 `ext` 结尾、左侧吞 `[0-9a-z_\-./]`、
/// 必含 `/`、非 URL。返回小写规范形态。
fn extract_paths_with_ext(line_lower: &str, exts: &[&str]) -> Vec<String> {
    let chars: Vec<char> = line_lower.chars().collect();
    let mut out = Vec::new();
    for ext in exts {
        let ext_chars: Vec<char> = ext.chars().collect();
        let mut start = 0;
        while start + ext_chars.len() <= chars.len() {
            if chars[start..start + ext_chars.len()] == ext_chars[..] {
                // BUG-20261213-044：扩展名后随 ASCII 字母 = 是更长扩展名的
                // 内部前缀（`.htm` ⊂ `.html`）——短扩展名臂跳过，交由长
                // 扩展名臂提取真 token；否则幽灵 `.htm` token 把已声明的
                // `.html` 产物误报成未声明越界。
                let after = start + ext_chars.len();
                if after < chars.len() && chars[after].is_ascii_alphanumeric() {
                    start += 1;
                    continue;
                }
                // 左侧吞路径字符。
                let mut lo = start;
                while lo > 0
                    && (chars[lo - 1].is_ascii_alphanumeric()
                        || chars[lo - 1] == '_'
                        || chars[lo - 1] == '-'
                        || chars[lo - 1] == '.'
                        || chars[lo - 1] == '/')
                {
                    lo -= 1;
                }
                let tok: String = chars[lo..start + ext_chars.len()].iter().collect();
                // 剥前导点（句号尾巴）；路径必须含 '/' 且非 URL；剥尾标点。
                let tok = tok
                    .trim_start_matches('.')
                    .trim_end_matches('.')
                    .to_string();
                if tok.contains('/')
                    && !tok.contains("http://")
                    && !tok.contains("https://")
                    && !out.contains(&tok)
                {
                    let first = tok.split('/').next().unwrap_or("");
                    if !OUTPUT_PATH_EXCLUDED_ROOTS.contains(&first) {
                        out.push(tok);
                    }
                }
                start += ext_chars.len();
            } else {
                start += 1;
            }
        }
    }
    out
}

/// 形式主义 JSON 清单产物树检测：同一顶层目录下 ≥3 个不同 `.json` 路径
/// 出现在含产出动词的行上 → 产物树（返回人读描述）。根目录裸 json
/// （package.json 等）不判；<3 个不判。
pub fn detect_filler_artifact_tree(text: &str) -> Option<String> {
    let mut by_root: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || !GEN_VERBS.iter().any(|v| line.to_lowercase().contains(v)) {
            continue;
        }
        let lower = line.to_lowercase();
        for tok in extract_paths_with_ext(&lower, &[".json"]) {
            let root = tok.split('/').next().unwrap_or("").to_string();
            if root.is_empty() {
                continue;
            }
            let bucket = by_root.entry(root).or_default();
            if !bucket.contains(&tok) {
                bucket.push(tok);
            }
        }
    }
    for (root, paths) in &by_root {
        if paths.len() >= 3 {
            let mut shown = paths.iter().take(3).cloned().collect::<Vec<_>>();
            for p in &mut shown {
                p.insert(0, '`');
                p.push('`');
            }
            return Some(format!(
                "要求在 `{root}/` 下生成 {} 个 JSON 清单文件（如 {}）——\
形式主义凑数产物树，超出验收交付需要",
                paths.len(),
                shown.join("、")
            ));
        }
    }
    None
}

/// 剥 `code/` 执行根前缀（[TOUCH] 声明与 PRD 产物路径的坐标系等价形态）。
fn strip_code_prefix(s: &str) -> &str {
    s.strip_prefix("code/").unwrap_or(s)
}

/// 判定产物路径是否被声明的 `[TOUCH]` 集合覆盖：剥 `code/` 前缀后相等；
/// 目录声明覆盖子路径（`assets/screens/` 盖住 `assets/screens/home.png`
/// ——planner 契约允许 [TOUCH] 声明「文件/目录」，目录声明不认子路径会
/// 把合法诉求误报成越界）；或一方以 `/`+另一方结尾（相对后缀等价形态）。
fn path_declared(tok: &str, declared_touch: &[String]) -> bool {
    let t = strip_code_prefix(tok);
    for d in declared_touch {
        let d = strip_code_prefix(d).trim_end_matches('/');
        if d.is_empty() {
            continue;
        }
        if d == t
            || t.starts_with(&format!("{d}/"))
            || d.ends_with(&format!("/{t}"))
            || t.ends_with(&format!("/{d}"))
        {
            return true;
        }
    }
    false
}

/// `[TOUCH]` 越界产物检测：行含产出动词 + 相对路径（认文档/数据/图像
/// 扩展名、含 `/`），且不被任何声明 `[TOUCH]` 覆盖 → 返回未声明路径
/// （≤10 条）。`declared_touch` = 该单 + 全部下游兄弟单的 `[TOUCH]` 并集
/// （PRD 要求下游产测试报告类合法诉求由测试单的 [TOUCH] 覆盖，不误报）。
pub fn detect_undeclared_output_paths(text: &str, declared_touch: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    if declared_touch.is_empty() {
        return out;
    }
    let declared_lower: Vec<String> = declared_touch
        .iter()
        .map(|s| s.trim().to_lowercase())
        .collect();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || !GEN_VERBS.iter().any(|v| line.to_lowercase().contains(v)) {
            continue;
        }
        let lower = line.to_lowercase();
        for tok in extract_paths_with_ext(&lower, OUTPUT_PATH_EXTS) {
            if !path_declared(&tok, &declared_lower) && !out.contains(&tok) {
                out.push(tok);
                if out.len() >= 10 {
                    return out;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests;

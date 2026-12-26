//! 全自动流转：确定性验收锚点——零 LLM 成本、零命令执行的客观
//! 检查层（统一定义：本模块与 planner prompt 的 `[CHECK]` 指令段同步
//! 演化）。
//!
//! 验收标准（`acceptance_criteria` 自由文本）中以 `[CHECK]` 开头的行是
//! 客观锚点，其余行照旧走 LLM 语义项（`parse_anchors` 返回二元组）：
//!
//! ```text
//! [CHECK] file:src/lib.rs exists            — 文件存在
//! [CHECK] re:交付完成                        — 对 worker delivery 文本正则匹配
//! [CHECK] file:docs/api.md contains:鉴权     — 文件内容包含关键词
//! [CHECK] file:src/main.rs re:^fn main      — 文件内容正则匹配
//! ```
//!
//! **行内注释（编写陷阱防线，2026-10-13）**：行内 ` # `（空格#空格）
//! 之后是编写者注释，不参与匹配——`[CHECK] re:^测试通过 # 汇报须含测试结论`
//! 只用前半段。引号感知：引号**成对**时引号内的 ` # ` 是字面内容不切
//! （`exec:git log --format="%h # %s"` 不被误截）；引号不成对退简单切分。
//! re: 模式无分隔却含空白/非 ASCII（疑似把描述写进匹配式）时
//! **WARN 不拒装**（兼容存量），且该锚点 FAIL 时明细尾部带编写面诊断
//! （「应用 ` # ` 分隔注释」）——歧义输入宁 WARN 不假 FAIL，重派前先给
//! 编写者纠错线索。
//!
//! **exec: 锚点（config 闸门默认开，2026-12-02 用户拍板；看板配置页可关）**：
//! `[CHECK] exec:<命令>` 在锚点
//! 根目录（项目目录在场优先，否则 workspace 根）以子进程执行命令，退出码
//! 0 = 过、非 0 = 不过。服务「表现层零可执行验证手段」（21 个 JS 文件全
//! 靠人眼的教训）。护栏三件：[`ExecAnchorPolicy`]（
//! `board.review.exec_anchors_enabled`
//! 总闸，缺省 true）+ 单条执行超时（默认 120s，超时 = 不过）+ 输出截断（防大输
//! 出撑爆评论/planner prompt）。关闭时 exec 锚点**诚实跳过并注记**
//! （[`run_anchors_dual_ext`] 的第二返回值），不做 PASS 也不做 FAIL——
//! 跳过项进提示/评论，不进失败集（否则会触发重派，重蹈假红病灶）。planner
//! 对可运行时验证的子单**应**产出此形态（按交付物技术栈
//! 选命令）。两道闸护航：解析期危险命令黑名单（[`validate_exec_anchor_command`]
//! 删除/网络外联/任意代码执行形态直接拒绝）+ 环境依赖探针（
//! [`run_exec_anchor`]：命令解释器/关键工具缺失 = 诚实 SKIP 不计失败不进
//! 失败签名集——master 环境缺失不得冤枉重派，同型冤案防线）。
//!
//! 其余文件类锚点只读 `std::fs`，路径经 [`resolve_anchor_path`] 单点收紧：
//! 仅限根子树内相对路径，拒绝绝对路径 / `..` 穿越 / 8.3 短名 /
//! 符号链接越界（canonicalize 后前缀校验）。无法解析的 `[CHECK]` 行不
//! 拒绝——回落语义项，诚实降级不炸验收。
//!
//! **归一化根链（[`run_anchors_dual`]，2026-12-07 锚点根序机械归一）**：
//! 文件类锚点按根序 `[执行根, 项目目录, 工作区]` 逐根判定，首个满足谓词
//! 的根即通过——工作区根保持在链尾 = 通过条件是旧双根的**严格超集**（旧
//! 能过的新必能过，不制造新 FAIL）。
//!
//! 三根的来历：
//! - **执行根** `<项目目录>/code/`（树形契约在场时）：worker 的交付坐标
//!   系就是 code/ 执行根（`workdir_contract_block` 单点声明，判据与交付
//!   同坐标系）。NB-6 十一轮锚点战争根修——判据 `file:docs/prd.md` 按
//!   契约实际落 `<项目>/code/docs/prd.md`，旧双根 `[workspace, 项目目录]`
//!   根本不含执行根 → 十一轮 FAIL → 11 次重写 → 挑战链 3 单全灭 → 阶梯③
//!   项目级推倒重来。执行根置首后契约交付一次命中，明细带「执行根归一」
//!   审计标记（判据坐标系与落盘坐标系在归一链下对齐的实证）。`code/`
//!   缺席 = 旧平铺项目，执行根回落项目目录（链中不重复出现）。
//! - **项目目录**（`board-projects/<项目名>/`，2026-10-09 web-FPS 锚点
//!   全败根修）：档案管线把 worker 变更集合并在这里（`git_repo::
//!   merge_changeset` 的唯一落点，设计上不进主 workspace）。
//! - **工作区根**：非档案管线首跑件的直写落点；无项目归属时是唯一根
//!   （行为与旧单根版 [`run_anchors`] 一致）。
//!
//! `re:` 交付文本锚点与 FS 无关，不受根链影响。exec: 锚点的 cwd 已是
//! code/ 在场优先（[`run_anchors_dual_ext`]），与执行根语义同构。
//!
//! **§3.6 卫生闸（刀4b，2026-12-08）——契约一致性 WARN 注记**：文件类
//! 锚点命中明细追加两形态 WARN（[`anchor_hygiene_note`]，只加可见性
//! 不改判定）：执行根命中但低优先根存在同名副本 →「契约外副本在场」
//! （版本漂移风险）；树形契约在场但命中落点非执行根 →「契约外落点」
//! （带契约提醒）。**诚实边界（原案裁剪决议）**：计划 §3.6 的「违约独
//! 命中 → 判据机械改写 + 重派一次」**不可机械执行**——项目目录命中
//! 可以是档案管线合并产物（`merge_changeset` 唯一落点，web-FPS NB-22
//! 双根核验根修即为此存在），工作区命中可以是首跑件直写合法形态，
//! 锚点无法区分写入者；机械改写判据还会破坏执行根相对视图（刀1 根
//! 相对解析架构下判据文本坐标系无关）。注记 = 该形态下机械可见性的
//! 诚实上限，语义追责（判据修订/契约强调）归评审语义层。

use regex::Regex;
use std::path::{Path, PathBuf};

/// 锚点检查上限（超过按失败处理，诚实降级；防锚点检查本身变成内存攻击面）。
const MAX_ANCHOR_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// exec: 锚点单条执行超时缺省值（秒；超时 = 不过 + kill）。config 显式
/// 配置 `board.review.exec_anchor_timeout_secs` 时可覆盖。
pub const EXEC_ANCHOR_DEFAULT_TIMEOUT_SECS: u64 = 120;

/// exec: 锚点输出保留上限（字符，取尾部）——防大输出撑爆评论与 prompt。
const EXEC_OUTPUT_TAIL_CHARS: usize = 1024;

/// 锚点行前缀（trim 后判定；planner 指令段使用同一标记）。
pub const ANCHOR_PREFIX: &str = "[CHECK]";

/// 按首个**引号外**的 ` # ` 切掉行尾显式注释，返回（前段, 是否有显式注释）
/// ——统一定义，re:/exec:/file: 各臂共用。
///
/// 引号感知：单/双引号**成对**（全行偶数）时，引号内的 ` # ` 是字面内容
/// 不是注释——`exec:git log --format="%h # %s"`、`re:"\d+ # \d+"` 不被误切
/// （复检批发现 quote-blind 切分会把这类命令截断在引号中间，编写者意图
/// 与语义漂移的同族问题）。转义形态 `\ \#\ ` 的 `#` 前是反斜杠非空格，
/// 天然不命中。字节扫描安全：`'`/`"`/`#`/` ` 均为 ASCII，UTF-8 多字节
/// 序列（≥0x80）不会误配，`rest[..i]` 落在字符边界上。
///
/// 引号不成对 → 退 quote-blind 盲切（多角度审计-13 改向）：
/// 视引号为普通字符，注释切在**最后一个** ` # `——编写约定注释在行尾，
/// 残引号在 pattern 中间时早切会把 pattern 主体截断在引号残迹前
///（`re:"\d+ # \d+ # 备注` 少个闭引号，早切只剩 `\d+`）；取末个保住主体。
/// 英文叙述撇号（`it's done # 备注`）单 ` # ` 场景首末等价，不受影响。
/// 切分落 **debug**（闭环-13 降档）：本函数在 sweep/验收热路径
/// 被反复调用（has_file_anchor 等 tick 级扫查），残缺引号的存量单子会
/// 每 tick 刷一条 WARN（30s tick ≈ 2880 条/天）——编写面诊断的正确落点
/// 是安装期 WARN（`warn_if_prose_pattern` 的 prose 检查）与 FAIL 面明细，
/// 此处降 debug 保现场可查不刷屏。
fn split_anchor_comment(rest: &str) -> (&str, bool) {
    let quote_aware =
        rest.matches('\'').count().is_multiple_of(2) && rest.matches('"').count().is_multiple_of(2);
    if !quote_aware {
        tracing::debug!(
            "[Anchor] 锚点引号不成对（残缺引号），退 quote-blind 注释切分（最后一个 ` # ` 为注释起点）：{rest}"
        );
        if let Some((idx, _)) = rest.rmatch_indices(" # ").next() {
            // idx 指向 ` # ` 的前导空格；前段含该空格（与 quote-aware 臂
            // 的 `&rest[..i]` 同形态，调用方各自 trim）。
            return (&rest[..idx + 1], true);
        }
        return (rest, false);
    }
    let bytes = rest.as_bytes();
    let (mut in_single, mut in_double) = (false, false);
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'#' if i > 0
                && bytes[i - 1] == b' '
                && bytes.get(i + 1) == Some(&b' ')
                && !in_single
                && !in_double =>
            {
                return (&rest[..i], true);
            }
            _ => {}
        }
    }
    (rest, false)
}

/// 剥模式两端的成对包裹引号（多角度审计-13）：编写者借引号包住
/// 含空白的模式（shell 习惯），但 re:/contains: 的模式是裸文本——引号字面
/// 进了正则/关键词几乎永远匹配不上（`re:"交付完成"` 字面找 `"交付完成"`，
/// 而交付文本极少逐字含引号 → 大概率 FAIL → 无谓重派）。只剥**成对**包裹
/// （首尾同引号字符且长度 ≥2）；不成对（残引号）不动——那是
/// split_anchor_comment 盲切分支的病态输入域，此处不猜。
/// 方向注记（诚实面）：剥引号是**超集匹配**（不带引号的匹配 ⊇ 带引号字面
/// 的匹配），只会把 FAIL 翻成 PASS、绝不把 PASS 翻成 FAIL——不构成验收
/// 放水面（planner/评审对交付内容的核验不靠锚点单点，exec:/file: 锚点
/// 是客观实核）。
fn strip_wrap_quotes(pattern: &str) -> &str {
    let b = pattern.as_bytes();
    let wrapped = b.len() >= 2 && b[0] == b[b.len() - 1] && (b[0] == b'"' || b[0] == b'\'');
    if wrapped {
        &pattern[1..pattern.len() - 1]
    } else {
        pattern
    }
}

/// re: 模式「疑似描述混入」判定——两档谓词（多角度审计-13 拆分）：
/// - **安装 WARN 用窄档**（[`pattern_looks_like_prose_strict`]）：含空白才
///   疑似——多词自然语言描述的强信号。纯 CJK 无空白（`re:交付完成`，planner
///   提示词自己推荐的形态）是合法匹配式，WARN 是误报噪音。
/// - **编写诊断用宽档**（本函数，R3 反馈分流后唯一失败面消费点 =
///   [`authoring_note`]）：含空白**或**非 ASCII——审计面诊断零成本（只挂
///   FAIL 条目），CJK 模式失配也值得提醒「可能把描述写进了匹配式」。
fn pattern_looks_like_prose(pattern: &str) -> bool {
    pattern.chars().any(|c| c.is_whitespace() || !c.is_ascii())
}

/// 安装 WARN 谓词（窄档）：仅空白。见 [`pattern_looks_like_prose`] 分档说明。
fn pattern_looks_like_prose_strict(pattern: &str) -> bool {
    pattern.chars().any(|c| c.is_whitespace())
}

/// 解析期编写面 WARN（不拒装）：无显式 ` # ` 分隔 yet 模式含空白 → 大概率
/// 把描述写进了匹配式（核验几乎必然失败 → 无谓重派）。照常安装（存量验收
/// 标准零迁移），只落 WARN 供编写者自查。纯 CJK 无空白不 WARN（合法匹配式）。
fn warn_if_prose_pattern(pattern: &str, explicit_comment: bool, raw: &str) {
    if !explicit_comment && pattern_looks_like_prose_strict(pattern) {
        tracing::warn!(
            "[Anchor] re: 模式疑似混入描述文本（含空白且未用 ` # ` 分隔注释），已照常安装；若本意为「pattern + 注释」请改写为 `<pattern> # <注释>`：{raw}"
        );
    }
}

/// exec: 锚点的执行策略（护栏闸）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecAnchorPolicy {
    /// 不执行（默认）：exec 锚点诚实跳过并注记，不进失败集。
    Disabled,
    /// 执行：`timeout_secs` 为单条超时（超时 = 不过）。
    Enabled { timeout_secs: u64 },
}

/// 锚点种类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnchorKind {
    /// `file:<路径> exists` — 文件存在。
    FileExists,
    /// `file:<路径> re:<正则>` — 文件内容正则匹配。
    FileRegex,
    /// `file:<路径> contains:<关键词>` — 文件内容包含关键词。
    FileContains,
    /// `re:<正则>` — 对 worker delivery 文本（验收输入）正则匹配。
    ContentRegex,
    /// `exec:<命令>` — 在锚点根目录执行命令，退出码 0 = 过（
    /// 受 [`ExecAnchorPolicy`] 闸门，config 缺省开、看板配置页可关）。
    Exec,
}

impl AnchorKind {
    /// 派发/评审文案里的短名（`AnchorResult::detail` 拼接用）。
    pub fn as_str(&self) -> &'static str {
        match self {
            AnchorKind::FileExists => "文件存在",
            AnchorKind::FileRegex => "文件正则",
            AnchorKind::FileContains => "文件包含",
            AnchorKind::ContentRegex => "交付文本正则",
            AnchorKind::Exec => "命令执行",
        }
    }

    /// 是否 file: 类锚点（存在/正则/包含——锚点根解析产物路径的三种形态）。
    /// 拓扑分类统一定义：file: 锚点在派发端 workspace 实核 → 只能派本节点；
    /// `re:`（对交付文本核对）与 `exec:`（worker 自证 + master 重放，环境
    /// 缺失诚实 SKIP）跨节点安全，不计入拓扑约束。
    pub fn is_file_anchor(&self) -> bool {
        matches!(
            self,
            AnchorKind::FileExists | AnchorKind::FileRegex | AnchorKind::FileContains
        )
    }
}

/// 一条解析后的锚点（`raw` = 原始行，明细评论里回显）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnchorCheck {
    pub raw: String,
    pub kind: AnchorKind,
    /// 文件类 = workspace 相对路径；ContentRegex = 空串。
    pub target: String,
    /// 正则模式 / 关键词；FileExists = None。
    pub pattern: Option<String>,
}

/// 单条锚点执行结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnchorResult {
    pub anchor: AnchorCheck,
    pub passed: bool,
    pub detail: String,
}

/// 被拒绝的锚点行（路径形态不安全：绝对路径 / `..` 穿越 / 盘符 / UNC /
/// 8.3 短名）。拒绝 = 不产出锚点、行回落语义项 + 调用方落告警评论——
/// 恶意/不安全锚点是验收标准自身的毛病，重派惩罚不到执行者，也不得
/// 让验收炸掉或变成对工作区外文件系统的探测激励。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RejectedAnchor {
    pub raw: String,
    pub reason: String,
}

/// AC 是否含 `re:`（交付文本正则）锚点：这类锚点核对的
/// 是 worker delivery 文本本体，可被「把标记字符串抄进交付文本」欺骗
/// （真机实证）；file: 类锚点核的是真实文件，不在本判定内。调用方
/// （评审）据此按需启用自检取证。
pub fn has_content_regex_anchor(acceptance_criteria: &str) -> bool {
    let (anchors, _, _) = parse_anchors(acceptance_criteria);
    anchors.iter().any(|a| a.kind == AnchorKind::ContentRegex)
}

/// AC 是否含 file: 类锚点（`file:` 存在/正则/包含三种形态）。**拓扑约束
/// 谓词**：file: 锚点在派发端（看板权威端）workspace 解析
/// 实核，而远端节点的交付文件不在派发端 workspace——含 file: 锚点的单只能
/// 派给本节点执行。`re:`（交付文本）与 `exec:`（worker 自证 + master 重放，
/// ）锚点跨节点安全，**不**计入本谓词。消费方（全部必须走本谓词，
/// 不许各自内联解析）：`reject_remote_file_anchors` 拓扑硬闸 /
/// `rank_dispatch_candidates` 候选过滤（换节点/兜底/匹配器决策面）/
/// `rebalance_queued_to_worker` 重平衡偷单过滤。真机 //
/// 实证：决策面不感知本谓词 → 产出非法远端目标 → 拓扑闸
/// 拦下 → 死锁或取消后无补偿。E2E-1 验收实证：exec 锚点
/// 误计入本谓词 → 纯 exec/re 锚点单全体停车。
pub fn has_file_anchor(acceptance_criteria: &str) -> bool {
    let (anchors, _, _) = parse_anchors(acceptance_criteria);
    anchors.iter().any(|a| a.kind.is_file_anchor())
}

/// AC 是否含 `exec:` 锚点（命令执行形态）。**派发闸谓词**：exec 锚点
/// 评审重放执行根 = 单据项目目录（无项目回落权威端主 workspace 根），
/// 集群派发要求单据必须挂项目——否则 worker 按项目目录交付的产物在
/// 权威端主 workspace 根重放必然错根失败（NB-52 实证链：could not
/// find Cargo.toml 假 FAIL → 烧熔断 → 停车转人工）。消费方：
/// `dispatch_issue_core` 项目归属闸（NB-52 修复②）/ anchor_contract_block。
/// 与 [`has_file_anchor`] / [`has_content_regex_anchor`] 同纪律：消费方
/// 走谓词，不许各自内联解析。
pub fn has_exec_anchor(acceptance_criteria: &str) -> bool {
    let (anchors, _, _) = parse_anchors(acceptance_criteria);
    anchors.iter().any(|a| a.kind == AnchorKind::Exec)
}

/// R2 锚点契约块（NB-6 根修，2026-12-02）：AC 含 `[CHECK]` 锚点时的派发
/// 任务文本注入段——worker 第 1 轮就知道每类锚点**查什么**（re: 查交付
/// 评论 / file: 查交付文件 / exec: 查命令退出码），消「worker 修文件而
/// 锚点查评论」的判定对象错位（NB-6 三轮熔断链的 ②③ 环节：修对象 ≠
/// 判定对象，努力与闸门永不相交）。**单点实现**：本地档与集群档任务文本
/// 构造同源消费（`build_dispatch_prompt` 唯一注入点——手动派发/FAIL 重派/
/// autopilot 全走 dispatch_issue_core 单一漏斗），严禁两套文案两套语义。
/// AC 无锚点 = `None`（prompt 字节与无锚点时一致，不破 prompt cache）。
/// 纯函数（无 IO），单测直测。
pub fn anchor_contract_block(acceptance_criteria: Option<&str>) -> Option<String> {
    let ac = acceptance_criteria?;
    let (anchors, _, _) = parse_anchors(ac);
    if anchors.is_empty() {
        return None;
    }
    let mut s = String::from(
        "[验收锚点契约（系统注入，交付前必读）]\n\
         本单验收标准含 [CHECK] 锚点，验收时由系统自动核验（全部通过后才进入 AI 语义评审）。判定对象逐类说明：\n",
    );
    if anchors.iter().any(|a| a.kind == AnchorKind::ContentRegex) {
        s.push_str(
            "- re: 锚点匹配的是你的**交付评论**文本（单行，不跨换行）：交付评论里必须包含一行命中该模式的文字。修文件、改代码都过不了它——只有评论里有命中行才算过；模式中 ` # ` 之后是编写注释，不参与匹配。\n",
        );
    }
    if anchors.iter().any(|a| a.kind.is_file_anchor()) {
        s.push_str(
            "- file: 锚点匹配的是**交付文件**的存在/内容（路径相对执行根）：确保文件真实在场且内容含目标；只在交付评论里声称「已写入」不算过。\n",
        );
    }
    if anchors.iter().any(|a| a.kind == AnchorKind::Exec) {
        s.push_str(
            "- exec: 锚点在锚点根目录执行命令，退出码 0 = 过（执行总闸关闭或环境缺工具时系统诚实跳过，不计失败）。\n",
        );
    }
    s.push_str(
        "交付自检：逐条核对上述锚点后再交付——自检对象必须与锚点对象一致（评论类查评论、文件类查文件、命令类实跑命令），不要拿文件内容冒充评论命中，也不要拿评论声明冒充文件内容。\n\
         [契约结束]\n\n",
    );
    Some(s)
}

/// 解析验收标准：`[CHECK]` 行 → 锚点，其余行（含无法解析的 `[CHECK]` 行）
/// → 语义项回落。非法正则同样回落语义项（诚实降级，不拒绝整段验收标准）。
/// 路径形态不安全的锚点行进入第三元组 `Vec<RejectedAnchor>`（同样回落语
///义项，供调用方落系统告警评论）。
pub fn parse_anchors(
    acceptance_criteria: &str,
) -> (Vec<AnchorCheck>, Vec<String>, Vec<RejectedAnchor>) {
    let mut anchors = Vec::new();
    let mut semantic = Vec::new();
    let mut rejected = Vec::new();
    for line in acceptance_criteria.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(ANCHOR_PREFIX) {
            match parse_anchor_line(rest.trim()) {
                Ok(Some(anchor)) => anchors.push(anchor),
                Ok(None) => semantic.push(line.to_string()),
                Err(reason) => {
                    semantic.push(line.to_string());
                    rejected.push(RejectedAnchor {
                        raw: trimmed.to_string(),
                        reason,
                    });
                }
            }
        } else if !trimmed.is_empty() {
            // 行内嵌 [CHECK] 升 rejected（混源 UAT 实证）：解析器只认行首
            // 标记，散文行内嵌 `[CHECK] re:…` 此前被静默吞成语义项——机械
            // 核验闸无声失效，语义评审放行假 PASS（真机：AC 手编把锚点并
            // 进散文行 → 锚点零解析 → 文件未落盘的单子照常 done）。与
            // join_project_review_ac 的【label】行首根修同族：行首是解析
            // 契约，含标记但未行首的行升 rejected 走既有告警评论通道
            // （诚实可见），不再无声。散文里提到 [CHECK] 字样的行也会
            // 告警——宁可多一句提醒，不可静默关门。
            if trimmed.contains(ANCHOR_PREFIX) {
                rejected.push(RejectedAnchor {
                    raw: trimmed.to_string(),
                    reason: "[CHECK] 标记未在行首（行内嵌不构成锚点），机械核验未生效——把该条挪为独立行（[CHECK] 顶格）即可启用".to_string(),
                });
            }
            semantic.push(line.to_string());
        }
    }
    (anchors, semantic, rejected)
}

/// 解析 `[CHECK]` 之后的剩余文本。
/// - `Ok(Some(anchor))` = 合法锚点；
/// - `Ok(None)` = 无法解析（回落语义项）；
/// - `Err(reason)` = 路径形态不安全（回落语义项 + 告警）。
fn parse_anchor_line(rest: &str) -> Result<Option<AnchorCheck>, String> {
    let raw = format!("{ANCHOR_PREFIX} {rest}");
    if rest.is_empty() {
        return Ok(None);
    }
    // 显式注释切分（行级单点）：引号外的 ` # ` 之后不参与任何臂的
    // 语义——file: 路径/谓词、re: 模式、exec: 命令（含黑名单校验）都只看
    // 前段。行尾注释因此不会把关键词/命令弄脏（`exec:npm test # 不用 curl`
    // 不再因注释里的黑名单词被误拒）；引号内的 ` # ` 是字面内容不切
    // （split_anchor_comment 文档）。raw 保留全行（回显/自指防御语义不变）。
    let (rest, explicit_comment) = split_anchor_comment(rest);
    if let Some(target) = rest.strip_prefix("file:") {
        // 目标路径到首个空白为止；谓词可含空格（正则/关键词）。
        let (target, predicate) = match target.find(char::is_whitespace) {
            Some(idx) => (&target[..idx], target[idx..].trim()),
            None => (target, ""),
        };
        if target.is_empty() {
            return Ok(None);
        }
        // 路径安全形态闸（解析期，FS 无关）：绝对路径 / 盘符 / UNC /
        // `..` 穿越 / 8.3 短名直接拒绝——不安全锚点不得成为重派理由，
        // 更不能诱导执行者向工作区外写文件来「满足锚点」。
        validate_anchor_path_shape(target)?;
        let (kind, pattern) = if predicate == "exists" {
            (AnchorKind::FileExists, None)
        } else if let Some(pattern) = predicate.strip_prefix("re:") {
            let pattern = strip_wrap_quotes(pattern.trim());
            if pattern.is_empty() || Regex::new(pattern).is_err() {
                return Ok(None); // 空模式 / 非法正则 → 语义项回落
            }
            warn_if_prose_pattern(pattern, explicit_comment, &raw);
            (AnchorKind::FileRegex, Some(pattern.to_string()))
        } else if let Some(keyword) = predicate.strip_prefix("contains:") {
            let keyword = strip_wrap_quotes(keyword.trim());
            if keyword.is_empty() {
                return Ok(None);
            }
            (AnchorKind::FileContains, Some(keyword.to_string()))
        } else {
            return Ok(None); // 未知谓词 → 语义项回落
        };
        return Ok(Some(AnchorCheck {
            raw,
            kind,
            target: target.to_string(),
            pattern,
        }));
    }
    if let Some(pattern) = rest.strip_prefix("re:") {
        let pattern = strip_wrap_quotes(pattern.trim());
        if pattern.is_empty() || Regex::new(pattern).is_err() {
            return Ok(None);
        }
        warn_if_prose_pattern(pattern, explicit_comment, &raw);
        return Ok(Some(AnchorCheck {
            raw,
            kind: AnchorKind::ContentRegex,
            target: String::new(),
            pattern: Some(pattern.to_string()),
        }));
    }
    if let Some(command) = rest.strip_prefix("exec:") {
        let command = command.trim();
        if command.is_empty() {
            return Ok(None);
        }
        // 危险命令黑名单（改动二配套）：验证锚点只允许只读/测试类
        // 命令；删除/网络外联/任意代码执行形态解析期即拒绝（与路径形态
        // 不安全同通道：回落语义项 + RejectedAnchor 告警）。
        validate_exec_anchor_command(command)?;
        return Ok(Some(AnchorCheck {
            raw,
            kind: AnchorKind::Exec,
            target: command.to_string(),
            pattern: None,
        }));
    }
    Ok(None)
}

/// exec: 锚点危险命令黑名单（token 级精确匹配——`npm` 含子串 `rm` 不误伤，
/// 词法边界由分词保证）。黑名单取「验证命令永远不需要」的破坏性形态：
/// 删除 / 移动 / 磁盘格式化 / 网络外联 / 远程任意代码 / 进程与系统控制。
/// 拒绝 = 锚点不生效（回落语义评审）+ 告警评论，验收不炸、执行者不被惩罚。
const EXEC_ANCHOR_BLOCKED_TOKENS: &[&str] = &[
    // 删除/破坏类
    "rm",
    "rmdir",
    "del",
    "erase",
    "rd",
    "remove-item",
    "ri",
    "unlink",
    "shred",
    "format",
    "mkfs",
    "dd",
    "diskpart",
    "clear-content",
    "truncate",
    // 移动/越目录写类
    "mv",
    "move",
    "robocopy",
    "xcopy",
    // 网络外联类
    "curl",
    "wget",
    "nc",
    "ncat",
    "netcat",
    "ssh",
    "scp",
    "sftp",
    "ftp",
    "telnet",
    "invoke-webrequest",
    "iwr",
    "invoke-restmethod",
    "irm",
    "certutil",
    "bitsadmin",
    // 任意代码执行/注入类
    "iex",
    "invoke-expression",
    // 进程/系统控制类
    "taskkill",
    "kill",
    "pkill",
    "stop-process",
    "stop-service",
    "shutdown",
    "reboot",
    "reg",
    "regedit",
    "bcdedit",
    "net",
    "sc",
];

/// exec: 锚点命令分词：按空白与 shell 结构符切开、去引号、小写化——token
/// 级精确匹配黑名单（子串不误伤：`npm`/`del.js`/`format.js` 均放行）。
/// `$`/引号同为切分界（BUG-20261213-007）：Linux 侧执行走 `sh -c`，
/// `rm$IFS-rf`/`r""m` 经展开/拼接还原成 `rm -rf`，而切分前是单个不命中
/// 黑名单的 token——切分后危险裸词暴露给黑名单；合法 grep 正则锚
/// （`grep foo$`）与带引号参数（`grep "a b"`）切分后不产生黑名单命中。
fn exec_command_tokens(command: &str) -> Vec<String> {
    command
        .split(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '|' | ';' | '&' | '(' | ')' | '<' | '>' | '`' | '$' | '"' | '\''
                )
        })
        .map(|t| {
            t.trim_matches(|c| c == '"' || c == '\'')
                .to_ascii_lowercase()
        })
        .filter(|t| !t.is_empty())
        .collect()
}

/// 危险命令形态闸（解析期，FS/平台无关）：命中黑名单 = `Err(reason)`
/// （调用方按 RejectedAnchor 通道处置）。环境变量前缀（`FOO=bar`）与
/// 相对路径形态首 token（`./scripts/run.sh`）不参与黑名单匹配；绝对路径
/// 形态 token 整体拒绝（BUG-20261211-027）——含路径 token 一律跳过会让
/// `/usr/bin/curl`、`C:\Windows\System32\cmd.exe` 整个绕过黑名单（网络
/// 外联/删除/任意代码全部失效），而锚点命令不经安全 8 层，此闸是唯一
/// 形态防线。四臂互补：切分臂 + sigil 删除臂（007/024/033：`$`/引号/
/// `^`/`\`）+ 引用/替换展开模拟臂（033 简单引用起步，035 扩全：命令替换
/// `$(…)`/反引号、算子型 `${x:-rm}`、特殊参数 `$*`/`$@`/`$!`）+ 顺序赋值
/// 解引用臂（035：`zzz=rm; ${zzz}` 使空展开模拟前提失效）。
pub fn validate_exec_anchor_command(command: &str) -> Result<(), String> {
    blocked_token_reason(command)?;
    // 拼接还原臂（BUG-20261213-007）：`$`/引号**删除**后的形态再过一遍闸
    // ——`r$m`（未设变量展开为空）/`r"m"`（引号剥离）在 sh 里拼成裸词
    // `rm`，切分臂只见 `r`/`m` 碎片看不见；删除臂对拼接还原形态兜底。
    // 合法命令删 `$`/引号后不产生黑名单词（`grep "foo bar"`→`grep foo bar`）。
    // `^`（BUG-20261218-024）：cmd.exe 转义符（Windows 主执行路径
    // `cmd /C` 下 `r^m` 实跑还原成 `rm`），且刻意**不进**切分界——切开
    // 会把 `r^m` 拆成 `r`/`m` 碎片反而藏住危险词；与 `$`/引号同走删除臂
    // （`grep ^foo` 删 `^` 后无黑名单词，合法行首锚正则不误伤；引号内
    // `^` 也删——cmd 引号内 `^` 本就字面，过度删除只会多拒走语义评审
    // 回落，安全方向）。
    // `\`（BUG-20261223-033）：sh 转义符（Linux `sh -c` 下 `r\m` 还原成
    // `rm`），与 `^` 同论证：不进切分界（切开藏字），只走删除臂；Windows
    // 反斜杠相对路径（`tools\run.bat`）删除后拼接串非黑名单词，不误伤。
    let stripped: String = command
        .chars()
        .filter(|c| !matches!(c, '$' | '"' | '\'' | '^' | '\\'))
        .collect();
    blocked_token_reason(&stripped)?;
    // 引用展开为空臂（BUG-20261223-033）：`$` sigil 删除对**前置引用拼接**
    // 无效——`${IFS}rm`/`$1rm` 删 `$` 后剩 `{IFS}rm`/`1rm` 碎片，而 sh 展开
    // 引用后命令词恰为裸词（`${IFS}`=默认分隔符经字段分裂消失、`${UNDEF}`/
    // `$1` 未设=空串）。模拟展开：删除引用/替换整段再过闸，裸词暴露；
    // `grep foo$`（`$` 后无引用体）保留原字符走切分臂不误伤。
    // 扩全（BUG-20261223-035）：033 只覆盖 `$名字`/`${名字}` 简单形态——
    // 命令替换 `$(…)`/反引号（不存在命令展开为空输出）、算子型 `${x:-rm}`
    // （缺省值字面零环境依赖）、特殊参数 `$*`/`$@`/`$!`（sh -c 无参上下文
    // 展开为空）同族全漏；strip_var_refs 一并收编。
    blocked_token_reason(&strip_var_refs(command))?;
    // 顺序赋值解引用臂（BUG-20261223-035）：`zzz=rm; ${zzz} -rf .`——
    // env-assignment token 跳过臂放行赋值段，而顺序赋值使「未设变量展开
    // 为空」的模拟前提失效（引用展开为赋值字面，任意命令词可静态不可判
    // 地还原）。赋值名与同命令引用同字即拒绝；`PATH=x:$PATH` 自引用从严
    // 同拦——误拒方向 = 回落语义项 + 告警，保守安全。
    if sequenced_assignment_feeds_reference(command) {
        return Err(
            "exec 锚点拒绝「变量赋值+引用」组合形态（顺序赋值使引用展开值不可静态判定，可还原任意命令词）：只允许无引用的赋值前缀".to_string(),
        );
    }
    // 花括号展开模拟臂（BUG-20261223-035）：`r{m,m}`/`r{m..n}` 在 bash-sh
    // 面实跑展开产出 `rm`——切分界无 `{`/`,`，删除臂/引用臂/赋值臂全不
    // 认。模拟展开产出全部组合形态逐个过闸；组合超界（16 形态）= 展开
    // 结果不可静态判定，直接拒绝（保守）。
    let mut brace_forms = Vec::new();
    if expand_all_braces(command, &mut brace_forms, 16) {
        return Err(
            "exec 锚点拒绝复杂花括号展开形态（展开组合超界，产物不可静态判定）".to_string(),
        );
    }
    for form in &brace_forms {
        blocked_token_reason(form)?;
    }
    Ok(())
}

/// 花括号展开模拟（BUG-20261223-035）：`r{m,m} -rf .` 在 bash-sh 面
/// （macOS /bin/sh=bash、git-bash）实跑花括号展开为 `rm rm`——`{`/`,`
/// 不在切分界、删除臂不删、引用臂不认，三臂+赋值臂全不见裸词；dash 面
/// 字面失败安全，闸按危险面更大的解释器模拟（误拒方向保守）。递归展开
/// 全部可展开组产出组合形态逐个过闸；组合超 cap = 结构性复杂形态直接
/// 拒绝。单元素 `{x}` 与数字区间不展开（与 bash 语义一致：`{x}` 字面、
/// 数字无法拼黑名单词）；字母区间 `{m..n}` 枚举（实跑产出 `rm`）。
fn expand_all_braces(form: &str, out: &mut Vec<String>, cap: usize) -> bool {
    match find_expandable_group(form) {
        BraceScan::Literal => {
            out.push(form.to_string());
            false
        }
        BraceScan::TooComplex => true,
        BraceScan::Alts { open, close, alts } => {
            let pre = &form[..open];
            let post = &form[close + 1..];
            for alt in &alts {
                let expanded = format!("{pre}{alt}{post}");
                if expand_all_braces(&expanded, out, cap) || out.len() > cap {
                    return true;
                }
            }
            false
        }
    }
}

enum BraceScan {
    Literal,
    TooComplex,
    Alts {
        open: usize,
        close: usize,
        alts: Vec<String>,
    },
}

/// 在 `form` 中找首个可展开花括号组（顶层含逗号，或单字符字母区间），
/// 返回组字节位置与原始备选列表。字面组（单元素/数字区间——与 bash
/// 展开语义一致）跳过继续找后面的组；未闭合 `{` = 真 shell 语法错误
/// 必败，Literal；区间枚举超界 = TooComplex。
fn find_expandable_group(form: &str) -> BraceScan {
    let mut scan_from = 0usize;
    while let Some(rel) = form[scan_from..].find('{') {
        let open = scan_from + rel;
        // 配对 `}`（深度扫描嵌套 `{`）。
        let mut depth = 0usize;
        let mut close = None;
        for (i, c) in form[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(open + i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(close) = close else {
            return BraceScan::Literal;
        };
        let segment = &form[open + 1..close];
        match brace_group_alts(segment) {
            SegmentAlts::Alts(alts) => return BraceScan::Alts { open, close, alts },
            SegmentAlts::TooComplex => return BraceScan::TooComplex,
            SegmentAlts::Literal => scan_from = close + 1,
        }
    }
    BraceScan::Literal
}

/// 段级备选集（区分于携带组位置的 [`BraceScan`]）：顶层逗号 ≥2 =
/// 逗号展开；单字符字母区间 `a..z` = 字符枚举（bash 实跑展开，可拼出
/// 黑名单词；数字区间不展开——数字无法拼词）；其余 = Literal。
/// 枚举 >16 = TooComplex。
enum SegmentAlts {
    Literal,
    TooComplex,
    Alts(Vec<String>),
}

fn brace_group_alts(segment: &str) -> SegmentAlts {
    // 顶层逗号切分（嵌套深度 >0 的逗号不切）。
    let mut alts: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut seg_depth = 0usize;
    for c in segment.chars() {
        match c {
            '{' => {
                seg_depth += 1;
                cur.push(c);
            }
            '}' => {
                seg_depth = seg_depth.saturating_sub(1);
                cur.push(c);
            }
            ',' if seg_depth == 0 => alts.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    alts.push(cur);
    if alts.len() >= 2 {
        return SegmentAlts::Alts(alts);
    }
    // 单字符字母区间 `X..Y`（bash 字符范围展开）。
    let mut parts = segment.split("..");
    if let (Some(a), Some(b), None) = (parts.next(), parts.next(), parts.next()) {
        let is_single_alpha =
            |s: &str| s.len() == 1 && s.chars().next().is_some_and(|c| c.is_ascii_alphabetic());
        if is_single_alpha(a) && is_single_alpha(b) {
            let (x, y) = (a.chars().next().unwrap(), b.chars().next().unwrap());
            let (lo, hi) = if x <= y { (x, y) } else { (y, x) };
            let span = (hi as u8 - lo as u8) as usize + 1;
            if span > 16 {
                return SegmentAlts::TooComplex;
            }
            let alts: Vec<String> = (lo..=hi).map(|c| c.to_string()).collect();
            return SegmentAlts::Alts(alts);
        }
    }
    SegmentAlts::Literal
}

/// 删除 sh 引用/替换整段（模拟「展开后命令词只剩字面残骸」的还原形态），
/// 返回还原形态。覆盖族（BUG-20261223-033 起步，035 扩全）：
/// - `$数字` = 位置参数只吃一位（多吃会把字面量藏进引用段——`$1rm` =
///   `$1` + 字面 `rm`，首版吃过头被回归锁当场打回）；
/// - `$名字`/`${名字}`：吃最大字母数字下划线段；
/// - `${算子…}`（`${x:-word}`/`${x#pat}`/`${x/a/b}`…）：展开结果可能是
///   缺省/替换字面（`x` 未设时 `${x:-rm}` 恰为 `rm`，零环境依赖）——保留
///   段内名字字符、丢弃算子标点，把缺省词暴露给黑名单；嵌套引用递归处理；
/// - `$(…)`：命令替换整段删除（不存在命令展开为空输出——`r$(x)m` 融合
///   还原 `rm`；段内独立危险词由切分臂在原串上照常拦截，两臂各管一面，
///   删除臂只收融合态）；`$((…))` 算术同吃（展开为数字，模拟为空只多
///   不多拒）；
/// - 反引号替换：同 `$(…)` 整段删除（未闭合删到串尾——真 shell 语法错误
///   必败，过度删除只往保守方向）；
/// - `$*`/`$@`/`$!`：特殊参数在 `sh -c` 无参/无后台上下文展开为空，整段
///   删除（`$?`/`$$`/`$#`/`$0` 展开为数字/壳名，融合词带前缀不成黑名单
///   裸词，保留原字符不过删）。
///
/// `$` 后无引用体（行尾正则锚 `foo$`）不删——保留原字符，由切分臂按 `$`
/// 分裂处理。
fn strip_var_refs(command: &str) -> String {
    let mut chars = command.chars().peekable();
    let mut out = String::new();
    while let Some(c) = chars.next() {
        if c == '`' {
            // 反引号命令替换：删到配对反引号（未闭合删到串尾——真 shell
            // 语法错误必败，过度删除只往保守方向）。
            for n in chars.by_ref() {
                if n == '`' {
                    break;
                }
            }
        } else if c == '$' {
            out.push_str(&scan_dollar_expr(&mut chars));
        } else {
            out.push(c);
        }
    }
    out
}

/// 单个 `$…` 表达式的还原贡献（前置：`$` 已被消费）。非引用形态（`foo$`
/// 行尾锚）原样保留 `$`；引用/替换段删除或保留字面残骸——见
/// [`strip_var_refs`] 族清单。嵌套 `${x:-${y:-rm}}`：算子扫描遇 `$` 消费
/// 后递归本函数，内层产出并入外层。
fn scan_dollar_expr(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> String {
    if chars.peek() == Some(&'(') {
        // 命令替换 `$(…)`：深度配对整段删除（`$((…))` 算术同吃——展开为
        // 数字，融合词不成黑名单裸词，模拟为空只多不多拒）。
        chars.next();
        let mut depth = 1usize;
        while depth > 0 {
            match chars.next() {
                Some('(') => depth += 1,
                Some(')') => depth -= 1,
                Some(_) => {}
                None => break,
            }
        }
        return String::new();
    }
    if matches!(chars.peek(), Some('*') | Some('@') | Some('!')) {
        // 特殊参数（$*/$@/$!）：`sh -c` 无参/无后台上下文展开为空。
        chars.next();
        return String::new();
    }
    let mut seen_brace = false;
    if chars.peek() == Some(&'{') {
        chars.next();
        seen_brace = true;
    }
    let mut ate = false;
    if let Some(&n) = chars.peek() {
        if !seen_brace && n.is_ascii_digit() {
            // 位置参数：只吃一位。
            chars.next();
            ate = true;
        } else if n.is_ascii_alphabetic() || n == '_' || (seen_brace && n.is_ascii_digit()) {
            while let Some(&n2) = chars.peek() {
                if n2.is_ascii_alphanumeric() || n2 == '_' {
                    chars.next();
                } else {
                    break;
                }
            }
            ate = true;
        }
    }
    if !seen_brace {
        // `$名字`/`$数字` = 段删除；非引用（`foo$`）= 原样保留 `$`。
        return if ate { String::new() } else { "$".to_string() };
    }
    if chars.peek() == Some(&'}') {
        // 简单 ${name}：闭括号随段删除。
        chars.next();
        return String::new();
    }
    // 算子型 ${…}：保留段内名字字符（缺省词/替换字面暴露给黑名单），丢弃
    // 算子标点与嵌套括号；内层 `$` 消费后递归。
    let mut inner = String::new();
    let mut brace_depth = 0usize;
    while let Some(n3) = chars.peek().copied() {
        if n3 == '}' && brace_depth == 0 {
            chars.next();
            break;
        }
        chars.next();
        match n3 {
            '{' => brace_depth += 1,
            '}' => brace_depth -= 1,
            '$' => inner.push_str(&scan_dollar_expr(chars)),
            _ if n3.is_ascii_alphanumeric() || n3 == '_' => inner.push(n3),
            _ => {}
        }
    }
    inner
}

/// 顺序赋值解引用判定（[`validate_exec_anchor_command`] 第四臂）：命令中
/// 存在合法标识符名的赋值 token（`name=value`），且同一命令文本里存在对
/// 该名字的 `$name`/`${name}` 引用 → true。无需解析分号序——同命令内
/// 赋值+引用即打破空展开模拟（sh 变量名区分大小写，原串比对不归一）。
fn sequenced_assignment_feeds_reference(command: &str) -> bool {
    let mut assigned: Vec<&str> = Vec::new();
    for tok in command.split(|c: char| {
        c.is_whitespace() || matches!(c, '|' | ';' | '&' | '(' | ')' | '<' | '>' | '`' | '$')
    }) {
        if let Some(eq) = tok.find('=') {
            let name = &tok[..eq];
            let ident = !name.is_empty()
                && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if ident {
                assigned.push(name);
            }
        }
    }
    assigned.iter().any(|name| reference_present(command, name))
}

/// 判定命令文本里是否存在对 `name` 的 `$name`/`${name}` 引用。裸形态按
/// 名字边界找（`$name` 后继非名字字符——`$zzz` 不误命中 `$zz`）；大括号
/// 形态独立搜索（`$name` 与 `${name}` 字面上不互含——`{` 隔断，漏搜
/// braced 会让 `zzz=rm; ${zzz}` 静默放行）。
fn reference_present(command: &str, name: &str) -> bool {
    if command.contains(&format!("${{{}}}", name)) {
        return true;
    }
    let bare = format!("${name}");
    let mut rest = command;
    while let Some(pos) = rest.find(&bare) {
        let after = rest[pos + bare.len()..].chars().next();
        if after.is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_')) {
            return true;
        }
        rest = &rest[pos + 1..];
    }
    false
}

/// 黑名单对表（BUG-20261226-016：词条本身或剥一枚 Windows 二进制后缀
/// `.exe`/`.com` 后命中即 Some(命中词)）。黑名单收裸命令词，Windows 落盘
/// 二进制带 `.exe`（System32 在 PATH，cmd 下 `curl.exe` 与 `curl` 实跑
/// 同效），不剥后缀则裸词臂与路径 basename 臂都漏（`curl.exe` 形态在
/// 015 前即逃逸）；脚本后缀（`.bat`/`.cmd`/`.ps1`/`.js`）不剥——文件名
/// 即身份（`del.bat` ≠ `del` 命令，`del.js` 豁免先例）；剥后缀方向的
/// 误拒 = 回落语义评审，保守安全（与花括号展开臂同论证）。
fn blacklist_hit_word(word: &str) -> Option<&str> {
    if EXEC_ANCHOR_BLOCKED_TOKENS.contains(&word) {
        return Some(word);
    }
    let stripped = word
        .strip_suffix(".exe")
        .or_else(|| word.strip_suffix(".com"))
        .unwrap_or(word);
    EXEC_ANCHOR_BLOCKED_TOKENS
        .contains(&stripped)
        .then_some(stripped)
}

/// 单形态黑名单校验（切分 + 路径臂），命中返回 Err 拒绝消息。
fn blocked_token_reason(command: &str) -> Result<(), String> {
    for tok in exec_command_tokens(command) {
        if tok.contains('=') {
            continue; // 环境变量赋值（`FOO=bar cmd`）
        }
        if absolute_path_token(&tok) {
            return Err(format!(
                "exec 锚点拒绝绝对路径命令「{tok}」：验证命令只允许 PATH 内命令名或工作区内相对脚本路径（绝对路径形态可整体绕过危险词黑名单）"
            ));
        }
        if tok.contains('/') || tok.contains('\\') {
            // 相对路径的脚本调用不按裸词匹配（del.js 不误伤），但 basename
            // 段仍须过黑名单（BUG-20261226-015，016 补 .exe/.com 后缀）：
            // exec 锚点主执行通道 cmd /C 会先展开 `%VAR%` 再执行——
            // `%systemroot%\system32\curl` 与字面绝对路径 `/usr/bin/curl`
            // 实跑同效，而绝对路径闸只拒字面形态，`%VAR%` 拼接段借本豁免
            // 臂整体跳过黑名单。basename 检查保住 `tools\run.bat`（basename
            // 非黑名单词）合法面。
            let base = tok.rsplit(['/', '\\']).next().unwrap_or("");
            if let Some(hit) = blacklist_hit_word(base) {
                return Err(format!(
                    "exec 锚点拒绝危险命令形态（路径段 basename 命中黑名单词「{hit}」，含 %VAR% 展开的路径前缀与字面绝对路径同效）：验证锚点只允许只读/测试类命令"
                ));
            }
            continue; // 相对路径的脚本调用不按裸词匹配（del.js 不误伤）
        }
        if let Some(hit) = blacklist_hit_word(&tok) {
            return Err(format!(
                "exec 锚点拒绝危险命令形态（命中黑名单词「{hit}」）：验证锚点只允许只读/测试类命令"
            ));
        }
    }
    Ok(())
}

/// 绝对路径形态 token（[`validate_exec_anchor_command`] 的拒绝臂）：
/// - 多段 Unix 绝对路径（`/usr/bin/curl`）——单段 `/c` 视作 Windows
///   switch（`findstr /C:"…"` 高频合法形态）放行，宁漏罕见单段形态；
/// - `~/` home 展开（执行语义越出锚点根，不受交付物约束）；
/// - UNC（`\\host\share`）/ Windows 根相对（`\foo`）/ 盘符（`C:\…`）。
fn absolute_path_token(tok: &str) -> bool {
    let b = tok.as_bytes();
    (tok.starts_with('/') && tok[1..].contains('/'))
        || tok.starts_with("~/")
        || tok.starts_with("\\\\")
        || tok.starts_with('\\')
        || (b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic())
}

/// 决策链三态分流：锚点执行前先验根有效性。主根与 fallback 根**都不
/// 可达**（canonicalize 失败）= 基础设施故障（`Err`），调用方必须转人工 +
/// WARN，**不得**照常执行锚点（那会产出逐锚点 FAIL → 触发重派——机器上
/// 没人能修好「根不存在」，重派循环烧预算还惩罚不到任何人）；至少一根可
/// 达、或锚点组全部与 FS 无关（`re:` 交付文本锚点 / 空组）= `Ok()`，
/// 照常执行。根可达但文件未命中 = 真 FAIL（质量面），不在此判定内。
///
/// 注意与拓扑谓词 [`has_file_anchor`] 的分工：本函数判定「**评审机器**上
/// 锚点执行是否需要可达根」——exec: 锚点执行 cwd = 锚点根，需要根可达，
/// 故计入（`!ContentRegex` 口径在此正确）；拓扑谓词判定「**派发**能否去
/// 远端」——exec 走 worker 自证 + master 重放，跨节点安全，不计入。两套
/// 口径不同是刻意的，勿互相「统一」（E2E-1 实证：拓扑口径
/// 误纳 exec → 派发全体停车）。
pub fn validate_anchor_roots(
    anchors: &[AnchorCheck],
    workspace_root: &Path,
    project_root: Option<&Path>,
) -> Result<(), String> {
    let fs_needed = anchors
        .iter()
        .any(|a| !matches!(a.kind, AnchorKind::ContentRegex));
    if !fs_needed {
        return Ok(());
    }
    match workspace_root.canonicalize() {
        Ok(_) => Ok(()),
        Err(ws_err) => match project_root {
            Some(dir) => match dir.canonicalize() {
                Ok(_) => Ok(()),
                Err(proj_err) => Err(format!(
                    "锚点主根与项目目录均不可达：workspace（{ws_err}）；project（{proj_err}）"
                )),
            },
            None => Err(format!(
                "锚点主根不可达且无项目目录 fallback：workspace（{ws_err}）"
            )),
        },
    }
}

/// 执行锚点组：文件类只读 `std::fs`，正则走 regex crate（线性时间，无
/// ReDoS 面）。全部判定保守——任何执行层意外（路径不安全 / 读取失败 /
/// 超限）都算未通过并带诚实明细，不静默放行。
pub fn run_anchors(
    anchors: &[AnchorCheck],
    workspace_root: &Path,
    delivery_text: &str,
) -> Vec<AnchorResult> {
    run_anchors_dual(anchors, workspace_root, None, delivery_text)
}

/// 双根版 [`run_anchors`]：`project_root` 在场（issue 挂了看板项目且项目
/// 目录已分配）时，文件类锚点在主根未命中后再核项目目录——档案管线合并
/// 产物落在项目目录、非档案管线首跑件落在主 workspace 根，双根 OR 兼容
/// 两种交付形态（锚点全败事故根修；见模块文档）。`project_root`
/// 传 `None` 时与 [`run_anchors`] 行为一致。exec: 锚点按
/// [`ExecAnchorPolicy::Disabled`] 处理（跳过注记被丢弃）——需要消费跳过
/// 注记的调用方走 [`run_anchors_dual_ext`]。
pub fn run_anchors_dual(
    anchors: &[AnchorCheck],
    workspace_root: &Path,
    project_root: Option<&Path>,
    delivery_text: &str,
) -> Vec<AnchorResult> {
    run_anchors_dual_ext(
        anchors,
        workspace_root,
        project_root,
        delivery_text,
        &ExecAnchorPolicy::Disabled,
    )
    .0
}

/// 双根 + exec 策略版 [`run_anchors_dual`]：返回 `(结果组, 跳过注记)`。
/// 关闭策略下的 exec 锚点**不进结果组**（做 PASS 会假放行、做 FAIL 会触发
/// 重派——跳过是第三态），只进跳过注记，由调用方落提示/评论。
pub fn run_anchors_dual_ext(
    anchors: &[AnchorCheck],
    workspace_root: &Path,
    project_root: Option<&Path>,
    delivery_text: &str,
    exec_policy: &ExecAnchorPolicy,
) -> (Vec<AnchorResult>, Vec<String>) {
    let mut results = Vec::new();
    let mut skipped = Vec::new();
    for anchor in anchors {
        if matches!(anchor.kind, AnchorKind::Exec) {
            let ExecAnchorPolicy::Enabled { timeout_secs } = exec_policy else {
                skipped.push(format!(
                    "⏭ exec 锚点未执行（board.review.exec_anchors_enabled 未开启）：{}",
                    anchor.raw
                ));
                continue;
            };
            // exec 的执行根：项目目录在场优先（档案管线合并产物的主落点），
            // 否则 workspace 根。cwd 语义与文件锚点的项目目录优先 fallback
            // 同构（改动四核实结论：项目目录在场优先已是现状，测试钉住）。
            // code/ 目录树形改造（2026-12-03 计划 #4）：构建/测试命令的
            // 自然 cwd = 代码根——锚点根下 `code/` 在场优先，缺席回落锚点
            // 根（旧平铺项目无损）。file 锚点不受影响（仍按锚点根仓库根
            // 相对视图解析，双根核验机制不动）。
            let anchor_root = project_root.unwrap_or(workspace_root);
            let exec_cwd = {
                let code = anchor_root.join("code");
                if code.is_dir() {
                    code
                } else {
                    anchor_root.to_path_buf()
                }
            };
            match run_exec_anchor(anchor, &exec_cwd, *timeout_secs) {
                ExecAnchorOutcome::Ran(passed, detail) => results.push(AnchorResult {
                    anchor: anchor.clone(),
                    passed,
                    detail,
                }),
                // EnvSkip（工具缺失）与 EnvMismatch（清单缺失/执行根错位）
                // 同走诚实跳过通道：不进结果组（无 FAIL 重派冤案）、不计
                // 失败、不进失败签名集，注记文案区分归因。
                ExecAnchorOutcome::EnvSkip(note) | ExecAnchorOutcome::EnvMismatch(note) => {
                    skipped.push(note)
                }
            }
            continue;
        }
        let (passed, detail) = run_one(anchor, workspace_root, project_root, delivery_text);
        results.push(AnchorResult {
            anchor: anchor.clone(),
            passed,
            detail,
        });
    }
    (results, skipped)
}

/// exec: 锚点单条执行结局。
enum ExecAnchorOutcome {
    /// 实跑完成：(通过, 明细)。
    Ran(bool, String),
    /// 环境依赖缺失——诚实跳过（不计失败、不进失败签名集），注记进跳过
    /// 通道（调用方落提示/评论）。
    EnvSkip(String),
    /// 环境型失败——命令启动成功但执行根缺该工具的项目清单（特征表命中，
    /// [`env_mismatch_signature`]）：失败发生在评估交付物之前 = 执行根错位
    /// （评审根没摆对），非 worker 交付质量问题。同 [`ExecAnchorOutcome::EnvSkip`]
    /// 通道处理（不计失败、不进失败签名集、不回灌 worker 当质量问题），
    /// 注记文案区分归因并指路（NB-52 三连链实证：worker 在项目目录跑通
    /// 36 tests，评审锚点在主 workspace 根跑 `could not find Cargo.toml`
    /// 三连假 FAIL 烧熔断）。
    EnvMismatch(String),
}

/// 环境型失败特征表（窄表纪律）：只收「项目清单缺失」类输出特征——命令
/// 在没有该工具项目清单（Cargo.toml / package.json / Makefile）的执行根
/// 上启动即败，交付物根本没被评估。宽泛特征（no such file 类）会把真
/// 交付缺陷（测试文件缺失）也豁免掉，宁漏勿滥：漏网 = 回落 FAIL 链，
/// 保守方向无害；误豁免 = 真 FAIL 被静默吞掉，方向危险。
const ENV_MISMATCH_SIGNATURES: &[&str] = &[
    // cargo：新版带反引号 `could not find `Cargo.toml` in directory ...`，
    // 旧版无反引号 `could not find Cargo.toml in ...`（lowercase 后两形态）。
    "could not find `cargo.toml`",
    "could not find cargo.toml",
    // npm：`npm error Could not read package.json: ...`
    "could not read package.json",
    // yarn：`error Couldn't find a package.json file ...`
    "couldn't find a package.json",
    // make：`make: *** No targets specified and no makefile found.  Stop.`
    "no makefile found",
];

/// 环境型失败分类器（纯函数，[`ENV_MISMATCH_SIGNATURES`] 单点消费）：
/// stdout/stderr 合流小写文本中找首条命中特征。
fn env_mismatch_signature(combined_lower: &str) -> Option<&'static str> {
    ENV_MISMATCH_SIGNATURES
        .iter()
        .find(|s| combined_lower.contains(*s))
        .copied()
}

/// exec: 锚点单条执行（std::process，nemesis-board 无 tokio 依赖）：先跑
/// 环境依赖探针（缺工具 = [`ExecAnchorOutcome::EnvSkip`] 诚实跳过），再实
/// 跑命令——退出码 0 = 过；启动失败 / 超时 / 非 0 退出 = 不过，明细带诚实
/// 原因与输出尾部。
fn run_exec_anchor(anchor: &AnchorCheck, root: &Path, timeout_secs: u64) -> ExecAnchorOutcome {
    let command = anchor.target.trim();
    if command.is_empty() {
        return ExecAnchorOutcome::Ran(false, "exec 锚点命令为空".to_string());
    }
    if !root.is_dir() {
        return ExecAnchorOutcome::Ran(
            false,
            format!("exec 锚点执行根不存在（{}）", root.display()),
        );
    }
    // 环境依赖探针（master 侧执行环境保障；仓库纪律「二进制在场 ≠
    // 可用，用前实跑 trivial 探针」）：实跑前先以 where/command -v 实探
    // 首 token 工具是否在场——缺失 = EnvSkip 不计失败（master 缺环境不得
    // 变成 FAIL 冤枉重派，同型冤案）。shell 内建（cd/echo/set…解释器
    // 在场即成立）与路径形态首 token（相对脚本缺失属交付缺陷，走真 FAIL）
    // 不探。
    if let Some(tool) = probe_target_token(command)
        && !probe_tool_present(&tool, root)
    {
        return ExecAnchorOutcome::EnvSkip(format!(
            "⏭ exec 锚点环境依赖缺失（{tool} 不在本机 PATH），诚实跳过（不计失败、不进失败签名集；请在评审端预装该工具链）：{}",
            anchor.raw
        ));
    }
    let mut cmd = if cfg!(windows) {
        // raw_arg/creation_flags 同源于 CommandExt（Windows）。
        #[cfg(windows)]
        use std::os::windows::process::CommandExt;
        let mut c = std::process::Command::new("cmd");
        c.arg("/C");
        // raw_arg：命令串**原样**进命令行（与 cc_hooks.rs 同型修复）。
        // 默认 argv 转义把内嵌引号变 `\"`（MSVCRT 规则），cmd 不认 `\"
        // `——`findstr /C:"..."` 形态的验证命令被打挂（退出码 1 假 FAIL，
        // 实证：文件在场且内容精确仍三连失败）。raw_arg 让 cmd 按
        // 原生语法解析，与真 shell 收到的一致。
        #[cfg(windows)]
        c.raw_arg(command);
        #[cfg(not(windows))]
        c.arg(command);
        c
    } else {
        let mut c = std::process::Command::new("sh");
        c.arg("-c").arg(command);
        c
    };
    cmd.current_dir(root)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // env 凭据剥离（BUG-20261117-048，家族闸纪律：新 spawn 点必须显式接闸，
    // 覆盖率靠家族清点）：锚点命令是 planner LLM 产物，黑名单拦删/网络/
    // 破坏类但不拦 `%VAR%` 展开——`exec:echo %NEMESISBOT_VAULT_PASSPHRASE%`
    // 过黑名单（echo 是 shell 内建），凭据经 stdout「输出尾部」进评审评论
    // 外泄。剥离后 %VAR% 展开拿不到敏感值，外泄链在源头掐断。
    let _stripped = nemesis_utils::env_sanitize::sanitize_command(&mut cmd);
    #[cfg(windows)]
    {
        // 后台网关进程不弹控制台窗口（CREATE_NO_WINDOW，仓库纪律）。
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    // 树杀前提：Unix 侧进程组（BUG-20261220-016 同族；对齐 shell.rs
    // kill_child_tree 配套——`kill -9 -- -pid` 按进程组定向，子进程须是组长）。
    // process_group 是 std::os::unix::process::CommandExt 的 trait 方法，
    // 须 cfg(unix) 内导入才可见（Windows 臂 871-877 同型）；漏导入 =
    // Linux face E0599 假绿 Windows（BUG-20261225-009，原提交误编 010 已改号）。
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return ExecAnchorOutcome::Ran(false, format!("exec 锚点进程启动失败：{e}"));
        }
    };
    // 管道读取放独立线程（避免孙进程继承句柄导致 exit 后 read 阻塞死锁），
    // 主线程 try_wait 轮询到超时上限。
    let out_rx = spawn_pipe_reader(child.stdout.take().map(|p| Box::new(p) as PipeReader));
    let err_rx = spawn_pipe_reader(child.stderr.take().map(|p| Box::new(p) as PipeReader));
    // 上界钳制：config 的 exec_anchor_timeout_secs 是无界 u64，
    // `Instant + Duration` 溢出按 std 契约 panic——clamp 只防荒谬值，
    // 正常配置（≤1 天）逐字节不变。
    let timeout_secs = timeout_secs.clamp(1, 86_400);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout_secs);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    // 树杀先行（BUG-20261220-016 同族；shell.rs kill_child_tree
                    // 同款语义）：exec 锚点是 planner 产物的验证命令
                    // （cargo test / npm test 类），经 cmd /C / sh -c 包装，
                    // rustc/node 等真实工作进程是孙进程——只杀直接子进程留下
                    // 孤儿工作树（持 target/ 文件锁 → 后续锚点撞 sharing
                    // violation；孤儿测试进程继续烧 CPU）。
                    kill_process_tree_best_effort(Some(child.id()));
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(e) => {
                let _ = child.kill();
                return ExecAnchorOutcome::Ran(false, format!("exec 锚点执行失败：{e}"));
            }
        }
    };
    let Some(status) = status else {
        return ExecAnchorOutcome::Ran(
            false,
            format!("exec 锚点执行超时（>{timeout_secs}s），进程已终止"),
        );
    };
    // 收输出尾部（2s 宽限；孙进程占住管道时诚实放弃，不阻塞评审）。
    let out = out_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .unwrap_or_default();
    let err = err_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .unwrap_or_default();
    let mut detail = if status.success() {
        "命令退出码 0".to_string()
    } else {
        format!(
            "命令退出码 {}",
            status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "被信号终止".to_string())
        )
    };
    let tail = truncate_tail(&out, &err);
    if !tail.is_empty() {
        detail.push_str(&format!("\n输出尾部：\n{tail}"));
    }
    if !status.success() {
        // 环境型失败识别（NB-52 三连链修复③）：工具在场、命令启动成功，
        // 但输出命中「项目清单缺失」特征 = 执行根错位（评审根没摆对），
        // 失败发生在评估交付物之前——归 EnvMismatch 同 EnvSkip 通道
        // （不计失败、不进失败签名集、不回灌 worker 当质量问题），注记
        // 明示归因并指路。
        let combined_lower = format!("{out}\n{err}").to_lowercase();
        if let Some(sig) = env_mismatch_signature(&combined_lower) {
            return ExecAnchorOutcome::EnvMismatch(format!(
                "⏭ exec 锚点环境不匹配（非交付质量问题）：命令启动成功但执行根缺该工具的项目清单（输出特征「{sig}」）——项目类验证命令需在项目根执行；请确认单据已挂项目（issue.update project_id）或修正执行根后重评：{}",
                anchor.raw
            ));
        }
    }
    ExecAnchorOutcome::Ran(status.success(), detail)
}

/// 环境探针目标 token 提取：首 token 为裸词（非 env 赋值 / 非路径形态）且
/// 不是 shell 内建（内建随解释器在场成立）时返回，供 [`probe_tool_present`]。
fn probe_target_token(command: &str) -> Option<String> {
    let tok = exec_command_tokens(command).into_iter().next()?;
    if tok.contains('=') || tok.contains('/') || tok.contains('\\') {
        return None;
    }
    const SHELL_BUILTINS: &[&str] = &[
        "cd", "echo", "set", "exit", "if", "for", "while", "dir", "type", "call", "rem", "goto",
        "shift", "ver", "cls",
    ];
    if SHELL_BUILTINS.contains(&tok.as_str()) {
        return None;
    }
    Some(tok)
}

/// 工具在场探针（trivial 实跑）：Windows `where <tool>` / Unix
/// `command -v <tool>`，退出码 0 = 在场。10s 探针超时（工具解析毫秒级，
/// 慢盘/杀软扫描兜底）；探针自身起不来 = 视为不在场（保守跳过）。
fn probe_tool_present(tool: &str, root: &Path) -> bool {
    let mut cmd = if cfg!(windows) {
        let mut c = std::process::Command::new("cmd");
        c.arg("/C").arg(format!("where {tool}"));
        c
    } else {
        let mut c = std::process::Command::new("sh");
        c.arg("-c")
            .arg(format!("command -v {tool} >/dev/null 2>&1"));
        c
    };
    cmd.current_dir(root)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // env 凭据剥离（BUG-20261117-048，同 run_exec_anchor）：探针 tool token
    // 同为 LLM 命令派生，`where %VAR%` 形态 cmd 会先展开再查——探针不该看
    // 凭据命名空间。
    let _stripped = nemesis_utils::env_sanitize::sanitize_command(&mut cmd);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let Ok(mut child) = cmd.spawn() else {
        return false;
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return st.success(),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(_) => return false,
        }
    }
}

type PipeReader = Box<dyn std::io::Read + Send>;

/// 单管道捕获上限：孙进程占住管道时读者线程照常退出（不再无限阻塞），
/// 且缓冲有界——曾是无界 `read_to_string`，孙进程每写一行都追加进永不
/// 被消费的 String。锚点只消费尾部，尾部保留语义不变。
const PIPE_CAPTURE_CAP_BYTES: usize = 1 << 20;

/// 管道→字符串读取线程（exit 后由 [`run_exec_anchor`] 带超时回收）。
/// 有界读循环：累计超 [`PIPE_CAPTURE_CAP_BYTES`] 丢头保尾——孙进程占住
/// 管道时曾是无界 `read_to_string`，每写一行都追加进永不消费的 String
/// （缓冲无界增长面已封；安静孙进程仍可让线程阻塞在 read 上，
/// 但内存有界，主线程 2s 宽限后照常放弃）。锚点只消费尾部，语义不变。
fn spawn_pipe_reader(pipe: Option<PipeReader>) -> std::sync::mpsc::Receiver<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf: std::collections::VecDeque<u8> = std::collections::VecDeque::new();
        if let Some(mut p) = pipe {
            use std::io::Read;
            let mut chunk = [0u8; 8192];
            loop {
                match p.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.extend(&chunk[..n]);
                        if buf.len() > PIPE_CAPTURE_CAP_BYTES {
                            let drop = buf.len() - PIPE_CAPTURE_CAP_BYTES;
                            buf.drain(..drop);
                        }
                    }
                    Err(_) => break,
                }
            }
        }
        let text = String::from_utf8_lossy(buf.make_contiguous()).to_string();
        let _ = tx.send(text);
    });
    rx
}

/// stdout+stderr 合并取尾（[`EXEC_OUTPUT_TAIL_CHARS`] 字符；二进制输出
/// lossy 容忍）。
fn truncate_tail(stdout: &str, stderr: &str) -> String {
    let mut combined = String::new();
    if !stdout.trim().is_empty() {
        combined.push_str(stdout);
    }
    if !stderr.trim().is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str("[stderr] ");
        combined.push_str(stderr);
    }
    let total = combined.chars().count();
    if total <= EXEC_OUTPUT_TAIL_CHARS {
        return combined.trim_end().to_string();
    }
    let skipped = total - EXEC_OUTPUT_TAIL_CHARS;
    format!(
        "…（前 {skipped} 字符截断）{}",
        combined.chars().skip(skipped).collect::<String>()
    )
    .trim_end()
    .to_string()
}

/// 自指剥离的归一化探针（只用于检测，不改写参与匹配的原文）：去空白与
/// markdown 强调字符——回显变体（多空格/加粗/反引号/列表符前的 `-` 不在
/// 词表，靠核心串 contains 语义吸收）归一后与锚点行核心归一形态一致；
/// 正则元字符（`*` 等）双侧同删，比较一致性不受影响。
fn normalize_echo_probe(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '*' | '`' | '_' | '~'))
        .collect()
}

/// 锚点行回显判据核心：raw 全行去 ` # 注释` 尾（split_anchor_comment 同源
/// 切分）——复述验收标准时丢注释尾是最自然回显变体，判据必须不含注释尾。
/// raw 恒以 [`ANCHOR_PREFIX`] 开头（parse_anchor_line 构造保证）。
fn anchor_echo_core(anchor: &AnchorCheck) -> String {
    let rest = anchor
        .raw
        .strip_prefix(ANCHOR_PREFIX)
        .unwrap_or(anchor.raw.as_str());
    let (core_rest, _) = split_anchor_comment(rest.trim_start());
    format!("{}{}", ANCHOR_PREFIX, core_rest.trim_end())
}

/// 自指剥离：交付文本中「归一化后包含锚点行核心」的行整行剥除。
/// split_inclusive 保留原文结构——非命中行逐字节保留（含行尾换行），
/// 参与匹配的正则语义不受剥离动作本身扰动。
fn strip_anchor_echo_lines(delivery_text: &str, anchor: &AnchorCheck) -> String {
    let core = normalize_echo_probe(&anchor_echo_core(anchor));
    let mut out = String::with_capacity(delivery_text.len());
    for line in delivery_text.split_inclusive('\n') {
        if normalize_echo_probe(line).contains(&core) {
            continue;
        }
        out.push_str(line);
    }
    out
}

/// 文件类锚点的归一化判定根链（见模块文档「归一化根链」节）：根序
/// `[执行根, 项目目录, 工作区]`，`code/` 缺席时执行根回落项目目录
/// （链中不重复出现），无项目归属时只剩工作区根（旧单根行为）。
fn anchor_root_chain(
    workspace_root: &Path,
    project_root: Option<&Path>,
) -> Vec<(&'static str, PathBuf)> {
    let mut chain: Vec<(&'static str, PathBuf)> = Vec::new();
    if let Some(dir) = project_root {
        let code = dir.join("code");
        if code.is_dir() {
            chain.push(("执行根", code));
        }
        chain.push(("项目目录", dir.to_path_buf()));
    }
    chain.push(("工作区", workspace_root.to_path_buf()));
    chain
}

/// 命中根的明细后缀（审计可见性）：执行根命中带「执行根归一」标记
/// （判据坐标系与 worker 落盘坐标系在归一链下对齐的实证，全链路可
/// grep）；项目目录命中保持旧标注；工作区命中无后缀（与旧单根行为
/// 逐字节一致，存量测试与既有评论格式零扰动）。
fn root_label_suffix(label: &str) -> String {
    match label {
        "执行根" => "，执行根归一".to_string(),
        "工作区" => String::new(),
        other => format!("，{other}"),
    }
}

/// §3.6 卫生闸（刀4b，2026-12-08）：文件类锚点命中明细的契约一致性
/// WARN 注记——只加可见性，不改 PASS/FAIL。计划 §3.6 原案「违约独命中
/// → 判据机械改写 + 重派一次带契约提醒」经裁剪否决（诚实边界，见模块
/// 文档）：项目目录命中可以是档案管线合并产物（`merge_changeset` 唯一
/// 落点，web-FPS NB-22 双根核验即为此存在）、工作区命中可以是首跑件
/// 直写合法形态——锚点无法区分写入者，注记是机械可见性的上限。
///
/// 两形态：
/// - **契约外副本**（执行根命中 + 低优先根同名副本在场）：不冤枉
///   守约者，也不静默放过违例副本（版本漂移风险注记；副本探测按
///   存在性不按谓词——旧版本副本同样是漂移风险）。
/// - **契约外落点**（树形契约在场但命中落点非执行根）：带契约提醒
///   与不可分性声明，不作失败判定。
///
/// 契约缺席（链首非执行根 = 平铺项目）两形态都不注记（旧行为零扰动）。
fn anchor_hygiene_note(chain: &[(&'static str, PathBuf)], hit_label: &str, target: &str) -> String {
    let contract_present = chain.first().is_some_and(|(l, _)| *l == "执行根");
    if hit_label == "执行根" {
        let copies: Vec<&str> = chain
            .iter()
            .filter(|(label, _)| *label != "执行根")
            .filter(|(_, root)| resolve_anchor_path(root, target).is_ok())
            .map(|(label, _)| *label)
            .collect();
        if copies.is_empty() {
            String::new()
        } else {
            format!(
                "；⚠ 契约外副本在场（{}）——树形契约落点应为 code/ 下方，存在版本漂移风险",
                copies.join("、")
            )
        }
    } else if contract_present {
        "；⚠ 契约外落点命中（树形契约在场，交付应落 code/ 执行根下方；本命中或为档案管线合并产物或首跑件直写，机械不可分，不作失败判定）".to_string()
    } else {
        String::new()
    }
}

fn run_one(
    anchor: &AnchorCheck,
    workspace_root: &Path,
    project_root: Option<&Path>,
    delivery_text: &str,
) -> (bool, String) {
    match &anchor.kind {
        AnchorKind::ContentRegex => {
            let Some(pattern) = &anchor.pattern else {
                return (false, "锚点缺少正则模式".to_string());
            };
            match Regex::new(pattern) {
                Ok(re) => {
                    // 自指防御（UAT ③ 实证；BUG-20261114-045 扩面）：交付
                    // 文本引用锚点行本身（重派 prompt 回显、复述验收标准的
                    // 汇报）不构成满足锚点的证据——剥离引文行后再匹配，否
                    // 则 re: 锚点在引文里自命中 → 假 PASS → 自动收货。
                    // 判据 = 归一化行包含归一化锚点行核心：旧实现逐字
                    // replace 只打得中逐字原文，近逐字回显族（去 ` # 注释`
                    // 尾复述、内部多空格、markdown 强调、行首列表符、行内
                    // 嵌引文）全部绕过——去注释尾复述是最自然变体（红侧
                    // 实证）。归一化只去空白与 markdown 强调字符（* ` _ ~，
                    // 正则元字符双侧同删、比较一致性不受影响），普通汇报
                    // 正文（无锚点结构）不含 `[CHECK]re:<pattern>` 核心串
                    // 不受影响；整行剥除偏保守方向（误剥 = 诚实 FAIL 走
                    // 重派/人工，非假 PASS）。
                    // 残余边界（诚实声明）：全角字符改写（[ＣＨＥＣＫ] 等）
                    // 刻意对抗形态不在本防御射程——该类属主动规避而非回显
                    // 变体，由强制自检取证臂（「不得引用任务卡原文来满足
                    // 锚点」）+ 语义二审兜底（真机实录：二审识破）。
                    let cleaned = strip_anchor_echo_lines(delivery_text, anchor);
                    if re.is_match(&cleaned) {
                        (true, format!("交付文本命中 /{pattern}/"))
                    } else {
                        // R3 反馈分流（NB-6，2026-12-02）：re: 判定对象 =
                        // 交付评论文本，FAIL 反馈恒为可执行指引（worker
                        // 第 2 轮即知怎么补——把验收行补进交付评论）。编写
                        // 面诊断（疑似描述混入）不进 worker 文本，改投审计
                        // 面（[`authoring_note`]）。
                        (
                            false,
                            format!(
                                "交付文本未命中 /{pattern}/。你的交付评论必须包含一行匹配 /{pattern}/ 的文字——请把该验收行补进交付评论后重新交付"
                            ),
                        )
                    }
                }
                Err(e) => (false, format!("正则编译失败（{e}）")),
            }
        }
        AnchorKind::FileExists => {
            // 归一化根链判定（三根 OR，按根序首个命中即过）：执行根
            // （code/ 契约坐标）→ 项目目录（档案管线合并产物）→ 工作区
            // （首跑件直写）。全链缺席 = 失败，明细取链首根侧错误（单一
            // 失败归因，不拼接逐根探测噪声）。
            let chain = anchor_root_chain(workspace_root, project_root);
            let mut first_err: Option<String> = None;
            for (label, root) in &chain {
                match resolve_anchor_path(root, &anchor.target) {
                    // resolve 内部 canonicalize 成功 = 存在。
                    Ok(path) => {
                        let mut detail =
                            format!("文件存在（{}{}）", path.display(), root_label_suffix(label));
                        detail.push_str(&anchor_hygiene_note(&chain, label, &anchor.target));
                        return (true, detail);
                    }
                    Err(e) => {
                        if first_err.is_none() {
                            first_err = Some(e);
                        }
                    }
                }
            }
            (
                false,
                first_err.unwrap_or_else(|| "无可用判定根（链为空）".to_string()),
            )
        }
        AnchorKind::FileRegex | AnchorKind::FileContains => {
            // 文件内容类：同一归一化根链逐根判定（resolve 安全闸 → 限量
            // 读 → 谓词），首个满足谓词的根即过；谓词未命中的根不短路
            // （旧版本文件不拖累新版本根——内容类多根 OR 保持）。全链失败
            // 明细取链首根侧。
            let chain = anchor_root_chain(workspace_root, project_root);
            let mut first: Option<(bool, String)> = None;
            for (label, root) in &chain {
                let r = read_and_match(anchor, root);
                if r.0 {
                    let mut detail = format!("{}{}", r.1, root_label_suffix(label));
                    detail.push_str(&anchor_hygiene_note(&chain, label, &anchor.target));
                    return (true, detail);
                }
                if first.is_none() {
                    first = Some(r);
                }
            }
            first.unwrap_or((false, "无可用判定根（链为空）".to_string()))
        }
        // exec 锚点由 [`run_anchors_dual_ext`] 统一分派（策略闸 + 执行根
        // 选择在那里），不经本函数。
        AnchorKind::Exec => unreachable!("exec 锚点由 run_anchors_dual_ext 分派"),
    }
}

/// 文件内容类锚点的单根判定（resolve 安全闸 → 限量读 → 谓词）。
/// 返回 `(通过, 明细)`——失败明细如实携带失败环节（主根失败时原样上抛）。
fn read_and_match(anchor: &AnchorCheck, root: &Path) -> (bool, String) {
    let path = match resolve_anchor_path(root, &anchor.target) {
        Ok(p) => p,
        Err(e) => return (false, e),
    };
    let content = match read_limited(&path) {
        Ok(c) => c,
        Err(e) => return (false, e),
    };
    match &anchor.kind {
        AnchorKind::FileRegex => {
            let Some(pattern) = &anchor.pattern else {
                return (false, "锚点缺少正则模式".to_string());
            };
            match Regex::new(pattern) {
                Ok(re) => {
                    if re.is_match(&content) {
                        (true, format!("文件命中 /{pattern}/"))
                    } else {
                        // R3 反馈分流：编写诊断（疑似描述混入）不进
                        // worker 文本（改投审计面 [`authoring_note`]）；
                        // 文件锚点对象明确，FAIL 反馈保持纯事实形态。
                        (false, format!("文件未命中 /{pattern}/"))
                    }
                }
                Err(e) => (false, format!("正则编译失败（{e}）")),
            }
        }
        AnchorKind::FileContains => {
            let Some(keyword) = &anchor.pattern else {
                return (false, "锚点缺少关键词".to_string());
            };
            if content.contains(keyword.as_str()) {
                (true, format!("文件包含「{keyword}」"))
            } else {
                (false, format!("文件不包含「{keyword}」"))
            }
        }
        _ => unreachable!("read_and_match 只被文件内容类调用"),
    }
}

/// 文件读取（带大小上限；非 UTF-8 / 超限 / IO 错误统一诚实报错）。
fn read_limited(path: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("文件读取失败：{e}"))?;
    if meta.len() > MAX_ANCHOR_FILE_BYTES {
        return Err(format!(
            "文件超过 {}MB，锚点检查拒绝读取",
            MAX_ANCHOR_FILE_BYTES / (1024 * 1024)
        ));
    }
    std::fs::read_to_string(path).map_err(|e| format!("文件读取失败（非 UTF-8？）：{e}"))
}

/// 路径安全·形态闸（解析期，FS 无关）：仅接受 workspace 内相对路径的
/// 字面形态。拒绝：绝对路径 / Windows 盘符与 UNC 形态 / `..` 穿越 /
/// 8.3 短名组件（`RUNNER~1` 家族canonicalize 前先拦，杜绝短名
/// 别名语义绕过）。解析期拒绝 = 不安全锚点回落语义项 + 告警，不产出生
/// 效锚点（语义：不安全的验收标准是标准自身的毛病，不惩罚执行者）。
pub fn validate_anchor_path_shape(raw: &str) -> Result<(), String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("锚点路径为空".to_string());
    }
    let rel = Path::new(raw);
    if rel.is_absolute() {
        return Err(format!("锚点路径拒绝绝对路径：{raw}"));
    }
    // Windows 形态（UNC / 盘符 / 根相对 `\foo`）在**所有平台**拒绝——本闸
    // 契约是「解析期，FS 无关」（见函数头注释），集群是跨平台的：Linux
    // master 审 Windows worker 形态的锚点必须同样判不安全，不能因运行平台
    // 放空（`C:\evil` 在 Linux 上只是普通文件名字符串，is_absolute=false，
    // 此前 cfg(windows) 门控导致 Linux 全放行—— CI Linux 红根修，
    // remote_file_anchor_gate / parent_malicious_anchor 两测试实证）。
    if raw.starts_with("\\\\") {
        return Err(format!("锚点路径拒绝 UNC 形态：{raw}"));
    }
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(format!("锚点路径拒绝盘符形态：{raw}"));
    }
    if bytes.first() == Some(&b'\\') {
        // Windows 上由下方 components() 的 RootDir 臂兜住；非 Windows 平台
        // `\` 是普通字符，需在此显式拒绝根相对形态。
        return Err(format!("锚点路径拒绝根相对形态（\\foo）：{raw}"));
    }
    for comp in rel.components() {
        match comp {
            std::path::Component::Normal(c) => {
                if has_83_short_name(&c.to_string_lossy()) {
                    return Err(format!("锚点路径拒绝 8.3 短名组件：{raw}"));
                }
            }
            std::path::Component::CurDir => {}
            _ => {
                // ParentDir（`..`）/ RootDir（`\foo`）/ Prefix（`C:\`）全部拒绝。
                return Err(format!("锚点路径拒绝越界组件（`..` / 根 / 盘符）：{raw}"));
            }
        }
    }
    Ok(())
}

/// 路径安全·运行时闸（纵深防御后备闸）：形态闸之外再 canonicalize +
/// workspace 前缀校验（拦符号链接越界）。失败 = 锚点未通过（保守——
/// 运行期到达此处的都是形态合法的锚点，失败即真实环境意外）。
fn resolve_anchor_path(root: &Path, raw: &str) -> Result<PathBuf, String> {
    resolve_subtree_path_impl(
        root,
        raw,
        "锚点文件",
        "workspace 根",
        "锚点路径越出 workspace 子树",
    )
}

/// 评审取证工具（`board_evidence_read`）的读路径安全裁决：与锚点实核
/// [`resolve_anchor_path`] 同一逻辑单点（形态闸 + canonicalize + 子树强制，
/// 拒绝对象完全一致），仅错误文案不带「锚点」语境——评审 LLM 看到的报错
/// 说的是「档案文件」，不是它没见过的「锚点」概念。
pub fn resolve_subtree_path(root: &Path, raw: &str) -> Result<PathBuf, String> {
    resolve_subtree_path_impl(root, raw, "档案文件", "档案根", "路径越出档案根子树")
}

/// 共享实现（[`resolve_anchor_path`] / [`resolve_subtree_path`] 的逻辑
/// 单点）：三段错误文案由调用方按语境给（`missing` = 目标不存在/不可达
/// 名词，`root_label` = 根目录解析失败名词，`escape` = 越界整句）。形态
/// 闸复用 [`validate_anchor_path_shape`]——其「锚点路径拒绝…」文案是策略
/// 描述（子树内相对路径字面形态），对取证读路径同样成立，不另造第二张闸。
fn resolve_subtree_path_impl(
    root: &Path,
    raw: &str,
    missing: &str,
    root_label: &str,
    escape: &str,
) -> Result<PathBuf, String> {
    validate_anchor_path_shape(raw)?;
    let raw = raw.trim();
    let rel = Path::new(raw);
    let joined = root.join(rel);
    let canonical = joined
        .canonicalize()
        .map_err(|e| format!("{missing}不存在或不可达（{raw}）：{e}"))?;
    let root_canonical = root
        .canonicalize()
        .map_err(|e| format!("{root_label}解析失败：{e}"))?;
    if !canonical.starts_with(&root_canonical) {
        return Err(format!("{escape}：{raw}"));
    }
    Ok(canonical)
}

/// 8.3 短名组件判定：`NAME~<数字>` 后跟组件结尾或 `.`（`RUNNER~1`、
/// `ABC~1.TXT`；`my~2notes.txt` 这类普通文件名不受影响）。
fn has_83_short_name(comp: &str) -> bool {
    let bytes = comp.as_bytes();
    for i in 1..bytes.len() {
        if bytes[i] == b'~' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
            let after = &bytes[i + 2..];
            let digits = after.iter().take_while(|b| b.is_ascii_digit()).count();
            if digits == after.len() || after[digits] == b'.' {
                return true;
            }
        }
    }
    false
}

/// 锚点组全过？（空组 = 过——无锚点的单完全走旧路径，零回归面。）
pub fn all_passed(results: &[AnchorResult]) -> bool {
    results.iter().all(|r| r.passed)
}

/// 通过摘要（拼进 LLM user prompt：`## 客观锚点检查（已通过）` 段落体）。
pub fn render_anchor_summary(results: &[AnchorResult]) -> String {
    let mut out = String::new();
    for r in results {
        out.push_str(&format!("- ✅ [{}] {}\n", r.anchor.kind.as_str(), r.detail));
    }
    out
}

/// 失败明细（FAIL 短路评论体；per-anchor 逐条可读）。
pub fn render_anchor_failures(results: &[AnchorResult]) -> String {
    let mut out = String::new();
    for r in results.iter().filter(|r| !r.passed) {
        out.push_str(&format!(
            "- ❌ `{}`（{}）：{}\n",
            r.anchor.raw,
            r.anchor.kind.as_str(),
            r.detail
        ));
    }
    out
}

/// 单条锚点的编写面诊断（R3 反馈分流，2026-12-02）：正则类锚点 FAIL 且
/// 模式含空白/非 ASCII（[`pattern_looks_like_prose`] 宽档）→「疑似描述
/// 混入」编写建议。**只投审计/复盘面**（anchor_summary 注记），不进
/// worker FAIL 文本——worker 收到的是可执行指引（把验收行补进交付评论），
/// 不是编写课；疑似描述混入是给 planner/编写者的反思材料。
fn authoring_note(anchor: &AnchorCheck) -> Option<&'static str> {
    let pattern = anchor.pattern.as_deref()?;
    let prose_worthy = matches!(
        anchor.kind,
        AnchorKind::ContentRegex | AnchorKind::FileRegex
    );
    if prose_worthy && pattern_looks_like_prose(pattern) {
        Some("pattern 含空白/非 ASCII，疑似描述混入，应用 ` # ` 分隔注释")
    } else {
        None
    }
}

/// 编写面诊断汇总（审计面渲染；仅 FAIL 锚点逐条，空串 = 无诊断）。消费点：
/// 评审侧 anchor_summary 注记（deliveries.payload / coding_delivery 整包账）。
pub fn render_anchor_authoring_notes(results: &[AnchorResult]) -> String {
    let mut out = String::new();
    for r in results.iter().filter(|r| !r.passed) {
        if let Some(note) = authoring_note(&r.anchor) {
            out.push_str(&format!("- ⚠ `{}`：{}\n", r.anchor.raw, note));
        }
    }
    out
}

// ---- 必需检查契约（项 B「必需的必须跑」）----
// 「跑了必须过」由锚点双检 FAIL 短路兜住；本节补另一半：「必需的必须跑」
// ——规则要求某类单子必须带某锚点，而该锚点 AC 未声明 / 被跳过（exec 关
// 或环境缺）/ 未产出核验结果时，语义评审不得对该单给 PASS（零证据放行
// 面）。判定是纯函数（无 IO 无 LLM），缺口呈现与停车处置归调用方。

/// 单条必需检查的覆盖缺口（三态，对应「为何未满足」评论明细）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequiredCheckGap {
    /// 规则要求的锚点 id 在本单 AC 中无任何匹配 `[CHECK]` 行——AC 未声明。
    NotConfigured { rule_key: String, check_id: String },
    /// 匹配的锚点被跳过（exec 开关关 / 环境依赖缺失）——声明了但没跑。
    /// `reason` = 跳过注记原文（自述原因）。
    Skipped {
        rule_key: String,
        check_id: String,
        reason: String,
    },
    /// 匹配的锚点已声明但双检未产出结果（防御态：双检对每条声明锚点必产
    /// 结果或注记，正常流不可达；出现即诚实报告不静默放行）。
    NotRun { rule_key: String, check_id: String },
}

/// 锚点 id 是否命中一条解析后的锚点：id 等于 target（file 路径 / exec
/// 命令）或 pattern（re:/contains: 文本）。file 路径精确匹配（路径是身份
/// 不是模式）；exec 命令精确匹配（命令串本身即 id）。
fn anchor_id_matches(check_id: &str, anchor: &AnchorCheck) -> bool {
    anchor.target == check_id || anchor.pattern.as_deref() == Some(check_id)
}

/// 必需检查覆盖判定（纯函数）：按「匹配键 → 必需锚点 id 列表」规则集与
/// 本单标签（`required_tags`，大小写不敏感交集，与派发 matcher 同规则）
/// 算出未满足覆盖的必需项列表。命中任一标签键 → 各键列表并集生效；无标
/// 签命中 → 空串键全局兜底（无空串键 = 无要求）。已产出双检结果的锚点
///（过或不过）= 覆盖满足——裁决归 FAIL 短路，本判定只管「跑没跑」。
/// 输出按规则键字典序排列（BTreeMap 化后 keys 天然字典序，sort 保留作防御；评论与测试需要确定性）。
pub fn required_check_gaps(
    rules: &std::collections::BTreeMap<String, Vec<String>>,
    issue_tags: &[String],
    anchors: &[AnchorCheck],
    results: &[AnchorResult],
    skipped: &[String],
) -> Vec<RequiredCheckGap> {
    // 匹配键选取：标签交集命中（大小写不敏感），未命中落全局兜底空串键。
    let mut matched_keys: Vec<String> = rules
        .keys()
        .filter(|k| !k.is_empty() && issue_tags.iter().any(|t| t.eq_ignore_ascii_case(k)))
        .cloned()
        .collect();
    if matched_keys.is_empty() && rules.contains_key("") {
        matched_keys.push(String::new());
    }
    matched_keys.sort();
    let mut gaps = Vec::new();
    for key in &matched_keys {
        for check_id in &rules[key.as_str()] {
            let matched: Vec<&AnchorCheck> = anchors
                .iter()
                .filter(|a| anchor_id_matches(check_id, a))
                .collect();
            if matched.is_empty() {
                gaps.push(RequiredCheckGap::NotConfigured {
                    rule_key: key.clone(),
                    check_id: check_id.clone(),
                });
                continue;
            }
            // 已产出结果 = 覆盖满足（对同 id 多锚点：任一跑过即算跑——
            // 双检对每条声明锚点必产结果或注记，部分跳过由跳过注记评论
            // 单独披露，不在此重复计缺）。
            let ran = results
                .iter()
                .any(|r| matched.iter().any(|a| a.raw == r.anchor.raw));
            if ran {
                continue;
            }
            // 跳过注记原文含锚点 raw（run_anchors_dual_ext 两处 push 均
            // 以 anchor.raw 收尾）——按 raw 归属回锚点。
            match skipped
                .iter()
                .find(|note| matched.iter().any(|a| note.contains(&a.raw)))
            {
                Some(note) => gaps.push(RequiredCheckGap::Skipped {
                    rule_key: key.clone(),
                    check_id: check_id.clone(),
                    reason: note.clone(),
                }),
                None => gaps.push(RequiredCheckGap::NotRun {
                    rule_key: key.clone(),
                    check_id: check_id.clone(),
                }),
            }
        }
    }
    gaps
}

/// 缺口明细渲染（停车评论体；逐条可读：哪条规则 / 哪个锚点 / 为何未满足）。
pub fn render_required_check_gaps(gaps: &[RequiredCheckGap]) -> String {
    fn key_label(rule_key: &str) -> &str {
        if rule_key.is_empty() {
            "全局兜底"
        } else {
            rule_key
        }
    }
    let mut out = String::new();
    for g in gaps {
        match g {
            RequiredCheckGap::NotConfigured { rule_key, check_id } => {
                out.push_str(&format!(
                    "- `{check_id}`（规则 {}）：验收标准未声明该锚点（无匹配的 [CHECK] 行）\n",
                    key_label(rule_key)
                ));
            }
            RequiredCheckGap::Skipped {
                rule_key,
                check_id,
                reason,
            } => {
                out.push_str(&format!(
                    "- `{check_id}`（规则 {}）：锚点被跳过未执行（{reason}）\n",
                    key_label(rule_key)
                ));
            }
            RequiredCheckGap::NotRun { rule_key, check_id } => {
                out.push_str(&format!(
                    "- `{check_id}`（规则 {}）：锚点已声明但本轮未产出核验结果\n",
                    key_label(rule_key)
                ));
            }
        }
    }
    out
}

/// 树杀指令护栏（BUG-20261223-026）：`taskkill /T` 先枚举整棵树、收尾才
/// 下杀，护栏内中止指令 = 枚举未完成时整棵树杀被丢弃；护栏须容得下高
/// 负载下的指令运行时长。
const TREE_KILL_GUARD: std::time::Duration = std::time::Duration::from_secs(20);

/// 超时树杀（shell.rs `kill_child_tree` / `background_registry::tree_kill`
/// 同款语义的同步形态；nemesisboard 不依赖 nemesis-tools，按仓库 per-crate
/// 本地同语义惯例独立薄实现）：Windows = `taskkill /T /F`（OS 级树遍历）；
/// Unix = 进程组 SIGKILL。尽力而为：[`TREE_KILL_GUARD`] 护栏（try_wait
/// 轮询），超护栏/失败不阻塞超时错误返回——调用方紧随的 `child.kill()`
/// 兜底直杀包装 shell。仅超时臂消费（probe 探针无孙进程面，直杀足够）。
fn kill_process_tree_best_effort(pid: Option<u32>) {
    let Some(pid) = pid else {
        return;
    };
    kill_tree_bounded(pid, tree_kill_command);
}

/// 树杀指令构造：Windows = `taskkill /T /F`（OS 级树遍历）+ CREATE_NO_WINDOW；
/// Unix = 进程组 SIGKILL。CREATE_NO_WINDOW 在 Windows 臂内应用——函数无外层
/// 绑定（外层 `mut` 在 Linux 面判 unused_mut；外层绑定再尾返回判 let_and_return）。
fn tree_kill_command(pid: u32) -> std::process::Command {
    if cfg!(windows) {
        let mut c = std::process::Command::new("taskkill");
        c.args(["/T", "/F", "/PID", &pid.to_string()]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            c.creation_flags(CREATE_NO_WINDOW);
        }
        c
    } else {
        let mut c = std::process::Command::new("kill");
        c.args(["-9", "--", &format!("-{pid}")]);
        c
    }
}

/// 同步有界树杀：指令进程最多等满 [`TREE_KILL_GUARD`]（try_wait 轮询）。
/// 指令构造经入参注入——回归锁以「先延迟再收杀」的慢替身钉护栏语义。
fn kill_tree_bounded(pid: u32, build_tree_kill: impl FnOnce(u32) -> std::process::Command) {
    let mut cmd = build_tree_kill(pid);
    cmd.stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut guard = match cmd.spawn() {
        Ok(c) => c,
        Err(_) => return,
    };
    let deadline = std::time::Instant::now() + TREE_KILL_GUARD;
    while guard.try_wait().map(|s| s.is_none()).unwrap_or(false)
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    if guard.try_wait().map(|s| s.is_none()).unwrap_or(true) {
        tracing::warn!(
            pid,
            guard_secs = TREE_KILL_GUARD.as_secs(),
            "树杀指令超护栏中止：整棵树可能未杀净（调用方直杀兜底只覆盖直接子进程）"
        );
    }
    let _ = guard.kill();
    let _ = guard.wait();
}

#[cfg(test)]
mod cov_tests;
#[cfg(test)]
mod tests;

//! 知识库重定向配置（`config.knowledge.json`）——天工系统 v1。
//!
//! 把「项目知识」与「代码仓库」解耦：知识住用户自有的知识库目录（info_root，
//! 按层级镜像项目结构），代码仓库零污染。每条配对描述一组
//! `code_root ↔ info_root` 镜像挂载 + TIANGONG.md 加载模式。
//!
//! - 程序不理解「知识库」——用户配置声明（本文件类型化字段）→ 程序按
//!   固定协议机械执行（存在性声明 + 路径重定向）→ LLM 从注入声明与
//!   TIANGONG.md 内容获得全部语义。
//! - 开关 fail-closed：`enabled` 默认 false；配置文件缺席 / 坏 JSON /
//!   形状非法 / 键缺省一律视为关闭（= 功能不存在）。
//! - 单一权威 = 本文件；声明注入（nemesis-agent knowledge 模块）与
//!   Dashboard 知识库设置页都经由这里读写。
//!
//! 落点（nemesis-path 统一定义，调用方取路径）：
//! - main：`<workspace>/config/config.knowledge.json`（main home = workspace 根）
//! - selfbuilt agent：`agents/<id>/home/config/config.knowledge.json`

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// TIANGONG.md 加载模式：pointer = 只注入存在性声明（默认）。
pub const TIANGONG_LOAD_POINTER: &str = "pointer";
/// TIANGONG.md 加载模式：full = 根层 TIANGONG.md 全文每轮注入（带生效路径）。
pub const TIANGONG_LOAD_FULL: &str = "full";

/// 一条知识库挂载配对（`code_root ↔ info_root` + TIANGONG 加载模式）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct KnowledgePair {
    /// 代码目录根（绝对路径；重定向命中子树 = 本地缺席时旁路）。
    pub code_root: String,
    /// 知识库目录根（绝对路径；按层级镜像 code_root 结构）。
    pub info_root: String,
    /// TIANGONG.md 加载模式：`pointer`（默认）/ `full`。
    #[serde(default = "default_tiangong_load")]
    pub tiangong_load: String,
}

fn default_tiangong_load() -> String {
    TIANGONG_LOAD_POINTER.to_string()
}

/// 天工引擎配置（`tiangong` 段；计划真相源 `2026-12-03_天工系统计划.md` §六）。
///
/// 三阶段流水线（盘点→逐文件摘要→分层综合）的运行参数。`None`（缺省键）
/// = 引擎按全缺省运行；段落形状非法（如 `"tiangong": "yes"`）→ 整份
/// config 解析失败 → 知识库功能整体关闭（load 既有 fail-closed 契约，
/// 不特殊豁免——计划 §六已知形态注记）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TiangongConfig {
    /// 单窗口文件数保险丝（默认 2000；**0 = 不限**）。到顶 → 任务
    /// `budget_parked` 停车落盘，用户点【继续】授权新窗口。
    pub max_files_per_run: u64,
    /// 逐文件摘要 LLM 有界并发（默认 4）。
    pub concurrency: usize,
    /// 单文件失败重试次数（默认 2；耗尽进 gap 清单，兜底轮整体再过一轮）。
    pub file_retry: usize,
    /// 单文件读取上限字节（默认 512KB；超限截断 + 提示词内诚实注记）。
    pub single_file_read_cap_bytes: u64,
}

impl Default for TiangongConfig {
    fn default() -> Self {
        Self {
            max_files_per_run: 2000,
            concurrency: 4,
            file_retry: 2,
            single_file_read_cap_bytes: 524_288,
        }
    }
}

/// 单文件读取 cap 合理上界（保存面 loud 拒绝超限；16MiB）。
pub const TIANGONG_READ_CAP_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// config.knowledge.json 顶层结构。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct KnowledgeConfig {
    /// 总开关。**默认 false**；缺省键 = false（fail-closed = 功能不存在）。
    #[serde(default)]
    pub enabled: bool,
    /// 挂载配对列表（正常一对一；允许多对）。
    #[serde(default)]
    pub pairs: Vec<KnowledgePair>,
    /// 天工引擎配置（None = 缺省键，引擎按 [`TiangongConfig::default`] 运行）。
    #[serde(default)]
    pub tiangong: Option<TiangongConfig>,
}

/// 配对数上限（第十轮横扫 2026-11-27 定值 32）：声明扫描每轮
/// 对每 pair read_dir + 每层 stat（成本线性）、围栏放行 / env 透传 / ini
/// 写穿透面同步线性放大——保存面 loud 拒绝超限配置（正常一对一/少数多对
/// 远在线下）。手改文件绕过校验不在读盘面拦截（fail-closed 只对形状非法，
/// 巨大合法配置按备案降级声明扫描成本，不静默禁用）。
pub const MAX_KNOWLEDGE_PAIRS: usize = 32;

/// 校验（保存面前置，读盘面不跑——读盘 fail-closed 降级，错误配置不炸 loop）。
///
/// 规则：两根必须绝对路径；`tiangong_load` ∈ {pointer, full}（未知 loud 拒绝，
/// 不静默纠偏——flag 是当次意志）；code_root 相互重叠 loud 拒绝（同代码目录
/// 两套镜像旁路裁决歧义）；配对数超 [`MAX_KNOWLEDGE_PAIRS`] loud 拒绝；
/// 两根含控制字符 loud 拒绝（第十轮横扫 2026-11-27——ini 写穿透行是行格式，
/// 根含 LF/CR 即 Sandboxie 指令注入槽，见 nemesis-sandbox ini
/// `write_through_directives` 的 sink 侧过滤；此处是 Dashboard/WSAPI 保存
/// 面的源头 loud 拒绝，手改文件由 sink 兜底）；两根含前导/尾随空白 loud
/// 拒绝（全平台）+ Windows 尾点 loud 拒绝（第十二轮横扫 2026-11-27——
/// 词法前缀比对按字面走而 FS 剥尾字符，带修饰的配置 = redirect 永不命中
/// 的静默失效）。
pub fn validate_knowledge_config(cfg: &KnowledgeConfig) -> Result<(), String> {
    if cfg.pairs.len() > MAX_KNOWLEDGE_PAIRS {
        return Err(format!(
            "配对数量超上限（{} > {MAX_KNOWLEDGE_PAIRS}）：知识库配置面向人工规模设计，请合并或减少配对",
            cfg.pairs.len()
        ));
    }
    for (i, p) in cfg.pairs.iter().enumerate() {
        let label = format!("配对 {}", i + 1);
        if p.code_root.trim().is_empty() || p.info_root.trim().is_empty() {
            return Err(format!("{label}：项目目录与知识库目录均不能为空"));
        }
        for (field, v) in [("项目目录", &p.code_root), ("知识库目录", &p.info_root)] {
            if v.chars().any(char::is_control) {
                return Err(format!(
                    "{label}：{field}含控制字符（路径不可含换行/制表符等控制字符）"
                ));
            }
            // 尾随/前导空白（第十二轮横扫 2026-11-27）：redirect 前缀比对
            // 按字面组件走，而 Windows FS 命中路径时剥尾空白——带空白修饰
            // 的配置形态与真实路径从此无法同时成立（fence 靠 canonicalize
            // 容忍、redirect 永不命中 = 功能静默失效）。loud 拒绝优于静默
            // 失效（与控制字符拒绝同族；Unix 尾随空格虽合法，但本配置来自
            // Dashboard 文本框，杂散空白 = 手误）。
            if v != v.trim() {
                return Err(format!(
                    "{label}：{field}含前导/尾随空白（路径按字面参与前缀比对，不接受空白修饰）"
                ));
            }
            // 尾点（仅 Windows）：Win32 路径归一剥尾点——`D:\kb.` 在文件
            // 系统语义上就是 `D:\kb`，词法前缀比对永不命中（同上：fence
            // 容忍、redirect 静默失效）。Unix 尾点是合法路径字符，不拒。
            #[cfg(windows)]
            if v.ends_with('.') {
                return Err(format!(
                    "{label}：{field}以点结尾（Windows 路径会剥尾点，配置按字面比对将永不命中）"
                ));
            }
        }
        let code = std::path::Path::new(&p.code_root);
        let info = std::path::Path::new(&p.info_root);
        if !code.is_absolute() {
            return Err(format!(
                "{label}：项目目录必须是绝对路径（{}）",
                p.code_root
            ));
        }
        if !info.is_absolute() {
            return Err(format!(
                "{label}：知识库目录必须是绝对路径（{}）",
                p.info_root
            ));
        }
        if p.tiangong_load != TIANGONG_LOAD_POINTER && p.tiangong_load != TIANGONG_LOAD_FULL {
            return Err(format!(
                "{label}：加载模式必须是 pointer 或 full（当前 {}）",
                p.tiangong_load
            ));
        }
        // code_root 重叠拒绝（路径前缀语义；不分隔符半截匹配——按组件比较
        // 由调用方 canonical 化后逐段前缀，此处保守做字符串 component 前缀）。
        for (j, q) in cfg.pairs.iter().enumerate() {
            if j <= i {
                continue;
            }
            if path_components_prefix_of(Path::new(&p.code_root), Path::new(&q.code_root))
                || path_components_prefix_of(Path::new(&q.code_root), Path::new(&p.code_root))
            {
                return Err(format!(
                    "{label} 与配对 {} 的项目目录重叠（{} ↔ {}）：同一代码目录不能挂两套知识库",
                    j + 1,
                    p.code_root,
                    q.code_root
                ));
            }
        }
    }
    // code↔info 嵌套拒绝（防线，2026-12-04 边界批）：任一配对的项目
    // 目录与任一知识库目录（含同配对、含相等）互为前缀 → loud 拒。同配对
    // 嵌套 = 生成引擎枚举 code_root 时把知识库当代码扫描（库自喂进知识库）
    // 或伴生写进代码区；跨配对同罪（j 的枚举面吃进 i 的库、agent 写面互
    // 相穿仓）。逐段前缀比较与上方重叠检查同款（不分隔符半截匹配排除）。
    for (i, a) in cfg.pairs.iter().enumerate() {
        for (j, b) in cfg.pairs.iter().enumerate() {
            let code = std::path::Path::new(&a.code_root);
            let info = std::path::Path::new(&b.info_root);
            if path_components_prefix_of(code, info) || path_components_prefix_of(info, code) {
                let owner = if i == j {
                    format!("配对 {}", i + 1)
                } else {
                    format!("配对 {} 与配对 {}", i + 1, j + 1)
                };
                return Err(format!(
                    "{owner}：项目目录与知识库目录嵌套（{} ↔ {}）：知识库目录必须在项目目录之外——嵌套会让生成引擎把知识库当代码扫描、或把伴生文件写进代码区",
                    a.code_root, b.info_root
                ));
            }
        }
    }
    // info↔info 重叠拒绝（2026-12-04 第二轮自查）：任两配对的知识库
    // 目录互为前缀（含相等、含跨配对）→ loud 拒。相等 = 两任务写同一
    // tiangong.meta.json 互踩 + full 孤儿清扫互删对方伴生；嵌套 = 父库
    // full 清扫下钻子库删其伴生、父库目录综合读进子库 TIANGONG.md（库
    // 内容互相渗透）。生成入口 resolve_pair 已挡相等（运行面双保险），
    // 此处补配置面并覆盖嵌套。逐段前缀比较与 code↔info 检查同款。
    for (i, a) in cfg.pairs.iter().enumerate() {
        for (j, b) in cfg.pairs.iter().enumerate() {
            if j <= i {
                continue;
            }
            let ia = std::path::Path::new(&a.info_root);
            let ib = std::path::Path::new(&b.info_root);
            if path_components_prefix_of(ia, ib) || path_components_prefix_of(ib, ia) {
                return Err(format!(
                    "配对 {} 与配对 {} 的知识库目录重叠（{} ↔ {}）：两套知识库不能共享或嵌套同一目录——meta 互踩、孤儿清扫互删",
                    i + 1,
                    j + 1,
                    a.info_root,
                    b.info_root
                ));
            }
        }
    }
    // 天工段数值校验（保存面 loud 拒绝——WSAPI/Dashboard 同漏斗；计划 §六）。
    // max_files_per_run=0 = 不限（合法）；其余零值/超界拒绝。
    if let Some(t) = &cfg.tiangong {
        if t.concurrency == 0 {
            return Err("天工配置：并发数必须 ≥ 1".to_string());
        }
        if t.file_retry == 0 {
            return Err(
                "天工配置：单文件重试次数必须 ≥ 1（0 次重试等于放弃兜底轮的先机）".to_string(),
            );
        }
        if t.single_file_read_cap_bytes == 0
            || t.single_file_read_cap_bytes > TIANGONG_READ_CAP_MAX_BYTES
        {
            return Err(format!(
                "天工配置：单文件读取上限必须在 1..={TIANGONG_READ_CAP_MAX_BYTES} 字节内（当前 {}）",
                t.single_file_read_cap_bytes
            ));
        }
    }
    Ok(())
}

/// canonical-or-lexical 归一（2026-12-08 三轮：operational 校验的几何比对
/// 与消费端 redirect 的双侧 canonicalize 同源——BUG-20261204-038 同族在
/// 新代码的复发封堵）。规则：
/// - `canonicalize` 成功 → 真实拼写 + 剥 `\\?\` verbatim 前缀（8.3 短名/
///   verbatim/大小写/符号链接拼写变体全部收敛到盘上真身）；
/// - 失败（路径不存在/权限）→ 词法形态 + 尾部点空格剥离（Windows Win32
///   路径归一会剥组件尾部 `.`/空格：`ws.` 经 create_dir_all 实际建出
///   `ws`——不剥则「工作区不被吃进镜像面」闸可被不存在的尾点拼写预注册
///   绕过，生成期落盘后消费端 canonicalize 一解析即命中真名）。
///
/// nemesis-config 不依赖 nemesis-path（依赖图方向约束），此处本地实现
/// 最小形态；语义对齐 nemesis-path `canonicalize_for_compare` 的成功臂。
fn canonical_or_lexical(p: &Path) -> PathBuf {
    if let Ok(c) = std::fs::canonicalize(p) {
        let s = c.as_os_str().to_string_lossy();
        return match s.strip_prefix(r"\\?\") {
            Some(rest) => PathBuf::from(rest),
            None => c,
        };
    }
    // canonicalize 失败 → 词法 + 尾部点空格剥离（全组件，Win32 归一纪律）。
    p.components()
        .map(|c| {
            let s = c.as_os_str().to_string_lossy().into_owned();
            let trimmed = s.trim_end_matches(['.', ' ']);
            if trimmed.is_empty() || trimmed == s {
                PathBuf::from(s)
            } else {
                PathBuf::from(trimmed)
            }
        })
        .collect::<PathBuf>()
}

/// 运行面操作性校验（保存面前置，`validate_knowledge_config` 之后的第二道
/// ——纯形状校验无盘上事实，此处带 `workspace_root` 核对环境。2026-12-07
/// 知识库创建流程检查发现④：此前保存面不校验 code_root 存在性，注释声称
/// 「后端权威判定」实际只在生成入口 resolve_pair 才拒，登记后到发车才发现
/// 项目目录打错字。规则：
/// - code_root 必须已存在且是目录（登记即验，错字当场 loud 拒）；
/// - code_root ↔ workspace 双向重叠拒绝（bot 主工作区不能被吃进镜像面，
///   反向同理——镜像扫主工作区 = 库自喂）；几何比对走 [`canonical_or_lexical`]
///   （三轮封堵：纯词法可被 8.3 短名/verbatim/尾点拼写变体绕过，而消费端
///   redirect 是 canonical 判定——闸松于消费 = 登记放过、运行期穿帮）；
/// - info_root 已存在但不是目录（是文件）拒绝；不存在放行（生成面
///   create_dir_all 建）；
/// - info_root 是 workspace 的祖先（或相等）拒绝——知识库不能罩住主工作区。
pub fn validate_knowledge_config_operational(
    cfg: &KnowledgeConfig,
    workspace_root: &Path,
) -> Result<(), String> {
    for (i, p) in cfg.pairs.iter().enumerate() {
        let label = format!("配对 {}", i + 1);
        let code = Path::new(&p.code_root);
        let info = Path::new(&p.info_root);
        if !code.is_dir() {
            return Err(format!(
                "{label}：项目目录不存在或不是目录（{}）——请先确认路径（登记时即校验，避免发车才失败）",
                p.code_root
            ));
        }
        let ws_n = canonical_or_lexical(workspace_root);
        let code_n = canonical_or_lexical(code);
        let info_n = canonical_or_lexical(info);
        if path_components_prefix_of(&code_n, &ws_n) || path_components_prefix_of(&ws_n, &code_n) {
            return Err(format!(
                "{label}：项目目录与主工作区重叠（{} ↔ {}）：代码镜像面不能包含或落在主工作区内",
                p.code_root,
                workspace_root.display()
            ));
        }
        if info.is_file() {
            return Err(format!(
                "{label}：知识库目录路径已存在且是文件（{}）——请换一个目录路径",
                p.info_root
            ));
        }
        if path_components_prefix_of(&info_n, &ws_n) {
            return Err(format!(
                "{label}：知识库目录包含主工作区（{} ⊇ {}）：知识库目录必须在主工作区之外",
                p.info_root,
                workspace_root.display()
            ));
        }
    }
    Ok(())
}

/// 组件级前缀 strip：`full` 的前缀部分与 `prefix` 逐组件相等（Windows
/// 大小写不敏感，其余平台敏感）时返回剩余后缀。`Some(_)` 即「full 在
/// prefix 子树内」。比 `Path::strip_prefix` 严——后者大小写敏感，会在
/// Windows 大小写差异路径（配置写 `C:/Code`、LLM 发 `C:/code/...`）上
/// 漏改写；子树判定与后缀提取必须同一判定语义。
pub fn path_strip_prefix_ci(prefix: &Path, full: &Path) -> Option<PathBuf> {
    if prefix.as_os_str().is_empty() {
        return None;
    }
    let mut fc = full.components();
    for pcomp in prefix.components() {
        let fcomp = fc.next()?;
        let eq = if cfg!(windows) {
            pcomp
                .as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case(&fcomp.as_os_str().to_string_lossy())
        } else {
            pcomp.as_os_str() == fcomp.as_os_str()
        };
        if !eq {
            return None;
        }
    }
    let rest: PathBuf = fc.collect();
    Some(rest)
}

/// 组件级前缀判定（`/a/b` 是 `/a/b/c` 的前缀；`/a/bc` 不是 `/a/b` 的）。
/// 空根不成前缀。Windows 大小写不敏感（盘符/目录名惯例），其余平台敏感。
/// pub：nemesis-agent 的路径重定向（子树命中判定）与配置校验同一实现
/// ——单一真相源，两处语义必须一致。
pub fn path_components_prefix_of(prefix: &Path, full: &Path) -> bool {
    path_strip_prefix_ci(prefix, full).is_some()
}

/// `<workspace>/config/config.knowledge.json` 读取（fail-closed）。
///
/// 契约：必须容忍缺失文件、错误不外泄——坏 JSON / 形状非法（`[]` 等非
/// object）/ 字段类型错 / 读盘 IO 错误一律 `Default`（enabled=false =
/// 功能不存在）。日志分臂：解析失败与**非 NotFound** 读盘错误 WARN
/// （文件在手边却读不了是异常态，静默关闭零诊断）；NotFound 安静（句柄
/// 恒装形态下配置缺席是常态，零噪声）。形状闸前置（`ensure_object`，同
/// commands.rs 的 BUG-20261125-008 教训：全字段 default 的 struct 无形状
/// 闸会把违形文档静默解析成空配置零诊断）。
pub fn load_knowledge_config(path: &Path) -> KnowledgeConfig {
    match nemesis_utils::fsutil::read_config_string(path) {
        Ok(raw) => {
            let parsed = serde_json::from_str::<serde_json::Value>(&raw)
                .map_err(|e| e.to_string())
                .and_then(|v| {
                    nemesis_utils::json_shape::ensure_object(&v, "config.knowledge.json")?;
                    serde_json::from_value::<KnowledgeConfig>(v).map_err(|e| e.to_string())
                });
            match parsed {
                Ok(cfg) => cfg,
                Err(e) => {
                    tracing::warn!(
                        "[Knowledge] config 解析失败/形状非法（{}），按关闭处理: {}",
                        path.display(),
                        e
                    );
                    KnowledgeConfig::default()
                }
            }
        }
        // 读盘失败分臂（第六轮横扫 2026-11-27）：NotFound 安静（句柄恒装
        // 形态下配置缺席是常态——装配点无分支「行为与不装逐字节一致」
        // 的承诺含日志流；mtime 缓存让缺席态只判一次）；其余 IO 错误
        // （权限拒绝 / 被锁 / 盘故障）WARN——文件在手边却读不了是异常态，
        // 静默关闭会让「配置了却永不生效」零诊断。
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => KnowledgeConfig::default(),
        Err(e) => {
            tracing::warn!(
                "[Knowledge] config 读盘失败（{}），按关闭处理: {}",
                path.display(),
                e
            );
            KnowledgeConfig::default()
        }
    }
}

/// 保存（校验前置 + 统一原子 helper——tmp+sync+rename，失败清理）。
pub fn save_knowledge_config(path: &Path, cfg: &KnowledgeConfig) -> Result<(), String> {
    validate_knowledge_config(cfg)?;
    let body = serde_json::to_string_pretty(cfg).map_err(|e| format!("serialize: {e}"))?;
    nemesis_utils::write_file_atomic(&path.to_string_lossy(), body.as_bytes(), 0o600)
}

#[cfg(test)]
mod tests;

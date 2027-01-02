//! 适配器声明：站点 → DOM 操作面的映射（TOML schema + 校验 + 内置站点）。
//!
//! 声明式是主力：站点改版改配置不重编译。内置站点（deepseek）编译期嵌入
//! `<home>/webchat/adapters/` 盘上同名文件可整档覆盖（镜像视图先例）。
//! 校验纪律：加载期逐项校验，任一失败 loud Err（fail-closed——半装载的
//! 适配器会在第一个 turn 深处炸出难定位的错，不如启动时点名列全）。

use std::path::Path;

use serde::Deserialize;

/// 选择器列表：TOML 里接受单串或数组（数组 = 按序候选，第一个命中的用
/// ——站点改版时旧选择器还在的兜底能力）。全部消费路径同契约：JS 求值
/// 面（querySelectorFirst 遍历）与 click/键焦点面（engine act_first_hit
/// 按序迭代，BUG-20270101-017 起兑现）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectorList(pub Vec<String>);

impl SelectorList {
    pub fn first(&self) -> &str {
        &self.0[0]
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<'de> Deserialize<'de> for SelectorList {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            One(String),
            Many(Vec<String>),
        }
        let raw = Raw::deserialize(deserializer)?;
        let list = match raw {
            Raw::One(s) => vec![s],
            Raw::Many(v) => v,
        };
        let list: Vec<String> = list.into_iter().filter(|s| !s.trim().is_empty()).collect();
        if list.is_empty() {
            return Err(serde::de::Error::custom("选择器列表为空"));
        }
        Ok(SelectorList(list))
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SiteMeta {
    /// 站点 id（slug：`[a-z0-9_-]+`）；模型名 = `webchat/<site>-<variant>`
    /// （site 段取首个 `-` 前，site id 不含 `-` 由 slug 校验保证），site id
    /// 出现在 /healthz 与日志。
    pub id: String,
    pub name: String,
    /// 聊天页入口 URL。
    pub url: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputSpec {
    pub selector: SelectorList,
    /// 输入框形态（影响注入方式；v1 统一走 driver trusted 输入 + native
    /// setter，此字段仅校验占位与文档面）。
    #[serde(default)]
    pub kind: String,
    /// 输入上限字符数；超限诚实报错不截断。
    #[serde(default = "default_max_chars")]
    pub max_chars: usize,
}

fn default_max_chars() -> usize {
    60_000
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendSpec {
    /// 发送钮选择器；与 enter_to_send 二选一（都给 = 先试按钮后试回车）。
    #[serde(default)]
    pub button: Option<SelectorList>,
    /// 聚焦输入框后发 trusted Enter。
    #[serde(default)]
    pub enter_to_send: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompletionSpec {
    /// 生成中出现、消失即完成的选择器（可选；不给则纯靠静默窗口判定）。
    #[serde(default)]
    pub stop_button: Option<SelectorList>,
    /// 覆盖全局 quiet_ms（深思考变体在变体级再覆盖）。
    #[serde(default)]
    pub quiet_ms: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplySpec {
    /// 助手消息容器候选（取最后一个匹配 = 最新回答）。
    pub selector: SelectorList,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewChatSpec {
    /// 新对话按钮；点击失败回落 navigate_url。
    #[serde(default)]
    pub button: Option<SelectorList>,
    /// 导航即新对话（SPA 站点回根路由 = 开新会话的通用兜底）。
    #[serde(default)]
    pub navigate_url: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VariantSpec {
    /// 变体切换钮（点击激活）；缺省形态变体可不配 toggle。
    #[serde(default)]
    pub toggle: Option<SelectorList>,
    /// 缺省形态声明：无 toggle 的变体必须 `default = true` 才可路由
    /// （裸 `webchat/<site>` 别名也路由到它）——否则该变体只是「尚未
    /// 校准切换钮的声明」，路由到它 = 静默跑错形态，不可路由诚实不出
    /// 现在 /v1/models。
    #[serde(default)]
    pub default: bool,
    /// 变体级静默窗口覆盖（深思考变体安静期长）。
    #[serde(default)]
    pub quiet_ms: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChallengeSpec {
    /// 命中任一 = 站点被墙（登录页/人机验证）。turn 每步前置检测。
    pub selectors: SelectorList,
    pub hint: String,
}

/// 适配器全量声明。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdapterSpec {
    pub site: SiteMeta,
    pub input: InputSpec,
    pub send: SendSpec,
    pub completion: CompletionSpec,
    pub reply: ReplySpec,
    pub new_chat: NewChatSpec,
    /// 变体表（key = OpenAI 模型名后缀，如 deepseek-chat）；空表 = 单变体
    /// 站点（模型名任意，一律走缺省形态）。
    #[serde(default)]
    pub model_variants: std::collections::BTreeMap<String, VariantSpec>,
    pub challenge: ChallengeSpec,
}

fn slug_ok(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// 站点 id slug：`[a-z0-9_]+`——**不含连字符**（BUG-20261211-032）。
/// 模型名 `webchat/<site>-<variant>` 的反解（openai::split_model_id）
/// 取首个 `-` 前为 site 段；site id 含 `-` 会被错位反解 → 装载成功、
/// 进 /v1/models，但每次 resolve 400（配置面静默、运行面全断）。该不
/// 变式曾在三处文档声明却从未校验，在此单点执行。
fn site_slug_ok(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

impl AdapterSpec {
    /// 加载期全量校验：任一失败点名列全（Err 一次带多行）。
    pub fn validate(&self) -> Result<(), String> {
        let mut errs: Vec<String> = Vec::new();
        if !site_slug_ok(&self.site.id) {
            errs.push(format!(
                "site.id 非法 slug（[a-z0-9_]，不含连字符——模型名 \
                 webchat/<site>-<variant> 按首个 '-' 反解 site 段）: {:?}",
                self.site.id
            ));
        }
        if self.site.name.trim().is_empty() {
            errs.push("site.name 为空".to_string());
        }
        if !self.site.url.starts_with("http://") && !self.site.url.starts_with("https://") {
            errs.push(format!("site.url 必须 http(s): {}", self.site.url));
        }
        if self.input.max_chars < 1_000 || self.input.max_chars > 500_000 {
            errs.push(format!(
                "input.max_chars 越界 [1000, 500000]: {}",
                self.input.max_chars
            ));
        }
        if self.send.button.is_none() && !self.send.enter_to_send {
            errs.push("send 需 button 或 enter_to_send=true（二者必有其一）".to_string());
        }
        if self.new_chat.button.is_none() && self.new_chat.navigate_url.is_none() {
            errs.push("new_chat 需 button 或 navigate_url（二者必有其一）".to_string());
        }
        if let Some(q) = self.completion.quiet_ms
            && !(200..=60_000).contains(&q)
        {
            errs.push(format!("completion.quiet_ms 越界 [200, 60000]: {q}"));
        }
        let mut default_count = 0usize;
        for (name, v) in &self.model_variants {
            if !slug_ok(name) {
                errs.push(format!("model_variants key 非法 slug: {name}"));
            }
            if v.default {
                default_count += 1;
            }
            if let Some(q) = v.quiet_ms
                && !(200..=60_000).contains(&q)
            {
                errs.push(format!("变体 {name} quiet_ms 越界 [200, 60000]: {q}"));
            }
        }
        if default_count > 1 {
            errs.push(format!(
                "model_variants default=true 至多一个（当前 {default_count} 个）"
            ));
        }
        if !self.model_variants.is_empty()
            && !self
                .model_variants
                .values()
                .any(|v| self.variant_routable(v))
        {
            errs.push(
                "model_variants 无可路由变体（每个变体需 toggle 或 default = true）".to_string(),
            );
        }
        if errs.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "适配器 {} 校验失败（{} 项）：\n  - {}",
                self.site.id,
                errs.len(),
                errs.join("\n  - ")
            ))
        }
    }

    /// 变体是否在册。
    pub fn has_variant(&self, variant: &str) -> bool {
        self.model_variants.is_empty() || self.model_variants.contains_key(variant)
    }

    /// 变体可路由性：空表 = 单变体站点恒可路由；否则需 toggle（可点击
    /// 切换）或 default = true（缺省形态，无需切换）。
    pub fn variant_routable(&self, v: &VariantSpec) -> bool {
        if self.model_variants.is_empty() {
            return true;
        }
        v.toggle.is_some() || v.default
    }

    /// 可路由变体清单（/v1/models 投影与 assemble 路由表同源）。
    pub fn routable_variants(&self) -> Vec<String> {
        self.model_variants
            .iter()
            .filter(|(_, v)| self.variant_routable(v))
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// 缺省形态变体（default = true 的那个；无 = None）。
    pub fn default_variant_id(&self) -> Option<String> {
        self.model_variants
            .iter()
            .find(|(_, v)| v.default)
            .map(|(name, _)| name.clone())
    }

    /// 变体不可路由的原因（路由拒绝响应体用，自带下一步提示）。
    pub fn unroutable_reason(&self, variant: &str) -> Option<String> {
        let v = self.model_variants.get(variant)?;
        if v.toggle.is_some() || v.default {
            return None;
        }
        Some(format!(
            "变体 {variant} 未配置切换钮（toggle）且未声明 default = true——尚未校准，\
             不可路由；请在适配器中补 toggle 选择器或声明缺省形态"
        ))
    }

    /// 变体的静默窗口（变体覆盖 > 站点覆盖 > 全局）。
    pub fn quiet_ms_for(&self, variant: &str, global_ms: u64) -> u64 {
        self.model_variants
            .get(variant)
            .and_then(|v| v.quiet_ms)
            .or(self.completion.quiet_ms)
            .unwrap_or(global_ms)
    }

    /// 在册变体清单（/v1/models 投影；空表 = 单变体站点返回空串占位由
    /// 上层处理）。
    pub fn variant_ids(&self) -> Vec<String> {
        self.model_variants.keys().cloned().collect()
    }
}

/// 内置 DeepSeek 适配器（选择器为 v0 初值——M2 真站实测校准，校准实录
/// 回写本文件与 docs/INFO 部署指南）。
pub const BUILTIN_DEEPSEEK_TOML: &str = include_str!("assets/deepseek.toml");

/// 加载适配器：内置为底座，`<dir>/*.toml` 同 site id 整档覆盖。
/// 目录读取显式排序（NTFS/ext4 顺序是平台实现细节）。
pub fn load_adapters(dir: &Path) -> Result<Vec<AdapterSpec>, String> {
    let mut out: Vec<AdapterSpec> = Vec::new();
    let mut upsert = |spec: AdapterSpec| {
        if let Some(slot) = out.iter_mut().find(|a| a.site.id == spec.site.id) {
            *slot = spec;
        } else {
            out.push(spec);
        }
    };

    let builtin: AdapterSpec = toml::from_str(BUILTIN_DEEPSEEK_TOML)
        .map_err(|e| format!("内置 deepseek 适配器解析失败: {e}"))?;
    builtin.validate()?;
    upsert(builtin);

    let mut files: Vec<std::path::PathBuf> = match std::fs::read_dir(dir) {
        Ok(rd) => {
            let mut v = Vec::new();
            for e in rd {
                // BUG-20261226-035：条目错误静默丢 = 盘上适配器无声消失，loud 拒。
                let e = e.map_err(|err| format!("列适配器目录 {}: {err}", dir.display()))?;
                let p = e.path();
                if p.extension().and_then(|ext| ext.to_str()) == Some("toml") {
                    v.push(p);
                }
            }
            v
        }
        // 目录不存在 = 只有内置（首跑合法形态）；其余 IO 失败 loud 拒——读不到 ≠ 没有。
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => {
            return Err(format!(
                "读适配器目录 {} 失败（只有目录不存在才容忍为仅内置）: {err}",
                dir.display()
            ));
        }
    };
    files.sort();
    for f in files {
        let raw =
            std::fs::read_to_string(&f).map_err(|e| format!("读适配器 {}: {e}", f.display()))?;
        let spec: AdapterSpec =
            toml::from_str(&raw).map_err(|e| format!("解析适配器 {}: {e}", f.display()))?;
        spec.validate()
            .map_err(|e| format!("适配器 {}: {e}", f.display()))?;
        tracing::info!("[webchat] 装载适配器 {}（{}）", spec.site.id, f.display());
        upsert(spec);
    }
    Ok(out)
}

/// 可用站点 id 清单（CLI `webchat <site>` 校验面）：load_adapters 同源
/// 装载（内置 ∪ 盘上覆盖，字典序）。装载失败 = Err（与实际装配同判，
/// 不做宽容降级——能列出来才该被选）。
pub fn available_site_ids(dir: &Path) -> Result<Vec<String>, String> {
    let mut ids: Vec<String> = load_adapters(dir)?.into_iter().map(|a| a.site.id).collect();
    ids.sort();
    Ok(ids)
}

#[cfg(test)]
mod tests;

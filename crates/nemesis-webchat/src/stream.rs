//! 完成判定状态机 + 页面统一探针 JS（纯函数，测试对象）。
//!
//! 流式 v1 = poll 全文快照（400ms 粒度）经 Emitter 稳定窗投递（emitter.rs）：
//! 单一真相是页面渲染后的 DOM 文本，快照状态机只负责「何时算完成」，增量
//! 剪裁与标记守卫归 emitter。
//!
//! 页面探针是**一次求值返回全部信号**的统一 JS（挑战/输入框/生成信号/
//! 回复文本），避免每 poll 多次 CDP 往返。回复节点新鲜度两道过滤：
//! 1. **mark 戳**（[`mark_js`]，发送前执行）：在场节点盖 `data-nb-wc-seen`
//!    与当时文本长度 `data-nb-wc-base`；快照只取「未见过的节点或文本长度
//!    已变的节点」（节点复用/历史消息场景）。
//! 2. **回显过滤**：`window.__nbwcEcho`（mark 时写入的规范化 prompt）——
//!    用户气泡与助手消息可能共享回复选择器类名；规范化文本是 echo 前缀
//!    （非空）= 用户气泡或其截断回显，不是回答。防「首字迟迟不出时把
//!    自己的 prompt 当答案收尾」。

/// 一轮完成的裁决。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// 继续等。
    Continue,
    /// 完成：稳定文本。
    Done,
    /// 首字超窗：发送后从未看到任何文本（发送失败/被吞）。
    FirstTokenTimeout,
    /// 墙钟到顶：带已生成的部分文本（interrupted 语义）。
    WallClockTimeout,
}

/// 单次快照观测（engine 每次 poll 构造）。
#[derive(Debug, Clone)]
pub struct Snapshot {
    /// 本轮是否观测到「生成中」信号（stop 钮在场；未配置则恒 false——
    /// 纯静默判定模式）。
    pub generating: bool,
    /// 最新助手消息全文（无 = 空串）。
    pub text: String,
}

/// 完成状态机输入参数（engine 持有的运行态字段投影）。
#[derive(Debug, Clone)]
pub struct CompletionState {
    /// 首字是否已出现（出现过非空文本）。
    pub started: bool,
    /// 距上次文本变化已过毫秒。
    pub ms_since_change: u64,
    /// 距发送已过毫秒。
    pub ms_since_send: u64,
    /// 静默窗口（变体/站点/全局三级覆盖后的生效值）。
    pub quiet_ms: u64,
    /// 首字窗口。
    pub first_token_ms: u64,
    /// 单 turn 墙钟。
    pub max_turn_ms: u64,
    /// 站点是否配置了 stop 钮（决定 generating 信号的权重）。
    pub has_stop_signal: bool,
    /// 额外最小 turn 时长（毫秒）：防止「快答 + quiet 窗」把尚未开始的
    /// 生成误判完成——quiet 判定只在 started 后生效，此值再兜一层
    /// 「send 后立即有旧文本残留」的假 started。
    pub min_turn_ms: u64,
}

impl CompletionState {
    pub fn new(
        quiet_ms: u64,
        first_token_ms: u64,
        max_turn_ms: u64,
        has_stop_signal: bool,
    ) -> Self {
        Self {
            started: false,
            ms_since_change: 0,
            ms_since_send: 0,
            quiet_ms,
            first_token_ms,
            max_turn_ms,
            has_stop_signal,
            min_turn_ms: 500,
        }
    }

    /// 消费一次快照，推进状态并裁决。
    pub fn observe(&mut self, snap: &Snapshot) -> Verdict {
        let non_empty = !snap.text.trim().is_empty();
        if non_empty {
            self.started = true;
        }
        self.judge(snap, non_empty)
    }

    /// 引擎带「文本是否较上次快照有变化」信息的裁决入口（变化时内部把
    /// ms_since_change 归零——引擎不再手工置位也正确）。
    pub fn observe_changed(&mut self, snap: &Snapshot, changed: bool) -> Verdict {
        let non_empty = !snap.text.trim().is_empty();
        if non_empty {
            self.started = true;
        }
        if changed {
            self.ms_since_change = 0;
        }
        self.judge(snap, non_empty)
    }

    fn judge(&mut self, snap: &Snapshot, non_empty: bool) -> Verdict {
        // 墙钟硬顶：最优先（哪怕还在 generating——到顶诚实停车带部分文本）。
        if self.ms_since_send >= self.max_turn_ms {
            return Verdict::WallClockTimeout;
        }
        // 首字窗口：还没见过任何文本且超窗 = 发送失败（生成信号在场则
        // 压住——站点可能正在出首字）。
        if !self.started && self.ms_since_send >= self.first_token_ms && !snap.generating {
            return Verdict::FirstTokenTimeout;
        }
        // 完成判定：已见文本 + 静默期超 + （配置了 stop 钮时要求其消失）
        // + 最小 turn 时长兜底。
        if self.started
            && non_empty
            && self.ms_since_change >= self.quiet_ms
            && self.ms_since_send >= self.min_turn_ms
            && (!self.has_stop_signal || !snap.generating)
        {
            return Verdict::Done;
        }
        Verdict::Continue
    }
}

/// 探针参数（各选择器候选组；持所有权副本——快照 JS 每 turn 只构造一次，
/// 克隆代价可忽略，换来构造点无生命周期负担）。
#[derive(Debug, Clone)]
pub struct ProbeArgs {
    pub input: Vec<String>,
    pub reply: Vec<String>,
    pub stop: Vec<String>,
    pub challenge: Vec<String>,
}

/// 统一探针 JS：一次求值返回 `{challenge, url, input, generating, text,
/// nodeCount, inputLen}` JSON 字符串。
/// - 挑战：命中任一挑战选择器返回其选择器文本（engine 连续两次命中才判
///   实，防瞬时误报）。
/// - 回复：第一个有节点的选择器生效；经 mark 戳 + 回显双重过滤后取
///   **最后一个**新鲜节点 = 最新回答。
/// - `inputLen`：输入框当前文本长度（contenteditable 走 innerText），
///   发送生效校验用（=0 即输入已清空）。
pub fn snapshot_js(args: &ProbeArgs) -> String {
    let input_arr = serde_json::to_string(&args.input).unwrap_or_else(|_| "[]".into());
    let reply_arr = serde_json::to_string(&args.reply).unwrap_or_else(|_| "[]".into());
    let stop_arr = serde_json::to_string(&args.stop).unwrap_or_else(|_| "[]".into());
    let chal_arr = serde_json::to_string(&args.challenge).unwrap_or_else(|_| "[]".into());
    format!(
        r#"(() => {{
  const norm = (s) => (s || "").replace(/\s+/g, " ").trim();
  const findFirst = (list) => {{
    for (const s of list) {{
      try {{ const el = document.querySelector(s); if (el) return el; }} catch (e) {{}}
    }}
    return null;
  }};
  const firstSel = (list) => {{
    for (const s of list) {{
      try {{ if (document.querySelector(s)) return s; }} catch (e) {{}}
    }}
    return "";
  }};
  const inputEl = findFirst({input_arr});
  const echo = (window.__nbwcEcho || "");
  let fresh = [];
  for (const s of {reply_arr}) {{
    let nodes = [];
    try {{ nodes = Array.from(document.querySelectorAll(s)); }} catch (e) {{}}
    if (nodes.length === 0) continue;
    fresh = nodes
      .filter((el) => {{
        const t = (el.innerText || "");
        if (el.getAttribute("data-nb-wc-seen") !== "1") return true;
        return t.length !== Number(el.getAttribute("data-nb-wc-base") || -1);
      }})
      .filter((el) => {{
        const t = norm(el.innerText);
        return !(echo && t.length > 0 && echo.startsWith(t));
      }});
    break;
  }}
  const last = fresh.length > 0 ? fresh[fresh.length - 1] : null;
  const stopEl = findFirst({stop_arr});
  return JSON.stringify({{
    challenge: firstSel({chal_arr}),
    url: location.href,
    input: !!inputEl,
    generating: !!stopEl,
    text: last ? (last.innerText || "") : "",
    nodeCount: fresh.length,
    inputLen: inputEl
      ? (inputEl.isContentEditable ? (inputEl.innerText || "").length : (inputEl.value || "").length)
      : -1,
  }});
}})()"#
    )
}

/// 发送前标记 JS：给在场回复节点盖 seen 戳（`data-nb-wc-seen=1` +
/// `data-nb-wc-base=当时文本长度`），并把规范化 prompt 存
/// `window.__nbwcEcho`（快照侧回显过滤基线；prompt b64 只解码一次，免
/// 每次 poll 重嵌大文本）。返回标记节点数（JSON）。
pub fn mark_js(reply_selectors: &[String], prompt_b64: &str) -> String {
    let reply_arr = serde_json::to_string(reply_selectors).unwrap_or_else(|_| "[]".into());
    format!(
        r#"(() => {{
  let prompt = "";
  try {{ prompt = decodeURIComponent(escape(atob("{prompt_b64}"))); }} catch (e) {{}}
  window.__nbwcEcho = prompt.replace(/\s+/g, " ").trim();
  let marked = 0;
  for (const s of {reply_arr}) {{
    let nodes = [];
    try {{ nodes = document.querySelectorAll(s); }} catch (e) {{}}
    if (nodes.length === 0) continue;
    for (const el of nodes) {{
      el.setAttribute("data-nb-wc-seen", "1");
      el.setAttribute("data-nb-wc-base", String((el.innerText || "").length));
      marked++;
    }}
    break;
  }}
  return JSON.stringify({{ marked: marked }});
}})()"#
    )
}

/// 输入框定位 + 设置文本 JS：native setter + input/change 事件（React
/// 受控组件兼容；contenteditable 分支 execCommand）。返回 true=找到并已
/// 设置。
pub fn set_input_js(input_selectors: &[String], text_b64: &str) -> String {
    let arr = serde_json::to_string(input_selectors).unwrap_or_else(|_| "[]".into());
    format!(
        r#"(() => {{
  const list = {arr};
  let el = null;
  for (const s of list) {{
    try {{ el = document.querySelector(s); if (el) break; }} catch (e) {{}}
  }}
  if (!el) return "false";
  const text = (() => {{
    try {{ return decodeURIComponent(escape(atob("{text_b64}"))); }} catch (e) {{ return ""; }}
  }})();
  if (el.isContentEditable) {{
    el.focus();
    document.execCommand("selectAll", false, null);
    document.execCommand("insertText", false, text);
    return "true";
  }}
  const proto = el instanceof HTMLTextAreaElement
    ? HTMLTextAreaElement.prototype
    : HTMLInputElement.prototype;
  const setter = Object.getOwnPropertyDescriptor(proto, "value").set;
  setter.call(el, text);
  el.dispatchEvent(new Event("input", {{ bubbles: true }}));
  el.dispatchEvent(new Event("change", {{ bubbles: true }}));
  el.focus();
  return "true";
}})()"#
    )
}

/// base64 编码文本（btoa 在页面里解码；Rust 侧自实现避免引 base64 crate）。
pub fn b64_encode(s: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests;

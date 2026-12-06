//! 集群专业职能框架：`generate_image` 工具——images-openai lane 的唯一
//! agent 消费点。
//!
//! 职责：把 [`nemesis_providers::images::generate_image`] 的 b64 结果落盘到
//! 工作区 `images/` 目录，返回**路径 + 元数据**（不回传字节——LLM 上下文
//! 塞不进图像字节；验收侧经资产通道按路径取用）。
//!
//! 安全形态：
//! - 端点固定（装配期 [`super::agent_factory::resolve_image_model`] 解析自
//!   config，不接受 URL 入参）——SSRF 面为零；
//! - 输出路径只接受相对文件名/相对子路径，`..` / 绝对路径 / 盘符 / 冒号
//!   一律拒绝——写入被构造性钉死在 output_dir 内（不依赖运行期围栏）；
//! - 8 层管线照常生效（`tool_to_operation` → NetworkRequest，注入检测/
//!   凭据扫描/DLP/审计链全部跑）；不做 executor 隔离（不出 MOVE_TOOLS
//!   ——沙盒断网反而打不通端点）。
//!
//! 注册面：`agent_factory.rs::register_tools_and_mcp`（主/项目/集群三 loop
//! 统一）；注册闸 = 图像模型可解析，未配置 = 不注册（诚实缺省）。

use base64::Engine as _;
use nemesis_agent::context::RequestContext;
use std::path::{Component, Path, PathBuf};

/// 工具注册名（loop::Tool 无 name()；注册键即 LLM 可见名）。
pub const TOOL_NAME: &str = "generate_image";

/// 国标 5.2e AIGC 显式标识（批 3，`compliance` 门控）：产物三通道标记。
///
/// - **元数据标记**：PNG `tEXt` 块（keyword=`AIGC`，ASCII 文本——PNG
///   规范 tEXt 限定 Latin-1，中文显式标识走文件名/结果注记双通道）；
/// - **文件名约定**：默认产物名 `aigc_img_{hash}.png`（前缀可人工辨识）；
/// - **结果文字提示**：execute 返回的 meta 带 `aigc_marked` + `aigc_notice`，
///   LLM 转述给用户即显式告知。
///
/// 裁剪态（compliance off）= 机制整体缺席（`img_` 前缀、无注入、无注记
/// ——「裁剪=功能不存在」语义）。非 PNG 载荷（端点返回 JPEG 等）注入
/// 诚实跳过（`marked=false`），文件名/文字提示两通道仍然生效。
#[cfg(feature = "compliance")]
mod aigc {
    /// tEXt keyword（Latin-1 安全）。
    pub const KEYWORD: &[u8] = b"AIGC";
    /// tEXt 文本（ASCII——显式标识的可读载体）。
    pub const TEXT: &[u8] = b"AI Generated Image (NemesisBot generate_image)";

    /// CRC-32/ISO-HDLC（PNG 块校验和算法；位运算无表实现——只用几次，
    /// 引依赖不值）。
    pub fn crc32(data: &[u8]) -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    /// 在 PNG 的 IEND 块前插入 `tEXt` 块。
    ///
    /// 返回 `None` = 非 PNG（签名不符）/ 畸形（块长度越界 / 无 IEND /
    /// IEND 非空）——调用方诚实跳过注入（不猜测修复）。
    pub fn inject_text_chunk(png: &[u8]) -> Option<Vec<u8>> {
        const SIG: [u8; 8] = *b"\x89PNG\r\n\x1a\n";
        // 最小合法 PNG = 签名 + IHDR(12+13) + IDAT(..) + IEND(12)——下限
        // 只需保证能读出签名 + 一块；真实校验交给块遍历。
        if png.len() < SIG.len() + 12 || png[..SIG.len()] != SIG {
            return None;
        }
        let mut pos = SIG.len();
        let mut iend_at = None;
        while pos + 12 <= png.len() {
            let len =
                u32::from_be_bytes([png[pos], png[pos + 1], png[pos + 2], png[pos + 3]]) as usize;
            let data_end = pos + 8 + len;
            if data_end + 4 > png.len() {
                return None; // 块长度越界 = 畸形
            }
            if &png[pos + 4..pos + 8] == b"IEND" {
                if len != 0 {
                    return None; // IEND 必须空载荷
                }
                iend_at = Some(pos);
                break;
            }
            pos = data_end + 4; // 跳过 data + crc
        }
        let insert_at = iend_at?;

        let mut data = Vec::with_capacity(KEYWORD.len() + 1 + TEXT.len());
        data.extend_from_slice(KEYWORD);
        data.push(0); // keyword 与 text 的 NUL 分隔（PNG 规范）
        data.extend_from_slice(TEXT);
        let mut chunk = Vec::with_capacity(12 + data.len());
        chunk.extend_from_slice(&(data.len() as u32).to_be_bytes());
        chunk.extend_from_slice(b"tEXt");
        chunk.extend_from_slice(&data);
        let crc = crc32(&chunk[4..]);
        chunk.extend_from_slice(&crc.to_be_bytes());

        let mut out = Vec::with_capacity(png.len() + chunk.len());
        out.extend_from_slice(&png[..insert_at]);
        out.extend_from_slice(&chunk);
        out.extend_from_slice(&png[insert_at..]);
        Some(out)
    }
}

/// generate_image 工具。
pub struct GenerateImageTool {
    /// 图像端点 base（含 `/v1` 等版本段，与模型条目 api_base 同源）。
    api_base: String,
    api_key: String,
    /// wire 模型名（model_list 条目的 `model` 字段）。
    model: String,
    /// 单请求墙钟预算秒数（`tools.image_gen.timeout_secs`）。
    timeout_secs: u64,
    /// workspace 根（绝对路径）——绑定会话的 `agents/<id>/home` 所在树。
    /// 装配点恒注入主 workspace（2026-11-16 污染修复：会话资产区树统一
    /// 锚主 workspace，不随 loop workspace_root 走——项目 loop 经三 loop
    /// 统一注册面同样接 generate_image，产物也不落项目目录）。产物根
    /// 运行时按会话解析（2026-11-12 会话资产区）：绑定会话 =
    /// `<homes_root>/agents/<id>/home/images`。
    homes_root: PathBuf,
    /// 未绑定会话的全局回退根（恒主 workspace——存量行为：产物落
    /// `<workspace>/images`。项目 loop 存量会话的产物不因改造漂进项目目录）。
    fallback_root: PathBuf,
}

impl GenerateImageTool {
    pub fn new(
        api_base: String,
        api_key: String,
        model: String,
        timeout_secs: u64,
        homes_root: PathBuf,
        fallback_root: PathBuf,
    ) -> Self {
        Self {
            api_base,
            api_key,
            model,
            timeout_secs,
            homes_root,
            fallback_root,
        }
    }

    /// 产物根目录（运行时按会话解析——home 随 fork 复制，产物跟会话走）。
    fn output_root(&self, session_key: &str) -> PathBuf {
        nemesis_agent::session_home::resolve_session_home(&self.homes_root, session_key)
            .map(|h| h.join("images"))
            .unwrap_or_else(|| self.fallback_root.join("images"))
    }

    /// 把用户给的 `output` 相对路径钉死在 `output_dir` 内。
    ///
    /// 拒绝：空/纯目录形态、绝对路径、盘符/根前缀、任何 `..` 分量。
    /// 反斜杠先归一为分隔符（Windows 习惯输入兼容 + Linux 上把含反斜杠
    /// 的怪文件名一并按路径语义拒绝，跨平台行为一致）。
    /// 返回 `None` = 非法（调用方诚实报错，不猜测修正）。
    fn sanitize_rel(output: &str) -> Option<PathBuf> {
        let normalized = output.trim().replace('\\', "/");
        if normalized.is_empty() {
            return None;
        }
        let p = Path::new(&normalized);
        if p.is_absolute() {
            return None;
        }
        let mut safe = PathBuf::new();
        for comp in p.components() {
            match comp {
                Component::Normal(seg) => {
                    let seg_str = seg.to_string_lossy().to_string();
                    let stem = seg_str
                        .split_once('.')
                        .map(|(s, _)| s.to_string())
                        .unwrap_or_else(|| seg_str.clone());
                    // Windows 保留设备名在部分 API 上有特殊语义，宁可错杀
                    // ——生成物命名不值得冒险。全段 CON/PRN/AUX/NUL +
                    // COM1-9/LPT1-9（微软命名规范明文含「紧跟扩展名的形态」
                    // ——如 COM5.png），与 connectors/skills 同类清单对齐
                    // （首版只列 com1/lpt1，漏 16 个）。
                    if [
                        "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5",
                        "com6", "com7", "com8", "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5",
                        "lpt6", "lpt7", "lpt8", "lpt9",
                    ]
                    .iter()
                    .any(|r| stem.eq_ignore_ascii_case(r))
                        // 盘符/NTFS ADS 形态（Linux 上 "C:/..." 不是绝对路径，
                        // 冒号防御补上跨平台一致性）。
                        || seg_str.contains(':')
                        // Win32 段尾点/空格归一（BUG-20261111-076 同族——076
                        // 横向排查只扫 `== ".."` 围栏形态，本位点段内尾随
                        // 点/空格漏网）：落盘时 Win32 API 剥离段尾的 '.' 与
                        // ' '，返回的 meta.path 将指向盘上不存在的文件名
                        // （下游按路径取资产必失败），并与已存在的同名文件
                        // 静默别名。段级拒绝、诚实报错不猜测修正；整串首尾
                        // 空白已由顶部 trim 处理，段尾空格只会出现在段中。
                        || seg_str.ends_with('.')
                        || seg_str.ends_with(' ')
                    {
                        return None;
                    }
                    safe.push(seg);
                }
                Component::ParentDir
                | Component::RootDir
                | Component::Prefix(_)
                | Component::CurDir => {
                    return None;
                }
            }
        }
        // 必须最终落在文件名上（纯目录形态无意义）。
        if safe.as_os_str().is_empty() || safe.extension().is_none() {
            return None;
        }
        Some(safe)
    }

    /// 提示词哈希种子（DefaultHasher 混入毫秒时间戳——只做命名去碰，
    /// 不做安全承诺）。
    fn prompt_hash(prompt: &str) -> u64 {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut h = DefaultHasher::new();
        prompt.hash(&mut h);
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
            .hash(&mut h);
        h.finish()
    }

    /// 默认产物名（5.2e 双臂：compliance 态带 `aigc_` 前缀文件名约定，
    /// 非 compliance 态保持既有 `img_` 形态——行为零漂移）。
    #[cfg(feature = "compliance")]
    fn default_filename(prompt: &str) -> String {
        format!("aigc_img_{:x}.png", Self::prompt_hash(prompt))
    }

    #[cfg(not(feature = "compliance"))]
    fn default_filename(prompt: &str) -> String {
        format!("img_{:x}.png", Self::prompt_hash(prompt))
    }

    /// 请求 + 解码 + （compliance 态）AIGC 显式标识注入 + 落盘的公共执行体
    /// （execute 与测试共用）。
    ///
    /// 返回 `(路径, 字节数, aigc_marked)`——`aigc_marked=true` = tEXt 元数据
    /// 标记已注入；`false` = 注入跳过（非 compliance 态恒 false；compliance
    /// 态 = 非 PNG/畸形载荷诚实跳过，文件名/文字提示两通道仍生效）。
    async fn run(
        &self,
        prompt: &str,
        size: Option<String>,
        rel: PathBuf,
        output_dir: &Path,
    ) -> Result<(PathBuf, usize, bool), String> {
        let request = nemesis_providers::images::ImageRequest {
            model: self.model.clone(),
            prompt: prompt.to_string(),
            size,
        };
        let result = nemesis_providers::images::generate_image(
            &self.api_base,
            &self.api_key,
            &request,
            self.timeout_secs,
        )
        .await?;

        let bytes = base64::engine::general_purpose::STANDARD
            .decode(result.b64_json.trim())
            .map_err(|e| format!("b64 解码失败: {e}"))?;
        if bytes.is_empty() {
            return Err("图像字节为空".to_string());
        }
        #[cfg(feature = "compliance")]
        let (bytes, aigc_marked) = match super::image_gen_tool::aigc::inject_text_chunk(&bytes) {
            Some(marked) => (marked, true),
            None => (bytes, false),
        };
        #[cfg(not(feature = "compliance"))]
        let aigc_marked = false;
        let out_path = output_dir.join(&rel);
        if let Some(parent) = out_path.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            return Err(format!("创建输出目录失败: {e}"));
        }
        std::fs::write(&out_path, &bytes).map_err(|e| format!("写入图像文件失败: {e}"))?;
        Ok((out_path, bytes.len(), aigc_marked))
    }
}

#[async_trait::async_trait]
impl nemesis_agent::r#loop::Tool for GenerateImageTool {
    fn description(&self) -> String {
        "Generate an image from a text prompt via the configured image model \
         (OpenAI-compatible images/generations endpoint). Saves the PNG under \
         your session's images/ directory (session-scoped asset home, not the \
         workspace root) and returns its path and size — use that path for \
         later reference (do not expect image bytes back)."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "prompt": {
                    "type": "string",
                    "description": "What to draw (text description of the image)"
                },
                "size": {
                    "type": "string",
                    "description": "Image size like \"1024x1024\" (optional; endpoint default if omitted)"
                },
                "output": {
                    "type": "string",
                    "description": "Relative filename under your session's images/ directory, e.g. \"mockups/login.png\" (optional; auto name if omitted). Absolute paths and '..' are rejected."
                }
            },
            "required": ["prompt"]
        })
    }

    async fn execute(&self, args: &str, context: &RequestContext) -> Result<String, String> {
        let parsed: serde_json::Value =
            serde_json::from_str(args).map_err(|e| format!("args 非 JSON: {e}"))?;
        let Some(prompt) = parsed.get("prompt").and_then(|v| v.as_str()) else {
            return Err("missing 'prompt' argument".to_string());
        };
        let size = parsed
            .get("size")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let rel = match parsed.get("output").and_then(|v| v.as_str()) {
            Some(o) => Self::sanitize_rel(o).ok_or_else(|| {
                "非法 output 路径：只接受 images/ 目录内的相对文件路径（拒绝绝对路径与 '..'）"
                    .to_string()
            })?,
            None => PathBuf::from(Self::default_filename(prompt)),
        };

        let output_dir = self.output_root(&context.session_key);
        // `_aigc_marked` 下划线绑定：裁剪态该值恒 false 且不被读取（下划线
        // 前缀抑制 unused 警告，绑定本身仍可正常使用——cfg 门内读取它）。
        let (out_path, n_bytes, _aigc_marked) = self.run(prompt, size, rel, &output_dir).await?;

        // 用量日志（不接计价——图像端点计价口径与 LLM 价目表不同源，
        // 只记次数 + 模型 + 字节数，供日志侧聚合）。
        tracing::info!(
            tool = "generate_image",
            model = %self.model,
            bytes = n_bytes,
            path = %out_path.to_string_lossy(),
            "image generated"
        );

        // 结果只回路径 + 元数据，不回传字节（LLM 上下文承载不了图像字节；
        // 多模态验收走资产通道按路径读）。mut 只被下方 compliance 块消费
        //（AIGC 投影字段写入）——裁剪态（默认关 opt-in）恒直通，cfg_attr
        // 精准豁免避免 unused_mut 假警。
        #[cfg_attr(not(feature = "compliance"), allow(unused_mut))]
        let mut meta = serde_json::json!({
            "path": out_path.to_string_lossy(),
            "bytes": n_bytes,
            "model": self.model,
            "size": parsed.get("size").and_then(|v| v.as_str()).unwrap_or("endpoint-default"),
        });
        // 5.2e 文字提示通道（元数据标记结果如实投影；LLM 转述给用户即
        // 显式告知「AI 生成」）。裁剪态整块不编译 = 无注记（机制缺席语义）。
        #[cfg(feature = "compliance")]
        {
            meta["aigc_marked"] = serde_json::Value::Bool(_aigc_marked);
            meta["aigc_notice"] = serde_json::Value::String(
                "AI 生成图像（AIGC 显式标识：文件名 aigc_ 前缀 + PNG 元数据标记；非 PNG 载荷元数据标记跳过）"
                    .to_string(),
            );
        }
        Ok(meta.to_string())
    }
}

#[cfg(test)]
mod tests;

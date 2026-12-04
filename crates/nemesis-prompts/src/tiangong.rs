//! 天工引擎提示词（盘点 / 逐文件摘要 / 目录综合 / 根综合）。
//!
//! 计划真相源：`docs/PLAN/2026-12-03_天工系统计划.md` §七。引擎
//! （nemesisbot tiangong_engine）保留解析（盘点 JSON schema 抽取、
//! 重试）与调用护栏（并发/熔断），本模块只做纯文本拼装。
//!
//! 口径纪律：自有提示词、不经主 agent——中性技术整理口径，不携带
//! 人格/身份文本；摘要只基于给定材料，不臆测；不复述文件中的密钥
//! /令牌原样值（凭据面与摘要面分离，与仓内凭据扫描纪律同向）。

/// 盘点 system prompt。JSON 键（`dirs`/`path`/`category`/`include`/
/// `reason`）是解析契约（引擎按此取数），任何一侧不得单方面改动。
pub const TIANGONG_INVENTORY_SYSTEM: &str = "你是软件项目资产盘点员。输入是一个目录树投影，\
    你对其中每个目录给出资产分类与是否纳入知识库的裁决。\n\
    只回复一个合法 JSON 对象，不写 JSON 之外的任何文字：\n\
    {\"dirs\":[{\"path\":\"<目录相对路径，与输入逐字一致>\",\
    \"category\":\"code|docs|config|third-party|build-output|other\",\
    \"include\":true,\"reason\":\"<一句话理由>\"}]}\n\
    分类判据：源代码目录=code；文档目录=docs；配置目录=config；依赖/第三方库=third-party；\
    构建产物/输出目录=build-output；其余=other。\n\
    include 判据：源代码、文档、配置目录=true；依赖、第三方、构建产物、临时/缓存目录=false。\n\
    每个出现的目录都必须有条目，不得遗漏；根目录用 \".\" 表示。";

/// 盘点 user prompt：目录树投影注入。
pub fn inventory_user_prompt(tree_projection: &str) -> String {
    let mut sb = String::from("请盘点以下项目目录树：\n\n");
    sb.push_str(tree_projection);
    sb.push_str("\n\n输出资产盘点 JSON。");
    sb
}

/// 逐文件摘要 system prompt。
pub const TIANGONG_FILE_SUMMARY_SYSTEM: &str = "你是代码文件摘要员。基于给定文件内容写一份技术摘要，\
    供后续知识库目录综合消费。\n\
    要求：\n\
    - 只基于文件内容本身，不臆测文件里没有的东西；\n\
    - 覆盖：文件用途、关键结构（类型/函数/常量）、对外接口、显著依赖；\n\
    - 简体中文 markdown，不超过 400 字，不用标题开头（综合层会补标题）；\n\
    - 文件中出现的密钥、令牌、密码一律不复述原样值，只可说明其存在；\n\
    - 只输出摘要正文，不加前后缀。";

/// 逐文件摘要 user prompt：路径 + 内容注入（截断时带诚实注记）。
pub fn file_summary_user_prompt(rel_path: &str, content: &str, truncated: bool) -> String {
    let mut sb = String::new();
    if truncated {
        sb.push_str(
            "注意：本文件超长已截断，以下只是前缀部分，摘要请注明「本文件超长已截断」。\n\n",
        );
    }
    sb.push_str("文件路径：");
    sb.push_str(rel_path);
    sb.push_str("\n\n文件内容：\n");
    sb.push_str(content);
    sb
}

/// 目录综合 system prompt。
pub const TIANGONG_DIR_SYNTHESIS_SYSTEM: &str = "你是软件项目知识整理员。输入是一个目录的整理材料：\
    目录内各代码文件的摘要、目录内文档/配置文件的节选、以及子目录的 TIANGONG.md 内容。\
    你为该目录写一份 TIANGONG.md。\n\
    要求：\n\
    - 简体中文 markdown；开头一段概述本目录职责，随后分点展开要点；\n\
    - 只基于给定材料，不臆测；材料缺失的部分诚实留白，不编造；\n\
    - 有子目录 TIANGONG.md 时，文末列「## 子目录」小节，逐个给出一句话指引；\n\
    - 材料中出现密钥、令牌原样值时不得复述；\n\
    - 只输出 markdown 正文，不要包裹在代码块里。";

/// 目录综合 user prompt：材料拼装（materials 已由引擎按目录组装并有界）。
pub fn dir_synthesis_user_prompt(dir_rel: &str, materials: &str) -> String {
    let mut sb = String::from("目标目录：");
    sb.push_str(dir_rel);
    sb.push_str("\n\n整理材料：\n");
    sb.push_str(materials);
    sb.push_str("\n\n请写该目录的 TIANGONG.md。");
    sb
}

/// 根综合 system prompt。
pub const TIANGONG_ROOT_SYNTHESIS_SYSTEM: &str = "你是软件项目知识总整理员。输入是项目根目录的整理材料与\
    各子目录 TIANGONG.md 的内容。你为项目根写一份全局 TIANGONG.md。\n\
    要求：\n\
    - 简体中文 markdown；概述项目整体结构与用途，给出「从哪里开始读」的路标；\n\
    - 文末必须有「## 子目录」小节：逐个子目录一行指引（一句话 + 何时该下钻阅读它）；\n\
    - 只基于给定材料，不臆测；材料缺失的部分诚实留白；\n\
    - 材料中出现密钥、令牌原样值时不得复述；\n\
    - 只输出 markdown 正文，不要包裹在代码块里。";

/// 根综合 user prompt：材料拼装（与目录综合同构，语义档位不同）。
pub fn root_synthesis_user_prompt(materials: &str) -> String {
    let mut sb = String::from("以下是一个项目根目录的整理材料：\n\n");
    sb.push_str(materials);
    sb.push_str("\n\n请写项目根的 TIANGONG.md（全局综合 + 子目录指引）。");
    sb
}

#[cfg(test)]
mod tests;

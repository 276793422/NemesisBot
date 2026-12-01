//! BUG-20261201-166：skill_manage create 面列表可见性形态闸。
//!
//! create 是新技能目录出生点：名字必须过扫描闸同源形态检查
//! （kebab），否则装上即僵尸（skills_list/skills_info 永不可见）。
//! patch 等存量目录动作不加闸（既有行为不变）——本文件同时钉住该分工。

use crate::context::RequestContext;
use crate::r#loop::Tool;
use crate::loop_tools::memory_skills::SkillManageTool;
use serde_json::json;

fn ctx() -> RequestContext {
    RequestContext::new(
        "web",
        "chat-shape",
        "user-shape",
        "agent:main:session:shape",
    )
}

fn manage_tool(dir: &std::path::Path) -> SkillManageTool {
    SkillManageTool::new(dir.to_string_lossy().to_string(), None, false)
}

const BODY: &str = "---\nname: placeholder\ndescription: test skill\n---\nbody";

#[tokio::test]
async fn create_rejects_shape_incompatible_name() {
    let dir = tempfile::tempdir().unwrap();
    let tool = manage_tool(dir.path());
    for bad in ["my_skill", "我的技能", "my.skill"] {
        let args = json!({"action": "create", "name": bad, "content": BODY}).to_string();
        let err = tool.execute(&args, &ctx()).await.unwrap_err();
        assert!(
            err.contains(bad) && !err.contains("content"),
            "create 应在内容消费前被形态闸拦截: {bad} -> {err}"
        );
    }
}

#[tokio::test]
async fn create_accepts_kebab_name_and_lands_visible() {
    let dir = tempfile::tempdir().unwrap();
    let tool = manage_tool(dir.path());
    let args = json!({"action": "create", "name": "my-skill", "content": BODY}).to_string();
    let out = tool.execute(&args, &ctx()).await.unwrap();
    assert!(out.contains("created"), "kebab 形态应创建成功: {out}");
    // 落盘目录存在且与扫描闸同源可见（名字形态即 kebab）
    let skill_md = dir.path().join("skills").join("my-skill").join("SKILL.md");
    assert!(skill_md.exists(), "SKILL.md 应落盘: {}", skill_md.display());
}

#[tokio::test]
async fn patch_on_existing_dir_keeps_identifier_only_gate() {
    // 存量目录（扫描闸之外的形态，如手建 my_skill）仍可 patch/delete——
    // 形态闸只管新目录出生点，不改变既有目录的可达动作面。
    let dir = tempfile::tempdir().unwrap();
    let skills = dir.path().join("skills").join("my_skill");
    std::fs::create_dir_all(&skills).unwrap();
    std::fs::write(skills.join("SKILL.md"), "original").unwrap();
    let tool = manage_tool(dir.path());
    let args =
        json!({"action": "patch", "name": "my_skill", "old": "", "new": "-appended"}).to_string();
    let out = tool.execute(&args, &ctx()).await.unwrap();
    assert!(
        out.contains("updated"),
        "存量目录 patch 不应被形态闸拦: {out}"
    );
}

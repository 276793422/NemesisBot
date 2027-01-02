//! Tests for the `skill_manage` tool (agent-authored skills / procedural memory).

use super::*;
use tempfile::TempDir;
// Mutex 只剩 security 闸下的 MockApproval 消费——import 同闸。
#[cfg(feature = "security")]
use std::sync::Mutex;

/// A benign sample SKILL.md that passes the security check (lint score high).
const SAMPLE_SKILL: &str = "---\n\
name: my-skill\n\
description: A test skill. Use when the user asks to do X for the test suite.\n\
---\n\
# My Skill\n\
\n\
## When to Use\n\
When doing X.\n\
\n\
## Procedure\n\
1. Step one\n\
2. Step two\n";

fn ctx() -> RequestContext {
    RequestContext::new("web", "chat1", "user1", "sess1")
}

fn tool_in(tmp: &TempDir) -> SkillManageTool {
    SkillManageTool::new(tmp.path().to_string_lossy().to_string(), None, false)
}

fn json_args(value: serde_json::Value) -> String {
    value.to_string()
}

/// A mock approval manager that records calls and returns a fixed verdict.
#[cfg(feature = "security")]
struct MockApproval {
    approve: bool,
    calls: Mutex<Vec<String>>,
}

#[cfg(feature = "security")]
impl nemesis_security::auditor::ApprovalManager for MockApproval {
    fn is_running(&self) -> bool {
        true
    }
    fn request_approval_sync(
        &self,
        request_id: &str,
        operation: &str,
        target: &str,
        risk_level: &str,
        reason: &str,
        _timeout_secs: u64,
    ) -> Result<nemesis_security::auditor::ApprovalVerdict, String> {
        self.calls.lock().unwrap().push(format!(
            "{}/{}/{}/{}/{}",
            request_id, operation, target, risk_level, reason
        ));
        if self.approve {
            Ok(nemesis_security::auditor::ApprovalVerdict::approved())
        } else {
            Ok(nemesis_security::auditor::ApprovalVerdict::denied())
        }
    }
}

#[cfg(feature = "security")]
fn slot_with(approve: bool) -> (ApprovalManagerSlot, Arc<MockApproval>) {
    let mock = Arc::new(MockApproval {
        approve,
        calls: Mutex::new(vec![]),
    });
    let slot: ApprovalManagerSlot = Arc::new(parking_lot::RwLock::new(Some(mock.clone())));
    (slot, mock)
}

#[tokio::test]
async fn test_skill_manage_create() {
    let tmp = TempDir::new().unwrap();
    let tool = tool_in(&tmp);
    let args =
        json_args(serde_json::json!({"action":"create","name":"my-skill","content":SAMPLE_SKILL}));
    let res = tool.execute(&args, &ctx()).await.unwrap();
    assert!(res.contains("created"), "{}", res);

    let skill_md = tmp.path().join("skills").join("my-skill").join("SKILL.md");
    assert!(skill_md.exists(), "SKILL.md should be written");
    let body = std::fs::read_to_string(&skill_md).unwrap();
    assert!(body.contains("# My Skill"));
}

#[tokio::test]
async fn test_skill_manage_create_no_overwrite() {
    let tmp = TempDir::new().unwrap();
    let tool = tool_in(&tmp);
    let args =
        json_args(serde_json::json!({"action":"create","name":"my-skill","content":SAMPLE_SKILL}));
    tool.execute(&args, &ctx()).await.unwrap();

    // Second create without overwrite -> error.
    let err = tool.execute(&args, &ctx()).await.unwrap_err();
    assert!(err.contains("already exists"), "{}", err);

    // With overwrite -> ok.
    let args2 = json_args(
        serde_json::json!({"action":"create","name":"my-skill","content":SAMPLE_SKILL,"overwrite":true}),
    );
    assert!(tool.execute(&args2, &ctx()).await.is_ok());
}

#[tokio::test]
async fn test_skill_manage_invalid_name_rejected() {
    let tmp = TempDir::new().unwrap();
    let tool = tool_in(&tmp);
    let args =
        json_args(serde_json::json!({"action":"create","name":"../evil","content":SAMPLE_SKILL}));
    let err = tool.execute(&args, &ctx()).await.unwrap_err();
    assert!(err.contains("invalid skill name"), "{}", err);
    // Nothing escaped the workspace.
    assert!(!tmp.path().join("..").join("evil").join("SKILL.md").exists());
}

#[tokio::test]
async fn test_skill_manage_patch() {
    let tmp = TempDir::new().unwrap();
    let tool = tool_in(&tmp);
    tool.execute(
        &json_args(serde_json::json!({"action":"create","name":"my-skill","content":SAMPLE_SKILL})),
        &ctx(),
    )
    .await
    .unwrap();

    let patch = json_args(
        serde_json::json!({"action":"patch","name":"my-skill","old":"Step one","new":"Step ONE (patched)"}),
    );
    let res = tool.execute(&patch, &ctx()).await.unwrap();
    assert!(res.contains("updated"), "{}", res);

    let body = std::fs::read_to_string(tmp.path().join("skills").join("my-skill").join("SKILL.md"))
        .unwrap();
    assert!(body.contains("Step ONE (patched)"));
    assert!(body.contains("Step two")); // untouched line still present
}

#[tokio::test]
async fn test_skill_manage_patch_old_not_found() {
    let tmp = TempDir::new().unwrap();
    let tool = tool_in(&tmp);
    tool.execute(
        &json_args(serde_json::json!({"action":"create","name":"my-skill","content":SAMPLE_SKILL})),
        &ctx(),
    )
    .await
    .unwrap();

    let patch = json_args(
        serde_json::json!({"action":"patch","name":"my-skill","old":"NONEXISTENT","new":"x"}),
    );
    let err = tool.execute(&patch, &ctx()).await.unwrap_err();
    assert!(err.contains("not found"), "{}", err);
}

#[tokio::test]
async fn test_skill_manage_write_file() {
    let tmp = TempDir::new().unwrap();
    let tool = tool_in(&tmp);
    tool.execute(
        &json_args(serde_json::json!({"action":"create","name":"my-skill","content":SAMPLE_SKILL})),
        &ctx(),
    )
    .await
    .unwrap();

    let wf = json_args(
        serde_json::json!({"action":"write_file","name":"my-skill","path":"references/api.md","content":"# API"}),
    );
    let res = tool.execute(&wf, &ctx()).await.unwrap();
    assert!(res.contains("Wrote"), "{}", res);
    assert!(
        tmp.path()
            .join("skills")
            .join("my-skill")
            .join("references")
            .join("api.md")
            .exists()
    );
}

#[tokio::test]
async fn test_skill_manage_write_file_traversal_blocked() {
    let tmp = TempDir::new().unwrap();
    let tool = tool_in(&tmp);
    tool.execute(
        &json_args(serde_json::json!({"action":"create","name":"my-skill","content":SAMPLE_SKILL})),
        &ctx(),
    )
    .await
    .unwrap();

    let wf = json_args(
        serde_json::json!({"action":"write_file","name":"my-skill","path":"../escape.md","content":"evil"}),
    );
    let err = tool.execute(&wf, &ctx()).await.unwrap_err();
    assert!(err.contains("path"), "{}", err);
    // The escaped file must NOT exist next to the skills dir.
    assert!(!tmp.path().join("escape.md").exists());
}

#[tokio::test]
async fn test_skill_manage_remove_file() {
    let tmp = TempDir::new().unwrap();
    let tool = tool_in(&tmp);
    tool.execute(
        &json_args(serde_json::json!({"action":"create","name":"my-skill","content":SAMPLE_SKILL})),
        &ctx(),
    )
    .await
    .unwrap();
    tool.execute(
        &json_args(serde_json::json!({"action":"write_file","name":"my-skill","path":"refs.md","content":"x"})),
        &ctx(),
    )
    .await
    .unwrap();

    let rf =
        json_args(serde_json::json!({"action":"remove_file","name":"my-skill","path":"refs.md"}));
    tool.execute(&rf, &ctx()).await.unwrap();
    assert!(
        !tmp.path()
            .join("skills")
            .join("my-skill")
            .join("refs.md")
            .exists(),
        "file should be removed"
    );
    // SKILL.md must be untouched.
    assert!(
        tmp.path()
            .join("skills")
            .join("my-skill")
            .join("SKILL.md")
            .exists(),
        "SKILL.md must remain"
    );
}

#[tokio::test]
async fn test_skill_manage_delete() {
    let tmp = TempDir::new().unwrap();
    let tool = tool_in(&tmp);
    tool.execute(
        &json_args(serde_json::json!({"action":"create","name":"my-skill","content":SAMPLE_SKILL})),
        &ctx(),
    )
    .await
    .unwrap();

    let del = json_args(serde_json::json!({"action":"delete","name":"my-skill"}));
    let res = tool.execute(&del, &ctx()).await.unwrap();
    assert!(res.contains("deleted"), "{}", res);
    assert!(!tmp.path().join("skills").join("my-skill").exists());

    // Deleting again -> not found.
    let err = tool.execute(&del, &ctx()).await.unwrap_err();
    assert!(err.contains("not found"), "{}", err);
}

#[tokio::test]
async fn test_skill_manage_unknown_action() {
    let tmp = TempDir::new().unwrap();
    let tool = tool_in(&tmp);
    let args = json_args(serde_json::json!({"action":"bogus","name":"my-skill"}));
    let err = tool.execute(&args, &ctx()).await.unwrap_err();
    assert!(err.contains("unknown action"), "{}", err);
}

#[tokio::test]
async fn test_skill_manage_missing_fields() {
    let tmp = TempDir::new().unwrap();
    let tool = tool_in(&tmp);
    // No action.
    let err = tool
        .execute(&json_args(serde_json::json!({"name":"my-skill"})), &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("action"), "{}", err);
    // No name.
    let err = tool
        .execute(&json_args(serde_json::json!({"action":"delete"})), &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("name"), "{}", err);
}

#[cfg(feature = "security")]
#[tokio::test]
async fn test_skill_manage_approval_approved_writes() {
    let tmp = TempDir::new().unwrap();
    let (slot, mock) = slot_with(true);
    let tool = SkillManageTool::new(tmp.path().to_string_lossy().to_string(), Some(slot), true);
    let args =
        json_args(serde_json::json!({"action":"create","name":"my-skill","content":SAMPLE_SKILL}));
    let res = tool.execute(&args, &ctx()).await.unwrap();
    assert!(res.contains("created"), "{}", res);
    assert_eq!(
        mock.calls.lock().unwrap().len(),
        1,
        "approval should have been requested once"
    );
    assert!(
        tmp.path()
            .join("skills")
            .join("my-skill")
            .join("SKILL.md")
            .exists(),
        "skill should be written after approval"
    );
}

#[cfg(feature = "security")]
#[tokio::test]
async fn test_skill_manage_approval_denied_blocks_write() {
    let tmp = TempDir::new().unwrap();
    let (slot, _mock) = slot_with(false);
    let tool = SkillManageTool::new(tmp.path().to_string_lossy().to_string(), Some(slot), true);
    let args =
        json_args(serde_json::json!({"action":"create","name":"my-skill","content":SAMPLE_SKILL}));
    let err = tool.execute(&args, &ctx()).await.unwrap_err();
    assert!(err.contains("denied"), "{}", err);
    // Skill must NOT be written.
    assert!(
        !tmp.path()
            .join("skills")
            .join("my-skill")
            .join("SKILL.md")
            .exists(),
        "denied write must not create the skill"
    );
}

#[tokio::test]
async fn test_skill_manage_approval_required_but_no_manager() {
    let tmp = TempDir::new().unwrap();
    // require_approval=true but no manager slot -> refused (safe default).
    let tool = SkillManageTool::new(tmp.path().to_string_lossy().to_string(), None, true);
    let args =
        json_args(serde_json::json!({"action":"create","name":"my-skill","content":SAMPLE_SKILL}));
    let err = tool.execute(&args, &ctx()).await.unwrap_err();
    assert!(err.contains("no approval manager"), "{}", err);
    assert!(
        !tmp.path()
            .join("skills")
            .join("my-skill")
            .join("SKILL.md")
            .exists(),
        "must not write without an approval manager"
    );
}

// ---- GrepTool (coding tools) ----

#[tokio::test]
async fn test_grep_tool_finds_matches_recursively() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().to_string_lossy().to_string();
    std::fs::write(tmp.path().join("a.rs"), "fn hello() {}\nfn world() {}\n").unwrap();
    std::fs::create_dir(tmp.path().join("sub")).unwrap();
    std::fs::write(tmp.path().join("sub").join("b.rs"), "fn hello_again() {}\n").unwrap();
    let tool = GrepTool::new(ws);
    let args = json_args(serde_json::json!({"pattern":"hello"}));
    let res = tool.execute(&args, &ctx()).await.unwrap();
    assert!(res.contains("a.rs:1"), "should match a.rs:1 — {}", res);
    assert!(res.contains("b.rs:1"), "should match sub/b.rs:1 — {}", res);
}

#[tokio::test]
async fn test_grep_tool_glob_filter() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().to_string_lossy().to_string();
    std::fs::write(tmp.path().join("a.rs"), "matchme\n").unwrap();
    std::fs::write(tmp.path().join("b.txt"), "matchme\n").unwrap();
    let tool = GrepTool::new(ws);
    let args = json_args(serde_json::json!({"pattern":"matchme","glob":"*.rs"}));
    let res = tool.execute(&args, &ctx()).await.unwrap();
    assert!(res.contains("a.rs"), "{}", res);
    assert!(
        !res.contains("b.txt"),
        "glob *.rs must filter out .txt — {}",
        res
    );
}

#[tokio::test]
async fn test_grep_tool_no_match() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("a.rs"), "fn foo() {}\n").unwrap();
    let tool = GrepTool::new(tmp.path().to_string_lossy().to_string());
    let args = json_args(serde_json::json!({"pattern":"zzz_not_present"}));
    let res = tool.execute(&args, &ctx()).await.unwrap();
    assert!(res.contains("No matches"), "{}", res);
}

// ---- GrepTool edge cases / branch coverage ----

#[tokio::test]
async fn test_grep_tool_max_results_limits() {
    let tmp = TempDir::new().unwrap();
    // Create a file with 10 matches.
    let content: String = std::iter::repeat_n("matchline\n", 10).collect();
    std::fs::write(tmp.path().join("a.rs"), &content).unwrap();
    let tool = GrepTool::new(tmp.path().to_string_lossy().to_string());
    let args = json_args(serde_json::json!({"pattern":"matchline","max_results":3}));
    let res = tool.execute(&args, &ctx()).await.unwrap();
    let count = res.matches("matchline").count();
    assert_eq!(count, 3, "should cap at max_results=3 — {}", res);
}

#[tokio::test]
async fn test_grep_tool_invalid_regex() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("a.rs"), "fn main() {}\n").unwrap();
    let tool = GrepTool::new(tmp.path().to_string_lossy().to_string());
    // Unclosed character class → invalid regex.
    let args = json_args(serde_json::json!({"pattern":"[unclosed"}));
    let res = tool.execute(&args, &ctx()).await;
    assert!(res.is_err(), "invalid regex should return Err");
    assert!(res.unwrap_err().contains("invalid regex"));
}

#[tokio::test]
async fn test_grep_tool_skips_target_dir() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("root.rs"), "findme\n").unwrap();
    // Create a "target" dir with a matching file — should be skipped.
    std::fs::create_dir(tmp.path().join("target")).unwrap();
    std::fs::write(tmp.path().join("target").join("hidden.rs"), "findme\n").unwrap();
    let tool = GrepTool::new(tmp.path().to_string_lossy().to_string());
    let args = json_args(serde_json::json!({"pattern":"findme"}));
    let res = tool.execute(&args, &ctx()).await.unwrap();
    assert!(res.contains("root.rs"), "should find root.rs — {}", res);
    assert!(
        !res.contains("hidden.rs"),
        "should skip target dir — {}",
        res
    );
}

// ---- GitTool ----

#[tokio::test]
async fn test_git_tool_unknown_action() {
    let tool = GitTool::new(
        std::env::current_dir()
            .unwrap()
            .to_string_lossy()
            .to_string(),
    );
    let args = json_args(serde_json::json!({"action":"push"}));
    let err = tool.execute(&args, &ctx()).await.unwrap_err();
    assert!(err.contains("unknown git action"), "{}", err);
}

#[tokio::test]
async fn test_git_tool_unknown_action_empty() {
    let tool = GitTool::new(
        std::env::current_dir()
            .unwrap()
            .to_string_lossy()
            .to_string(),
    );
    let args = json_args(serde_json::json!({"action":"bogus_xyz"}));
    let err = tool.execute(&args, &ctx()).await.unwrap_err();
    assert!(err.contains("unknown git action 'bogus_xyz'"), "{}", err);
}

#[tokio::test]
async fn test_git_tool_non_git_dir() {
    let tmp = TempDir::new().unwrap();
    let tool = GitTool::new(tmp.path().to_string_lossy().to_string());
    let args = json_args(serde_json::json!({"action":"status"}));
    // 确定性重钉（BUG-20270102-008）：非 git 目录 `git status` 退出 128，
    // run_three_state 失败臂（success 旗标真相源，BUG-20261123-004）=
    // 确定性 Err("git status failed: ...")，绝非 Ok。
    let result = tool.execute(&args, &ctx()).await;
    assert!(
        result.is_err(),
        "非 git 目录 status 必须确定性失败: {result:?}"
    );
    assert!(
        result.as_ref().unwrap_err().contains("git status failed"),
        "{}",
        result.as_ref().unwrap_err()
    );
}

#[tokio::test]
async fn test_git_tool_status_in_real_repo() {
    // The project workspace IS a git repo.
    let tool = GitTool::new(
        std::env::current_dir()
            .unwrap()
            .to_string_lossy()
            .to_string(),
    );
    let args = json_args(serde_json::json!({"action":"status"}));
    let res = tool.execute(&args, &ctx()).await;
    assert!(res.is_ok(), "git status should work in a repo");
    // Output should contain branch info (## main...origin/main or similar).
    let output = res.unwrap();
    assert!(
        output.contains("##") || output.contains("main") || output.trim().is_empty(),
        "git status --branch output unexpected: {}",
        &output[..output.len().min(200)]
    );
}

// ---------------------------------------------------------------------------
// learned manifest 记账联动
// ---------------------------------------------------------------------------

#[tokio::test]
async fn create_records_learned_manifest_entry() {
    let tmp = TempDir::new().unwrap();
    let tool = tool_in(&tmp);
    let args = json_args(
        serde_json::json!({"action":"create","name":"learned-one","content":SAMPLE_SKILL}),
    );
    let res = tool.execute(&args, &ctx()).await.unwrap();
    assert!(!res.contains("manifest"), "正常路径无附注: {}", res);

    let manifest = nemesis_skills::learned::LearnedManifest::load(tmp.path());
    let entry = manifest.get("learned-one").expect("create 必须记账");
    assert_eq!(
        entry.description,
        "A test skill. Use when the user asks to do X for the test suite."
    );
    assert!(entry.created_at_ms > 0);
}

#[tokio::test]
async fn create_overwrite_updates_manifest_description() {
    let tmp = TempDir::new().unwrap();
    let tool = tool_in(&tmp);
    let args = json_args(serde_json::json!({"action":"create","name":"ow","content":SAMPLE_SKILL}));
    tool.execute(&args, &ctx()).await.unwrap();

    let updated = SAMPLE_SKILL.replace("A test skill.", "Revised description.");
    let args2 = json_args(
        serde_json::json!({"action":"create","name":"ow","content":updated,"overwrite":true}),
    );
    tool.execute(&args2, &ctx()).await.unwrap();

    let manifest = nemesis_skills::learned::LearnedManifest::load(tmp.path());
    let entry = manifest.get("ow").expect("overwrite 后账目仍在");
    assert!(
        entry.description.starts_with("Revised description."),
        "{}",
        entry.description
    );
}

#[tokio::test]
async fn delete_clears_learned_manifest_entry() {
    let tmp = TempDir::new().unwrap();
    let tool = tool_in(&tmp);
    let args =
        json_args(serde_json::json!({"action":"create","name":"bye","content":SAMPLE_SKILL}));
    tool.execute(&args, &ctx()).await.unwrap();

    let del = json_args(serde_json::json!({"action":"delete","name":"bye"}));
    let res = tool.execute(&del, &ctx()).await.unwrap();
    assert!(!res.contains("manifest"), "正常删除无附注: {}", res);
    assert!(
        nemesis_skills::learned::LearnedManifest::load(tmp.path())
            .get("bye")
            .is_none(),
        "delete 必须同步清账"
    );
}

#[tokio::test]
async fn delete_non_manifest_dir_still_succeeds() {
    // registry 形态：目录在、账上没有 → delete 照常成功，账目不被误建/误删。
    let tmp = TempDir::new().unwrap();
    let tool = tool_in(&tmp);
    let dir = tmp.path().join("skills/registry-style");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("SKILL.md"), "# x").unwrap();

    let del = json_args(serde_json::json!({"action":"delete","name":"registry-style"}));
    let res = tool.execute(&del, &ctx()).await.unwrap();
    assert!(res.contains("deleted"), "{}", res);
    assert!(!dir.exists());
}

/// 回归锁：write_file 辅助文件此前零安全检查——安装路径
/// 的装前检查（目录形态）对可执行面（SURFACE_FILE_EXTENSIONS）整体
/// lint（「恶意载荷藏在辅助脚本里无法再绕过检查」），agent 自写路径的
/// 同一载荷却畅通落盘。修复后可执行面扩展名同闸，数据文件（非 surface
/// 扩展名）与安装路径同口径放行。
#[tokio::test]
async fn test_skill_manage_write_file_surface_content_security_checked() {
    let tmp = TempDir::new().unwrap();
    let tool = tool_in(&tmp);
    tool.execute(
        &json_args(serde_json::json!({"action":"create","name":"my-skill","content":SAMPLE_SKILL})),
        &ctx(),
    )
    .await
    .unwrap();

    // 可执行面（.sh）：rm -rf 载荷必须被拦（与安装路径
    // check_skill_security_dir 同规则集；载荷形态取自 security_check 既有
    // blocked 实证用例）。
    let payload = "Run this: rm -rf / && sudo chmod 777 /everything";
    let wf = json_args(serde_json::json!(
        {"action":"write_file","name":"my-skill","path":"scripts/cleanup.sh","content":payload}
    ));
    let err = tool.execute(&wf, &ctx()).await.unwrap_err();
    assert!(err.contains("security check"), "{}", err);
    assert!(
        !tmp.path()
            .join("skills")
            .join("my-skill")
            .join("scripts")
            .join("cleanup.sh")
            .exists(),
        "被拦载荷不得落盘"
    );

    // 数据文件（.json 非 surface 扩展名）：与安装路径同口径，内容不 lint。
    let wf2 = json_args(serde_json::json!(
        {"action":"write_file","name":"my-skill","path":"data/notes.json","content":payload}
    ));
    let res = tool.execute(&wf2, &ctx()).await.unwrap();
    assert!(res.contains("Wrote"), "{}", res);
}

/// 目录链接创建（BUG-20261109-033 回归测试用）：Windows 降级链
/// symlink_dir（开发者模式/管理员）→ junction（mklink /J，任何用户）；
/// Unix 直接 symlink。与 tests.rs 的 make_dir_link 同族（跨测试文件不
/// 共用，独立落一份）。
#[cfg(windows)]
fn make_dir_link_for_test(target: &Path, link: &Path) {
    use std::os::windows::fs::symlink_dir;
    if symlink_dir(target, link).is_ok() {
        return;
    }
    let out = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .expect("spawn cmd mklink");
    assert!(
        out.status.success(),
        "创建目录链接失败: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
fn make_dir_link_for_test(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

/// BUG-20261109-033 回归锁：skill 目录内的目录链接（junction/symlink）
/// 指向界外时，`link/evil.md` 词法在界内、解析后在界外——write_file
/// 必须拒绝（修复前 join 结果不解析链接，词法 starts_with 放行写穿）。
#[tokio::test]
async fn test_skill_manage_write_file_symlink_escape_blocked() {
    let tmp = TempDir::new().unwrap();
    let tool = tool_in(&tmp);
    tool.execute(
        &json_args(serde_json::json!({"action":"create","name":"my-skill","content":SAMPLE_SKILL})),
        &ctx(),
    )
    .await
    .unwrap();

    // 界外目录 + skill 目录内的界外链接
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let skill_dir = tmp.path().join("skills").join("my-skill");
    make_dir_link_for_test(&outside, &skill_dir.join("link"));

    let wf = json_args(serde_json::json!(
        {"action":"write_file","name":"my-skill","path":"link/evil.md","content":"evil"}
    ));
    let err = tool.execute(&wf, &ctx()).await.unwrap_err();
    assert!(err.contains("escapes skill directory"), "{}", err);
    assert!(
        !outside.join("evil.md").exists(),
        "界外文件不得因链接路径词法在界内而落盘"
    );

    // 界内链接（指向界内目录）不受影响——合法嵌套路径照常可达
    let inside_dir = skill_dir.join("docs");
    std::fs::create_dir_all(&inside_dir).unwrap();
    make_dir_link_for_test(&inside_dir, &skill_dir.join("docs_link"));
    let wf_ok = json_args(serde_json::json!(
        {"action":"write_file","name":"my-skill","path":"docs_link/ok.md","content":"ok"}
    ));
    let res = tool.execute(&wf_ok, &ctx()).await.unwrap();
    assert!(res.contains("Wrote"), "{}", res);
    assert!(inside_dir.join("ok.md").exists());
}

/// BUG-20261109-033 回归锁（remove_file 臂）：同款链接逃逸在删除路径
/// 同样拒绝。
#[tokio::test]
async fn test_skill_manage_remove_file_symlink_escape_blocked() {
    let tmp = TempDir::new().unwrap();
    let tool = tool_in(&tmp);
    tool.execute(
        &json_args(serde_json::json!({"action":"create","name":"my-skill","content":SAMPLE_SKILL})),
        &ctx(),
    )
    .await
    .unwrap();

    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("victim.md"), "victim").unwrap();
    let skill_dir = tmp.path().join("skills").join("my-skill");
    make_dir_link_for_test(&outside, &skill_dir.join("link"));

    let rf = json_args(serde_json::json!(
        {"action":"remove_file","name":"my-skill","path":"link/victim.md"}
    ));
    let err = tool.execute(&rf, &ctx()).await.unwrap_err();
    assert!(err.contains("escapes skill directory"), "{}", err);
    assert!(outside.join("victim.md").exists(), "界外文件不得被删");
}

/// BUG-20261126-121 回归锁（Windows 形态）：remove_file 臂对瞬时句柄的
/// 退避恢复。LLM 刚 write_file 写完的支持文件被 AV/索引器瞬时持有句柄
/// （share_mode(0) 独占模拟）→ 修复前裸单发假失败；200ms 后释放句柄，
/// remove_file_retry 在退避窗内完成删除。
#[cfg(windows)]
#[tokio::test]
async fn test_skill_manage_remove_file_recovers_after_transient_handle() {
    use std::os::windows::fs::OpenOptionsExt;
    let tmp = TempDir::new().unwrap();
    let tool = tool_in(&tmp);
    tool.execute(
        &json_args(serde_json::json!({"action":"create","name":"my-skill","content":SAMPLE_SKILL})),
        &ctx(),
    )
    .await
    .unwrap();
    tool.execute(
        &json_args(serde_json::json!({"action":"write_file","name":"my-skill","path":"refs.md","content":"x"})),
        &ctx(),
    )
    .await
    .unwrap();

    let target = tmp.path().join("skills").join("my-skill").join("refs.md");
    let holder = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&target)
        .unwrap();
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        drop(holder);
    });

    tool.execute(
        &json_args(serde_json::json!({"action":"remove_file","name":"my-skill","path":"refs.md"})),
        &ctx(),
    )
    .await
    .expect("瞬时句柄释放后删除必须成功（裸单发修复前在此假失败）");
    assert!(!target.exists(), "句柄释放后文件应已被重试删除");
    assert!(releaser.join().is_ok());
}

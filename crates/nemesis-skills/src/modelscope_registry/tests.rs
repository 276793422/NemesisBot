use super::*;

#[test]
fn test_url_encode_component_unreserved_passthrough() {
    // Unreserved set (RFC 3986) passes through unchanged.
    assert_eq!(url_encode_component("PantherAng"), "PantherAng");
    assert_eq!(
        url_encode_component("zhima_credit_tech"),
        "zhima_credit_tech"
    );
    assert_eq!(url_encode_component("a.b-c_d~e"), "a.b-c_d~e");
}

#[test]
fn test_url_encode_component_encodes_at_and_reserved() {
    // ModelScope namespaces use a leading '@'; reserved chars get percent-encoded.
    assert_eq!(url_encode_component("@anthropics"), "%40anthropics");
    assert_eq!(url_encode_component("a b/c"), "a%20b%2Fc");
}

#[test]
fn test_url_encode_component_non_ascii_is_utf8_bytes() {
    // Non-ASCII is encoded as UTF-8 bytes (支 = 94 AF).
    assert_eq!(url_encode_component("支"), "%E6%94%AF");
}

#[test]
fn test_parse_github_tree_url_valid() {
    let (o, r, b, p) = parse_github_tree_url(
        "https://github.com/duclm1x1/dive-ai/tree/main/skills_library/web/mingli",
    )
    .unwrap();
    assert_eq!(o, "duclm1x1");
    assert_eq!(r, "dive-ai");
    assert_eq!(b, "main");
    assert_eq!(p, "skills_library/web/mingli");
}

#[test]
fn test_parse_github_tree_url_rejects_non_tree_shapes() {
    // bare repo root, blob URL, non-github host, tree without a path
    assert!(parse_github_tree_url("https://github.com/o/repo").is_none());
    assert!(parse_github_tree_url("https://github.com/o/repo/blob/main/x").is_none());
    assert!(parse_github_tree_url("https://gitlab.com/o/r/tree/main/x").is_none());
    assert!(parse_github_tree_url("https://github.com/o/r/tree/main").is_none());
}

// ---------------------------------------------------------------------------
// BUG-20261206-099：GitHub 回落失败后 target_dir 残留清场回归锁。
// 镜像只含 SKILL.md（无子目录 + Source=github）→ 触发 GitHub 回落；树里
// 两个 blob：refs/a.md raw 成功落盘 → SKILL.md raw 500 中段中止。
// 修复前：refs/a.md（GitHub 残留）与镜像 SKILL.md 混装 = 版本错杂交装；
// 修复后：回落 Err 臂韧性清场 → 镜像独占 staging。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn r099_github_fallback_partial_write_cleared_before_mirror_fallthrough() {
    use crate::test_util::test_tempdir;

    let ms = wiremock::MockServer::start().await;
    let search_env = serde_json::json!({
        "Code": 200,
        "Message": "",
        "Success": true,
        "Data": {
            "SkillList": [{
                "Name": "demo",
                "DisplayName": "Demo",
                "Description": "mirror partial skill",
                "Path": "models/demo",
                "Source": "github",
                "SourceUrl": "https://github.com/mock-owner/mock-repo/tree/main/skills/demo",
                "SourceDeveloper": "dev",
                "DownloadCount": 1
            }],
            "TotalCount": 1
        }
    });
    wiremock::Mock::given(wiremock::matchers::method("PUT"))
        .and(wiremock::matchers::path("/api/v1/dolphin/skills"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(search_env))
        .mount(&ms)
        .await;
    // 镜像文件清单：仅 SKILL.md（无子目录 → 满足回落触发条件）。
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path_regex(r"repo/files$"))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "Code": 200,
                "Data": {"Files": [{"Path": "SKILL.md", "Type": "blob"}]}
            })),
        )
        .mount(&ms)
        .await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path_regex(r"repo/raw$"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(
            serde_json::json!({"Code": 200, "Data": {"Content": "# mirror old v0.9\n"}}),
        ))
        .mount(&ms)
        .await;

    // GitHub mock：树 2 blob；raw#1 成功（写入 refs/a.md）、raw#2（SKILL.md）500。
    let gh = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path(
            "/repos/mock-owner/mock-repo/git/trees/main",
        ))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "sha": "abc",
                "truncated": false,
                "tree": [
                    {"path": "skills/demo/refs/a.md", "type": "blob"},
                    {"path": "skills/demo/SKILL.md", "type": "blob"}
                ]
            })),
        )
        .mount(&gh)
        .await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path(
            "/mock-owner/mock-repo/main/skills/demo/refs/a.md",
        ))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_string("# github companion (fresh)\n"),
        )
        .mount(&gh)
        .await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path(
            "/mock-owner/mock-repo/main/skills/demo/SKILL.md",
        ))
        .respond_with(wiremock::ResponseTemplate::new(500))
        .mount(&gh)
        .await;

    // BUG-20261206-099 seam 化前回落 URL 是 download_and_install 内的硬编码
    // 字面量（测试无法 mock 回落链路 → 用例 vacuous-pass）；字段化后此处
    // 直构 seam 指向 mock（生产 new() 仍填真值，生产行为不变）。
    let registry = ModelScopeRegistry {
        client: Client::builder().build().unwrap(),
        base_url: format!("{}/api/v1/dolphin/skills", ms.uri()),
        content_base_url: format!("{}/api/v1/skills", ms.uri()),
        github_client: Client::builder().build().unwrap(),
        github_api_url: gh.uri(),
        github_base_url: gh.uri(),
    };
    let tmp = test_tempdir();
    let target = tmp.path().join("staging");
    let result = registry
        .download_and_install("demo", "latest", &target.to_string_lossy())
        .await;

    // 镜像回落仍然成功安装（清场只删残留，不挡镜像落穿）。
    let result = result.expect("mirror fallthrough should still install");
    assert_eq!(result.version, "latest");
    let skill_md =
        std::fs::read_to_string(target.join("SKILL.md")).expect("mirror SKILL.md must exist");
    assert_eq!(skill_md, "# mirror old v0.9\n");
    // 核心断言：GitHub 部分写入残留不得混进镜像 staging。
    assert!(
        !target.join("refs").exists(),
        "BUG-20261206-099: GitHub partial-write residue (refs/a.md) survived the fallback failure and mixed into mirror staging"
    );
    // 反-vacuous：确认回落链路真的走过（trees + raw#1 + raw#2）。
    let gh_reqs = gh.received_requests().await.unwrap();
    assert!(
        gh_reqs.len() >= 3,
        "GitHub fallback not exercised (expected >=3 requests, got {})",
        gh_reqs.len()
    );
}

//! 天工提示词单测：渲染契约与解析键在场。

use super::*;

#[test]
fn inventory_prompt_contains_json_contract_keys() {
    let user = inventory_user_prompt("<tree>");
    for key in ["dirs", "path", "category", "include", "reason"] {
        assert!(
            TIANGONG_INVENTORY_SYSTEM.contains(key),
            "盘点 system 缺解析契约键 {key}"
        );
    }
    assert!(user.contains("<tree>"));
    // 六分类值域完整（引擎按这六个词收敛）。
    for cat in [
        "code",
        "docs",
        "config",
        "third-party",
        "build-output",
        "other",
    ] {
        assert!(
            TIANGONG_INVENTORY_SYSTEM.contains(cat),
            "盘点 system 缺分类值 {cat}"
        );
    }
}

#[test]
fn file_summary_prompt_truncation_note_is_honest() {
    let t = file_summary_user_prompt("src/a.rs", "fn main() {}", true);
    assert!(t.contains("超长已截断"), "截断臂必须带诚实注记");
    assert!(t.contains("src/a.rs"));
    let plain = file_summary_user_prompt("src/a.rs", "fn main() {}", false);
    assert!(!plain.contains("超长已截断"));
}

#[test]
fn synthesis_prompts_delegate_child_listing_to_engine() {
    // 2026-12-08 内容质量批：「## 子目录」导航节改由引擎确定性追加
    // （模型输出预算曾把 67 个有子页的目录从父页导航里挤掉）。两个
    // 综合提示词必须明说不要模型写该节，且仍提到子目录纪律（不臆测）。
    assert!(
        TIANGONG_DIR_SYNTHESIS_SYSTEM.contains("自动追加"),
        "目录综合提示词缺「引擎追加导航节」指令"
    );
    assert!(
        TIANGONG_ROOT_SYNTHESIS_SYSTEM.contains("自动追加"),
        "根综合提示词缺「引擎追加导航节」指令"
    );
    assert!(TIANGONG_DIR_SYNTHESIS_SYSTEM.contains("子目录"));
    assert!(TIANGONG_ROOT_SYNTHESIS_SYSTEM.contains("子目录"));
    let user = dir_synthesis_user_prompt("src", "<materials>");
    assert!(user.contains("src"));
    assert!(user.contains("<materials>"));
    let root = root_synthesis_user_prompt("<materials>");
    assert!(root.contains("<materials>"));
    assert!(
        root.contains("自动追加"),
        "根 user prompt 须与 system 同口径"
    );
}

#[test]
fn prompts_forbid_echoing_secrets() {
    // 凭据面纪律：三段生成型提示词都带不复述密钥原样值的要求。
    for sys in [
        TIANGONG_FILE_SUMMARY_SYSTEM,
        TIANGONG_DIR_SYNTHESIS_SYSTEM,
        TIANGONG_ROOT_SYNTHESIS_SYSTEM,
    ] {
        assert!(
            sys.contains("密钥") || sys.contains("令牌"),
            "生成型提示词缺凭据不复述纪律"
        );
    }
}

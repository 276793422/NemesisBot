//! BUG-20261202-048 回归锁：profile CLI scope wire 解析
//! （BUG-20261202-039 交付时零测试覆盖）。钉死 dialogue|project
//! 大小写不敏感 + 非法值 loud 报错带合法值提示
//! （web 侧 required_scope 同构语义）。

use super::parse_scope_wire;
use nemesis_forge::userprofile::store::ProfileScope;

#[test]
fn dialogue_scope_parses() {
    assert!(matches!(
        parse_scope_wire("dialogue"),
        Ok(ProfileScope::Dialogue)
    ));
}

#[test]
fn project_scope_parses_case_insensitively() {
    assert!(matches!(
        parse_scope_wire("PROJECT"),
        Ok(ProfileScope::Project)
    ));
    assert!(matches!(
        parse_scope_wire(" Dialogue "),
        Ok(ProfileScope::Dialogue)
    ));
    assert!(matches!(
        parse_scope_wire(" Project "),
        Ok(ProfileScope::Project)
    ));
}

#[test]
fn unknown_scope_is_loud_error_with_legal_values() {
    let err = parse_scope_wire("bogus").expect_err("非法 scope 必须 loud 拒绝");
    assert!(err.contains("unknown scope 'bogus'"), "实际: {err}");
    assert!(err.contains("dialogue|project"), "合法值提示缺失: {err}");
}

//! shell_config 的单元测试：解析纯函数 + 存取 round-trip + 缺省纪律。

use super::*;
use crate::testutil::TempDir;

#[test]
fn parse_defaults_to_false_on_everything_but_a_bool() {
    // 缺席键 / 非 JSON / 数组形态 / 类型不对 / null：一律 false（宁可待机）
    assert!(!parse_auto_start("{}"));
    assert!(!parse_auto_start("not json at all"));
    assert!(!parse_auto_start("[]"));
    assert!(!parse_auto_start(r#"{"auto_start": "yes"}"#));
    assert!(!parse_auto_start(r#"{"auto_start": 1}"#));
    assert!(!parse_auto_start(r#"{"auto_start": null}"#));
    // 合法形态（多余键不碍事）
    assert!(parse_auto_start(r#"{"auto_start": true}"#));
    assert!(
        !parse_auto_start(r#"{"auto_start": false, "extra": 1}"#),
        "多余键不碍事：false 就是 false"
    );
    assert!(parse_auto_start(r#"{"auto_start": true, "extra": 1}"#));
    assert!(parse_auto_start("{ \"auto_start\" : true }"));
}

#[test]
fn missing_file_means_standby() {
    let tmp = TempDir::new("cfg-missing");
    let store = ShellConfigStore::new(&tmp.path);
    assert!(
        !store.load(),
        "文件缺失 = auto_start 缺省关（存量升级默认不蹦）"
    );
    assert_eq!(store.path(), tmp.path.join("desktoppet.json"));
}

#[test]
fn corrupt_file_means_standby() {
    let tmp = TempDir::new("cfg-corrupt");
    let store = ShellConfigStore::new(&tmp.path);
    std::fs::write(store.path(), b"{{{{{ broken").expect("写坏文件");
    assert!(!store.load(), "坏文件绝不复活自动拉起");
}

#[test]
fn store_and_load_round_trip() {
    let tmp = TempDir::new("cfg-roundtrip");
    let store = ShellConfigStore::new(&tmp.path);

    store.store(true).expect("开");
    assert!(store.load());
    let on_disk = std::fs::read_to_string(store.path()).expect("读回");
    assert!(
        parse_auto_start(&on_disk),
        "盘上内容应能被同一解析器读回：{on_disk}"
    );

    store.store(false).expect("关");
    assert!(!store.load());
    // 覆盖写不应留下 temp 残余
    let leftovers: Vec<_> = std::fs::read_dir(&tmp.path)
        .expect("列目录")
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name != "desktoppet.json")
        .collect();
    assert!(leftovers.is_empty(), "不应有 temp 残余：{leftovers:?}");
}

#[test]
fn store_to_missing_dir_reports_the_error() {
    let tmp = TempDir::new("cfg-no-dir");
    let store = ShellConfigStore::new(&tmp.path.join("not-created"));
    let err = store.store(true).expect_err("目录不存在应如实报错");
    assert!(!err.to_string().is_empty());
}

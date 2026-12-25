//! persist.rs 的测试模块（BUG-20261224-017 回归锁：坏配置一律落默认值——
//! 非有限分量 / 负宽高的历史 roam_area 不得静默落 inf 进 anim 的变量边界
//! clamp；无修饰键的历史 console_hotkey 不得注册成全局吞键热键）。
use super::*;

#[test]
fn invalid_saved_roam_area_falls_back_to_none() {
    let cases = vec![
        json!({"roam_area": [0, 0, "x", 600]}),
        json!({"roam_area": [1e39, 0, 800, 600]}),
        json!({"roam_area": [0, 0, 1e39, 600]}),
        json!({"roam_area": [0, 0, 800, -1]}),
    ];
    for v in cases {
        let mut s = Shared::default();
        apply_saved(&mut s, &v);
        assert_eq!(s.roam_area, None, "坏值必须落默认（清除），v={v}");
    }
    // 部分对象字段 / 短数组与 config_set 同口径：缺席元素落默认（统一校验器
    // 的语义，旧落盘代码对短数组一律丢弃）
    let mut s = Shared::default();
    apply_saved(&mut s, &json!({"roam_area": {"x": 5, "y": 6}}));
    assert_eq!(s.roam_area, Some([5.0, 6.0, 800.0, 600.0]));
    let mut s2 = Shared::default();
    apply_saved(&mut s2, &json!({"roam_area": [1, 2, 3]}));
    assert_eq!(s2.roam_area, Some([1.0, 2.0, 3.0, 600.0]));
}

#[test]
fn valid_saved_roam_area_applies() {
    let mut s = Shared::default();
    apply_saved(&mut s, &json!({"roam_area": [100, 200, 900, 500]}));
    assert_eq!(s.roam_area, Some([100.0, 200.0, 900.0, 500.0]));
    apply_saved(&mut s, &json!({"roam_area": null}));
    assert_eq!(s.roam_area, None);
}

#[test]
fn saved_hotkey_without_modifier_is_ignored() {
    let mut s = Shared::default();
    apply_saved(&mut s, &json!({"console_hotkey": "P"}));
    assert_eq!(
        s.console_hotkey, "Ctrl+Alt+P",
        "无修饰键的历史值必须忽略（保持默认）"
    );
    apply_saved(&mut s, &json!({"console_hotkey": "Ctrl+Alt+O"}));
    assert_eq!(s.console_hotkey, "Ctrl+Alt+O", "合法历史值照常应用");
}

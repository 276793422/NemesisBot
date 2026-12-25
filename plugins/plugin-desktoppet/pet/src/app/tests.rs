//! `apply_speed` 双写回归锁。
//!
//! 背景（speed 命令 pet3 原生缺陷）：frame 每帧用 Shared 配置态同步覆盖
//! anim 运行态（`anim.anim_speed = s.anim_speed`），speed 命令若只写 anim
//! 态则效果只活 1 帧——实测 `{"action":"speed","v":2.0}` 回执 ok 但
//! anim_speed 遥测恒 1.0。修复 = Effect::Speed 双写 Shared + anim，
//! 同步变幂等（pet3 app.rs:737+1338 为原生同款缺陷形态）。

use super::*;

#[test]
fn apply_speed_writes_both_truth_sources() {
    let mut shared = crate::server::Shared::default();
    let mut anim_speed = 1.0f32;
    App::apply_speed(&mut shared, &mut anim_speed, 2.0);
    assert!(
        (shared.anim_speed - 2.0).abs() < 1e-6,
        "Shared 配置真相源必须被写（否则下一帧帧同步把命令效果覆盖回）"
    );
    assert!((anim_speed - 2.0).abs() < 1e-6, "anim 运行态必须立即生效");
    // 模拟 frame 每帧同步（anim.anim_speed = s.anim_speed）：修复后必须幂等
    anim_speed = shared.anim_speed;
    assert!(
        (anim_speed - 2.0).abs() < 1e-6,
        "帧同步之后命令效果必须存活（覆盖回 = 回归到只活 1 帧的缺陷形态）"
    );
}

#[test]
fn apply_speed_clamps_to_025_3() {
    let mut shared = crate::server::Shared::default();
    let mut a = 1.0f32;
    App::apply_speed(&mut shared, &mut a, 10.0);
    assert!((a - 3.0).abs() < 1e-6);
    assert!((shared.anim_speed - 3.0).abs() < 1e-6);
    App::apply_speed(&mut shared, &mut a, 0.0);
    assert!((a - 0.25).abs() < 1e-6);
    assert!((shared.anim_speed - 0.25).abs() < 1e-6);
}

// ---------------------------------------------------------------------------
// apply_config_key（BUG-20261224-006：值类型不合法诚实拒绝，不许静默取缺省）
// ---------------------------------------------------------------------------

#[test]
fn apply_config_key_numeric_keys_reject_non_numeric() {
    let mut s = crate::server::Shared::default();
    assert_eq!(
        apply_config_key(&mut s, "scale", &json!("big")),
        ConfigSetVerdict::BadValue("需要数字")
    );
    assert!((s.scale - 1.0).abs() < 1e-6, "坏值不许改状态");
    assert_eq!(
        apply_config_key(&mut s, "anim_speed", &json!(null)),
        ConfigSetVerdict::BadValue("需要数字")
    );
    // 合法数字照常（含 clamp）
    assert_eq!(
        apply_config_key(&mut s, "scale", &json!(1.2)),
        ConfigSetVerdict::Applied
    );
    assert!((s.scale - 1.2).abs() < 1e-6);
    assert_eq!(
        apply_config_key(&mut s, "anim_speed", &json!(9.0)),
        ConfigSetVerdict::Applied
    );
    assert!((s.anim_speed - 3.0).abs() < 1e-6, "9.0 应 clamp 到 3.0");
}

#[test]
fn apply_config_key_bool_keys_reject_non_bool() {
    let mut s = crate::server::Shared::default();
    for key in [
        "auto_roam",
        "autonomy",
        "gravity",
        "follow",
        "sound",
        "click_through",
        "always_on_top",
        "auto_run",
        "long_hair",
        "dress",
    ] {
        let before = snapshot_bool_state(&s, key);
        assert_eq!(
            apply_config_key(&mut s, key, &json!("yes")),
            ConfigSetVerdict::BadValue("需要布尔值"),
            "{key} 非布尔应拒绝"
        );
        assert_eq!(snapshot_bool_state(&s, key), before, "{key} 坏值不许改状态");
    }
    // 合法布尔照常
    assert_eq!(
        apply_config_key(&mut s, "sound", &json!(true)),
        ConfigSetVerdict::Applied
    );
    assert!(s.sound);
}

/// 布尔族键的状态快照（坏值不许改状态断言用）
fn snapshot_bool_state(s: &crate::server::Shared, key: &str) -> String {
    match key {
        "auto_roam" => s.auto_roam.to_string(),
        "autonomy" => s.autonomy.to_string(),
        "gravity" => s.gravity.to_string(),
        "follow" => s.follow.to_string(),
        "sound" => s.sound.to_string(),
        "click_through" => s.click_through.to_string(),
        "always_on_top" => s.always_on_top.to_string(),
        "auto_run" => s.auto_run.to_string(),
        "long_hair" => s.appearance.long_hair.to_string(),
        "dress" => s.appearance.dress.to_string(),
        _ => unreachable!("{key}"),
    }
}

#[test]
fn apply_config_key_scheme_rejects_non_integer() {
    let mut s = crate::server::Shared::default();
    let scheme0 = s.scheme;
    assert_eq!(
        apply_config_key(&mut s, "scheme", &json!("3")),
        ConfigSetVerdict::BadValue("需要非负整数（主题编号）")
    );
    assert_eq!(s.scheme, scheme0, "坏值不许换主题");
    assert_eq!(
        apply_config_key(&mut s, "scheme", &json!(0)),
        ConfigSetVerdict::Applied
    );
}

#[test]
fn apply_config_key_console_hotkey_rejects_non_string() {
    let mut s = crate::server::Shared::default();
    let hk0 = s.console_hotkey.clone();
    assert_eq!(
        apply_config_key(&mut s, "console_hotkey", &json!(123)),
        ConfigSetVerdict::BadValue("需要热键字符串")
    );
    assert_eq!(s.console_hotkey, hk0, "坏值不许改热键");
}

#[test]
fn apply_config_key_roam_area_strict_elements() {
    let mut s = crate::server::Shared::default();
    // 数组元素非数字 → 拒绝
    assert_eq!(
        apply_config_key(&mut s, "roam_area", &json!(["a", 0, 800, 600])),
        ConfigSetVerdict::BadValue("数组元素需要数字（[x,y,w,h]）")
    );
    assert!(s.roam_area.is_none(), "坏值不许改漫游区");
    // 对象字段非数字 → 拒绝
    assert_eq!(
        apply_config_key(&mut s, "roam_area", &json!({"x":0,"y":0,"w":"宽","h":600})),
        ConfigSetVerdict::BadValue("字段需要数字（{x,y,w,h}）")
    );
    // 标量 → 拒绝
    assert_eq!(
        apply_config_key(&mut s, "roam_area", &json!(42)),
        ConfigSetVerdict::BadValue("需要 null、[x,y,w,h] 数组或 {x,y,w,h} 对象")
    );
    // 合法数组（get→set 原样回写形态）
    assert_eq!(
        apply_config_key(&mut s, "roam_area", &json!([10, 20, 800, 600])),
        ConfigSetVerdict::Applied
    );
    let r = s.roam_area.expect("应已设置");
    assert_eq!(r, [10.0, 20.0, 800.0, 600.0]);
    // null = 清除
    assert_eq!(
        apply_config_key(&mut s, "roam_area", &json!(null)),
        ConfigSetVerdict::Applied
    );
    assert!(s.roam_area.is_none());
}

#[test]
fn apply_config_key_colors_reject_bad_hex() {
    let mut s = crate::server::Shared::default();
    let colors0 = s.colors;
    // BUG-20261224-006/R6557：六键逐一环测——原仅 hair 单键钉，其余五键接线无钉（A15 变异 RED=0 实证）
    for part in ["skin", "hair", "shirt", "pants", "shoes", "eye"] {
        let key = format!("color.{part}");
        for bad in ["red", "#GGGGGG", "#FFF", "12345", ""] {
            assert_eq!(
                apply_config_key(&mut s, &key, &json!(bad)),
                ConfigSetVerdict::BadValue("需要 #RRGGBB 颜色字符串"),
                "坏色值 {bad:?} 应拒绝（{key}）"
            );
        }
        // 非字符串同样拒绝
        assert_eq!(
            apply_config_key(&mut s, &key, &json!(16711680)),
            ConfigSetVerdict::BadValue("需要 #RRGGBB 颜色字符串")
        );
    }
    assert!(s.colors == colors0, "坏色值不许改颜色");
    // 合法色照常（带 # 与不带 # 两形态）
    assert_eq!(
        apply_config_key(&mut s, "color.hair", &json!("#FF0000")),
        ConfigSetVerdict::Applied
    );
    assert!((s.colors.hair[0] - 1.0).abs() < 1e-6, "红色 R 通道应为 1.0");
    assert_eq!(
        apply_config_key(&mut s, "color.eye", &json!("00FF00")),
        ConfigSetVerdict::Applied
    );
    assert!((s.colors.eye[1] - 1.0).abs() < 1e-6, "绿色 G 通道应为 1.0");
}

#[test]
fn apply_config_key_unknown_key_still_reports() {
    let mut s = crate::server::Shared::default();
    assert_eq!(
        apply_config_key(&mut s, "没有这个键", &json!(1)),
        ConfigSetVerdict::UnknownKey
    );
}

/// BUG-20261224-017 回归锁：roam_area 入口的数值域校验——非有限分量
/// （JSON 1e39 → f32 inf）与负宽高必须诚实拒绝（BadValue，状态不变），
/// 不许静默落 inf 进 anim 的变量边界 clamp（f32::clamp 断言 panic）。
#[test]
fn apply_config_key_roam_area_rejects_non_finite_or_negative() {
    let bad: Vec<serde_json::Value> = vec![
        json!([1e39, 0, 800, 600]),
        json!([0, 0, 1e39, 600]),
        json!([0, 0, 800, -1.5]),
        json!([0, 0, -800, 600]),
        json!({"x": 0, "y": 0, "w": 1e39, "h": 600}),
        json!({"x": 0, "y": 0, "w": -1, "h": 600}),
    ];
    for v in bad {
        let mut s = crate::server::Shared {
            roam_area: Some([10.0, 20.0, 800.0, 600.0]),
            ..Default::default()
        };
        let verdict = apply_config_key(&mut s, "roam_area", &v);
        assert!(
            matches!(verdict, ConfigSetVerdict::BadValue(_)),
            "必须 BadValue: {v} → {verdict:?}"
        );
        assert_eq!(
            s.roam_area,
            Some([10.0, 20.0, 800.0, 600.0]),
            "被拒的坏值不许改状态: {v}"
        );
    }
}

/// 合法值照常放行（get→set 回写恒等契约由 conformance_test.py 钉，这里
/// 钉应用面）：数组/对象两形态等价、缺席元素落默认、null 清除。
#[test]
fn apply_config_key_roam_area_accepts_finite_values() {
    let mut s = crate::server::Shared::default();
    assert_eq!(
        apply_config_key(&mut s, "roam_area", &json!([10, 20, 800, 600])),
        ConfigSetVerdict::Applied
    );
    assert_eq!(s.roam_area, Some([10.0, 20.0, 800.0, 600.0]));

    assert_eq!(
        apply_config_key(
            &mut s,
            "roam_area",
            &json!({"x": 5, "y": 6, "w": 300, "h": 400})
        ),
        ConfigSetVerdict::Applied
    );
    assert_eq!(s.roam_area, Some([5.0, 6.0, 300.0, 400.0]));

    // 缺席元素落默认（既有行为保持）
    assert_eq!(
        apply_config_key(&mut s, "roam_area", &json!([7, 8])),
        ConfigSetVerdict::Applied
    );
    assert_eq!(s.roam_area, Some([7.0, 8.0, 800.0, 600.0]));

    assert_eq!(
        apply_config_key(&mut s, "roam_area", &json!(null)),
        ConfigSetVerdict::Applied
    );
    assert_eq!(s.roam_area, None);
}

/// BUG-20261224-018 回归锁：热键必须带至少一个修饰键——裸键（"P"/"F5"）
/// 注册成全局热键后会在桌宠运行期间把该按键整个吞掉（系统级），用户打字
/// 丢键且难排查。parse_hotkey 对 mods==0 一律 None。
#[test]
fn parse_hotkey_requires_modifier() {
    // winapi MOD_CONTROL=0x2 / MOD_ALT=0x1；'P'=0x50
    assert_eq!(
        parse_hotkey("Ctrl+Alt+P"),
        Some((0x0002 | 0x0001, 'P' as u32)),
        "带修饰键的合法热键不受影响"
    );
    assert_eq!(
        parse_hotkey("Shift+F5"),
        Some((0x0004, 0x74)),
        "F5=VK_F5 0x74"
    );
    for bare in ["P", "p", "F5", "f12", "0"] {
        assert_eq!(
            parse_hotkey(bare),
            None,
            "裸键必须拒绝（系统级吞键）：{bare}"
        );
    }
    // 既有形态保持
    assert_eq!(parse_hotkey(""), None);
    assert_eq!(parse_hotkey("Ctrl"), None);
    assert_eq!(parse_hotkey("Ctrl+"), None);
    assert_eq!(parse_hotkey("Ctrl+坏键"), None);
}

/// config_set("console_hotkey") 收到裸键：状态保持 + 提示（Applied 承载
/// 提示语义既有拍板），不落无修饰键热键。
#[test]
fn apply_config_key_console_hotkey_rejects_bare_key() {
    let mut s = crate::server::Shared::default();
    assert_eq!(
        apply_config_key(&mut s, "console_hotkey", &json!("P")),
        ConfigSetVerdict::Applied,
        "拒绝走提示语义（BUG-20261224-006 拍板：Applied+toast）"
    );
    assert_eq!(s.console_hotkey, "Ctrl+Alt+P", "裸键不许改热键");
    assert!(s.toast.is_some(), "必须给用户提示");
    assert_eq!(
        apply_config_key(&mut s, "console_hotkey", &json!("Ctrl+Shift+P")),
        ConfigSetVerdict::Applied
    );
    assert_eq!(s.console_hotkey, "Ctrl+Shift+P");
}

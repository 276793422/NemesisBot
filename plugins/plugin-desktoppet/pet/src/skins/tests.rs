//! skins/mod.rs 的测试模块（内联迁出：仓库纪律要求测试代码放独立文件）。
//! 测试代码逐字节保留，只换了文件位置。
//! 文件级 use super::*：内层测试模块写的是 use super::*（super 指本文件模块），本层先把父模块的名字引进来，内层才能经本层拿到。
use super::*;

#[cfg(test)]
mod custom_skin_tests {
    use super::*;

    #[test]
    fn parse_hex_accepts_hash_and_rejects_garbage() {
        assert_eq!(parse_hex("#ff8800"), Some([1.0, 136.0 / 255.0, 0.0]));
        assert_eq!(parse_hex("FF8800"), Some([1.0, 136.0 / 255.0, 0.0])); // 大写/无#
        assert_eq!(parse_hex("#fff"), None); // 缺位
        assert_eq!(parse_hex("#zzzzzz"), None); // 非 hex
    }

    #[test]
    fn custom_to_def_inherits_human_skeleton() {
        let c: CustomSkin = serde_json::from_str(
            r##"{"name":"测试包","colors":{"skin":"#ffd5aa","hair":"#223344",
               "shirt":"#3fae9a","pants":"#2b6f60","shoes":"#111111","eye":"#123a4c"},
               "long_hair":true,"eye_kind":"glow"}"##,
        )
        .unwrap();
        let def = custom_to_def(&c, "file_name_id");
        assert_eq!(def.id, "file_name_id"); // 缺省 id = 文件名
        assert_eq!(def.name, "测试包");
        assert_eq!(def.colors.skin, parse_hex("#ffd5aa").unwrap());
        assert!(def.appearance.long_hair);
        assert_eq!(def.appearance.eye, EyeKind::Glow);
        // 骨架/动作/几何继承人类标准（steve 模板）
        assert!(std::ptr::fn_addr_eq(def.build, steve::SKIN.build));
        assert_eq!(def.work_geo, steve::SKIN.work_geo);
        assert_eq!(def.walk_alt, steve::SKIN.walk_alt);
    }

    #[test]
    fn all_contains_builtin_schemes_in_order() {
        // 内置表恒在头部且顺序稳定（自定义包只追加尾部）
        let all = all();
        assert!(all.len() >= SCHEMES.len());
        for (i, builtin) in SCHEMES.iter().enumerate() {
            assert_eq!(all[i].id, builtin.id, "内置索引 {i} 应不变");
        }
    }
}

use super::*;

/// 回归：用户报告 "【**2026年7月3日 周五 下午两点四十**！】" 无法播放。
/// 根因——CJK 之间的 ASCII 空格让 Kokoro 抛 "Unknown token"（issue 2223），
/// 此前 normalize 只删 emoji 后的孤儿空格，漏了中文之间手打的空格。
#[test]
fn normalize_user_regression_no_cjk_adjacent_space() {
    let out = normalize_tts_text("【**2026年7月3日 周五 下午两点四十**！】");
    assert_eq!(out, "2026年7月3日周五下午两点四十!");
    assert!(
        !out.contains(' '),
        "normalized text must contain no ASCII space: {out:?}"
    );
}

#[test]
fn normalize_drops_space_between_cjk() {
    assert_eq!(normalize_tts_text("你 好"), "你好");
    assert_eq!(normalize_tts_text("3日 周五"), "3日周五");
    // 多个连续 CJK 间空格全去
    assert_eq!(normalize_tts_text("你 好 吗"), "你好吗");
    // CJK 与 ASCII 数字之间也去（前是 CJK）
    assert_eq!(normalize_tts_text("第3 章"), "第3章");
}

#[test]
fn normalize_keeps_english_spaces() {
    // 英文单词之间的空格必须保留（Kokoro 英文路径需要）
    assert_eq!(normalize_tts_text("hello world"), "hello world");
    assert_eq!(normalize_tts_text("it is 2026"), "it is 2026");
}

#[test]
fn normalize_drops_orphan_space_after_stripped() {
    // emoji 被剥后紧跟的空格也要去（原有逻辑不能回归）
    assert_eq!(normalize_tts_text("你好😀 世界"), "你好世界");
}

#[test]
fn normalize_collapses_adjacent_punct() {
    // 连续/相邻标点会触发 C++ 异常，只保留一个
    assert_eq!(normalize_tts_text("你好。。世界"), "你好.世界");
    assert_eq!(normalize_tts_text("真的吗？？"), "真的吗?");
}

#[test]
fn normalize_maps_fullwidth_punct() {
    assert_eq!(normalize_tts_text("你好，世界。"), "你好,世界.");
}

#[test]
fn normalize_strips_unsafe_symbols() {
    // 【】、markdown 星号、书名号等都不在白名单，必须剥掉（不能漏到 Kokoro）
    let out = normalize_tts_text("《**测试**》");
    assert_eq!(out, "测试");
}

// ---------------------------------------------------------------------------
// BUG-20261207-039：有 ASCII 等价物的字符必须先归一再过滤，不能当白名单外
// 字符丢弃（英文词界粘连 / 数字内容静默丢失）。
// ---------------------------------------------------------------------------

#[test]
fn normalize_folds_whitespace_class_to_word_boundary() {
    // 换行/回车/制表/NBSP/全角空格都是词界，不是非法字符
    assert_eq!(normalize_tts_text("Hello\nWorld"), "Hello World");
    assert_eq!(normalize_tts_text("Hello\r\nWorld"), "Hello World");
    assert_eq!(normalize_tts_text("Hello\tWorld"), "Hello World");
    assert_eq!(normalize_tts_text("Hello\u{00A0}World"), "Hello World");
    assert_eq!(normalize_tts_text("Hello\u{3000}World"), "Hello World");
}

#[test]
fn normalize_treats_whitespace_run_as_one_word_boundary() {
    // 空格与空白类混排的游程 = 一个词界（不产生连续空格）
    assert_eq!(normalize_tts_text("Hello \n World"), "Hello World");
    assert_eq!(normalize_tts_text("Hello\n\t\u{00A0}World"), "Hello World");
    assert_eq!(normalize_tts_text("Hello  World"), "Hello World");
    // 首尾不是词界：行首/行尾空白不留悬空空格
    assert_eq!(normalize_tts_text("\n\tHello World\r\n"), "Hello World");
    assert_eq!(normalize_tts_text("  hello world  "), "hello world");
}

#[test]
fn normalize_whitespace_run_keeps_cjk_space_rules() {
    // 折成空格后照走既有三类规则：CJK 两侧不留空格，且规则看穿整个游程
    assert_eq!(normalize_tts_text("你好\n世界"), "你好世界");
    assert_eq!(normalize_tts_text("周五 \n下午"), "周五下午");
    assert_eq!(normalize_tts_text("hello \n世界"), "hello世界");
    assert_eq!(normalize_tts_text("hello  世界"), "hello世界");
    // 被剥字符后的孤儿空格规则不变
    assert_eq!(normalize_tts_text("你好😀\n世界"), "你好世界");
    // 标点之间的空白不是词界：相邻标点去重照常生效
    assert_eq!(normalize_tts_text("你好！\n，世界"), "你好!世界");
    assert_eq!(normalize_tts_text("真的吗？ !"), "真的吗?");
}

#[test]
fn normalize_folds_fullwidth_alnum_to_ascii() {
    // 全角字母数字是内容：丢弃 = 静默丢内容（"共３个" → "共个"）
    assert_eq!(normalize_tts_text("共３个文件"), "共3个文件");
    assert_eq!(normalize_tts_text("版本Ｖ２发布"), "版本V2发布");
    assert_eq!(
        normalize_tts_text("Ｈｅｌｌｏ\u{3000}Ｗｏｒｌｄ"),
        "Hello World"
    );
    // 全角空格是空白类：英文词界保留
    assert_eq!(normalize_tts_text("hello\u{3000}world"), "hello world");
}

#[test]
fn normalize_keeps_latin_word_boundary_after_stripped_char() {
    // 被剥字符（emoji / markdown 星号 / 符号）对词界裁决透明：
    // 两侧实字符都是非 CJK 时空格必须保留，否则单词粘连
    assert_eq!(
        normalize_tts_text("this is **very** important"),
        "this is very important"
    );
    assert_eq!(normalize_tts_text("hello😀 world"), "hello world");
    assert_eq!(
        normalize_tts_text("I love pizza🍕 do you"),
        "I love pizza do you"
    );
    assert_eq!(normalize_tts_text("hello 【world"), "hello world");
    assert_eq!(normalize_tts_text("3😀 4"), "3 4");
    // 后一个实字符是 CJK：即便中间隔着被剥字符，也不留 CJK 旁的空格
    assert_eq!(normalize_tts_text("hello 【世界"), "hello世界");
    assert_eq!(normalize_tts_text("abc😀 你好"), "abc你好");
}

#[test]
fn fold_ascii_equivalent_boundaries() {
    // 空白类 → ASCII 空格
    assert_eq!(fold_ascii_equivalent('\n'), ' ');
    assert_eq!(fold_ascii_equivalent('\u{3000}'), ' ');
    // 全角 ASCII 字母数字区间边界（０９ ＡＺ ａｚ）
    assert_eq!(fold_ascii_equivalent('０'), '0');
    assert_eq!(fold_ascii_equivalent('９'), '9');
    assert_eq!(fold_ascii_equivalent('Ａ'), 'A');
    assert_eq!(fold_ascii_equivalent('Ｚ'), 'Z');
    assert_eq!(fold_ascii_equivalent('ａ'), 'a');
    assert_eq!(fold_ascii_equivalent('ｚ'), 'z');
    // 区间外原样返回：汉字、半角、全角标点/符号（交由既有映射与安全过滤处置）
    assert_eq!(fold_ascii_equivalent('汉'), '汉');
    assert_eq!(fold_ascii_equivalent('a'), 'a');
    assert_eq!(fold_ascii_equivalent('：'), '：');
    assert_eq!(fold_ascii_equivalent('（'), '（');
    assert_eq!(fold_ascii_equivalent('％'), '％');
}

// ---------------------------------------------------------------------------
// 性质测试：任意输入下归一输出的不变量 + 幂等。字母表覆盖白名单内各类字符
// 与各类被剥/折叠字符；穷举长度 ≤3 + 确定性伪随机长串（无 rand 依赖）。
// ---------------------------------------------------------------------------

/// 探针字母表：拉丁字母数字 / CJK / 全角与半角标点 / 各类空白 / 被剥符号 / 全角字母数字
const PROBE_ALPHABET: &[char] = &[
    'a', 'Z', '3', '你', '好', '世', '。', '，', '！', '.', '!', '?', ':', '-', '\'', '"', '(',
    ')', ' ', '\n', '\t', '\u{00A0}', '\u{3000}', '【', '😀', '３', 'Ｂ',
];

fn assert_normalize_invariants(input: &str) {
    let out = normalize_tts_text(input);
    let chars: Vec<char> = out.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        assert!(
            is_tts_safe(c),
            "{input:?} → {out:?}: 漏出非白名单字符 {c:?}"
        );
        if i + 1 < chars.len() {
            assert!(
                !(is_tts_punct(c) && is_tts_punct(chars[i + 1])),
                "{input:?} → {out:?}: 相邻标点未去重"
            );
        }
        if c == ' ' {
            let prev = i.checked_sub(1).and_then(|p| chars.get(p)).copied();
            let next = chars.get(i + 1).copied();
            let is_word_boundary = matches!((prev, next), (Some(p), Some(n))
                if !(is_cjk(p) || is_cjk(n) || (is_tts_punct(p) && is_tts_punct(n))));
            assert!(
                is_word_boundary,
                "{input:?} → {out:?}: 空格不是词界（prev={prev:?} next={next:?}）"
            );
        }
    }
    assert_eq!(
        normalize_tts_text(&out),
        out,
        "{input:?} → {out:?}: 归一不幂等"
    );
}

#[test]
fn normalize_invariants_exhaustive_short_strings() {
    let k = PROBE_ALPHABET.len();
    for len in 1..=3usize {
        for mut n in 0..k.pow(len as u32) {
            let mut s = String::new();
            for _ in 0..len {
                s.push(PROBE_ALPHABET[n % k]);
                n /= k;
            }
            assert_normalize_invariants(&s);
        }
    }
}

#[test]
fn normalize_invariants_random_long_strings() {
    // 64 位 LCG（Knuth 常数），种子固定 → 失败可复现
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = || {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (state >> 33) as usize
    };
    for _ in 0..20_000 {
        let len = next() % 16;
        let mut s = String::new();
        for _ in 0..len {
            s.push(PROBE_ALPHABET[next() % PROBE_ALPHABET.len()]);
        }
        assert_normalize_invariants(&s);
    }
}

// ===========================================================================
// 覆盖率冲刺：引擎构造分支 + FFI 结构甄别
//
// 无 DLL 时 `safe_create_offline_tts → get_raw_fn` 会 panic
// "sherpa-onnx not initialized"——should_panic 测试正好执行**全部**
// #[repr(C)] 结构构造（152-170 / 234-275）后在 FFI 查符号处 panic，
// 不加载任何真 DLL（红线遵守）。
// ===========================================================================

fn touch(dir: &Path, name: &str) {
    std::fs::write(dir.join(name), b"fixture-bytes").unwrap();
}

// ---------------------------------------------------------------------------
// TtsEngine::new —— 参数校验 fail-fast（不碰 FFI）
// ---------------------------------------------------------------------------

#[test]
fn tts_new_vits_missing_model_bails() {
    let tmp = tempfile::tempdir().unwrap();
    let err = format!(
        "{:#}",
        TtsEngine::new(tmp.path(), 1).err().expect("must fail")
    );
    assert!(err.contains("TTS model not found"), "{err}");
}

#[test]
fn tts_new_vits_missing_tokens_bails() {
    let tmp = tempfile::tempdir().unwrap();
    touch(tmp.path(), "model.onnx");
    let err = format!(
        "{:#}",
        TtsEngine::new(tmp.path(), 1).err().expect("must fail")
    );
    assert!(err.contains("TTS tokens not found"), "{err}");
}

#[test]
fn tts_new_vits_missing_lexicon_bails() {
    let tmp = tempfile::tempdir().unwrap();
    touch(tmp.path(), "model.onnx");
    touch(tmp.path(), "tokens.txt");
    let err = format!(
        "{:#}",
        TtsEngine::new(tmp.path(), 1).err().expect("must fail")
    );
    assert!(err.contains("TTS lexicon not found"), "{err}");
}

#[test]
fn tts_new_kokoro_missing_model_bails() {
    let tmp = tempfile::tempdir().unwrap();
    // voices.bin 在场 → 走 kokoro 分支；model.onnx 缺
    touch(tmp.path(), "voices.bin");
    let err = format!(
        "{:#}",
        TtsEngine::new(tmp.path(), 1).err().expect("must fail")
    );
    assert!(err.contains("Kokoro TTS model not found"), "{err}");
}

#[test]
fn tts_new_kokoro_missing_tokens_bails() {
    let tmp = tempfile::tempdir().unwrap();
    touch(tmp.path(), "voices.bin");
    touch(tmp.path(), "model.onnx");
    let err = format!(
        "{:#}",
        TtsEngine::new(tmp.path(), 1).err().expect("must fail")
    );
    assert!(err.contains("Kokoro tokens not found"), "{err}");
}

// ---------------------------------------------------------------------------
// TtsEngine::new —— 全套夹具 → 结构构造 → 未初始化 panic（不加载真 DLL）
// ---------------------------------------------------------------------------

#[test]
#[should_panic(expected = "sherpa-onnx not initialized")]
fn tts_new_vits_full_fixture_builds_structs_until_ffi() {
    let tmp = tempfile::tempdir().unwrap();
    touch(tmp.path(), "model.onnx");
    touch(tmp.path(), "tokens.txt");
    touch(tmp.path(), "lexicon.txt");
    // espeak-ng-data / dict 都缺 → data_dir/dict_dir 空串分支
    let _ = TtsEngine::new(tmp.path(), 2);
}

#[test]
#[should_panic(expected = "sherpa-onnx not initialized")]
fn tts_new_vits_with_espeak_data_and_dict_dirs_builds_structs() {
    let tmp = tempfile::tempdir().unwrap();
    touch(tmp.path(), "model.onnx");
    touch(tmp.path(), "tokens.txt");
    touch(tmp.path(), "lexicon.txt");
    std::fs::create_dir_all(tmp.path().join("espeak-ng-data")).unwrap();
    std::fs::create_dir_all(tmp.path().join("dict")).unwrap();
    let _ = TtsEngine::new(tmp.path(), 2);
}

#[test]
#[should_panic(expected = "sherpa-onnx not initialized")]
fn tts_new_kokoro_full_fixture_both_lexicons_and_fsts() {
    let tmp = tempfile::tempdir().unwrap();
    touch(tmp.path(), "voices.bin");
    touch(tmp.path(), "model.onnx");
    touch(tmp.path(), "tokens.txt");
    touch(tmp.path(), "lexicon-us-en.txt");
    touch(tmp.path(), "lexicon-zh.txt");
    touch(tmp.path(), "date-zh.fst");
    touch(tmp.path(), "number-zh.fst");
    touch(tmp.path(), "phone-zh.fst");
    let _ = TtsEngine::new(tmp.path(), 2);
}

#[test]
#[should_panic(expected = "sherpa-onnx not initialized")]
fn tts_new_kokoro_en_lexicon_only() {
    let tmp = tempfile::tempdir().unwrap();
    touch(tmp.path(), "voices.bin");
    touch(tmp.path(), "model.onnx");
    touch(tmp.path(), "tokens.txt");
    touch(tmp.path(), "lexicon-us-en.txt");
    let _ = TtsEngine::new(tmp.path(), 2);
}

#[test]
#[should_panic(expected = "sherpa-onnx not initialized")]
fn tts_new_kokoro_zh_lexicon_only() {
    let tmp = tempfile::tempdir().unwrap();
    touch(tmp.path(), "voices.bin");
    touch(tmp.path(), "model.onnx");
    touch(tmp.path(), "tokens.txt");
    touch(tmp.path(), "lexicon-zh.txt");
    let _ = TtsEngine::new(tmp.path(), 2);
}

#[test]
#[should_panic(expected = "sherpa-onnx not initialized")]
fn tts_new_kokoro_no_lexicon_no_fsts() {
    let tmp = tempfile::tempdir().unwrap();
    touch(tmp.path(), "voices.bin");
    touch(tmp.path(), "model.onnx");
    touch(tmp.path(), "tokens.txt");
    // 无 lexicon / 无 fst → 空串分支
    let _ = TtsEngine::new(tmp.path(), 2);
}

// ---------------------------------------------------------------------------
// build_model_config / build_model_config_with_kokoro —— 纯函数直接断言
// ---------------------------------------------------------------------------

#[test]
fn build_model_config_vits_active_others_empty() {
    let empty = sherpa::null_cstr();
    let model = sherpa::to_cstr("m.onnx");
    let vits = sherpa::SherpaOnnxOfflineTtsVitsModelConfig {
        model: model.as_ptr(),
        lexicon: empty,
        tokens: empty,
        data_dir: empty,
        noise_scale: 0.1,
        noise_scale_w: 0.2,
        length_scale: 1.0,
        dict_dir: empty,
    };
    let provider = sherpa::to_cstr("cpu");
    let cfg = build_model_config(vits, 4, provider.as_ptr(), empty);

    assert_eq!(cfg.num_threads, 4);
    assert_eq!(cfg.debug, 0);
    assert_eq!(cfg.provider, provider.as_ptr());
    // VITS 原样透传
    assert_eq!(cfg.vits.model, model.as_ptr());
    assert_eq!(cfg.vits.noise_scale, 0.1);
    // 其余引擎槽位全部填 empty
    assert_eq!(cfg.matcha.acoustic_model, empty);
    assert_eq!(cfg.kokoro.model, empty);
    assert_eq!(cfg.kokoro.voices, empty);
    assert_eq!(cfg.kitten.model, empty);
    assert_eq!(cfg.zipvoice.encoder, empty);
    assert_eq!(cfg.pocket.lm_flow, empty);
    assert_eq!(cfg.supertonic.vocoder, empty);
}

// ---------------------------------------------------------------------------
// build_kokoro_config 直调 voices 缺失臂 + 白盒 generate/Drop
// new() 用 voices.bin 探测分支，voices 缺失时永远走 VITS——kokoro 的
// voices.bin fail-fast 臂只能直调私有构造函数触达。
// ---------------------------------------------------------------------------

#[test]
fn tts_build_kokoro_direct_missing_voices_bails() {
    let tmp = tempfile::tempdir().unwrap();
    touch(tmp.path(), "model.onnx");
    let err = format!(
        "{:#}",
        TtsEngine::build_kokoro_config(tmp.path(), 1).expect_err("must fail")
    );
    assert!(err.contains("Kokoro voices.bin not found"), "{err}");
}

#[test]
#[should_panic(expected = "sherpa-onnx not initialized")]
fn tts_new_kokoro_full_fixture_with_espeak_data_and_dict_dirs() {
    // data_dir / dict_dir 存在分支（204-208 / 211-215 的 exists=true 臂）
    let tmp = tempfile::tempdir().unwrap();
    touch(tmp.path(), "voices.bin");
    touch(tmp.path(), "model.onnx");
    touch(tmp.path(), "tokens.txt");
    std::fs::create_dir_all(tmp.path().join("espeak-ng-data")).unwrap();
    std::fs::create_dir_all(tmp.path().join("dict")).unwrap();
    let _ = TtsEngine::new(tmp.path(), 2);
}

/// 白盒构造 TtsEngine（不触发任何 FFI 构造；tts 指针为 null）。
fn null_tts_engine() -> TtsEngine {
    TtsEngine {
        inner: std::sync::Mutex::new(TtsInner {
            tts: std::ptr::null(),
        }),
        model_dir: std::path::PathBuf::from("."),
        num_threads: 1,
        is_kokoro: false,
        sample_rate: 44100,
    }
}

#[test]
fn tts_generate_null_engine_panics_at_symbol_lookup() {
    // generate 的 normalize → cstr 封送 → lock 取指针 → FFI 符号查找全链路。
    // Drop 也 panic → catch_panic_msg + forget（见 test_util.rs）。
    let engine = null_tts_engine();
    let msg = crate::test_util::catch_panic_msg(|| engine.generate("你好 world", 0, 1.0));
    assert!(msg.contains("sherpa-onnx not initialized"), "{msg}");
    std::mem::forget(engine);
}

#[test]
#[should_panic(expected = "sherpa-onnx not initialized")]
fn tts_drop_null_engine_panics_at_destroy() {
    let _ = null_tts_engine();
}

// ---------------------------------------------------------------------------
// map_fullwidth_punct 直测（normalize 已覆盖逗/顿/句/问/叹，补分号冒号）
// ---------------------------------------------------------------------------

#[test]
fn map_fullwidth_punct_semicolon_and_colon() {
    assert_eq!(map_fullwidth_punct('；'), ';');
    assert_eq!(map_fullwidth_punct('：'), ':');
    // 非标点原样返回
    assert_eq!(map_fullwidth_punct('汉'), '汉');
    assert_eq!(map_fullwidth_punct('a'), 'a');
}

#[test]
fn build_model_config_with_kokoro_kokoro_active_vits_empty() {
    let empty = sherpa::null_cstr();
    let vits = sherpa::SherpaOnnxOfflineTtsVitsModelConfig {
        model: empty,
        lexicon: empty,
        tokens: empty,
        data_dir: empty,
        noise_scale: 0.0,
        noise_scale_w: 0.0,
        length_scale: 1.0,
        dict_dir: empty,
    };
    let voices = sherpa::to_cstr("voices.bin");
    let kokoro = sherpa::SherpaOnnxOfflineTtsKokoroModelConfig {
        model: empty,
        voices: voices.as_ptr(),
        tokens: empty,
        data_dir: empty,
        length_scale: 1.0,
        dict_dir: empty,
        lexicon: empty,
        lang: empty,
    };
    let provider = sherpa::to_cstr("cpu");
    let cfg = build_model_config_with_kokoro(vits, kokoro, 2, provider.as_ptr(), empty);

    assert_eq!(cfg.num_threads, 2);
    assert_eq!(cfg.kokoro.voices, voices.as_ptr());
    // VITS 槽位保持 empty
    assert_eq!(cfg.vits.model, empty);
    assert_eq!(cfg.vits.lexicon, empty);
    assert_eq!(cfg.matcha.vocoder, empty);
    assert_eq!(cfg.kitten.data_dir, empty);
    assert_eq!(cfg.zipvoice.decoder, empty);
    assert_eq!(cfg.pocket.vocab_json, empty);
    assert_eq!(cfg.supertonic.tts_json, empty);
}

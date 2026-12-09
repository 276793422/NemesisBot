//! `config.knowledge.json` 配置面测试 — serde 缺省 / 校验 / 原子写读回 /
//! fail-closed 读盘（缺失、坏 JSON、违形文档一律 Default）。

use super::*;
use std::path::PathBuf;

fn tmp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nemesis_knowledge_cfg_{}_{}",
        name,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// 平台中立绝对路径夹具：validator 用 `Path::is_absolute()`（平台语义——
/// `C:/D:/` 形态在 Linux 无盘符前缀组件 = 相对路径，被诚实拒绝），CI
/// Linux inline 腿 knowledge 四连红的根因是夹具硬编码 Windows 路径而非
/// 产品代码。按平台构造真实绝对路径，validate 各臂两平台全覆盖（cfg
/// 门控会把 Linux 侧覆盖归零）。
fn abs_root(tag: &str) -> String {
    if cfg!(windows) {
        format!("C:/kb_{tag}")
    } else {
        format!("/tmp/kb_{tag}")
    }
}

#[test]
fn test_default_is_disabled_and_empty() {
    let cfg = KnowledgeConfig::default();
    assert!(!cfg.enabled);
    assert!(cfg.pairs.is_empty());
    // 缺省 JSON 文档 = 全 default（fail-closed）。
    let v: KnowledgeConfig = serde_json::from_str("{}").unwrap();
    assert!(!v.enabled);
}

#[test]
fn test_tiangong_load_defaults_to_pointer() {
    let v: KnowledgeConfig = serde_json::from_str(
        r#"{"enabled":true,"pairs":[{"code_root":"C:/a","info_root":"C:/b"}]}"#,
    )
    .unwrap();
    assert_eq!(v.pairs[0].tiangong_load, TIANGONG_LOAD_POINTER);
}

#[test]
fn test_validate_rejects_relative_and_unknown_mode_and_overlap() {
    let base = KnowledgeConfig {
        enabled: true,
        pairs: vec![KnowledgePair {
            code_root: abs_root("code"),
            info_root: abs_root("info"),
            tiangong_load: TIANGONG_LOAD_POINTER.into(),
        }],
        tiangong: None,
    };
    assert!(validate_knowledge_config(&base).is_ok());

    // 相对路径拒绝（`code` 两平台都不是绝对路径）。
    let rel = KnowledgeConfig {
        enabled: true,
        pairs: vec![KnowledgePair {
            code_root: "code".into(),
            info_root: abs_root("info"),
            tiangong_load: "pointer".into(),
        }],
        tiangong: None,
    };
    assert!(validate_knowledge_config(&rel).is_err());

    // 未知模式 loud 拒绝。
    let bad_mode = KnowledgeConfig {
        enabled: true,
        pairs: vec![KnowledgePair {
            code_root: abs_root("code"),
            info_root: abs_root("info"),
            tiangong_load: "eager".into(),
        }],
        tiangong: None,
    };
    assert!(validate_knowledge_config(&bad_mode).is_err());

    // code_root 重叠拒绝（含父子包含形态）。
    let overlap = KnowledgeConfig {
        enabled: true,
        pairs: vec![
            KnowledgePair {
                code_root: abs_root("code"),
                info_root: abs_root("info"),
                tiangong_load: "pointer".into(),
            },
            KnowledgePair {
                code_root: format!("{}/src", abs_root("code")),
                info_root: abs_root("info2"),
                tiangong_load: "pointer".into(),
            },
        ],
        tiangong: None,
    };
    assert!(validate_knowledge_config(&overlap).is_err());

    // 半截字符串不算重叠（X/b 与 X/bc 组件级无前缀关系）。
    let not_overlap = KnowledgeConfig {
        enabled: true,
        pairs: vec![
            KnowledgePair {
                code_root: format!("{}/b", abs_root("a")),
                info_root: abs_root("i1"),
                tiangong_load: "pointer".into(),
            },
            KnowledgePair {
                code_root: format!("{}/bc", abs_root("a")),
                info_root: abs_root("i2"),
                tiangong_load: "pointer".into(),
            },
        ],
        tiangong: None,
    };
    assert!(validate_knowledge_config(&not_overlap).is_ok());
}

#[test]
fn test_validate_rejects_code_info_nesting() {
    // 防线（2026-12-04 边界批）：code↔info 嵌套（含相等）全向 loud 拒。
    fn one(code: String, info: String) -> KnowledgeConfig {
        KnowledgeConfig {
            enabled: true,
            pairs: vec![KnowledgePair {
                code_root: code,
                info_root: info,
                tiangong_load: "pointer".into(),
            }],
            tiangong: None,
        }
    }
    // 同配对：库在码内（生成枚举把库当代码扫描=自喂）。
    let info_in_code = one(abs_root("proj"), format!("{}/kb", abs_root("proj")));
    assert!(validate_knowledge_config(&info_in_code).is_err());
    // 同配对：码在库内（伴生写进代码区）。
    let code_in_info = one(format!("{}/src", abs_root("lib")), abs_root("lib"));
    assert!(validate_knowledge_config(&code_in_info).is_err());
    // 同配对：相等（完全退化）。
    let same = one(abs_root("same"), abs_root("same"));
    assert!(validate_knowledge_config(&same).is_err());
    // 跨配对：pair1 的库落在 pair2 的码内（pair2 枚举面吃进 pair1 的库）。
    let cross = KnowledgeConfig {
        enabled: true,
        pairs: vec![
            KnowledgePair {
                code_root: abs_root("p1"),
                info_root: format!("{}/docs", abs_root("p2")),
                tiangong_load: "pointer".into(),
            },
            KnowledgePair {
                code_root: abs_root("p2"),
                info_root: abs_root("i2"),
                tiangong_load: "pointer".into(),
            },
        ],
        tiangong: None,
    };
    assert!(validate_knowledge_config(&cross).is_err());
    // 跨配对反向：pair2 的码落在 pair1 的库内（agent 写面互相穿仓）。
    let cross_rev = KnowledgeConfig {
        enabled: true,
        pairs: vec![
            KnowledgePair {
                code_root: abs_root("p1"),
                info_root: abs_root("i1"),
                tiangong_load: "pointer".into(),
            },
            KnowledgePair {
                code_root: format!("{}/inner", abs_root("i1")),
                info_root: abs_root("i2"),
                tiangong_load: "pointer".into(),
            },
        ],
        tiangong: None,
    };
    assert!(validate_knowledge_config(&cross_rev).is_err());
    // 半截字符串不算嵌套（组件级前缀语义与重叠检查一致）。
    let half = one(
        format!("{}/bc", abs_root("a")),
        format!("{}/b", abs_root("a")),
    );
    assert!(validate_knowledge_config(&half).is_ok());
    // 互不相干的两配对照常合法。
    let ok = KnowledgeConfig {
        enabled: true,
        pairs: vec![
            KnowledgePair {
                code_root: abs_root("c1"),
                info_root: abs_root("i1"),
                tiangong_load: "pointer".into(),
            },
            KnowledgePair {
                code_root: abs_root("c2"),
                info_root: abs_root("i2"),
                tiangong_load: "pointer".into(),
            },
        ],
        tiangong: None,
    };
    assert!(validate_knowledge_config(&ok).is_ok());
}

#[test]
fn test_validate_rejects_info_info_overlap() {
    // （2026-12-04 第二轮自查） 任两配对的知识库目录互为前缀（含相等、
    // 含跨配对）→ loud 拒——meta 互踩、full 孤儿清扫互删对方伴生、父库
    // 清扫下钻子库。与 code↔code 重叠检查同款组件级前缀语义。
    fn pair(code: String, info: String) -> KnowledgePair {
        KnowledgePair {
            code_root: code,
            info_root: info,
            tiangong_load: "pointer".into(),
        }
    }
    // 相等：两任务写同一 tiangong.meta.json。
    let same = KnowledgeConfig {
        enabled: true,
        pairs: vec![
            pair(abs_root("p1"), abs_root("kb")),
            pair(abs_root("p2"), abs_root("kb")),
        ],
        tiangong: None,
    };
    assert!(validate_knowledge_config(&same).is_err());
    // 跨配对嵌套：pair2 的库落在 pair1 的库内（父库 full 清扫下钻子库）。
    let nested = KnowledgeConfig {
        enabled: true,
        pairs: vec![
            pair(abs_root("p1"), abs_root("kb")),
            pair(abs_root("p2"), format!("{}/sub", abs_root("kb"))),
        ],
        tiangong: None,
    };
    assert!(validate_knowledge_config(&nested).is_err());
    // 反向嵌套同罪。
    let nested_rev = KnowledgeConfig {
        enabled: true,
        pairs: vec![
            pair(abs_root("p1"), format!("{}/sub", abs_root("kb"))),
            pair(abs_root("p2"), abs_root("kb")),
        ],
        tiangong: None,
    };
    assert!(validate_knowledge_config(&nested_rev).is_err());
    // 半截字符串不算重叠；互不相干两库合法。
    let half = KnowledgeConfig {
        enabled: true,
        pairs: vec![
            pair(abs_root("p1"), format!("{}/kb", abs_root("a"))),
            pair(abs_root("p2"), format!("{}/kbc", abs_root("a"))),
        ],
        tiangong: None,
    };
    assert!(validate_knowledge_config(&half).is_ok());
}

#[test]
fn test_save_load_roundtrip() {
    let dir = tmp_dir("roundtrip");
    let path = dir.join("config.knowledge.json");
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![KnowledgePair {
            code_root: abs_root("work"),
            info_root: abs_root("work_info"),
            tiangong_load: TIANGONG_LOAD_FULL.into(),
        }],
        tiangong: None,
    };
    save_knowledge_config(&path, &cfg).unwrap();
    let loaded = load_knowledge_config(&path);
    assert_eq!(loaded, cfg);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_missing_and_malformed_fail_closed() {
    // 缺席文件 = Default。
    let cfg = load_knowledge_config(Path::new("Z:/nonexistent/config.knowledge.json"));
    assert!(!cfg.enabled);

    // 坏 JSON = Default。
    let dir = tmp_dir("badjson");
    let path = dir.join("config.knowledge.json");
    std::fs::write(&path, "not json at all {{{").unwrap();
    assert!(!load_knowledge_config(&path).enabled);

    // 形状非法（数组文档）= Default。
    std::fs::write(&path, "[]").unwrap();
    assert!(!load_knowledge_config(&path).enabled);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_save_rejects_invalid_before_write() {
    let dir = tmp_dir("reject");
    let path = dir.join("config.knowledge.json");
    let bad = KnowledgeConfig {
        enabled: true,
        pairs: vec![KnowledgePair {
            code_root: "relative/path".into(),
            info_root: abs_root("info"),
            tiangong_load: "pointer".into(),
        }],
        tiangong: None,
    };
    assert!(save_knowledge_config(&path, &bad).is_err());
    // 校验失败不落盘。
    assert!(!path.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_io_error_fail_closed() {
    // 第六轮横扫 2026-11-27：读盘 IO 错误分臂——路径指向目录（读失败
    // 非 NotFound：Windows Access denied / Unix EISDIR，恒 ≠ NotFound）
    // → Default 关闭态（实现侧带 WARN，行为面锁定 fail-closed）。
    let dir = tmp_dir("ioerr");
    std::fs::create_dir_all(dir.join("not_a_file")).unwrap();
    let cfg = load_knowledge_config(&dir.join("not_a_file"));
    assert!(!cfg.enabled);
    assert!(cfg.pairs.is_empty());

    // 缺席（NotFound）臂同 Default——既有语义保持。
    assert!(!load_knowledge_config(&dir.join("absent.json")).enabled);
    let _ = std::fs::remove_dir_all(&dir);
}

// 第十轮横扫（2026-11-27）：控制字符拒绝（ini 写穿透行是行格式，根含
// LF/CR 即 Sandboxie 指令注入槽——源头 loud 拒绝，sink 兜底在
// nemesis-sandbox ini::write_through_directives）+ 配对数上限（声明扫描
// 与放行面成本线性放大）。

#[test]
fn test_validate_rejects_control_chars_in_roots() {
    let mk = |code: &str, info: &str| KnowledgeConfig {
        enabled: true,
        pairs: vec![KnowledgePair {
            code_root: code.into(),
            info_root: info.into(),
            tiangong_load: TIANGONG_LOAD_POINTER.into(),
        }],
        tiangong: None,
    };
    // LF 注入形态（绝对路径形态合法，控制字符拒绝）——code / info 双侧。
    let lf_code = format!("{}/kb\nOpenFilePath=C:", abs_root("code"));
    let cr_info = format!("{}\rx", abs_root("info"));
    let tab_code = format!("{}\tde", abs_root("co"));
    assert!(validate_knowledge_config(&mk(&lf_code, &abs_root("info"))).is_err());
    assert!(validate_knowledge_config(&mk(&abs_root("code"), &cr_info)).is_err());
    // TAB 同类（全部 Cc 控制字符一网打尽）。
    assert!(validate_knowledge_config(&mk(&tab_code, &abs_root("info"))).is_err());
    // 干净配置照常通过。
    assert!(validate_knowledge_config(&mk(&abs_root("code"), &abs_root("info"))).is_ok());
}

#[test]
fn test_validate_caps_pair_count() {
    let mk = |n: usize| KnowledgeConfig {
        enabled: true,
        pairs: (0..n)
            .map(|i| KnowledgePair {
                code_root: abs_root(&format!("p{i}")),
                info_root: abs_root(&format!("i{i}")),
                tiangong_load: TIANGONG_LOAD_POINTER.into(),
            })
            .collect(),
        tiangong: None,
    };
    assert!(validate_knowledge_config(&mk(MAX_KNOWLEDGE_PAIRS)).is_ok());
    assert!(validate_knowledge_config(&mk(MAX_KNOWLEDGE_PAIRS + 1)).is_err());
}

/// 第十二轮横扫（2026-11-27）：Windows 路径形态类——前导/尾随空白与
/// Windows 尾点。词法前缀比对（redirect/pair 重叠）按字面组件走，而
/// Windows FS 命中路径时剥尾空白/尾点：带修饰的配置 = fence 容忍
/// （canonicalize 归一）但 redirect 永不命中 = 功能静默失效 → 保存面
/// loud 拒绝优于静默失效。
#[test]
fn test_validate_rejects_padded_and_trailing_dot_roots() {
    let mk = |code: &str, info: &str| KnowledgeConfig {
        enabled: true,
        pairs: vec![KnowledgePair {
            code_root: code.into(),
            info_root: info.into(),
            tiangong_load: TIANGONG_LOAD_POINTER.into(),
        }],
        tiangong: None,
    };
    // 尾随空白（全平台）：code / info 双侧。夹具走 abs_root（平台中立
    // 绝对路径，BUG-20261201-145）：硬编码 C:/ 形态在 Linux 是相对路径，
    // 被校验器诚实拒绝，干净形态 is_ok 断言必红。
    let clean_code = abs_root("code");
    let clean_info = abs_root("info");
    assert!(validate_knowledge_config(&mk(&format!("{clean_code} "), &clean_info)).is_err());
    assert!(validate_knowledge_config(&mk(&clean_code, &format!("{clean_info} "))).is_err());
    // 前导空白同类。
    assert!(validate_knowledge_config(&mk(&format!(" {clean_code}"), &clean_info)).is_err());
    // 干净形态照常通过。
    assert!(validate_knowledge_config(&mk(&clean_code, &clean_info)).is_ok());
    // 尾点：仅 Windows 拒绝（Win32 路径归一剥尾点 → 字面比对永不命中）；
    // Unix 尾点是合法路径字符，必须放行。
    #[cfg(windows)]
    {
        assert!(validate_knowledge_config(&mk(&format!("{clean_code}."), &clean_info)).is_err());
        assert!(validate_knowledge_config(&mk(&clean_code, &format!("{clean_info}."))).is_err());
    }
    #[cfg(not(windows))]
    {
        assert!(validate_knowledge_config(&mk(&format!("{clean_code}."), &clean_info)).is_ok());
    }
}

// ── 天工段（2026-12-03 天工系统计划 §六）─────────────────────────────────

/// 缺省键 = None（引擎按全缺省运行；老配置零迁移）。
#[test]
fn test_tiangong_section_absent_defaults_to_none() {
    let v: KnowledgeConfig = serde_json::from_str(r#"{"enabled":true,"pairs":[]}"#).unwrap();
    assert!(v.tiangong.is_none());
}

/// typed 字段随 wire 回传即保真（round-trip 保留——抹键回归锁，B2 弹窗
/// 展开既有 config 修复的 handler 侧断言同源）。
#[test]
fn test_tiangong_section_roundtrip_preserved() {
    let raw = r#"{"enabled":true,"pairs":[],"tiangong":{"max_files_per_run":100,"concurrency":2,"file_retry":3,"single_file_read_cap_bytes":1024}}"#;
    let v: KnowledgeConfig = serde_json::from_str(raw).unwrap();
    let t = v.tiangong.as_ref().expect("tiangong 段应解析在场");
    assert_eq!(t.max_files_per_run, 100);
    assert_eq!(t.concurrency, 2);
    assert_eq!(t.file_retry, 3);
    assert_eq!(t.single_file_read_cap_bytes, 1024);
    // 序列化回读逐字段不变。
    let body = serde_json::to_string(&v).unwrap();
    let v2: KnowledgeConfig = serde_json::from_str(&body).unwrap();
    assert_eq!(v.tiangong, v2.tiangong);
}

/// 段落形状非法（"tiangong": "yes"）→ 整份 config 解析失败 → load 按
/// 关闭处理（fail-closed 契约，不特殊豁免；计划 §六已知形态注记）。
#[test]
fn test_tiangong_bad_shape_fails_whole_config_fail_closed() {
    let v = load_knowledge_config(&tmp_dir("bad_shape").join("cfg.json"));
    assert!(!v.enabled, "缺席配置 = 关闭");
    // 手写坏形状文件。
    let dir = tmp_dir("bad_shape2");
    let p = dir.join("config.knowledge.json");
    std::fs::write(&p, r#"{"enabled":true,"pairs":[],"tiangong":"yes"}"#).unwrap();
    let v = load_knowledge_config(&p);
    assert!(!v.enabled, "形状非法 = 整体关闭（fail-closed）");
    assert!(v.tiangong.is_none());
}

/// 缺键字段走 per-field default（部分覆盖合法）。
#[test]
fn test_tiangong_partial_fields_take_defaults() {
    let v: KnowledgeConfig =
        serde_json::from_str(r#"{"enabled":true,"pairs":[],"tiangong":{"concurrency":8}}"#)
            .unwrap();
    let t = v.tiangong.as_ref().expect("段应在场");
    assert_eq!(t.concurrency, 8);
    assert_eq!(t.max_files_per_run, 2000);
    assert_eq!(t.file_retry, 2);
    assert_eq!(t.single_file_read_cap_bytes, 524_288);
}

/// 保存面数值校验：并发/重试 0 拒绝；cap 0 与超 16MiB 拒绝；
/// max_files_per_run=0（不限）合法。
#[test]
fn test_validate_rejects_bad_tiangong_numbers() {
    let mk = |t: TiangongConfig| KnowledgeConfig {
        enabled: true,
        pairs: vec![KnowledgePair {
            code_root: abs_root("code"),
            info_root: abs_root("info"),
            tiangong_load: TIANGONG_LOAD_POINTER.into(),
        }],
        tiangong: Some(t),
    };
    assert!(validate_knowledge_config(&mk(TiangongConfig::default())).is_ok());
    assert!(
        validate_knowledge_config(&mk(TiangongConfig {
            max_files_per_run: 0,
            ..TiangongConfig::default()
        }))
        .is_ok()
    );
    assert!(
        validate_knowledge_config(&mk(TiangongConfig {
            concurrency: 0,
            ..TiangongConfig::default()
        }))
        .is_err()
    );
    assert!(
        validate_knowledge_config(&mk(TiangongConfig {
            file_retry: 0,
            ..TiangongConfig::default()
        }))
        .is_err()
    );
    assert!(
        validate_knowledge_config(&mk(TiangongConfig {
            single_file_read_cap_bytes: 0,
            ..TiangongConfig::default()
        }))
        .is_err()
    );
    assert!(
        validate_knowledge_config(&mk(TiangongConfig {
            single_file_read_cap_bytes: TIANGONG_READ_CAP_MAX_BYTES + 1,
            ..TiangongConfig::default()
        }))
        .is_err()
    );
}

// -------------------------------------------------------------------------
// 运行面操作性校验（validate_knowledge_config_operational，2026-12-07 发现④）
// -------------------------------------------------------------------------

fn op_pair(code_root: &str, info_root: &str) -> KnowledgeConfig {
    KnowledgeConfig {
        enabled: true,
        pairs: vec![KnowledgePair {
            code_root: code_root.into(),
            info_root: info_root.into(),
            tiangong_load: TIANGONG_LOAD_POINTER.into(),
        }],
        tiangong: None,
    }
}

#[test]
fn test_operational_rejects_missing_code_root() {
    let ws = tmp_dir("op_ws");
    let cfg = op_pair(&abs_root("ghost_code"), &abs_root("ghost_info"));
    let err = validate_knowledge_config_operational(&cfg, &ws).expect_err("不存在项目目录必须拒");
    assert!(err.contains("项目目录不存在或不是目录"), "实际错误：{err}");
}

#[test]
fn test_operational_rejects_code_root_is_file() {
    let ws = tmp_dir("op_ws2");
    let code_file = ws.parent().unwrap().join(format!(
        "nemesis_knowledge_cfg_codefile_{}.txt",
        std::process::id()
    ));
    std::fs::write(&code_file, b"x").unwrap();
    let cfg = op_pair(&code_file.to_string_lossy(), &abs_root("info"));
    let err = validate_knowledge_config_operational(&cfg, &ws).expect_err("文件形态必须拒");
    assert!(err.contains("项目目录不存在或不是目录"), "实际错误：{err}");
    let _ = std::fs::remove_file(&code_file);
}

#[test]
fn test_operational_accepts_real_dir() {
    let ws = tmp_dir("op_ws3");
    let code = tmp_dir("op_code");
    // info 不存在 = 放行（生成面 create_dir_all 建）。
    let cfg = op_pair(&code.to_string_lossy(), &abs_root("fresh_info"));
    validate_knowledge_config_operational(&cfg, &ws).expect("真实目录 + 缺席 info 必须放行");
}

#[test]
fn test_operational_rejects_code_overlapping_workspace() {
    // workspace 自身作为 code_root（相等 = 双向重叠）。
    let ws = tmp_dir("op_ws4");
    let cfg = op_pair(&ws.to_string_lossy(), &abs_root("info"));
    let err = validate_knowledge_config_operational(&cfg, &ws).expect_err("重叠必须拒");
    assert!(err.contains("重叠"), "实际错误：{err}");
}

#[test]
fn test_operational_rejects_code_containing_workspace() {
    // workspace 是 code_root 的子目录（code ⊇ ws 祖先形态）。
    let code = tmp_dir("op_code5");
    let ws = code.join("inner_ws");
    std::fs::create_dir_all(&ws).unwrap();
    let cfg = op_pair(&code.to_string_lossy(), &abs_root("info"));
    let err = validate_knowledge_config_operational(&cfg, &ws).expect_err("祖先形态必须拒");
    assert!(err.contains("重叠"), "实际错误：{err}");
}

#[test]
fn test_operational_rejects_info_is_file() {
    let ws = tmp_dir("op_ws6");
    let code = tmp_dir("op_code6");
    let info_file = ws.parent().unwrap().join(format!(
        "nemesis_knowledge_cfg_infofile_{}.txt",
        std::process::id()
    ));
    std::fs::write(&info_file, b"x").unwrap();
    let cfg = op_pair(&code.to_string_lossy(), &info_file.to_string_lossy());
    let err = validate_knowledge_config_operational(&cfg, &ws).expect_err("文件形态 info 必须拒");
    assert!(err.contains("是文件"), "实际错误：{err}");
    let _ = std::fs::remove_file(&info_file);
}

#[test]
fn test_operational_rejects_info_containing_workspace() {
    // info_root 罩住主工作区（info ⊇ ws）。
    let info = tmp_dir("op_info7");
    let ws = info.join("inner_ws");
    std::fs::create_dir_all(&ws).unwrap();
    let code = tmp_dir("op_code7");
    let cfg = op_pair(&code.to_string_lossy(), &info.to_string_lossy());
    let err = validate_knowledge_config_operational(&cfg, &ws).expect_err("info ⊇ ws 必须拒");
    assert!(err.contains("包含主工作区"), "实际错误：{err}");
}

#[test]
fn test_operational_info_inside_workspace_is_allowed() {
    // workspace ⊇ info（知识库落在主工作区内部）= 放行（合法形态）。
    let ws = tmp_dir("op_ws8");
    let code = tmp_dir("op_code8");
    let info = ws.join("kb_store");
    let cfg = op_pair(&code.to_string_lossy(), &info.to_string_lossy());
    validate_knowledge_config_operational(&cfg, &ws).expect("info 落主工作区内必须放行");
}

// ---- 拼写变体封堵（2026-12-08 三轮：operational 几何比对 canonical 化）----
// 修复前几何比对是纯词法 path_components_prefix_of——8.3 短名/verbatim/
// 尾点拼写变体与工作区指向同一真身却判「不重叠」→「主工作区不被吃进
// 镜像面」闸被绕过；消费端 redirect 是 canonical 判定（闸松于消费）。

#[test]
#[cfg(windows)]
fn test_operational_rejects_trailing_dot_spelling_variant() {
    // Win32 路径归一剥组件尾点：`ws.` 与 ws 是同一目录（is_dir() 真），
    // 词法不同、canonical 同——修复前可把工作区本体注册成 code_root/info。
    let ws = tmp_dir("op_ws_dot");
    let dotted = format!("{}.", ws.display());
    // 变体作为 code_root（code↔ws 重叠臂）。
    let cfg = op_pair(&dotted, &abs_root("info_dot"));
    let err = validate_knowledge_config_operational(&cfg, &ws).expect_err("尾点变体必须拒");
    assert!(err.contains("重叠"), "实际错误：{err}");
    // 变体作为 info_root（info ⊇ ws 臂——info 实际就是工作区本体）。
    let code = tmp_dir("op_code_dot");
    let cfg2 = op_pair(&code.to_string_lossy(), &dotted);
    let err2 = validate_knowledge_config_operational(&cfg2, &ws).expect_err("尾点变体 info 必须拒");
    assert!(err2.contains("包含主工作区"), "实际错误：{err2}");
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&code);
}

#[test]
#[cfg(windows)]
fn test_operational_rejects_verbatim_spelling_variant() {
    // verbatim（`\\?\` 前缀）拼写指向工作区本体：修复前 Prefix 组件结构
    // 不同 → 词法 miss；canonicalize 成功臂剥前缀收敛到真身 → 重叠命中。
    let ws = tmp_dir("op_ws_verbatim");
    let verbatim = format!(r"\\?\{}", ws.display());
    let cfg = op_pair(&verbatim, &abs_root("info_verbatim"));
    let err = validate_knowledge_config_operational(&cfg, &ws).expect_err("verbatim 变体必须拒");
    assert!(err.contains("重叠"), "实际错误：{err}");
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
#[cfg(unix)]
fn test_operational_rejects_symlink_spelling_variant() {
    // Unix 符号链接拼写指向工作区本体：canonicalize 解链收敛到真身。
    let ws = tmp_dir("op_ws_link");
    let link = ws
        .parent()
        .unwrap()
        .join(format!("nemesis_knowledge_cfg_link_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&link);
    std::os::unix::fs::symlink(&ws, &link).unwrap();
    let cfg = op_pair(&link.to_string_lossy(), &abs_root("info_link"));
    let err = validate_knowledge_config_operational(&cfg, &ws).expect_err("符号链接变体必须拒");
    assert!(err.contains("重叠"), "实际错误：{err}");
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&link);
}

#[test]
#[cfg(windows)]
fn test_operational_trailing_dot_variant_nonexistent_info_still_caught() {
    // 不存在路径的尾点变体（canonicalize 失败臂）：`ghost_info.` 尾点剥离
    // 后与同目录已注册的真名碰撞形态不在此测——本测钉的是「不存在的
    // 尾点 info 指向工作区本体拼写」：`ws.` 不存在（真身 ws 在）也必须
    // 被词法尾点剥离臂抓到（生成期 create_dir_all 会把它建到真名上）。
    let ws = tmp_dir("op_ws_dot_ghost");
    let dotted_real = format!("{}.", ws.display());
    std::fs::remove_dir_all(&ws).unwrap(); // 只留拼写，不留真身
    let code = tmp_dir("op_code_dot_ghost");
    let cfg = op_pair(&code.to_string_lossy(), &dotted_real);
    let err = validate_knowledge_config_operational(&cfg, &ws).expect_err("不存在尾点变体也必须拒");
    assert!(err.contains("包含主工作区"), "实际错误：{err}");
    let _ = std::fs::remove_dir_all(&code);
}

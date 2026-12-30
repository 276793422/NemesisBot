//! verify 门面单测（纯逻辑面；PE 依赖的降级/找回链路在 m5_live 实弹）。

use super::{pre_attach_guard, render_recover_md, sha256_hex, verify_profile, write_once_report};
use crate::profile::{
    AttachInfo, FunctionDef, LocateKind, LocateSpec, Machine, Profile, ProfileStatus, ProfileStore,
    SCHEMA_VERSION, TargetFingerprint, Verification, VerifyPolicy,
};
use std::path::PathBuf;

fn minimal_profile(file_sha256: Option<String>) -> Profile {
    Profile {
        schema_version: SCHEMA_VERSION,
        profile_id: "zw-pro-vt0001".to_string(),
        name: "verify-test".to_string(),
        created_at: chrono::Utc::now(),
        last_verified_at: chrono::Utc::now(),
        status: ProfileStatus::Active,
        target: TargetFingerprint {
            exe_name: "target.exe".to_string(),
            exe_path_hint: None,
            machine: Machine::X64,
            file_sha256,
            version_resource: Default::default(),
            verify_policy: VerifyPolicy::HashOrVersion,
        },
        attach: AttachInfo::default(),
        functions: vec![FunctionDef {
            semantic: "推送".into(),
            locate: LocateSpec {
                kind: LocateKind::BytePattern,
                module: None,
                pattern: Some("90 90".into()),
                rva: None,
            },
            conv: nemesis_ziwei_profile::model::Conv::MsX64,
            args: vec![],
            capture: None,
        }],
        data_structures: vec![],
        tools: vec![],
        verification: Verification {
            on_attach: vec!["file_sha256".into(), "anchors_vote>=1".into()],
            stale_action: Some("notify_user".into()),
        },
    }
}

fn tempdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ziwei_verify_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("tempdir");
    d
}

#[test]
fn status_transition_matrix() {
    use ProfileStatus::{Active, Revoked, Stale};
    assert!(Active.can_transition_to(Stale).is_ok());
    assert!(Stale.can_transition_to(Active).is_ok());
    assert!(Active.can_transition_to(Revoked).is_ok());
    assert!(Stale.can_transition_to(Revoked).is_ok());
    // 同态 no-op
    assert!(Active.can_transition_to(Active).is_ok());
    assert!(Stale.can_transition_to(Stale).is_ok());
    // Revoked 不可复活
    assert!(Revoked.can_transition_to(Active).is_err());
    assert!(Revoked.can_transition_to(Stale).is_err());
}

#[test]
fn pre_attach_guards() {
    let mut p = minimal_profile(Some("a".repeat(64)));
    assert!(pre_attach_guard(&p).is_ok());
    p.status = ProfileStatus::Stale;
    let e = pre_attach_guard(&p).unwrap_err();
    assert!(
        e.contains("已失效") && e.contains("recover"),
        "stale 文案带找回引导：{e}"
    );
    p.status = ProfileStatus::Revoked;
    assert!(pre_attach_guard(&p).unwrap_err().contains("已吊销"));
}

#[test]
fn first_verification_baselines_hash() {
    let ws = tempdir("baseline");
    let store = ProfileStore::new(&ws);
    let p = minimal_profile(None);
    store.save(&p, None).expect("入库");
    let exe = ws.join("target.exe");
    std::fs::write(&exe, b"V1-PAYLOAD").unwrap();
    let out = verify_profile(&store, &ws, &p, &exe).expect("首次验证");
    assert_eq!(out.report.verdict, super::Verdict::Active);
    assert!(out.report.notes.iter().any(|n| n.contains("基准已锚定")));
    let updated = out.profile_updated.expect("基准写回");
    assert_eq!(
        updated.target.file_sha256.as_deref(),
        Some(sha256_hex(b"V1-PAYLOAD").as_str())
    );
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn hash_match_is_active_without_rescan() {
    let ws = tempdir("hashok");
    let store = ProfileStore::new(&ws);
    let h = sha256_hex(b"V1-PAYLOAD");
    let p = minimal_profile(Some(h.clone()));
    store.save(&p, None).expect("入库");
    let exe = ws.join("target.exe");
    std::fs::write(&exe, b"V1-PAYLOAD").unwrap();
    let out = verify_profile(&store, &ws, &p, &exe).expect("验证");
    assert_eq!(out.report.verdict, super::Verdict::Active);
    assert!(out.report.hash_match);
    assert!(out.report.anchors.is_none(), "hash 一致不重扫");
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn revoked_profile_refuses_verify() {
    let ws = tempdir("revoked");
    let store = ProfileStore::new(&ws);
    let mut p = minimal_profile(Some("a".repeat(64)));
    p.status = ProfileStatus::Revoked;
    let exe = ws.join("target.exe");
    std::fs::write(&exe, b"x").unwrap();
    let e = verify_profile(&store, &ws, &p, &exe).unwrap_err();
    assert!(e.contains("已吊销"));
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn write_once_report_dedups_same_hash() {
    let ws = tempdir("once");
    let body = "{}";
    let (p1, e1) =
        write_once_report(&ws, "zw-pro-x", "deadbeef00deadbeef00", "stale", body).unwrap();
    assert!(e1, "首次落盘");
    let (p2, e2) =
        write_once_report(&ws, "zw-pro-x", "deadbeef00deadbeef00", "stale", body).unwrap();
    assert_eq!(p1, p2);
    assert!(!e2, "同 (profile, hash) 不重复打扰");
    // 不同 hash = 新事件，重新报告（marker 按前 8 hex 截断）
    let (_, e3) =
        write_once_report(&ws, "zw-pro-x", "feedface11feedface11", "stale", body).unwrap();
    assert!(e3);
    let _ = std::fs::remove_dir_all(&ws);
}

// 注：stale/degraded 全链（锚投票 → 状态机 → 通知/事件 → 一次性去重）依赖
// 真实 PE 镜像做锚重扫——实弹覆盖在 tests/ziwei_m5_live.rs（dummy-draw 真
// 夹具），此处不留假 PE。

#[test]
fn decode_utf16_in_buf_uses_wchar_count_and_checks_bounds() {
    // BUG-20261209-001：奇数偏移 + 完整 WCHAR 计数解码，且越界/空指针返回 None。
    let text = "Microsoft® Windows® Operating System";
    let wchars: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let mut buf = vec![0xAAu8]; // 故意 1 字节偏移测非对齐安全读取
    for u in &wchars {
        buf.extend_from_slice(&u.to_le_bytes());
    }
    let ptr = unsafe { buf.as_ptr().add(1) as *const std::ffi::c_void };
    let decoded = super::decode_utf16_in_buf(&buf, ptr, wchars.len()).expect("应完整解码");
    assert_eq!(decoded, text);

    // 越界 wchar_len 与空指针/外部指针必须安全拒绝
    assert!(super::decode_utf16_in_buf(&buf, ptr, wchars.len() + 1).is_none());
    assert!(super::decode_utf16_in_buf(&buf, std::ptr::null(), 1).is_none());
    let outside = 0u16;
    assert!(
        super::decode_utf16_in_buf(&buf, &outside as *const u16 as *const std::ffi::c_void, 1)
            .is_none()
    );
}

#[test]
fn fn_evaluable_anchors_all_hit_rejects_empty_bb_hash_only_and_partial() {
    // BUG-20261209-005：空锚、仅 bb_hash 锚、部分命中锚均不得误判为全命中。
    use nemesis_ziwei_rev::recover::AnchorRescan;

    let mk = |index: usize, function: &str, hit: bool, note: &str, excluded: bool| AnchorRescan {
        index,
        function: function.to_string(),
        kind: "byte_pattern".to_string(),
        hit,
        found_rva: hit.then_some(0x1000),
        hit_count: usize::from(hit),
        note: note.to_string(),
        excluded,
    };

    assert!(!super::fn_evaluable_anchors_all_hit(&[], "fn_empty"));

    let rows = vec![
        // BUG-20261212-049：bb_hash 行走结构化 excluded 标记（旧形态按
        // note 前缀匹配；字段化后语义不变）。
        mk(0, "fn_bb_only", false, "bb_hash(v1 未重扫)", true),
        mk(1, "fn_partial", true, "ok", false),
        mk(2, "fn_partial", false, "miss", false),
        mk(3, "fn_ok", true, "ok", false),
        mk(4, "fn_ok", true, "ok", false),
    ];
    assert!(!super::fn_evaluable_anchors_all_hit(&rows, "fn_bb_only"));
    assert!(!super::fn_evaluable_anchors_all_hit(&rows, "fn_partial"));
    assert!(super::fn_evaluable_anchors_all_hit(&rows, "fn_ok"));
    assert_eq!(
        super::hit_functions_from_rescan(&rows),
        vec!["fn_ok".to_string()],
        "hit_functions 只应返回全部可评估锚命中的函数"
    );
}

#[test]
fn normalize_hex_pattern_strips_all_whitespace_and_uppercases() {
    // BUG-20261209-005：与 parse_pattern 一致去全部空白并大小写归一。
    assert_eq!(
        super::normalize_hex_pattern("90\t90\n48\r\n8b a0"),
        "9090488BA0"
    );
}

fn minimal_valid_x64_pe() -> Vec<u8> {
    let mut f = vec![0u8; 0x600];
    f[0..2].copy_from_slice(b"MZ");
    f[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
    f[0x80..0x84].copy_from_slice(b"PE\0\0");
    f[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes());
    f[0x86..0x88].copy_from_slice(&1u16.to_le_bytes());
    f[0x94..0x96].copy_from_slice(&240u16.to_le_bytes());
    f[0x96..0x98].copy_from_slice(&0x0022u16.to_le_bytes());
    let opt = 0x98usize;
    f[opt..opt + 2].copy_from_slice(&0x020Bu16.to_le_bytes());
    f[opt + 16..opt + 20].copy_from_slice(&0x1000u32.to_le_bytes());
    f[opt + 24..opt + 32].copy_from_slice(&0x1400_0000u64.to_le_bytes());
    f[opt + 32..opt + 36].copy_from_slice(&0x1000u32.to_le_bytes());
    f[opt + 36..opt + 40].copy_from_slice(&0x200u32.to_le_bytes());
    f[opt + 56..opt + 60].copy_from_slice(&0x2000u32.to_le_bytes());
    f[opt + 60..opt + 64].copy_from_slice(&0x400u32.to_le_bytes());
    f[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes());
    let sec = opt + 240;
    f[sec..sec + 5].copy_from_slice(b".text");
    f[sec + 8..sec + 12].copy_from_slice(&0x100u32.to_le_bytes());
    f[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes());
    f[sec + 16..sec + 20].copy_from_slice(&0x200u32.to_le_bytes());
    f[sec + 20..sec + 24].copy_from_slice(&0x400u32.to_le_bytes());
    f[sec + 36..sec + 40].copy_from_slice(&0x6000_0020u32.to_le_bytes());
    f[0x400] = 0xC3;
    f
}

#[test]
fn recover_confirm_refuses_empty_functions_and_zero_anchor_functions() {
    // BUG-20261209-005：无函数或函数无任何可评估锚时，recover_confirm 不得将 Stale 误升 Active。
    let ws = tempdir("recover-empty");
    let store = ProfileStore::new(&ws);
    let exe = ws.join("minimal.exe");
    std::fs::write(&exe, minimal_valid_x64_pe()).expect("write minimal pe");

    // 1) functions 为空
    let empty_anchors = nemesis_ziwei_profile::anchors::AnchorSet {
        profile_id: "zw-pro-vt0002".to_string(),
        anchors: Vec::new(),
    };
    let mut p_empty = minimal_profile(Some("0".repeat(64)));
    p_empty.profile_id = "zw-pro-vt0002".to_string();
    p_empty.status = ProfileStatus::Stale;
    p_empty.functions.clear();
    store.save(&p_empty, Some(&empty_anchors)).unwrap();
    let out = super::recover_confirm(&store, &ws, &p_empty.profile_id, &exe, &[]).unwrap();
    assert_eq!(out["all_recovered"], false);
    assert_eq!(
        store.load(&p_empty.profile_id).unwrap().status,
        ProfileStatus::Stale
    );

    // 2) 有函数但 anchors.json 为空
    let empty_anchors2 = nemesis_ziwei_profile::anchors::AnchorSet {
        profile_id: "zw-pro-vt0003".to_string(),
        anchors: Vec::new(),
    };
    let mut p_no_anchor = minimal_profile(Some("0".repeat(64)));
    p_no_anchor.profile_id = "zw-pro-vt0003".to_string();
    p_no_anchor.status = ProfileStatus::Stale;
    store.save(&p_no_anchor, Some(&empty_anchors2)).unwrap();
    let out = super::recover_confirm(
        &store,
        &ws,
        &p_no_anchor.profile_id,
        &exe,
        &["推送".to_string()],
    )
    .unwrap();
    assert_eq!(out["all_recovered"], false);
    assert_eq!(out["per_function"][0]["anchors_hit"], false);
    assert_eq!(
        store.load(&p_no_anchor.profile_id).unwrap().status,
        ProfileStatus::Stale
    );

    let _ = nemesis_utils::fsutil::remove_dir_all_retry(&ws);
}

// BUG-20261230-025：找回报告是落盘 markdown——函数名来自 profile（上游仅校验
// 非空）、锚注记内嵌导入表原始文本、目标 exe 路径来自外部：单元格换行会
// 伪造出第二行锚记录、管道会错列，记录行换行会拆出伪造正文。
#[test]
fn render_recover_md_folds_newlines_in_table_cells() {
    use nemesis_ziwei_rev::recover::{AnchorRescan, RecoverVerdict};
    let p = minimal_profile(None);
    let row = |index: usize, function: &str, hit: bool, note: &str| AnchorRescan {
        index,
        function: function.to_string(),
        kind: "import_call_seq".to_string(),
        hit,
        found_rva: if hit { Some(0x1234) } else { None },
        hit_count: usize::from(hit),
        note: note.to_string(),
        excluded: false,
    };
    let verdict = RecoverVerdict {
        anchors_total: 2,
        anchors_supported: 2,
        anchors_hit: 1,
        verdict: "partially_recoverable".to_string(),
        per_anchor: vec![
            row(
                0,
                "推送\n| 9 | 伪造函数",
                true,
                "导入表判定：a.dll!F\n| 9 | 伪造注记",
            ),
            row(1, "拉取|x", false, "命中\r\n第二行"),
        ],
    };
    let md = render_recover_md(
        &p,
        &verdict,
        "语义比对正文第一行\n语义比对正文第二行",
        &PathBuf::from("ta\r\nrget.exe"),
    );
    let data_rows: Vec<&str> = md.lines().filter(|l| l.starts_with("| ")).collect();
    assert_eq!(
        data_rows,
        vec![
            "| # | 函数 | 种类 | 命中 | 位置 | 处数 | 注记 |",
            "| 0 | 推送 \\| 9 \\| 伪造函数 | import_call_seq | ✓ | 0x1234 | 1 | 导入表判定：a.dll!F \\| 9 \\| 伪造注记 |",
            "| 1 | 拉取\\|x | import_call_seq | ✗ |  | 0 | 命中  第二行 |",
        ],
        "{md}"
    );
    assert!(
        !md.lines().any(|l| l.starts_with("| 9 |")),
        "函数名 / 注记换行不得伪造锚记录行: {md}"
    );
    assert!(
        md.contains("- 目标 exe：ta  rget.exe\n"),
        "目标 exe 记录行折行: {md}"
    );
    assert_eq!(
        md.lines().filter(|l| l.starts_with("- ")).count(),
        3,
        "记录行数守恒: {md}"
    );
    // LLM 语义比对是段落正文，保留换行。
    assert!(
        md.contains("\n## LLM 语义比对\n\n语义比对正文第一行\n语义比对正文第二行\n"),
        "{md}"
    );
}

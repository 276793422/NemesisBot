use super::*;
use nemesis_ziwei_profile::{DataStructure, FieldBase, FieldDef, FieldType};

fn ft(spec: &str) -> FieldType {
    FieldType::parse(spec).unwrap()
}

#[test]
fn json_helpers() {
    let s = r#"{"proto":1,"token":"abc123","arch":"x64","pid":42}"#;
    assert_eq!(json_get_u64(s, "proto"), Some(1));
    assert_eq!(json_get_str(s, "token"), Some("abc123"));
    assert_eq!(json_get_str(s, "arch"), Some("x64"));
    assert_eq!(json_get_u64(s, "pid"), Some(42));
    assert_eq!(json_get_u64(s, "missing"), None);
    let hex = r#"{"addr":"0x7ff6a000","len":16}"#;
    // 字符串值不走 u64 解析
    assert_eq!(json_get_u64(hex, "addr"), None);
    let hex2 = r#"{"addr":0x7ff6a000,"len":16}"#;
    assert_eq!(json_get_u64(hex2, "addr"), Some(0x7ff6_a000));
    assert_eq!(json_get_u64(hex2, "len"), Some(16));
}

#[test]
fn base64_roundtrip() {
    assert_eq!(base64_decode("").unwrap(), Vec::<u8>::new());
    assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
    assert_eq!(base64_decode("YQ==").unwrap(), b"a");
    assert_eq!(base64_decode("YWI=").unwrap(), b"ab");
    assert_eq!(base64_decode("YWJj").unwrap(), b"abc");
    assert!(base64_decode("!!!").is_err());
}

#[test]
fn read_mem_resp_parse() {
    let resp = r#"{"ok":true,"addr":4281396224,"read":4,"data":"BQIDAA=="}"#;
    let data = parse_read_mem_resp(resp).unwrap();
    assert_eq!(data, vec![5u8, 2, 3, 0]);
    let err = parse_read_mem_resp(r#"{"ok":false,"error":"ReadProcessMemory 失败"}"#).unwrap_err();
    assert!(err.to_string().contains("ReadProcessMemory"));
}

#[test]
fn decode_v1_record() {
    // 与 dummy-draw 记录同构：id u32 @0, value i64 @8, label char[16] @16, flags u32 @32
    let ds = DataStructure {
        name: "DataRecord".into(),
        size: 40,
        fields: vec![
            FieldDef {
                offset: 0,
                name: "id".into(),
                type_: ft("u32"),
                decode: None,
            },
            FieldDef {
                offset: 8,
                name: "value".into(),
                type_: ft("i64"),
                decode: None,
            },
            FieldDef {
                offset: 16,
                name: "label".into(),
                type_: ft("char[16]"),
                decode: Some(FieldDecode::Utf8),
            },
            FieldDef {
                offset: 32,
                name: "flags".into(),
                type_: ft("u32"),
                decode: Some(FieldDecode::Hex),
            },
        ],
    };
    let mut buf = vec![0u8; 40];
    buf[0..4].copy_from_slice(&3u32.to_le_bytes());
    buf[8..16].copy_from_slice(&1005i64.to_le_bytes());
    buf[16..16 + 5].copy_from_slice(b"REC_3");
    buf[32..36].copy_from_slice(&0x0301u32.to_le_bytes());
    let v = decode_struct(&buf, &ds).unwrap();
    assert_eq!(v["id"], 3);
    assert_eq!(v["value"], 1005);
    assert_eq!(v["label"], "REC_3");
    assert_eq!(v["flags"], "0x301");
}

#[test]
fn decode_wchar_and_unix() {
    // MonitorState 布局（与 dummy-monitor 同构）：magic@0 status@4 tick@8 message(wchar[32])@16 → 80 字节
    let ds = DataStructure {
        name: "MonitorState".into(),
        size: 80,
        fields: vec![
            FieldDef {
                offset: 0,
                name: "magic".into(),
                type_: ft("u32"),
                decode: Some(FieldDecode::Hex),
            },
            FieldDef {
                offset: 4,
                name: "status".into(),
                type_: ft("u32"),
                decode: None,
            },
            FieldDef {
                offset: 8,
                name: "tick".into(),
                type_: ft("u64"),
                decode: None,
            },
            FieldDef {
                offset: 16,
                name: "message".into(),
                type_: ft("wchar[32]"),
                decode: Some(FieldDecode::Utf16),
            },
        ],
    };
    let mut buf = vec![0u8; 80];
    buf[0..4].copy_from_slice(&0x4D4F_4E31u32.to_le_bytes());
    buf[4..8].copy_from_slice(&2u32.to_le_bytes());
    buf[8..16].copy_from_slice(&7u64.to_le_bytes());
    let msg: Vec<u16> = "MONITOR_ALERT".encode_utf16().collect();
    for (i, u16v) in msg.iter().enumerate() {
        buf[16 + i * 2..16 + i * 2 + 2].copy_from_slice(&u16v.to_le_bytes());
    }
    let v = decode_struct(&buf, &ds).unwrap();
    assert_eq!(v["magic"], "0x4d4f4e31");
    assert_eq!(v["status"], 2);
    assert_eq!(v["tick"], 7);
    assert_eq!(v["message"], "MONITOR_ALERT");

    // UnixMs 解码单独小结构
    let ts = DataStructure {
        name: "Ts".into(),
        size: 8,
        fields: vec![FieldDef {
            offset: 0,
            name: "at_ms".into(),
            type_: ft("u64"),
            decode: Some(FieldDecode::UnixMs),
        }],
    };
    let mut tb = vec![0u8; 8];
    tb.copy_from_slice(&1_700_000_000_000u64.to_le_bytes());
    let v = decode_struct(&tb, &ts).unwrap();
    assert_eq!(v["at_ms"], "2023-11-14T22:13:20+00:00");
}

#[test]
fn decode_out_of_bounds_rejected() {
    let ds = DataStructure {
        name: "Bad".into(),
        size: 8,
        fields: vec![FieldDef {
            offset: 4,
            name: "v".into(),
            type_: ft("u64"),
            decode: None,
        }],
    };
    let buf = vec![0u8; 8];
    assert!(decode_struct(&buf, &ds).is_err());
}

#[test]
fn decode_revalidates_field_bounds_u64_truth() {
    // 红证：u32 乘法回绕曾把 8×536870913 缩成 8 < 96
    // 溜过界检，随后 0 步长 + 巨量 with_capacity 可打爆进程。decode
    // 自含重验（u64 真值，不依赖调用方先跑 validate）必须 loud 拒绝。
    let ds = DataStructure {
        name: "Boom".into(),
        size: 96,
        fields: vec![FieldDef {
            offset: 0,
            name: "boom".into(),
            type_: ft("u64[536870913]"),
            decode: None,
        }],
    };
    let buf = vec![0u8; 96];
    let err = decode_struct(&buf, &ds).unwrap_err();
    assert!(err.contains("越界"), "{err}");
}

// ============================================================
// BUG-20261127-022 回归锁：decode 声明驱动放大面（字段数×数组长度与
// 实际数据体量脱钩）。validate/decode 重验只查单字段 end ≤ ds.size
// （重叠合法、字段数无上限）——N 个重叠 u8[100_000] 是合法 profile，
// 但解码输出 = N×100k×~32B Value，与实际 data（100KB）完全脱钩；
// 字段数加大即 OOM 打爆进程（read_struct 每次调用 / scheduler 周期
// 轮询 / poll_captures 批级累积三个消费面同炸）。元素总量预算闸必须
// loud 拒绝。
// ============================================================

#[test]
fn decode_elem_budget_rejects_declared_amplification() {
    let mut fields = Vec::new();
    for i in 0..50u32 {
        fields.push(FieldDef {
            offset: 0,
            name: format!("f{i}"),
            type_: ft("u8[100000]"),
            decode: None,
        });
    }
    let ds = DataStructure {
        name: "Amp".into(),
        size: 100_000,
        fields,
    };
    // 100KB 真实数据（管道帧帽内）——每个字段单独看都完全在界内
    let buf = vec![0u8; 100_000];
    let err = decode_struct(&buf, &ds).unwrap_err();
    assert!(err.contains("预算"), "{err}");
}

#[test]
fn decode_short_data_still_errors_cleanly() {
    // 数据可支撑量 < 声明元素数：分配按实际数据封顶后，首个越界元素的
    // Err 语义保持不变——不产部分数据、不产截短数组、不静默成功。
    let ds = DataStructure {
        name: "Short".into(),
        size: 8_000_000,
        fields: vec![FieldDef {
            offset: 0,
            name: "v".into(),
            type_: ft("u64[1000000]"),
            decode: None,
        }],
    };
    let buf = vec![0u8; 16];
    let err = decode_struct(&buf, &ds).unwrap_err();
    assert!(err.contains("越界"), "{err}");
}

#[test]
fn decode_elem_count_helpers() {
    // 标量/标量数组 = 元素数；文本 = 字符单元数（wchar 2 字节/单元）；
    // 零长 = 0（不虚耗预算）。
    assert_eq!(field_elem_count(&ft("u32")), 1);
    assert_eq!(field_elem_count(&ft("u8[100000]")), 100_000);
    // 零长数组 parse 层拒绝（n==0 → None）——只能经手编 profile JSON
    // （serde 反序列化）进入，直接构造钉死 field_elem_count 的 0 形态。
    assert_eq!(
        field_elem_count(&FieldType {
            base: FieldBase::U64,
            array_len: Some(0)
        }),
        0
    );
    assert_eq!(field_elem_count(&ft("char[16]")), 16);
    assert_eq!(field_elem_count(&ft("wchar[32]")), 32);
    let ds = DataStructure {
        name: "Sum".into(),
        size: 200,
        fields: vec![
            FieldDef {
                offset: 0,
                name: "a".into(),
                type_: ft("u32"),
                decode: None,
            },
            FieldDef {
                offset: 4,
                name: "b".into(),
                type_: ft("u8[100000]"),
                decode: None,
            },
        ],
    };
    assert_eq!(ds_decode_elems(&ds), 100_001);
}

// ──：call_fn 三态 / hook 事件拉取解析面 ─────────────────────────────

#[test]
fn callfn_resp_three_states() {
    // Ok 态
    let o = parse_call_fn_resp(r#"{"ok":true,"ret":100,"elapsed_ms":12}"#).unwrap();
    assert_eq!(
        o,
        CallFnOutcome::Ok {
            ret: 100,
            elapsed_ms: 12
        }
    );
    // SEH 态
    let o = parse_call_fn_resp(r#"{"ok":false,"seh":"0xC0000005","elapsed_ms":3}"#).unwrap();
    assert_eq!(
        o,
        CallFnOutcome::Seh {
            code: 0xC000_0005,
            elapsed_ms: 3
        }
    );
    // Timeout 态
    let o = parse_call_fn_resp(r#"{"timeout":true,"waited_ms":1500}"#).unwrap();
    assert_eq!(o, CallFnOutcome::Timeout { waited_ms: 1500 });
    // payload 报错
    assert!(parse_call_fn_resp(r#"{"ok":false,"error":"addr 缺失"}"#).is_err());
    // 不可解析
    assert!(parse_call_fn_resp("garbage").is_err());
}

#[test]
fn callfn_outcome_json_notes() {
    let ok = CallFnOutcome::Ok {
        ret: 7,
        elapsed_ms: 1,
    }
    .to_json(0x1000);
    assert_eq!(ok["ok"], true);
    assert_eq!(ok["ret"], 7);
    assert_eq!(ok["addr"], "0x1000");
    let seh = CallFnOutcome::Seh {
        code: 0xC000_0094,
        elapsed_ms: 2,
    }
    .to_json(0x1000);
    assert_eq!(seh["ok"], false);
    assert_eq!(seh["seh"], "0xC0000094");
    assert!(seh["note"].as_str().unwrap().contains("VEH"));
    let to = CallFnOutcome::Timeout { waited_ms: 99 }.to_json(0x1000);
    assert_eq!(to["timeout"], true);
    assert!(to["note"].as_str().unwrap().contains("单飞"));
}

#[test]
fn poll_events_resp_parse() {
    let resp = r#"{"ok":true,"count":2,"dropped":0,"events":[{"id":1,"seq":0,"tid":4012,"regs":[16,1005,0,0]},{"id":2,"seq":1,"tid":4012,"regs":[32,7,0,0]}]}"#;
    let (events, dropped) = parse_poll_events_resp(resp).unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].id, 1);
    assert_eq!(events[0].seq, 0);
    assert_eq!(events[0].tid, 4012);
    assert_eq!(events[0].regs, [16, 1005, 0, 0]);
    assert_eq!(events[1].id, 2);
    assert_eq!(dropped, 0);
    // 空事件批 + 丢弃计数
    let (events, dropped) =
        parse_poll_events_resp(r#"{"ok":true,"count":0,"dropped":37,"events":[]}"#).unwrap();
    assert!(events.is_empty());
    assert_eq!(dropped, 37);
    // 报错面
    assert!(parse_poll_events_resp(r#"{"ok":false,"error":"poll 失败"}"#).is_err());
}

#[test]
fn json_u64_array_parse() {
    assert_eq!(
        json_u64_array(r#"{"regs":[1,2,3,4]}"#, "regs"),
        Some([1, 2, 3, 4])
    );
    // 不足 4 个余位补零；hex 形态
    assert_eq!(
        json_u64_array(r#"{"regs":[0x10,7]}"#, "regs"),
        Some([0x10, 7, 0, 0])
    );
    // 非整数元素 → None（v1 loud 拒绝面）
    assert_eq!(json_u64_array(r#"{"regs":[1.5,2]}"#, "regs"), None);
    assert_eq!(json_u64_array(r#"{"regs":["a"]}"#, "regs"), None);
    assert_eq!(json_u64_array(r#"{"regs":[]}"#, "regs"), Some([0, 0, 0, 0]));
    assert_eq!(json_u64_array(r#"{}"#, "regs"), None);
}

// ============================================================
// BUG-20261123-017 回归锁：poll_events wire 值 u64→u32 域验域。
// id 超 u32 域 = 畸形帧停解析；seq/tid 超域归 0 哨兵——不回绕污染记录。
// ============================================================

#[test]
fn test_parse_poll_events_resp_out_of_domain_values() {
    // id = 2^32（恰好出域）：旧裸 cast 回绕成 0——必须按畸形帧停解析。
    let resp = r#"{"ok":true,"events":[{"id":4294967296,"seq":1,"tid":2,"regs":[1,2,3,4]},{"id":7,"seq":8,"tid":9,"regs":[0,0,0,0]}],"dropped":0}"#;
    let (events, _) = parse_poll_events_resp(resp).expect("合法帧头必须 Ok");
    assert!(
        events.is_empty(),
        "id 出域 = 畸形帧：不得产出回绕事件（旧实现 id 回绕成 0）"
    );

    // id 合法 + seq/tid 超域：事件保留，seq/tid 归 0 哨兵不回绕。
    let resp = r#"{"ok":true,"events":[{"id":5,"seq":4294967296,"tid":18446744073709551615,"regs":[1,2,3,4]}],"dropped":0}"#;
    let (events, _) = parse_poll_events_resp(resp).expect("合法帧头必须 Ok");
    assert_eq!(events.len(), 1, "id 合法的事件必须保留");
    assert_eq!(events[0].id, 5);
    assert_eq!(events[0].seq, 0, "seq 出域归 0 哨兵");
    assert_eq!(events[0].tid, 0, "tid 出域归 0 哨兵");

    // 常规值行为保持。
    let resp = r#"{"ok":true,"events":[{"id":1,"seq":2,"tid":3,"regs":[4,5,6,7]}],"dropped":0}"#;
    let (events, _) = parse_poll_events_resp(resp).expect("合法帧头必须 Ok");
    assert_eq!(events.len(), 1);
    assert_eq!((events[0].id, events[0].seq, events[0].tid), (1, 2, 3));
}

#[test]
fn unix_to_json_rejects_u64_above_i64_max_as_null() {
    // BUG-20261209-006：u64::MAX / i64::MAX+1 哨兵值不得回绕为 1969 年时间戳。
    let ds = DataStructure {
        name: "Ts".into(),
        size: 16,
        fields: vec![
            nemesis_ziwei_profile::FieldDef {
                offset: 0,
                name: "max_sec".into(),
                type_: FieldType {
                    base: FieldBase::U64,
                    array_len: None,
                },
                decode: Some(FieldDecode::UnixSec),
            },
            nemesis_ziwei_profile::FieldDef {
                offset: 8,
                name: "hi_sec".into(),
                type_: FieldType {
                    base: FieldBase::U64,
                    array_len: None,
                },
                decode: Some(FieldDecode::UnixSec),
            },
        ],
    };
    let mut data = Vec::with_capacity(16);
    data.extend_from_slice(&u64::MAX.to_le_bytes());
    data.extend_from_slice(&((i64::MAX as u64) + 1).to_le_bytes());
    let obj = decode_struct(&data, &ds).unwrap();
    assert!(obj["max_sec"].is_null(), "u64::MAX 应解码为 null: {obj}");
    assert!(obj["hi_sec"].is_null(), "i64::MAX+1 应解码为 null: {obj}");

    // 合法时间戳不受影响
    assert_eq!(
        unix_to_json(0, false),
        serde_json::json!("1970-01-01T00:00:00+00:00")
    );
}

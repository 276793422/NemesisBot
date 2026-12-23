//! 配置热发布世代化测试：绑定发布 / 执行钉代（嵌套不跨代）/ CAS
//! retryable / last-known-good / 缺省回落 / 代号单调性 / 重绑换源 / 并发烟测。
//!
//! 独立测试文件（生产文件只保留声明行，仓库 2026-08-25 纪律）；provider 桩
//! 自建（config_watch_tests.rs 同先例）。

use super::*;
use async_trait::async_trait;

struct NoopProvider;

#[async_trait]
impl LlmProvider for NoopProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        Err("not used".to_string())
    }
}

fn fresh_loop() -> Arc<AgentLoop> {
    Arc::new(AgentLoop::new(
        Box::new(NoopProvider),
        AgentConfig {
            model: "test-model".to_string(),
            system_prompt: None,
            system_prompt_split: None,
            max_turns: 5,
            tools: vec![],
            models: std::collections::HashMap::new(),
            tool_fence_profession: None,
        },
    ))
}

/// 写 config.json（返回路径；TempDir 须与 loop 同寿命，由调用方持有）。
fn write_config(dir: &std::path::Path, name: &str, cfg: serde_json::Value) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, serde_json::to_string(&cfg).unwrap()).unwrap();
    path
}

fn cfg_with(downscale: bool, retries: i64) -> serde_json::Value {
    serde_json::json!({
        "agents": {
            "image_downscale": downscale,
            "defaults": {"rate_limit_retries": retries}
        }
    })
}

#[test]
fn l18_bind_publishes_generation_and_readers_see_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), "config.json", cfg_with(false, 7));
    let loop_ = fresh_loop();
    loop_.set_config_path(path);
    // 绑定即发布（装配期预热），代号从 1 起。
    assert_eq!(loop_.config_generation_seq(), 1);
    assert!(loop_.config_generation().is_some());
    // 读者从代内快照取值（不再是直读盘）。
    assert!(!loop_.current_image_downscale());
    assert_eq!(loop_.current_rate_limit_retries(), 7);
}

#[test]
fn l18_round_pin_readers_hold_generation_until_publication() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), "config.json", cfg_with(false, 7));
    let loop_ = fresh_loop();
    loop_.set_config_path(path.clone());
    // 盘上改值（模拟 dashboard/CLI 保存，内容变化）但**不发布**——round 内
    // 钉代：读者仍持旧代（嵌套不跨代）。
    std::fs::write(&path, serde_json::to_string(&cfg_with(true, 9)).unwrap()).unwrap();
    assert!(!loop_.current_image_downscale(), "round 内读者必须持旧代");
    assert_eq!(loop_.current_rate_limit_retries(), 7);
    // round start（check_config_reload）发布新代后才可见。
    loop_.check_config_reload();
    assert!(
        loop_.current_image_downscale(),
        "round start 发布后读者见新代"
    );
    assert_eq!(loop_.current_rate_limit_retries(), 9);
}

#[test]
fn l18_unchanged_check_is_noop() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), "config.json", cfg_with(false, 7));
    let loop_ = fresh_loop();
    loop_.set_config_path(path);
    assert_eq!(loop_.config_generation_seq(), 1);
    // 无盘上变化：重复 round start 零发布（内容闸短路；
    // 闸从 mtime 等值改内容比对——Windows 粗时钟同 tick 写 mtime 不可分辨）。
    loop_.check_config_reload();
    loop_.check_config_reload();
    assert_eq!(loop_.config_generation_seq(), 1);
}

#[test]
fn l18_superseded_prepare_is_retryable() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), "config.json", cfg_with(false, 7));
    let loop_ = fresh_loop();
    loop_.set_config_path(path.clone());
    assert_eq!(loop_.config_generation_seq(), 1);
    // 准备基于 base=1；随后并发赢家以**更新的盘上内容**先发布（模拟盘上已
    // 推进到更新的文件状态），输家发布被拒。
    let prepared = loop_
        .prepare_config_generation(std::fs::read(&path).unwrap(), None)
        .expect("prepare succeeds");
    let winner_raw = br#"{"agents":{"image_downscale":true}}"#.to_vec();
    let winner = PreparedConfig {
        base_generation: 1,
        raw: winner_raw.clone(),
        overlay_raw: None,
        value: std::sync::Arc::new(serde_json::json!({"agents": {"image_downscale": true}})),
    };
    assert!(matches!(loop_.publish_prepared_config(winner), Ok(true)));
    assert_eq!(loop_.config_generation_seq(), 2);
    // 输家基于陈旧基线且内容不同 → Superseded，现行代不被回退。
    assert!(matches!(
        loop_.publish_prepared_config(prepared),
        Err(PublishSuperseded)
    ));
    assert_eq!(loop_.config_generation_seq(), 2);
    assert!(loop_.current_image_downscale(), "赢家内容保留");
    // 收敛形态：同（陈旧）基线、但内容与现行代相同 = 赢家已发布同盘态
    // 内容 → Ok(false) 不再换代。
    let converged = PreparedConfig {
        base_generation: 1,
        raw: winner_raw,
        overlay_raw: None,
        value: std::sync::Arc::new(serde_json::json!({"agents": {"image_downscale": true}})),
    };
    assert!(matches!(
        loop_.publish_prepared_config(converged),
        Ok(false)
    ));
    assert_eq!(loop_.config_generation_seq(), 2);
}

#[test]
fn l18_broken_config_keeps_last_known_good() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), "config.json", cfg_with(false, 7));
    let loop_ = fresh_loop();
    loop_.set_config_path(path.clone());
    assert!(!loop_.current_image_downscale());
    // 盘上写坏（坏 JSON）→ round start 校验失败：保留上一代，代不前进。
    std::fs::write(&path, "{\"agents\": broken").unwrap();
    loop_.check_config_reload();
    assert_eq!(loop_.config_generation_seq(), 1, "坏 JSON 不发布新代");
    assert!(!loop_.current_image_downscale(), "last-known-good");
    assert_eq!(loop_.current_rate_limit_retries(), 7);
    // 修复并改值 → 下个发布点恢复且前进。
    std::fs::write(&path, serde_json::to_string(&cfg_with(true, 9)).unwrap()).unwrap();
    loop_.check_config_reload();
    assert_eq!(loop_.config_generation_seq(), 2);
    assert!(loop_.current_image_downscale());
    assert_eq!(loop_.current_rate_limit_retries(), 9);
}

#[test]
fn l18_missing_file_no_generation_readers_fall_back() {
    let dir = tempfile::tempdir().unwrap();
    let loop_ = fresh_loop();
    // 绑定到不存在的文件：无代可发，读者回落各自缺省（与旧独立直读失败同语义）。
    loop_.set_config_path(dir.path().join("nonexistent.json"));
    assert_eq!(loop_.config_generation_seq(), 0);
    assert!(loop_.config_generation().is_none());
    assert!(loop_.current_image_downscale(), "缺省开");
    assert_eq!(loop_.current_rate_limit_retries(), 10);
    // 无代 → 缺省 8000（`agents.tool_result_cap` 缺省，拍板③）。
    assert_eq!(
        loop_.current_tool_result_cap(),
        nemesis_config::DEFAULT_TOOL_RESULT_CAP,
        "无代读者回落缺省 8000"
    );
}

/// （2026-11-06 三方对比整改） `agents.tool_result_cap` 世代快照读接线
/// ——绑定即见值 / 盘上改键不发布不生效 / round start 发布后生效 / 0=关
/// 透传（gate 侧语义：prune 闸全关）。resolver 单一真相源在 nemesis-config
/// （b30_raw_json_resolver_matches_typed_surface 钉死），此处只钉 L18 接线。
#[test]
fn b30_tool_result_cap_generation_snapshot_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let loop_ = fresh_loop();
    let write_with_mtime = |v: i64| {
        let mut f = std::fs::File::create(&path).unwrap();
        use std::io::Write;
        let cfg = serde_json::json!({"agents": {"tool_result_cap": v}});
        f.write_all(serde_json::to_string(&cfg).unwrap().as_bytes())
            .unwrap();
        let seq = if v < 0 { 100 } else { v as u64 };
        f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seq * 3600))
            .unwrap();
    };
    write_with_mtime(4000);
    loop_.set_config_path(path.clone());
    assert_eq!(
        loop_.current_tool_result_cap(),
        4000,
        "绑定即发布，读者见值"
    );
    // 盘上改键（round 内）不发布 → 持旧代。
    write_with_mtime(0);
    assert_eq!(loop_.current_tool_result_cap(), 4000, "round 内读者持旧代");
    loop_.check_config_reload();
    assert_eq!(
        loop_.current_tool_result_cap(),
        0,
        "发布后 0=关透传（gate 侧全关 prune 闸）"
    );
    // 键缺席（负值是钳 0 不是缺省——resolver 语义）→ resolver 缺省 8000。
    let mut f = std::fs::File::create(&path).unwrap();
    use std::io::Write;
    f.write_all(br#"{"agents": {"image_downscale": true}}"#)
        .unwrap();
    f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(200 * 3600))
        .unwrap();
    drop(f);
    loop_.check_config_reload();
    assert_eq!(loop_.current_tool_result_cap(), 8000, "键缺席回落缺省");
}

/// （持续性预算，2026-11-23 拍板二次修订）：`agents.turn_end_continues`
/// 世代快照读接线——绑定即见值 / 键缺席回落 **2 = 旧常量行为**（resolver
/// 单一真相源在 nemesis-config，typed/raw 同源由 config 侧
/// turn_end_continues_tests 钉死），此处只钉 L18 接线。
#[test]
fn turn_end_continues_generation_snapshot_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let loop_ = fresh_loop();
    let write_with_mtime = |v: Option<u32>| {
        let mut f = std::fs::File::create(&path).unwrap();
        use std::io::Write;
        let cfg = match v {
            Some(n) => serde_json::json!({"agents": {"turn_end_continues": n}}),
            None => serde_json::json!({"agents": {"image_downscale": true}}),
        };
        f.write_all(serde_json::to_string(&cfg).unwrap().as_bytes())
            .unwrap();
        let seq = v.unwrap_or(300) as u64;
        f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seq * 3600))
            .unwrap();
    };
    write_with_mtime(Some(5));
    loop_.set_config_path(path.clone());
    assert_eq!(
        loop_.current_turn_end_continues(),
        5,
        "绑定即发布，读者见值"
    );
    // 显式 0 = 不限（opt-in 哨兵跨世代发布不丢）。
    write_with_mtime(Some(0));
    loop_.check_config_reload();
    assert_eq!(loop_.current_turn_end_continues(), 0, "显式 0 = 不限透传");
    // 键缺席（盘上改键并发布）→ 2 = 旧常量行为（兼容老版本拍板）。
    write_with_mtime(None);
    loop_.check_config_reload();
    assert_eq!(
        loop_.current_turn_end_continues(),
        nemesis_config::DEFAULT_TURN_END_CONTINUES,
        "键缺席 = 缺省 2（旧常量行为）"
    );
}

#[test]
fn l18_generation_monotonic_across_publications() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let loop_ = fresh_loop();
    // mtime 闸按时间戳判变化——同 tick 连写可能同 mtime（Windows 粒度），
    // 用显式 set_modified 钉确定性递增 mtime（生产行为与旧 config_mtime 闸
    // 同款 best-effort，测试不赌文件系统时间戳精度）。
    let write_with_mtime = |n: u64| {
        let mut f = std::fs::File::create(&path).unwrap();
        use std::io::Write;
        f.write_all(
            serde_json::to_string(&cfg_with(false, n as i64))
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
        f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(n * 3600))
            .unwrap();
    };
    write_with_mtime(1);
    loop_.set_config_path(path.clone());
    assert_eq!(loop_.config_generation_seq(), 1);
    for n in 2u64..=4 {
        write_with_mtime(n);
        loop_.check_config_reload();
        let cur = loop_.config_generation_seq();
        assert_eq!(cur, n, "代号严格单调递增");
    }
}

#[test]
fn l18_rebind_switches_generation_source() {
    let dir = tempfile::tempdir().unwrap();
    let p1 = write_config(dir.path(), "config1.json", cfg_with(false, 7));
    let loop_ = fresh_loop();
    loop_.set_config_path(p1);
    assert!(!loop_.current_image_downscale());
    // 重绑到另一文件（测试tool_doc_folding 多配置换绑）→ 强制发布换源。
    let p2 = write_config(dir.path(), "config2.json", cfg_with(true, 9));
    loop_.set_config_path(p2);
    assert!(loop_.current_image_downscale(), "重绑后读者见新源");
    assert_eq!(loop_.current_rate_limit_retries(), 9);
    assert!(loop_.config_generation_seq() >= 2);
}

#[test]
fn l18_concurrent_republish_and_readers_smoke() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), "config.json", cfg_with(false, 7));
    let loop_ = fresh_loop();
    loop_.set_config_path(path);
    // 并发发布者 + 读者烟测：CAS 竞态下无 panic/无死锁，代号单调不回退。
    let mut handles = Vec::new();
    for _ in 0..2 {
        let l = Arc::clone(&loop_);
        handles.push(std::thread::spawn(move || {
            for _ in 0..20 {
                l.republish_config_generation(true);
            }
        }));
    }
    for _ in 0..2 {
        let l = Arc::clone(&loop_);
        handles.push(std::thread::spawn(move || {
            let mut prev = 0u64;
            for _ in 0..40 {
                let seq = l.config_generation_seq();
                assert!(seq >= prev, "代号观测单调不回退");
                prev = seq;
                let _ = l.current_image_downscale();
            }
        }));
    }
    for h in handles {
        h.join().expect("thread no panic");
    }
    assert!(loop_.config_generation_seq() >= 1);
    assert_eq!(
        loop_.current_rate_limit_retries(),
        7,
        "烟测结束读者见最新代内容"
    );
}

/// BUG-20261120-030 回归锁：世代准备层 `[]` 文档必须 loud 拒（此前只做
/// 语法校验，`[]` 作为「合法空配置」发布世代——全部 section 访问器静默
/// 落默认降级，零诊断）。object 闸在发布前拦下，走 last-known-good 臂。
#[test]
fn l19_prepare_rejects_array_payload() {
    let loop_ = fresh_loop();
    // PreparedConfig 无 Debug，不能用 expect_err——match 模式取 Err。
    let err = match loop_.prepare_config_generation(b"[]".to_vec(), None) {
        Ok(p) => panic!(
            "array payload unexpectedly prepared ({} bytes)",
            p.raw.len()
        ),
        Err(e) => e,
    };
    assert!(err.contains("must be a JSON object"), "err={err}");
    assert!(err.contains("array"), "err={err}");
}

// ---------------------------------------------------------------------------
// 会话独立配置 overlay（分层装载批 3）：世代层双文件化——绑定缺席/新建/
// 修改/删除四态内容闸 + 合并视图读者 + 坏 overlay last-known-good。
// ---------------------------------------------------------------------------

#[test]
fn l19_overlay_missing_publishes_base_only() {
    // 绑定到尚未物化的 overlay（惰性物化合法预备态）：代内 = 纯主档，
    // overlay_raw None——与单文件旧行为逐字节同语义。
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), "config.json", cfg_with(false, 7));
    let overlay = dir
        .path()
        .join("agents")
        .join("p1")
        .join("home")
        .join("config")
        .join("config.json");
    let loop_ = fresh_loop();
    loop_.set_config_overlay_path(Some(overlay));
    assert_eq!(
        loop_.config_generation_seq(),
        0,
        "standalone：无主档面不发布"
    );
    loop_.set_config_path(path);
    assert_eq!(loop_.config_generation_seq(), 1);
    assert_eq!(loop_.current_rate_limit_retries(), 7);
    assert!(
        loop_
            .config_gen
            .read()
            .as_ref()
            .unwrap()
            .overlay_raw
            .is_none()
    );
    // 反复 round start 零发布（overlay 缺席态字节恒 None，内容闸双锚短路）。
    loop_.check_config_reload();
    assert_eq!(loop_.config_generation_seq(), 1);
}

#[test]
fn l19_overlay_creation_and_modification_picked_up() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), "config.json", cfg_with(false, 7));
    let overlay = dir.path().join("overlay.json");
    let loop_ = fresh_loop();
    loop_.set_config_overlay_path(Some(overlay.clone()));
    loop_.set_config_path(path);
    assert_eq!(loop_.config_generation_seq(), 1);
    // 新建 overlay（覆盖标量）→ 内容闸捕获（overlay_raw None→Some），合并
    // 视图读者见覆盖值；主档兄弟键存活（深合并）。
    std::fs::write(
        &overlay,
        serde_json::to_string(&serde_json::json!({
            "agents": {"image_downscale": true}
        }))
        .unwrap(),
    )
    .unwrap();
    loop_.check_config_reload();
    assert_eq!(loop_.config_generation_seq(), 2);
    assert!(loop_.current_image_downscale(), "overlay 覆盖胜出");
    assert_eq!(loop_.current_rate_limit_retries(), 7, "主档兄弟键存活");
    // 修改 overlay → 再次发布，覆盖值更新。
    std::fs::write(
        &overlay,
        serde_json::to_string(&serde_json::json!({
            "agents": {"image_downscale": false, "defaults": {"rate_limit_retries": 9}}
        }))
        .unwrap(),
    )
    .unwrap();
    loop_.check_config_reload();
    assert_eq!(loop_.config_generation_seq(), 3);
    assert!(!loop_.current_image_downscale());
    assert_eq!(loop_.current_rate_limit_retries(), 9);
}

#[test]
fn l19_overlay_deletion_falls_back_to_base() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), "config.json", cfg_with(false, 7));
    let overlay = dir.path().join("overlay.json");
    let loop_ = fresh_loop();
    loop_.set_config_overlay_path(Some(overlay.clone()));
    loop_.set_config_path(path);
    std::fs::write(
        &overlay,
        r#"{"agents":{"defaults":{"rate_limit_retries":9}}}"#,
    )
    .unwrap();
    loop_.check_config_reload();
    assert_eq!(loop_.current_rate_limit_retries(), 9);
    // 删除 overlay（Some→None 合法态）→ 发布回落主档，读者回 7。
    std::fs::remove_file(&overlay).unwrap();
    loop_.check_config_reload();
    assert_eq!(loop_.config_generation_seq(), 3);
    assert_eq!(
        loop_.current_rate_limit_retries(),
        7,
        "删除 overlay 回落主档"
    );
    assert!(
        loop_
            .config_gen
            .read()
            .as_ref()
            .unwrap()
            .overlay_raw
            .is_none()
    );
}

#[test]
fn l19_overlay_bad_json_keeps_last_known_good() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), "config.json", cfg_with(false, 7));
    let overlay = dir.path().join("overlay.json");
    let loop_ = fresh_loop();
    loop_.set_config_overlay_path(Some(overlay.clone()));
    loop_.set_config_path(path);
    std::fs::write(&overlay, r#"{"agents":{"image_downscale":true}}"#).unwrap();
    loop_.check_config_reload();
    assert!(loop_.current_image_downscale());
    // overlay 写坏（坏 JSON）→ 校验失败保留上一代（last-known-good 家族
    // 纪律），代不前进；修好立即恢复。
    std::fs::write(&overlay, "{broken").unwrap();
    loop_.check_config_reload();
    assert!(loop_.current_image_downscale(), "坏 overlay 期间现行代保留");
    std::fs::write(&overlay, r#"{"agents":{"image_downscale":false}}"#).unwrap();
    loop_.check_config_reload();
    assert!(!loop_.current_image_downscale(), "修好立即恢复");
}

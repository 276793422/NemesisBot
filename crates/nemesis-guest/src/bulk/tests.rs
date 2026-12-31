//! bulk 分块账与打包单测（宿主可跑的纯宿主面；带真实 VM 的全链路归
//! guest 集成测试 full_chain）。回归锁住在这里：分块账必须按 tar
//! 实际长度计，头部开销漏算会让大变更集跨 4MiB 边界时截尾。

use base64::Engine as _;

#[test]
fn read_chunk_plan_boundaries() {
    assert_eq!(super::read_chunk_plan(0), 1, "空 tar 仍要给 1 块（收尾块）");
    assert_eq!(super::read_chunk_plan(1), 1);
    assert_eq!(
        super::read_chunk_plan(super::BULK_READ_CHUNK_BYTES),
        1,
        "整除边界不进位"
    );
    assert_eq!(super::read_chunk_plan(super::BULK_READ_CHUNK_BYTES + 1), 2);
    assert_eq!(super::read_chunk_plan(super::BULK_READ_CHUNK_BYTES * 3), 3);
    assert_eq!(
        super::read_chunk_plan(super::BULK_READ_CHUNK_BYTES * 3 + 1),
        4
    );
}

// BUG-20261123-018 消费点语义锁：deleted/missing 计数在韧性切换后保持
// （快路径 Ok/NotFound 直计；重试臂只在非 NotFound 失败时进入，语义
// 对本用例透明）。守卫层重试行为由 nemesis-utils fsutil 测试钉住。
#[tokio::test]
async fn bulk_delete_counts_deleted_and_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path();
    std::fs::write(ws.join("a.txt"), b"x").unwrap();
    std::fs::write(ws.join("b.txt"), b"y").unwrap();
    let val = serde_json::json!({ "paths": ["b.txt", "a.txt", "ghost.txt", "a.txt"] });
    let out = super::bulk_delete(&val, ws).await.unwrap();
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    // a.txt 重复出现被 dedup（不重复计数）；ghost.txt 计 missing。
    assert_eq!(v["deleted"], 2, "两个实存文件删除计数");
    assert_eq!(v["missing"], 1, "缺席文件计 missing 不算错");
    assert!(!ws.join("a.txt").exists() && !ws.join("b.txt").exists());
    // 幂等复跑：全 missing。
    let out2 = super::bulk_delete(&val, ws).await.unwrap();
    let v2: serde_json::Value = serde_json::from_str(&out2).unwrap();
    assert_eq!(v2["deleted"], 0);
    assert_eq!(v2["missing"], 3, "dedup 后三个路径全部缺席");
}

#[test]
fn pack_files_tar_len_exceeds_payload_sum() {
    // tar 头（512B/条目）+ 1024B 收尾块是真实开销——旧分块账（按 payload
    // 字节和）漏了它，正是截尾的根因。小包这里只验证不等式成立；
    // 跨界数学由 read_chunk_plan_boundaries 钉死。
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path();
    let n = 64u32;
    for i in 0..n {
        std::fs::write(ws.join(format!("f{i:03}.txt")), b"x").unwrap();
    }
    let rels: Vec<String> = (0..n).map(|i| format!("f{i:03}.txt")).collect();
    let out = ws.join("out.tar");
    let packed = super::pack_files(ws, &rels, &out).unwrap();
    assert_eq!(packed.bytes, n as u64, "payload 字节和 = 文件尺寸和");
    assert_eq!(packed.present.len(), n as usize, "全部条目应进包");
    let tar_len = std::fs::metadata(&out).unwrap().len();
    assert!(
        tar_len > packed.bytes,
        "tar 实际长度必须含头部开销: tar_len={tar_len} payload={}",
        packed.bytes
    );
}

#[test]
fn pack_files_missing_files_are_absent_not_fatal() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path();
    std::fs::write(ws.join("here.txt"), b"ok").unwrap();
    let rels = vec![
        "here.txt".to_string(),
        "missing.txt".to_string(), // 缺席 → present 不含、不报错
    ];
    let out = ws.join("out.tar");
    let packed = super::pack_files(ws, &rels, &out).unwrap();
    assert_eq!(packed.present, vec!["here.txt".to_string()]);
    assert_eq!(packed.bytes, 2);
}

// ---- symlink 闸回归（全面复查批）----
// symlink 创建是 Unix 语义（Windows 需特权/开发者模式），用例整体
// #[cfg(unix)]——真实执行面（VM 内 guest）本就是 Linux。

/// 手工组 tar（pack_files 从磁盘打包，造不出「链接在前、条目穿链接」
/// 的恶意形态——攻击面测试必须手工组包）。
#[cfg(unix)]
fn build_tar(ws: &std::path::Path, name: &str, entries: &[(&str, &[u8])]) -> std::path::PathBuf {
    // 调用方传的是 tempdir 下的新鲜子目录（如 tmp/t）——先建父目录，
    // 否则 File::create 直接 ENOENT（CI Linux coverage job 实证）。
    std::fs::create_dir_all(ws).unwrap();
    let out = ws.join(name);
    let f = std::fs::File::create(&out).unwrap();
    let mut b = tar::Builder::new(f);
    for (rel, data) in entries {
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        b.append_data(&mut h, rel, *data).unwrap();
    }
    b.finish().unwrap();
    out
}

#[test]
fn ensure_gate_passes_absent_and_plain_paths() {
    // 常规路径（组件全缺）必须放行——闸不能误伤正常解包。
    let tmp = tempfile::tempdir().unwrap();
    super::ensure_no_symlink_components(tmp.path(), std::path::Path::new("a/b/c.txt")).unwrap();
    // 已存在为普通目录/文件：放行（文件祖先的冲突交给 create_dir_all 诚实报错）。
    std::fs::create_dir_all(tmp.path().join("d")).unwrap();
    super::ensure_no_symlink_components(tmp.path(), std::path::Path::new("d/e.txt")).unwrap();
}

#[cfg(unix)]
#[test]
fn extract_refuses_symlink_ancestor() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    // agent 造的目录链接：ws/link -> outside（工作区内名字，工作区外目标）。
    std::os::unix::fs::symlink(&outside, ws.join("link")).unwrap();
    let tar = build_tar(&tmp.path().join("t"), "atk.tar", &[("link/x.txt", b"pwn")]);
    let err = super::extract_tar_safe(&tar, &ws).unwrap_err();
    assert!(
        err.contains("symlink"),
        "必须 fail-closed 拒绝，实际错误: {err}"
    );
    assert!(
        !outside.join("x.txt").exists(),
        "解包不得顺着链接写出工作区"
    );
}

#[cfg(unix)]
#[test]
fn extract_refuses_final_component_symlink() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), b"keep").unwrap();
    // 末端组件是链接：ws/victim -> outside/secret.txt。
    std::os::unix::fs::symlink(outside.join("secret.txt"), ws.join("victim")).unwrap();
    let tar = build_tar(
        &tmp.path().join("t"),
        "atk2.tar",
        &[("victim", b"overwritten")],
    );
    let err = super::extract_tar_safe(&tar, &ws).unwrap_err();
    assert!(
        err.contains("symlink"),
        "必须 fail-closed 拒绝，实际错误: {err}"
    );
    assert_eq!(
        std::fs::read(outside.join("secret.txt")).unwrap(),
        b"keep",
        "链接目标不得被覆盖"
    );
}

#[cfg(unix)]
#[test]
fn extract_plain_paths_still_succeed_after_gate() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let tar = build_tar(
        &tmp.path().join("t"),
        "ok.tar",
        &[("a/b.txt", b"hello"), ("top.txt", b"world")],
    );
    let (written, skipped) = super::extract_tar_safe(&tar, &ws).unwrap();
    assert_eq!((written, skipped), (2, 0));
    assert_eq!(std::fs::read(ws.join("a/b.txt")).unwrap(), b"hello");
}

#[cfg(unix)]
#[test]
fn clean_removes_symlink_dir_without_following() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(outside.join("real")).unwrap();
    std::fs::write(outside.join("real").join("f.txt"), b"valuable").unwrap();
    // 工作区内的真实目录 + 指向工作区外目录的链接（node_modules/.bin 常态形态）。
    std::fs::create_dir_all(ws.join("d")).unwrap();
    std::os::unix::fs::symlink(outside.join("real"), ws.join("s")).unwrap();
    super::clean_workspace(&ws).unwrap();
    assert!(
        outside.join("real").join("f.txt").exists(),
        "clean 不得顺着链接清到工作区外"
    );
    assert!(!ws.join("s").exists(), "链接本身应被移除");
    assert!(!ws.join("d").exists(), "真实目录应被移除");
}

// ---- BUG-20261204-025 回归：Windows 链接删除按 reparse 形态分派 ----
// 修复前所有链接（`is_link && !cfg!(unix)`）都走 remove_dir_all——文件
// 型符号链接被 std remove_dir_all 恒报 NotADirectory → 整个 clean 失败
// → 全量同步不可用。分派键=raw attributes DIRECTORY 位（junction 带
// DIRECTORY / 文件链接不带）；junction 无特权可建，文件链接需 dev
// mode/管理员（不可用=诚实 SKIP）。
#[cfg(windows)]
#[test]
fn clean_windows_removes_file_symlink_and_junction_without_following() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(ws.join("plain.txt"), b"x").unwrap();
    std::fs::create_dir_all(ws.join("d")).unwrap();
    std::fs::write(outside.join("t_file.txt"), b"valuable").unwrap();
    std::fs::create_dir_all(outside.join("t_dir")).unwrap();
    std::fs::write(outside.join("t_dir").join("f.txt"), b"valuable").unwrap();
    let jok = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(ws.join("jdir").as_os_str())
        .arg(outside.join("t_dir").as_os_str())
        .output()
        .unwrap()
        .status
        .success();
    let fok = std::process::Command::new("cmd")
        .args(["/C", "mklink"])
        .arg(ws.join("flink.txt").as_os_str())
        .arg(outside.join("t_file.txt").as_os_str())
        .output()
        .unwrap()
        .status
        .success();
    if !jok && !fok {
        eprintln!("SKIP: mklink 不可用（无特权/dev mode），跳过 Windows 链接删除回归");
        return;
    }
    super::clean_workspace(&ws).unwrap();
    // 工作区内容清空（含链接本体），工作区目录保留。
    assert!(!ws.join("plain.txt").exists());
    assert!(!ws.join("d").exists());
    assert!(!ws.join("jdir").exists(), "junction 应被移除");
    assert!(!ws.join("flink.txt").exists(), "文件符号链接应被移除");
    // 目标存活（不跟随）。
    assert!(
        outside.join("t_dir").join("f.txt").exists(),
        "clean 不得顺着 junction 清到工作区外"
    );
    assert!(
        outside.join("t_file.txt").exists(),
        "clean 不得顺着文件链接清到工作区外"
    );
}

// ---- BUG-20261202-033 回归：读方向（guest→host 回传面）symlink 纪律 ----
// 写方向有 ensure_no_symlink_components fail-closed、walk_hash「不跟不落」，
// 读方向（pack_files 打包 / hash_tree 定点指纹 / subtree 扫描）此前用解引用
// fs::metadata 跟随 workspace 内 symlink——读穿 guest 工作区边界 + 宿主
// 基线欺骗面（目标 hash 恰好=基线时宿主误判「VM 侧无篡改」）。统一纪律：
// VM 树是纯文件工作树，读方向同样不跟 symlink，按缺席分类（宿主 commit
// 闸见 missing 诚实报错）。

#[cfg(unix)]
#[test]
fn pack_files_skips_symlink_entry_into_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.txt"), b"topsecret").unwrap();
    std::os::unix::fs::symlink(outside.path().join("secret.txt"), ws.join("leak.txt")).unwrap();
    std::fs::write(ws.join("real.txt"), b"ok").unwrap();

    // pack_files 直测：present 不含 symlink 条目（不跟链接读目标内容）。
    let out = ws.join("out.tar");
    let packed =
        super::pack_files(ws, &["leak.txt".to_string(), "real.txt".to_string()], &out).unwrap();
    assert_eq!(
        packed.present,
        vec!["real.txt".to_string()],
        "symlink 条目不得进包（读穿边界）"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn bulk_read_reports_symlink_path_as_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.txt"), b"topsecret").unwrap();
    std::os::unix::fs::symlink(outside.path().join("secret.txt"), ws.join("leak.txt")).unwrap();

    let transfers = super::new_transfer_map();
    let val = serde_json::json!({ "paths": ["leak.txt"] });
    let resp = super::bulk_read(&val, ws, &transfers).await.unwrap();
    let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
    assert_eq!(
        v["missing"],
        serde_json::json!(["leak.txt"]),
        "symlink 应按缺席分类（宿主 commit 闸见 missing 诚实报错）"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn hash_tree_pinned_paths_skip_symlink() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("s.txt"), b"secret").unwrap();
    std::os::unix::fs::symlink(outside.path().join("s.txt"), ws.join("leak.txt")).unwrap();
    std::fs::write(ws.join("real.txt"), b"ok").unwrap();

    // 定点臂：symlink → 缺席分类（files 不含），普通文件照常。
    let val = serde_json::json!({ "mode": "files", "paths": ["leak.txt", "real.txt"] });
    let resp = super::hash_tree(&val, ws).await.unwrap();
    let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
    let paths: Vec<&str> = v["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        vec!["real.txt"],
        "定点指纹不得跟随 symlink（基线欺骗面）"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn hash_tree_subtree_symlink_root_fails_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path();
    let outside = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(outside.path().join("real")).unwrap();
    std::fs::write(outside.path().join("real").join("f.txt"), b"x").unwrap();
    // 末端 symlink-to-dir：is_dir 会跟随放过 → 扫 workspace 外。
    std::os::unix::fs::symlink(outside.path().join("real"), ws.join("evil-root")).unwrap();
    let val = serde_json::json!({ "mode": "files", "subtree": "evil-root" });
    let err = super::hash_tree(&val, ws).await.unwrap_err();
    assert!(
        err.contains("symlink"),
        "subtree symlink root 必须 fail-closed: {err}"
    );

    // 祖先 symlink（subtree="evil-root/sub" 形态）：symlink_metadata 只对
    // 末端不解引用，祖先链接要逐组件闸——同样 fail-closed。
    std::fs::write(ws.join("probe.txt"), b"y").unwrap();
    let val2 = serde_json::json!({ "mode": "files", "subtree": "evil-root/sub" });
    let err2 = super::hash_tree(&val2, ws).await.unwrap_err();
    assert!(
        err2.contains("symlink"),
        "祖先 symlink 组件必须 fail-closed: {err2}"
    );
}

// ---- BUG-20261202-035 回归：清单路径祖先组件 symlink 闸（fail-closed）----
// 033 只拦末端，祖先链接照穿 symlink_metadata（只放末端不解引用）：
// pack_files/hash_tree 打包或指纹边界外内容（基线欺骗面）、bulk_delete
// 删边界外文件。祖先链接 → 整条操作拒绝；末端缺席/链接语义不变。

#[cfg(unix)]
fn ancestor_symlink_fixture(ws: &std::path::Path) -> tempfile::TempDir {
    let outside = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(outside.path().join("real")).unwrap();
    std::fs::write(outside.path().join("real").join("s.txt"), b"topsecret").unwrap();
    std::os::unix::fs::symlink(outside.path().join("real"), ws.join("link")).unwrap();
    outside
}

#[cfg(unix)]
#[test]
fn pack_files_rejects_ancestor_symlink() {
    let tmp = tempfile::tempdir().unwrap();
    let outside = ancestor_symlink_fixture(tmp.path());
    let out = tmp.path().join("out.tar");
    let err = super::pack_files(tmp.path(), &["link/s.txt".to_string()], &out).unwrap_err();
    assert!(err.contains("symlink"), "祖先链接必须 fail-closed: {err}");
    assert!(
        !out.exists() || std::fs::metadata(&out).unwrap().len() <= 1024 + 512,
        "边界外内容不得进包（空 tar 仅收尾块）"
    );
    assert_eq!(
        std::fs::read(outside.path().join("real").join("s.txt")).unwrap(),
        b"topsecret",
        "边界外文件不得被扰动"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn bulk_read_rejects_ancestor_symlink() {
    let tmp = tempfile::tempdir().unwrap();
    let _ = ancestor_symlink_fixture(tmp.path());
    let val = serde_json::json!({ "paths": ["link/s.txt"] });
    let err = super::bulk_read(&val, tmp.path(), &super::new_transfer_map())
        .await
        .unwrap_err();
    assert!(err.contains("symlink"), "祖先链接必须 fail-closed: {err}");
}

#[cfg(unix)]
#[tokio::test]
async fn hash_tree_pinned_rejects_ancestor_symlink() {
    let tmp = tempfile::tempdir().unwrap();
    let _ = ancestor_symlink_fixture(tmp.path());
    let val = serde_json::json!({ "mode": "files", "paths": ["link/s.txt"] });
    let err = super::hash_tree(&val, tmp.path()).await.unwrap_err();
    assert!(err.contains("symlink"), "祖先链接必须 fail-closed: {err}");
}

#[cfg(unix)]
#[tokio::test]
async fn bulk_delete_rejects_ancestor_symlink_without_deleting_outside() {
    let tmp = tempfile::tempdir().unwrap();
    let outside = ancestor_symlink_fixture(tmp.path());
    let val = serde_json::json!({ "paths": ["link/s.txt"] });
    let err = super::bulk_delete(&val, tmp.path()).await.unwrap_err();
    assert!(err.contains("symlink"), "祖先链接必须 fail-closed: {err}");
    assert!(
        std::fs::symlink_metadata(outside.path().join("real").join("s.txt")).is_ok(),
        "边界外文件不得被删"
    );
    assert!(
        std::fs::symlink_metadata(tmp.path().join("link")).is_ok(),
        "fail-closed 不做任何删除（链接保留）"
    );
}

#[test]
fn ancestor_gate_passes_plain_and_deep_paths() {
    // 正常嵌套路径必须放行（闸不误伤常规清单）。
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("a").join("b")).unwrap();
    super::ensure_no_symlink_ancestors(tmp.path(), std::path::Path::new("top.txt")).unwrap();
    super::ensure_no_symlink_ancestors(tmp.path(), std::path::Path::new("a/b/f.txt")).unwrap();
    // 祖先缺席：放行（下游 NotFound 走缺席分类）。
    super::ensure_no_symlink_ancestors(tmp.path(), std::path::Path::new("x/y/f.txt")).unwrap();
}

// ---- BUG-20261218-018 回归：协议键不得把 `\` 改写成 `/`（别名/越界）----
// `\` 在 Unix 是合法文件名字符。`walk_hash`/`safe_entry_rel` 曾无条件改写：
// VM 文件 `a\b.rs` 被报成 `a/b.rs`（宿主按名回传必然缺席 → commit 永久
// 失败；与真 `a/b.rs` 键互覆 → 静默丢件）；校验**后**的改写还把单组件
// `..\evil.txt` 变成真 `..` 路径 → 解包逃出工作区。修复后：键 = 原样，
// `\` 只在 Windows（它是分隔符）归一。

#[cfg(unix)]
#[tokio::test]
async fn hash_tree_reports_literal_backslash_name_verbatim() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path();
    std::fs::write(ws.join("a\\b.rs"), b"literal").unwrap();
    std::fs::create_dir_all(ws.join("a")).unwrap();
    std::fs::write(ws.join("a").join("b.rs"), b"real").unwrap();
    let val = serde_json::json!({ "mode": "files" });
    let resp = super::hash_tree(&val, ws).await.unwrap();
    let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
    let paths: Vec<&str> = v["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        vec!["a/b.rs", "a\\b.rs"],
        "字面反斜杠名与真嵌套路径是两个文件两把键，不得互覆"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn hash_tree_pinned_literal_backslash_path_resolves() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path();
    std::fs::write(ws.join("a\\b.rs"), b"literal").unwrap();
    let val = serde_json::json!({ "mode": "files", "paths": ["a\\b.rs"] });
    let resp = super::hash_tree(&val, ws).await.unwrap();
    let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
    let paths: Vec<&str> = v["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        vec!["a\\b.rs"],
        "定点指纹按字面名命中字面文件（改写即缺席误判 VM 已删）"
    );
}

#[cfg(unix)]
#[test]
fn extract_keeps_backslash_entry_as_literal_name_no_escape() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    // 单组件 `..\evil.txt`：校验后的 `\`→`/` 改写曾把它变成真 `..` 路径，
    // 解到工作区外（tmp/evil.txt）。修复后按字面名落工作区内。
    let tar = build_tar(&tmp.path().join("t"), "bs.tar", &[("..\\evil.txt", b"pwn")]);
    let (written, skipped) = super::extract_tar_safe(&tar, &ws).unwrap();
    assert_eq!((written, skipped), (1, 0));
    assert!(
        ws.join("..\\evil.txt").is_file(),
        "字面反斜杠名必须作为单个文件名落在工作区内"
    );
    assert!(!tmp.path().join("evil.txt").exists(), "不得逃出工作区");
}

#[cfg(unix)]
#[tokio::test]
async fn bulk_delete_literal_backslash_name_does_not_touch_alias() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path();
    std::fs::create_dir_all(ws.join("a")).unwrap();
    std::fs::write(ws.join("a").join("b.rs"), b"real").unwrap();
    std::fs::write(ws.join("a\\b.rs"), b"literal").unwrap();
    let val = serde_json::json!({ "paths": ["a\\b.rs"] });
    let out = super::bulk_delete(&val, ws).await.unwrap();
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["deleted"], 1, "字面名删除命中字面文件");
    assert_eq!(
        std::fs::read(ws.join("a").join("b.rs")).unwrap(),
        b"real",
        "改写会把删除落到真嵌套路径（删错文件）"
    );
    assert!(!ws.join("a\\b.rs").exists());
}

// ---- BUG-20270101-007 回归：bulk 传输孤儿 tar 泄漏（GC 只扫注册表）----
// 读向：pack_files 在 File::create 之后失败（035 祖先闸 / IO 错 / 收尾
// flush 失败），半截 tar 不进 TransferMap → gc_stale 不可见，永驻临时
// 目录；写向：末块 map.remove 之后解包/清场失败，Err 直接上抛跳过清理
// （状态已出 map，同样 GC 不可见）。两臂失败都必须带走临时 tar。

/// 祖先链接夹具（跨平台）：Windows 用目录 junction（mklink /J 无特权；
/// junction 的 symlink_metadata().file_type().is_symlink()==true，R7024
/// 实机探针实证——035 祖先闸照拦）；Unix 用 symlink。
fn ancestor_link_for_leak_test(ws: &std::path::Path) -> tempfile::TempDir {
    let outside = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(outside.path().join("real")).unwrap();
    std::fs::write(outside.path().join("real").join("s.txt"), b"topsecret").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.path().join("real"), ws.join("link")).unwrap();
    #[cfg(windows)]
    {
        let o = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(ws.join("link"))
            .arg(outside.path().join("real"))
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "mklink /J 失败: {}",
            String::from_utf8_lossy(&o.stderr)
        );
    }
    outside
}

#[test]
fn pack_files_failure_cleans_partial_tar() {
    let tmp = tempfile::tempdir().unwrap();
    let _ = ancestor_link_for_leak_test(tmp.path());
    let out = tmp.path().join("out.tar");
    let err = super::pack_files(tmp.path(), &["link/s.txt".to_string()], &out).unwrap_err();
    assert!(err.contains("symlink"), "祖先链接必须 fail-closed: {err}");
    assert!(
        !out.exists(),
        "半截 tar 必须随失败路径清理（GC 只扫注册表，孤儿不可见）"
    );
}

#[tokio::test]
async fn bulk_write_final_extract_failure_cleans_tar() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path();
    let transfers = super::new_transfer_map();
    // 进程级唯一 id：transfer_dir 是进程共享目录，避免并行测试互撞。
    let id = format!("t-orphan{}", std::process::id());
    // 1024 字节 0xFF = 非法 tar 首块（checksum 必败）→ extract_tar_safe Err。
    let garbage = vec![0xFFu8; 1024];
    let val = serde_json::json!({
        "transfer": id,
        "seq": 0,
        "total": 1,
        "data": base64::engine::general_purpose::STANDARD.encode(&garbage),
        "clean": false,
    });
    let err = super::bulk_write(&val, ws, &transfers).await.unwrap_err();
    assert!(err.contains("tar"), "解包失败必须如实上抛: {err}");
    let tar_path = super::transfer_dir().unwrap().join(format!("{id}.tar"));
    assert!(
        !tar_path.exists(),
        "末块解包失败的临时 tar 必须清理（状态已摘 map，GC 不可见）"
    );
    assert!(transfers.lock().await.is_empty(), "失败传输不得留在注册表");
}

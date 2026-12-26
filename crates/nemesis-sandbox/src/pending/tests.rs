use super::*;
use tempfile::TempDir;

/// Build a temp box tree with one mirrored file: `<box>/drive/C/tmp/a.txt`.
fn one_pending() -> (TempDir, PendingFile) {
    let tmp = TempDir::new().unwrap();
    let box_root = tmp.path().to_path_buf();
    let file = box_root.join("drive").join("C").join("tmp").join("a.txt");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, b"hello").unwrap();
    let pf = PendingFile {
        box_path: file,
        real_path: PathBuf::from(r"C:\tmp\a.txt"),
        size: 5,
    };
    (tmp, pf)
}

#[test]
fn delete_file_removes_box_file() {
    let (_tmp, pf) = one_pending();
    assert!(pf.box_path.exists());
    assert!(delete_file(&pf).unwrap());
    assert!(!pf.box_path.exists());
}

#[test]
fn delete_file_already_gone_is_false() {
    let (_tmp, pf) = one_pending();
    std::fs::remove_file(&pf.box_path).unwrap();
    // Already absent → Ok(false), NOT an error.
    assert!(!delete_file(&pf).unwrap());
}

#[test]
fn delete_file_never_touches_real_path() {
    // Real path doesn't even exist in this temp setup — deleting the box
    // file must not create or modify anything at the real path.
    let (_tmp, pf) = one_pending();
    assert!(!pf.real_path.exists());
    assert!(delete_file(&pf).unwrap());
    assert!(!pf.real_path.exists());
}

// ---------------------------------------------------------------------------
// 覆盖率：real_path_for_box 映射 / enumerate_box 遍历 /
// pending_workspace **安全过滤器**（工作区外的破坏永不进列表 = 沙盒防泄漏
// 命门）/ commit_file 落盘。全部 tempdir 内构造假盒布局，不依赖 Sandboxie。
// ---------------------------------------------------------------------------

fn make_box(tmp: &TempDir) -> std::path::PathBuf {
    let box_root = tmp.path().join("box");
    std::fs::create_dir_all(box_root.join("user").join("current").join("ws")).unwrap();
    std::fs::create_dir_all(box_root.join("drive").join("C").join("Windows")).unwrap();
    std::fs::create_dir_all(box_root.join("drive").join("C").join("proj").join("src")).unwrap();
    std::fs::write(
        box_root
            .join("user")
            .join("current")
            .join("ws")
            .join("a.txt"),
        b"aaa",
    )
    .unwrap();
    std::fs::write(
        box_root
            .join("drive")
            .join("C")
            .join("Windows")
            .join("evil.dll"),
        b"pwn",
    )
    .unwrap();
    std::fs::write(
        box_root
            .join("drive")
            .join("C")
            .join("proj")
            .join("src")
            .join("m.rs"),
        b"fn main(){}",
    )
    .unwrap();
    // 盒元数据：必须被自然排除（不在 user/drive 下）。
    std::fs::write(box_root.join("RegHive"), b"hive").unwrap();
    std::fs::write(box_root.join("DONT-USE.TXT"), b"meta").unwrap();
    box_root
}

// 盒布局映射（drive/<L>/<rest> → <L>:\<rest>）是 Sandboxie Windows 盒的
// 镜像语义，生产路径只在 Windows 运行；Linux 上 join 分隔符不同 → 字符串
// 断言必红。三个盒布局/过滤测试 cfg(windows) 门控（Linux 首跑）。
#[cfg(windows)]
#[test]
fn real_path_for_box_maps_user_drive_and_rejects_metadata() {
    let tmp = TempDir::new().unwrap();
    let box_root = make_box(&tmp);
    let up = Path::new(r"C:\Users\zoo");

    // user/<marker>/<rest> → %USERPROFILE%\<rest>
    assert_eq!(
        real_path_for_box(
            &box_root
                .join("user")
                .join("current")
                .join("ws")
                .join("a.txt"),
            &box_root,
            up
        ),
        Some(up.join("ws").join("a.txt"))
    );
    // drive/<L>/<rest> → <L>:\<rest>
    assert_eq!(
        real_path_for_box(
            &box_root
                .join("drive")
                .join("C")
                .join("proj")
                .join("src")
                .join("m.rs"),
            &box_root,
            up
        ),
        Some(PathBuf::from(r"C:\proj\src\m.rs"))
    );
    // 盒元数据 → None。
    assert_eq!(
        real_path_for_box(&box_root.join("RegHive"), &box_root, up),
        None
    );
    assert_eq!(
        real_path_for_box(&box_root.join("DONT-USE.TXT"), &box_root, up),
        None
    );
    // 前缀不在 box_root 内 → None。
    assert_eq!(
        real_path_for_box(Path::new(r"C:\elsewhere\a"), &box_root, up),
        None
    );
    // user 下没有 marker 段 → None。
    assert_eq!(
        real_path_for_box(&box_root.join("user"), &box_root, up),
        None
    );
}

#[test]
fn enumerate_box_walks_all_mirrored_files_and_skips_metadata() {
    let tmp = TempDir::new().unwrap();
    let box_root = make_box(&tmp);
    let up = Path::new(r"C:\Users\zoo");
    let files = enumerate_box(&box_root, up).unwrap();
    let paths: Vec<String> = files
        .iter()
        .map(|f| f.real_path.to_string_lossy().to_string())
        .collect();
    assert_eq!(files.len(), 3, "{paths:?}");
    assert!(paths.iter().any(|p| p.ends_with("a.txt")));
    assert!(
        paths.iter().any(|p| p.contains("evil.dll")),
        "enumerate 不过滤（过滤在 pending_workspace）"
    );
    assert!(paths.iter().any(|p| p.contains("m.rs")));
    // 元数据绝不出现。
    assert!(!paths.iter().any(|p| p.contains("RegHive")));
    assert!(!paths.iter().any(|p| p.contains("DONT-USE")));
    // size 记录了。
    assert_eq!(
        files
            .iter()
            .find(|f| f.real_path.ends_with("a.txt"))
            .unwrap()
            .size,
        3
    );
}

#[test]
fn enumerate_box_missing_root_returns_empty() {
    let tmp = TempDir::new().unwrap();
    let files = enumerate_box(&tmp.path().join("nope"), Path::new(r"C:\Users\x")).unwrap();
    assert!(files.is_empty());
}

#[cfg(windows)]
#[test]
fn pending_workspace_scopes_to_workspace_subtree_only() {
    // 安全命门：盒内工作区外写入（C:\Windows\evil.dll）绝不能出现在
    // 可提交列表里——用户永远只看到自己工作区的写回。
    let tmp = TempDir::new().unwrap();
    let box_root = make_box(&tmp);
    let up = Path::new(r"C:\Users\zoo");
    let ws = PathBuf::from(r"C:\proj");
    let files = pending_workspace(&box_root, &ws, up).unwrap();
    assert_eq!(files.len(), 1, "只有工作区子树内的文件");
    assert!(files[0].real_path.ends_with("m.rs"));
    // user/current/ws 在 %USERPROFILE% 下，不在 C:\proj 下 → 排除。
}

/// BUG-20261215-021 回归锁（Windows 形态：NTFS read_dir 字典序）：枚举帽
/// （MAX_BOX_FILES=5000）被工作区外镜像子树占满时，工作区写入被无声隐藏
/// ——旧实现下 `pending_workspace` 返回空 = `sandbox pending` 假报
/// 「No pending workspace files」、`commit --all` 静默不完整，残留写入随后
/// 可能被 `sandbox clear` 一并丢弃。同族先例：BUG-8 根修把 read_dir 错误
/// 臂改 loud（「枚举截断伪装成没有待提交」），帽臂同后果漏网。
/// containment 面必须完整走盒——工作区外的盒内子树（盒内 exec 的
/// cargo/npm/浏览器缓存类写入）排在字典序更前（`.aaa` < `.nemesisbot`）
/// 时不得影响工作区清单完整性。
#[cfg(windows)]
#[test]
fn pending_workspace_full_walk_survives_outside_subtree_dominating_cap() {
    let tmp = TempDir::new().unwrap();
    let box_root = tmp.path().join("box");
    // 工作区外镜像子树：5002 个文件（> 旧帽 5000），字典序排在工作区镜像
    // 路径之前（`.aaa` < `.nemesisbot`）→ 旧实现帽在到达工作区前收束。
    let junk = box_root
        .join("drive")
        .join("C")
        .join("Users")
        .join("u")
        .join(".aaa");
    std::fs::create_dir_all(&junk).unwrap();
    for i in 0..5002usize {
        std::fs::write(junk.join(format!("junk_{i:05}.bin")), b"j").unwrap();
    }
    // 工作区镜像：真实工作区 = C:\Users\u\.nemesisbot\workspace（drive 臂
    // 映射的字面盘符路径——pending_workspace 只做 starts_with，不需要真实
    // 存在的 user_profile）。
    let ws_file = box_root
        .join("drive")
        .join("C")
        .join("Users")
        .join("u")
        .join(".nemesisbot")
        .join("workspace")
        .join("w.txt");
    std::fs::create_dir_all(ws_file.parent().unwrap()).unwrap();
    std::fs::write(&ws_file, b"workspace write").unwrap();

    let up = Path::new(r"C:\Users\u");
    let ws = PathBuf::from(r"C:\Users\u\.nemesisbot\workspace");
    let files = pending_workspace(&box_root, &ws, up).unwrap();
    assert!(
        files.iter().any(|f| f.real_path.ends_with("w.txt")),
        "帽被工作区外子树占满时工作区写入必须仍在清单里（got {} 条）",
        files.len()
    );
    assert_eq!(files.len(), 1, "工作区外 junk 不得进清单");
}

/// BUG-20261215-021 回归锁：帽参数化闸旗标。`Some(n)` 到帽收束时
/// `truncated` 必须诚实置位（可能还有更多）；`None` 完整走盒恒 false；
/// `enumerate_box`（粗略面）帽语义不变（5 < 5000 不触帽）。
#[test]
fn enumerate_box_capped_truncation_flag_is_honest() {
    let tmp = TempDir::new().unwrap();
    let box_root = tmp.path().join("box");
    for name in ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"] {
        let p = box_root.join("drive").join("C").join("tmp").join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, b"x").unwrap();
    }
    let up = Path::new(r"C:\Users\x");
    let (files, truncated) = enumerate_box_capped(&box_root, up, Some(3)).unwrap();
    assert_eq!(files.len(), 3, "到帽收束");
    assert!(truncated, "帽截断必须诚实置位");
    let (files, truncated) = enumerate_box_capped(&box_root, up, None).unwrap();
    assert_eq!(files.len(), 5, "无帽完整走盒");
    assert!(!truncated, "无帽恒未截断");
    let files = enumerate_box(&box_root, up).unwrap();
    assert_eq!(files.len(), 5, "粗略面帽（5000）未触及时语义不变");
}

/// BUG-20261215-021 回归锁：双镜像去重（同一 real path 经 user/<marker>
/// 两个 marker 形态各一份，内容分叉时保留盒内 mtime 最新份——fs::copy
/// 保留源 mtime，提交结果确定 = 最新版胜出，提交次序不再敏感）。
#[test]
fn pending_workspace_dedupes_dual_mirror_keeping_newest() {
    let tmp = TempDir::new().unwrap();
    let box_root = tmp.path().join("box");
    let up = tmp.path().join("up");
    std::fs::create_dir_all(&up).unwrap();
    // user/current marker 镜像（旧版，先创建）
    let old_copy = box_root
        .join("user")
        .join("current")
        .join(".nemesisbot")
        .join("workspace")
        .join("dup.txt");
    std::fs::create_dir_all(old_copy.parent().unwrap()).unwrap();
    std::fs::write(&old_copy, b"old version").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(60));
    // user/<其他 marker> 镜像（新版，后创建 → mtime 更新）
    let new_copy = box_root
        .join("user")
        .join("other-marker")
        .join(".nemesisbot")
        .join("workspace")
        .join("dup.txt");
    std::fs::create_dir_all(new_copy.parent().unwrap()).unwrap();
    std::fs::write(&new_copy, b"new version!!").unwrap();

    let ws = up.join(".nemesisbot").join("workspace");
    let files = pending_workspace(&box_root, &ws, &up).unwrap();
    assert_eq!(files.len(), 1, "双镜像必须去重为一条（got {:?}）", files);
    assert!(
        files[0].box_path.ends_with("other-marker")
            || files[0].box_path.to_string_lossy().contains("other-marker"),
        "必须保留 mtime 最新的镜像份，got {}",
        files[0].box_path.display()
    );
    assert_eq!(files[0].size, 13, "size 取的是保留份（新版 13 字节）");
}

#[cfg(windows)]
#[test]
fn pending_workspace_results_sorted_by_real_path() {
    let tmp = TempDir::new().unwrap();
    let box_root = tmp.path().join("box");
    for name in ["c.txt", "a.txt", "b.txt"] {
        let p = box_root.join("drive").join("D").join("ws").join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, b"x").unwrap();
    }
    let files = pending_workspace(
        &box_root,
        &PathBuf::from(r"D:\ws"),
        Path::new(r"C:\Users\x"),
    )
    .unwrap();
    let names: Vec<String> = files
        .iter()
        .map(|f| {
            f.real_path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .to_string()
        })
        .collect();
    assert_eq!(names, vec!["a.txt", "b.txt", "c.txt"]);
}

#[test]
fn commit_file_copies_content_and_creates_parents() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("box_file.bin");
    std::fs::write(&src, b"payload-123").unwrap();
    let dest = tmp.path().join("deep").join("nested").join("out.bin");
    let pf = PendingFile {
        box_path: src,
        real_path: dest.clone(),
        size: 11,
    };
    let n = commit_file(&pf).unwrap();
    assert_eq!(n, 11);
    assert_eq!(std::fs::read(&dest).unwrap(), b"payload-123");
}

#[test]
fn commit_file_missing_box_source_errors_with_context() {
    let tmp = TempDir::new().unwrap();
    let pf = PendingFile {
        box_path: tmp.path().join("gone.bin"),
        real_path: tmp.path().join("out.bin"),
        size: 0,
    };
    let err = commit_file(&pf).unwrap_err();
    assert!(format!("{err:#}").contains("commit"), "{err:#}");
}

// ---------------------------------------------------------------------------
// 覆盖率批次（quality-hardening goal）：walk 的 MAX 上限、
// read_dir 错误臂、delete_file 的目录错误臂、delete_box_contents 的
// 假 Start.exe 成功/失败/缺失三臂。
// ---------------------------------------------------------------------------

#[test]
fn walk_caps_output_at_max_box_files() {
    let tmp = TempDir::new().unwrap();
    let box_root = tmp.path().to_path_buf();
    let ws = box_root.join("drive").join("C").join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    // MAX_BOX_FILES=5000：多造 50 个，断言恰好停在 5000（上限防大盒卡顿）
    for i in 0..5050 {
        std::fs::write(ws.join(format!("f{i:05}.txt")), b"x").unwrap();
    }
    let mut out = Vec::new();
    let mut truncated = false;
    walk(
        &box_root,
        &box_root,
        Path::new(r"C:\Users\x"),
        &mut out,
        Some(MAX_BOX_FILES),
        &mut truncated,
    )
    .unwrap();
    assert_eq!(out.len(), 5000, "必须恰好在 MAX_BOX_FILES 截断");
    assert!(truncated, "帽截断必须诚实置位");
}

#[test]
fn walk_read_dir_error_propagates_with_context() {
    // dir 是文件而非目录 → read_dir Err（非 PermissionDenied）→ 带 context 传播
    let tmp = TempDir::new().unwrap();
    let not_a_dir = tmp.path().join("file.txt");
    std::fs::write(&not_a_dir, b"x").unwrap();
    let mut out = Vec::new();
    let mut truncated = false;
    let err = walk(
        &not_a_dir,
        tmp.path(),
        Path::new(r"C:\Users\x"),
        &mut out,
        None,
        &mut truncated,
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("read_dir"), "{err:#}");
}

#[test]
fn walk_permission_denied_dir_is_skipped_not_fatal() {
    // Windows：icacls 给 Everyone 加 deny ACE（SID S-1-1-0 免本地化）。
    // 任何一步 icacls 失败（容器/精简系统）就跳过——该臂按机器依赖分类。
    let tmp = TempDir::new().unwrap();
    let denied = tmp.path().join("denied");
    std::fs::create_dir_all(&denied).unwrap();
    std::fs::write(denied.join("inside.txt"), b"x").unwrap();
    let deny = std::process::Command::new("icacls")
        .arg(&denied)
        .args(["/deny", "*S-1-1-0:(OI)(CI)F"])
        .output();
    let applied = matches!(&deny, Ok(o) if o.status.success());
    if !applied {
        eprintln!("skip: icacls deny 不可用");
        return;
    }
    // 正常兄弟目录可枚举，deny 目录被跳过（Ok 而非 Err）
    let sibling = tmp.path().join("drive").join("C").join("ok.txt");
    std::fs::create_dir_all(sibling.parent().unwrap()).unwrap();
    std::fs::write(&sibling, b"x").unwrap();
    let mut out = Vec::new();
    let mut truncated = false;
    let r = walk(
        tmp.path(),
        tmp.path(),
        Path::new(r"C:\Users\x"),
        &mut out,
        None,
        &mut truncated,
    );
    // 清理：owner 恒可改 DACL——移除 deny ACE 再删
    let _ = std::process::Command::new("icacls")
        .arg(&denied)
        .args(["/remove:d", "*S-1-1-0"])
        .output();
    let _ = std::process::Command::new("icacls")
        .arg(&denied)
        .args(["/reset"])
        .output();
    let _ = std::fs::remove_dir_all(&denied);

    assert!(
        r.is_ok(),
        "PermissionDenied 目录必须跳过而非 Err: {:?}",
        r.map_err(|e| format!("{e:#}"))
    );
    assert!(
        out.iter().any(|f| f.box_path.ends_with("ok.txt")),
        "兄弟文件仍要枚举到"
    );
    assert!(
        !out.iter().any(|f| f.box_path.ends_with("inside.txt")),
        "deny 目录内的文件不出现"
    );
}

#[test]
fn delete_file_box_path_is_directory_errors() {
    // remove_file 指向目录 → Windows ERROR_ACCESS_DENIED → 非 NotFound 的
    // Err 臂（带 context），而非 panic / false
    let tmp = TempDir::new().unwrap();
    let dir_path = tmp.path().join("drive").join("C").join("subdir");
    std::fs::create_dir_all(&dir_path).unwrap();
    let pf = PendingFile {
        box_path: dir_path,
        real_path: PathBuf::from(r"C:\subdir"),
        size: 0,
    };
    let err = delete_file(&pf).unwrap_err();
    assert!(format!("{err:#}").contains("delete box file"), "{err:#}");
}

/// BUG-20261226-009 回归锁（Windows 臂，containment）：盒内进程首次写入用
/// 漂移大小写的目录组件（LLM 手写路径大小写漂移是常态）时，盒镜像目录以
/// 漂移形态物化 → drive 臂重建的 real path 带漂移组件——containment 必须
/// 按折叠键判含，不得无声排除出待提交清单（`sandbox clear` 丢弃 = 数据
/// 损失）。独立 tempdir 首次物化漂移目录（避免与精确形态目录被 NTFS 大小
/// 写不敏感合并成同一物理目录）。盘符单字母漂移不是缺陷面：std Path 前缀
/// 比较对盘符大小写不敏感（本锁首版实测钉过）。
#[cfg(windows)]
#[test]
fn pending_workspace_survives_case_drifted_real_path_forms() {
    let tmp = TempDir::new().unwrap();
    let box_root = tmp.path().join("box");
    // 漂移形态镜像（.NEMESISBOT 大写目录在本 tmp 首次物化）。
    let drifted = box_root
        .join("drive")
        .join("C")
        .join("Users")
        .join("u")
        .join(".NEMESISBOT")
        .join("workspace")
        .join("w1.txt");
    std::fs::create_dir_all(drifted.parent().unwrap()).unwrap();
    std::fs::write(&drifted, b"one").unwrap();

    let ws = PathBuf::from(r"C:\Users\u\.nemesisbot\workspace");
    let files = pending_workspace(&box_root, &ws, Path::new(r"C:\Users\u")).unwrap();
    let shown: Vec<String> = files
        .iter()
        .map(|f| f.real_path.to_string_lossy().to_string())
        .collect();
    assert_eq!(
        files.len(),
        1,
        "漂移形态必须折叠收编进待提交清单（got {shown:?}）"
    );
    assert!(files[0].real_path.ends_with("w1.txt"), "{shown:?}");
}

/// BUG-20261226-009 回归锁（Windows 臂，去重键）：同一 real path 的 case
/// 漂移双镜像（user 臂精确形态 vs drive 臂大写组件形态）折叠键相同——必须
/// 判重且保留 mtime 最新份。旧实现按精确 PathBuf 判重：漂移份被 containment
/// 排除（旧版连收编都没有）；containment 单修后两份并存、提交次序决定胜者
/// = 旧版可覆盖新版（击穿 BUG-20261215-021「最新 mtime 胜出」保证）。
#[cfg(windows)]
#[test]
fn pending_workspace_dedupes_case_variant_mirror_forms_keeping_newest() {
    let tmp = TempDir::new().unwrap();
    let box_root = tmp.path().join("box");
    let up = Path::new(r"C:\Users\u");
    // user 臂（精确形态，旧版先创建）
    let old_copy = box_root
        .join("user")
        .join("current")
        .join(".nemesisbot")
        .join("workspace")
        .join("dup.txt");
    std::fs::create_dir_all(old_copy.parent().unwrap()).unwrap();
    std::fs::write(&old_copy, b"old version").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(60));
    // drive 臂（.NEMESISBOT 大写漂移形态，新版后创建）
    let new_copy = box_root
        .join("drive")
        .join("C")
        .join("Users")
        .join("u")
        .join(".NEMESISBOT")
        .join("workspace")
        .join("dup.txt");
    std::fs::create_dir_all(new_copy.parent().unwrap()).unwrap();
    std::fs::write(&new_copy, b"new version!!").unwrap();

    let ws = PathBuf::from(r"C:\Users\u\.nemesisbot\workspace");
    let files = pending_workspace(&box_root, &ws, up).unwrap();
    let shown: Vec<String> = files
        .iter()
        .map(|f| f.real_path.to_string_lossy().to_string())
        .collect();
    assert_eq!(
        files.len(),
        1,
        "case 漂移双镜像必须折叠判重为一条（got {shown:?}）"
    );
    assert_eq!(files[0].size, 13, "保留 mtime 最新份（新版 13 字节）");
    assert!(
        files[0].box_path.to_string_lossy().contains("drive"),
        "胜者应是 drive 臂新版，got {}",
        files[0].box_path.display()
    );
}

/// BUG-20261226-009 平台拆分（Linux 臂）：折叠恒等——大小写敏感 FS 上
/// case 变体是真实不同路径：漂移目录不收编（containment 精确）、文件名
/// case 对不判重合并（dedup 精确，两条独立）。
#[cfg(not(windows))]
#[test]
fn pending_workspace_linux_exact_case_semantics() {
    let tmp = TempDir::new().unwrap();
    let box_root = tmp.path().join("box");
    let up = tmp.path().join("up");
    std::fs::create_dir_all(&up).unwrap();
    // ① user 臂精确形态 → 在列。
    let exact = box_root
        .join("user")
        .join("current")
        .join(".nemesisbot")
        .join("workspace")
        .join("ok.txt");
    std::fs::create_dir_all(exact.parent().unwrap()).unwrap();
    std::fs::write(&exact, b"ok").unwrap();
    // ② 目录组件漂移形态（.NEMESISBOT）→ 不同路径，不收编。
    let drifted = box_root
        .join("user")
        .join("current")
        .join(".NEMESISBOT")
        .join("workspace")
        .join("drift.txt");
    std::fs::create_dir_all(drifted.parent().unwrap()).unwrap();
    std::fs::write(&drifted, b"drift").unwrap();
    // ③ 文件名 case 对（dup.txt / DUP.txt，同目录）→ 恒等键 = 两条独立。
    let v1 = box_root
        .join("user")
        .join("m1")
        .join(".nemesisbot")
        .join("workspace")
        .join("dup.txt");
    std::fs::create_dir_all(v1.parent().unwrap()).unwrap();
    std::fs::write(&v1, b"one").unwrap();
    let v2 = box_root
        .join("user")
        .join("m2")
        .join(".nemesisbot")
        .join("workspace")
        .join("DUP.txt");
    std::fs::create_dir_all(v2.parent().unwrap()).unwrap();
    std::fs::write(&v2, b"two").unwrap();

    let ws = up.join(".nemesisbot").join("workspace");
    let files = pending_workspace(&box_root, &ws, &up).unwrap();
    let paths: Vec<String> = files
        .iter()
        .map(|f| f.real_path.to_string_lossy().to_string())
        .collect();
    assert_eq!(
        files.len(),
        3,
        "Linux 恒等：精确形态+文件名 case 对各算独立条目，漂移目录不收编: {paths:?}"
    );
    assert!(!paths.iter().any(|p| p.contains("drift")), "{paths:?}");
    assert!(paths.iter().any(|p| p.ends_with("dup.txt")), "{paths:?}");
    assert!(paths.iter().any(|p| p.ends_with("DUP.txt")), "{paths:?}");
}

#[cfg(windows)]
fn fake_start_exe(dir: &std::path::Path, exit_code: u32) -> std::path::PathBuf {
    let p = dir.join("Start.exe.bat");
    std::fs::write(
        &p,
        format!("@echo off\r\necho start-exe-noise 1>&2\r\nexit /b {exit_code}\r\n"),
    )
    .unwrap();
    p
}

#[cfg(windows)]
#[test]
fn delete_box_contents_fake_start_exe_all_three_outcomes() {
    let tmp = TempDir::new().unwrap();
    // ① exit 0 → Ok
    assert!(delete_box_contents(&fake_start_exe(tmp.path(), 0), "NemesisBox").is_ok());
    // ② exit 2 → bail 且带 stderr
    let err = delete_box_contents(&fake_start_exe(tmp.path(), 2), "NemesisBox").unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("delete_sandbox failed"), "{msg}");
    assert!(msg.contains("start-exe-noise"), "stderr 必须带回: {msg}");
    // ③ Start.exe 缺失 → spawn Err 带 context
    let err2 = delete_box_contents(&tmp.path().join("missing").join("Start.exe"), "NemesisBox")
        .unwrap_err();
    assert!(
        format!("{err2:#}").contains("spawn Start.exe delete_sandbox"),
        "{err2:#}"
    );
}

//! ListDirectoryTool 组装帽测试（BUG-20261212-088 回归锁）：
//! 超条目帽目录诚实截断 + 尾注记，帽内目录行为不变。
//! 旧形态 read_dir 循环无上限逐条 push——数十万条目目录一次性
//! 组装几十 MB String；loop 层 prune/spill 是字符数事后闸，
//! 截断救不了已进内存的结果（read_file 20MB 帽同理由在本位成立）。

use super::*;
use tempfile::TempDir;

#[tokio::test]
async fn list_dir_truncates_beyond_entry_cap() {
    let tmp = TempDir::new().unwrap();
    let big = tmp.path().join("big");
    std::fs::create_dir(&big).unwrap();
    // 帽 10_000 条：写 10_001 个文件触发截断（每个文件名 ~12 字节，
    // 远低于字节帽——本测钉条目维）。
    for i in 0..10_001 {
        std::fs::write(big.join(format!("f{i:05}.txt")), b"x").unwrap();
    }

    let tool = ListDirectoryTool::default();
    let ctx = RequestContext::new("web", "chat1", "user1", "sess1");
    let args = serde_json::json!({ "path": big.to_string_lossy() }).to_string();
    let out = tool.execute(&args, &ctx).await.unwrap();

    assert!(out.contains("[list truncated"), "必须带截断尾注记");
    let lines = out.lines().count();
    assert!(
        lines <= 10_002, // 10_000 条目行 + 1 注记行（可能带空行）
        "条目行必须被帽收编: lines={lines}"
    );
    assert!(
        lines >= 10_001,
        "帽内条目必须保留（10_000 数据行 + 注记）: lines={lines}"
    );

    // 帽内目录行为不变：小目录正常列出、无注记。
    let small = tmp.path().join("small");
    std::fs::create_dir(&small).unwrap();
    std::fs::write(small.join("a.txt"), b"x").unwrap();
    let args = serde_json::json!({ "path": small.to_string_lossy() }).to_string();
    let out = tool.execute(&args, &ctx).await.unwrap();
    assert!(out.contains("a.txt [file]"), "got: {out}");
    assert!(!out.contains("[list truncated"), "小目录不得带注记");
}

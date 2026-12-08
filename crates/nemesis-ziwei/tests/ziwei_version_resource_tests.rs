//! BUG-20261209-001 回归锁：VerQueryValueW 对 StringFileInfo 返回的是 UTF-16
//! WCHAR 字符数（含终止 NUL），而非字节数；此前误除以 2 把所有版本串腰斩截断。
//! 真系统二进制 cmd.exe 对质完整值形态。
#![cfg(windows)]

use nemesis_ziwei::verify::extract_version_resource;

#[test]
fn version_resource_extraction_intact_after_len_fix() {
    let p = std::path::Path::new(r"C:\Windows\System32\cmd.exe");
    if std::fs::metadata(p).is_err() {
        eprintln!("SKIP: {p:?} 不存在");
        return;
    }
    let m = extract_version_resource(p);
    assert!(
        m.contains_key("ProductName") || m.contains_key("FileVersion"),
        "cmd.exe 版本串抽取应完好，实得键：{:?}",
        m.keys().collect::<Vec<_>>()
    );
    if let Some(pn) = m.get("ProductName") {
        assert!(
            pn.contains("Windows") && pn.contains("Operating System"),
            "ProductName 不得被腰斩截断，实得：{pn:?}"
        );
    }
    if let Some(pv) = m.get("ProductVersion") {
        let parts: Vec<&str> = pv.split('.').collect();
        assert!(
            parts.len() >= 4 && parts.iter().all(|s| !s.is_empty()),
            "ProductVersion 应包含完整 4 段版本号，实得：{pv:?}"
        );
    }
    if let Some(fv) = m.get("FileVersion")
        && fv.contains('(')
    {
        assert!(
            fv.contains(')'),
            "FileVersion 括号段落不得被腰斩截断，实得：{fv:?}"
        );
    }
}

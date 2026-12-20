//! 构建脚本：把图标嵌进 exe 资源（资源管理器/任务栏/任务管理器显示）。
//! 图标源文件 tools/app.ico。cdylib 也会被链入同一资源（无害，宿主进程
//! 的展示图标仍由宿主 exe 决定）。

fn main() {
    // ico 变更触发重编
    println!("cargo:rerun-if-changed=tools/app.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    match winresource::WindowsResource::new()
        .set_icon("tools/app.ico")
        .set(
            "FileDescription",
            "方块桌宠 —— 零贴图，纯程序化生成；带 AI 操作引擎",
        )
        .set("ProductName", "Desktop Pet")
        .compile()
    {
        Ok(_) => {}
        Err(e) => panic!("嵌入图标资源失败: {e}"),
    }
}

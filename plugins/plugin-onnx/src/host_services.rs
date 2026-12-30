//! Host services vtable — standalone copy for plugin use.
//!
//! This is a copy of `crates/nemesis-plugin/src/host_services.rs` (struct definition only).
//! Plugins include this file to access the HostServices vtable.
//! Keep in sync with the authoritative definition in nemesis-plugin.

use std::os::raw::c_char;

/// Host services vtable — host 导出给 plugin 的通用能力接口。
#[repr(C)]
pub struct HostServices {
    // ---- 版本 ----
    /// vtable 结构版本号，每新增一批函数 +1。
    pub version: u32,

    // ---- 日志 ----
    /// 通过 host 的 tracing 系统输出日志。
    /// level: 0=trace, 1=debug, 2=info, 3=warn, 4=error
    /// tag: 组件名 (如 "plugin-onnx")
    /// msg: 日志内容
    pub log: Option<extern "C" fn(level: i32, tag: *const c_char, msg: *const c_char)>,

    // ---- 路径解析 ----
    /// 获取 bot 的 workspace 根目录路径，写入 buf。
    /// 返回写入字节数（不含 \\0），负数为错误码。
    pub get_workspace_dir: Option<extern "C" fn(buf: *mut c_char, buf_len: usize) -> i32>,

    /// 获取 plugin 专属数据目录路径 (如 workspace/plugins/plugin-onnx/)。
    /// host 保证目录存在（自动创建）。
    /// 返回写入字节数（不含 \\0），负数为错误码。
    pub get_plugin_data_dir:
        Option<extern "C" fn(plugin_name: *const c_char, buf: *mut c_char, buf_len: usize) -> i32>,

    /// 获取 plugin 专属配置目录路径 (如 workspace/config/plugins/)。
    /// 返回写入字节数（不含 \\0），负数为错误码。
    pub get_plugin_config_dir: Option<extern "C" fn(buf: *mut c_char, buf_len: usize) -> i32>,

    // ---- 文件操作 ----
    /// 检查文件是否存在。1=存在, 0=不存在, 负数=错误。
    pub file_exists: Option<extern "C" fn(path: *const c_char) -> i32>,

    /// 获取文件大小（字节）。-1=文件不存在或错误。
    pub file_size: Option<extern "C" fn(path: *const c_char) -> i64>,

    /// 同步下载文件。host 负责重试、重定向、代理。
    /// 返回 0=成功, 负数=错误。
    pub download_file: Option<extern "C" fn(url: *const c_char, dest_path: *const c_char) -> i32>,

    // ---- 内存管理 ----
    /// 释放 host 分配的字符串内存。
    pub free_string: Option<extern "C" fn(ptr: *mut c_char)>,

    // ---- 图像解码 ----
    pub decode_png: Option<
        extern "C" fn(
            png_data: *const u8,
            png_len: usize,
            out_rgba: *mut u8,
            out_rgba_len: usize,
            out_width: *mut u32,
            out_height: *mut u32,
        ) -> i32,
    >,

    // ---- LLM 完成（v3 尾插）----
    /// 以 host 配置的杂务模型链完成一次 LLM 调用（v3 尾插）。
    /// 返回：0=成功；-1=参数无效；-4=宿主未接线。
    pub llm_complete: Option<
        extern "C" fn(
            request_json: *const c_char,
            plugin_name: *const c_char,
            out_response_json: *mut *mut c_char,
        ) -> i32,
    >,

    // ---- 插件自有配置目录（v3 尾插）----
    /// 获取 plugin 专属配置**子目录**（`workspace/config/plugins/<plugin_name>/`）。
    /// 返回写入字节数（不含 \0），负数为错误码（-1=参数无效，-2=名段非法，
    /// -3=目录创建失败，-4=workspace 基准未就绪）。
    pub get_plugin_owned_config_dir:
        Option<extern "C" fn(plugin_name: *const c_char, buf: *mut c_char, buf_len: usize) -> i32>,

    // ---- 凭据取回（v4 尾插）----
    /// 从宿主凭据 vault 取回秘密原文（v4 尾插）。宿主把 vault 按
    /// `plugin/<注册名>/` 命名空间强制——alias 必须带本插件前缀，越界别名
    /// 宿主侧诚实拒。out_value：成功时宿主填秘密字符串指针（调用方所有
    /// ——经 free_string 释放）；失败且细节可得时也填（同样归调用方）。
    /// 返回：0=成功；-1=参数无效（含命名空间越界）；-3=别名不存在；
    /// -4=vault 不可用（未接线/锁定/IO）。
    pub secret_get: Option<
        extern "C" fn(
            plugin_name: *const c_char,
            alias: *const c_char,
            out_value: *mut *mut c_char,
        ) -> i32,
    >,

    // ---- 消费方请求投递（v5 尾插）----
    /// 经宿主统一通道反连枢纽向消费方对端进程投递一行请求并等待回复（v5 尾插）。
    /// 宿主按 plugin_name 校验路由到对应消费方枢纽（未注册名 = -6）；
    /// payload 原样一行载荷，timeout_ms 单超时（同时约束入队背压与响应等待）。
    /// out_response：成功时宿主填回复行指针（调用方所有——经 free_string
    /// 释放）；失败且细节可得时也填（`{"error":...}` 信封，同样归调用方）。
    /// 返回：0=成功；-1=参数无效；-2=响应编码失败；-4=宿主未接线；-6=请求失败
    /// （无连接/超时/链路丢失，细节在 out_response）。
    /// **同步阻塞调用**——插件侧不得在异步 executor 线程直呼（spawn_blocking 纪律）。
    pub request_consumer: Option<
        extern "C" fn(
            plugin_name: *const c_char,
            payload: *const c_char,
            timeout_ms: u32,
            out_response: *mut *mut c_char,
        ) -> i32,
    >,
}

/// Helper: call host log if available.
pub fn host_log(host: Option<&HostServices>, level: i32, tag: &str, msg: &str) {
    if let Some(h) = host {
        if let Some(log_fn) = h.log {
            let c_tag = std::ffi::CString::new(tag).unwrap_or_default();
            let c_msg = std::ffi::CString::new(msg).unwrap_or_default();
            log_fn(level, c_tag.as_ptr(), c_msg.as_ptr());
        }
    }
}

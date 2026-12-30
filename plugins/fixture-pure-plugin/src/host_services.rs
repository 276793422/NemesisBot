//! Host services vtable — plugin-side struct copy for fixture-native-plugin.
//!
//! 「仅结构定义」副本（plugin-ui 同款纪律）：本文件只含 `HostServices`
//! 结构定义——宿主实现体（host_llm_complete 等）不复制（依赖宿主侧
//! nemesis_http_pool/tokio 面，插件侧无此依赖）。同步单位是 **ABI 布局**
//! （`#[repr(C)]` 属性 + 字段序 + 字段类型），不是注释与宿主实现——
//! drift 测试把 `#[repr(C)]` 结构块归一化（剥注释行与空白）后与真相源
//! 比对。真相源：`crates/nemesis-plugin/src/host_services.rs`。
//!
//! 所有函数指针用 `Option` 包裹：
//! - `Some(fn)` = host 实现了此功能
//! - `None` = host 不支持（plugin 不应调用——v3 尾插纪律：新函数
//!   `version` 字段只作功能支持度判断，无相等闸）

use std::os::raw::c_char;

/// Host services vtable — host 导出给 plugin 的通用能力接口。
///
/// 副本侧特有 `derive(Clone, Copy)`（真相源无 derive）：全部字段为
/// `u32` + `Option<extern "C" fn>`（函数指针天然 Copy），np_init 需要
/// deref-copy 整表；derive 行在 `#[repr(C)]` 之前，不在 ABI 布局比对
/// 窗口内，不影响 drift 测试。
#[derive(Clone, Copy)]
#[repr(C)]
pub struct HostServices {
    // ---- 版本 ----
    /// vtable 结构版本号，每新增一批函数 +1。
    /// Plugin 可检查此值判断 host 的新功能支持程度。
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
    /// 解码 PNG 数据为 RGBA 像素。
    /// png_data/png_len: 输入 PNG 字节
    /// out_rgba: 输出缓冲区（调用者分配），写入 RGBA 数据
    /// out_rgba_len: 输出缓冲区大小（字节）
    /// out_width/out_height: 写入图像尺寸
    /// 返回: 0=成功, 负数=错误（-1=参数无效, -2=解码失败, -3=缓冲区不足）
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
    /// 以 host 配置的杂务模型链完成一次 LLM 调用（v3 尾插；真实调用器经
    /// set_llm_complete_invoker 装配期注入，未注入 = 诚实报 -4 未接线）。
    ///
    /// request_json：`{"lane":"judge|small","messages":[{"role":"user","content":"..."}],"max_tokens":N,"timeout_ms":N}`
    /// （lane 缺省 = judge；messages 至少一条；max_tokens > 0；timeout_ms 0 = 宿主默认）。
    /// plugin_name：记账主体——宿主把 usage 写现有账本（键 `plugin:<plugin_name>/llm`）。
    /// out_response_json：成功时宿主填响应信封指针；
    /// **调用失败（负返回值）且 error 细节可得时也填**——两种情况都归插件所有，
    /// 必须经 host vtable free_string 释放（信封：
    /// `{"content":"...","model":"...","usage":{"input_tokens":N,"output_tokens":N}}`
    /// 或 `{"error":"..."}`）。
    ///
    /// 返回：0=成功；-1=参数无效；-2=响应编码失败；-4=宿主未接线；-5=急停冻结
    /// （estop 闸经 set_llm_estop_gate 装配期注入）；-6=模型调用失败（error
    /// 细节在 out_response_json）。
    /// **同步阻塞调用**——插件侧不得在异步 executor 线程直呼（spawn_blocking 纪律）。
    pub llm_complete: Option<
        extern "C" fn(
            request_json: *const c_char,
            plugin_name: *const c_char,
            out_response_json: *mut *mut c_char,
        ) -> i32,
    >,

    // ---- 插件自有配置目录（v3 尾插）----
    /// 获取 plugin 专属配置**子目录**（`workspace/config/plugins/<plugin_name>/`），
    /// host 保证目录存在（自动创建）。v3 尾插——配置标准由 host 强制：
    /// `plugin_name` 必须是纯名段（拒绝路径分隔符 / `..` / `.` / Windows
    /// 保留名 / 空白，防插件可控输入越界写宿主文件系统）。
    /// 返回写入字节数（不含 \0），负数为错误码（-1=参数无效，-2=名段非法，
    /// -3=目录创建失败，-4=workspace 基准未就绪）。
    pub get_plugin_owned_config_dir:
        Option<extern "C" fn(plugin_name: *const c_char, buf: *mut c_char, buf_len: usize) -> i32>,

    // ---- 凭据取回（v4 尾插）----
    /// 从宿主凭据 vault 取回秘密原文（v4 尾插）。宿主把 vault 按
    /// `plugin/<注册名>/` 命名空间强制——alias 必须带本插件前缀
    /// （如 `plugin/plugin_example/platform_token`），越界别名宿主侧诚实拒。
    /// out_value：成功时宿主填秘密字符串指针（调用方所有——经 free_string
    /// 释放）；失败且细节可得时也填（同样归调用方）。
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
    /// 经宿主统一通道反连枢纽向消费方对端进程投递一行请求并等待回复（v5 尾插，
    /// 2026-12-25 桌宠统一通道反连批 B1）。宿主把请求以信封
    /// `{"reqId":N,"line":payload}` 写进该消费方反连连接的下行队列，对端进程的
    /// 响应帧（`{"reqId":N,"reply"|"error"}`）兑现为返回值。
    /// `plugin_name`：路由键——宿主按插件注册名校验路由到对应消费方枢纽
    /// （未注册名 = -6，不跨消费方误路由）。`payload`：原样一行载荷（协议
    /// 语义归插件与对端，宿主零解释）。`timeout_ms`：单超时（同时约束入队
    /// 背压与响应等待）。
    /// out_response：成功时宿主填回复行指针（调用方所有——经 `free_string`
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

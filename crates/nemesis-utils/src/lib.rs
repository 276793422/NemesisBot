//! NemesisBot utility library.
//!
//! Common utilities: string helpers, media detection, file operations,
//! message splitting, HTTP retry, skill parsing, zip handling.

pub mod env_sanitize;
// SEC-001 引导态凭据判定（BUG-20261130-093 自 nemesisbot/src/common.rs
// 下沉）：引导值集合 = {空, 已知常量}——原 crate 被 web/channels 依赖方向
// 挡住，WS 升级 drive-by 闸需要跨 crate 判同一引导集，单源下沉。
pub mod bootstrap;
// env 布尔旗标宽容解析（BUG-20261122-027）：项目宽容布尔惯例单一真相源
// （true/t/1/yes/on | false/f/0/no/off，大小写不敏感）——config env 覆盖层、
// v4 验签 strict 旗标、desktop child headless 旗标同源消费；程序内部协议
// 标记（"1" 字面契约）不走本函数。
pub mod env_flag;
// 单机实例身份（2026-11-19）：workspace/identity.json 持久
// instance_id——审计链（hash v2）/启动日志的归属锚点。
pub mod instance_identity;
// 子进程文本输出解码单一真相源（BUG-20261115-034）——exec 家族 stdout/
// stderr 严格 UTF-8 优先 + Windows OEM 码页（CJK 族）回落。
pub mod child_decode;
// 关键持久化写失败的进程级信号注册表——
// 生产者 nemesis-agent（chat_log/checkpoint/turn_wal），消费者 gateway
// 水泵（EventHub system-alert + /ready 面）。
pub mod degraded;
pub mod file;
pub mod fsutil;
// sync handler 守卫 block_in_place offload 单一真相源（BUG-20261207-001）：
// BUG-172 家族第二批收编——nemesis-web/cluster 等 sync handler 内的
// thread::sleep 退避重试段改走本 helper，不再手抄守卫副本。
pub mod blocking;
// 进程内活跃文件注册表（BUG-20261126-112）：「文件打开 ⇒ 路径在册」守卫
// ——mtime TTL 清扫对活着但静默的长驻 append 句柄文件（tee / PTY 审计）
// 删除前跳过；Unix unlink 不受打开句柄阻挡，注册表是跨平台单一真相源。
pub mod active_files;
// TCP accept 循环韧性退避（BUG-20261122-019）：瞬态/资源耗尽/未知三分诊
// + 差异化退避——家族正解先例 nemesis-guest::serve_tcp 收敛为共享 API。
pub mod accept_retry;
// HTTP 响应体流式累计闸（BUG-20261107-005）：「bytes() 全量读入后才查上限」
// 形态的 workspace 共享单一真相源——读入中途超限即断。同 media/http_retry
// 走 http 门控（reqwest 不进未启用方的依赖图）。
#[cfg(feature = "http")]
pub mod http_cap;
// reqwest 错误串进消息前的 URL 脱敏（BUG-20261202-037）：错误 Display
// 原样嵌请求 URL，query 串凭据（`?key=`）随之落日志/模型回显。http 门
// 控同 http_cap/http_redirect（reqwest::Error 类型依赖）。
#[cfg(feature = "http")]
pub mod http_redact;
pub mod http_retry;
// 跨主机重定向终止策略（BUG-20261109-014）：带凭据外呼 client 的重定向
// 策略单一真相源——reqwest 默认跨主机只剥标准四头，自定义凭据头
// （x-api-key 等）与 URL path token 会随 302 带去第三方主机。http 门控
// 同 media/http_cap（reqwest 不进未启用方的依赖图）。
#[cfg(feature = "http")]
pub mod http_redirect;
// 请求头防线（BUG-20261122-038）：凭据 trim+控制字符拒绝（纯字符串）+
// 自定义头对 HeaderName/HeaderValue::from_str 精确拦截（http 门控）——
// reqwest .header() 对非法名/值报不点名的 builder error（粘贴 key 带换行
// = 首请求全挂看不出原因；语义勘误 BUG-20261123-013：builder poison 非
// panic，探针钉死），构造咽喉点 create_provider 同源消费。
pub mod header_guard;
// 带帽单行读（横扫角度 B 续——行帧形态）：外部流行读统一实现，
// 裸 read_line 无界积累防 OOM；nemesis-mcp stdio 与 nemesis-channels
// 四通道同源消费，帽值调用方按协议传入。
pub mod json_shape;
pub mod line_cap;
pub mod llm_error_class;
// 用户配置 pattern 的 regex 编译缓存（BUG-20261201-165）：ABAC 三入口与
// cc_hooks hook matcher 两个热路径消费方的单一真相源。
pub mod regex_cache;
// http 门控：media 模块核心是 reqwest 下载——未启用 `http`
// feature 的消费方（nemesis-guest musl 交叉构建）不编译本模块。
#[cfg(feature = "http")]
pub mod media;
pub mod message;
// 浏览器导航 URL scheme 白名单闸（BUG-20261228-106）：file:// 形态经
// Page.navigate 让浏览器进程读任意本地文件回流 agent = 工作区围栏旁路；
// nemesis-browser driver 与 nemesis-guest browser 两漏斗体共同消费。
pub mod navigate_gate;
// 有界管道排干（横扫角度 B）：子进程 stdout/stderr 收集
// 的统一定义——1 MiB 丢头保尾，防高吞吐输出 OOM。
pub mod pipe_cap;
pub mod platform;
// 提示词安全常态化触发（批三 #16）：人格资产变更后 detached spawn
// `eval prompt`（fire-and-forget；非 Windows 恒 no-op + SKIP 落日志）。
// compliance feature 门控（批 0 编译裁剪 2026-12-06）：W1-W6 增强包射程，
// 裁剪态模块整体退出编译（消费点 nemesis-web persona / nemesisbot onboard
// 同步 cfg 织入）。
#[cfg(feature = "compliance")]
pub mod prompt_eval;
// 代理 URL 日志脱敏（SEC-002 口径，BUG-20261120-018 收口）：代理 URL 可
// 携带 userinfo 凭据，日志/错误上下文只落 scheme 不落完整 URL——全仓
// Proxy::all 消费面 Ok/Err 日志臂单一真相源（channels/providers/voice 同
// 依赖）。纯字符串函数零依赖，不设 feature 门。
pub mod proxy_redact;
pub mod sanitize;
pub mod skills;
// fire-and-forget spawn 收尸单一真相源（BUG-20261117-087：std Child drop
// 不收尸，Unix 长命 gateway 下僵尸堆积；oauth 浏览器唤起 + shell_open 打开
// 动作两消费方收敛至此）。
pub mod spawn_reap;
// SSE 事件边界定位单一真相源（原 nemesis-providers/nemesis-mcp
// 各自内联双形态扫描；规范行终止三态逐行独立，CR-only/混合行尾
// 此前零事件解析）。
pub mod sse;
// 存储世代化迁移链骨架（四条铁律的代码化
// 模板——零接线，未来破坏性格式变更时按设计文档契约接线）。
pub mod storage_gen;
// 静态加密（批二）：敏感落盘组件（chat_log/audit_chain）的行级
// AES-256-GCM 信封 + 读侧双形态探测。放本 crate 的原因同 degraded——
// 写入方（nemesis-agent/nemesis-security/nemesis-forge/nemesis-web）与
// DEK 宿主（gateway/vault）的共同下沉依赖；aes-gcm/base64 纯 Rust 零
// C 依赖，不进 sqlite-preflight/http 那样的 feature 门。
// compliance 双态声明（批 0 编译裁剪 2026-12-06）：裁剪态以同名 no-op
// stub 顶替（行为 =「总闸关」逐字节一致，类型面完整防消费方 API 漂移）。
#[cfg(feature = "compliance")]
pub mod storage_enc;
#[cfg(not(feature = "compliance"))]
#[path = "storage_enc_stub.rs"]
pub mod storage_enc;
// 统一 WorkPool 设施（CPU 准入 max(1,N-1) /
// reader-compute-writer 分池 / 双上限背压+类型化 overloaded / 取消三事实分离）。
pub mod workpool;
// （存储韧性）：SQLite 打开面前置守卫——feature 门控，
// 未启用 `sqlite-preflight` 的消费方不编译本模块（rusqlite 不进依赖图）。
#[cfg(feature = "sqlite-preflight")]
pub mod sqlite_preflight;
pub mod string_utils;
// WS 升级 Origin 闸（BUG-20261130-093 CSWSH/drive-by 防护）：浏览器对
// WS 握手不执行 CORS，引导凭据态下 Origin 校验是唯一浏览器侧访问控制。
// bootstrap_driveby_allowed = 引导态判定 × origin/host 同源判定的策略
// 单一真相源（nemesis-web 三升级面 + nemesis-channels websocket 四处共用）。
pub mod ws_origin;
// WS 首帧认证协议核心（S26 凭据迁出 URL）：wire 格式/时限/失败上限/解析/
// 失败计数的单一真相源——五类 WS 升级面（nemesis-web 三 axum 面 + channels
// websocket 通道）共用；各传输层自带读循环包装。
pub mod ws_first_auth;
// RFC 3339 时间戳跨偏移安全比较（BUG-20261123-016）：字典序只在同写者
// 同偏移同精度下成立——本地 `+08:00` 形态写入 × 外部 `Z` 形态输入混用时
// 时间窗过滤/最新值选取静默错序。forge monitor D1/D3 先例语义晋升共享：
// monitor 委托、security AuditFilter、web audit 聚合同源消费。
pub mod ts_order;
// 年龄/保留天数输入上界钳制单一真相源（R735 数字恐慌面：
// chrono Duration::days 恐慌带 + as-cast 回绕负 cutoff 全删带，统一收敛）。
pub mod time_bounds;
// 恒时 token 比较单一真相源（原 nemesis-web api_handlers
// 私有件；web re-export 保路径，nemesis-channels websocket 升级闸跨 crate 消费）。
pub mod verify;
pub mod wait_ready;
// YAML 嵌套深度词法估计单一真相源（BUG-20261110-044：原 nemesis-forge
// 私有件——plain scalar 撇号幻影引号跨行吞计深绕过守卫；晋升后
// nemesis-workflow YAML 解析面同源消费，serde_yaml 深嵌套栈溢出闸）。
pub mod yaml_depth;
pub mod zip_util;

// Re-export the most commonly used functions
pub use file::{
    ATOMIC_TMP_ORPHAN_GRACE, ATOMIC_TMP_PREFIX, ensure_dir, read_file_string, write_file_atomic,
    write_file_atomic_async,
};
#[cfg(feature = "http")]
pub use http_retry::do_request_with_retry_reqwest;
pub use http_retry::{
    RetryConfig, RetryableResponse, do_request_with_retry_simple, should_retry, sleep_with_cancel,
};
pub use json_shape::{ensure_object, json_type_name};
#[cfg(feature = "http")]
pub use media::{
    DownloadOptions, detect_media_type, download_file, download_file_simple,
    download_file_with_opts, is_audio_file, sanitize_filename,
};
pub use message::{format_message, sanitize_for_log, split_message};
pub use navigate_gate::validate_browser_navigate_url;
pub use platform::{
    find_plugin_library, find_plugin_library_in, plugin_library_filename, plugin_library_label,
    plugin_library_stem, plugin_library_stem_on,
};
pub use sanitize::{redact_url_secrets, sanitize_csv, sanitize_path_segment, sanitize_tsv};
pub use skills::{extract_slug, normalize_skill_name};
pub use string_utils::{
    deref_str, format_datetime_compact, format_timestamp, is_blank, json_get_bool, json_get_f64,
    json_get_i64, json_get_str, parse_json, pretty_json, random_id, random_short_id, truncate,
};
pub use verify::verify_token;
pub use zip_util::{create_zip, extract_zip, is_path_within_dir, is_unsafe_rel_path};

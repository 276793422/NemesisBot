//! 工具面：宿主工具桥调进来的裸名 → 桌宠。
//!
//! 五个工具（裸名；agent 面全名 `desktoppet_<裸名>` 由宿主拼装）：
//!
//! | 裸名 | 操作类型 | 用途 | 谁能调 |
//! |---|---|---|---|
//! | `query` | read | 查状态 / 读配置 / 列动作 | 模型 + 面板 |
//! | `act` | write | 做动作 / 写配置 | 模型 + 面板 |
//! | `launch` | write | 唤出桌宠 | 仅面板 |
//! | `quit` | write | 关闭桌宠 | 仅面板 |
//! | `auto_start` | write | 设「随网关启动自动拉起」 | 仅面板 |
//!
//! 纪律：
//! - 动作词表与参数校验在 proto crate（与桌宠自带的 MCP 服务同一张表）
//!   ——这里不重复列动作名，只做来源闸、冻结闸、阶段裁决与回包整理；
//! - 唤出与关闭是人的操作：`launch` / `quit` 只认面板直调来源，模型只能
//!   操作在场的桌宠，不能决定它的生死；
//! - `auto_start` 同样只认面板直调（要不要默认出现桌宠是人的决定），且
//!   不走桌宠——写壳配置 + 更新运行态镜像，由 lib.rs 的派发入口拦截分流
//!   （见 [`set_auto_start`]）；
//! - 托管形态下桌宠随网关启停，开机自启（`auto_run`）不许经工具写；
//! - 急停冻结全部五个工具（含面板的唤出 / 关闭 / 自动拉起开关），但不杀
//!   桌宠进程。
//!
//! 本模块的每个函数都是纯转发 + 裁决：不持锁、不起线程，阻塞上限 =
//! [`Timing::tool_start_wait`]（等启动）或一次桌宠应答。

use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use desktop_pet_proto as proto;

use crate::native_plugin::{NpToolContext, NpToolDescriptor};
use crate::policy::{self, LaunchVerdict, Phase, RequestVerdict};
use crate::protocol::{self, Reply};
use crate::runtime::Runtime;

/// 裸名：查状态 / 读配置 / 列动作（read）
pub const TOOL_QUERY: &str = "query";
/// 裸名：做动作 / 写配置（write）
pub const TOOL_ACT: &str = "act";
/// 裸名：唤出桌宠（write，仅面板）
pub const TOOL_LAUNCH: &str = "launch";
/// 裸名：关闭桌宠（write，仅面板）
pub const TOOL_QUIT: &str = "quit";
/// 裸名：设「随网关启动自动拉起」（write，仅面板；不进 [`dispatch`]——
/// 它写壳配置不走桌宠，由 lib.rs 拦截分流到 [`set_auto_start`]）
pub const TOOL_AUTO_START: &str = "auto_start";

/// 关闭桌宠的命令行（与 proto 的 `route_act("quit", …)` 输出同形；quit
/// 不在工具词表里，所以在这里写死）
const QUIT_LINE: &str = r#"{"action":"quit"}"#;

/// `act` 里改配置的动作名
const CONFIG_SET: &str = "config_set";

/// 工具描述里的统一称呼（模型读）
const PET: &str = "桌宠（屏幕上的桌面宠物）";

/// 急停冻结时全部工具统一的拒绝文案
pub const FROZEN_MESSAGE: &str = "急停中：桌宠工具已冻结（释放急停后恢复）";

/// 引擎挂起时 `act` 的回包注记
const PENDING_NOTE: &str = "桌宠的引擎暂时没有处理这条指令（常见原因：锁屏或睡眠挂起）。指令已经送到桌宠，正常情况下恢复后会执行；一直没反应说明桌宠卡住了。";

/// quit 干净落地的回包注记（自行退出 / 事件已到）
const QUIT_OK_NOTE: &str = "已关闭桌宠（不会自动重新拉起；要再打开在面板点「唤出」）";

/// quit 超时强杀路径的基础注记
const QUIT_KILLED_NOTE: &str = "已按用户关闭记账并强制结束挂起的桌宠（不会自动重新拉起）";

/// 强杀落地等待的兜底上限（强杀本体核验 + 收尸最多 2 秒，留余量）
const QUIT_KILL_REAP: Duration = Duration::from_secs(3);

/// 工具轮询步长
const POLL_STEP: Duration = Duration::from_millis(100);

// ---------------------------------------------------------------------------
// 工具表
// ---------------------------------------------------------------------------

/// 工具描述符（宿主经 `parse_tools_list` 校验后注册；drift 测试钉住与
/// proto 词表的一致性）
pub fn descriptors() -> Vec<NpToolDescriptor> {
    vec![
        NpToolDescriptor {
            name: TOOL_QUERY.into(),
            description: format!(
                "查询{PET}的状态。query=state：完整状态快照（位置、皮肤、各项配置、是否在自主模式、正在进行的动作）；query=config_get：读一项配置（key 必填）；query=list_actions：列出全部可用动作（含运行时 define 教的）。"
            ),
            parameters: proto::query_schema(),
            operation_type: "read".into(),
            min_tier: "big".into(),
            mode: "sync".into(),
        },
        NpToolDescriptor {
            name: TOOL_ACT.into(),
            description: format!(
                "让{PET}做动作或改设置：action 选动作，其余参数按动作填（参数说明里标了每个动作的必填项）。动作按先后排队执行——应答 ok=true 只表示已受理，不等于已经做完；要确认结果用 query(state)。config_set 改外观与行为（缩放、皮肤、配色、自主漫游等）；auto_run 不许改。"
            ),
            parameters: proto::act_schema(),
            operation_type: "write".into(),
            min_tier: "big".into(),
            mode: "sync".into(),
        },
        NpToolDescriptor {
            name: TOOL_LAUNCH.into(),
            description: format!(
                "唤出{PET}：桌宠被用户关闭、或启动失败停下之后，重新把它拉起来。只有桌宠面板能调（唤出是人的操作）。"
            ),
            parameters: Value::Null,
            operation_type: "write".into(),
            min_tier: "big".into(),
            mode: "sync".into(),
        },
        NpToolDescriptor {
            name: TOOL_QUIT.into(),
            description: format!(
                "关闭{PET}（关掉后不会自动重新拉起，可以在桌宠面板再点唤出）。只有桌宠面板能调（关闭是人的操作）。"
            ),
            parameters: Value::Null,
            operation_type: "write".into(),
            min_tier: "big".into(),
            mode: "sync".into(),
        },
        NpToolDescriptor {
            name: TOOL_AUTO_START.into(),
            description: format!(
                "设置{PET}是否随网关启动自动拉起（默认关：开启前网关启动后桌宠不会自己出现）。只有桌宠面板能调（要不要默认出现桌宠是人的决定，模型不能代做）。改动立即保存，下次网关启动生效。"
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "enabled": {
                        "type": "boolean",
                        "description": "true = 下次网关启动自动拉起桌宠；false = 保持待机（默认）"
                    }
                },
                "required": ["enabled"],
                "additionalProperties": false
            }),
            operation_type: "write".into(),
            min_tier: "big".into(),
            mode: "sync".into(),
        },
    ]
}

/// 工具表（`np_tools_list` 的返回串）
pub fn tools_json() -> String {
    serde_json::to_string(&descriptors()).unwrap_or_else(|why| {
        crate::logging::error(&format!("工具表序列化失败：{why}"));
        "[]".to_string()
    })
}

// ---------------------------------------------------------------------------
// 分发
// ---------------------------------------------------------------------------

/// 执行一个裸名工具。
///
/// - `Ok(对象)`：成功——序列化后作为 `NpToolResult::ok` 的 content；
/// - `Err(文案)`：失败——作为 `NpToolResult::err` 的 content（人话，可直接
///   进对话 / 面板提示）。
///
/// `frozen` = 急停冻结位（调用方读全局旗标后传入：本模块不碰全局态）。
pub fn dispatch(
    rt: &Runtime,
    frozen: bool,
    name: &str,
    args: &Value,
    ctx: &NpToolContext,
) -> Result<Value, String> {
    if frozen {
        return Err(FROZEN_MESSAGE.to_string());
    }
    // 仅面板工具的来源闸，清单单一真相源 = [`policy::UI_ONLY_TOOLS`]（此前
    // 各臂硬编码 require_ui_source，清单无人消费；BUG-20261230-005 的教训
    // 是同名工具/动作清单混用——闸由清单驱动后，清单里多谁少谁一眼见分晓）
    if policy::is_ui_only_tool(name) {
        require_ui_source(ctx, name)?;
    }
    match name {
        TOOL_QUERY => query(rt, args),
        TOOL_ACT => act(rt, args),
        TOOL_LAUNCH => launch(rt),
        TOOL_QUIT => quit(rt),
        other => Err(format!("未知工具：{other}")),
    }
}

/// 仅面板可用的工具的来源闸
fn require_ui_source(ctx: &NpToolContext, tool: &str) -> Result<(), String> {
    if policy::ui_only_allowed(&ctx.source) {
        Ok(())
    } else {
        Err(ui_only_message(tool))
    }
}

fn ui_only_message(tool: &str) -> String {
    format!(
        "`{tool}` 只能由用户在桌宠面板里操作（唤出、关闭桌宠与「随网关启动自动拉起」是人的决定，模型不能代做）。需要的话请告诉用户去桌宠面板点。"
    )
}

// ---------------------------------------------------------------------------
// 壳面工具（auto_start：不进 dispatch，写壳配置不走桌宠）
// ---------------------------------------------------------------------------

/// `auto_start`：设「随网关启动自动拉起」。写壳配置文件 + 更新运行态镜像。
///
/// 需要 `PluginState`（壳配置存储与运行态开关都在它上面，[`Runtime`] 没有）
/// ——不进 [`dispatch`]，由 lib.rs 的派发入口在工具派发前拦截分流。停机态
/// 也能切（监督器在不在跑都不影响配置盘上真相）。
///
/// 宿主没给插件自有配置目录 = 改不了盘上初值：照常更新本次进程内的运行态
/// 镜像，回包注记里诚实说明重启后回落缺省（关）。
pub fn set_auto_start(
    st: &crate::PluginState,
    args: &Value,
    ctx: &NpToolContext,
) -> Result<Value, String> {
    require_ui_source(ctx, TOOL_AUTO_START)?;
    let enabled = args
        .get("enabled")
        .and_then(Value::as_bool)
        .ok_or_else(|| {
            "缺少 enabled（布尔值：true = 随网关启动自动拉起，false = 保持待机）".to_string()
        })?;
    let note = match &st.config_store {
        Some(store) => {
            store
                .store(enabled)
                .map_err(|e| format!("写配置文件失败（{}）：{e}", store.path().display()))?;
            if enabled {
                "已开启：下次网关启动会自动拉起桌宠（本次不生效——现在想看桌宠，在面板点「唤出」）。"
            } else {
                "已关闭：下次网关启动桌宠保持待机，不会自己出现（现在已在场的桌宠不受影响）。"
            }
        }
        None => {
            if enabled {
                "已开启（本次进程内生效）。宿主没有提供插件配置目录，网关重启后回落为默认关。"
            } else {
                "已关闭（宿主没有提供插件配置目录，本来就默认关）。"
            }
        }
    };
    st.auto_start
        .store(enabled, std::sync::atomic::Ordering::Release);
    Ok(json!({
        "ok": true,
        "auto_start": enabled,
        "note": note,
    }))
}

/// 入参里的字符串字段（入参 null / 缺键 / 不是字符串都算没有）
fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    match args {
        Value::Object(_) => args.get(key).and_then(Value::as_str),
        _ => None,
    }
}

fn check_args_shape(args: &Value) -> Result<(), String> {
    match args {
        Value::Object(_) | Value::Null => Ok(()),
        _ => Err("参数必须是一个 JSON 对象".to_string()),
    }
}

/// `query`：查状态 / 读配置 / 列动作
fn query(rt: &Runtime, args: &Value) -> Result<Value, String> {
    check_args_shape(args)?;
    let Some(query) = arg_str(args, "query") else {
        return Err("缺少 query（state / config_get / list_actions）".to_string());
    };
    let line = proto::route_query(query, args)?;
    match send(rt, &line)? {
        Outcome::Done(reply, phase) => Ok(accepted(reply, phase)),
        // 查询没有「稍后执行」一说：没拿到结果就是没拿到
        Outcome::Pending(_) => Err(
            "桌宠暂时没有应答（常见原因：锁屏或睡眠挂起），这次查询没有拿到结果——稍后重试。"
                .to_string(),
        ),
    }
}

/// `act`：做动作 / 写配置
fn act(rt: &Runtime, args: &Value) -> Result<Value, String> {
    check_args_shape(args)?;
    let Some(action) = arg_str(args, "action") else {
        return Err("缺少 action（可用动作见工具参数说明）".to_string());
    };
    // 生死类动作不在 act 词表里（proto 会回「未知动作」）——这里给人话。
    // 只拦 launch / quit：auto_start 在动作词表里是桌宠自主模式开关，与仅
    // 面板的壳工具 auto_start 同名不同物，拿工具清单拦动作会把它错杀
    //（BUG-20261230-005）
    if policy::is_ui_only_act_action(action) {
        return Err(ui_only_message(action));
    }
    // 托管形态下桌宠随网关启停：开机自启没有意义，也不许写
    if action == CONFIG_SET && arg_str(args, "key").is_some_and(policy::blocked_config_key) {
        return Err(
            "auto_run 不许改：托管形态下桌宠随网关启停，开机自启没有意义。需要的话请在桌宠自己的控制台里设置。"
                .to_string(),
        );
    }
    let line = proto::route_act(action, args)?;
    match send(rt, &line)? {
        Outcome::Done(reply, phase) => Ok(accepted(reply, phase)),
        Outcome::Pending(phase) => Ok(json!({
            "ok": true,
            "pending": true,
            "phase": phase,
            "note": PENDING_NOTE,
        })),
    }
}

/// `quit`：关闭桌宠（之后不自动重拉）。
///
/// 送达不算完成——送达成功立刻开「在途观察窗口」（`notify_quit_inflight`：
/// 监督线程此后把桌宠的退出——子进程退出码 0 / 反连链路断开——按「用户
/// 关闭」记账，不走崩溃重拉），然后等阶段切到 `UserStopped`（等
/// `quit_kill_wait`）；桌宠挂起（锁屏 / 睡眠，引擎不处理指令）时超时，
/// 请求监督线程按「用户关闭」记账后核验强杀（见
/// [`crate::runtime`]），再等强杀落地。全程有界，结果如实回。
fn quit(rt: &Runtime) -> Result<Value, String> {
    let (reply, phase, pending) = match send(rt, QUIT_LINE)? {
        Outcome::Done(reply, phase) => (Some(reply), phase, false),
        Outcome::Pending(phase) => (None, phase, true),
    };
    // 送达即开「在途观察窗口」：桌宠随后的退出由监督线程按「用户关闭」
    // 记账。false = 监督线程已停（quit 链路本就断了，窗口无从谈起）
    let _ = rt.notify_quit_inflight();
    let timing = rt.timing();
    let deadline = Instant::now() + timing.quit_kill_wait;
    while Instant::now() < deadline {
        if rt.snapshot().phase == Phase::UserStopped {
            let mut result = match reply {
                Some(reply) => accepted(reply, phase),
                None => json!({ "ok": true, "pending": true, "phase": phase }),
            };
            result["note"] = json!(QUIT_OK_NOTE);
            return Ok(result);
        }
        std::thread::sleep(POLL_STEP);
    }
    // base 取在请求前：此后新落的注记（at >= base_at）才是本请求的结局
    let base_at = Instant::now();
    // 超时兜底：请求监督线程核验强杀。false = 监督线程已停（兜底不可用）
    if !rt.request_user_quit() {
        return Ok(json!({
            "ok": true,
            "phase": rt.snapshot().phase,
            "note": "关闭指令已送达，桌宠还没退出；兜底强杀不可用（桌宠插件监督线程已停）——若它自行恢复会照常接管。",
        }));
    }
    // 等强杀落地：结局按注记时间戳识别。recent 是「最新在前」的追加环形
    // 表（cap 12 截尾，at 是落笔时刻）——按计数差切会在截尾下失真，按
    // recent[0] 判断会被并发的「已接管桌宠」插队；强杀只有三种结局注记
    //（成功 / 失败 / 没有进程号），三文本互斥，扫 base 之后的注记段找命中
    let reap_deadline = Instant::now() + QUIT_KILL_REAP;
    let mut result = json!({ "ok": true, "phase": phase });
    if pending {
        result["pending"] = json!(true);
    }
    loop {
        let outcome = rt
            .snapshot()
            .recent
            .iter()
            .take_while(|entry| entry.at >= base_at)
            .map(|entry| entry.text.clone())
            .find(|text| {
                text.contains("已强制结束进程")
                    || text.contains("强制结束桌宠失败")
                    || text.contains("进程号未知")
            });
        if let Some(text) = outcome {
            let note = if text.contains("已强制结束进程") {
                format!("{QUIT_KILLED_NOTE}（{text}）")
            } else if text.contains("进程号未知") {
                format!("{QUIT_KILLED_NOTE}——但{text}。")
            } else {
                format!("{QUIT_KILLED_NOTE}——但{text}")
            };
            result["note"] = json!(note);
            return Ok(result);
        }
        if Instant::now() >= reap_deadline {
            result["note"] = json!(format!(
                "{QUIT_KILLED_NOTE}——强杀结果还没回报（监督线程正忙）；若它自行恢复会照常接管。"
            ));
            return Ok(result);
        }
        std::thread::sleep(POLL_STEP);
    }
}

/// `launch`：唤出桌宠。等到确定结局（在运行 / 这次没起来）或超时——
/// 超时如实回「已受理、还在启动」
fn launch(rt: &Runtime) -> Result<Value, String> {
    let tool_start_wait = rt.timing().tool_start_wait;
    let base = rt.snapshot();
    let mut accepted = match policy::launch_verdict(base.phase) {
        LaunchVerdict::AlreadyRunning => {
            return Ok(json!({
                "ok": true,
                "phase": Phase::Running,
                "pid": base.pid,
                "note": "桌宠已经在运行",
            }));
        }
        LaunchVerdict::Refused => {
            return Err(policy::refused_reason(
                base.phase,
                base.last_error.as_deref(),
            ));
        }
        // 已经在启动的路上：不要求受理确认（监督线程可能正等握手，
        // 这段窗口里收到的唤出命令会被排空丢弃），只等结果
        LaunchVerdict::Starting => true,
        // 要监督线程从头再来一遍：必须看到它受理（受理计数递增）
        LaunchVerdict::Relaunch => false,
    };
    if !rt.request_launch() {
        return Err("桌宠插件没有在运行，处理不了唤出请求。".to_string());
    }
    let deadline = Instant::now() + tool_start_wait;
    loop {
        let snap = rt.snapshot();
        if snap.phase == Phase::Running {
            return Ok(json!({
                "ok": true,
                "phase": Phase::Running,
                "pid": snap.pid,
            }));
        }
        if !accepted {
            if snap.relaunches > base.relaunches {
                accepted = true;
            } else if Instant::now() >= deadline {
                return Err("桌宠插件没有响应唤出请求（监督线程正忙）。稍后重试。".to_string());
            }
        } else if policy::launch_failed(snap.phase) && snap.failed_attempts > base.failed_attempts {
            // 这次没起来，而且停在了自动重试救不了的阶段（执行体缺席 /
            // 不兼容 / 熔断）——如实回失败
            return Err(policy::refused_reason(
                snap.phase,
                snap.last_error.as_deref(),
            ));
        }
        if Instant::now() >= deadline {
            // 还在启动，或启动失败后的退避重试中：请求已受理，结局未定
            let mut result = json!({
                "ok": true,
                "accepted": true,
                "phase": snap.phase,
                "note": "唤出已受理，桌宠还没起来（还在启动，或启动失败后的自动重试中）——稍后刷新查看。",
            });
            if let Some(err) = snap.last_error {
                result["last_error"] = json!(err);
            }
            return Ok(result);
        }
        std::thread::sleep(POLL_STEP);
    }
}

// ---------------------------------------------------------------------------
// 命令通道
// ---------------------------------------------------------------------------

/// 命令送达桌宠之后的结局
enum Outcome {
    /// 桌宠处理了并应答（ok:true 帧的其余顶层字段）+ 应答时的阶段
    Done(Value, Phase),
    /// 桌宠收到了，但引擎没有处理（挂起：锁屏 / 睡眠）
    Pending(Phase),
}

/// 把一行命令发给桌宠：阶段裁决 →（必要时）等启动 → 经宿主统一通道投递
/// （B2 起：`request_consumer` vtable 槽进 gateway 的消费方反连枢纽；不再
/// 直连 pet 行协议 TCP）。
///
/// 连不上「在场的桌宠」时踢监督线程复查（它可能要到下一个保活周期才
/// 发现连接已死），并如实回错误。
fn send(rt: &Runtime, line: &str) -> Result<Outcome, String> {
    if line.len() > protocol::MAX_LINE_BYTES {
        // 桌宠服务线程对超长行只丢弃不应答——发出去只会等出一个假超时
        return Err(format!(
            "指令太长（{} 字节，上限 {}）：请缩短内容（比如把大段文本拆成多条）。",
            line.len(),
            protocol::MAX_LINE_BYTES
        ));
    }
    let timing = rt.timing();
    let deadline = Instant::now() + timing.tool_start_wait;
    let snapshot = loop {
        let snapshot = rt.snapshot();
        match policy::request_verdict(snapshot.phase) {
            RequestVerdict::Go => break snapshot,
            RequestVerdict::Refused => {
                return Err(policy::refused_reason(
                    snapshot.phase,
                    snapshot.last_error.as_deref(),
                ));
            }
            RequestVerdict::Starting => {
                if Instant::now() >= deadline {
                    return Err("桌宠还在启动中，暂时连不上。稍等片刻再试。".to_string());
                }
                std::thread::sleep(POLL_STEP);
            }
        }
    };
    // 桥不可用（宿主未接线 / 参数面错误）与「连不上桌宠」同源处置：
    // 如实报错并踢监督线程复查。路由名固定在 request_pet 内（注册名纪律）
    let reply = match crate::host_bridge::request_pet(line, timing.command_timeout) {
        Ok(reply) => reply,
        Err(why) => Reply::Unreachable(why),
    };
    match reply {
        Reply::Ok(reply) => Ok(Outcome::Done(reply, snapshot.phase)),
        Reply::Timeout => Ok(Outcome::Pending(snapshot.phase)),
        Reply::Err(reply) => Err(rejection(&reply)),
        Reply::Unreachable(why) => {
            rt.kick();
            Err(format!("连不上桌宠（{why}）。桌宠可能正在重启，稍后重试。"))
        }
    }
}

/// 成功应答 → 回包：去掉 `ok`，把桌宠应答的顶层字段展平，带上阶段
/// （顶层覆盖——桌宠应答里若带同名 `phase` 键也以壳为准）
fn accepted(reply: Value, phase: Phase) -> Value {
    let mut fields = match reply {
        Value::Object(fields) => fields,
        _ => Map::new(),
    };
    fields.remove("ok");
    fields.insert("phase".into(), json!(phase));
    fields.insert("ok".into(), Value::Bool(true));
    Value::Object(fields)
}

/// 桌宠处理了并拒绝（ok:false 帧）
fn rejection(reply: &Value) -> String {
    match reply.get("err").and_then(Value::as_str) {
        Some(err) if !err.trim().is_empty() => format!("桌宠拒绝了指令：{err}"),
        _ => format!("桌宠拒绝了指令：{reply}"),
    }
}

#[cfg(test)]
mod tests;

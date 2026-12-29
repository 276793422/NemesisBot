//! 工具面测试：来源闸 / 冻结闸 / 词表边界 / 回包整理 / 唤出结局。
//!
//! 假桌宠来自 `testutil`（`crate::testutil`，serve_via_bridge 已把它桥进
//! host_bridge 静态槽），测试台来自监督器的 `test_support`——同一套假执行
//! 体与快速时序，`Rig` 构造时装好假桥并持全局串行守卫。
//!
//! 假桌宠记下桥上转来的全部命令（含监督线程的接管探测与首轮状态轮询），
//! 所以断言「这次工具调用发了什么」一律先等台子 settle（探测 + 首轮轮询
//! 落账）、再比基线之后的部分；状态轮询间隔在工具面测试里拉到很长，监督
//! 线程不会往命令记录里掺轮询帧。

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::*;
use crate::executor::{ExecutorControl, Launched, Locate, Precheck};
use crate::native_plugin::{NpToolContext, parse_tools_list};
use crate::policy::{Timing, UI_SOURCE};
use crate::runtime::test_support::{Behavior, FakeExecutor, Rig, fast_timing};
use crate::testutil::{FakePet, wait_until};

/// 等待类断言的统一上限
const T: Duration = Duration::from_secs(5);

/// 工具面测试用的时序：状态轮询间隔拉到很长——假桌宠收到的命令只可能
/// 来自工具调用本身（settle 收掉接管探测与首轮轮询之后），断言才定得死；
/// 其余与快速时序相同
fn tool_timing() -> Timing {
    Timing {
        state_poll_interval: Duration::from_secs(600),
        ..fast_timing()
    }
}

/// 面板直调的上下文（宿主 UI 直调链路给的 source）
fn ui_ctx() -> NpToolContext {
    NpToolContext {
        source: UI_SOURCE.into(),
        ..Default::default()
    }
}

/// 模型侧的上下文（对话通道）
fn agent_ctx() -> NpToolContext {
    NpToolContext {
        source: "web".into(),
        session_key: "session-1".into(),
        ..Default::default()
    }
}

// ---------------------------------------------------------------------------
// 测试台
// ---------------------------------------------------------------------------

/// 当前在场的假桌宠（最近拉起的那个）
fn pet(rig: &Rig) -> Arc<FakePet> {
    let pets = rig.executor.pets();
    assert!(!pets.is_empty(), "应有假桌宠在场");
    Arc::clone(pets.last().expect("非空"))
}

/// 接管探测与首轮状态轮询都落账之后，监督线程在轮询间隔内不再发状态查询
/// ——之后测试取的命令基线才是干净的
fn settle(rig: &Rig) {
    let pet = pet(rig);
    let settled = wait_until(T, || {
        pet.commands()
            .iter()
            .filter(|line| line == &protocol::STATE_LINE)
            .count()
            >= 2
    });
    assert!(
        settled,
        "接管探测与首轮状态轮询应在 {} 秒内落账",
        T.as_secs()
    );
}

/// 起一个桌宠已在运行的测试台（假宿主桥与全局串行守卫都在 `Rig` 里）
fn running_rig(tag: &str) -> Rig {
    running_rig_with(tag, tool_timing())
}

fn running_rig_with(tag: &str, timing: Timing) -> Rig {
    let rig = Rig::with_timing(tag, timing);
    rig.start();
    assert!(
        rig.wait_phase(Phase::Running, Duration::from_secs(10)),
        "桌宠应在 10 秒内起来，实际停在 {:?}（{}）",
        rig.rt.phase(),
        rig.rt.snapshot().last_error.unwrap_or_default()
    );
    settle(&rig);
    rig
}

/// 「拉起要先等一阵」的执行体：包一层假执行体，拉起前先睡 `hold`——
/// 「桌宠还在启动」的窗口由测试定长短，不赌线程调度
struct SlowExecutor {
    inner: Arc<FakeExecutor>,
    hold: Duration,
}

impl ExecutorControl for SlowExecutor {
    fn resolve(&self) -> Locate {
        self.inner.resolve()
    }

    fn precheck(&self, exe: &Path) -> Precheck {
        self.inner.precheck(exe)
    }

    fn launch(&self, exe: &Path) -> io::Result<Box<dyn Launched>> {
        thread::sleep(self.hold);
        self.inner.launch(exe)
    }
}

/// 起一个「执行体还在启动」的测试台（返回时阶段 = 启动中，至少维持 `hold`）。
/// 用完要等桌宠起来再放手：拉起进行到一半时停机会留一个假桌宠在临时目录里
fn starting_rig_with(tag: &str, hold: Duration, timing: Timing) -> Rig {
    let rig = Rig::with_timing(tag, timing);
    let slow = Arc::new(SlowExecutor {
        inner: rig.executor.clone(),
        hold,
    });
    assert!(rig.rt.start(slow, true), "监督线程应能启动");
    assert_eq!(rig.rt.phase(), Phase::Starting);
    rig
}

/// 假桌宠在 `base` 之后收到的命令（逐行解析成 JSON 比较——键序不算数）
fn commands_after(pet: &FakePet, base: usize) -> Vec<Value> {
    pet.commands()[base..]
        .iter()
        .map(|line| serde_json::from_str(line).expect("命令行应是 JSON"))
        .collect()
}

/// 让在场的那只假桌宠按「用户关闭」收场：退出码 0，等监督线程记账
fn user_closes(rig: &Rig) {
    pet(rig).exit_with(0);
    assert!(
        rig.wait_phase(Phase::UserStopped, T),
        "应记为用户关闭，实际 {:?}",
        rig.rt.phase()
    );
}

fn run(rig: &Rig, name: &str, args: Value, ctx: &NpToolContext) -> Result<Value, String> {
    dispatch(&rig.rt, false, name, &args, ctx)
}

// ---------------------------------------------------------------------------
// 工具表
// ---------------------------------------------------------------------------

#[test]
fn tool_table_passes_host_validation() {
    let list = parse_tools_list(&tools_json()).expect("工具表应过宿主校验");
    let names: Vec<&str> = list.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, ["query", "act", "launch", "quit", "auto_start"]);
    for d in &list {
        assert!(d.description.len() <= 4000, "{} 描述超帽", d.name);
        assert_eq!(d.mode, "sync");
        assert_eq!(d.min_tier, "big");
    }
    assert_eq!(list[0].operation_type, "read");
    assert_eq!(list[0].parameters, proto::query_schema());
    for d in &list[1..] {
        assert_eq!(d.operation_type, "write", "{}", d.name);
    }
    assert_eq!(list[1].parameters, proto::act_schema());
    assert!(list[2].parameters.is_null());
    assert!(list[3].parameters.is_null());
    // auto_start 是唯一带参数的生死面工具：enabled 必填布尔
    assert!(list[4].parameters.is_object());
    assert!(
        list[4].parameters.to_string().contains("enabled"),
        "auto_start 参数说明要写 enabled：{}",
        list[4].parameters
    );
}

#[test]
fn ui_only_tools_are_all_declared() {
    let names: Vec<String> = descriptors().into_iter().map(|d| d.name).collect();
    for tool in policy::UI_ONLY_TOOLS {
        assert!(names.iter().any(|n| n == tool), "仅面板工具 {tool} 未声明");
    }
}

#[test]
fn descriptions_cover_the_rules_the_caller_must_know() {
    let list = parse_tools_list(&tools_json()).expect("工具表应过宿主校验");
    let act = &list[1].description;
    // 受理 ≠ 完成：模型必须知道要去查状态
    assert!(act.contains("已受理") && act.contains("query(state)"));
    assert!(act.contains("auto_run"));
    for d in &list[2..] {
        assert!(d.description.contains("只有桌宠面板能调"), "{}", d.name);
    }
    assert!(list[3].description.contains("不会自动重新拉起"));
    let auto_start = &list[4].description;
    // 人的决定 + 默认关 + 不当场蹦（下次启动才生效）都要说清楚
    assert!(auto_start.contains("默认关"), "{auto_start}");
    assert!(auto_start.contains("下次网关启动生效"), "{auto_start}");
}

#[test]
fn act_schema_spells_out_required_args_per_action() {
    let schema = proto::act_schema();
    let text = schema.to_string();
    for action in proto::ACT_ACTIONS {
        assert!(text.contains(action), "act schema 没写动作 {action}");
        for key in proto::required_args(action) {
            assert!(
                text.contains(key),
                "act schema 没写 {action} 的必填参数 {key}"
            );
        }
    }
}

#[test]
fn proto_vocabulary_has_no_life_or_death_action() {
    // 出现即 `act` 能绕过来源闸（模型自己关 / 唤出桌宠）
    assert!(!proto::ACT_ACTIONS.contains(&"quit"));
    assert!(!proto::ACT_ACTIONS.contains(&"launch"));
    assert!(proto::route_act("quit", &json!({})).is_err());
    assert!(proto::route_act("launch", &json!({})).is_err());
}

// ---------------------------------------------------------------------------
// 正常转发与回包
// ---------------------------------------------------------------------------

#[test]
fn query_state_flattens_pet_reply() {
    let rig = running_rig("tools-query-state");
    let pet = pet(&rig);
    let base = pet.commands().len();
    let result = run(&rig, TOOL_QUERY, json!({"query": "state"}), &agent_ctx()).expect("应成功");
    assert_eq!(result["ok"], true);
    assert_eq!(result["phase"], "running");
    assert_eq!(result["state"]["status"], "idle");
    assert_eq!(result["state"]["pid"], 5001);
    // 桌宠应答的 ok 键不重复嵌一层
    assert!(result.get("state").and_then(Value::as_object).is_some());
    assert_eq!(commands_after(&pet, base), vec![json!({"action": "state"})]);
}

#[test]
fn query_config_get_and_list_actions_route() {
    let rig = running_rig("tools-query-other");
    let pet = pet(&rig);
    let base = pet.commands().len();
    let out = run(
        &rig,
        TOOL_QUERY,
        json!({"query": "config_get", "key": "scale"}),
        &ui_ctx(),
    )
    .expect("应成功");
    // 假桌宠对 config_get 回 key/value
    assert_eq!(out["key"], "scale");
    assert_eq!(out["value"], false);
    run(
        &rig,
        TOOL_QUERY,
        json!({"query": "list_actions"}),
        &ui_ctx(),
    )
    .expect("应成功");
    assert_eq!(
        commands_after(&pet, base),
        vec![
            json!({"action": "config_get", "key": "scale"}),
            json!({"action": "list"}),
        ]
    );
}

#[test]
fn act_is_acknowledged_as_queued() {
    let rig = running_rig("tools-act-say");
    let pet = pet(&rig);
    let base = pet.commands().len();
    let out = run(
        &rig,
        TOOL_ACT,
        json!({"action": "say", "text": "你好"}),
        &agent_ctx(),
    )
    .expect("应成功");
    assert_eq!(out["ok"], true);
    assert_eq!(out["queued"], 1);
    assert!(out.get("pending").is_none(), "正常受理不带 pending");
    // proto 会把缺省参数补齐（say 的 dur_ms 缺省 2000，与引擎缺省一致，
    // 由 proto 的 route_defaults_match_engine_defaults 钉住）
    assert_eq!(
        commands_after(&pet, base),
        vec![json!({"action": "say", "text": "你好", "dur_ms": 2000.0})]
    );
}

#[test]
fn pet_rejection_is_surfaced_with_reason() {
    let rig = running_rig("tools-reject");
    pet(&rig).set_rejecting(true);
    let err = run(&rig, TOOL_ACT, json!({"action": "jump"}), &agent_ctx()).unwrap_err();
    assert!(err.starts_with("桌宠拒绝了指令："), "{err}");
    assert!(err.contains("no such action"), "{err}");
}

#[test]
fn rejection_without_reason_shows_the_frame() {
    assert_eq!(
        rejection(&json!({"ok": false})),
        "桌宠拒绝了指令：{\"ok\":false}"
    );
    assert_eq!(
        rejection(&json!({"ok": false, "err": "队列已满"})),
        "桌宠拒绝了指令：队列已满"
    );
}

// ---------------------------------------------------------------------------
// 引擎挂起（锁屏 / 睡眠）：桌宠收到但不处理
// ---------------------------------------------------------------------------

#[test]
fn act_on_suspended_pet_is_pending_not_lost() {
    let rig = running_rig("tools-pending-act");
    let pet = pet(&rig);
    let base = pet.commands().len();
    pet.set_suspended(true);
    let out = run(
        &rig,
        TOOL_ACT,
        json!({"action": "say", "text": "稍后说"}),
        &agent_ctx(),
    )
    .expect("挂起的桌宠不算失败");
    assert_eq!(out["ok"], true);
    assert_eq!(out["pending"], true);
    assert_eq!(out["phase"], "running");
    assert!(out["note"].as_str().unwrap().contains("锁屏"), "{out}");
    // 指令确实送到了桌宠（proto 补齐 dur_ms 缺省 2000，同上）
    assert_eq!(
        commands_after(&pet, base),
        vec![json!({"action": "say", "text": "稍后说", "dur_ms": 2000.0})]
    );
}

#[test]
fn query_on_suspended_pet_is_an_error() {
    let rig = running_rig("tools-pending-query");
    pet(&rig).set_suspended(true);
    let err = run(&rig, TOOL_QUERY, json!({"query": "state"}), &ui_ctx()).unwrap_err();
    assert!(err.contains("没有应答"), "{err}");
}

// ---------------------------------------------------------------------------
// 连不上在场的桌宠
// ---------------------------------------------------------------------------

#[test]
fn unanswering_pet_kicks_the_supervisor_and_is_never_doubled() {
    let rig = running_rig("tools-unanswering");
    let pet = pet(&rig);
    // 反连链路断开：桥回「链路断开」错误信封，桌宠进程本身还在场
    pet.set_link_down(true);
    let err = run(&rig, TOOL_QUERY, json!({"query": "state"}), &ui_ctx()).unwrap_err();
    assert!(err.starts_with("连不上桌宠（"), "{err}");
    assert!(err.contains("consumer connection lost"), "{err}");
    // 工具面踢了监督线程：踢一脚立即复查 → 链路观察（进程还在，不判丢失）
    assert!(
        wait_until(T, || {
            rig.rt
                .snapshot()
                .recent
                .iter()
                .any(|e| e.text.contains("桌宠反连链路已断开"))
        }),
        "踢一脚之后应及时复查并转入链路观察，实际 {:?}",
        rig.rt.snapshot().recent
    );
    assert_eq!(rig.rt.phase(), Phase::Running, "链路观察不离开运行态");
    assert_eq!(rig.executor.launches(), 1, "进程还在场时不拉第二个实例");

    // 链路恢复 + 再踢一脚：虚惊一场，原样继续看管
    pet.set_link_down(false);
    assert!(rig.rt.kick(), "踢一脚应受理");
    assert!(
        wait_until(T, || {
            rig.rt
                .snapshot()
                .recent
                .iter()
                .any(|e| e.text.contains("桌宠反连链路已恢复"))
        }),
        "链路恢复应及时被发现，实际 {:?}",
        rig.rt.snapshot().recent
    );
    let snap = rig.rt.snapshot();
    assert_eq!(snap.phase, Phase::Running);
    assert_eq!(snap.pid, Some(5001));
    assert_eq!(snap.restarts, 0, "链路恢复不算丢失后回来");
}

#[test]
fn crashed_pet_is_reported_and_relaunched() {
    let rig = running_rig("tools-crashed");
    let pet = pet(&rig);
    let old_pid = pet.pid();

    // 先断链（桥即时回 -6，此刻阶段仍是 Running——send 的裁决不会被
    // 「丢失 → 退避 → 重拉」的迁移抢在前面），再让桌宠崩溃
    pet.set_link_down(true);
    let err = run(&rig, TOOL_QUERY, json!({"query": "state"}), &ui_ctx()).unwrap_err();
    assert!(err.starts_with("连不上桌宠（"), "{err}");
    pet.kill();
    assert!(
        wait_until(Duration::from_secs(10), || {
            rig.rt.snapshot().pid == Some(old_pid + 1)
        }),
        "崩溃后应重拉新桌宠，实际 {:?}",
        rig.rt.snapshot()
    );
    let now = rig.rt.snapshot();
    assert_eq!(now.phase, Phase::Running);
    assert!(now.restarts >= 1, "重拉应记账");
    assert_eq!(rig.executor.launches(), 2);
}

// ---------------------------------------------------------------------------
// 桌宠还在启动：工具等一等
// ---------------------------------------------------------------------------

#[test]
fn tool_waits_for_a_pet_that_is_starting() {
    let hold = Duration::from_millis(600);
    let rig = starting_rig_with("tools-wait-starting", hold, tool_timing());
    let began = Instant::now();
    let out =
        run(&rig, TOOL_QUERY, json!({"query": "state"}), &ui_ctx()).expect("等到启动后应成功");
    // 确实等了执行体起来（不是撞上一个已经在运行的桌宠）
    assert!(began.elapsed() >= hold / 2, "没等启动窗口就返回了");
    assert_eq!(out["phase"], "running");
    assert_eq!(rig.rt.phase(), Phase::Running);
}

#[test]
fn tool_gives_up_when_pet_stays_starting() {
    let mut timing = tool_timing();
    timing.tool_start_wait = Duration::from_millis(300);
    let rig = starting_rig_with("tools-wait-timeout", Duration::from_millis(1500), timing);
    let err = run(&rig, TOOL_ACT, json!({"action": "jump"}), &ui_ctx()).unwrap_err();
    assert!(err.contains("还在启动中"), "{err}");
    assert_eq!(rig.executor.launches(), 0, "工具面不该自己拉第二个");
    // 等执行体起来再放手（见 `starting_rig_with`）
    assert!(rig.wait_phase(Phase::Running, Duration::from_secs(10)));
}

// ---------------------------------------------------------------------------
// 来源闸：唤出与关闭是人的操作
// ---------------------------------------------------------------------------

#[test]
fn agent_source_cannot_launch_or_quit() {
    let rig = running_rig("tools-agent-launch");
    let pet = pet(&rig);
    let before = pet.commands().len();
    for name in [TOOL_LAUNCH, TOOL_QUIT] {
        let err = run(&rig, name, json!({}), &agent_ctx()).unwrap_err();
        assert!(err.contains("只能由用户在桌宠面板里操作"), "{name}: {err}");
        // 没带来源的上下文同样不行（缺省 = 不是面板）
        let err = run(&rig, name, json!({}), &NpToolContext::default()).unwrap_err();
        assert!(err.contains("只能由用户在桌宠面板里操作"), "{name}: {err}");
    }
    assert_eq!(rig.executor.launches(), 1, "模型侧唤出不该触发拉起");
    assert_eq!(pet.commands().len(), before, "模型侧关闭不该送到桌宠");
    assert_eq!(rig.rt.phase(), Phase::Running);
}

#[test]
fn act_cannot_smuggle_life_or_death_actions() {
    let rig = running_rig("tools-smuggle");
    let pet = pet(&rig);
    let before = pet.commands().len();
    for action in ["quit", "launch"] {
        let err = run(&rig, TOOL_ACT, json!({"action": action}), &ui_ctx()).unwrap_err();
        assert!(
            err.contains("只能由用户在桌宠面板里操作"),
            "{action}: {err}"
        );
    }
    assert_eq!(pet.commands().len(), before);
    assert_eq!(rig.rt.phase(), Phase::Running);
}

#[test]
fn act_auto_start_routes_as_the_autonomy_switch() {
    // BUG-20261230-005：act 的 auto_start 是自主模式开关（proto ACT_ACTIONS
    // 正主），曾被生死闸误当仅面板壳工具拦下，两个来源都到不了桌宠。
    // 面板来源同样放行——闸只认生死类，不认来源。
    let rig = running_rig("tools-act-auto-start");
    let pet = pet(&rig);
    for ctx in [agent_ctx(), ui_ctx()] {
        let base = pet.commands().len();
        let out = run(&rig, TOOL_ACT, json!({"action": "auto_start"}), &ctx)
            .expect("自主模式开关应路由到桌宠");
        assert_eq!(out["ok"], true);
        assert_eq!(
            commands_after(&pet, base),
            vec![json!({"action": "auto_start"})]
        );
    }
    assert_eq!(rig.rt.phase(), Phase::Running);
}

#[test]
fn panel_can_quit_the_pet() {
    let rig = running_rig("tools-ui-quit");
    let pet = pet(&rig);
    let base = pet.commands().len();
    // 假桌宠收到 quit 但不退出（挂起形态）→ 收尸超时走监督线程的核验强杀
    // 兜底（测试台的强杀是替身，只认记账不碰真进程）
    pet.set_quit_no_exit(true);
    let out = run(&rig, TOOL_QUIT, json!({}), &ui_ctx()).expect("面板应能关闭");
    assert_eq!(out["ok"], true);
    let note = out["note"].as_str().unwrap();
    assert!(note.contains("不会自动重新拉起"), "{out}");
    assert!(note.contains("强制结束"), "{out}");
    let after = commands_after(&pet, base);
    assert_eq!(after, vec![json!({ "action": "quit" })], "{after:?}");
    assert_eq!(rig.rt.snapshot().forced_kills, 1, "强杀兜底应已落地");
    assert_eq!(rig.rt.phase(), Phase::UserStopped, "按用户关闭记账");
    assert_eq!(rig.executor.launches(), 1, "用户关闭后不该自动重拉");
}

#[test]
fn quit_reports_done_when_the_pet_exits_on_request() {
    let rig = running_rig("tools-ui-quit-clean");
    let pet = pet(&rig);
    let base = pet.commands().len();
    // 真桌宠的正常收尾：收到 quit 自行退出（退出码 0）
    let out = run(&rig, TOOL_QUIT, json!({}), &ui_ctx()).expect("面板应能关闭");
    assert_eq!(out["ok"], true);
    let note = out["note"].as_str().unwrap();
    assert!(note.contains("已关闭桌宠"), "{out}");
    assert!(note.contains("不会自动重新拉起"), "{out}");
    // 工具只发了 quit；之后的探测对象是已退出的假桌宠（桥不记录对死桌宠
    // 的请求），命令记录停在 quit
    let after = commands_after(&pet, base);
    assert_eq!(after, vec![json!({"action": "quit"})], "{after:?}");
    assert_eq!(rig.rt.phase(), Phase::UserStopped);
    assert_eq!(rig.rt.snapshot().forced_kills, 0, "正常收尾不该动强杀");
    assert_eq!(rig.executor.launches(), 1, "不重拉");
}

#[test]
fn quit_reports_honestly_when_the_forced_kill_fails() {
    let mut rig = running_rig("tools-ui-quit-kill-fail");
    // 假桌宠收到 quit 不退出（挂起形态）+ 强杀替身失败：完整走兜底链
    pet(&rig).set_quit_no_exit(true);
    rig.rt
        .set_kill_for_tests(Arc::new(|_pid: u32, _image: &str| {
            Err("拒绝终止（进程号可能已被复用）".to_string())
        }));
    let out = run(&rig, TOOL_QUIT, json!({}), &ui_ctx()).expect("关闭流程应完整");
    assert_eq!(out["ok"], true);
    let note = out["note"].as_str().unwrap();
    assert!(note.contains("不会自动重新拉起"), "{out}");
    assert!(note.contains("强制结束桌宠失败"), "{out}");
    assert!(note.contains("拒绝终止"), "要带上失败原因：{out}");
    assert_eq!(rig.rt.snapshot().forced_kills, 1, "强杀试过才叫失败");
    assert_eq!(rig.executor.launches(), 1, "不重拉");
    // kill 失败会撤掉关闭闩锁：桌宠还活着，若它自行恢复会照常接管——
    // 这里它一直活着，等重新接管落地（承诺收口，也不给下一个用例留悬念）
    assert!(
        wait_until(T, || {
            let snap = rig.rt.snapshot();
            snap.phase == Phase::Running && snap.pid == Some(5001)
        }),
        "强杀失败后应重新接管同一只桌宠，实际 {:?}",
        rig.rt.snapshot()
    );
    assert_eq!(rig.rt.snapshot().restarts, 0, "重新接管不算丢失后回来");
}

#[test]
fn panel_can_launch_after_user_stop() {
    let rig = running_rig("tools-ui-launch");
    user_closes(&rig);
    let launches = rig.executor.launches();

    let out = run(&rig, TOOL_LAUNCH, json!({}), &ui_ctx()).expect("唤出应成功");
    assert_eq!(out["ok"], true);
    assert_eq!(out["phase"], "running");
    assert_eq!(out["pid"], 5002);
    assert_eq!(rig.executor.launches(), launches + 1);
    assert_eq!(rig.rt.phase(), Phase::Running);
}

#[test]
fn launch_on_a_running_pet_is_a_no_op() {
    let rig = running_rig("tools-launch-running");
    let out = run(&rig, TOOL_LAUNCH, json!({}), &ui_ctx()).expect("应成功");
    assert_eq!(out["phase"], "running");
    assert_eq!(out["pid"], 5001);
    assert!(
        out["note"].as_str().unwrap().contains("已经在运行"),
        "{out}"
    );
    assert_eq!(rig.executor.launches(), 1, "不该重复拉起");
}

#[test]
fn launch_joins_a_start_already_in_progress() {
    // 监督线程正等执行体起来（这段窗口里唤出命令的「受理计数」照样递增）
    // ——唤出不该因此报失败，也不该拉第二个
    let rig = starting_rig_with(
        "tools-launch-joining",
        Duration::from_millis(600),
        tool_timing(),
    );
    let out = run(&rig, TOOL_LAUNCH, json!({}), &ui_ctx()).expect("应等到桌宠起来");
    assert_eq!(out["phase"], "running");
    assert_eq!(out["pid"], 5001);
    assert_eq!(rig.rt.phase(), Phase::Running);
    assert_eq!(rig.executor.launches(), 1, "不该拉第二个");
}

#[test]
fn launch_reports_accepted_when_pet_is_still_starting() {
    // 启动比工具等待上限还久：如实回「已受理、还在启动」，不报失败
    let mut timing = tool_timing();
    timing.tool_start_wait = Duration::from_millis(600);
    let rig = starting_rig_with("tools-launch-slow", Duration::from_millis(1500), timing);
    assert!(rig.wait_phase(Phase::Running, Duration::from_secs(10)));
    settle(&rig);
    user_closes(&rig);

    let out = run(&rig, TOOL_LAUNCH, json!({}), &ui_ctx()).expect("受理不是失败");
    assert_eq!(out["ok"], true);
    assert_eq!(out["accepted"], true);
    assert_eq!(out["phase"], "starting");
    assert!(rig.wait_phase(Phase::Running, Duration::from_secs(10)));
    assert_eq!(rig.executor.launches(), 2);
}

// ---------------------------------------------------------------------------
// 唤出的失败结局
// ---------------------------------------------------------------------------

#[test]
fn launch_fails_honestly_when_executor_stays_missing() {
    let rig = Rig::new("tools-launch-missing");
    rig.executor.set_exe(None);
    rig.start();
    assert!(rig.wait_phase(Phase::ExecutorMissing, T));
    let err = run(&rig, TOOL_LAUNCH, json!({}), &ui_ctx()).unwrap_err();
    assert!(err.contains("找不到桌宠执行体"), "{err}");
    assert!(
        err.contains("测试注入：执行体缺席"),
        "要带上具体原因：{err}"
    );
    assert_eq!(rig.rt.phase(), Phase::ExecutorMissing);
}

#[test]
fn launch_fails_honestly_when_executor_is_incompatible() {
    let rig = Rig::new("tools-launch-incompat");
    rig.executor
        .set_precheck(Precheck::Incompatible("旧版本".into()));
    rig.start();
    assert!(rig.wait_phase(Phase::ExecutorIncompatible, T));
    let err = run(&rig, TOOL_LAUNCH, json!({}), &ui_ctx()).unwrap_err();
    assert!(err.contains("不支持 pet 形态"), "{err}");
    assert!(err.contains("旧版本"), "要带上具体原因：{err}");
    assert_eq!(rig.executor.launches(), 0, "不兼容的执行体不该被拉起");
}

#[test]
fn launch_recovers_once_the_executor_appears() {
    let rig = Rig::new("tools-launch-recover");
    let exe = rig.executor.exe_path();
    rig.executor.set_exe(None);
    rig.start();
    assert!(rig.wait_phase(Phase::ExecutorMissing, T));
    // 人把执行体放了进去，再点一次唤出：重新定位 + 重新预检 + 拉起
    rig.executor.set_exe(Some(exe));
    let out = run(&rig, TOOL_LAUNCH, json!({}), &ui_ctx()).expect("执行体到位后应能唤出");
    assert_eq!(out["phase"], "running");
    assert_eq!(rig.rt.phase(), Phase::Running);
    // 预检次数只断言下界：监督线程自己的巡检可能先一步拿到执行体（那次
    // 预检之后拉起的假桌宠已在场，唤出路径直接接管、不再重复预检）
    assert!(rig.executor.state().prechecks >= 1, "唤出前应预检过执行体");
}

#[test]
fn launch_reports_give_up_when_pet_keeps_dying() {
    let mut timing = tool_timing();
    // 要盖得住整整三轮「拉起 → 即退 → 等后继 → 退避」
    timing.tool_start_wait = Duration::from_secs(6);
    let rig = Rig::with_timing("tools-launch-dying", timing);
    rig.executor
        .set_behavior(Behavior::DieAfter(Duration::from_millis(50)));
    rig.start();
    assert!(rig.wait_phase(Phase::GaveUp, Duration::from_secs(10)));
    let attempts = rig.rt.snapshot().failed_attempts;
    let launches = rig.executor.launches();

    let err = run(&rig, TOOL_LAUNCH, json!({}), &ui_ctx()).unwrap_err();
    assert!(err.contains("连续启动失败"), "{err}");
    assert!(err.contains("「唤出」"), "要告诉人还能再试：{err}");
    assert!(
        rig.executor.launches() > launches,
        "唤出应真的再试过（之前 {launches} 次）"
    );
    assert!(
        rig.rt.snapshot().failed_attempts > attempts,
        "这次唤出的失败应记在失败计数里"
    );
    assert_eq!(rig.rt.phase(), Phase::GaveUp);
}

#[test]
fn launch_is_refused_without_a_desktop() {
    let rig = Rig::with_timing_and_probe("tools-launch-nodesktop", tool_timing(), || Some(false));
    rig.start();
    assert!(rig.wait_phase(Phase::Unavailable, T));
    let err = run(&rig, TOOL_LAUNCH, json!({}), &ui_ctx()).unwrap_err();
    assert!(err.contains("没有可交互的桌面"), "{err}");
    assert_eq!(rig.executor.launches(), 0);
}

#[test]
fn tools_are_refused_while_the_plugin_is_stopped() {
    let rig = Rig::new("tools-stopped");
    assert_eq!(rig.rt.phase(), Phase::Stopped);
    let err = run(&rig, TOOL_LAUNCH, json!({}), &ui_ctx()).unwrap_err();
    assert!(err.contains("桌宠插件已停机"), "{err}");
    let err = run(&rig, TOOL_QUERY, json!({"query": "state"}), &ui_ctx()).unwrap_err();
    assert!(err.contains("桌宠插件已停机"), "{err}");
}

#[test]
fn tools_tell_the_model_to_ask_a_human_when_pet_is_user_stopped() {
    let rig = running_rig("tools-user-stopped");
    user_closes(&rig);
    let err = run(&rig, TOOL_ACT, json!({"action": "jump"}), &agent_ctx()).unwrap_err();
    assert!(err.contains("桌宠已被用户关闭"), "{err}");
    assert!(err.contains("桌宠面板"), "要指路：{err}");
}

// ---------------------------------------------------------------------------
// 冻结闸
// ---------------------------------------------------------------------------

#[test]
fn frozen_rejects_every_tool_without_touching_the_pet() {
    let rig = running_rig("tools-frozen");
    let pet = pet(&rig);
    let before = pet.commands().len();
    let launches = rig.executor.launches();
    for (name, args) in [
        (TOOL_QUERY, json!({"query": "state"})),
        (TOOL_ACT, json!({"action": "jump"})),
        (TOOL_LAUNCH, json!({})),
        (TOOL_QUIT, json!({})),
    ] {
        for ctx in [ui_ctx(), agent_ctx()] {
            let err = dispatch(&rig.rt, true, name, &args, &ctx).unwrap_err();
            assert_eq!(err, FROZEN_MESSAGE, "{name}");
        }
    }
    assert_eq!(pet.commands().len(), before, "冻结时一条指令都不许发出");
    assert_eq!(rig.executor.launches(), launches);
    assert_eq!(rig.rt.phase(), Phase::Running, "急停不杀桌宠");
}

// ---------------------------------------------------------------------------
// 入参与边界
// ---------------------------------------------------------------------------

#[test]
fn unknown_tool_name_is_rejected() {
    let rig = running_rig("tools-unknown");
    let err = run(&rig, "nope", json!({}), &ui_ctx()).unwrap_err();
    assert_eq!(err, "未知工具：nope");
}

#[test]
fn args_must_be_an_object() {
    let rig = running_rig("tools-args-shape");
    let pet = pet(&rig);
    let base = pet.commands().len();
    for bad in [json!("state"), json!(1), json!(["state"])] {
        let err = run(&rig, TOOL_QUERY, bad.clone(), &ui_ctx()).unwrap_err();
        assert_eq!(err, "参数必须是一个 JSON 对象");
        let err = run(&rig, TOOL_ACT, bad, &ui_ctx()).unwrap_err();
        assert_eq!(err, "参数必须是一个 JSON 对象");
    }
    assert!(commands_after(&pet, base).is_empty());
}

#[test]
fn missing_selector_names_the_missing_field() {
    let rig = running_rig("tools-missing-selector");
    let err = run(&rig, TOOL_QUERY, json!({}), &ui_ctx()).unwrap_err();
    assert!(err.contains("缺少 query"), "{err}");
    // 参数缺省（null）同样算没填
    let err = run(&rig, TOOL_QUERY, Value::Null, &ui_ctx()).unwrap_err();
    assert!(err.contains("缺少 query"), "{err}");
    let err = run(&rig, TOOL_ACT, json!({"text": "没有动作名"}), &ui_ctx()).unwrap_err();
    assert!(err.contains("缺少 action"), "{err}");
}

#[test]
fn unknown_actions_and_missing_args_come_from_proto() {
    let rig = running_rig("tools-proto-errors");
    let pet = pet(&rig);
    let base = pet.commands().len();
    let err = run(&rig, TOOL_QUERY, json!({"query": "nope"}), &ui_ctx()).unwrap_err();
    assert!(err.contains("未知查询"), "{err}");
    let err = run(&rig, TOOL_ACT, json!({"action": "nope"}), &ui_ctx()).unwrap_err();
    assert!(err.contains("未知动作"), "{err}");
    let err = run(&rig, TOOL_ACT, json!({"action": "say"}), &ui_ctx()).unwrap_err();
    assert!(err.contains("缺少必填参数 text"), "{err}");
    let err = run(
        &rig,
        TOOL_ACT,
        json!({"action": "move_by", "dx": "左", "dy": 1}),
        &ui_ctx(),
    )
    .unwrap_err();
    assert!(err.contains("参数类型不合法"), "{err}");
    assert!(
        commands_after(&pet, base).is_empty(),
        "不合法的指令不该送到桌宠"
    );
}

#[test]
fn auto_run_cannot_be_written_through_tools() {
    let rig = running_rig("tools-auto-run");
    let pet = pet(&rig);
    let base = pet.commands().len();
    // 键名两头的空白不算数（桌宠读键时同样会去空白）
    for key in ["auto_run", " auto_run "] {
        let err = run(
            &rig,
            TOOL_ACT,
            json!({"action": "config_set", "key": key, "value": true}),
            &ui_ctx(),
        )
        .unwrap_err();
        assert!(err.contains("auto_run 不许改"), "{key:?}: {err}");
    }
    assert!(
        commands_after(&pet, base).is_empty(),
        "被拦的写入不该送到桌宠"
    );
    // 别的配置键照常可写
    let out = run(
        &rig,
        TOOL_ACT,
        json!({"action": "config_set", "key": "scale", "value": 1.2}),
        &ui_ctx(),
    )
    .expect("应成功");
    assert_eq!(out["ok"], true);
    assert_eq!(
        commands_after(&pet, base),
        vec![json!({"action": "config_set", "key": "scale", "value": 1.2})]
    );
}

#[test]
fn oversized_command_is_refused_before_sending() {
    let rig = running_rig("tools-oversized");
    let pet = pet(&rig);
    let base = pet.commands().len();
    let text = "长".repeat(protocol::MAX_LINE_BYTES);
    let err = run(
        &rig,
        TOOL_ACT,
        json!({"action": "say", "text": text}),
        &ui_ctx(),
    )
    .unwrap_err();
    assert!(err.contains("指令太长"), "{err}");
    assert!(
        commands_after(&pet, base).is_empty(),
        "超长指令不该发出去等假超时"
    );
    // 上限之内照发
    let out = run(
        &rig,
        TOOL_ACT,
        json!({"action": "say", "text": "好".repeat(1000)}),
        &ui_ctx(),
    )
    .expect("应成功");
    assert_eq!(out["queued"], 1);
}

#[test]
fn accepted_reply_shape_is_flat_and_phase_wins() {
    let out = accepted(
        json!({"ok": true, "queued": 3, "phase": "骗人"}),
        Phase::Running,
    );
    assert_eq!(out, json!({"queued": 3, "phase": "running", "ok": true}));
    let bare = accepted(json!({"ok": true}), Phase::Running);
    assert_eq!(bare, json!({"phase": "running", "ok": true}));
    // 桌宠应答不是对象（不该出现）：只回阶段与 ok
    let odd = accepted(json!("fine"), Phase::Running);
    assert_eq!(odd, json!({"phase": "running", "ok": true}));
}

// ---------------------------------------------------------------------------
// auto_start：壳面工具（写壳配置不走桌宠，由 lib.rs 拦截分流到这里）
// ---------------------------------------------------------------------------

/// 手构一个最小 `PluginState`（set_auto_start 不走监督器，runtime 恒 None；
/// `with_store` = 是否给壳配置存储——false 是「宿主没给配置目录」形态）。
fn minimal_state(tmp: &crate::testutil::TempDir, with_store: bool) -> crate::PluginState {
    crate::PluginState {
        runtime: std::sync::Mutex::new(None),
        ws_config_file: None,
        data_dir: None,
        config_store: with_store.then(|| crate::shell_config::ShellConfigStore::new(&tmp.path)),
        auto_start: std::sync::atomic::AtomicBool::new(false),
        timing: Timing::default(),
    }
}

#[test]
fn auto_start_requires_the_panel_source() {
    let tmp = crate::testutil::TempDir::new("tools-autostart-gate");
    let st = minimal_state(&tmp, true);
    for ctx in [agent_ctx(), NpToolContext::default()] {
        let err = set_auto_start(&st, &json!({"enabled": true}), &ctx).unwrap_err();
        assert!(err.contains("只能由用户在桌宠面板里操作"), "{err}");
    }
    assert!(
        !st.auto_start.load(std::sync::atomic::Ordering::Relaxed),
        "被拒的调用不许改镜像"
    );
    assert!(
        !tmp.path.join("desktoppet.json").exists(),
        "被拒的调用不许写盘"
    );
}

#[test]
fn panel_can_toggle_auto_start_and_it_persists() {
    let tmp = crate::testutil::TempDir::new("tools-autostart-toggle");
    let st = minimal_state(&tmp, true);
    // 打开：写盘 + 更新镜像 + 注记说清「下次启动才生效，现在想看就唤出」
    let out = set_auto_start(&st, &json!({"enabled": true}), &ui_ctx()).expect("面板应能开");
    assert_eq!(out["ok"], true);
    assert_eq!(out["auto_start"], true);
    let note = out["note"].as_str().unwrap();
    assert!(note.contains("下次网关启动会自动拉起"), "{out}");
    assert!(note.contains("唤出"), "要指路面板唤出：{out}");
    assert!(
        st.auto_start.load(std::sync::atomic::Ordering::Relaxed),
        "镜像应跟着改"
    );
    // 盘上真相：新读一遍存储就是开（不是只改了内存）
    let reread = crate::shell_config::ShellConfigStore::new(&tmp.path);
    assert!(reread.load(), "盘上应存住 true");

    // 关闭：同样写盘 + 镜像回 false + 注记说清已在场的桌宠不受影响
    let out = set_auto_start(&st, &json!({"enabled": false}), &ui_ctx()).expect("面板应能关");
    assert_eq!(out["auto_start"], false);
    let note = out["note"].as_str().unwrap();
    assert!(note.contains("保持待机"), "{out}");
    assert!(note.contains("已在场的桌宠不受影响"), "{out}");
    assert!(
        !st.auto_start.load(std::sync::atomic::Ordering::Relaxed),
        "镜像应跟着改"
    );
    assert!(!reread.load(), "盘上应存住 false");
}

#[test]
fn auto_start_without_enabled_names_the_field() {
    let tmp = crate::testutil::TempDir::new("tools-autostart-arg");
    let st = minimal_state(&tmp, true);
    for bad in [json!({}), json!({"enabled": "yes"}), Value::Null] {
        let err = set_auto_start(&st, &bad, &ui_ctx()).unwrap_err();
        assert!(err.contains("缺少 enabled"), "{bad}: {err}");
        assert!(err.contains("true"), "要说明两个方向：{err}");
    }
    assert!(
        !st.auto_start.load(std::sync::atomic::Ordering::Relaxed),
        "坏参数不许改镜像"
    );
    assert!(!tmp.path.join("desktoppet.json").exists(), "坏参数不许写盘");
}

#[test]
fn auto_start_without_a_config_store_updates_the_mirror_honestly() {
    // 宿主没给配置目录：改不了盘上初值——镜像照改，注记诚实说明重启回落
    let tmp = crate::testutil::TempDir::new("tools-autostart-nostore");
    let st = minimal_state(&tmp, false);
    let out = set_auto_start(&st, &json!({"enabled": true}), &ui_ctx()).expect("应成功");
    assert_eq!(out["auto_start"], true);
    let note = out["note"].as_str().unwrap();
    assert!(note.contains("重启后回落"), "要诚实说明重启回落：{out}");
    assert!(
        st.auto_start.load(std::sync::atomic::Ordering::Relaxed),
        "镜像照改"
    );
    // 关闭方向：没有存储本来就默认关——注记照实说
    let out = set_auto_start(&st, &json!({"enabled": false}), &ui_ctx()).expect("应成功");
    let note = out["note"].as_str().unwrap();
    assert!(note.contains("本来就默认关"), "{out}");
}

#[test]
fn auto_start_reports_the_write_failure_honestly() {
    // 配置目录本身不存在：写盘失败要报路径，不静默
    let st = crate::PluginState {
        runtime: std::sync::Mutex::new(None),
        ws_config_file: None,
        data_dir: None,
        config_store: Some(crate::shell_config::ShellConfigStore::new(Path::new(
            "Z:\\no-such-dir-for-sure\\sub",
        ))),
        auto_start: std::sync::atomic::AtomicBool::new(false),
        timing: Timing::default(),
    };
    let err = set_auto_start(&st, &json!({"enabled": true}), &ui_ctx()).unwrap_err();
    assert!(err.starts_with("写配置文件失败（"), "{err}");
    assert!(err.contains("no-such-dir-for-sure"), "要带上路径：{err}");
    assert!(
        !st.auto_start.load(std::sync::atomic::Ordering::Relaxed),
        "写盘失败不许改镜像"
    );
}

#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""桌宠动作引擎协议一致性测试（MCP 通道版）。

【2026-12-27 套件停用】MCP 外部直驱面已按用户拍板关闭（pet 侧 lib.rs
run_host 的 mcp::spawn 注释停用，无鉴权裸 HTTP 面不保留，desktop-pet.mcp.port
不再写盘）——本套件纯 MCP 驱动，当前不可跑（连接 /mcp 必失败）。恢复方式
二选一：① pet 侧取消 mcp::spawn 注释重编 dll 后照常使用；② 把本套件驱动层
迁移到 gateway 工具面（desktoppet.act/query）或 DLL pet_command 直发。
正文 88 断言的协议语义仍有效，保留不动。

行协议时代本套件走本机 TCP（%TEMP%\\desktop-pet.port）；行协议随 B3 统一
通道反连改造退役后，外部驱动面只剩 MCP（HTTP /mcp，desktop-pet.mcp.port）
与 gateway 工具面 desktoppet.act/query。本套件改为纯 MCP 驱动，覆盖全部
原语/元命令/错误路径/自主模式/配置读写。TCP 形态特有的断言（事件广播帧、
裸 JSON 错误、hello 握手、多连接并发、按名直调自动改写 run）随行协议退役
删除，对应语义回归由 Rust 单测承接（engine/tests.rs）。

用法：
  1. 先让桌宠跑起来（gateway 唤出 / nemesisbot pet 宿主 / ctypes 直载
     pet_start 均可）
  2. python tools/conformance_test.py
     （若桌宠侧设了 DESKTOP_PET_TOKEN，导出同名环境变量即可过 Bearer 鉴权）

自动读取 %TEMP%\\desktop-pet.mcp.port 获取端口；结束时把 config 恢复默认，
不会退出桌宠。
"""
import json
import os
import sys
import time
import urllib.request

HOST = "127.0.0.1"
PASS = 0
FAIL = 0


def read_mcp_port():
    path = os.path.join(
        os.environ.get("TEMP", os.environ.get("TMP", ".")), "desktop-pet.mcp.port")
    if os.path.exists(path):
        with open(path) as f:
            return int(f.read().strip())
    return 8808


MCP_PORT = read_mcp_port()


def mcp(method, params=None, id=1):
    body = json.dumps({"jsonrpc": "2.0", "id": id,
                       "method": method, "params": params or {}}).encode()
    headers = {"Content-Type": "application/json"}
    token = os.environ.get("DESKTOP_PET_TOKEN")
    if token:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(
        f"http://{HOST}:{MCP_PORT}/mcp", data=body, headers=headers)
    with urllib.request.urlopen(req, timeout=5) as resp:
        return json.loads(resp.read())


def mcp_call(tool, args):
    r = mcp("tools/call", {"name": tool, "arguments": args})
    if "error" in r:
        # 校验层拒绝（未知工具 / 缺必填 / 类型不对）走 JSON-RPC error
        return {"ok": False, "err": r["error"].get("message", "")}
    # 引擎响应原样透传（isError 只作标记；ok:false 的 err 在正文里）
    return json.loads(r["result"]["content"][0]["text"])


def state():
    return mcp_call("state", {})["state"]


def drain(timeout=10.0, gap=0.15):
    """等时间线排空（queue==0），返回最新 state"""
    t0 = time.time()
    st = {}
    while time.time() - t0 < timeout:
        st = state()
        if st.get("queue", 1) == 0:
            time.sleep(gap)
            return state()
        time.sleep(gap)
    return st


def wait_state(pred, timeout=12.0, gap=0.15):
    """轮询 state 直到 pred 成立或超时。

    指令排序语义（v0.3.12 起）：一拍指令要等前一拍彻底收场（睡眠含自动
    唤醒+退场倒放）才开始，固定 sleep 会读早——凡是断言"某动作已开始/
    已切换"的地方都用本函数等它真的发生。"""
    deadline = time.time() + timeout
    st = {}
    while time.time() < deadline:
        st = state()
        if pred(st):
            return st
        time.sleep(gap)
    return st


def asleep_fx(fx):
    """断言谓词：正在睡且特效为 fx（0=站睡 1=躺棺 2=立棺）"""
    return lambda s: s.get("pet_state") == "Sleep" and (s.get("sleep_fx") or {}).get("fx") == fx


def check(name, cond, detail=""):
    global PASS, FAIL
    if cond:
        PASS += 1
        print(f"  [PASS] {name}")
    else:
        FAIL += 1
        print(f"  [FAIL] {name}  {detail}")


def main():
    print(f"== 桌宠协议一致性测试（MCP）  {HOST}:{MCP_PORT} ==")
    # 对接接管模式：关闭自主行为，行为完全由命令驱动（保证测试确定性）
    # 皮肤钉回 0 史蒂夫（上游验收可能把 scheme 停在 11 僵尸——僵尸缺省
    # dance=jiangshi 会让"缺省 disco"断言假失败）
    mcp_call("stop", {})
    mcp_call("config", {"key": "scheme", "value": 0})
    mcp_call("config", {"key": "auto_roam", "value": False})
    time.sleep(0.3)

    # --- [1] 基础查询 ---
    print("[1] 基础查询")
    st = state()
    check("state 含 status/pet_state", "status" in st and "pet_state" in st)
    ver = st.get("version")
    check("state 含 version（语义化版本）",
          isinstance(ver, str) and len(ver.split(".")) >= 2, f"实际={ver}")
    r = mcp_call("config", {"key": "version"})
    check("config_get version 同源", r.get("ok") is True and r.get("value") == ver,
          f"实际={r.get('value')}")
    r = mcp_call("list_actions", {})
    acts = {a["name"]: a["kind"] for a in r.get("actions", [])}
    check("list 含原语 say/jump/pose/walk_to",
          all(k in acts for k in ("say", "jump", "pose", "walk_to")))
    check("list 含内置组合 wave/dance", all(k in acts for k in ("wave", "dance")))
    check("say 是 primitive", acts.get("say") == "primitive")

    # --- [2] 时间线动作 ---
    print("[2] 时间线动作")
    r = mcp_call("say", {"text": "协议测试 hello_interface! ✨", "dur_ms": 1500})
    check("say(含中文/emoji) ok", r.get("ok") is True)
    r = mcp_call("jump", {"height": 4, "dur_ms": 500})
    check("jump ok", r.get("ok") is True)
    r = mcp_call("pose", {"name": "wave", "dur_ms": 800})
    check("pose wave ok", r.get("ok") is True)
    r = mcp_call("look", {"x": 0.5, "y": 0.3, "dur_ms": 500})
    check("look ok", r.get("ok") is True)
    r = mcp_call("move_by", {"dx": 30, "dy": -20, "dur_ms": 400})
    check("move_by ok", r.get("ok") is True)
    r = mcp_call("set_color", {"part": "shirt", "hex": "#ff8800"})
    check("set_color ok", r.get("ok") is True)
    r = mcp_call("set_color", {"part": "shirt", "hex": "#0f9e9e"})
    check("set_color 还原 ok", r.get("ok") is True)
    r = mcp_call("wait", {"dur_ms": 50})
    check("wait ok", r.get("ok") is True)
    r = mcp_call("reset", {})
    check("reset ok", r.get("ok") is True)
    # 姿势预设变体：全皮肤可用（sword 仅擎天有动作分支，其他皮肤协议层 ok）
    for pose_name in ("nod", "shake", "spin", "wiggle", "sword"):
        r = mcp_call("pose", {"name": pose_name})
        check(f"pose {pose_name} ok", r.get("ok") is True, f"实际={r}")
    r = mcp_call("emote", {"kind": "happy", "dur_ms": 500})
    check("emote happy ok", r.get("ok") is True)

    # --- [3] set_joint 关节级覆盖：生效遥测+自动回弹+未知关节报错 ---
    print("[3] set_joint")
    drain()  # 排空队列，避免覆盖效果被前面时间线动作延迟
    r = mcp_call("set_joint", {"joint": "arm_pitch_l", "deg": -86, "dur_ms": 1200})
    check("set_joint ok", r.get("ok") is True, f"实际={r}")
    time.sleep(0.3)
    st = state()
    ovr = st.get("joint_ovr") or []
    check("set_joint 生效遥测出现在 state",
          any(o[0] == "arm_pitch_l" and abs(o[1] - (-86.0)) < 0.5 and o[2] > 0 for o in ovr),
          f"joint_ovr={ovr}")
    r = mcp_call("set_joint", {"joint": "胳膊肘", "deg": 10})
    check("set_joint 未知关节报错", r.get("ok") is False and "head_yaw" in (r.get("err") or ""),
          f"实际={r}")
    st = state()
    check("报错不产生覆盖条目", not any(o[0] == "胳膊肘" for o in (st.get("joint_ovr") or [])),
          f"joint_ovr={st.get('joint_ovr')}")
    # 回弹：dur 1.2s + 0.3s 回弹窗后覆盖清空
    st = wait_state(lambda s: not (s.get("joint_ovr") or []), timeout=4.0)
    check("set_joint 到期自动回弹清空", not (st.get("joint_ovr") or []),
          f"joint_ovr={st.get('joint_ovr')}")

    # --- [4] 跳舞会话（真跳舞：成套编舞+合成鼓点，style 缺省 disco）---
    print("[4] dance 会话")
    drain()  # 排空前面时间线动作，确保 dance 立即开跳
    r = mcp_call("pose", {"name": "dance", "dur_ms": 4000})
    check("pose dance ok", r.get("ok") is True)
    st = wait_state(lambda s: (s.get("dance") or {}).get("style") == "disco"
                    and (s.get("dance") or {}).get("beat", 0) > 0)
    d = st.get("dance") or {}
    check("dance 遥测出现且 style=disco", d.get("style") == "disco", f"dance={d}")
    check("dance dur 取整到整乐句(4.0s)", abs((d.get("dur") or 0) - 4.0) < 0.3, f"dur={d.get('dur')}")
    check("dance beat 浮点拍数", isinstance(d.get("beat"), (int, float)) and d.get("beat", 0) > 0)
    # 打断用 stop（旁路立即生效）；idle 是排队原语，会等舞跳完才回待机（协议 §4.1）
    r = mcp_call("stop", {})
    check("stop 打断 dance ok", r.get("ok") is True)
    time.sleep(2.2)  # stop→Effect::Idle→优雅退场(谢幕+归位 1.7s)后清除
    st = state()
    check("dance 退场后清除", (st.get("dance") or None) is None, f"dance={st.get('dance')}")

    # --- [5] 睡眠与外部唤醒 ---
    print("[5] 睡眠/唤醒")
    drain()
    mcp_call("sleep", {"dur_ms": 1200})
    time.sleep(0.4)
    st = state()
    check("sleep 后进入睡觉", st.get("pet_state") == "Sleep", f"实际={st.get('pet_state')}")
    # 睡着后顶层 say 立即生效（v0.3 起 say 不进时间线——排队会被长动作饿死）：
    # 气泡马上弹出并顺带唤醒；组合动作内的 Step::Say 仍按时间线排队
    r = mcp_call("say", {"text": "吵醒我？", "dur_ms": 1500})
    time.sleep(0.3)
    st = state()
    check("睡梦中 say 立即弹出并唤醒", st.get("bubble") == "吵醒我？" and st.get("pet_state") != "Sleep",
          f"实际={st.get('pet_state')}/{st.get('bubble')}")
    time.sleep(1.6)
    st = state()
    check("气泡按 dur 过期", st.get("bubble") is None, f"实际={st.get('bubble')}")
    mcp_call("sleep", {"dur_ms": 1000})
    wait_state(lambda s: s.get("pet_state") == "Sleep")
    r = mcp_call("wake", {})
    st = wait_state(lambda s: s.get("pet_state") != "Sleep")
    check("wake 命令唤醒", st.get("pet_state") != "Sleep")
    # 睡眠特效三选一：style 参数直达（fx 遥测 0=站睡 1=躺棺 2=立棺）
    # 指令排序下，前一拍（wake 命令的收场倒放）结束本拍才开始，统一轮询等待
    mcp_call("sleep", {"dur_ms": 1500, "style": "coffin"})
    st = wait_state(asleep_fx(1))
    fx = (st.get("sleep_fx") or {}).get("fx")
    check("sleep style=coffin 指定棺材", st.get("pet_state") == "Sleep" and fx == 1,
          f"实际={st.get('pet_state')}/sleep_fx={st.get('sleep_fx')}")
    mcp_call("wake", {})
    wait_state(lambda s: s.get("pet_state") != "Sleep")  # 唤醒落定即可，倒放收场由下一拍轮询兜底
    mcp_call("sleep", {"dur_ms": 1200, "style": "stand"})
    st = wait_state(asleep_fx(0))
    fx = (st.get("sleep_fx") or {}).get("fx")
    check("sleep style=stand 指定站睡", st.get("pet_state") == "Sleep" and fx == 0,
          f"实际={st.get('pet_state')}/sleep_fx={st.get('sleep_fx')}")
    mcp_call("wake", {})
    wait_state(lambda s: s.get("pet_state") != "Sleep")
    # 睡眠特效三（立棺）：五板围立+前盖符箓，fx 遥测 2
    mcp_call("sleep", {"dur_ms": 1200, "style": "stand_coffin"})
    st = wait_state(asleep_fx(2))
    fx = (st.get("sleep_fx") or {}).get("fx")
    check("sleep style=stand_coffin 指定立棺", st.get("pet_state") == "Sleep" and fx == 2,
          f"实际={st.get('pet_state')}/sleep_fx={st.get('sleep_fx')}")
    mcp_call("wake", {})
    wait_state(lambda s: s.get("pet_state") != "Sleep")

    # --- [6] define / undefine（动态定制） ---
    print("[6] 动态定义动作")
    drain()
    r = mcp_call("define", {"name": "测试动作", "desc": "一致性测试",
                            "steps": [{"action": "jump", "height": 3, "dur_ms": 400},
                                      {"action": "say", "text": "自定义动作成功", "dur_ms": 800}]})
    check("define 中文动作名", r.get("ok") is True and r.get("defined") == "测试动作")
    r = mcp_call("run", {"name": "测试动作"})
    check("run 调用", r.get("ok") is True)
    r = mcp_call("list_actions", {})
    acts = {a["name"]: a["kind"] for a in r.get("actions", [])}
    check("list 里出现自定义动作", acts.get("测试动作") == "composite")
    r = mcp_call("define", {"name": "say", "steps": [{"action": "wait", "dur_ms": 10}]})
    check("不能覆盖内置原语", r.get("ok") is False)
    r = mcp_call("define", {"name": "空的", "steps": []})
    check("define 空 steps 被拒", r.get("ok") is False)
    r = mcp_call("undefine", {"name": "测试动作"})
    check("undefine ok", r.get("ok") is True)
    r = mcp_call("undefine", {"name": "say"})
    check("undefine 原语被拒", r.get("ok") is False)
    # looped 循环动作：run 后时间线永占，stop 才退（服务端循环语义）
    drain()
    r = mcp_call("define", {"name": "循环测试", "desc": "looped",
                            "steps": [{"action": "wait", "dur_ms": 100}], "looped": True})
    check("define looped ok", r.get("ok") is True)
    mcp_call("run", {"name": "循环测试"})
    time.sleep(0.4)
    st = state()
    check("looped run 后时间线持续占用", st.get("queue", 0) >= 1, f"实际={st.get('queue')}")
    mcp_call("stop", {})
    time.sleep(0.3)
    st = state()
    check("stop 退出 looped", st.get("queue") == 0, f"实际={st.get('queue')}")
    mcp_call("undefine", {"name": "循环测试"})

    # --- [7] 配置读写 ---
    print("[7] 配置读写")
    drain()
    mcp_call("config", {"key": "scale", "value": 1.25})
    r = mcp_call("config", {"key": "scale"})
    check("scale 写入生效", abs((r.get("value") or 0) - 1.25) < 1e-6, f"实际={r}")
    mcp_call("config", {"key": "scale", "value": 1.0})
    r = mcp_call("config", {"key": "不存在的键"})
    check("未知键返回 null 不报错", r.get("ok") is True and r.get("value") is None)
    # config_set 未知键必须报错（Agent 静默失败防线）+ state.last_error 可见
    r = mcp_call("config", {"key": "不存在的键", "value": 1})
    check("config_set 未知键 → ok:false", r.get("ok") is False, f"实际={r}")
    st = state()
    check("state.last_error 记录最近错误",
          "不存在的键" in (st.get("last_error") or ""), f"实际={st.get('last_error')}")
    # roam_area 读写对称性：get 返回数组，set 必须同时认数组和对象（回写恒等）
    r = mcp_call("config", {"key": "roam_area", "value": [100, 200, 900, 500]})
    check("config_set roam_area 数组形式", r.get("ok") is True)
    r = mcp_call("config", {"key": "roam_area"})
    check("roam_area 数组写入生效", r.get("value") == [100, 200, 900, 500], f"实际={r.get('value')}")
    mcp_call("config", {"key": "roam_area", "value": {"x": 100, "y": 200, "w": 900, "h": 500}})
    r = mcp_call("config", {"key": "roam_area"})
    check("roam_area 对象形式等价", r.get("value") == [100, 200, 900, 500], f"实际={r.get('value')}")
    r = mcp_call("config", {"key": "roam_area", "value": None})
    check("roam_area null=恢复全屏", r.get("ok") is True)
    # roam_area 效果验证：设小范围后 walk_to 超远目标应被钳进范围
    # （接线曾断过——往返通过≠生效，必须验效果）
    mcp_call("config", {"key": "roam_area", "value": [0, 0, 300, 800]})
    mcp_call("walk_to", {"x": 1500.0, "y": 0.0})
    st = wait_state(lambda s: s.get("queue", 1) == 0 and s.get("pet_state") != "Walk", timeout=30.0)
    px = (st.get("pos") or [999, 999])[0]
    check("walk_to 被钳进 roam_area (50<x≤301)", 50.0 < px <= 301.0, f"实际 x={px}")
    mcp_call("config", {"key": "roam_area", "value": None})
    mcp_call("walk_to", {"x": 0.0, "y": 0.0})
    wait_state(lambda s: s.get("queue", 1) == 0 and s.get("pet_state") != "Walk", timeout=30.0)
    # 多显示器遥测：monitors 数组 + mon 归属下标 + 跨屏 walk_to 落点落在某屏内
    # （单屏机即 clamp ≡ eff_bounds 回归；多屏机验证钳制目标屏与遥测一致）
    st = state()
    mons = st.get("monitors") or []
    check("state.monitors 数组且每项 4 数", isinstance(mons, list) and len(mons) >= 1
          and all(isinstance(m, list) and len(m) == 4
                  and all(isinstance(v, (int, float)) for v in m) for m in mons),
          f"实际={mons}")
    mon = st.get("mon")
    check("state.mon 归属下标合法", isinstance(mon, int) and 0 <= mon < len(mons),
          f"实际={mon} monitors={len(mons)}")
    mcp_call("walk_to", {"x": 99999.0, "y": 0.0})
    st = wait_state(lambda s: s.get("queue", 1) == 0 and s.get("pet_state") != "Walk", timeout=90.0)
    pos = st.get("pos") or [99999.0, 99999.0]
    mon = st.get("mon")
    in_mon = isinstance(mon, int) and 0 <= mon < len(mons) \
        and mons[mon][0] <= pos[0] <= mons[mon][0] + mons[mon][2] \
        and mons[mon][1] <= pos[1] <= mons[mon][1] + mons[mon][3]
    check("walk_to 超远目标落在 monitors[mon] 屏内", in_mon, f"pos={pos} mon={mon}")
    mcp_call("walk_to", {"x": 0.0, "y": 0.0})
    wait_state(lambda s: s.get("queue", 1) == 0 and s.get("pet_state") != "Walk", timeout=90.0)
    # sound 音效开关：类型守卫 + roundtrip（测完恢复原值；新进程默认 false）
    r0 = mcp_call("config", {"key": "sound"})
    orig = r0.get("value")
    check("sound 读取为布尔", r0.get("ok") is True and isinstance(orig, bool), f"实际={r0}")
    r = mcp_call("config", {"key": "sound", "value": (not orig)})
    check("config_set sound", r.get("ok") is True)
    r = mcp_call("config", {"key": "sound"})
    check("sound 写入生效", r.get("value") is (not orig), f"实际={r}")
    mcp_call("config", {"key": "sound", "value": orig})

    # click_through 全局穿透：roundtrip（B3 起热键闸退役，恒可开；新进程默认 false）
    r = mcp_call("config", {"key": "click_through", "value": True})
    check("config_set click_through", r.get("ok") is True)
    r = mcp_call("config", {"key": "click_through"})
    check("click_through 开启生效（无热键闸）", r.get("value") is True, f"实际={r}")
    mcp_call("config", {"key": "click_through", "value": False})
    r = mcp_call("config", {"key": "click_through"})
    check("click_through 关闭生效", r.get("value") is False, f"实际={r}")
    # always_on_top 总在最前：roundtrip（新进程默认 true=历史置顶行为）
    r0 = mcp_call("config", {"key": "always_on_top"})
    check("always_on_top 读取为布尔", r0.get("ok") is True and isinstance(r0.get("value"), bool),
          f"实际={r0}")
    r = mcp_call("config", {"key": "always_on_top", "value": False})
    check("config_set always_on_top", r.get("ok") is True)
    r = mcp_call("config", {"key": "always_on_top"})
    check("always_on_top 写入生效", r.get("value") is False, f"实际={r}")
    mcp_call("config", {"key": "always_on_top", "value": True})

    # --- [8] 错误路径（MCP 校验层） ---
    print("[8] 错误路径")
    r = mcp_call("不存在的工具", {})
    check("未知工具 → ok:false", r.get("ok") is False, f"实际={r}")
    r = mcp_call("say", {})  # 缺 text → 校验层 -32602
    check("缺必填参数 → ok:false", r.get("ok") is False and "text" in (r.get("err") or ""),
          f"实际={r}")
    r = mcp_call("set_color", {"part": "shirt", "hex": "red"})
    check("hex 非 #RRGGBB → ok:false", r.get("ok") is False and "RRGGBB" in (r.get("err") or ""),
          f"实际={r}")
    r = mcp_call("move_by", {"dx": "左", "dy": 0})
    check("参数类型不对 → ok:false", r.get("ok") is False, f"实际={r}")

    # --- [9] 自主模式（LLM 放养/召回） ---
    print("[9] 自主模式")
    drain()
    r = mcp_call("auto_start", {})
    check("auto_start ok", r.get("ok") is True and r.get("autonomy") is True)
    st = state()
    check("state 汇报 autonomy=true", st.get("autonomy") is True)
    # 5 秒窗口内轮询：任一时刻观察到散步（pet_state=Walk，时间线即时完成）
    # 或带时长的行为（队列占用）即算自主在工作。
    # 不能单点采样：短行为（蹦跶 600ms）结束后有 0.6~2.5s 行为间隙，
    # 采样落进间隙会误报 Idle/queue=0（实测 ~10% 抖动）
    saw_busy = False
    detail = "未采样"
    for _ in range(20):
        st = state()
        if st.get("pet_state") == "Walk" or st.get("queue", 0) > 0:
            saw_busy = True
            break
        detail = f"实际={st.get('pet_state')}/queue={st.get('queue')}"
        time.sleep(0.25)
    check("自主期间自己在找事做", saw_busy, detail)
    # LLM 排队动作 → 自主让路
    mcp_call("wait", {"dur_ms": 700})
    time.sleep(0.2)
    st = state()
    check("LLM 插队动作进入时间线", st.get("queue", 0) >= 1, f"实际={st.get('queue')}")
    # stop = 彻底停止：清时间线 + 关自主（否则停了下一拍又自己动）
    r = mcp_call("stop", {})
    check("stop ok", r.get("ok") is True)
    st = state()
    check("stop 顺带关闭自主模式", st.get("autonomy") is False and st.get("queue") == 0,
          f"实际=autonomy={st.get('autonomy')}/queue={st.get('queue')}")
    # 再开再召回：召回后立即安静
    mcp_call("auto_start", {})
    time.sleep(1.5)
    r = mcp_call("auto_stop", {})
    check("auto_stop ok", r.get("ok") is True and r.get("autonomy") is False)
    st = state()
    check("召回即停（时间线清空）", st.get("queue") == 0 and st.get("autonomy") is False)
    time.sleep(2.5)
    st = state()
    check("召回后 2.5s 无新自主行为", st.get("queue") == 0, f"实际={st.get('queue')}")

    # --- [10] MCP 面：健康检查 + 工具齐全性 ---
    print("[10] MCP 面")
    with urllib.request.urlopen(f"http://{HOST}:{MCP_PORT}/", timeout=5) as resp:
        health = json.loads(resp.read())
    check("健康检查 mcp:true", health.get("mcp") is True)
    init = mcp("initialize", {"protocolVersion": "2025-06-18"})
    check("initialize 握手", "serverInfo" in init.get("result", {}))
    tools = {t["name"] for t in mcp("tools/list")["result"]["tools"]}
    expect = {"say", "jump", "pose", "look", "walk_to", "emote", "move_by",
              "set_color", "config", "state", "list_actions", "run",
              "auto_start", "auto_stop", "stop",
              "sleep", "wake", "idle", "wait", "reset",
              "set_joint", "define", "undefine"}
    missing = expect - tools
    check(f"工具齐全（{len(expect)} 个必备）", not missing, f"缺: {missing}")
    check("console 已随 B3 退役不导出", "console" not in tools)
    check("quit 有意不导出", "quit" not in tools)

    # --- 恢复 ---
    mcp_call("idle", {})
    mcp_call("config", {"key": "auto_roam", "value": False})  # 保持 AI 遥控模式
    mcp_call("config", {"key": "autonomy", "value": False})

    print(f"\n== 结果：PASS {PASS} / FAIL {FAIL} ==")
    sys.exit(1 if FAIL else 0)


if __name__ == "__main__":
    main()

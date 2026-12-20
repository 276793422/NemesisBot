#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""桌宠动作引擎协议一致性测试（对接自检用）。

用法：
  1. 先启动桌宠：cargo run --release （或直接跑 desktop-pet.exe）
  2. python tools/conformance_test.py

自动读取 %TEMP%\\desktop-pet.port 获取端口；覆盖全部原语/元命令/错误路径/并发。
注意：本脚本结束时会把 config 恢复默认，不会退出桌宠。
"""
import json
import os
import socket
import sys
import time

HOST = "127.0.0.1"
PASS = 0
FAIL = 0


def read_port():
    path = os.path.join(os.environ.get("TEMP", os.environ.get("TMP", ".")), "desktop-pet.port")
    with open(path) as f:
        return int(f.read().strip())


class Client:
    """一个 TCP 客户端 = 一条独立连接。"""

    def __init__(self):
        self.sock = socket.create_connection((HOST, PORT), timeout=3)
        self.sock.settimeout(3)
        self.buf = b""

    def send_raw(self, line: str):
        self.sock.sendall(line.encode("utf-8") + b"\n")

    def recv_line(self, timeout=3.0):
        self.sock.settimeout(timeout)
        while b"\n" not in self.buf:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise ConnectionError("连接已断开")
            self.buf += chunk
        line, self.buf = self.buf.split(b"\n", 1)
        return json.loads(line.decode("utf-8"))

    def req(self, obj) -> dict:
        line = obj if isinstance(obj, str) else json.dumps(obj, ensure_ascii=False)
        self.send_raw(line)
        while True:
            r = self.recv_line()
            if "event" not in r:   # 跳过桌宠主动推送的事件行
                return r

    def close(self):
        try:
            self.sock.close()
        except OSError:
            pass


def drain(c, timeout=10.0):
    """等时间线排空（queue==0），返回最新 state"""
    t0 = time.time()
    st = {}
    while time.time() - t0 < timeout:
        st = c.req({"action": "state"}).get("state", {})
        if st.get("queue", 1) == 0:
            time.sleep(0.15)
            return c.req({"action": "state"}).get("state", {})
        time.sleep(0.15)
    return st


def wait_state(c, pred, timeout=12.0, gap=0.15):
    """轮询 state 直到 pred 成立或超时。

    指令排序语义（v0.3.12 起）：一拍指令要等前一拍彻底收场（睡眠含自动
    唤醒+退场倒放）才开始，固定 sleep 会读早——凡是断言"某动作已开始/
    已切换"的地方都用本函数等它真的发生。"""
    deadline = time.time() + timeout
    st = {}
    while time.time() < deadline:
        st = c.req({"action": "state"}).get("state", {})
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
    global PORT
    PORT = read_port()
    print(f"== 桌宠协议一致性测试  {HOST}:{PORT} ==")
    c = Client()
    # 对接接管模式：关闭自主行为，行为完全由命令驱动（保证测试确定性）
    # 皮肤钉回 0 史蒂夫（上游验收可能把 scheme 停在 11 僵尸——僵尸缺省
    # dance=jiangshi 会让"缺省 disco"断言假失败）
    c.req({"action": "stop"})
    c.req({"action": "config_set", "key": "scheme", "value": 0})
    c.req({"action": "config_set", "key": "auto_roam", "value": False})
    time.sleep(0.3)
    # --- 握手语义：Agent 不发 hello，直接可用 ---
    print("[1] 基础命令")
    r = c.req({"action": "state"})
    check("state 返回 ok", r.get("ok") is True)
    check("state 含 status/pet_state", "status" in r.get("state", {}) and "pet_state" in r.get("state", {}))
    # 版本号：Agent 能力协商（state.version 与 config_get 同源）
    ver = r.get("state", {}).get("version")
    check("state 含 version（语义化版本）", isinstance(ver, str) and len(ver.split(".")) >= 2, f"实际={ver}")
    r = c.req({"action": "config_get", "key": "version"})
    check("config_get version 同源", r.get("ok") is True and r.get("value") == ver, f"实际={r.get('value')}")

    r = c.req({"action": "list"})
    acts = {a["name"]: a["kind"] for a in r.get("actions", [])}
    check("list 含原语 say/jump/pose/console", all(k in acts for k in ("say", "jump", "pose", "console")))
    check("list 含内置组合 wave/dance", all(k in acts for k in ("wave", "dance")))
    check("say 是 primitive", acts.get("say") == "primitive")

    # --- 时间线动作 ---
    print("[2] 时间线动作")
    r = c.req({"action": "say", "text": "协议测试 hello_interface! ✨", "dur_ms": 1500})
    check("say(含中文/emoji) ok", r.get("ok") is True)
    r = c.req({"action": "jump", "height": 4, "dur_ms": 500})
    check("jump ok", r.get("ok") is True)
    r = c.req({"action": "pose", "name": "wave", "dur_ms": 800})
    check("pose wave ok", r.get("ok") is True)
    r = c.req({"action": "look", "x": 0.5, "y": 0.3, "dur_ms": 500})
    check("look ok", r.get("ok") is True)
    r = c.req({"action": "move_by", "dx": 30, "dy": -20, "dur_ms": 400})
    check("move_by ok", r.get("ok") is True)
    r = c.req({"action": "speed", "v": 1.5})
    check("speed ok", r.get("ok") is True)
    r = c.req({"action": "speed", "v": 1.0})
    check("speed 恢复 ok", r.get("ok") is True)
    r = c.req({"action": "set_color", "part": "shirt", "hex": "#ff8800"})
    check("set_color ok", r.get("ok") is True)
    r = c.req({"action": "set_color", "part": "shirt", "hex": "#0f9e9e"})
    check("set_color 还原 ok", r.get("ok") is True)
    r = c.req({"action": "wait", "dur_ms": 50})
    check("wait ok", r.get("ok") is True)
    r = c.req({"action": "reset"})
    check("reset ok", r.get("ok") is True)
    # 姿势预设变体：全皮肤可用（sword 仅擎天有动作分支，其他皮肤协议层 ok）
    for pose_name in ("nod", "shake", "spin", "wiggle", "sword"):
        r = c.req({"action": "pose", "name": pose_name})
        check(f"pose {pose_name} ok", r.get("ok") is True, f"实际={r}")
    r = c.req({"action": "emote", "kind": "happy", "dur_ms": 500})
    check("emote happy ok", r.get("ok") is True)

    # --- set_joint 关节级覆盖（E4）：生效遥测+自动回弹+未知关节报错 ---
    drain(c)  # 排空队列，避免覆盖效果被前面时间线动作延迟
    r = c.req({"action": "set_joint", "joint": "arm_pitch_l", "deg": -86, "dur_ms": 1200})
    check("set_joint ok", r.get("ok") is True, f"实际={r}")
    time.sleep(0.3)
    st = c.req({"action": "state"}).get("state", {})
    ovr = st.get("joint_ovr") or []
    check("set_joint 生效遥测出现在 state",
          any(o[0] == "arm_pitch_l" and abs(o[1] - (-86.0)) < 0.5 and o[2] > 0 for o in ovr),
          f"joint_ovr={ovr}")
    r = c.req({"action": "set_joint", "joint": "胳膊肘", "deg": 10})
    check("set_joint 未知关节报错", r.get("ok") is False and "head_yaw" in (r.get("err") or ""),
          f"实际={r}")
    st = c.req({"action": "state"}).get("state", {})
    check("报错不产生覆盖条目", not any(o[0] == "胳膊肘" for o in (st.get("joint_ovr") or [])),
          f"joint_ovr={st.get('joint_ovr')}")
    # 回弹：dur 1.2s + 0.3s 回弹窗后覆盖清空
    st = wait_state(c, lambda s: not (s.get("joint_ovr") or []), timeout=4.0)
    check("set_joint 到期自动回弹清空", not (st.get("joint_ovr") or []),
          f"joint_ovr={st.get('joint_ovr')}")

    # --- 跳舞会话（真跳舞：成套编舞+合成鼓点，style 缺省 disco）---
    drain(c)  # 排空前面时间线动作，确保 dance 立即开跳
    r = c.req({"action": "pose", "name": "dance", "dur_ms": 4000})
    check("pose dance ok", r.get("ok") is True)
    st = wait_state(c, lambda s: (s.get("dance") or {}).get("style") == "disco"
                    and (s.get("dance") or {}).get("beat", 0) > 0)
    d = st.get("dance") or {}
    check("dance 遥测出现且 style=disco", d.get("style") == "disco", f"dance={d}")
    check("dance dur 取整到整乐句(4.0s)", abs((d.get("dur") or 0) - 4.0) < 0.3, f"dur={d.get('dur')}")
    check("dance beat 浮点拍数", isinstance(d.get("beat"), (int, float)) and d.get("beat", 0) > 0)
    # 打断用 stop（旁路立即生效）；idle 是排队原语，会等舞跳完才回待机（协议 §4.1）
    r = c.req({"action": "stop"})
    check("stop 打断 dance ok", r.get("ok") is True)
    time.sleep(2.2)  # stop→Effect::Idle→优雅退场(谢幕+归位 1.7s)后清除
    st = c.req({"action": "state"}).get("state", {})
    check("dance 退场后清除", (st.get("dance") or None) is None, f"dance={st.get('dance')}")

    # --- 睡眠与外部唤醒 ---
    print("[3] 睡眠/唤醒")
    drain(c)
    r = c.req({"action": "sleep", "dur_ms": 1200})
    time.sleep(0.4)
    st = c.req({"action": "state"}).get("state", {})
    check("sleep 后进入睡觉", st.get("pet_state") == "Sleep", f"实际={st.get('pet_state')}")
    # 睡着后顶层 say 立即生效（v0.3 起 say 不进时间线——排队会被长动作饿死）：
    # 气泡马上弹出并顺带唤醒；组合动作内的 Step::Say 仍按时间线排队
    r = c.req({"action": "say", "text": "吵醒我？", "dur_ms": 1500})
    time.sleep(0.3)
    st = c.req({"action": "state"}).get("state", {})
    check("睡梦中 say 立即弹出并唤醒", st.get("bubble") == "吵醒我？" and st.get("pet_state") != "Sleep",
          f"实际={st.get('pet_state')}/{st.get('bubble')}")
    time.sleep(1.6)
    st = c.req({"action": "state"}).get("state", {})
    check("气泡按 dur 过期", st.get("bubble") is None, f"实际={st.get('bubble')}")
    r = c.req({"action": "sleep", "dur_ms": 1000})
    wait_state(c, lambda s: s.get("pet_state") == "Sleep")
    r = c.req({"action": "wake"})
    st = wait_state(c, lambda s: s.get("pet_state") != "Sleep")
    check("wake 命令唤醒", st.get("pet_state") != "Sleep")
    # 睡眠特效三选一：style 参数直达（fx 遥测 0=站睡 1=躺棺 2=立棺）
    # 指令排序下，前一拍（wake 命令的收场倒放）结束本拍才开始，统一轮询等待
    r = c.req({"action": "sleep", "dur_ms": 1500, "style": "coffin"})
    st = wait_state(c, asleep_fx(1))
    fx = (st.get("sleep_fx") or {}).get("fx")
    check("sleep style=coffin 指定棺材", st.get("pet_state") == "Sleep" and fx == 1,
          f"实际={st.get('pet_state')}/sleep_fx={st.get('sleep_fx')}")
    r = c.req({"action": "wake"})
    wait_state(c, lambda s: s.get("pet_state") != "Sleep")  # 唤醒落定即可，倒放收场由下一拍轮询兜底
    r = c.req({"action": "sleep", "dur_ms": 1200, "style": "stand"})
    st = wait_state(c, asleep_fx(0))
    fx = (st.get("sleep_fx") or {}).get("fx")
    check("sleep style=stand 指定站睡", st.get("pet_state") == "Sleep" and fx == 0,
          f"实际={st.get('pet_state')}/sleep_fx={st.get('sleep_fx')}")
    r = c.req({"action": "wake"})
    wait_state(c, lambda s: s.get("pet_state") != "Sleep")
    # 睡眠特效三（立棺）：五板围立+前盖符箓，fx 遥测 2
    r = c.req({"action": "sleep", "dur_ms": 1200, "style": "stand_coffin"})
    st = wait_state(c, asleep_fx(2))
    fx = (st.get("sleep_fx") or {}).get("fx")
    check("sleep style=stand_coffin 指定立棺", st.get("pet_state") == "Sleep" and fx == 2,
          f"实际={st.get('pet_state')}/sleep_fx={st.get('sleep_fx')}")
    r = c.req({"action": "wake"})
    wait_state(c, lambda s: s.get("pet_state") != "Sleep")
    # --- define / undefine（动态定制） ---
    print("[4] 动态定义动作")
    drain(c)
    r = c.req({"action": "define", "name": "测试动作", "desc": "一致性测试",
               "steps": [{"action": "jump", "height": 3, "dur_ms": 400},
                         {"action": "say", "text": "自定义动作成功", "dur_ms": 800}]})
    check("define 中文动作名", r.get("ok") is True and r.get("defined") == "测试动作")
    r = c.req({"action": "测试动作"})
    check("按名调用自定义动作（自动改写为 run）", r.get("ok") is True)
    r = c.req({"action": "run", "name": "测试动作"})
    check("run 调用", r.get("ok") is True)
    r = c.req({"action": "list"})
    acts = {a["name"]: a["kind"] for a in r.get("actions", [])}
    check("list 里出现自定义动作", acts.get("测试动作") == "composite")
    r = c.req({"action": "define", "name": "say", "steps": [{"action": "wait", "dur_ms": 10}]})
    check("不能覆盖内置原语", r.get("ok") is False)
    r = c.req({"action": "define", "name": "空的", "steps": []})
    check("define 空 steps 被拒", r.get("ok") is False)
    r = c.req({"action": "undefine", "name": "测试动作"})
    check("undefine ok", r.get("ok") is True)
    r = c.req({"action": "undefine", "name": "say"})
    check("undefine 原语被拒", r.get("ok") is False)
    # looped 循环动作：run 后时间线永占，stop 才退（服务端循环语义）
    drain(c)
    r = c.req({"action": "define", "name": "循环测试", "desc": "looped",
               "steps": [{"action": "wait", "dur_ms": 100}], "looped": True})
    check("define looped ok", r.get("ok") is True)
    c.req({"action": "循环测试"})
    time.sleep(0.4)
    st = c.req({"action": "state"}).get("state", {})
    check("looped run 后时间线持续占用", st.get("queue", 0) >= 1, f"实际={st.get('queue')}")
    c.req({"action": "stop"})
    time.sleep(0.3)
    st = c.req({"action": "state"}).get("state", {})
    check("stop 退出 looped", st.get("queue") == 0, f"实际={st.get('queue')}")
    c.req({"action": "undefine", "name": "循环测试"})

    # --- 动作事件推送 ---
    # 组合动作 start/done 广播到所有连接；req() 跳过事件行，这里专门收
    print("[4.5] 动作事件推送")
    drain(c)
    c.req({"action": "define", "name": "事件动作", "steps": [{"action": "wait", "dur_ms": 300}]})
    c.req({"action": "事件动作"})   # run 响应被 req 读走，事件行留待手工收
    evs = []
    deadline = time.time() + 6.0
    while time.time() < deadline:
        got = {e.get("phase") for e in evs}
        if "start" in got and "done" in got:
            break
        try:
            r = c.recv_line(timeout=1.0)
            if r.get("event") == "action":
                evs.append(r)
        except (socket.timeout, TimeoutError):
            pass
    phases = {e.get("phase"): e.get("name") for e in evs}
    check("收到 start 事件", phases.get("start") == "事件动作", f"事件={evs}")
    check("收到 done 事件", phases.get("done") == "事件动作", f"事件={evs}")
    c.req({"action": "undefine", "name": "事件动作"})

    # --- config ---
    print("[5] 配置读写")
    drain(c)
    r = c.req({"action": "config_get", "key": "scale"})
    check("config_get scale", r.get("ok") is True and r.get("value") == r.get("value"))
    r = c.req({"action": "config_set", "key": "scale", "value": 1.25})
    check("config_set scale", r.get("ok") is True)
    r = c.req({"action": "config_get", "key": "scale"})
    check("scale 写入生效", abs((r.get("value") or 0) - 1.25) < 1e-6, f"实际={r}")
    r = c.req({"action": "config_set", "key": "scale", "value": 1.0})
    r = c.req({"action": "config_get", "key": "不存在的键"})
    check("未知键返回 null 不报错", r.get("ok") is True and r.get("value") is None)
    # config_set 未知键必须报错（Agent 静默失败防线）+ state.last_error 可见
    r = c.req({"action": "config_set", "key": "不存在的键", "value": 1})
    check("config_set 未知键 → ok:false", r.get("ok") is False, f"实际={r}")
    st = c.req({"action": "state"}).get("state", {})
    check("state.last_error 记录最近错误", "不存在的键" in (st.get("last_error") or ""), f"实际={st.get('last_error')}")
    # roam_area 读写对称性：get 返回数组，set 必须同时认数组和对象（回写恒等）
    r = c.req({"action": "config_set", "key": "roam_area", "value": [100, 200, 900, 500]})
    check("config_set roam_area 数组形式", r.get("ok") is True)
    r = c.req({"action": "config_get", "key": "roam_area"})
    check("roam_area 数组写入生效", r.get("value") == [100, 200, 900, 500], f"实际={r.get('value')}")
    r = c.req({"action": "config_set", "key": "roam_area",
               "value": {"x": 100, "y": 200, "w": 900, "h": 500}})
    r = c.req({"action": "config_get", "key": "roam_area"})
    check("roam_area 对象形式等价", r.get("value") == [100, 200, 900, 500], f"实际={r.get('value')}")
    r = c.req({"action": "config_set", "key": "roam_area", "value": None})
    check("roam_area null=恢复全屏", r.get("ok") is True)
    # roam_area 效果验证：设小范围后 walk_to 超远目标应被钳进范围
    # （接线曾断过——往返通过≠生效，必须验效果）
    c.req({"action": "config_set", "key": "roam_area", "value": [0, 0, 300, 800]})
    c.req({"action": "walk_to", "x": 1500.0, "y": 0.0})
    st = wait_state(c, lambda s: s.get("queue", 1) == 0 and s.get("pet_state") != "Walk", timeout=30.0)
    px = (st.get("pos") or [999, 999])[0]
    check("walk_to 被钳进 roam_area (50<x≤301)", 50.0 < px <= 301.0, f"实际 x={px}")
    c.req({"action": "config_set", "key": "roam_area", "value": None})
    c.req({"action": "walk_to", "x": 0.0, "y": 0.0})
    wait_state(c, lambda s: s.get("queue", 1) == 0 and s.get("pet_state") != "Walk", timeout=30.0)
    # 多显示器遥测：monitors 数组 + mon 归属下标 + 跨屏 walk_to 落点落在某屏内
    # （单屏机即 clamp ≡ eff_bounds 回归；多屏机验证钳制目标屏与遥测一致）
    st = c.req({"action": "state"}).get("state", {})
    mons = st.get("monitors") or []
    check("state.monitors 数组且每项 4 数", isinstance(mons, list) and len(mons) >= 1
          and all(isinstance(m, list) and len(m) == 4
                  and all(isinstance(v, (int, float)) for v in m) for m in mons),
          f"实际={mons}")
    mon = st.get("mon")
    check("state.mon 归属下标合法", isinstance(mon, int) and 0 <= mon < len(mons), f"实际={mon} monitors={len(mons)}")
    c.req({"action": "walk_to", "x": 99999.0, "y": 0.0})
    st = wait_state(c, lambda s: s.get("queue", 1) == 0 and s.get("pet_state") != "Walk", timeout=90.0)
    pos = st.get("pos") or [99999.0, 99999.0]
    mon = st.get("mon")
    in_mon = isinstance(mon, int) and 0 <= mon < len(mons) \
        and mons[mon][0] <= pos[0] <= mons[mon][0] + mons[mon][2] \
        and mons[mon][1] <= pos[1] <= mons[mon][1] + mons[mon][3]
    check("walk_to 超远目标落在 monitors[mon] 屏内", in_mon, f"pos={pos} mon={mon}")
    c.req({"action": "walk_to", "x": 0.0, "y": 0.0})
    wait_state(c, lambda s: s.get("queue", 1) == 0 and s.get("pet_state") != "Walk", timeout=90.0)
    # sound 音效开关：类型守卫 + roundtrip（测完恢复原值；新进程默认 false）
    r0 = c.req({"action": "config_get", "key": "sound"})
    orig = r0.get("value")
    check("sound 读取为布尔", r0.get("ok") is True and isinstance(orig, bool), f"实际={r0}")
    r = c.req({"action": "config_set", "key": "sound", "value": (not orig)})
    check("config_set sound", r.get("ok") is True)
    r = c.req({"action": "config_get", "key": "sound"})
    check("sound 写入生效", r.get("value") is (not orig), f"实际={r}")
    c.req({"action": "config_set", "key": "sound", "value": orig})

    # click_through 全局穿透：roundtrip（热键健康时才可开；新进程默认 false）
    r0 = c.req({"action": "config_get", "key": "hotkey_ok"})
    hk_ok = r0.get("value")
    check("hotkey_ok 读取为布尔", r0.get("ok") is True and isinstance(hk_ok, bool), f"实际={r0}")
    r = c.req({"action": "config_set", "key": "click_through", "value": True})
    check("config_set click_through", r.get("ok") is True)
    r = c.req({"action": "config_get", "key": "click_through"})
    check("click_through 热键健康时可开", r.get("value") is hk_ok, f"实际={r} hk_ok={hk_ok}")
    c.req({"action": "config_set", "key": "click_through", "value": False})
    # console_hotkey 热键：roundtrip（设置后生效键回读 state.hotkey）
    r0 = c.req({"action": "config_get", "key": "console_hotkey"})
    check("console_hotkey 读取为字符串", r0.get("ok") is True and isinstance(r0.get("value"), str), f"实际={r0}")
    r = c.req({"action": "config_set", "key": "console_hotkey", "value": "Ctrl+Alt+0"})
    check("config_set console_hotkey", r.get("ok") is True)
    r = c.req({"action": "config_get", "key": "console_hotkey"})
    check("console_hotkey 写入生效", r.get("value") == "Ctrl+Alt+0", f"实际={r}")
    r = c.req({"action": "config_set", "key": "console_hotkey", "value": "不是热键"})
    r = c.req({"action": "config_get", "key": "console_hotkey"})
    check("console_hotkey 非法值被拒", r.get("value") == "Ctrl+Alt+0", f"实际={r}")
    c.req({"action": "config_set", "key": "console_hotkey", "value": "Ctrl+Alt+P"})
    # always_on_top 总在最前：roundtrip（新进程默认 true=历史置顶行为）
    r0 = c.req({"action": "config_get", "key": "always_on_top"})
    check("always_on_top 读取为布尔", r0.get("ok") is True and isinstance(r0.get("value"), bool), f"实际={r0}")
    r = c.req({"action": "config_set", "key": "always_on_top", "value": False})
    check("config_set always_on_top", r.get("ok") is True)
    r = c.req({"action": "config_get", "key": "always_on_top"})
    check("always_on_top 写入生效", r.get("value") is False, f"实际={r}")
    c.req({"action": "config_set", "key": "always_on_top", "value": True})

    # --- 错误路径 ---
    print("[6] 错误路径")
    c.send_raw("{这不是JSON")
    r = c.recv_line()
    check("坏 JSON → ok:false", r.get("ok") is False)
    r = c.req({"action": "不存在的动作"})
    check("未知动作 → ok:false", r.get("ok") is False)
    r = c.req({"action": "say"})  # 缺 text → serde 报错
    check("缺必填参数 → ok:false", r.get("ok") is False)

    # --- 并发连接 ---
    print("[7] 并发连接")
    c2 = Client()
    c2.send_raw('{"action":"hello"}')   # 控制台握手：服务器回 {"ok":true}，不计入命令
    r_hello = c2.recv_line()
    check("hello 握手回 ok", r_hello.get("ok") is True, f"实际={r_hello}")
    r1 = c.req({"action": "state"})
    r2 = c2.req({"action": "state"})
    check("两个客户端同时可用", r1.get("ok") and r2.get("ok"))
    r = c2.req({"action": "console"})  # Agent 也可以召唤控制台
    check("console 命令（Agent 可调用）", r.get("ok") is True)
    c2.close()
    check("客户端断开后主连接仍可用", c.req({"action": "state"}).get("ok") is True)

    # --- 自主模式（LLM 放养/召回） ---
    print("[8] 自主模式")
    drain(c)
    r = c.req({"action": "auto_start"})
    check("auto_start ok", r.get("ok") is True and r.get("autonomy") is True)
    st = c.req({"action": "state"}).get("state", {})
    check("state 汇报 autonomy=true", st.get("autonomy") is True)
    # 5 秒窗口内轮询：任一时刻观察到散步（pet_state=Walk，时间线即时完成）
    # 或带时长的行为（队列占用）即算自主在工作。
    # 不能单点采样：短行为（蹦跶 600ms）结束后有 0.6~2.5s 行为间隙，
    # 采样落进间隙会误报 Idle/queue=0（实测 ~10% 抖动）
    saw_busy = False
    detail = "未采样"
    for _ in range(20):
        st = c.req({"action": "state"}).get("state", {})
        if st.get("pet_state") == "Walk" or st.get("queue", 0) > 0:
            saw_busy = True
            break
        detail = f"实际={st.get('pet_state')}/queue={st.get('queue')}"
        time.sleep(0.25)
    check("自主期间自己在找事做", saw_busy, detail)
    # LLM 排队动作 → 自主让路
    r = c.req({"action": "wait", "dur_ms": 700})
    time.sleep(0.2)
    st = c.req({"action": "state"}).get("state", {})
    check("LLM 插队动作进入时间线", st.get("queue", 0) >= 1, f"实际={st.get('queue')}")
    # stop = 彻底停止：清时间线 + 关自主（否则停了下一拍又自己动）
    r = c.req({"action": "stop"})
    check("stop ok", r.get("ok") is True)
    st = c.req({"action": "state"}).get("state", {})
    check("stop 顺带关闭自主模式", st.get("autonomy") is False and st.get("queue") == 0,
          f"实际=autonomy={st.get('autonomy')}/queue={st.get('queue')}")
    # 再开再召回：召回后立即安静
    c.req({"action": "auto_start"})
    time.sleep(1.5)
    r = c.req({"action": "auto_stop"})
    check("auto_stop ok", r.get("ok") is True and r.get("autonomy") is False)
    st = c.req({"action": "state"}).get("state", {})
    check("召回即停（时间线清空）", st.get("queue") == 0 and st.get("autonomy") is False)
    time.sleep(2.5)
    st = c.req({"action": "state"}).get("state", {})
    check("召回后 2.5s 无新自主行为", st.get("queue") == 0, f"实际={st.get('queue')}")

    # --- 恢复 ---
    c.req({"action": "idle"})
    c.req({"action": "config_set", "key": "auto_roam", "value": False})  # 保持 AI 遥控模式
    c.req({"action": "config_set", "key": "autonomy", "value": False})
    c.close()

    # ===== [9] MCP 通道（HTTP :8808）=====
    # 保证 TCP 全部能力都有 MCP 工具导出（quit 除外——不让 Agent 杀进程）
    print("\n[9] MCP 通道")
    try:
        import urllib.request
        import urllib.error

        MCP_PORT = 8808
        mcp_port_path = os.path.join(
            os.environ.get("TEMP", os.environ.get("TMP", ".")), "desktop-pet.mcp.port")
        if os.path.exists(mcp_port_path):
            with open(mcp_port_path) as f:
                MCP_PORT = int(f.read().strip())

        def mcp(method, params=None, id=1):
            body = json.dumps({"jsonrpc": "2.0", "id": id,
                               "method": method, "params": params or {}}).encode()
            req = urllib.request.Request(
                f"http://{HOST}:{MCP_PORT}/mcp", data=body,
                headers={"Content-Type": "application/json"})
            with urllib.request.urlopen(req, timeout=5) as resp:
                return json.loads(resp.read())

        def mcp_call(tool, args):
            r = mcp("tools/call", {"name": tool, "arguments": args})
            if "error" in r:
                return {"ok": False, "err": r["error"].get("message", "")}
            text = r["result"]["content"][0]["text"]
            return json.loads(text)

        # 健康检查 + initialize
        with urllib.request.urlopen(f"http://{HOST}:{MCP_PORT}/", timeout=5) as resp:
            health = json.loads(resp.read())
        check("健康检查 mcp:true", health.get("mcp") is True)
        init = mcp("initialize", {"protocolVersion": "2025-06-18"})
        check("initialize 握手", "serverInfo" in init.get("result", {}))

        # 工具齐全性：TCP 26 个动作中除 quit 外都必须有对应 MCP 工具
        tools = {t["name"] for t in mcp("tools/list")["result"]["tools"]}
        expect = {"say", "jump", "pose", "look", "walk_to", "emote", "move_by",
                  "set_color", "config", "state", "list_actions", "run",
                  "auto_start", "auto_stop", "stop",
                  "sleep", "wake", "idle", "wait", "reset", "console",
                  "define", "undefine"}
        missing = expect - tools
        check(f"工具齐全（{len(expect)} 个必备）", not missing, f"缺: {missing}")
        check("quit 有意不导出", "quit" not in tools)

        # 新工具真实调用（sleep→wake / define→run→undefine / wait/idle/reset/console）
        drain(c2 := Client())
        check("MCP sleep", mcp_call("sleep", {"dur_ms": 1500}).get("ok") is True)
        st = wait_state(c2, lambda s: s.get("pet_state") == "Sleep"
                        and (s.get("sleep_fx") or {}).get("fx") in (0, 1, 2))
        check("MCP sleep 缺省掷骰生效", st.get("pet_state") == "Sleep"
              and (st.get("sleep_fx") or {}).get("fx") in (0, 1, 2),
              f"实际={st.get('pet_state')}/sleep_fx={st.get('sleep_fx')}")
        # 指令排序：前一拍睡满后自动唤醒+退场倒放收场完毕，本拍才开始——轮询等它落地
        check("MCP sleep style=coffin 透传", mcp_call("sleep", {"dur_ms": 3000, "style": "coffin"}).get("ok") is True)
        st = wait_state(c2, asleep_fx(1))
        check("MCP coffin 遥测 fx=1", (st.get("sleep_fx") or {}).get("fx") == 1,
              f"实际={st.get('pet_state')}/sleep_fx={st.get('sleep_fx')}")
        check("MCP wake", mcp_call("wake", {}).get("ok") is True)
        wait_state(c2, lambda s: s.get("pet_state") != "Sleep")  # 棺材退场倒放后继续
        # 立棺透传（收场完毕此步才开始，轮询等 fx）
        check("MCP sleep style=stand_coffin 透传", mcp_call("sleep", {"dur_ms": 2000, "style": "stand_coffin"}).get("ok") is True)
        st = wait_state(c2, asleep_fx(2))
        check("MCP 立棺遥测 fx=2", (st.get("sleep_fx") or {}).get("fx") == 2,
              f"实际={st.get('pet_state')}/sleep_fx={st.get('sleep_fx')}")
        check("MCP wake(立棺)", mcp_call("wake", {}).get("ok") is True)
        wait_state(c2, lambda s: s.get("pet_state") != "Sleep")  # 立棺散板倒放+起身过渡后继续
        check("MCP wait", mcp_call("wait", {"dur_ms": 200}).get("ok") is True)
        check("MCP idle", mcp_call("idle", {}).get("ok") is True)
        check("MCP reset", mcp_call("reset", {}).get("ok") is True)
        check("MCP console", mcp_call("console", {}).get("ok") is True)
        check("MCP define", mcp_call("define", {
            "name": "mcp_test_jump",
            "steps": [{"action": "jump", "height": 4, "dur_ms": 500},
                      {"action": "wait", "dur_ms": 200}],
            "desc": "conformance 临时动作"}).get("ok") is True)
        lst = c2.req({"action": "list"})
        names = [a["name"] for a in lst.get("actions", [])]
        check("define 的动作 TCP 可见（通道等价）", "mcp_test_jump" in names)
        check("MCP run(define 的)", mcp_call("run", {"name": "mcp_test_jump"}).get("ok") is True)
        drain(c2)
        check("MCP undefine", mcp_call("undefine", {"name": "mcp_test_jump"}).get("ok") is True)
        check("MCP pose work（办公）", mcp_call("pose", {"name": "work", "dur_ms": 4000}).get("ok") is True)
        drain(c2)  # 等办公退场播完（含 engine 加的 1.8s wait_left），确保 dance 立即开跳
        # MCP 跳舞带 style 参数：robot 机械舞（遥测应显示 robot）
        check("MCP pose dance style=robot", mcp_call("pose", {"name": "dance", "dur_ms": 4800, "style": "robot"}).get("ok") is True)
        # dance 排在 work 之后（含退场 1.8s），要等 work 完全收场才开跳——轮询
        st = wait_state(c2, lambda s: (s.get("dance") or {}).get("style") == "robot")
        d = st.get("dance") or {}
        check("MCP dance 遥测 style=robot", d.get("style") == "robot", f"dance={d}")
        check("MCP stop 打断 dance", mcp_call("stop", {}).get("ok") is True)
        time.sleep(2.2)  # stop→Effect::Idle→优雅退场 1.7s 后清除
        st = c2.req({"action": "state"}).get("state", {})
        check("MCP dance 退场后清除", (st.get("dance") or None) is None, f"dance={st.get('dance')}")
        check("MCP state", mcp_call("state", {}).get("ok") is True)
        c2.close()
    except Exception as e:  # noqa: BLE001 —— MCP 通道整体不可用要显式报 FAIL
        check("MCP 通道可达", False, repr(e))

    print(f"\n== 结果：PASS {PASS} / FAIL {FAIL} ==")
    sys.exit(1 if FAIL else 0)


if __name__ == "__main__":
    PORT = 0
    main()

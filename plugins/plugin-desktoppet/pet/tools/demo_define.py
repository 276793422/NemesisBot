#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""演示：Agent 教桌宠新动作的完整链路（MCP define / run / looped / undefine）。

前提：桌宠已在运行（gateway 唤出 / nemesisbot pet 宿主 / ctypes 直载
pet_start 均可；独立 desktop-pet.exe 已随 B3 退役）。
运行：python tools/demo_define.py
你会在屏幕上看到桌宠依次：报名 → 伸展 → 跳跃 → 转圈 → 跳舞 → 总结陈词；
然后变成"招财猫"无限挥手，直到被 stop 打断。
"""
import json
import os
import time
import urllib.request

TEMP = os.environ.get("TEMP", os.environ.get("TMP", "."))
HOST = "127.0.0.1"


def read_port(name, default):
    path = os.path.join(TEMP, name)
    if os.path.exists(path):
        return int(open(path).read().strip())
    return default


MCP_PORT = read_port("desktop-pet.mcp.port", 8808)
BASE = f"http://{HOST}:{MCP_PORT}"


def mcp(method, params=None, id=1):
    """一条 JSON-RPC 请求（MCP 就是普通 HTTP POST，任何客户端都行）"""
    body = json.dumps({"jsonrpc": "2.0", "id": id,
                       "method": method, "params": params or {}}).encode()
    req = urllib.request.Request(BASE + "/mcp", data=body, method="POST",
                                 headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=5) as r:
        return json.loads(r.read())


def call(tool, args):
    """调用一个 MCP 工具，返回引擎 JSON（ok/err）"""
    r = mcp("tools/call", {"name": tool, "arguments": args})
    return json.loads(r["result"]["content"][0]["text"])


def state():
    return call("state", {}).get("state", {})


def section(title):
    print(f"\n── {title} " + "─" * max(0, 46 - len(title)))


# ============ 1. 内省：先看桌宠现在都会什么 ============
section("1. list_actions：桌宠现在会的动作")
acts = call("list_actions", {}).get("actions", [])
prims = [a["name"] for a in acts if a["kind"] == "primitive"]
comps = [a["name"] for a in acts if a["kind"] == "composite"]
print(f"  原语（积木，不可删）: {', '.join(prims)}")
print(f"  组合动作（可编排/可删）: {', '.join(comps)}")

# ============ 2. 读懂内置动作 ============
section("2. 内置 wave 的步骤表（Agent 可以学习/模仿）")
wave = next(a for a in acts if a["name"] == "wave")
print(f"  wave = {json.dumps(wave['steps'], ensure_ascii=False)}")

# ============ 3. 教新动作：广播体操 ============
section("3. define：教一个『广播体操』")
r = call("define", {
    "name": "广播体操",
    "desc": "伸展-跳跃-转圈-跳舞 一套晨间运动",
    "steps": [
        {"action": "say",  "text": "广播体操现在开始！", "dur_ms": 1400},
        {"action": "look", "x": 0, "y": 0.8, "dur_ms": 900},    # 抬头望天=伸展
        {"action": "jump", "height": 6, "dur_ms": 600},          # 跳跃运动
        {"action": "pose", "name": "spin",  "dur_ms": 1200},     # 转体运动
        {"action": "pose", "name": "dance", "dur_ms": 2200},     # 全身运动
        {"action": "say",  "text": "运动完毕，神清气爽~", "dur_ms": 1800},
    ],
})
print(f"  define → {r}")
print("  （步骤就是原语 JSON 序列——和内置动作完全同构）")

# ============ 4. 调用并观察时间线推进 ============
section("4. run：看它按步骤表演（盯着屏幕！）")
print(f"  run → {call('run', {'name': '广播体操'})}")
seen = []
for _ in range(40):                       # 最多 20s，状态变化才打印
    st = state()
    cur = f"{st.get('current') or ''}/{st.get('pet_state')}"
    if not seen or cur != seen[-1]:
        seen.append(cur)
        print(f"  current={st.get('current')!r:20} pet_state={st.get('pet_state'):6} queue={st.get('queue')}")
    if st.get("current") is None and st.get("queue", 0) == 0 and len(seen) > 1:
        break
    time.sleep(0.5)

# ============ 5. 循环动作：招财猫 ============
section("5. looped：教一只『招财猫』（无限挥手）")
r = call("define", {
    "name": "招财猫",
    "desc": "无限循环招手，直到被叫停",
    "looped": True,
    "steps": [
        {"action": "pose", "name": "wave", "dur_ms": 1600},
        {"action": "say",  "text": "招财进宝~", "dur_ms": 1200},
    ],
})
print(f"  define(looped=true) → {r}")
print(f"  run → {call('run', {'name': '招财猫'})}")
for i in range(4):                        # 观察 2 轮：current 一直是它 = 在循环
    time.sleep(1.4)
    st = state()
    print(f"  {(i+1)*1.4:.1f}s 后: current={st.get('current')!r}  ← 还在循环" )
print(f"  stop → {call('stop', {})}（立即打断循环动作）")
time.sleep(0.5)
print(f"  打断后: current={state().get('current')!r}")

# ============ 6. 清理 ============
section("6. undefine：不要的动作删掉")
print(f"  undefine 广播体操 → {call('undefine', {'name': '广播体操'})}")
print(f"  undefine 招财猫   → {call('undefine', {'name': '招财猫'})}")
comps2 = [a["name"] for a in call("list_actions", {}).get("actions", [])
          if a["kind"] == "composite"]
print(f"  剩余组合动作: {comps2}")
print("\n== 演示结束 ==")

# -*- coding: utf-8 -*-
"""多显示器跨屏行走真机验证（多屏支持升级）：
断言三段：
  ① state.monitors < 2 → 打印"单屏环境跳过"退出 0（仅验证遥测字段存在）；
  ② walk_to 非当前屏 → 桌宠走过去：state.mon 变为目标屏下标且 pos 进入该屏
     矩形（内缩 8px 容差）；
  ③ walk_to 回原屏 → mon 复原、pos 回原屏矩形。
尾部打印手工拔屏验收步骤（插拔瞬断时测试脚本自身可能失联，交人工观察）。
"""
import socket, json, time, os, sys

port = int(open(os.path.expandvars(r'%TEMP%\desktop-pet.port')).read().strip())
s = socket.create_connection(('127.0.0.1', port), timeout=3)
f = s.makefile('rwb')

def cmd(**kw):
    f.write((json.dumps(kw) + '\n').encode('utf-8')); f.flush()
    while True:
        r = json.loads(f.readline())
        if 'event' not in r:
            return r

def state():
    return cmd(action='state').get('state', {})

def wait(pred, timeout=120.0, gap=0.15):
    t0 = time.time()
    st = {}
    while time.time() - t0 < timeout:
        st = state()
        if pred(st):
            return st
        time.sleep(gap)
    return st

ok = True
def check(name, cond, detail=""):
    global ok
    print(('  [PASS] ' if cond else '  [FAIL] ') + name + (('  ' + detail) if (detail and not cond) else ''))
    ok = ok and cond

cmd(action='auto_stop')
cmd(action='config_set', key='roam_area', value=None)
st = state()
mons = st.get('monitors') or []
if len(mons) < 2:
    print('单屏环境（monitors=%d 块）——跨屏段跳过，仅验证遥测字段存在' % len(mons))
    check('state.monitors 遥测存在', isinstance(mons, list) and len(mons) >= 1, f"monitors={mons}")
    print('\n== 结果：', 'PASS' if ok else 'FAIL', '==')
    sys.exit(0 if ok else 1)

check('多屏环境（%d 块屏）' % len(mons), True)

def in_rect(p, m, pad=8.0):
    return (m[0] + pad <= p[0] <= m[0] + m[2] - pad) and (m[1] + pad <= p[1] <= m[1] + m[3] - pad)

def screen_bottom_center(m):
    return (m[0] + m[2] * 0.5, m[1] + m[3] - 120.0)

orig_mon = st.get('mon')
check('state.mon 归属下标合法', isinstance(orig_mon, int) and 0 <= orig_mon < len(mons), f"mon={orig_mon}")
tgt_i = (orig_mon + 1) % len(mons)
tgt, back = mons[tgt_i], mons[orig_mon]
tx, ty = screen_bottom_center(tgt)
print(f'跨屏：屏{orig_mon} {back[:2]} → 屏{tgt_i} {tgt[:2]}，目标=({tx:.0f},{ty:.0f})')

# ② walk 到另一块屏（跨屏距离可达数千逻辑 px @230px/s，timeout 放宽）
cmd(action='walk_to', x=tx, y=ty)
st = wait(lambda s: s.get('mon') == tgt_i and in_rect(s.get('pos') or [1e9, 1e9], tgt))
check('walk_to 跨屏到达（mon=%d 且 pos 进屏）' % tgt_i,
      st.get('mon') == tgt_i and in_rect(st.get('pos') or [1e9, 1e9], tgt),
      f"mon={st.get('mon')} pos={st.get('pos')}")

# ③ 走回原屏
bx, by = screen_bottom_center(back)
cmd(action='walk_to', x=bx, y=by)
st = wait(lambda s: s.get('mon') == orig_mon and in_rect(s.get('pos') or [1e9, 1e9], back))
check('walk_to 回原屏（mon 复原）',
      st.get('mon') == orig_mon and in_rect(st.get('pos') or [1e9, 1e9], back),
      f"mon={st.get('mon')} pos={st.get('pos')}")

print('''
== 手工拔屏验收（自动化不安全——拔屏瞬断测试脚本可能失联，人工观察） ==
  1. 拔掉副屏（或 Win+P 仅电脑屏幕）→ 桌宠应在 ~1.5s 内出现在存活屏上（不消失/不卡死）
  2. 插回副屏 → walk_to 副屏 或 auto_roam=true 看自动漫游 → 应能再走过去
  3. mixed-DPI（两屏缩放不同）跨屏：全程无瞬移、无来回甩跳
''')
print('== 结果：', 'PASS' if ok else 'FAIL', '==')
sys.exit(0 if ok else 1)

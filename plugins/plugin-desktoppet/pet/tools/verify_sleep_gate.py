# -*- coding: utf-8 -*-
"""唤醒收场门控真机验证（v0.3.12 指令排序）：
scheme=11 僵尸 → sleep 6000 style=coffin → 立即排队 walk_to。
断言三阶段：
  ① 睡姿期间（Sleep 态）pos 恒定；
  ② 睡满自动唤醒后的收场倒放期（pet_state!=Sleep 且 phase>0）pos 恒定
     ——僵尸还在棺材里/棺材滑出中，队列里的 walk 不得开跑；
  ③ phase 归零（收场完毕）后 walk_to 才开始执行（pos 变化并到达目标）。
"""
import socket, json, time, os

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

def wait(pred, timeout=20.0, gap=0.12):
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
cmd(action='config_set', key='scheme', value=11)
cmd(action='config_set', key='scale', value=1.0)
cmd(action='reset')
time.sleep(1.0)

# ① 发睡 + 立即排队走（walk 必须等睡满+唤醒+收场全走完才执行）
cmd(action='sleep', dur_ms=6000, style='coffin')
cmd(action='walk_to', x=260.0, y=0.0)
st = wait(lambda s: s.get('pet_state') == 'Sleep' and (s.get('sleep_fx') or {}).get('fx') == 1, timeout=15)
check('入睡且指定棺材(fx=1)', st.get('pet_state') == 'Sleep' and (st.get('sleep_fx') or {}).get('fx') == 1,
      f"state={st.get('pet_state')}/fx={st.get('sleep_fx')}")
p0 = st.get('pos')

def sample(dur):
    pts = []
    t0 = time.time()
    while time.time() - t0 < dur:
        st = state()
        pts.append((st.get('pet_state'), st.get('pos'), (st.get('sleep_fx') or {}).get('phase')))
        time.sleep(0.1)
    return pts

def pos_const(pts):
    ps = [p[1] for p in pts if p[1] is not None]
    return len(ps) >= 5 and max(abs(p[0] - ps[0][0]) + abs(p[1] - ps[0][1]) for p in ps) < 0.5

sleep_pts = sample(2.5)
check('睡姿期间 pos 恒定', pos_const(sleep_pts), f'p0={p0} 样本={sleep_pts[:5]}')

# ② 睡满自动唤醒（不发 wake）→ 收场倒放期：非 Sleep 且 phase>0，pos 恒定
st = wait(lambda s: s.get('pet_state') != 'Sleep' and (s.get('sleep_fx') or {}).get('phase', 0) > 0, timeout=25)
tail_seen = st.get('pet_state') != 'Sleep' and (st.get('sleep_fx') or {}).get('phase', 0) > 0
check('睡满自动唤醒进入收场倒放', tail_seen, f"state={st.get('pet_state')}/fx={st.get('sleep_fx')}")
tail_pts = sample(1.2)
tail_active = [p for p in tail_pts if p[2] and p[2] > 0]
check('收场倒放期 pos 恒定（僵尸还在棺材里）', len(tail_active) >= 3 and pos_const(tail_active),
      f'倒放中样本={len(tail_active)} {tail_pts[:5]}')

# ③ phase 归零后 walk 才开跑：pos 离开原位并到达目标
st = wait(lambda s: not (s.get('sleep_fx') or {}).get('phase', 0) and s.get('pet_state') != 'Sleep', timeout=25)
moved = wait(lambda s: s.get('pos') != p0, timeout=25)
check('收场完毕后 walk_to 才开跑（pos 变化）', moved.get('pos') != p0, f"p0={p0} now={moved.get('pos')}")
st = wait(lambda s: s.get('queue', 1) == 0 and abs((s.get('pos') or [999, 999])[0] - 260.0) < 5.0, timeout=35)
check('walk_to 到达目标 x≈260', abs((st.get('pos') or [999, 999])[0] - 260.0) < 5.0, f"pos={st.get('pos')}")

# 恢复
cmd(action='walk_to', x=0.0, y=0.0)
time.sleep(1.0)
cmd(action='config_set', key='scheme', value=0)
cmd(action='reset')
print('\n== 结果：', 'PASS' if ok else 'FAIL', '==')

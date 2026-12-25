# -*- coding: utf-8 -*-
"""持久化真机验证（v0.3.x 持久化批次）：
① 设 scale=1.3 / scheme=7（霓霓）/ define 组合动作 → 等落盘 → 杀进程
② 重启后断言：config.json 值恢复 + define 的动作可 run
③ 清理：恢复默认（scale=1.0 / scheme=0 / undefine），避免残留影响后续测试
"""
import subprocess, time, json, os, socket, sys

APPDATA = os.path.join(os.environ['APPDATA'], 'desktop-pet')
CFG = os.path.join(APPDATA, 'config.json')
ACT = os.path.join(APPDATA, 'actions.json')

def port_file():
    return os.path.join(os.environ['TEMP'], 'desktop-pet.port')

def conn():
    port = int(open(port_file()).read().strip())
    s = socket.create_connection(('127.0.0.1', port), timeout=3)
    f = s.makefile('rwb')
    def cmd(**kw):
        f.write((json.dumps(kw) + '\n').encode('utf-8')); f.flush()
        while True:
            r = json.loads(f.readline())
            if 'event' not in r:
                return r
    return cmd

def kill_pet():
    subprocess.run(['taskkill', '/IM', 'desktop-pet.exe', '/F'],
                   capture_output=True)
    time.sleep(1.5)

def start_pet():
    subprocess.Popen(['cmd', '/c', 'start', '', 'desktop-pet.exe'],
                     cwd=r'C:\AI\DesktopPet3\bin',
                     creationflags=subprocess.CREATE_NEW_CONSOLE)
    for _ in range(40):
        time.sleep(0.5)
        if os.path.exists(port_file()):
            try:
                return conn()
            except OSError:
                pass
    raise RuntimeError('桌宠未启动')

ok = True
def check(name, cond, detail=''):
    global ok
    print(('  [PASS] ' if cond else '  [FAIL] ') + name + (('  ' + detail) if detail and not cond else ''))
    ok = ok and cond

# ---- ① 写入并等待落盘 ----
c = start_pet()
c(action='config_set', key='scale', value=1.3)
c(action='config_set', key='sound', value=True)
c(action='config_set', key='scheme', value=7)
c(action='define', name='持久化测试动作',
  steps=[{'action': 'say', 'text': '我回来了'}, {'action': 'jump'}])
time.sleep(2.0)  # 帧轮询写盘
check('config.json 已生成', os.path.exists(CFG))
check('actions.json 已生成', os.path.exists(ACT))
cfg = json.load(open(CFG, encoding='utf-8'))
check('config 内容正确', cfg.get('scale') == 1.3 and cfg.get('scheme') == 7 and cfg.get('sound') is True,
      f"实际={cfg.get('scale')},{cfg.get('scheme')},{cfg.get('sound')}")
acts = json.load(open(ACT, encoding='utf-8'))
names = [d.get('name') for d in acts.get('defines', [])]
check('define 已落盘', '持久化测试动作' in names, f'实际={names}')

# ---- ② 杀进程重启，验证恢复 ----
kill_pet()
c = start_pet()
r = c(action='config_get', key='scale')
check('重启后 scale 恢复 1.3', abs((r.get('value') or 0) - 1.3) < 1e-3, f'实际={r.get("value")}')
r = c(action='config_get', key='scheme')
check('重启后 scheme 恢复 7', r.get('value') == 7, f'实际={r.get("value")}')
r = c(action='config_get', key='sound')
check('重启后 sound 恢复 true', r.get('value') is True, f'实际={r.get("value")}')
r = c(action='list')
lst = json.dumps(r, ensure_ascii=False)
check('重启后 define 的动作还在', '持久化测试动作' in lst, lst[:200])
r = c(action='config_set', key='scheme', value=7)
time.sleep(0.5)
r = c(action='state').get('state', {})
check('皮肤切换仍正常（scheme=7 生效）', r.get('scheme') == 7, f'实际={r.get("scheme")}')

# ---- ③ 清理恢复默认 ----
c(action='config_set', key='scale', value=1.0)
c(action='config_set', key='sound', value=False)
c(action='config_set', key='scheme', value=0)
c(action='undefine', name='持久化测试动作')
time.sleep(2.0)
cfg = json.load(open(CFG, encoding='utf-8'))
check('清理后 config 回默认', cfg.get('scale') == 1.0 and cfg.get('scheme') == 0,
      f"实际={cfg.get('scale')},{cfg.get('scheme')}")
acts = json.load(open(ACT, encoding='utf-8'))
check('清理后 actions 已空', acts.get('defines') == [], f"实际={acts.get('defines')}")

print('\n== 结果：', 'PASS' if ok else 'FAIL', '==')
sys.exit(0 if ok else 1)

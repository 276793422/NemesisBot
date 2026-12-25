# -*- coding: utf-8 -*-
"""精确点击命中真机验证（v0.3.11 hit_box）：
点人物本体 → 抓起（pet_state=Drag）；点人物两侧空白 → 穿透零响应（保持 Idle）。
模拟真实鼠标（SetCursorPos + mouse_event），测完恢复光标与状态。"""
import ctypes, ctypes.wintypes as wt, socket, json, time, os

user32 = ctypes.windll.user32

def find_pet():
    res = []
    @ctypes.WINFUNCTYPE(ctypes.c_bool, wt.HWND, wt.LPARAM)
    def cb(h, l):
        n = user32.GetWindowTextLengthW(h)
        if n:
            buf = ctypes.create_unicode_buffer(n + 1)
            user32.GetWindowTextW(h, buf, n + 1)
            if buf.value == '方块桌宠':
                res.append(h)
        return True
    user32.EnumWindows(cb, 0)
    return res[0] if res else None

class Pet:
    def __init__(self, port):
        self.s = socket.create_connection(('127.0.0.1', port), timeout=3)
        self.f = self.s.makefile('rwb')
    def cmd(self, **kw):
        self.f.write((json.dumps(kw) + '\n').encode('utf-8')); self.f.flush()
        while True:
            line = self.f.readline()
            if not line:
                raise RuntimeError('closed')
            r = json.loads(line)
            if 'event' in r:
                continue
            return r
    def state(self):
        r = self.cmd(action='state')
        return r.get('state', r)

def click(x, y):
    """按下并保持（返回按住中的状态），由调用方读 state 后再 click_up"""
    user32.SetCursorPos(int(x), int(y))
    time.sleep(0.4)  # 等穿透样式轮询（每帧）切换到位
    user32.mouse_event(2, 0, 0, 0, 0)   # LEFTDOWN
    time.sleep(0.4)

def click_up():
    user32.mouse_event(4, 0, 0, 0, 0)   # LEFTUP
    time.sleep(0.4)

pt = wt.POINT()
user32.GetCursorPos(ctypes.byref(pt))
orig_cursor = (pt.x, pt.y)

port = int(open(os.path.expandvars(r'%TEMP%\desktop-pet.port')).read().strip())
pet = Pet(port)
hwnd = find_pet()
assert hwnd, 'pet window not found'
rc = wt.RECT()
user32.GetWindowRect(hwnd, ctypes.byref(rc))
print('window', rc.left, rc.top, rc.right, rc.bottom)
w, h = rc.right - rc.left, rc.bottom - rc.top
cx, cy = rc.left + w // 2, rc.bottom - h // 4  # 人物躯干（窗口下 1/4 居中）
blank_l = (rc.left + int(w * 0.12), cy)        # 左侧空白（人物外、窗口内）

pet.cmd(action='auto_stop')
st = pet.state()
orig_scheme = st.get('scheme', 0)
pet.cmd(action='config_set', key='scale', value=1.0)
pet.cmd(action='config_set', key='scheme', value=0)  # steve 标准站姿
pet.cmd(action='reset')
time.sleep(1.2)

ok = True

# 1) 空白点击：必须保持 Idle（穿透，事件落桌面）
click(*blank_l)
st = pet.state()
click_up()
blank_idle = st.get('pet_state') == 'Idle'
print('blank click ->', st.get('pet_state'), 'PASS' if blank_idle else 'FAIL')
ok &= blank_idle
time.sleep(0.6)

# 2) 本体点击：按住期间应被抓起（Drag）
click(cx, cy)
st = pet.state()
body_drag = st.get('pet_state') == 'Drag'
print('body click  ->', st.get('pet_state'), 'PASS' if body_drag else 'FAIL')
click_up()
ok &= body_drag
time.sleep(0.6)

# 3) 跳跃腾空：脚下原站位点击应穿透（命中盒逐帧跟随——人物离地后脚下空白）
pet.cmd(action='jump', height=8.0, dur_ms=800)
time.sleep(0.28)                     # 顶点附近
foot_y = rc.bottom - 8               # 窗口底内侧（地面处）
user32.SetCursorPos(cx, foot_y)
time.sleep(0.15)
user32.mouse_event(2, 0, 0, 0, 0)
time.sleep(0.15)
st = pet.state()
user32.mouse_event(4, 0, 0, 0, 0)
time.sleep(0.5)
foot_pass = st.get('pet_state') != 'Drag'  # 跳跃照常（Hop）= 脚下点击没抓起人 = 穿透成功
print('jump foot   ->', st.get('pet_state'), 'PASS' if foot_pass else 'FAIL')
ok &= foot_pass

# 恢复
pet.cmd(action='config_set', key='scheme', value=orig_scheme)
pet.cmd(action='config_set', key='scale', value=st.get('scale', 1.0))
pet.cmd(action='reset')
user32.SetCursorPos(*orig_cursor)
print('\n== 结果：', 'PASS' if ok else 'FAIL', '==')

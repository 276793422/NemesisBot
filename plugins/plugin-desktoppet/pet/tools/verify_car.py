# -*- coding: utf-8 -*-
"""夜刀跑车变形验收：上车连拍/行驶轮转/到达下车/打断下车"""
import ctypes, ctypes.wintypes as wt, socket, json, time, os, sys
import numpy as np
from PIL import Image

OUT = r"C:\AI\DesktopPet2\shots"
os.makedirs(OUT, exist_ok=True)

user32 = ctypes.windll.user32
gdi32 = ctypes.windll.gdi32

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

class BMIH(ctypes.Structure):
    _fields_ = [('biSize', ctypes.c_uint32), ('biWidth', ctypes.c_int32),
                ('biHeight', ctypes.c_int32), ('biPlanes', ctypes.c_uint16),
                ('biBitCount', ctypes.c_uint16), ('biCompression', ctypes.c_uint32),
                ('biSizeImage', ctypes.c_uint32), ('biXPelsPerMeter', ctypes.c_int32),
                ('biYPelsPerMeter', ctypes.c_int32), ('biClrUsed', ctypes.c_uint32),
                ('biClrImportant', ctypes.c_uint32)]

def shot(hwnd, path):
    rc = wt.RECT()
    user32.GetClientRect(hwnd, ctypes.byref(rc))
    w, h = rc.right, rc.bottom
    hdc = user32.GetDC(hwnd)
    mem = gdi32.CreateCompatibleDC(hdc)
    bmp = gdi32.CreateCompatibleBitmap(hdc, w, h)
    gdi32.SelectObject(mem, bmp)
    user32.PrintWindow(hwnd, mem, 2)
    bmi = BMIH()
    bmi.biSize = ctypes.sizeof(BMIH); bmi.biWidth = w; bmi.biHeight = -h
    bmi.biPlanes = 1; bmi.biBitCount = 32
    buf = ctypes.create_string_buffer(w * h * 4)
    gdi32.GetDIBits(mem, bmp, 0, h, buf, ctypes.byref(bmi), 0)
    img = Image.frombuffer('RGB', (w, h), buf.raw, 'raw', 'BGRX', 0, 1)
    img.save(path)
    gdi32.DeleteObject(bmp); gdi32.DeleteDC(mem); user32.ReleaseDC(hwnd, hdc)
    return np.array(img).max()  # 0 = 全黑帧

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
    def wait_ready(self, timeout=12):
        t0 = time.time()
        while time.time() - t0 < timeout:
            st = self.state()
            if st.get('queue', 1) == 0 and st.get('pet_state') == 'Idle':
                return st
            time.sleep(0.2)
        return self.state()
    def snap(self, hwnd, tag):
        p = OUT + rf'\{tag}.png'
        mx = shot(hwnd, p)
        if mx == 0:
            time.sleep(0.12)
            shot(hwnd, p)
        print(tag, 'ok')

port = int(open(os.path.expandvars(r'%TEMP%\desktop-pet.port')).read().strip())
pet = Pet(port)
hwnd = find_pet()
assert hwnd, 'pet window not found'
print('port', port, 'hwnd', hwnd)

pet.cmd(action='auto_stop')
pet.cmd(action='config_set', key='scale', value=1.6)
pet.cmd(action='config_set', key='scheme', value=10)
pet.cmd(action='reset')
pet.wait_ready()
time.sleep(0.5)
pet.snap(hwnd, 'car_0_idle')

# 1) 上车+行驶：走到屏幕远点（向右），连拍变形过程
st = pet.state()
sx = st.get('pos', [400, 600])[0]
pet.cmd(action='walk_to', x=1500, y=700)
t0 = time.time()
for m in [0.25, 0.55, 0.85]:  # 上车动画 0.8s：跳起/车滑入/坐定
    wait = m - (time.time() - t0)
    if wait > 0:
        time.sleep(wait)
    pet.snap(hwnd, f'car_board_{m:.2f}')
# 行驶中轮转两帧对比
for m in [1.8, 2.3]:
    wait = m - (time.time() - t0)
    if wait > 0:
        time.sleep(wait)
    pet.snap(hwnd, f'car_drive_{m:.1f}')
# 等到达 + 下车动画（0.8s 反向）
pet.wait_ready()
time.sleep(0.15)
pet.snap(hwnd, 'car_exit_a')
time.sleep(0.35)
pet.snap(hwnd, 'car_exit_b')
time.sleep(1.0)
pet.snap(hwnd, 'car_1_back_human')
pet.wait_ready()

# 2) 向左走：veh_yaw 掉头验证
pet.cmd(action='walk_to', x=200, y=700)
time.sleep(1.6)
pet.snap(hwnd, 'car_turn_left')
pet.wait_ready()

# 3) 打断：行驶中 stop → 立即下车
pet.cmd(action='walk_to', x=1500, y=700)
time.sleep(2.0)
pet.cmd(action='stop')
time.sleep(0.4)
pet.snap(hwnd, 'car_interrupt_stop')
pet.wait_ready()
time.sleep(0.5)

# 4) 拎起打断：行驶中 drag 由人手模拟不了，用 sleep 打断验证（睡=下车变人形躺）
pet.cmd(action='walk_to', x=200, y=500)
time.sleep(2.0)
pet.cmd(action='sleep', dur_ms=2500)
time.sleep(0.5)
pet.snap(hwnd, 'car_interrupt_sleep')
pet.wait_ready()

# 5) 旧皮肤回归抽查
for sc, tag in [(7, 'car_reg_nini'), (9, 'car_reg_optimus')]:
    pet.cmd(action='config_set', key='scheme', value=sc)
    pet.wait_ready()
    time.sleep(0.5)
    pet.snap(hwnd, tag)

# 恢复
pet.cmd(action='config_set', key='scheme', value=10)
pet.cmd(action='reset')
print('done')

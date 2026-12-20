# -*- coding: utf-8 -*-
"""擎天 gaze 头部跟随 + 卡车侧窗玻璃 验证"""
import ctypes, ctypes.wintypes as wt, socket, json, time, os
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
    bmp = g32bmp = gdi32.CreateCompatibleBitmap(hdc, w, h)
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
    return np.array(img)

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

port = int(open(os.path.expandvars(r'%TEMP%\desktop-pet.port')).read().strip())
pet = Pet(port)
hwnd = find_pet()
assert hwnd, 'pet window not found'
print('port', port, 'hwnd', hwnd)

# 1) 擎天 + 关自主 + 归位唤醒
pet.cmd(action='config_set', key='scheme', value=9)
pet.cmd(action='config_set', key='scale', value=1.3)
pet.cmd(action='auto_stop')
pet.cmd(action='reset')
time.sleep(0.5)
pet.cmd(action='wake')
st = pet.wait_ready()
time.sleep(0.4)
print('robot ready:', st.get('pet_state'), 'scheme', st.get('scheme'))

# 2) gaze 头部跟随：中位基线 → 看右上 → 看左下，帧差应集中在头部（上部）
a0 = shot(hwnd, OUT + r'\gz_0_center.png')
pet.cmd(action='look', x=0.9, y=0.3, dur_ms=2500)
time.sleep(0.4)
a1 = shot(hwnd, OUT + r'\gz_1_rightup.png')
pet.cmd(action='look', x=-0.9, y=-0.3, dur_ms=2500)
time.sleep(0.4)
a2 = shot(hwnd, OUT + r'\gz_2_leftdown.png')
pet.cmd(action='look', x=0.0, y=0.0, dur_ms=600)

d01 = (np.abs(a0.astype(int) - a1.astype(int)).sum(axis=2) > 30)
d12 = (np.abs(a1.astype(int) - a2.astype(int)).sum(axis=2) > 30)
for name, d in [('center→rightup', d01), ('rightup→leftdown', d12)]:
    n = int(d.sum())
    if n:
        ys, xs = np.where(d)
        print(f'{name}: {n}px diff, x[{xs.min()},{xs.max()}] y[{ys.min()},{ys.max()}]')
    else:
        print(f'{name}: NO DIFF')

# 3) 卡车侧窗：睡觉变形，终帧查驾驶舱上部玻璃色区域
pet.cmd(action='sleep', dur_ms=9000)
time.sleep(2.0)
st = pet.state()
print('truck state:', st.get('pet_state'))
shot(hwnd, OUT + r'\gz_3_truck.png')

# 4) 恢复用户设置：薇拉 + 1.6 + 自主开
pet.cmd(action='wake')
pet.wait_ready()
pet.cmd(action='config_set', key='scheme', value=8)
pet.cmd(action='config_set', key='scale', value=1.6)
pet.cmd(action='auto_start')
print('done')

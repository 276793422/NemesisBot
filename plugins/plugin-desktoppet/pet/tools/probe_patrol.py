# -*- coding: utf-8 -*-
"""巡逻轨迹探针：work 期间每 0.5s 截帧，量化像素 AABB 中心 x 的时间序列"""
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

def shot_arr(hwnd):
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
        return self.cmd(action='state').get('state', {})
    def wait_ready(self, timeout=25):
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

pet.cmd(action='auto_stop')
pet.cmd(action='config_set', key='scheme', value=11)
pet.cmd(action='reset')
pet.wait_ready()
time.sleep(0.5)

st = pet.state()
w = st.get('window', [405, 620])
W = shot_arr(hwnd).shape[1]
print('img width', W)

pet.cmd(action='pose', name='work', dur_ms=21000)
t0 = time.time()
rows = []
i = 0
while time.time() - t0 < 20.5:
    t = time.time() - t0
    a = shot_arr(hwnd)
    mask = a.max(axis=2) > 24
    if mask.sum() > 50:
        xs = np.where(mask.any(axis=0))[0]
        cx = (xs[0] + xs[-1]) / 2.0
        # 像素→u：窗口宽 28.88u
        u = (cx - W / 2.0) / (W / 28.88)
        rows.append((t, cx, u))
    i += 1
    # 0.5s 节拍（减去截图开销）
    while time.time() - t0 < 0.5 * len(rows) + 0.0:
        pass
    time.sleep(max(0.0, 0.5 - (time.time() - t0 - 0.45)))

print('t(s)   cx(px)  dx(u)')
for t, cx, u in rows:
    print(f'{t:5.2f}  {cx:6.1f}  {u:+5.2f}')

# 理论对照
print('\ntheory: dx = 5*tri(u), u=(work/10+0.25).fract()')
pet.wait_ready()
pet.cmd(action='reset')
print('done')

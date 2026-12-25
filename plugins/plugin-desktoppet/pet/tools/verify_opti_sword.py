# -*- coding: utf-8 -*-
"""擎天挥剑动作连拍验证：pose sword 全程 10 帧"""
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

port = int(open(os.path.expandvars(r'%TEMP%\desktop-pet.port')).read().strip())
pet = Pet(port)
hwnd = find_pet()
assert hwnd, 'pet window not found'
print('port', port, 'hwnd', hwnd)

# 擎天 + 关自主 + 归位
pet.cmd(action='config_set', key='scheme', value=9)
pet.cmd(action='config_set', key='scale', value=1.3)
pet.cmd(action='auto_stop')
pet.cmd(action='reset')
pet.cmd(action='wake')
pet.wait_ready()
time.sleep(0.3)
print('ready:', pet.state().get('pet_state'))

# 挥剑 2.8s 连拍 14 帧（约 5 帧/s 抓全程）
pet.cmd(action='pose', name='sword', dur_ms=3600)
for i in range(19):
    m = shot(hwnd, OUT + rf'\sw_{i:02d}.png')
    if m == 0:
        os.remove(OUT + rf'\sw_{i:02d}.png')
    time.sleep(0.18)

# 恢复用户设置
pet.wait_ready()
pet.cmd(action='config_set', key='scheme', value=8)
pet.cmd(action='config_set', key='scale', value=1.6)
pet.cmd(action='auto_start')
print('done')

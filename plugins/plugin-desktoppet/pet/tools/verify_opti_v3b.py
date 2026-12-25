# -*- coding: utf-8 -*-
"""擎天 v3b 回归：half 置换修复后 机器人/卡车变形/卡车终帧/飞机变形/飞行 全链路截图"""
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
    return np.array(img).max()  # 0 = 全黑帧（窗口移动中 DWM 竞态）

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

# 1) 配置：擎天皮肤 + 关自主 + 放大 + 归位
pet.cmd(action='config_set', key='scheme', value=9)
pet.cmd(action='config_set', key='scale', value=1.3)
pet.cmd(action='auto_stop')
pet.cmd(action='reset')
time.sleep(0.5)
pet.cmd(action='wake')
time.sleep(1.6)  # 变形 0.8s + 余量
st = pet.state()
print('robot state:', st.get('pet_state'), 'scheme', st.get('scheme'))
mx = shot(hwnd, OUT + r'\v3b_robot.png')
print('robot max px', mx)

# 2) 变形成卡车：连拍 0.8s 过程 + 终帧（重点：half 修复后车厢必须扁平贴地）
pet.cmd(action='sleep', dur_ms=9000)
for i in range(8):
    m = shot(hwnd, OUT + rf'\v3b_mT_{i}.png')
    time.sleep(0.11)
time.sleep(1.5)
st = pet.state()
m = shot(hwnd, OUT + r'\v3b_truck.png')
print('truck max px', m, 'state', st.get('pet_state'))

# 3) 醒来 → 向右远走变飞机（跃起弧线+分段展开），移动中连拍滤黑帧
pet.cmd(action='wake')
st = pet.wait_ready()
p = st.get('pos', [400, 900])
print('pos', p)
pet.cmd(action='walk_to', x=p[0] + 1300, y=p[1])
kept = 0
for i in range(16):
    m = shot(hwnd, OUT + rf'\v3b_mJ_{i}.png')
    if m > 0:
        kept += 1
    else:
        os.remove(OUT + rf'\v3b_mJ_{i}.png')
    time.sleep(0.1)
print('jet morph kept', kept)
time.sleep(0.5)
for i in range(3):  # 飞行稳定帧
    m = shot(hwnd, OUT + rf'\v3b_jet_fly_{i}.png')
    if m == 0:
        os.remove(OUT + rf'\v3b_jet_fly_{i}.png')
    time.sleep(0.4)

# 4) 恢复用户设置：薇拉 + 1.6 + 自主开
pet.cmd(action='config_set', key='scheme', value=8)
pet.cmd(action='config_set', key='scale', value=1.6)
pet.cmd(action='auto_start')
pet.cmd(action='say', text='擎天 v3 变形验证完成！', dur_ms=2500)
print('done')

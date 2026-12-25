# -*- coding: utf-8 -*-
"""僵尸皮肤验收：外观/卖萌窗/僵尸跳腾空连拍/站睡歪头/wave 摇摆/篝火绕圈两圈/回归"""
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
    def wait_ready(self, timeout=20):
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
pet.cmd(action='config_set', key='scheme', value=11)
pet.cmd(action='reset')
pet.wait_ready()
time.sleep(0.5)
pet.snap(hwnd, 'jz_0_idle')

# 1) idle 卖萌窗：9s 周期中 [7.0,8.6]s，t 需 ≥7s——等窗后连拍两帧（头歪+侧倾）
pet.cmd(action='stop')
t0 = time.time()
wait = 7.4 - (time.time() - t0)
if wait > 0: time.sleep(wait)
pet.snap(hwnd, 'jz_1_moe_a')
time.sleep(0.5)
pet.snap(hwnd, 'jz_1_moe_b')
pet.wait_ready()

# 2) 僵尸跳连拍：walk_to 近距，跳周期 0.7s（0.45*?——walk_phase 9rad/s → 0.7s/跳）
#    腾空相位在 walk_phase=π 附近；连拍抓 3 帧看"双脚并拢真离地+无拉伸"
st = pet.state()
sx, sy = st.get('pos', [600, 600])
pet.cmd(action='walk_to', x=sx + 260, y=sy)
t0 = time.time()
for m in [0.12, 0.30, 0.48]:
    wait = m - (time.time() - t0)
    if wait > 0: time.sleep(wait)
    pet.snap(hwnd, f'jz_2_hop_{m:.2f}')
pet.wait_ready()

# 3) 睡觉=站立歪头 + Zzz
pet.cmd(action='sleep', dur_ms=4000)
time.sleep(1.2)
pet.snap(hwnd, 'jz_3_sleep_stand')
pet.wait_ready()
time.sleep(0.5)

# 4) wave=左右摇摆两帧（半周期反相）
pet.cmd(action='pose', name='wave', dur_ms=2400)
time.sleep(0.35)
pet.snap(hwnd, 'jz_4_wave_a')
time.sleep(0.42)  # 摆半程 4Hz→半周期 0.125s*2? 抓反相帧
pet.snap(hwnd, 'jz_4_wave_b')
pet.wait_ready()

# 5) 僵尸舞：篝火滑入 + 绕圈（两圈=两乐句≈7.2s）四象限连拍 + 归位
pet.cmd(action='pose', name='dance', dur_ms=7200, style='jiangshi')
t0 = time.time()
for m in [0.5, 1.3, 2.1, 2.9, 3.7, 4.5, 5.3, 6.1, 6.9, 7.8]:
    wait = m - (time.time() - t0)
    if wait > 0: time.sleep(wait)
    pet.snap(hwnd, f'jz_5_fire_{m:.1f}')
pet.wait_ready()
time.sleep(0.8)
pet.snap(hwnd, 'jz_5_back_home')

# 6) 旧皮肤回归抽查（跑车/装甲/洛丽塔各一帧）
for sc, tag in [(7, 'jz_reg_nini'), (9, 'jz_reg_optimus'), (10, 'jz_reg_lolita')]:
    pet.cmd(action='config_set', key='scheme', value=sc)
    pet.wait_ready()
    time.sleep(0.5)
    pet.snap(hwnd, tag)

# 恢复
pet.cmd(action='config_set', key='scheme', value=11)
pet.cmd(action='reset')
print('done')

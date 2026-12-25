# -*- coding: utf-8 -*-
"""僵尸皮肤第二轮验收：萌脸笑容/长符/缺省 dance=jiangshi 绕篝火/办公=巡逻跳+【巡逻中】"""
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
    return np.array(img).max()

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
print('port', port)

pet.cmd(action='auto_stop')
pet.cmd(action='config_set', key='scale', value=1.6)
pet.cmd(action='config_set', key='scheme', value=11)
pet.cmd(action='reset')
pet.wait_ready()
time.sleep(0.5)
pet.snap(hwnd, 'jz2_0_idle_face')  # 萌脸+长符

# 1) 缺省 dance（不带 style）→ 应自动 jiangshi 绕篝火（state.style=='jiangshi' 且有篝火）
pet.cmd(action='pose', name='dance', dur_ms=7200)
time.sleep(2.0)
st = pet.state()
print('dance telemetry:', st.get('dance'))
pet.snap(hwnd, 'jz2_1_dance_default_quadrant')
time.sleep(1.6)  # beat≈8 换圈
pet.snap(hwnd, 'jz2_2_dance_default_back')
pet.wait_ready()
time.sleep(0.8)

# 2) 办公=巡逻跳：起跳说【巡逻中】→ 向右跳 → 右端折返 → 向左跳
st0 = pet.state()
print('pre-work dance residue:', st0.get('dance'))
pet.cmd(action='pose', name='work', dur_ms=16000)
t0 = time.time()
pet.snap(hwnd, 'jz2_3_patrol_say')       # 气泡"巡逻中"在挂（work≈2.2s）
st = pet.state()
print('t=%.1f work=%s dance=%s bubble=%s' % (time.time()-t0, st.get('work'), st.get('dance'), st.get('bubble')))
time.sleep(3.0)                           # work≈5.3s 中央折返
pet.snap(hwnd, 'jz2_4_patrol_right_end')
time.sleep(2.5)                           # work≈8s 左端附近
pet.snap(hwnd, 'jz2_5_patrol_back_mid')
time.sleep(5.0)                           # work≈13.2s 向右段
pet.snap(hwnd, 'jz2_6_patrol_left_end')
st = pet.state()
print('post work=%s bubble=%s' % (st.get('work'), st.get('bubble')))
pet.wait_ready()
time.sleep(0.5)

# 3) 跳/睡/wave 快速回归（改脸后不破坏姿态）
st = pet.state()
sx, sy = st.get('pos', [600, 600])
pet.cmd(action='walk_to', x=sx + 260, y=sy)
time.sleep(0.30)
pet.snap(hwnd, 'jz2_7_hop')
pet.wait_ready()
pet.cmd(action='sleep', dur_ms=3000)
time.sleep(1.2)
pet.snap(hwnd, 'jz2_8_sleep')
pet.wait_ready()
pet.cmd(action='pose', name='wave', dur_ms=2400)
time.sleep(0.39)
pet.snap(hwnd, 'jz2_9_wave')
pet.wait_ready()

# 4) moe 卖萌窗（静止等 7.8s）
pet.cmd(action='stop')
time.sleep(7.8)
pet.snap(hwnd, 'jz2_10_moe')
pet.wait_ready()

# 5) 其他皮肤 dance 缺省仍=disco（回归）
pet.cmd(action='config_set', key='scheme', value=7)
pet.wait_ready()
time.sleep(0.4)
pet.cmd(action='pose', name='dance', dur_ms=4000)
time.sleep(1.5)
st = pet.state()
print('nini dance style (expect disco):', st.get('dance', {}).get('style') if st.get('dance') else None)
pet.snap(hwnd, 'jz2_11_nini_disco_reg')
pet.wait_ready()

# 恢复
pet.cmd(action='config_set', key='scheme', value=11)
pet.cmd(action='reset')
print('done')

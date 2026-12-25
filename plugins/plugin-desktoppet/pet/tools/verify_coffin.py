# -*- coding: utf-8 -*-
"""僵尸睡眠特效验收：躺棺入殓故事线（跳起→棺滑入→坐入→躺平→盖板滑回合棺→Zzz→唤醒倒放）+ 立棺故事线（跳起→五板围立→闭眼放下→前盖符箓→Zzz→击穿两洞→盖飞走→散板倒放）"""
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

def fx():
    st = pet.state()
    return st.get('sleep_fx'), st.get('pet_state')

# ---- 棺材故事线（CX_ALL=3.65s：跳1.05/棺滑入0.95/坐1.65/静坐2.30/躺2.95/合盖3.65）----
pet.cmd(action='stop')
pet.wait_ready()
t0 = time.time()
pet.cmd(action='sleep', dur_ms=9000, style='coffin')
for tag, dt in [('cf1_hop', 0.25), ('cf2_slidein', 0.60), ('cf3_sit', 1.35),
                ('cf4_lid_mid', 2.05), ('cf5_lid_waist', 2.32), ('cf6_half_lie', 2.65),
                ('cf7_lying_lid_slide', 3.10), ('cf8_full_lid', 3.90),
                ('cf9_zzz_in_coffin', 5.60), ('cf10_zzz_again', 7.20)]:
    wait = t0 + dt - time.time()
    if wait > 0:
        time.sleep(wait)
    pet.snap(hwnd, tag)
    print('  sleep_fx=', fx())

# ---- 唤醒倒放：睡 9s 钟到 ~9s，倒放速度 2.03/s → 静止~2.6s 后可见倒转 1.8s ----
pet.cmd(action='wake')
t1 = time.time()
for tag, dt in [('cf11_rewind_unlid', 2.9), ('cf12_rewind_unsit', 3.9),
                ('cf13_rewind_exit', 4.6)]:
    wait = t1 + dt - time.time()
    if wait > 0:
        time.sleep(wait)
    pet.snap(hwnd, tag)
    print('  sleep_fx=', fx())
pet.wait_ready()
time.sleep(1.5)
pet.snap(hwnd, 'cf14_after_idle')
print('  sleep_fx=', fx())

# ---- 指定站睡回归（style=stand 不被棺材污染）----
pet.cmd(action='sleep', dur_ms=2500, style='stand')
time.sleep(0.8)
pet.snap(hwnd, 'cf15_stand_sleep_reg')
print('  sleep_fx=', fx())
pet.wait_ready()

# ---- 立棺故事线（SC_ALL=3.4s：跳0.55/五板0.55..1.65/闭眼放下1.65..2.15/
#      盖板飞来贴符2.15..2.75/静睡；唤醒=击穿0.5(盖不动+两洞+袖穿出)
#      →盖板自行飞走0.5→散板倒放）----
pet.cmd(action='stop')
pet.wait_ready()
time.sleep(0.5)
t0 = time.time()
pet.cmd(action='sleep', dur_ms=9000, style='stand_coffin')
for tag, dt in [('sc1_hop', 0.25), ('sc2_boards', 0.90), ('sc3_boards2', 1.45),
                ('sc4_hands_down', 1.90), ('sc5_lid_fly', 2.50), ('sc6_closed', 3.00),
                ('sc7_zzz_in_stand_coffin', 5.00)]:
    wait = t0 + dt - time.time()
    if wait > 0:
        time.sleep(wait)
    pet.snap(hwnd, tag)
    print('  sleep_fx=', fx())

# ---- 唤醒：击穿段盖板静止+两洞+双手穿出 → 盖板自行飞走 → 倒放散板 ----
pet.cmd(action='wake')
t1 = time.time()
for tag, dt in [('sc8_punch_holes', 0.35), ('sc9_lid_flyaway', 0.75),
                ('sc10_disperse', 1.20)]:
    wait = t1 + dt - time.time()
    if wait > 0:
        time.sleep(wait)
    pet.snap(hwnd, tag)
    print('  sleep_fx=', fx())
pet.wait_ready()
time.sleep(1.5)
pet.snap(hwnd, 'sc11_after_idle')
print('  sleep_fx=', fx())
print('done')

# -*- coding: utf-8 -*-
"""办公动作连拍验证：pose work 全程关键帧（转身/滑入/下坐/打字/停顿/起立）"""
import ctypes, ctypes.wintypes as wt, socket, json, time, os, sys
import numpy as np
from PIL import Image

OUT = r"C:\AI\DesktopPet2\shots"
os.makedirs(OUT, exist_ok=True)
SCHEME = int(sys.argv[1]) if len(sys.argv) > 1 else 0
TAG = sys.argv[2] if len(sys.argv) > 2 else "wk"
DUR = float(sys.argv[3]) if len(sys.argv) > 3 else 16000.0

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

pet.cmd(action='auto_stop')
pet.cmd(action='config_set', key='scale', value=1.3)
pet.cmd(action='config_set', key='scheme', value=SCHEME)
pet.cmd(action='reset')
pet.wait_ready()
time.sleep(0.6)

# 办公连拍：0.4(转身) 1.0(滑入) 1.6(下坐中) 2.4(坐定打字) 8(打字) 12.9(停顿小动作) 起立段
pet.cmd(action='pose', name='work', dur_ms=DUR)
marks = [0.4, 1.0, 1.6, 2.4, 8.0, 12.9]
t0 = time.time()
for m in marks:
    wait = m - (time.time() - t0)
    if wait > 0:
        time.sleep(wait)
    p = OUT + rf'\{TAG}_{m:.1f}.png'
    mx = shot(hwnd, p)
    if mx == 0:
        os.remove(p)
        print(f'{m}s black frame, retry')
        time.sleep(0.12)
        shot(hwnd, p)
    print(f'{m}s ok')

# 起立段：等 dur+0.3 / +1.0 / +2.2
end = DUR / 1000.0
for m in [end + 0.3, end + 1.0, end + 2.2]:
    wait = m - (time.time() - t0)
    if wait > 0:
        time.sleep(wait)
    p = OUT + rf'\{TAG}_up_{(m-end):.1f}.png'
    mx = shot(hwnd, p)
    if mx == 0:
        os.remove(p)
    print(f'up {m-end:.1f}s ok')

pet.wait_ready()
st = pet.state()
print('final state:', st.get('pet_state'), 'queue', st.get('queue'))

# 恢复用户设置
pet.cmd(action='config_set', key='scheme', value=8)
pet.cmd(action='config_set', key='scale', value=1.6)
pet.cmd(action='auto_start')
print('done')

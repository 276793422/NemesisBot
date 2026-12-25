# -*- coding: utf-8 -*-
"""总在最前（always_on_top）真机验证：
config_set false → 窗口 WS_EX_TOPMOST 位消失（可被其他窗口遮挡）；
config_set true  → 位恢复（历史置顶行为）。"""
import ctypes, ctypes.wintypes, socket, json, time, os

user32 = ctypes.windll.user32

def find_pet():
    res = []
    @ctypes.WINFUNCTYPE(ctypes.c_bool, ctypes.wintypes.HWND, ctypes.wintypes.LPARAM)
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

port = int(open(os.path.expandvars(r'%TEMP%\desktop-pet.port')).read().strip())
s = socket.create_connection(('127.0.0.1', port), timeout=3)
f = s.makefile('rwb')

def cmd(**kw):
    f.write((json.dumps(kw) + '\n').encode('utf-8')); f.flush()
    while True:
        r = json.loads(f.readline())
        if 'event' not in r:
            return r

hwnd = find_pet()
assert hwnd, 'pet window not found'
GWL_EXSTYLE = -20
WS_EX_TOPMOST = 0x8

def topmost():
    return bool(user32.GetWindowLongW(hwnd, GWL_EXSTYLE) & WS_EX_TOPMOST)

ok = True
cmd(action='config_set', key='always_on_top', value=False)
time.sleep(1.0)  # 帧轮询切换
t_off = topmost()
print(f'关：WS_EX_TOPMOST={"在" if t_off else "已移除"}', 'PASS' if not t_off else 'FAIL')
ok &= not t_off

cmd(action='config_set', key='always_on_top', value=True)
time.sleep(1.0)
t_on = topmost()
print(f'开：WS_EX_TOPMOST={"已置" if t_on else "缺失"}', 'PASS' if t_on else 'FAIL')
ok &= t_on

print('\n== 结果：', 'PASS' if ok else 'FAIL', '==')

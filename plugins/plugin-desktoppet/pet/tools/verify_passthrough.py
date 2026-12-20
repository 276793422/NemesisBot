# -*- coding: utf-8 -*-
"""穿透终验：光标逐点 → (style, WindowFromPoint 落点窗口)。
期望：人物内 → 落点是桌宠（可交互）；人物外 → 落点是别的窗口/桌面（真穿透）。"""
import ctypes, ctypes.wintypes as wt, socket, json, time, os

user32 = ctypes.windll.user32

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

def window_name(h):
    if not h:
        return '<none>'
    n = user32.GetWindowTextLengthW(h)
    cls = ctypes.create_unicode_buffer(64)
    user32.GetClassNameW(h, cls, 64)
    buf = ctypes.create_unicode_buffer(n + 1) if n else None
    if buf:
        user32.GetWindowTextW(h, buf, n + 1)
    return f'{cls.value}「{buf.value if buf else ""}」'

port = int(open(os.path.expandvars(r'%TEMP%\desktop-pet.port')).read().strip())
s = socket.create_connection(('127.0.0.1', port), timeout=3)
f = s.makefile('rwb')
def cmd(**kw):
    f.write((json.dumps(kw) + '\n').encode()); f.flush()
    while True:
        r = json.loads(f.readline())
        if 'event' not in r:
            return r
cmd(action='auto_stop'); cmd(action='config_set', key='scheme', value=0)
cmd(action='config_set', key='scale', value=1.0); cmd(action='reset')
time.sleep(1.0)
st = cmd(action='state').get('state', {})
hb = st.get('hit_box')
print('hit_box:', hb)

hwnd = find_pet()
rc = wt.RECT()
user32.GetWindowRect(hwnd, ctypes.byref(rc))
left, top = rc.left, rc.top

GWL_EXSTYLE = -20
WS_EX_TRANSPARENT = 0x20

def probe(x, y, label, expect_pet):
    user32.SetCursorPos(x, y)
    time.sleep(0.4)
    style = user32.GetWindowLongPtrW(hwnd, GWL_EXSTYLE)
    t = bool(style & WS_EX_TRANSPARENT)
    hit = user32.WindowFromPoint(wt.POINT(x, y))
    hit_pet = (hit == hwnd)
    ok = hit_pet == expect_pet
    print(f'{label:18s} T={"ON" if t else "off"}  落点={"桌宠" if hit_pet else window_name(hit)}  {"PASS" if ok else "FAIL"}')
    return ok

ok = True
cx = left + (rc.right - rc.left) // 2
# 人物内：躯干 y = top + (y0+y1)/2
cy_body = top + int((hb[1] + hb[3]) / 2)
ok &= probe(cx, cy_body, '人物躯干', True)
# 人物外：头顶上方 25px（hit_box y0 上方）、左侧 25px（x0 左方）
ok &= probe(cx, top + int(hb[1]) - 25, '头顶上方25px', False)
ok &= probe(left + int(hb[0]) - 25, cy_body, '左侧25px', False)
ok &= probe(cx, top + int(hb[3]) + 25, '脚下方25px', False)
print('\n== 结果：', 'PASS' if ok else 'FAIL', '==')

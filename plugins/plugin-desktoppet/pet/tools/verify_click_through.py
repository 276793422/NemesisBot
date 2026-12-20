# -*- coding: utf-8 -*-
"""全局穿透回归验证（v0.3.14 穿透修复）：
A. 基线穿透：click_through=true，光标落人物中心 → WindowFromPoint 应命中下层（非桌宠窗口）
B. 回归钉死：切换 always_on_top false→true（触发 winit set_window_level 全量重写 EXSTYLE）
   → 再次穿透测试 + 全程 EXSTYLE 追踪（修复前 LAYERED 被剥且不再恢复；修复后自愈）
C. 悬停可点：click_through=false，光标落人物中心 → WindowFromPoint 应命中桌宠
坐标口径与 verify_hitbox 相同：EnumWindows 按标题找窗口 + GetWindowRect 物理矩形。
"""
import ctypes, ctypes.wintypes as wt, json, socket, sys, time, os

user32 = ctypes.windll.user32
GWL_EXSTYLE = -20
WS_EX_LAYERED = 0x80000
WS_EX_TRANSPARENT = 0x20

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

port = int(open(os.path.expandvars(r'%TEMP%\desktop-pet.port')).read().strip())

def cmd(obj, timeout=3.0):
    s = socket.create_connection(("127.0.0.1", port), timeout=timeout)
    s.sendall((json.dumps(obj) + "\n").encode("utf-8"))
    buf = b""
    s.settimeout(timeout)
    try:
        while b"\n" not in buf:
            d = s.recv(65536)
            if not d:
                break
            buf += d
    except socket.timeout:
        pass
    s.close()
    for line in buf.decode("utf-8", "replace").splitlines():
        if '"event"' in line:
            continue
        return json.loads(line)
    return {}

def pet_center():
    """人物躯干中心（物理屏幕坐标）：窗口下 1/4 居中（同 verify_hitbox）"""
    rc = wt.RECT()
    user32.GetWindowRect(hwnd, ctypes.byref(rc))
    w, h = rc.right - rc.left, rc.bottom - rc.top
    return rc.left + w // 2, rc.bottom - h // 4

def window_from_point(x, y):
    pt = wt.POINT(int(x), int(y))
    h = user32.WindowFromPoint(pt)
    if not h:
        return None
    root = user32.GetAncestor(h, 2)  # GA_ROOT
    buf = ctypes.create_unicode_buffer(256)
    user32.GetClassNameW(root or h, buf, 256)
    return buf.value

def pet_exstyle():
    return user32.GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & 0xFFFFFFFF

ok_all = True
def check(name, cond, detail=""):
    global ok_all
    print(("PASS" if cond else "FAIL"), name, detail)
    if not cond:
        ok_all = False

hwnd = find_pet()
assert hwnd, "找不到桌宠窗口(方块桌宠)"

# ---- 准备：用户配置 scheme=11(僵小宝) + click_through=true ----
print(cmd({"action": "config_set", "key": "scheme", "value": 11}))
print(cmd({"action": "config_set", "key": "click_through", "value": True}))
time.sleep(1.0)
cx, cy = pet_center()
print(f"人物中心物理 = ({cx},{cy})")

# ---- A. 基线穿透 ----
user32.SetCursorPos(int(cx), int(cy))
time.sleep(0.6)  # 等 update_click_through 轮询切换样式
st = cmd({"action": "state"})["state"]
cls = window_from_point(cx, cy)
print("A. click_dbg =", st.get("click_dbg"), "命中 class =", cls, "EXSTYLE =", hex(pet_exstyle()))
check("A 坐标系 sanity(inside=True)", st.get("click_dbg", {}).get("inside") is True, str(st.get("click_dbg")))
check("A EXSTYLE LAYERED 在", bool(pet_exstyle() & WS_EX_LAYERED), hex(pet_exstyle()))
check("A 基线穿透(全局穿透=光标在人物上仍透传)", cls not in ("Window Class",), f"class={cls}")

# ---- B. 回归钉死：always_on_top 往返（修复前在此剥掉 LAYERED 且穿透死亡）----
print(cmd({"action": "config_set", "key": "always_on_top", "value": False}))
time.sleep(1.2)
print("B1. top=false 后 EXSTYLE =", hex(pet_exstyle()), "LAYERED =", bool(pet_exstyle() & WS_EX_LAYERED))
check("B1 top=false 后 LAYERED 自愈", bool(pet_exstyle() & WS_EX_LAYERED), hex(pet_exstyle()))
print(cmd({"action": "config_set", "key": "always_on_top", "value": True}))
time.sleep(1.2)
print("B2. top=true 后  EXSTYLE =", hex(pet_exstyle()), "LAYERED =", bool(pet_exstyle() & WS_EX_LAYERED))
check("B2 top=true 后 LAYERED 保持", bool(pet_exstyle() & WS_EX_LAYERED), hex(pet_exstyle()))
cls = window_from_point(cx, cy)
check("B 往返后穿透仍生效", cls not in ("Window Class",), f"class={cls}")

# ---- C. 悬停可点：关穿透后光标在人物上应命中桌宠 ----
print(cmd({"action": "config_set", "key": "click_through", "value": False}))
time.sleep(0.4)
cls = window_from_point(cx, cy)
check("C 关穿透后可命中桌宠(人物上)", cls == "Window Class", f"class={cls}")

# ---- 恢复用户配置 ----
print(cmd({"action": "config_set", "key": "click_through", "value": True}))
time.sleep(0.3)

print("\n===", "ALL PASS" if ok_all else "HAS FAILURES", "===")
sys.exit(0 if ok_all else 1)

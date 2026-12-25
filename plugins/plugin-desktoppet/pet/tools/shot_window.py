# -*- coding: utf-8 -*-
# 用 PrintWindow 抓方块桌宠窗口（不走屏幕抓取，避开多屏/DPI 问题）
import ctypes
import ctypes.wintypes as wt
import time

user32 = ctypes.windll.user32
gdi32 = ctypes.windll.gdi32

hw = user32.FindWindowW(None, "方块桌宠")
assert hw, "window not found"

r = wt.RECT()
user32.GetWindowRect(hw, ctypes.byref(r))
w, h = r.right - r.left, r.bottom - r.top
assert w > 0 and h > 0, f"bad rect {w}x{h}"

user32.SetProcessDPIAware()
PW_RENDERFULLCONTENT = 0x00000002
hdc = user32.GetWindowDC(hw)
mem = gdi32.CreateCompatibleDC(hdc)
bmp = gdi32.CreateCompatibleBitmap(hdc, w, h)
gdi32.SelectObject(mem, bmp)
time.sleep(0.3)
ok = user32.PrintWindow(hw, mem, PW_RENDERFULLCONTENT)

class BMPINFOHEADER(ctypes.Structure):
    _fields_ = [("biSize", ctypes.c_uint32), ("biWidth", ctypes.c_int32),
                ("biHeight", ctypes.c_int32), ("biPlanes", ctypes.c_uint16),
                ("biBitCount", ctypes.c_uint16), ("biCompression", ctypes.c_uint32),
                ("biSizeImage", ctypes.c_uint32), ("biXPelsPerMeter", ctypes.c_int32),
                ("biYPelsPerMeter", ctypes.c_int32), ("biClrUsed", ctypes.c_uint32),
                ("biClrImportant", ctypes.c_uint32)]

bi = BMPINFOHEADER()
bi.biSize = ctypes.sizeof(BMPINFOHEADER)
bi.biWidth = w
bi.biHeight = -h
bi.biPlanes = 1
bi.biBitCount = 32
bi.biCompression = 0
buf = ctypes.create_string_buffer(w * h * 4)
gdi32.GetDIBits(mem, bmp, 0, h, buf, ctypes.byref(bi), 0)

from PIL import Image
im = Image.frombuffer("RGBA", (w, h), buf.raw, "raw", "BGRA", 0, 1)
im.convert("RGB").save("renders/live_xianzi2.png")
gdi32.DeleteObject(bmp)
gdi32.DeleteDC(mem)
user32.ReleaseDC(hw, hdc)
print(f"PrintWindow ok={ok} size={w}x{h}")

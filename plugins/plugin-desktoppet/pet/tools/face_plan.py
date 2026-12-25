# -*- coding: utf-8 -*-
# 面部改造提案示意图：现状(梯田) vs 三庭五眼正解 vs 提案(三角斜面+五官下移)
import math
from PIL import Image, ImageDraw, ImageFont

W, H = 1280, 860
img = Image.new("RGB", (W, H), (250, 248, 244))
d = ImageDraw.Draw(img)

try:
    F1 = ImageFont.truetype("C:/Windows/Fonts/msyh.ttc", 26)
    F2 = ImageFont.truetype("C:/Windows/Fonts/msyh.ttc", 19)
    F3 = ImageFont.truetype("C:/Windows/Fonts/msyh.ttc", 16)
except OSError:
    F1 = F2 = F3 = ImageFont.load_default()

SKIN = (249, 229, 211)
EDGE = (62, 52, 46)
HAIR = (30, 27, 33)
GUIDE = (196, 60, 70)
GREY = (130, 125, 118)

# dy(模型坐标,头中心系) -> 像素y
def py(dy):
    return 150 + (0.60 - dy) * 145

PANELS = []  # (cx0, title) 最后画标题条，防被脸盖住

def panel(cx0, title):
    d.rectangle([cx0, 70, cx0 + 400, 760], outline=(210, 205, 198), width=2)
    PANELS.append((cx0, title))
    return cx0 + 200  # face center x

def finish_panels():
    for cx0, title in PANELS:
        d.rectangle([cx0 + 2, 72, cx0 + 398, 110], fill=(250, 248, 244))
        d.line([cx0 + 2, 110, cx0 + 398, 110], fill=(210, 205, 198), width=1)
        d.text((cx0 + 14, 78), title, font=F1, fill=(40, 36, 33))

def dash_line(x0, y0, x1, y1, col, w=2, seg=8):
    L = math.hypot(x1 - x0, y1 - y0)
    n = max(2, int(L // seg))
    for i in range(0, n, 2):
        t0, t1 = i / n, min(1, (i + 1) / n)
        d.line([x0 + (x1 - x0) * t0, y0 + (y1 - y0) * t0,
                x0 + (x1 - x0) * t1, y0 + (y1 - y0) * t1], fill=col, width=w)

# ============ ① 现状（七轮回滚版）：方块梯田 ============
cx = panel(20, "① 现状：方块梯田下巴")
# 颅体
d.rectangle([cx - 196, py(1.00), cx + 196, py(-0.90)], fill=SKIN, outline=EDGE, width=2)
# 7 行阶梯（真实数据）
rows = [(-1.02, 1.34), (-1.27, 1.26), (-1.52, 1.12), (-1.77, 0.94),
        (-2.00, 0.72), (-2.18, 0.47), (-2.33, 0.24)]
for dy, hx in rows:
    y = py(dy)
    d.rectangle([cx - hx * 145, y - 18, cx + hx * 145, y + 18], fill=SKIN, outline=EDGE, width=2)
# 五官（现状位置）
d.rectangle([cx - 80, py(0.25) - 30, cx - 31, py(0.25) + 30], fill=(45, 40, 52))   # 左大板眼
d.rectangle([cx + 31, py(0.25) - 30, cx + 80, py(0.25) + 30], fill=(45, 40, 52))
d.line([cx - 83, py(0.78), cx - 27, py(0.78)], fill=HAIR, width=6)                 # 眉（两段）
d.line([cx + 27, py(0.78), cx + 83, py(0.78)], fill=HAIR, width=6)
d.rectangle([cx - 12, py(-0.30) - 8, cx + 12, py(-0.30) + 8], fill=(200, 150, 120))  # 鼻
d.rectangle([cx - 40, py(-0.80) - 7, cx + 40, py(-0.80) + 7], fill=(196, 84, 100))  # 唇（中段）
# 标注
d.text((cx + 118, py(-0.80) - 10), "嘴卡在", font=F2, fill=GUIDE)
d.text((cx + 118, py(-0.80) + 12), "脸中段", font=F2, fill=GUIDE)
dash_line(cx - 195, py(-0.80), cx - 50, py(-0.80), GUIDE)
dash_line(cx - 195, py(-2.33), cx - 30, py(-2.33), GUIDE)
d.text((cx - 195, py(-1.45) - 24), "嘴到下巴空 1.5u", font=F2, fill=GUIDE)
d.text((cx - 95, py(-1.52) + 26), "阶梯=梯田", font=F2, fill=GREY)

# ============ ② 三庭五眼（正确比例） ============
cx = panel(440, "② 三庭五眼（正确比例）")
# 平滑脸轮廓（瓜子脸：颧骨最宽，平滑收至颏尖）
pts = [(cx, 128)]
side = [(182, 175), (195, 220), (190, 260), (172, 300), (146, 335), (112, 368),
        (70, 400), (32, 424), (0, 440)]
for hx, y in side:
    pts.append((cx - hx, y))
for hx, y in reversed(side):
    pts.append((cx + hx, y))
d.polygon(pts, fill=SKIN)
d.line(pts + [pts[0]], fill=EDGE, width=3)
# 发帽（平滑弧盖住发缘以上）
hair_pts = [(cx - 196, 255), (cx - 192, 165), (cx - 155, 115), (cx, 98),
            (cx + 155, 115), (cx + 192, 165), (cx + 196, 255),
            (cx + 158, 215), (cx + 120, 160), (cx, 142), (cx - 120, 160), (cx - 158, 215)]
d.polygon(hair_pts, fill=HAIR)
# 三庭线：发缘(142)→眉(227)→鼻底(334)→颏(440)，等分
for yy, lab in [(227, "眉·上庭止"), (334, "鼻底·中庭止"), (440, "颏·下庭止")]:
    dash_line(cx - 195, yy, cx + 195, yy, GUIDE, 2)
    d.text((cx - 193, yy - 24), lab, font=F3, fill=GUIDE)
d.text((cx - 192, 175), "上庭", font=F2, fill=GREY)
d.text((cx - 192, 275), "中庭", font=F2, fill=GREY)
d.text((cx - 192, 380), "下庭", font=F2, fill=GREY)
# 五眼：眼线处脸宽分5等份
for i in range(6):
    xx = cx - 190 + i * 76
    d.line([xx, 246, xx, 262], fill=GREY, width=2)
d.text((cx - 190, 268), "眼宽×5=脸宽（五眼）", font=F3, fill=GREY)
# 五官按正确位置
d.line([cx - 130, 222, cx - 30, 214], fill=HAIR, width=5)   # 眉
d.line([cx + 30, 214, cx + 130, 222], fill=HAIR, width=5)
d.ellipse([cx - 152, 240, cx - 76, 268], fill=(45, 40, 52))  # 细长眼
d.ellipse([cx + 76, 240, cx + 152, 268], fill=(45, 40, 52))
d.line([cx, 290, cx - 10, 322], fill=(200, 150, 120), width=4)  # 鼻
d.line([cx, 290, cx + 10, 322], fill=(200, 150, 120), width=4)
d.rectangle([cx - 30, 372, cx + 30, 388], fill=(196, 84, 100))  # 唇：下庭上部
d.text((cx + 44, 366), "唇在下庭上部\n（近下巴）", font=F3, fill=GUIDE)

# ============ ③ 提案：三角平滑斜面 + 五官下移 ============
cx = panel(850, "③ 提案：三角斜面+五官下移")
# 颅体（收短到颊线）
d.rectangle([cx - 196, py(1.00), cx + 196, py(-0.85)], fill=SKIN, outline=EDGE, width=2)
# 三角斜面（每侧2片，平滑无台阶）：颧骨→颊→颏尖
slope = [(cx + 0.15 * 145, py(-0.55)), (cx + 1.30 * 145, py(-0.60)),
         (cx + 1.05 * 145, py(-1.25)), (cx + 0.60 * 145, py(-1.68)), (cx, py(-1.90))]
d.polygon([(cx - 0.15 * 145, py(-0.55))] + [(x, y) for x, y in slope], fill=SKIN)
d.polygon([(cx + 0.15 * 145, py(-0.55))] + [(2 * cx - x, y) for x, y in reversed(slope[1:])] + slope[:1], fill=SKIN)
for seg in [(slope[1], slope[2]), (slope[2], slope[3]), (slope[3], slope[4]),
            (slope[4], (2 * cx - slope[4][0], slope[4][1])),
            ((2 * cx - slope[3][0], slope[3][1]), (2 * cx - slope[2][0], slope[2][1])),
            ((2 * cx - slope[2][0], slope[2][1]), (2 * cx - slope[1][0], slope[1][1]))]:
    d.line(seg, fill=(120, 90, 70), width=3)
# 五官（提案坐标：鼻底 -1.00 中下，唇 -1.42 近下巴，颏 -1.90）
d.line([cx - 75, py(0.50), cx - 15, py(0.44)], fill=HAIR, width=5)
d.line([cx + 15, py(0.44), cx + 75, py(0.50)], fill=HAIR, width=5)
d.rectangle([cx - 70, py(0.15) - 14, cx - 22, py(0.15) + 14], fill=(45, 40, 52))
d.rectangle([cx + 22, py(0.15) - 14, cx + 70, py(0.15) + 14], fill=(45, 40, 52))
d.line([cx, py(-0.35), cx - 8, py(-0.95)], fill=(200, 150, 120), width=4)
d.line([cx, py(-0.35), cx + 8, py(-0.95)], fill=(200, 150, 120), width=4)
d.rectangle([cx - 26, py(-1.42) - 6, cx + 26, py(-1.42) + 6], fill=(196, 84, 100))
# 坐标标注
for dy, lab, dx in [(0.50, "眉 +0.50", 118), (0.15, "眼 +0.15", 118),
                    (-1.00, "鼻底 -1.00·中下", 96), (-1.42, "唇 -1.42·近下巴", 88),
                    (-1.90, "颏 -1.90·上收0.4", 82)]:
    yy = py(dy)
    dash_line(cx - 195, yy, cx - 60, yy, GUIDE, 1)
    d.text((cx + dx, yy - 22), lab, font=F3, fill=GUIDE)
d.text((cx - 180, 700), "颊→颏用三角形平滑斜面（无台阶）\n下巴上收，唇鼻按真实比例下移", font=F2, fill=(40, 36, 33))

# ============ 标题条（最后画，防被脸盖住） ============
finish_panels()

# ============ 底注 ============
d.text((24, 775), "提案坐标（头中心系，u=模型单位）：眉 +0.50 / 眼 +0.15 / 鼻底 -1.00（中下）/ 唇 -1.42（近下巴）/ 颏尖 -1.90（现 -2.33，上收 0.4）",
       font=F2, fill=(60, 55, 50))
d.text((24, 806), "下颌曲面改用三角形（TriJ，同刘海/披发管线）：每侧 2~3 片拼出微凸的颊线，正面完全平滑；嘴/鼻画在斜面上，位置即真实比例。",
       font=F2, fill=(60, 55, 50))

img.save("renders/face_plan.png")
print("saved renders/face_plan.png")

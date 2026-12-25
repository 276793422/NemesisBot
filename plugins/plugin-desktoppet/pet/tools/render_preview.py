# -*- coding: utf-8 -*-
# 离屏皮肤预览光栅化：读 examples/dump_skin.rs 导出的顶点 JSON，
# 按画家算法（远→近）画三角形；不透明件直接覆盖（快），半透明件逐三角合成。
# 用法：python tools/render_preview.py [renders/skin_preview.json]
import json, os, re, sys
from PIL import Image, ImageDraw

src = sys.argv[1] if len(sys.argv) > 1 else "renders/skin_preview.json"
data = json.loads(re.sub(r",\s*([\]}])", r"\1", open(src, encoding="utf8").read()))
W, H = data["w"], data["h"]
outdir = os.path.dirname(src) or "."

for fr in data["frames"]:
    verts = fr["verts"]
    tris = []
    for i in range(0, len(verts) - 2, 3):
        a, b, c = verts[i], verts[i + 1], verts[i + 2]
        z = (a[2] + b[2] + c[2]) / 3.0
        tris.append((z, a, b, c))
    tris.sort(key=lambda t: -t[0])  # NDC z 大 = 远，先画

    base = Image.new("RGBA", (W, H), (16, 22, 34, 255))
    opaque = ImageDraw.Draw(base)
    trans = []
    for z, a, b, c in tris:
        col = (a[3:], b[3:], c[3:])
        alpha = (col[0][3] + col[1][3] + col[2][3]) / 3.0
        pts = [((p[0] * 0.5 + 0.5) * W, (0.5 - p[1] * 0.5) * H) for p in (a, b, c)]
        if alpha >= 0.99:
            # 不透明：顶点色预乘≈原色，取三顶点均值平面着色
            r = sum(x[0] for x in col) / 3.0
            g = sum(x[1] for x in col) / 3.0
            bl = sum(x[2] for x in col) / 3.0
            opaque.polygon(pts, fill=(min(255, int(r * 255)), min(255, int(g * 255)), min(255, int(bl * 255))))
        else:
            trans.append((pts, col))
    # 半透明：逐三角合成（GPU 同款 One/OneMinusSrcAlpha）
    for pts, col in trans:
        layer = Image.new("RGBA", (W, H), (0, 0, 0, 0))
        d = ImageDraw.Draw(layer)
        r = sum(x[0] for x in col) / 3.0
        g = sum(x[1] for x in col) / 3.0
        bl = sum(x[2] for x in col) / 3.0
        al = sum(x[3] for x in col) / 3.0
        d.polygon(pts, fill=(min(255, int(r / al * 255)), min(255, int(g / al * 255)),
                             min(255, int(bl / al * 255)), min(255, int(al * 255))))
        base = Image.alpha_composite(base, layer)

    name = fr["name"]
    out = os.path.join(outdir, f"preview_{name}.png")
    base.save(out)
    print(f"{out}  ({len(tris)} tris, {len(trans)} translucent)")

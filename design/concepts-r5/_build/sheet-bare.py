#!/usr/bin/env python3
"""Outline-mark check: black-on-transparent SVGs shown in ink on light and ivory on dark,
at 200 px, true 64/32/16 px, and 32/16 px with pixels enlarged."""
import subprocess, sys, io
from PIL import Image, ImageDraw
def render(svg, size, rgb):
    out = subprocess.run(["rsvg-convert", "-w", str(size), "-h", str(size), svg], capture_output=True, check=True).stdout
    im = Image.open(io.BytesIO(out)).convert("RGBA"); a = im.getchannel("A")
    im = Image.new("RGBA", im.size, rgb + (255,)); im.putalpha(a); return im
def row(svg):
    b = Image.new("RGBA", (1230, 224), (255,255,255,255)); d = ImageDraw.Draw(b); x = 10
    L, D = ((244,243,239,255), (24,62,56)), ((24,62,56,255), (234,235,222))
    for bg, fg in (L, D):
        d.rectangle([x, 6, x+212, 218], fill=bg); b.alpha_composite(render(svg, 200, fg), (x+6, 12)); x += 222
    for (bg, fg), y in ((L, 6), (D, 114)):
        d.rectangle([x, y, x+150, y+104], fill=bg); xx = x+10
        for s in (64, 32, 16): b.alpha_composite(render(svg, s, fg), (xx, y+52-s//2)); xx += s+12
    x += 160
    for (bg, fg), s in ((L, 32), (L, 16), (D, 16)):
        d.rectangle([x, 6, x+204, 218], fill=bg)
        b.alpha_composite(render(svg, s, fg).resize((192,192), Image.NEAREST), (x+6, 16)); x += 212
    return b
rows = [row(s) for s in sys.argv[2:]]
sheet = Image.new("RGBA", (1230, 224*len(rows)), (255,255,255,255))
for i, r in enumerate(rows): sheet.alpha_composite(r, (0, 224*i))
sheet.convert("RGB").save(sys.argv[1]); print(sys.argv[1], sheet.size)

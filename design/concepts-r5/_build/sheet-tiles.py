#!/usr/bin/env python3
"""Contact sheet: each SVG at 256 on light+dark, plus true 64/32/16 renders and 16/32 nearest-upscaled."""
import subprocess, sys, io
from PIL import Image, ImageDraw
def render(svg, size):
    out = subprocess.run(["rsvg-convert", "-w", str(size), "-h", str(size), svg], capture_output=True, check=True).stdout
    return Image.open(io.BytesIO(out)).convert("RGBA")
def row(svg, big=256):
    W = big*2 + 40 + 64+32+16+48 + 160+160+60
    im = Image.new("RGBA", (W, big+24), (255,255,255,255))
    d = ImageDraw.Draw(im)
    x = 12
    for bg in ((244,243,239,255), (28,30,34,255)):
        d.rectangle([x-6, 6, x+big+6, big+18], fill=bg)
        im.alpha_composite(render(svg, big), (x, 12)); x += big+20
    # true sizes on light and dark
    for bg, yo in (((244,243,239,255), 12), ((28,30,34,255), 12+big//2)):
        d.rectangle([x-4, yo, x+64+32+16+36, yo+big//2-6], fill=bg)
        xx = x+4
        for s in (64, 32, 16):
            im.alpha_composite(render(svg, s), (xx, yo+8)); xx += s+10
    x += 64+32+16+48
    for s in (32, 16):
        up = render(svg, s).resize((160,160), Image.NEAREST)
        d.rectangle([x-2, 10, x+162, 174], fill=(244,243,239,255))
        im.alpha_composite(up, (x, 12)); x += 172
    return im
svgs = sys.argv[2:]
rows = [row(s) for s in svgs]
W = max(r.width for r in rows); H = sum(r.height for r in rows)
sheet = Image.new("RGBA", (W, H), (255,255,255,255)); y = 0
for r in rows: sheet.alpha_composite(r, (0, y)); y += r.height
sheet.convert("RGB").save(sys.argv[1]); print(sys.argv[1], sheet.size)

#!/usr/bin/env python3
"""Round 4 overview sheet. Run from design/concepts-r4:  python3 _build/overview.py
Renders every SVG with rsvg-convert; nothing here draws the icons themselves."""
import subprocess, io
from PIL import Image, ImageDraw, ImageFont
LIGHT, DARK, PAPER, INK = (244,243,239,255), (28,30,34,255), (255,255,255,255), (40,42,48,255)
def font(sz):
    for p in ("/System/Library/Fonts/SFNSRounded.ttf", "/System/Library/Fonts/Helvetica.ttc"):
        try: return ImageFont.truetype(p, sz)
        except OSError: pass
    return ImageFont.load_default()
H1, SM = font(20), font(12)
def render(svg, size, white=False):
    out = subprocess.run(["rsvg-convert", "-w", str(size), "-h", str(size), svg], capture_output=True, check=True).stdout
    im = Image.open(io.BytesIO(out)).convert("RGBA")
    if white:
        a = im.getchannel("A"); im = Image.new("RGBA", im.size, (255,255,255,255)); im.putalpha(a)
    return im
W = 1240
def band(h): return Image.new("RGBA", (W, h), PAPER)
def title(text, sub=""):
    b = band(44); d = ImageDraw.Draw(b); d.text((20, 14), text, font=H1, fill=INK)
    d.text((24 + d.textlength(text, font=H1), 21), sub, font=SM, fill=(120,122,128,255)); return b
def icon_row(svg):
    b = band(236); d = ImageDraw.Draw(b); x = 20
    for bg in (LIGHT, DARK):
        d.rounded_rectangle([x, 8, x+220, 228], 10, fill=bg); b.alpha_composite(render(svg, 196), (x+12, 20)); x += 232
    for bg, y in ((LIGHT, 8), (DARK, 122)):
        d.rounded_rectangle([x, y, x+250, y+106], 10, fill=bg); xx = x+16
        for s in (64, 48, 32, 16):
            b.alpha_composite(render(svg, s), (xx, y+53-s//2)); xx += s+18
    x += 262
    for s in (32, 16):
        d.rounded_rectangle([x, 8, x+220, 228], 10, fill=LIGHT)
        b.alpha_composite(render(svg, s).resize((192,192), Image.NEAREST), (x+14, 22))
        d.text((x+8, 210), f"{s} px, pixels enlarged", font=SM, fill=(120,122,128,255)); x += 232
    return b
def strip(items, size=150):
    b = band(size+52); d = ImageDraw.Draw(b); x = 20
    for svg, label in items:
        d.rounded_rectangle([x, 6, x+size+96, size+46], 10, fill=LIGHT)
        b.alpha_composite(render(svg, size), (x+10, 16))
        b.alpha_composite(render(svg, 32), (x+size+22, 20)); b.alpha_composite(render(svg, 16), (x+size+30, 66))
        b.alpha_composite(render(svg, 16).resize((64,64), Image.NEAREST), (x+size+20, 96))
        d.text((x+10, size+24), label, font=SM, fill=INK); x += size+108
    return b
def glyphs(items):
    b = band(2*150+10); d = ImageDraw.Draw(b)
    for r, (bg, white) in enumerate(((( 232,232,234,255), False), ((38,38,42,255), True))):
        y = r*150; d.rounded_rectangle([20, y+4, W-20, y+144], 10, fill=bg); x = 40
        for svg, label in items:
            b.alpha_composite(render(svg, 18, white), (x, y+14)); b.alpha_composite(render(svg, 36, white), (x+30, y+14))
            b.alpha_composite(render(svg, 18, white).resize((108,108), Image.NEAREST), (x+82, y+14))
            b.alpha_composite(render(svg, 120, white), (x+206, y+10))
            d.text((x, y+122), label, font=SM, fill=(255,255,255,255) if white else INK); x += 390
    return b
parts = [
 title("A  Tile face", "the icon tile is Perry's head"), icon_row("A-tile-face/icon.svg"),
 title("B  Loaf face", "whole head on a jade tile"), icon_row("B-loaf-face/icon.svg"),
 title("C  Lean-in", "Perry pokes in over the screen edge"), icon_row("C-lean-in/icon.svg"),
 title("D  Whole Perry", "full mascot, for 32 px and up"), icon_row("D-whole-perry/icon.svg"),
 title("A, colourways", "each with true 32 / 16 px and 16 px enlarged"),
 strip([("A-tile-face/icon.svg", "cocoa + slate bill"), ("A-tile-face/icon-mint.svg", "cocoa + jade bill"), ("A-tile-face/icon-ivory.svg", "ivory + jade (Pine)")]),
 title("A, status faces", "for the colour tray icon on Windows and for docs"),
 strip([("A-tile-face/icon.svg", "awake"), ("A-tile-face/happy.svg", "happy / connected"), ("A-tile-face/asleep.svg", "asleep / paused"), ("A-tile-face/worried.svg", "worried / link lost")], 130),
 title("Menu bar glyph", "macOS template image: 18 px, 36 px, 18 px enlarged, vector"),
 glyphs([("glyph/perry.svg", "default"), ("glyph/perry-paused.svg", "paused"), ("glyph/perry-attention.svg", "needs attention")]),
]
sheet = Image.new("RGBA", (W, sum(p.height for p in parts) + 20), PAPER); y = 0
for p in parts: sheet.alpha_composite(p, (0, y)); y += p.height
sheet.convert("RGB").save("overview.png"); print("overview.png", sheet.size)

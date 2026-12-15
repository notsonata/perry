"""Builds the icon pack from one polygon. Needs rsvg-convert. Look at the PNGs after running it."""
import pathlib
import subprocess

OUT = pathlib.Path(__file__).resolve().parent
BODY = [(5, 67), (11, 54), (25, 50), (33, 32), (46, 24), (60, 29), (70, 24), (79, 30), (83, 40), (98, 43), (96, 54),
        (81, 55), (71, 64), (75, 77), (60, 77), (56, 69), (45, 69), (46, 77), (31, 77), (28, 71), (20, 77), (10, 77)]
X0, X1, Y0, Y1 = 5, 98, 24, 77
BONE, INK = "#F4F0E8", "#14171C"


def points(size, width, cy=None):
    """the body scaled to `width` and centred in a `size` square"""
    k = width / (X1 - X0)
    cy = size / 2 if cy is None else cy
    return " ".join(f"{size / 2 + (x - (X0 + X1) / 2) * k:.2f},{cy + (y - (Y0 + Y1) / 2) * k:.2f}" for x, y in BODY)


def write(name, size, body, pngs):
    path = OUT / f"{name}.svg"
    path.write_text(f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {size} {size}">\n  {body}\n</svg>\n')
    for png, px in pngs:
        subprocess.run(["rsvg-convert", "-w", str(px), "-h", str(px), str(path), "-o", str(OUT / png)], check=True)


JOIN = 'stroke-linejoin="miter" stroke-miterlimit="2"'
OUTLINE = f'<polygon points="{points(18, 15.6, 10.5)}" fill="none" stroke="#000" stroke-width="1.5" {JOIN}/>'
SOLID = f'<polygon points="{points(18, 17.2, 10.5)}" fill="#000"/>'
BANG = '<path d="M14.5 0H16.5V3H14.5ZM14.5 4H16.5V5.5H14.5Z"/>'
for state, body in (("idle", OUTLINE), ("active", SOLID), ("attention", OUTLINE + BANG)):
    write(f"menubar-{state}", 18, body, [(f"menubar-{state}-18.png", 18), (f"menubar-{state}-36.png", 36)])

write("mark", 100, f'<polygon points="{points(100, 92)}" fill="{INK}"/>', [])
write("tray", 32, f'<polygon points="{points(32, 28)}" fill="{BONE}" stroke="{INK}" stroke-width="2.4" paint-order="stroke" {JOIN}/>',
      [("tray-16.png", 16), ("tray-32.png", 32), ("tray-256.png", 256)])
PLATE = ("M328 100H696C800 100 852 100 888 136C924 172 924 224 924 328V696C924 800 924 852 888 888C852 924 800 924 696 924"
         "H328C224 924 172 924 136 888C100 852 100 800 100 696V328C100 224 100 172 136 136C172 100 224 100 328 100Z")
write("app-icon", 1024,
      '<defs><linearGradient id="p" x2="0" y2="1"><stop stop-color="#2A303A"/><stop offset="1" stop-color="#14171C"/></linearGradient></defs>'
      f'<path d="{PLATE}" fill="url(#p)"/><polygon points="{points(1024, 620)}" fill="{BONE}"/>',
      [("app-icon-1024.png", 1024)])

#!/usr/bin/env python3
"""Round 3, team B: generate SVGs + previews for R3-D-artisan, R3-E-puggle, R3-F-assembly."""
import os, subprocess, sys
from PIL import Image, ImageDraw, ImageFont

OUT = str(__import__("pathlib").Path(__file__).resolve().parents[1])
RSVG = "/opt/homebrew/bin/rsvg-convert"

PINE, JADE, MIST, IVORY = "#183E38", "#78B4A0", "#BECCC3", "#EAEBDE"
COCOA, CREAM, SLATE = "#6B4A3A", "#F1E6D6", "#2F3640"
COCOA_D = "#563A2D"   # tail / shade of cocoa
JADE_D = "#5C9A86"    # keycap skirt
JADE_L = "#93C7B4"    # keycap top highlight tone
CREAM_D = "#DCCDB6"   # inner shell
FONT = "ui-rounded, '.SF NS Rounded', 'SF Pro Rounded', 'Arial Rounded MT Bold', system-ui, -apple-system, 'Segoe UI', sans-serif"


def rr(x, y, w, h, r, fill, extra=""):
    return f'<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{r}" fill="{fill}" {extra}/>'


def circ(cx, cy, r, fill, extra=""):
    return f'<circle cx="{cx}" cy="{cy}" r="{r}" fill="{fill}" {extra}/>'


def eye(cx, cy, r, col=SLATE, hl="#FFFFFF"):
    return circ(cx, cy, r, col) + circ(round(cx - r * 0.32, 2), round(cy - r * 0.36, 2), round(r * 0.3, 2), hl)


NOS = "#56606E"


def nostrils(cx, y, dx=15, r=5, col=NOS):
    return circ(cx - dx, y, r, col) + circ(cx + dx, y, r, col)


def svg(w, h, body, vb=None, defs=""):
    vb = vb or f"0 0 {w} {h}"
    d = f"<defs>{defs}</defs>" if defs else ""
    return f'<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="{vb}">{d}{body}</svg>\n'


def g(body, tx=0, ty=0, s=1, rot=0, extra=""):
    t = f"translate({tx} {ty})"
    if s != 1:
        t += f" scale({s})"
    if rot:
        t += f" rotate({rot})"
    return f'<g transform="{t}" {extra}>{body}</g>'


def squircle_bg(fill_top, fill_bot, gid):
    defs = (f'<linearGradient id="{gid}" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="{fill_top}"/>'
            f'<stop offset="1" stop-color="{fill_bot}"/></linearGradient>'
            f'<filter id="{gid}s" x="-20%" y="-20%" width="140%" height="140%"><feGaussianBlur stdDeviation="14"/></filter>')
    body = (f'<rect x="100" y="112" width="824" height="824" rx="185" fill="#000" opacity="0.28" filter="url(#{gid}s)"/>'
            f'<rect x="100" y="100" width="824" height="824" rx="185" fill="url(#{gid})"/>')
    return defs, body


def badge(cx=14.6, cy=3.4, r=2.7):
    return circ(cx, cy, r, "#000")


def badge_cut(cx=14.6, cy=3.4, r=4.0):
    return circ(cx, cy, r, "#000")


def write(slug, name, content):
    d = os.path.join(OUT, slug)
    os.makedirs(os.path.join(d, "preview"), exist_ok=True)
    with open(os.path.join(d, name), "w") as f:
        f.write(content)


# ───────────────────────── R3-D artisan ─────────────────────────

def loaf(body=COCOA, tail=COCOA_D, bill=SLATE, belly=CREAM, eyec=SLATE, cid="lb"):
    """Chunky sitting platypus, front view. Origin = bottom centre of the feet."""
    defs = f'<clipPath id="{cid}"><rect x="-122" y="-232" width="244" height="226" rx="104"/></clipPath>'
    s = ""
    s += g(rr(-62, -31, 124, 62, 31, tail), 138, -40, rot=-16)                    # paddle tail
    s += rr(-112, -30, 78, 36, 18, bill) + rr(34, -30, 78, 36, 18, bill)          # feet
    s += rr(-122, -232, 244, 226, 104, body)                                      # body
    s += f'<ellipse cx="0" cy="-22" rx="78" ry="62" fill="{belly}" clip-path="url(#{cid})"/>'
    s += rr(-140, -98, 30, 52, 15, tail) + rr(110, -98, 30, 52, 15, tail)         # arms
    s += rr(-110, -146, 220, 74, 37, bill) + nostrils(0, -124)                    # bill
    s += eye(-58, -172, 21, eyec) + eye(58, -172, 21, eyec)
    return defs, s


def keycap3d(gid="kc", alpha=0.94):
    """Glossy resin keycap, origin = centre of the top face."""
    defs = (f'<linearGradient id="{gid}t" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#A6D4C3"/>'
            f'<stop offset="1" stop-color="{JADE}"/></linearGradient>'
            f'<linearGradient id="{gid}s" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="{JADE_D}"/>'
            f'<stop offset="1" stop-color="#427E6B"/></linearGradient>')
    s = f'<g opacity="{alpha}">'
    s += rr(-215, -70, 430, 250, 62, f"url(#{gid}s)")
    s += rr(-178, -84, 356, 178, 52, f"url(#{gid}t)")
    s += '</g>'
    s += rr(-150, -64, 96, 16, 8, "#FFFFFF", 'opacity="0.55"')                    # gloss streak
    s += circ(-34, -56, 8, "#FFFFFF", 'opacity="0.55"')
    s += rr(-190, 126, 16, 34, 8, "#FFFFFF", 'opacity="0.22" transform="rotate(8 -182 143)"')
    return defs, s


def d_scene(cid):
    d1, kc = keycap3d(cid + "k")
    d2, lf = loaf(cid=cid + "l")
    body = g(kc, 0, 150) + f'<ellipse cx="0" cy="118" rx="120" ry="16" fill="#1d4a40" opacity="0.28"/>' + g(lf, 0, 122)
    return d1 + d2, body


def d_face(cx, cy, s=1.0):
    """Front face used on flat keycap."""
    b = rr(-112, -104, 224, 188, 88, COCOA)
    b += rr(-132, -12, 264, 82, 41, SLATE) + nostrils(0, 12, 16, 5.5)
    b += eye(-56, -42, 22) + eye(56, -42, 22)
    return g(b, cx, cy, s)


def d_mark():
    b = rr(30, 44, 452, 452, 104, JADE_D)
    b += rr(72, 54, 368, 356, 78, JADE)
    b += rr(104, 80, 92, 14, 7, "#FFFFFF", 'opacity="0.5"')
    b += d_face(256, 244, 1.0)
    return b


def d_glyph(state, p):
    face_sil = rr(5.4, 4.3, 7.2, 7.2, 3.3, "#000") + rr(3.9, 8.3, 10.2, 3.4, 1.7, "#000")
    eyes = circ(7.45, 6.9, 0.85, "#000") + circ(10.55, 6.9, 0.85, "#000")
    if state == "active":
        defs = (f'<mask id="{p}m" maskUnits="userSpaceOnUse" x="0" y="0" width="18" height="18"><rect width="18" height="18" fill="#fff"/>{face_sil}'
                + eyes.replace('#000', '#fff') + '</mask>')
        return defs, f'<rect x="1" y="1.5" width="16" height="15" rx="4" fill="#000" mask="url(#{p}m)"/>'
    key = '<rect x="1.75" y="2.25" width="14.5" height="13.5" rx="3.6" fill="none" stroke="#000" stroke-width="1.5"/>'
    defs = (f'<mask id="{p}e" maskUnits="userSpaceOnUse" x="0" y="0" width="18" height="18"><rect width="18" height="18" fill="#fff"/>{eyes}</mask>')
    face = f'<g mask="url(#{p}e)">{face_sil}</g>'
    if state == "attention":
        defs += (f'<mask id="{p}b" maskUnits="userSpaceOnUse" x="0" y="0" width="18" height="18"><rect width="18" height="18" fill="#fff"/>{badge_cut()}</mask>')
        return defs, f'<g mask="url(#{p}b)">{key}</g>{face}{badge()}'
    return defs, key + face


def d_tray():
    b = rr(0.5, 1, 15, 14.5, 3.6, JADE_D)
    b += rr(1.5, 1, 13, 12.4, 3, JADE)
    b += rr(4.2, 2.6, 7.6, 7.4, 3.4, COCOA)
    b += rr(2.6, 6.9, 10.8, 3.6, 1.8, SLATE)
    b += circ(6.3, 5.3, 0.95, SLATE) + circ(9.7, 5.3, 0.95, SLATE)
    return b


def build_d():
    slug = "R3-D-artisan"
    defs, sc = d_scene("d")
    bg = circ(256, 256, 236, CREAM)
    write(slug, "mascot.svg", svg(512, 512, bg + g(sc, 256, 160, 0.9), defs=defs))
    write(slug, "mark.svg", svg(512, 512, d_mark()))
    lock = g(d_mark(), 8, 8, 0.28) + f'<text x="176" y="107" font-family="{FONT}" font-weight="700" font-size="92" letter-spacing="-1" fill="{SLATE}">Perry</text>'
    write(slug, "lockup.svg", svg(460, 160, lock))
    bdefs, bbody = squircle_bg("#3A424E", SLATE, "dbg")
    defs2, sc2 = d_scene("da")
    write(slug, "app-icon.svg", svg(1024, 1024, bbody + g(sc2, 512, 262, 1.68), defs=bdefs + defs2))
    states("R3-D-artisan", d_glyph)
    write(slug, "tray-windows.svg", svg(16, 16, d_tray()))


# ───────────────────────── R3-E puggle ─────────────────────────

ZIG_F = [(-158, 62), (-118, 28), (-80, 66), (-40, 30), (0, 68), (40, 30), (80, 66), (118, 28), (158, 62)]
ZIG_B = [(-158, 62), (-132, 14), (-96, 44), (-56, 6), (-14, 40), (28, 4), (70, 42), (108, 10), (158, 62)]


def shell_path(pts, fill):
    d = "M" + " L".join(f"{x},{y}" for x, y in pts)
    d += " C158,150 100,206 0,206 C-100,206 -158,150 -158,62 Z"
    return f'<path d="{d}" fill="{fill}" stroke="{fill}" stroke-width="12" stroke-linejoin="round"/>'


def puggle(shell=True, body=COCOA, tail=COCOA_D, bill=SLATE, sh=CREAM, sh_in=CREAM_D, cid="pg"):
    """Round jellybean puggle. Origin = centre of the face-ish; shell rim around y=+50."""
    s = ""
    if shell:
        s += shell_path(ZIG_B, sh_in)
    s += g(rr(-64, -32, 128, 64, 32, tail), 140, -14, rot=-38)                    # tail peeking
    s += rr(-134, -184, 268, 284, 130, body)                                      # jellybean body
    if not shell:
        s += f'<clipPath id="{cid}"><rect x="-124" y="-196" width="248" height="290" rx="122"/></clipPath>'
        s += f'<ellipse cx="0" cy="62" rx="80" ry="58" fill="{sh}" clip-path="url(#{cid})"/>'
        s += rr(-108, 72, 76, 36, 18, bill) + rr(32, 72, 76, 36, 18, bill)
    s += rr(-106, -80, 212, 74, 37, bill) + nostrils(0, -58)                      # bill
    s += eye(-60, -106, 22) + eye(60, -106, 22)
    if shell:
        s += shell_path(ZIG_F, sh)
        s += rr(-112, 18, 50, 32, 16, tail) + rr(62, 18, 50, 32, 16, tail)        # paws on the rim
        s += circ(-70, 128, 9, sh_in) + circ(-44, 150, 6, sh_in) + circ(84, 118, 7, sh_in)  # speckles
    return s


def egg_d(cx, cy, w, h):
    t, b = cy - h / 2, cy + h / 2
    hw = w / 2
    return (f"M{cx},{t} C{cx + w * .3},{t} {cx + hw},{cy - h * .1} {cx + hw},{cy + h * .13} "
            f"C{cx + hw},{cy + h * .36} {cx + w * .29},{b} {cx},{b} "
            f"C{cx - w * .29},{b} {cx - hw},{cy + h * .36} {cx - hw},{cy + h * .13} "
            f"C{cx - hw},{cy - h * .1} {cx - w * .3},{t} {cx},{t} Z")


def e_mark():
    return circ(256, 256, 244, JADE) + g(puggle(), 256, 250, 1.12)


def e_glyph(state, p):
    if state == "active":
        # puggle peeking from the hatched shell
        head = rr(4.6, 1.2, 8.8, 9.6, 4.2, "#000")
        billp = rr(3.2, 5.4, 11.6, 3.3, 1.65, "#000")
        eyes = circ(7.1, 3.9, 0.85, "#000") + circ(10.9, 3.9, 0.85, "#000")
        zig = "M2.2,11.6 L4.5,9.9 L6.75,11.7 L9,9.9 L11.25,11.7 L13.5,9.9 L15.8,11.6"
        shell = f'<path d="{zig} C15.8,15 13,17 9,17 C5,17 2.2,15 2.2,11.6 Z" fill="#000" stroke="#000" stroke-width="0.8" stroke-linejoin="round"/>'
        cut = f'<path d="{zig} L15.8,18 L2.2,18 Z" fill="#000" stroke="#000" stroke-width="2.6" stroke-linejoin="round"/>'
        defs = (f'<mask id="{p}m" maskUnits="userSpaceOnUse" x="0" y="0" width="18" height="18"><rect width="18" height="18" fill="#fff"/>{eyes}{cut}</mask>')
        return defs, f'<g mask="url(#{p}m)">{head}{billp}</g>{shell}'
    egg = f'<path d="{egg_d(8.2, 9.2, 10.6, 13.6)}" fill="none" stroke="#000" stroke-width="1.6"/>'
    bump = rr(12.0, 8.6, 4.8, 2.9, 1.45, "#000")
    if state == "attention":
        crack = '<path d="M3.6,9.6 L5.6,8 L7.4,10 L9.2,8.1 L10.6,9.5" fill="none" stroke="#000" stroke-width="1.3" stroke-linejoin="round" stroke-linecap="round"/>'
        defs = (f'<mask id="{p}b" maskUnits="userSpaceOnUse" x="0" y="0" width="18" height="18"><rect width="18" height="18" fill="#fff"/>{badge_cut(14.4, 3.6)}</mask>')
        return defs, f'<g mask="url(#{p}b)">{egg}</g>{bump}{crack}{badge(14.4, 3.6)}'
    return "", egg + bump


def e_tray():
    b = circ(8, 8, 8, JADE)
    b += rr(3.7, 1.6, 8.6, 10, 4.2, COCOA)
    b += rr(2.6, 5.5, 10.8, 3.3, 1.65, SLATE)
    b += circ(6.2, 4.1, 0.95, SLATE) + circ(9.8, 4.1, 0.95, SLATE)
    b += f'<path d="M2.1,10.4 L4.2,9 L6.1,10.6 L8,9 L9.9,10.6 L11.8,9 L13.9,10.4 C13.9,13.4 11.5,15.2 8,15.2 C4.5,15.2 2.1,13.4 2.1,10.4 Z" fill="{CREAM}"/>'
    return b


def build_e():
    slug = "R3-E-puggle"
    write(slug, "mascot.svg", svg(512, 512, circ(256, 256, 240, JADE) + g(puggle(), 256, 250, 1.08)))
    write(slug, "mascot-standalone.svg", svg(512, 512, circ(256, 256, 240, JADE) + g(puggle(shell=False), 256, 300, 1.12)))
    write(slug, "mark.svg", svg(512, 512, e_mark()))
    lock = g(e_mark(), 8, 8, 0.28) + f'<text x="176" y="107" font-family="{FONT}" font-weight="700" font-size="92" letter-spacing="-1" fill="{COCOA}">Perry</text>'
    write(slug, "lockup.svg", svg(460, 160, lock))
    bdefs, bbody = squircle_bg("#8DC3B0", "#6AA893", "ebg")
    shadow = '<ellipse cx="512" cy="846" rx="250" ry="26" fill="#2c5a4c" opacity="0.3"/>'
    write(slug, "app-icon.svg", svg(1024, 1024, bbody + shadow + g(puggle(), 512, 470, 1.86), defs=bdefs))
    states(slug, e_glyph)
    write(slug, "tray-windows.svg", svg(16, 16, e_tray()))


# ───────────────────────── R3-F assembly ─────────────────────────

def keyfoot(x, y, w=52, h=46):
    return rr(x, y, w, h, 12, MIST) + rr(x + 7, y + 5, w - 14, h - 18, 7, IVORY)


def assembly(gap=10):
    """Side view built from peripherals. Local box ~ x 0..562, y 0..238; centre (281,119)."""
    s = ""
    s += g(rr(-60, -34, 120, 68, 28, JADE_D), 62, 138, rot=-14)                    # paddle tail
    s += rr(130, 0, 270, 180, 44, IVORY)                                           # trackpad body
    s += rr(148, 134, 234, 3, 1.5, MIST)                                           # click-zone hairline
    bx = 400 + gap
    s += rr(bx, 76, 150, 86, 43, JADE)                                             # mouse bill
    s += rr(bx + 102, 115, 24, 8, 4, PINE, 'opacity="0.7"')                        # scroll wheel
    fy = 180 + gap
    for i in range(4):
        s += keyfoot(142 + i * 64, fy, 54, 46)
    s += eye(308, 60, 21, PINE) + eye(368, 60, 21, PINE)
    return s


def f_mark():
    b = rr(16, 16, 480, 480, 112, PINE)
    b += g(assembly(), 256 - 0.76 * 281, 256 - 0.76 * 119, 0.76)
    return b


def f_glyph(state, p):
    eye_h = circ(10.9, 6.7, 0.95, "#000")
    if state == "active":
        parts = (g(rr(-2.6, -1.6, 5.2, 3.2, 1.5, "#000"), 3.6, 9.4, rot=-14)
                 + rr(4.6, 3.6, 8.6, 8.6, 2.3, "#000") + rr(12.2, 6.8, 5.2, 3.7, 1.85, "#000")
                 + rr(5.4, 11, 2.9, 3.6, 0.9, "#000") + rr(9.6, 11, 2.9, 3.6, 0.9, "#000"))
    else:
        parts = (g(rr(-2.2, -1.5, 4.4, 3.0, 1.4, "#000"), 2.6, 9.6, rot=-14)
                 + rr(5.9, 3.9, 6.6, 7.2, 2.0, "#000") + rr(13.7, 6.9, 4.0, 3.4, 1.7, "#000")
                 + rr(5.9, 12.4, 2.7, 2.6, 0.8, "#000") + rr(9.8, 12.4, 2.7, 2.6, 0.8, "#000"))
    cut = eye_h
    extra = ""
    if state == "attention":
        cut += badge_cut(14.8, 3.2, 3.8)
        extra = badge(14.8, 3.2, 2.6)
    defs = f'<mask id="{p}m" maskUnits="userSpaceOnUse" x="0" y="0" width="18" height="18"><rect width="18" height="18" fill="#fff"/>{cut}</mask>'
    return defs, f'<g mask="url(#{p}m)">{parts}</g>{extra}'


def f_tray():
    b = rr(0, 0, 16, 16, 3.6, PINE)
    b += g(rr(-1.9, -1.3, 3.8, 2.6, 1.2, JADE), 2.9, 8.6, rot=-14)
    b += rr(5, 3.4, 6, 6.4, 1.6, IVORY)
    b += rr(11.6, 6, 3.6, 3, 1.5, JADE)
    b += rr(5, 10.6, 2.5, 2.4, 0.7, MIST) + rr(8.5, 10.6, 2.5, 2.4, 0.7, MIST)
    b += circ(9.3, 5.6, 0.9, PINE)
    return b


def build_f():
    slug = "R3-F-assembly"
    m = circ(256, 256, 240, PINE) + g(assembly(), 256 - 0.78 * 281, 256 - 0.78 * 119, 0.78)
    write(slug, "mascot.svg", svg(512, 512, m))
    write(slug, "mark.svg", svg(512, 512, f_mark()))
    lock = g(f_mark(), 8, 8, 0.28) + f'<text x="176" y="107" font-family="{FONT}" font-weight="700" font-size="92" letter-spacing="-1" fill="{PINE}">Perry</text>'
    write(slug, "lockup.svg", svg(460, 160, lock))
    bdefs, bbody = squircle_bg("#22524A", PINE, "fbg")
    write(slug, "app-icon.svg", svg(1024, 1024, bbody + g(assembly(), 138, 512 - 1.45 * 119, 1.45), defs=bdefs))
    states(slug, f_glyph)
    write(slug, "tray-windows.svg", svg(16, 16, f_tray()))


# ───────────────────────── shared: states + previews ─────────────────────────

def states(slug, fn):
    d, b = fn("idle", "i")
    write(slug, "menubar.svg", svg(18, 18, b, defs=d))
    defs, body = "", ""
    for i, st in enumerate(["idle", "active", "attention"]):
        d, b = fn(st, "s%d" % i)
        defs += d
        body += g(b, i * 24, 0)
    write(slug, "menubar-states.svg", svg(66, 18, body, defs=defs))


def render(src, dst, w=None, h=None, zoom=None):
    cmd = [RSVG, src, "-o", dst]
    if w: cmd += ["-w", str(w)]
    if h: cmd += ["-h", str(h)]
    if zoom: cmd += ["-z", str(zoom)]
    subprocess.run(cmd, check=True)
    return Image.open(dst).convert("RGBA")


def tint(img, rgb):
    out = Image.new("RGBA", img.size, rgb + (0,))
    out.putalpha(img.split()[3])
    return out


def font(sz):
    for p in ["/System/Library/Fonts/SFNS.ttf", "/System/Library/Fonts/Helvetica.ttc"]:
        try:
            return ImageFont.truetype(p, sz)
        except Exception:
            pass
    return ImageFont.load_default()


def sheet(slug):
    d = os.path.join(OUT, slug)
    pv = os.path.join(d, "preview")
    R = lambda n, o, **k: render(os.path.join(d, n), os.path.join(pv, o), **k)
    mascot = R("mascot.svg", "mascot-512.png", w=512)
    icon = R("app-icon.svg", "app-icon-512.png", w=512)
    icons = [R("app-icon.svg", f"app-icon-{s}.png", w=s) for s in (128, 64, 32, 16)]
    mark = R("mark.svg", "mark-512.png", w=512)
    lock = R("lockup.svg", "lockup.png", zoom=2)
    mb18 = R("menubar.svg", "menubar-18.png", w=18)
    mb36 = R("menubar.svg", "menubar-36.png", w=36)
    st1 = R("menubar-states.svg", "menubar-states-66x18.png", w=66)
    st2 = R("menubar-states.svg", "menubar-states-132x36.png", w=132)
    st8 = R("menubar-states.svg", "menubar-states-zoom.png", w=528)
    t16 = R("tray-windows.svg", "tray-16.png", w=16)
    t32 = R("tray-windows.svg", "tray-32.png", w=32)
    t128 = R("tray-windows.svg", "tray-128.png", w=128)

    W, H = 1840, 1000
    S = Image.new("RGBA", (W, H), "#FFFFFF")
    dr = ImageDraw.Draw(S)
    dr.text((24, 14), slug, fill="#222", font=font(26))
    S.alpha_composite(mascot, (24, 60))
    S.alpha_composite(icon, (560, 60))
    S.alpha_composite(mark.resize((300, 300), Image.LANCZOS), (1100, 60))
    S.alpha_composite(lock.resize((lock.width * 3 // 4, lock.height * 3 // 4), Image.LANCZOS), (1100, 380))
    # dark tile for mark
    dk = Image.new("RGBA", (300, 300), "#1E1E20")
    dk.alpha_composite(mark.resize((240, 240), Image.LANCZOS), (30, 30))
    S.alpha_composite(dk, (1440, 60))
    x = 1400
    for im in icons:
        S.alpha_composite(im, (x, 650)); x += im.width + 18
    # menubar strips
    y = 610
    for bgc, fg in (("#E9E9EB", (0, 0, 0)), ("#262628", (255, 255, 255))):
        strip = Image.new("RGBA", (880, 170), bgc)
        strip.alpha_composite(tint(st8, fg), (20, 13))
        strip.alpha_composite(tint(st2, fg), (580, 20))
        strip.alpha_composite(tint(st1, fg), (580, 80))
        strip.alpha_composite(tint(mb36, fg), (740, 20))
        strip.alpha_composite(tint(mb18, fg), (740, 80))
        S.alpha_composite(strip, (24, y)); y += 186
    y = 610
    for bgc in ("#F3F3F3", "#202020"):
        strip = Image.new("RGBA", (400, 170), bgc)
        strip.alpha_composite(t128, (20, 21))
        strip.alpha_composite(t32, (190, 40))
        strip.alpha_composite(t16, (250, 48))
        strip.alpha_composite(t16.resize((64, 64), Image.NEAREST), (300, 40))
        S.alpha_composite(strip, (940, y)); y += 186
    dr.text((24, 584), "menu bar template: idle / active / attention (8x, 2x, 1x)", fill="#666", font=font(16))
    dr.text((940, 584), "Windows tray 16 px (8x, 2x, 1x, 1x nearest)", fill="#666", font=font(16))
    S.convert("RGB").save(os.path.join(pv, "sheet.png"))
    return S


def main():
    build_d(); build_e(); build_f()
    sheets = [sheet(s) for s in ("R3-D-artisan", "R3-E-puggle", "R3-F-assembly")]
    ov = Image.new("RGB", (1840 // 2, 1500), "#FFFFFF")
    for i, s in enumerate(sheets):
        ov.paste(s.convert("RGB").resize((920, 500), Image.LANCZOS), (0, i * 500))
    ov.save(os.path.join(OUT, "overview-b.png"))


if __name__ == "__main__":
    main()

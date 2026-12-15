#!/usr/bin/env python3
"""Round 3 team A generator: writes SVGs + previews into design/concepts-r3/."""
import math, os, subprocess
from PIL import Image, ImageDraw, ImageFont

ROOT = str(__import__("pathlib").Path(__file__).resolve().parents[1])
RSVG = '/opt/homebrew/bin/rsvg-convert'

COCOA, COCOA_D, COCOA_L = '#6B4A3A', '#54392D', '#8A6350'
CREAM, SLATE, SLATE_L = '#F1E6D6', '#2F3640', '#4B5563'
JADE, JADE_D, JADE_L = '#78B4A0', '#5E9C88', '#A6D0C1'
PINE, MIST, MIST_D, IVORY = '#183E38', '#BECCC3', '#A3B5AB', '#EAEBDE'
EYE = '#1D1715'
FONT = "'SF Pro Rounded','.SF NS Rounded',ui-rounded,'Nunito','Segoe UI Variable Display','Segoe UI',system-ui,sans-serif"


def n(v):
    return ('%.2f' % v).rstrip('0').rstrip('.')


def rr(x, y, w, h, r):
    return (f"M{n(x+r)},{n(y)}h{n(w-2*r)}a{n(r)},{n(r)} 0 0 1 {n(r)},{n(r)}v{n(h-2*r)}"
            f"a{n(r)},{n(r)} 0 0 1 -{n(r)},{n(r)}h-{n(w-2*r)}a{n(r)},{n(r)} 0 0 1 -{n(r)},-{n(r)}"
            f"v-{n(h-2*r)}a{n(r)},{n(r)} 0 0 1 {n(r)},-{n(r)}z")


def cp(cx, cy, r):
    return f"M{n(cx-r)},{n(cy)}a{n(r)},{n(r)} 0 1 0 {n(2*r)},0a{n(r)},{n(r)} 0 1 0 -{n(2*r)},0z"


def arc(cx, cy, r, mid, half):
    a0, a1 = math.radians(mid - half), math.radians(mid + half)
    x0, y0 = cx + r * math.cos(a0), cy + r * math.sin(a0)
    x1, y1 = cx + r * math.cos(a1), cy + r * math.sin(a1)
    return f"M{n(x0)},{n(y0)}A{n(r)},{n(r)} 0 0 1 {n(x1)},{n(y1)}"


def svg(w, h, body, vb=None):
    vb = vb or f"0 0 {w} {h}"
    return (f'<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="{vb}">\n'
            f'{body}\n</svg>\n')


def eye(cx, cy, r, col=EYE, hl='#FFFFFF'):
    return (f'<circle cx="{n(cx)}" cy="{n(cy)}" r="{n(r)}" fill="{col}"/>'
            f'<circle cx="{n(cx-r*0.32)}" cy="{n(cy-r*0.34)}" r="{n(r*0.3)}" fill="{hl}"/>')


def write(slug, name, content):
    d = os.path.join(ROOT, slug)
    os.makedirs(os.path.join(d, 'preview'), exist_ok=True)
    with open(os.path.join(d, name), 'w') as f:
        f.write(content)


def badge_wrap(inner, mid, bx=15.2, by=2.8):
    """Attention: knock a ring out of the glyph and add a dot badge."""
    return (f'<mask id="{mid}" maskUnits="userSpaceOnUse" x="0" y="0" width="18" height="18">'
            f'<rect width="18" height="18" fill="#fff"/><circle cx="{bx}" cy="{by}" r="3.9" fill="#000"/></mask>'
            f'<g mask="url(#{mid})">{inner}</g><circle cx="{bx}" cy="{by}" r="2.6"/>')


def states(cells):
    out = []
    for i, c in enumerate(cells):
        out.append(f'<g transform="translate({i*24} 0)">{c}</g>')
    return svg(66, 18, '<g fill="#000">' + '\n'.join(out) + '</g>')


# ───────────────────────────── R3-A topside ─────────────────────────────
def a_art():
    """Top-down platypus = computer mouse. 512 box, bill up."""
    feet = ''
    for (cx, cy, rot) in [(138, 236, -32), (374, 236, 32), (134, 366, 28), (378, 366, -28)]:
        toes = ''.join(f'<circle cx="{cx+dx}" cy="{cy-24}" r="13" fill="{SLATE}"/>' for dx in (-22, 0, 22)) if cy < 300 else \
               ''.join(f'<circle cx="{cx+dx}" cy="{cy+24}" r="13" fill="{SLATE}"/>' for dx in (-22, 0, 22))
        feet += (f'<g transform="rotate({rot} {cx} {cy})">'
                 f'<rect x="{cx-36}" y="{cy-26}" width="72" height="52" rx="24" fill="{SLATE}"/>{toes}</g>')
    return f'''<rect x="206" y="376" width="100" height="112" rx="44" fill="{COCOA_D}" transform="rotate(-10 256 392)"/>
{feet}
<rect x="132" y="150" width="248" height="266" rx="116" fill="{COCOA}"/>
<rect x="152" y="56" width="208" height="166" rx="72" fill="{SLATE}"/>
<rect x="252.5" y="56" width="7" height="84" rx="3.5" fill="{SLATE_L}"/>
<rect x="243" y="86" width="26" height="48" rx="13" fill="{JADE}"/>
{eye(182, 232, 28)}{eye(330, 232, 28)}'''


def a_glyph(wag=0, ticks=False):
    """Mouse silhouette from above: bill = button zone, body = palm rest, feet + paddle tail."""
    bill = rr(4.6, 0.3, 8.8, 6.0, 2.9) + rr(8.55, 0.3, 0.9, 3.0, 0.1)
    g = (f'<path fill-rule="evenodd" d="{bill}"/><path d="{rr(4.6, 7.5, 8.8, 7.3, 3.7)}"/>'
         f'<rect x="2.2" y="7.4" width="3.4" height="2.6" rx="1.3" transform="rotate(-28 3.9 8.7)"/>'
         f'<rect x="12.4" y="7.4" width="3.4" height="2.6" rx="1.3" transform="rotate(28 14.1 8.7)"/>'
         f'<rect x="2.2" y="12" width="3.4" height="2.6" rx="1.3" transform="rotate(28 3.9 13.3)"/>'
         f'<rect x="12.4" y="12" width="3.4" height="2.6" rx="1.3" transform="rotate(-28 14.1 13.3)"/>'
         f'<rect x="7.2" y="14" width="3.6" height="3.9" rx="1.6" transform="rotate({wag} 9 14.4)"/>')
    if ticks:
        g += ('<g fill="none" stroke="#000" stroke-width="1.5" stroke-linecap="round">'
              '<path d="M2.4,1.1L3.2,2.5"/><path d="M0.9,4.3L2.5,4.6"/>'
              '<path d="M15.6,1.1L14.8,2.5"/><path d="M17.1,4.3L15.5,4.6"/></g>')
    return g


def build_a():
    s = 'R3-A-topside'
    art = a_art()
    write(s, 'mascot.svg', svg(512, 512,
          f'<rect x="16" y="16" width="480" height="480" rx="112" fill="{JADE}"/>'
          f'<g transform="translate(256 256) scale(0.9) translate(-256 -262)">'
          f'<g transform="translate(0 12)" opacity="0.5"><rect x="132" y="150" width="248" height="266" rx="116" fill="{JADE_D}"/>'
          f'<rect x="152" y="56" width="208" height="166" rx="72" fill="{JADE_D}"/></g>{art}</g>'))
    write(s, 'mark.svg', svg(256, 256, f'<g transform="translate(128 128) scale(0.5) translate(-256 -268)">{art}</g>'))
    write(s, 'lockup.svg', svg(640, 200,
          f'<g transform="translate(100 100) scale(0.375) translate(-256 -268)">{art}</g>'
          f'<text x="204" y="136" font-family="{FONT}" font-weight="700" font-size="108" letter-spacing="-1" fill="{SLATE}">Perry</text>'))
    write(s, 'app-icon.svg', svg(1024, 1024,
          f'<rect x="100" y="100" width="824" height="824" rx="185" fill="{JADE}"/>'
          f'<g transform="translate(512 516) scale(1.86) translate(-256 -262)">'
          f'<g transform="translate(0 10)"><rect x="132" y="150" width="248" height="266" rx="116" fill="{JADE_D}"/>'
          f'<rect x="152" y="56" width="208" height="166" rx="72" fill="{JADE_D}"/></g>{art}</g>'))
    write(s, 'menubar.svg', svg(18, 18, f'<g fill="#000">{a_glyph()}</g>'))
    write(s, 'menubar-states.svg', states([
        a_glyph(), a_glyph(ticks=True), badge_wrap(a_glyph(), 'ab', 15.4, 2.6)]))
    # tray: light halo so it survives dark taskbars, colour fills
    k = 16 / 18
    foot = lambda x, y, r: f'<rect x="{x}" y="{y}" width="3.4" height="2.6" rx="1.3" fill="{SLATE}" transform="rotate({r} {x+1.7} {y+1.3})"/>'
    shapes = (f'<rect x="7.2" y="14" width="3.6" height="3.6" rx="1.6" fill="{COCOA_D}"/>'
              + foot(2.2, 7.4, -28) + foot(12.4, 7.4, 28) + foot(2.2, 12, 28) + foot(12.4, 12, -28) +
              f'<path d="{rr(4.6, 6.6, 8.8, 8.2, 3.7)}" fill="{COCOA_L}"/>'
              f'<path d="{rr(4.6, 0.6, 8.8, 6.4, 2.9)}" fill="{SLATE}"/>')
    halo = shapes.replace('fill="', 'stroke-width="1.5" stroke="' + CREAM + '" fill="')
    write(s, 'tray-windows.svg', svg(16, 16,
          f'<g transform="scale({n(k)})">{halo}{shapes}'
          f'<rect x="8.3" y="1.6" width="1.4" height="2.8" rx="0.7" fill="{JADE}"/>'
          f'<circle cx="6.1" cy="7.7" r="1.15" fill="{EYE}"/><circle cx="11.9" cy="7.7" r="1.15" fill="{EYE}"/></g>'))


# ───────────────────────────── R3-B sixth sense ─────────────────────────────
B_C = (347.7, 264.4)  # arc centre on the bill axis
B_ROT = -20


def b_arcs(col, count=3, width=13):
    spec = [(94, 30), (120, 22), (146, 16)][:count]
    return ''.join(f'<path d="{arc(B_C[0], B_C[1], r, B_ROT, h)}" fill="none" stroke="{col}" '
                   f'stroke-width="{width}" stroke-linecap="round"/>' for r, h in spec)


def b_art(arcs=True):
    return f'''<rect x="30" y="350" width="132" height="64" rx="32" fill="{JADE}" transform="rotate(-16 100 382)"/>
<rect x="96" y="172" width="232" height="258" rx="108" fill="{MIST}"/>
<ellipse cx="216" cy="366" rx="66" ry="52" fill="{IVORY}"/>
<rect x="132" y="408" width="66" height="42" rx="19" fill="{JADE}"/><rect x="218" y="408" width="66" height="42" rx="19" fill="{JADE}"/>
<rect x="286" y="330" width="34" height="62" rx="17" fill="{MIST_D}" transform="rotate(-24 303 340)"/>
<circle cx="150" cy="286" r="15" fill="{JADE_L}"/>
{eye(190, 236, 23, PINE, IVORY)}{eye(264, 236, 23, PINE, IVORY)}
<g transform="rotate({B_ROT} 250 300)"><path d="M232,272L384,258a42,42 0 0 1 0,84L232,328a28,28 0 0 1 0,-56z" fill="{JADE}"/>
<circle cx="392" cy="286" r="6.5" fill="{JADE_D}"/></g>
{b_arcs(JADE) if arcs else ''}'''


def b_glyph(count=3):
    head = rr(0.6, 6.4, 7.8, 9.0, 3.5) + cp(4.5, 9.5, 1.05)
    g = (f'<path fill-rule="evenodd" d="{head}"/>'
         f'<path d="M5.6,12.7L10.2,11" stroke="#000" stroke-width="3.6" stroke-linecap="round" fill="none"/>')
    for r, h in [(5.4, 36), (7.7, 27), (10.0, 21)][:count]:
        g += f'<path d="{arc(7.3, 12.1, r, -20, h)}" fill="none" stroke="#000" stroke-width="1.5" stroke-linecap="round"/>'
    return g


def build_b():
    s = 'R3-B-sixth-sense'
    art = b_art()
    T = 'translate(-5 -56)'
    write(s, 'mascot.svg', svg(512, 512,
          f'<rect x="16" y="16" width="480" height="480" rx="112" fill="{PINE}"/><g transform="{T}">{art}</g>'))
    # mark: bust in a pine badge
    write(s, 'mark.svg', svg(256, 256,
          f'<clipPath id="bm"><rect x="8" y="8" width="240" height="240" rx="58"/></clipPath>'
          f'<rect x="8" y="8" width="240" height="240" rx="58" fill="{PINE}"/>'
          f'<g clip-path="url(#bm)"><g transform="translate(128 150) scale(0.62) translate(-262 -290)">{art}</g></g>'))
    write(s, 'lockup.svg', svg(640, 200,
          f'<clipPath id="bl"><rect x="20" y="20" width="160" height="160" rx="40"/></clipPath>'
          f'<rect x="20" y="20" width="160" height="160" rx="40" fill="{PINE}"/>'
          f'<g clip-path="url(#bl)"><g transform="translate(100 114) scale(0.41) translate(-262 -290)">{art}</g></g>'
          f'<text x="212" y="136" font-family="{FONT}" font-weight="700" font-size="108" letter-spacing="-1" fill="{PINE}">Perry</text>'))
    write(s, 'app-icon.svg', svg(1024, 1024,
          f'<rect x="100" y="100" width="824" height="824" rx="185" fill="{PINE}"/>'
          f'<g transform="translate(512 528) scale(1.74) translate(-258 -312)">{art}</g>'))
    write(s, 'menubar.svg', svg(18, 18, f'<g fill="#000">{b_glyph(3)}</g>'))
    write(s, 'menubar-states.svg', states([b_glyph(1), b_glyph(3), b_glyph(0) + '<circle cx="14.4" cy="4.6" r="2.6"/>']))
    k = 16 / 18
    write(s, 'tray-windows.svg', svg(16, 16,
          f'<g transform="scale({n(k)})">'
          f'<path d="{rr(0.9, 6.6, 7.8, 9.0, 3.5)}" fill="{MIST}" stroke="{PINE}" stroke-width="1"/>'
          f'<path d="M5.8,12.8L10.2,11.2" stroke="{PINE}" stroke-width="5.2" stroke-linecap="round"/>'
          f'<path d="M5.8,12.8L10.2,11.2" stroke="{JADE}" stroke-width="3.4" stroke-linecap="round"/>'
          f'<circle cx="4.7" cy="9.6" r="1.15" fill="{PINE}"/>'
          f'<path d="{arc(7.3, 12.1, 6.6, -20, 34)}" fill="none" stroke="{JADE}" stroke-width="1.8" stroke-linecap="round"/>'
          f'<path d="{arc(7.3, 12.1, 9.6, -20, 24)}" fill="none" stroke="{JADE}" stroke-width="1.8" stroke-linecap="round"/></g>'))


# ───────────────────────────── R3-C peekaboo ─────────────────────────────
C_WATER = 306
C_TINT = '#6F8E7C'
C_TINT_D = '#5C7A6C'


def c_above():
    """Everything that sits in air (drawn before the water volume)."""
    return f'''<rect x="368" y="196" width="76" height="150" rx="36" fill="{COCOA_D}" transform="rotate(22 406 300)"/>
<rect x="146" y="112" width="220" height="300" rx="106" fill="{COCOA}"/>
{eye(206, 190, 25)}{eye(306, 190, 25)}
<rect x="118" y="222" width="276" height="88" rx="44" fill="{SLATE}"/>
<circle cx="228" cy="250" r="7.5" fill="{SLATE_L}"/><circle cx="284" cy="250" r="7.5" fill="{SLATE_L}"/>'''


def c_below():
    """Seen through the water (drawn after the water volume)."""
    return f'''<ellipse cx="256" cy="{C_WATER}" rx="196" ry="20" fill="{JADE_L}"/>
<path d="M146,{C_WATER}h220v52a106,106 0 0 1 -106,106h-8a106,106 0 0 1 -106,-106z" fill="{C_TINT}"/>
<path d="M118,{C_WATER}h276a44,44 0 0 1 -44,4h-188a44,44 0 0 1 -44,-4z" fill="{C_TINT_D}"/>
<rect x="150" y="440" width="70" height="40" rx="19" fill="{C_TINT_D}"/><rect x="292" y="440" width="70" height="40" rx="19" fill="{C_TINT_D}"/>
<circle cx="86" cy="372" r="15" fill="{JADE_L}"/><circle cx="112" cy="416" r="9" fill="{JADE_L}"/><circle cx="430" cy="392" r="11" fill="{JADE_L}"/>'''


def c_scene(x, y, w, h, r, T, cid, sky=CREAM):
    """Squircle with sky + water volume; character placed with transform T (512 space)."""
    return (f'<clipPath id="{cid}"><rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{r}"/></clipPath>'
            f'<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{r}" fill="{sky}"/>'
            f'<g transform="{T}">{c_above()}</g>'
            f'<g clip-path="url(#{cid})"><g transform="{T}">'
            f'<rect x="-2000" y="{C_WATER}" width="5000" height="3000" fill="{JADE}"/>{c_below()}</g></g>')


def c_head_glyph(top):
    """Peeking head: dome + eyes + bill. `top` = y of dome top."""
    cy = top + 6
    dome = f"M3,{n(cy+0.7)}V{n(cy)}A6,6 0 0 1 15,{n(cy)}V{n(cy+0.7)}z" + cp(6.5, cy - 1.0, 1.15) + cp(11.5, cy - 1.0, 1.15)
    return f'<path fill-rule="evenodd" d="{dome}"/><path d="{rr(0.8, cy+1.8, 16.4, 4.5, 2.25)}"/>'


def c_idle():
    return c_head_glyph(5.4)


def c_active():
    return ('<g fill="none" stroke="#000" stroke-width="1.5" stroke-linecap="round">'
            '<ellipse cx="9" cy="14.6" rx="7.2" ry="2.4"/>'
            '<path d="M6.3,14.9a2.7,0.9 0 0 0 5.4,0"/>'
            '<circle cx="7" cy="8.6" r="1.9"/><circle cx="11.7" cy="5.2" r="1.3"/></g>'
            '<circle cx="8.3" cy="2.6" r="0.9"/>')


def c_attention():
    body = f'<path d="{rr(4.3, 13.9, 9.4, 6, 1.5)}"/>'
    return badge_wrap(c_head_glyph(1.2) + body, 'cb', 15.3, 2.7)


def c_mark_art():
    """Peeking head over a block of water, 256 box."""
    return (f'<rect x="78" y="34" width="100" height="150" rx="50" fill="{COCOA}"/>'
            f'{eye(107, 76, 12.5)}{eye(149, 76, 12.5)}'
            f'<rect x="56" y="96" width="144" height="46" rx="23" fill="{SLATE}"/>'
            f'<circle cx="116" cy="111" r="4" fill="{SLATE_L}"/><circle cx="140" cy="111" r="4" fill="{SLATE_L}"/>'
            f'<rect x="22" y="148" width="212" height="84" rx="34" fill="{JADE}"/>'
            f'<ellipse cx="128" cy="150" rx="84" ry="9" fill="{JADE_L}" clip-path="url(#cmw)"/>'
            f'<clipPath id="cmw"><rect x="22" y="148" width="212" height="84" rx="34"/></clipPath>'
            f'<circle cx="62" cy="196" r="8" fill="{JADE_L}"/><circle cx="194" cy="204" r="5.5" fill="{JADE_L}"/>')


def build_c():
    s = 'R3-C-peekaboo'
    write(s, 'mascot.svg', svg(512, 512, c_scene(16, 16, 480, 480, 112, 'translate(0 -6)', 'cs')))
    write(s, 'mark.svg', svg(256, 256, c_mark_art()))
    write(s, 'lockup.svg', svg(640, 200,
          f'<g transform="translate(14 8) scale(0.72)">{c_mark_art()}</g>'
          f'<text x="212" y="136" font-family="{FONT}" font-weight="700" font-size="108" letter-spacing="-1" fill="{SLATE}">Perry</text>'))
    write(s, 'app-icon.svg', svg(1024, 1024,
          c_scene(100, 100, 824, 824, 185, 'translate(26 -62) scale(1.9)', 'ci')))
    write(s, 'menubar.svg', svg(18, 18, f'<g fill="#000">{c_idle()}</g>'))
    write(s, 'menubar-states.svg', states([c_idle(), c_active(), c_attention()]))
    write(s, 'tray-windows.svg', svg(16, 16,
          f'<path d="M3.4,9V6.4a4.6,4.6 0 0 1 9.2,0V9z" fill="{COCOA}" stroke="{CREAM}" stroke-width="1.2" paint-order="stroke"/>'
          f'<circle cx="6" cy="5.6" r="1.05" fill="{CREAM}"/><circle cx="10" cy="5.6" r="1.05" fill="{CREAM}"/>'
          f'<rect x="1.2" y="7.2" width="13.6" height="3.9" rx="1.95" fill="{SLATE}" stroke="{CREAM}" stroke-width="1.2" paint-order="stroke"/>'
          f'<rect x="0.5" y="10.4" width="15" height="5.1" rx="2" fill="{JADE}"/>'))


# ───────────────────────────── rendering ─────────────────────────────
def render(src, dst, w=None, h=None):
    cmd = [RSVG, src, '-o', dst]
    if w: cmd += ['-w', str(w)]
    if h: cmd += ['-h', str(h)]
    subprocess.run(cmd, check=True)
    return Image.open(dst).convert('RGBA')


def font(sz, bold=False):
    try:
        return ImageFont.truetype('/System/Library/Fonts/Helvetica.ttc', sz, index=1 if bold else 0)
    except Exception:
        return ImageFont.load_default()


def tint(img, rgb):
    out = Image.new('RGBA', img.size, rgb + (0,))
    out.putalpha(img.getchannel('A'))
    return out


def sheet(slug, title, sub):
    d = os.path.join(ROOT, slug)
    p = os.path.join(d, 'preview')
    R = lambda name, out, w=None, h=None: render(os.path.join(d, name), os.path.join(p, out), w, h)
    W, H = 1440, 1330
    im = Image.new('RGBA', (W, H), '#F4F3EE')
    dr = ImageDraw.Draw(im)
    ink, grey = '#22262B', '#7A8088'
    dr.text((40, 22), title, font=font(30, True), fill=ink)
    dr.text((40, 60), sub, font=font(16), fill=grey)

    def panel(x, y, w, h, col):
        dr.rounded_rectangle((x, y, x + w, y + h), 14, fill=col)

    def lab(x, y, t):
        dr.text((x, y), t, font=font(13), fill=grey)

    y0 = 104
    lab(40, y0 - 18, 'mascot.svg  512 px')
    panel(40, y0, 512, 512, '#FFFFFF')
    im.alpha_composite(R('mascot.svg', 'mascot-512.png', 512), (40, y0))
    lab(590, y0 - 18, 'app-icon.svg  on light / dark')
    panel(590, y0, 400, 400, '#E9E9EC'); panel(1000, y0, 400, 400, '#1C1D20')
    ic = R('app-icon.svg', 'app-icon-512.png', 512)
    R('app-icon.svg', 'app-icon-1024.png', 1024)
    im.alpha_composite(ic.resize((384, 384), Image.LANCZOS), (598, y0 + 8))
    im.alpha_composite(ic.resize((384, 384), Image.LANCZOS), (1008, y0 + 8))
    panel(590, y0 + 412, 400, 100, '#E9E9EC'); panel(1000, y0 + 412, 400, 100, '#1C1D20')
    for bx in (590, 1000):
        x = bx + 24
        for sz in (64, 48, 32, 16):
            small = R('app-icon.svg', f'app-icon-{sz}.png', sz)
            im.alpha_composite(small, (x, y0 + 412 + (100 - sz) // 2))
            x += sz + 28
    y1 = y0 + 560
    lab(40, y1 - 18, 'lockup.svg')
    panel(40, y1, 620, 200, '#FFFFFF')
    im.alpha_composite(R('lockup.svg', 'lockup.png', 576), (62, y1 + 10))
    lab(700, y1 - 18, 'mark.svg  on white / dark / 48 / 24')
    panel(700, y1, 200, 200, '#FFFFFF'); panel(912, y1, 200, 200, '#1C1D20')
    mk = R('mark.svg', 'mark-256.png', 256)
    im.alpha_composite(mk.resize((176, 176), Image.LANCZOS), (712, y1 + 12))
    im.alpha_composite(mk.resize((176, 176), Image.LANCZOS), (924, y1 + 12))
    panel(1124, y1, 276, 200, '#FFFFFF')
    im.alpha_composite(R('mark.svg', 'mark-48.png', 48), (1150, y1 + 76))
    im.alpha_composite(R('mark.svg', 'mark-24.png', 24), (1220, y1 + 88))
    dr.rectangle((1262, y1 + 60, 1400 - 14, y1 + 140), fill='#1C1D20')
    im.alpha_composite(R('mark.svg', 'mark-48.png', 48), (1276, y1 + 76))
    im.alpha_composite(R('mark.svg', 'mark-24.png', 24), (1340, y1 + 88))

    y2 = y1 + 250
    lab(40, y2 - 18, 'menubar.svg + menubar-states.svg (idle, active, attention)  1x, 2x, 6x   light / dark menu bar')
    mb1 = R('menubar.svg', 'menubar-18.png', 18); mb2 = R('menubar.svg', 'menubar-36.png', 36)
    R('menubar.svg', 'menubar-144.png', 144)
    st1 = R('menubar-states.svg', 'menubar-states-66.png', 66)
    st2 = R('menubar-states.svg', 'menubar-states-132.png', 132)
    st6 = R('menubar-states.svg', 'menubar-states-396.png', 396)
    for bx, bar, fg in ((40, '#E6E6E8', (0, 0, 0)), (740, '#26272B', (255, 255, 255))):
        dr.rectangle((bx, y2, bx + 660, y2 + 24), fill=bar)
        im.alpha_composite(tint(mb1, fg), (bx + 20, y2 + 3))
        im.alpha_composite(tint(st1, fg), (bx + 70, y2 + 3))
        dr.rectangle((bx, y2 + 34, bx + 660, y2 + 82), fill=bar)
        im.alpha_composite(tint(mb2, fg), (bx + 20, y2 + 40))
        im.alpha_composite(tint(st2, fg), (bx + 90, y2 + 40))
        dr.rectangle((bx, y2 + 92, bx + 660, y2 + 224), fill=bar)
        im.alpha_composite(tint(st6, fg), (bx + 132, y2 + 104))
    y3 = y2 + 262
    lab(40, y3 - 18, 'tray-windows.svg  16 px (1x, 2x, 6x)   light / dark taskbar')
    t1 = R('tray-windows.svg', 'tray-16.png', 16); t2 = R('tray-windows.svg', 'tray-32.png', 32)
    t6 = R('tray-windows.svg', 'tray-96.png', 96)
    for bx, bar in ((40, '#F3F3F3'), (740, '#1F1F1F')):
        dr.rectangle((bx, y3, bx + 660, y3 + 116), fill=bar)
        im.alpha_composite(t1, (bx + 30, y3 + 50)); im.alpha_composite(t2, (bx + 80, y3 + 42))
        im.alpha_composite(t6, (bx + 150, y3 + 10))
        im.alpha_composite(t1.resize((96, 96), Image.NEAREST), (bx + 290, y3 + 10))
        im.alpha_composite(tint(mb1, (0, 0, 0) if bx == 40 else (255, 255, 255)).resize((108, 108), Image.NEAREST), (bx + 430, y3 + 4))
    lab(330, y3 + 120, '16 px nearest x6')
    lab(470, y3 + 120, 'menubar 18 px nearest x6')
    out = os.path.join(p, 'sheet.png')
    im.convert('RGB').save(out)
    return im.convert('RGB')


if __name__ == '__main__':
    build_a(); build_b(); build_c()
    sheets = [
        sheet('R3-A-topside', 'R3-A  Topside', 'Seen from above, the platypus is the mouse.  Cocoa palette on a jade mouse-mat.'),
        sheet('R3-B-sixth-sense', 'R3-B  Sixth sense', 'Bill raised, sensing the other computer.  Pine palette: mist body, jade bill.'),
        sheet('R3-C-peekaboo', 'R3-C  Peekaboo', 'Lives under the menu bar waterline.  Cocoa palette in jade water.'),
    ]
    W = sum(s.width for s in sheets) // 2 + 60
    ov = Image.new('RGB', (sheets[0].width // 2 * 3 + 80, sheets[0].height // 2 + 40), '#DAD9D3')
    x = 20
    for sh in sheets:
        ov.paste(sh.resize((sh.width // 2, sh.height // 2), Image.LANCZOS), (x, 20))
        x += sh.width // 2 + 20
    ov.save(os.path.join(ROOT, 'overview-a.png'))
    print('ok')

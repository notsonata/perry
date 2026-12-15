#!/usr/bin/env python3
"""Generates the round-2 Perry concept SVGs and their PNG previews.

Run from anywhere: python3 design/concepts-r2/_build/build.py
Needs rsvg-convert and Pillow. Output goes to design/concepts-r2/.
"""
import math
import subprocess
from pathlib import Path

from PIL import Image

ROOT = Path(__file__).resolve().parent.parent
RSVG = "/opt/homebrew/bin/rsvg-convert"

PINE = "#183E38"
PINE_L = "#1F4B44"   # near tile
PINE_D = "#12302B"   # far tile
JADE = "#78B4A0"
JADE_D = "#3A8873"   # jade for light grounds
MIST = "#BECCC3"
IVORY = "#EAEBDE"
INK = "#1B1F27"
FONT = "SF Pro Display, Inter, Helvetica Neue, Arial, sans-serif"


def f(v):
    return f"{v:.2f}".rstrip("0").rstrip(".")


class Tf:
    """Uniform scale + rotation (degrees, clockwise on screen) + translation."""

    def __init__(self, s=1.0, rot=0.0, tx=0.0, ty=0.0):
        self.s, self.tx, self.ty = s, tx, ty
        self.c, self.sn = math.cos(math.radians(rot)), math.sin(math.radians(rot))

    def p(self, x, y):
        return (
            f(self.tx + self.s * (x * self.c - y * self.sn))
            + " "
            + f(self.ty + self.s * (x * self.sn + y * self.c))
        )

    def r(self, v):
        return f(v * self.s)


# ---------------------------------------------------------------- shared shapes

TILE_L = "M27 8H46V88H27A19 19 0 0 1 8 69V27A19 19 0 0 1 27 8Z"
TILE_R = "M50 8H69A19 19 0 0 1 88 27V69A19 19 0 0 1 69 88H50Z"
MB_TILES = ("M4.5 1H8.5V17H4.5A3.5 3.5 0 0 1 1 13.5V4.5A3.5 3.5 0 0 1 4.5 1Z"
            "M9.5 1H13.5A3.5 3.5 0 0 1 17 4.5V13.5A3.5 3.5 0 0 1 13.5 17H9.5Z")
MB_CHIP = '<rect x="1" y="1" width="16" height="16" rx="4"/>'
TRAY_L = "M4.5 1H7.5V15H4.5A3.5 3.5 0 0 1 1 11.5V4.5A3.5 3.5 0 0 1 4.5 1Z"
TRAY_R = "M8.5 1H11.5A3.5 3.5 0 0 1 15 4.5V11.5A3.5 3.5 0 0 1 11.5 15H8.5Z"
TRAY_TL, TRAY_TR = "#2B6B5E", "#1D4F45"


def billed_pointer(t, gap=2.2, yb=-8.0, r=7.0, apex=-44.0, sag=16.0,
                   wing=22.0, wing_y=32.0, notch=13.0):
    """Kite pointer (tip up in local space) whose rounded tip is a bill.

    The outline stays a plain arrow: straight sides from the wings towards
    `apex`, rounded off with radius `r`. A curved crease at `yb` separates the
    bill from the body. Returns (body_path, bill_path)."""
    k = wing / (wing_y - apex)
    sin_a = k / math.sqrt(1 + k * k)
    cos_a = 1 / math.sqrt(1 + k * k)
    cy = apex + r / sin_a
    tx_, ty_ = r * cos_a, cy - r * sin_a
    wb = (yb - apex) * k
    bill = (
        f"M{t.p(-wb, yb)}A{t.r(sag)} {t.r(sag)} 0 0 0 {t.p(wb, yb)}"
        f"L{t.p(tx_, ty_)}A{t.r(r)} {t.r(r)} 0 0 0 {t.p(-tx_, ty_)}Z"
    )
    w2 = (yb + gap - apex) * k
    body = (
        f"M{t.p(-w2, yb + gap)}A{t.r(sag)} {t.r(sag)} 0 0 0 {t.p(w2, yb + gap)}"
        f"L{t.p(wing, wing_y)}L{t.p(0, notch)}L{t.p(-wing, wing_y)}Z"
    )
    return body, bill


def footprint(t, toes=(-42, -14, 14, 42), R=46.0, valley=25.0, apex=22.0):
    """Webbed print (toes up in local space): a fan of four toes from one heel.

    The path is meant to be drawn with a same-colour round-join stroke."""
    def pol(r, a):
        return (r * math.sin(math.radians(a)), apex - r * math.cos(math.radians(a)))

    d = f"M{t.p(0, apex)}L{t.p(*pol(R, toes[0]))}"
    for a, b in zip(toes, toes[1:]):
        d += f"Q{t.p(*pol(valley, (a + b) / 2))} {t.p(*pol(R, b))}"
    return d + "Z"


def svg(w, h, title, body, vb=None):
    vb = vb or f"0 0 {w} {h}"
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{vb}" width="{w}" height="{h}">\n'
        f"  <title>{title}</title>\n{body.rstrip()}\n</svg>\n"
    )


def app_icon(title, defs, inner, body_stops=("#22524A", "#163A34"), rim=".14"):
    return svg(1024, 1024, f"Perry app icon: {title}", f"""  <defs>
    <linearGradient id="body" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0" stop-color="{body_stops[0]}"/>
      <stop offset="1" stop-color="{body_stops[1]}"/>
    </linearGradient>
    <filter id="shadow" x="-10%" y="-10%" width="120%" height="125%">
      <feGaussianBlur in="SourceAlpha" stdDeviation="14"/>
      <feOffset dy="12"/>
      <feComponentTransfer><feFuncA type="linear" slope=".3"/></feComponentTransfer>
      <feMerge><feMergeNode/><feMergeNode in="SourceGraphic"/></feMerge>
    </filter>
    <clipPath id="sq"><rect x="100" y="100" width="824" height="824" rx="185"/></clipPath>
{defs.rstrip()}
  </defs>
  <rect x="100" y="100" width="824" height="824" rx="185" fill="url(#body)" filter="url(#shadow)"/>
{inner.rstrip()}
  <rect x="102" y="102" width="820" height="820" rx="183" fill="none" stroke="#fff" stroke-opacity="{rim}" stroke-width="4"/>""")


SEAM_DEFS = """    <linearGradient id="far" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0" stop-color="#17403A"/>
      <stop offset="1" stop-color="#0E2925"/>
    </linearGradient>"""
SEAM_BODY = """  <rect x="512" y="100" width="412" height="824" fill="url(#far)" clip-path="url(#sq)"/>
  <rect x="506" y="100" width="12" height="824" fill="#071613" fill-opacity=".7" clip-path="url(#sq)"/>"""
SEAM_STOPS = ("#2A6156", "#1C4A42")


def states(title, idle, active, attention=None):
    """idle/active are 18x18 fragments in pure black. Attention = idle with a badge."""
    att = attention or idle
    return svg(66, 18, f"Perry menu bar states (idle, active, attention): {title}", f"""  <g id="idle">
{idle}
  </g>
  <g id="active" transform="translate(24 0)">
{active}
  </g>
  <g id="attention" transform="translate(48 0)">
    <mask id="badge"><rect width="18" height="18" fill="#fff"/><circle cx="14.25" cy="14.25" r="4.5" fill="#000"/></mask>
    <g mask="url(#badge)">
{att}
    </g>
    <circle cx="14.25" cy="14.25" r="2.75"/>
  </g>""")


def lockup(title, mark_inner, text_fill=INK):
    return svg(290, 96, f"Perry lockup: {title}", mark_inner.rstrip() + f"""
  <text x="114" y="68" font-family="{FONT}" font-size="60" font-weight="600" letter-spacing="-1.5" fill="{text_fill}">Perry</text>""")


D = {}  # slug -> dict of file name -> svg text

# ------------------------------------------------------------ P1 bill-pointer
def p1():
    t = Tf(0.92, 48, 54.5, 41.5)
    body, bill = billed_pointer(t)
    mark = f"""  <path d="{TILE_L}" fill="{PINE_L}"/>
  <path d="{TILE_R}" fill="{PINE_D}"/>
  <path d="{body}" fill="{IVORY}"/>
  <path d="{bill}" fill="{JADE}"/>"""
    ta = Tf(0.92 * 8.5, 48, 104 + 54.5 * 8.5, 100 + 41.5 * 8.5)
    ab, abill = billed_pointer(ta)
    icon = app_icon("Bill pointer", SEAM_DEFS, SEAM_BODY + f"""
  <path d="{ab}" fill="#F1F2E7"/>
  <path d="{abill}" fill="#86C3AE"/>""", SEAM_STOPS)
    # menu bar, 18 px
    tm = Tf(0.235, 48, 11.3, 6.5)
    mb, mbill = billed_pointer(tm, gap=3.2, yb=-11, r=7.5, wing=24, wing_y=34, notch=16)
    idle = f"""    <path d="M9 1.5V3.25" stroke="#000" stroke-width="1.5" stroke-linecap="round"/>
    <path d="{mb}"/>
    <path d="{mbill}"/>"""
    tk = Tf(0.2, 48, 11, 6.9)
    kb, kbill = billed_pointer(tk, gap=4.2, yb=-11, r=7.5, wing=24, wing_y=34, notch=16)
    active = f"""    <mask id="p1k"><rect width="18" height="18" fill="#fff"/><path d="{kb}" fill="#000"/><path d="{kbill}" fill="#000"/></mask>
    <path mask="url(#p1k)" d="{MB_TILES}"/>"""
    tt = Tf(0.19, 48, 9.9, 6.1)
    trb, trbill = billed_pointer(tt, gap=4.2, yb=-11, r=7.5, wing=24, wing_y=34, notch=16)
    tray = f"""  <path d="{TRAY_L}" fill="{TRAY_TL}"/>
  <path d="{TRAY_R}" fill="{TRAY_TR}"/>
  <path d="{trb}" fill="#F4F5EC"/>
  <path d="{trbill}" fill="#9AD8C2"/>"""
    return dict(title="Bill pointer", mark=mark, icon=icon, idle=idle, active=active, tray=tray)


# -------------------------------------------------------------- P2 flat-foot
def p2():
    def print_parts(t, sw, slit_x, slit_w, c_left, c_right, uid):
        web = footprint(t)
        shape = f'<path d="{web}" stroke-width="{f(sw)}" stroke-linejoin="round"/>'
        l, r = slit_x - slit_w / 2, slit_x + slit_w / 2
        return f"""  <clipPath id="{uid}l"><rect x="-999" y="-999" width="{f(999 + l)}" height="2999"/></clipPath>
  <clipPath id="{uid}r"><rect x="{f(r)}" y="-999" width="2999" height="2999"/></clipPath>
  <g clip-path="url(#{uid}l)" fill="{c_left}" stroke="{c_left}">{shape}</g>
  <g clip-path="url(#{uid}r)" fill="{c_right}" stroke="{c_right}">{shape}</g>"""

    t = Tf(1.0, 12, 46.5, 54)
    mark = f"""  <path d="{TILE_L}" fill="{PINE_L}"/>
  <path d="{TILE_R}" fill="{PINE_D}"/>
{print_parts(t, 6.2, 48, 4, IVORY, JADE, 'm')}"""
    ta = Tf(8.5, 12, 104 + 46.5 * 8.5, 100 + 54 * 8.5)
    icon = app_icon("Flat foot", SEAM_DEFS, SEAM_BODY + "\n" +
                    print_parts(ta, 6.2 * 8.5, 512, 12, "#F1F2E7", "#86C3AE", 'a'), SEAM_STOPS)
    T3 = (-40, 0, 40)  # three toes at 16-18 px, four from 32 px up
    web = footprint(Tf(0.27, 12, 8.4, 9.7), toes=T3, valley=12)
    idle = f"""    <clipPath id="p2c"><path d="M0 0H8.5V18H0ZM9.5 0H18V18H9.5Z"/></clipPath>
    <path d="M9 1.25V2.25M9 15.75V16.75" stroke="#000" stroke-width="1.5" stroke-linecap="round"/>
    <path clip-path="url(#p2c)" d="{web}" stroke="#000" stroke-width="1.5" stroke-linejoin="round"/>"""
    web = footprint(Tf(0.215, 12, 8.5, 9.6), toes=T3, valley=12)
    active = f"""    <mask id="p2k"><rect width="18" height="18" fill="#fff"/><path d="{web}" fill="#000" stroke="#000" stroke-width="1.3" stroke-linejoin="round"/></mask>
    <path mask="url(#p2k)" d="{MB_TILES}"/>"""
    web = footprint(Tf(0.215, 12, 7.5, 8.6), toes=T3, valley=12)
    shape = f'<path d="{web}" stroke-width="1.2" stroke-linejoin="round"/>'
    tray = f"""  <path d="{TRAY_L}" fill="{TRAY_TL}"/>
  <path d="{TRAY_R}" fill="{TRAY_TR}"/>
  <clipPath id="tl"><rect width="7.5" height="16"/></clipPath>
  <clipPath id="tr"><rect x="8.5" width="7.5" height="16"/></clipPath>
  <g clip-path="url(#tl)" fill="#F4F5EC" stroke="#F4F5EC">{shape}</g>
  <g clip-path="url(#tr)" fill="#9AD8C2" stroke="#9AD8C2">{shape}</g>"""
    return dict(title="Flat foot", mark=mark, icon=icon, idle=idle, active=active, tray=tray)


# ------------------------------------------------------------ P3 platypus-p
P3_BODY = ("M16 11H40A21 21 0 0 1 40 53H29V79A6 6 0 0 1 23 85H8A6 6 0 0 1 8 73H16Z"
           "M42 24.5A5.5 5.5 0 0 0 42 35.5A5.5 5.5 0 0 0 42 24.5Z")
P3_BILL = "M65.17 38.5L80 44.5V50.5H58.27A26 26 0 0 0 65.17 38.5Z"  # drawn with a 5 px round-join stroke
P3_MB_BODY = ("M4.5 2H9A4.25 4.25 0 0 1 9 10.5H7V14.5A1.25 1.25 0 0 1 5.75 15.75H2.6A1.35 1.35 0 0 1 2.6 13.05H4.5Z"
              "M9.4 4.7A1.2 1.2 0 0 0 9.4 7.1A1.2 1.2 0 0 0 9.4 4.7Z")
P3_MB_BILL = "M14 7.4L16.4 8.6A1 1 0 0 1 17 9.5V9.6A.9 .9 0 0 1 16.1 10.5H11.9A5.15 5.15 0 0 0 14 7.4Z"


def p3():
    def m(body, bill):
        return (f'  <path fill-rule="evenodd" d="{P3_BODY}" fill="{body}"/>\n'
                f'  <path d="{P3_BILL}" fill="{bill}" stroke="{bill}" stroke-width="5" stroke-linejoin="round"/>')
    mark = m(PINE, JADE_D)
    mark_dark = m(IVORY, JADE)
    icon = app_icon("Platypus P", "", f"""  <g transform="translate(208 181) scale(6.9)">
  <path fill-rule="evenodd" d="{P3_BODY}" fill="#F1F2E7"/>
  <path d="{P3_BILL}" fill="#86C3AE" stroke="#86C3AE" stroke-width="5" stroke-linejoin="round"/>
  </g>""")
    idle = (f'    <path fill-rule="evenodd" d="{P3_MB_BODY}"/>\n'
            f'    <path d="{P3_MB_BILL}"/>')
    active = f"""    <mask id="p3k"><rect width="18" height="18" fill="#fff"/><g transform="translate(1.9 2.2) scale(.76)" fill="#000"><path fill-rule="evenodd" d="{P3_MB_BODY}"/><path d="{P3_MB_BILL}"/></g></mask>
    <g mask="url(#p3k)">{MB_CHIP}</g>"""
    tray = f"""  <rect x="1" y="1" width="14" height="14" rx="3.75" fill="#1F5248"/>
  <g transform="translate(1.5 1.8) scale(.69)">
  <path fill-rule="evenodd" d="{P3_MB_BODY}" fill="#F4F5EC"/>
  <path d="{P3_MB_BILL}" fill="#9AD8C2"/>
  </g>"""
    return dict(title="Platypus P", mark=mark, mark_dark=mark_dark, icon=icon, idle=idle, active=active, tray=tray)


# ------------------------------------------------------------ P4 keycap-bill
P4_CARET = '<rect x="21.5" y="25" width="7.5" height="36" rx="3.75"'
P4_BOWL = "M35.5 28.75H41a9.5 9.5 0 0 1 0 19H35.5"
P4_BILL = "M58.54 41L70 45.5V49.5H54.73A17.75 17.75 0 0 0 58.54 41Z"  # drawn with a 4 px round-join stroke


def p4():
    mark = f"""  <rect x="10" y="8" width="76" height="80" rx="19" fill="#0E2622"/>
  <rect x="15" y="11" width="66" height="64" rx="15" fill="#21524A"/>
  {P4_CARET} fill="{IVORY}"/>
  <path d="{P4_BOWL}" fill="none" stroke="{IVORY}" stroke-width="7.5" stroke-linecap="round"/>
  <path d="{P4_BILL}" fill="{JADE}" stroke="{JADE}" stroke-width="4" stroke-linejoin="round"/>"""
    icon = app_icon("Keycap bill", """    <linearGradient id="face" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0" stop-color="#F7F8EF"/>
      <stop offset="1" stop-color="#E4E6D6"/>
    </linearGradient>""", f"""  <rect x="136" y="122" width="752" height="716" rx="158" fill="url(#face)"/>
  <rect x="138" y="124" width="748" height="712" rx="156" fill="none" stroke="#fff" stroke-opacity=".7" stroke-width="4"/>
  <g transform="translate(-10 -1) scale(11)">
    {P4_CARET} fill="{PINE}"/>
    <path d="{P4_BOWL}" fill="none" stroke="{PINE}" stroke-width="7.5" stroke-linecap="round"/>
    <path d="{P4_BILL}" fill="{JADE_D}" stroke="{JADE_D}" stroke-width="4" stroke-linejoin="round"/>
  </g>""", ("#B9C8BE", "#93A69B"), ".35")
    key = ("M5 1H13A4 4 0 0 1 17 5V13A4 4 0 0 1 13 17H5A4 4 0 0 1 1 13V5A4 4 0 0 1 5 1Z"
           "M5.25 2.5H12.75A2.75 2.75 0 0 1 15.5 5.25V11.25A2.75 2.75 0 0 1 12.75 14H5.25A2.75 2.75 0 0 1 2.5 11.25V5.25A2.75 2.75 0 0 1 5.25 2.5Z")
    legend = ('<rect x="4" y="4.25" width="1.9" height="8" rx=".6"/>'
              '<path d="M7.3 5.2H8.4a1.9 1.9 0 0 1 0 3.8H7.3" fill="none" stroke="#000" stroke-width="1.9"/>'
              '<path d="M12 7.5H13.4A1.2 1.2 0 0 1 13.4 9.9H10.9A4 4 0 0 0 12 7.5Z"/>')
    idle = f'    <path fill-rule="evenodd" d="{key}"/>\n    {legend}'
    active = f"""    <mask id="p4k"><rect width="18" height="18" fill="#fff"/><g transform="translate(0 1)" fill="#000" stroke="#000" stroke-width="0">{legend}</g></mask>
    <rect x="1" y="2" width="16" height="15" rx="4" mask="url(#p4k)"/>"""
    tray = f"""  <rect x="1" y="1" width="14" height="14" rx="3.75" fill="#7FA295"/>
  <rect x="1" y="1" width="14" height="11.75" rx="3.5" fill="#F4F5EC"/>
  <rect x="3" y="3" width="1.9" height="7" rx=".6" fill="{PINE}"/>
  <path d="M6.3 3.95H7.4a1.6 1.6 0 0 1 0 3.2H6.3" fill="none" stroke="{PINE}" stroke-width="1.9"/>
  <path d="M10.8 5.7H12.3A1.2 1.2 0 0 1 12.3 8.1H9.7A3.6 3.6 0 0 0 10.8 5.7Z" fill="#2F8A72"/>"""
    return dict(title="Keycap bill", mark=mark, icon=icon, idle=idle, active=active, tray=tray)


# ----------------------------------------------------- P5 geometric-platypus
P5_BODY = ("M22 50A22 10 0 0 1 66 50A22 10 0 0 1 22 50Z"
           "M12 44H30V56H12A6 6 0 0 1 12 44Z"
           "M50.5 49A9.5 9.5 0 0 1 69.5 49A9.5 9.5 0 0 1 50.5 49Z"
           "M31 57.5H37A3 3 0 0 1 40 60.5V61.5A3 3 0 0 1 37 64.5H31A3 3 0 0 1 28 61.5V60.5A3 3 0 0 1 31 57.5Z"
           "M51 57.5H57A3 3 0 0 1 60 60.5V61.5A3 3 0 0 1 57 64.5H51A3 3 0 0 1 48 61.5V60.5A3 3 0 0 1 51 57.5Z")
P5_BILL = "M73.49 48.5L87 52V55.5H71.83A13.5 13.5 0 0 0 73.49 48.5Z"  # 4 px round-join stroke
# 18 px: one fused silhouette (separate parts read as a wrapped sweet)
P5_MB = ("M4.4 9A4.6 3.1 0 0 1 13.6 9A4.6 3.1 0 0 1 4.4 9Z"
         "M2.6 7.3H6V10.7H2.6A1.7 1.7 0 0 1 2.6 7.3Z"
         "M12 8.8H15.7A1.3 1.3 0 0 1 15.7 11.4H12Z"
         "M5.8 10.5H8.2V12.4A.8 .8 0 0 1 7.4 13.2H6.6A.8 .8 0 0 1 5.8 12.4Z"
         "M10 10.5H12.4V12.4A.8 .8 0 0 1 11.6 13.2H10.8A.8 .8 0 0 1 10 12.4Z")


def p5():
    def animal(body, bill, tail, eye):
        j = 'stroke-width="4" stroke-linejoin="round"'
        return (f'<path d="{P5_BODY}" fill="{body}"/>'
                f'<path d="{P5_BILL}" fill="{bill}" stroke="{bill}" {j}/><circle cx="61.5" cy="46" r="1.9" fill="{eye}"/>')

    def small(body, bill, tail):
        return f'<path d="{P5_MB}" fill="{body}"/>'
    mark = f"""  <path d="{TILE_L}" fill="{PINE_L}"/>
  <path d="{TILE_R}" fill="{PINE_D}"/>
  <g transform="translate(8.1 4.5) scale(.84)">{animal(IVORY, JADE, MIST, PINE)}</g>"""
    icon = app_icon("Geometric platypus", SEAM_DEFS, SEAM_BODY + f"""
  <g transform="translate(172.9 138.25) scale(7.14)">{animal('#F1F2E7', '#86C3AE', '#C7D4CB', PINE)}</g>""", SEAM_STOPS)
    idle = f"    {small('#000', '#000', '#000')}"
    active = f"""    <mask id="p5k"><rect width="18" height="18" fill="#fff"/><g transform="translate(1.35 1.1) scale(.85)">{small('#000', '#000', '#000')}</g></mask>
    <path mask="url(#p5k)" d="{MB_TILES}"/>"""
    tray = f"""  <path d="{TRAY_L}" fill="{TRAY_TL}"/>
  <path d="{TRAY_R}" fill="{TRAY_TR}"/>
  <g transform="translate(.2 -.6) scale(.86)">{small('#F4F5EC', '#9AD8C2', '#C7D4CB')}</g>"""
    return dict(title="Geometric platypus", mark=mark, icon=icon, idle=idle, active=active, tray=tray)


DIRS = [("P1-bill-pointer", p1), ("P2-flat-foot", p2), ("P3-platypus-p", p3),
        ("P4-keycap-bill", p4), ("P5-geometric-platypus", p5)]


# ------------------------------------------------------------------- output
def render(src, dst, w=None, h=None, zoom=None):
    cmd = [RSVG, str(src), "-o", str(dst)]
    if w:
        cmd += ["-w", str(w)]
    if h:
        cmd += ["-h", str(h)]
    if zoom:
        cmd += ["-z", str(zoom)]
    subprocess.run(cmd, check=True)


def tint(img, rgb):
    out = Image.new("RGBA", img.size, rgb + (0,))
    out.putalpha(img.getchannel("A"))
    return out


def paste(canvas, img, xy):
    canvas.alpha_composite(img.convert("RGBA"), xy)


def panel(canvas, box, colour, outline=None):
    from PIL import ImageDraw
    ImageDraw.Draw(canvas).rectangle(box, fill=colour, outline=outline)


def build_dir(slug, d):
    out = ROOT / slug
    pv = out / "preview"
    pv.mkdir(parents=True, exist_ok=True)
    t = d["title"]
    files = {
        "mark.svg": svg(96, 96, f"Perry mark: {t}", d["mark"]),
        "lockup.svg": lockup(t, d["mark"]),
        "app-icon.svg": d["icon"],
        "menubar.svg": svg(18, 18, f"Perry menu bar template icon: {t}", d["idle"]),
        "menubar-states.svg": states(t, d["idle"], d["active"], d.get("attention")),
        "tray-windows.svg": svg(16, 16, f"Perry Windows tray icon: {t}", d["tray"]),
    }
    if "mark_dark" in d:
        files["mark-dark.svg"] = svg(96, 96, f"Perry mark for dark grounds: {t}", d["mark_dark"])
        files["lockup-dark.svg"] = lockup(t, d["mark_dark"], "#F4F5F7")
    for name, text in files.items():
        (out / name).write_text(text)
    render(out / "app-icon.svg", pv / "app-icon-512.png", w=512)
    render(out / "app-icon.svg", pv / "app-icon-64.png", w=64)
    render(out / "app-icon.svg", pv / "app-icon-32.png", w=32)
    render(out / "mark.svg", pv / "mark-512.png", w=512)
    render(out / "lockup.svg", pv / "lockup.png", zoom=3)
    render(out / "menubar.svg", pv / "menubar-18.png", w=18)
    render(out / "menubar.svg", pv / "menubar-36.png", w=36)
    render(out / "menubar-states.svg", pv / "menubar-states-66x18.png", w=66)
    render(out / "menubar-states.svg", pv / "menubar-states-132x36.png", w=132)
    render(out / "tray-windows.svg", pv / "tray-16.png", w=16)
    render(out / "tray-windows.svg", pv / "tray-32.png", w=32)
    dark_mark = pv / "mark-dark-512.png"
    render(out / ("mark-dark.svg" if "mark_dark" in d else "mark.svg"), dark_mark, w=512)
    if "mark_dark" in d:
        render(out / "lockup-dark.svg", pv / "lockup-dark.png", zoom=3)

    # ---- sheet
    S = Image.new("RGBA", (1240, 800), (255, 255, 255, 255))
    op = lambda n: Image.open(pv / n).convert("RGBA")
    paste(S, op("app-icon-512.png").resize((280, 280), Image.LANCZOS), (20, 20))
    paste(S, op("app-icon-64.png"), (320, 20))
    paste(S, op("app-icon-32.png"), (320, 100))
    panel(S, (400, 20, 660, 280), (250, 250, 250, 255), (224, 224, 224, 255))
    paste(S, op("mark-512.png").resize((200, 200), Image.LANCZOS), (430, 50))
    panel(S, (670, 20, 930, 280), (30, 31, 34, 255))
    paste(S, Image.open(dark_mark).convert("RGBA").resize((200, 200), Image.LANCZOS), (700, 50))
    lk = op("lockup.png")
    paste(S, lk.resize((280, int(280 * lk.height / lk.width)), Image.LANCZOS), (945, 104))
    st1, st2 = op("menubar-states-66x18.png"), op("menubar-states-132x36.png")
    mb1 = op("menubar-18.png")
    for x0, bg, fg in ((10, (232, 232, 235, 255), (30, 30, 32)), (625, (38, 38, 42, 255), (255, 255, 255))):
        panel(S, (x0, 320, x0 + 605, 570), bg)
        paste(S, tint(st1, fg).resize((66 * 8, 18 * 8), Image.NEAREST), (x0 + 38, 336))
        paste(S, tint(st1, fg), (x0 + 30, 500))
        paste(S, tint(st2, fg), (x0 + 130, 491))
        paste(S, tint(mb1, fg), (x0 + 300, 500))
    t16, t32 = op("tray-16.png"), op("tray-32.png")
    for x0, bg in ((10, (243, 243, 243, 255)), (625, (32, 32, 32, 255))):
        panel(S, (x0, 590, x0 + 605, 790), bg)
        paste(S, t16.resize((144, 144), Image.NEAREST), (x0 + 38, 618))
        paste(S, t16, (x0 + 230, 678))
        paste(S, t32, (x0 + 280, 670))
        paste(S, t32.resize((144, 144), Image.LANCZOS), (x0 + 370, 618))
    S.convert("RGB").save(pv / "sheet.png")
    return pv, dark_mark


def overview(rows):
    H = 150
    O = Image.new("RGBA", (1000, H * len(rows)), (255, 255, 255, 255))
    for i, (pv, dark_mark) in enumerate(rows):
        y = i * H
        op = lambda n: Image.open(pv / n).convert("RGBA")
        paste(O, op("app-icon-512.png").resize((132, 132), Image.LANCZOS), (10, y + 9))
        paste(O, op("mark-512.png").resize((100, 100), Image.LANCZOS), (165, y + 25))
        lk = op("lockup.png")
        paste(O, lk.resize((200, int(200 * lk.height / lk.width)), Image.LANCZOS), (298, y + 42))
        st1, st2 = op("menubar-states-66x18.png"), op("menubar-states-132x36.png")
        for yy, bg, fg in ((y + 10, (232, 232, 235, 255), (30, 30, 32)), (y + 80, (38, 38, 42, 255), (255, 255, 255))):
            panel(O, (540, yy, 760, yy + 60), bg)
            paste(O, tint(st2, fg), (552, yy + 12))
            paste(O, tint(st1, fg), (690, yy + 21))
        t16, t32 = op("tray-16.png"), op("tray-32.png")
        for yy, bg in ((y + 10, (243, 243, 243, 255)), (y + 80, (32, 32, 32, 255))):
            panel(O, (780, yy, 880, yy + 60), bg, (224, 224, 224, 255) if bg[0] > 128 else None)
            paste(O, t32, (797, yy + 14))
            paste(O, t16, (847, yy + 22))
        paste(O, op("app-icon-64.png"), (905, y + 20))
        paste(O, op("app-icon-32.png"), (900, y + 96))
        paste(O, Image.open(dark_mark).convert("RGBA").resize((28, 28), Image.LANCZOS), (950, y + 98))
    O.convert("RGB").save(ROOT / "overview.png")


if __name__ == "__main__":
    rows = [build_dir(slug, fn()) for slug, fn in DIRS]
    overview(rows)
    print("ok")

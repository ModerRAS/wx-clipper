#!/usr/bin/env python3
"""Generate the wx-clipper Windows icon set with Pillow.

The artwork is drawn from vector-like geometry on a 256-unit design grid,
supersampled up to 8x, then area-reduced in premultiplied RGBA (no edge halos).
Small sizes (16/20/24/32 px) use simplified, slightly bolder micro masters so
the page and the scissors stay legible in the Windows system tray.

Run from anywhere:  python assets/generate_wx_clipper_icon.py
Only files inside assets/ are written.
"""
from __future__ import annotations

import io
import math
import struct
from dataclasses import dataclass, replace
from pathlib import Path

import numpy as np
from PIL import Image, ImageChops, ImageDraw, ImageFilter, ImageFont

ROOT = Path(__file__).resolve().parent
ICO_PATH = ROOT / 'wx-clipper.ico'
PNG_PATH = ROOT / 'wx-clipper-256.png'
PREVIEW_PATH = ROOT / 'tray-preview.png'
SIZES = (16, 20, 24, 32, 40, 48, 64, 128, 256)
BASE = 256

# ---------------------------------------------------------------------------
# Palette and reusable bar definitions (design-grid units)
# ---------------------------------------------------------------------------
INK = (15, 87, 95, 255)
JADE = (29, 136, 124, 242)
HONEY = (244, 176, 72, 255)
MIST = (24, 113, 108, 170)
VEIL = (24, 113, 108, 108)
GOLD_WARM = ((0.0, '#FFE59A'), (0.24, '#FFCB5C'), (0.5, '#F9AF3F'), (0.78, '#EB902B'), (1.0, '#D57520'))
GOLD_RICH = ((0.0, '#FFE08A'), (0.22, '#FFC44F'), (0.48, '#F7AA37'), (0.76, '#EA8A27'), (1.0, '#D16B1B'))

FULL_BARS = (
    (78.0, 58.0, 135.0, 70.0, 6.0, INK),
    (78.0, 83.0, 146.0, 94.0, 5.5, JADE),
    (78.0, 105.0, 125.0, 116.0, 5.5, HONEY),
    (78.0, 128.0, 145.0, 139.0, 5.5, MIST),
    (78.0, 150.0, 123.0, 161.0, 5.5, VEIL),
)
MEDIUM_BARS = (
    (77.5, 58.0, 137.0, 71.0, 6.5, INK),
    (77.5, 83.0, 143.0, 95.0, 6.0, JADE),
    (77.5, 106.0, 126.0, 118.0, 6.0, HONEY),
    (77.5, 130.0, 141.0, 141.0, 5.5, MIST),
)
COMPACT_BARS = (
    (77.5, 58.0, 139.0, 72.0, 7.0, INK),
    (77.5, 85.0, 132.0, 98.0, 6.5, JADE),
    (77.5, 111.0, 123.0, 124.0, 6.5, HONEY),
)


@dataclass(frozen=True)
class Profile:
    ss: int = 4
    tile_box: tuple[float, float, float, float] = (6.5, 6.5, 249.5, 249.5)
    tile_radius: float = 57.0
    # document
    page_box: tuple[float, float, float, float] = (58.0, 32.0, 124.0, 174.0)
    page_radius: float = 18.0
    fold: float = 38.0
    page_tilt: float = -5.0
    bars: tuple = FULL_BARS
    # scissors
    pivot: tuple[float, float] = (136.0, 131.0)
    angle: float = 140.0
    scissor_scale: float = 0.955
    ring_outer: tuple[float, float] = (31.0, 27.0)
    ring_inner: tuple[float, float] = (14.5, 11.5)
    handle_x: float = -66.0
    handle_y: float = 30.0
    hole_tilt: float = 22.0
    shank_width: float = 22.0
    shank_end: float = -8.0
    blade_x0: float = -12.0
    blade_x1: float = 90.0
    blade_tip_y: float = 25.0
    blade_tip_r: float = 3.0
    blade_w0: float = 12.5
    blade_w1: float = 2.8
    blade_taper: float = 0.72
    rivet_radius: float = 10.5
    scissor_shadow: tuple[float, float, float, float] = (1.0, 5.0, 4.6, 0.50)
    bevel: float = 1.6
    fold_colors: tuple = ('#FFE7AD', '#F7CF7B', '#E3A94E')
    gold_stops: tuple = ((0.0, '#FFEDB0'), (0.22, '#FFD46F'), (0.48, '#FAB64A'), (0.76, '#EC9533'), (1.0, '#D47A23'))


def hexrgb(h: str) -> tuple[int, int, int]:
    h = h.lstrip('#')
    return tuple(int(h[i:i + 2], 16) for i in (0, 2, 4))


def multipstop(t: np.ndarray, stops):
    out = np.empty(t.shape + (3,), dtype=np.float32)
    for i in range(len(stops) - 1):
        p0, c0 = stops[i]
        p1, c1 = stops[i + 1]
        last = i == len(stops) - 2
        sel = (t >= p0) & ((t <= p1) if last else (t < p1))
        f = ((t - p0) / max(p1 - p0, 1e-9))[..., None]
        for k in range(3):
            out[..., k] = np.where(sel, c0[k] + (c1[k] - c0[k]) * f[..., 0], out[..., k])
    out[t < stops[0][0]] = stops[0][1]
    out[t > stops[-1][0]] = stops[-1][1]
    return out


class Hi:
    'High-resolution drawing surface for the 256-unit design grid.'

    def __init__(self, ss: int):
        self.ss = ss
        self.N = BASE * ss
        self.U = float(ss)
        yy, xx = np.mgrid[0:self.N, 0:self.N].astype(np.float32)
        self.xx = (xx + 0.5) / self.U
        self.yy = (yy + 0.5) / self.U

    def mask(self) -> Image.Image:
        return Image.new('L', (self.N, self.N), 0)

    def rgba(self) -> Image.Image:
        return Image.new('RGBA', (self.N, self.N), (0, 0, 0, 0))

    def boxes(self, box):
        return [v * self.U for v in box]

    def poly(self, draw: ImageDraw.ImageDraw, pts, fill=255):
        draw.polygon([(x * self.U, y * self.U) for x, y in pts], fill=fill)

    def lin_img(self, p0, p1, stops) -> Image.Image:
        dx, dy = p1[0] - p0[0], p1[1] - p0[1]
        den = dx * dx + dy * dy
        t = ((self.xx - p0[0]) * dx + (self.yy - p0[1]) * dy) / den
        t = np.clip(t, 0.0, 1.0)
        parsed = []
        for pos, c in stops:
            c = hexrgb(c) if isinstance(c, str) else c
            parsed.append((pos, tuple(float(v) for v in c)))
        arr = multipstop(t, parsed)
        return Image.fromarray(np.clip(arr + 0.5, 0, 255).astype(np.uint8), 'RGB')

    def radial(self, cx, cy, rx, ry, power=2.0) -> np.ndarray:
        d = np.sqrt(((self.xx - cx) / rx) ** 2 + ((self.yy - cy) / ry) ** 2)
        return np.clip(1.0 - d, 0.0, 1.0) ** power


def tinted_overlay(h: Hi, alpha: Image.Image, rgb, opacity: float = 1.0) -> Image.Image:
    if opacity != 1.0:
        alpha = alpha.point(lambda v: int(v * opacity + 0.5))
    layer = Image.new('RGBA', (h.N, h.N), tuple(rgb) + (255,))
    layer.putalpha(alpha)
    return layer


def render_master(p: Profile) -> Image.Image:
    h = Hi(p.ss)
    W = h.N
    U = h.U

    # ------------------------------------------------------------------ tile
    x0, y0, x1, y1 = p.tile_box
    tile = h.mask()
    ImageDraw.Draw(tile).rounded_rectangle(h.boxes((x0, y0, x1, y1)), radius=p.tile_radius * U, fill=255)
    base = h.lin_img((24, 16), (226, 242), [
        (0.0, '#23B491'), (0.36, '#119182'), (0.72, '#0A646B'), (1.0, '#073F56'),
    ]).convert('RGBA')
    img = Image.new('RGBA', (W, W), (0, 0, 0, 0))
    img.paste(base, (0, 0), tile)
    # soft luminous dome behind the paper
    glow = h.radial(78, 48, 205, 170, 2.1)
    gmask = ImageChops.multiply(Image.fromarray((glow * 255).astype(np.uint8), 'L'), tile)
    img = Image.alpha_composite(img, tinted_overlay(h, gmask, hexrgb('#5CE0BB'), 0.42))
    # deep teal vessel shading toward the lower-right
    deep = h.radial(214, 250, 190, 135, 1.8)
    dmask = ImageChops.multiply(Image.fromarray((deep * 255).astype(np.uint8), 'L'), tile)
    img = Image.alpha_composite(img, tinted_overlay(h, dmask, (3, 29, 44), 0.55))
    # inset glass-like rim
    inset = h.mask()
    ImageDraw.Draw(inset).rounded_rectangle(h.boxes((x0 + 2.4, y0 + 2.4, x1 - 2.4, y1 - 2.4)), radius=(p.tile_radius - 2.4) * U, fill=255)
    rim = ImageChops.subtract(tile, inset)
    rim_paint = h.lin_img((20, 12), (220, 246), [
        (0.0, '#C8F9EA'), (0.36, '#66E2C8'), (0.68, '#176269'), (1.0, '#063345'),
    ]).convert('RGBA')
    rim_rgba = Image.composite(rim_paint, Image.new('RGBA', (W, W), (0, 0, 0, 0)), rim.point(lambda v: int(v * 0.64 + 0.5)))
    img = Image.alpha_composite(img, rim_rgba)

    # ---------------------------------------------------------------- page
    px, py, pw, ph = p.page_box
    center = (px + pw / 2.0, py + ph / 2.0)

    def rotate_layer(layer: Image.Image, angle: float) -> Image.Image:
        if abs(angle) < 1e-9:
            return layer
        return layer.rotate(angle, resample=Image.Resampling.BICUBIC, center=(center[0] * U, center[1] * U), fillcolor=0)

    pm = h.mask()
    pd = ImageDraw.Draw(pm)
    pd.rounded_rectangle(h.boxes((px, py, px + pw, py + ph)), radius=p.page_radius * U, fill=255)
    cut_corner = [(px + pw - p.fold + 0.4, py - 4.0), (px + pw + 4.0, py - 4.0), (px + pw + 4.0, py + p.fold - 0.4)]
    h.poly(pd, cut_corner, 0)
    pm_rot = rotate_layer(pm, p.page_tilt)

    # warm translucent drop shadow (a broad ambient layer + a tighter contact layer)
    def shifted_blur(mask: Image.Image, dx: float, dy: float, blur: float) -> Image.Image:
        canvas = Image.new('L', (W, W), 0)
        canvas.paste(mask, (int(round(dx * U)), int(round(dy * U))))
        return canvas.filter(ImageFilter.GaussianBlur(blur * U))

    amb = ImageChops.multiply(shifted_blur(pm_rot, 1.0, 8.0, 13.0), tile)
    img = Image.alpha_composite(img, tinted_overlay(h, amb, (2, 24, 34), 0.60))
    contact = ImageChops.multiply(shifted_blur(pm_rot, 0.5, 3.0, 4.5), tile)
    img = Image.alpha_composite(img, tinted_overlay(h, contact, (2, 24, 34), 0.30))

    # ivory paper gradient
    prgb = h.lin_img((70, 30), (185, 212), [(0.0, '#FFFEF8'), (0.45, '#FCF6E6'), (1.0, '#F1E2C7')])
    paper = Image.new('RGBA', (W, W), (0, 0, 0, 0))
    paper.paste(prgb, (0, 0), pm_rot)
    img = Image.alpha_composite(img, paper)
    # gentle inner shading: warm light catches the upper-left, lower-right gains a bit of body
    shade = h.radial(px + pw * 0.16, py + ph * 0.12, pw * 1.45, ph * 1.2, 1.6)
    smask = ImageChops.multiply(Image.fromarray((shade * 255).astype(np.uint8), 'L'), pm_rot)
    img = Image.alpha_composite(img, tinted_overlay(h, smask, (255, 249, 230), 0.22))

    # folded top-right corner
    fm = h.mask()
    fd = ImageDraw.Draw(fm)
    h.poly(fd, [(px + pw - p.fold + 1.2, py + 0.5), (px + pw - p.fold + 1.2, py + p.fold - 0.2), (px + pw - 0.5, py + p.fold - 0.7)])
    fm_rot = rotate_layer(fm, p.page_tilt)
    fgrad = h.lin_img((px + pw - p.fold, py), (px + pw, py + p.fold), [
        (0.0, p.fold_colors[0]), (0.56, p.fold_colors[1]), (1.0, p.fold_colors[2]),
    ])
    fold = Image.new('RGBA', (W, W), (0, 0, 0, 0))
    fold.paste(fgrad, (0, 0), fm_rot)
    img = Image.alpha_composite(img, fold)
    # fine crease shadow beneath the fold
    crease = Image.new('L', (W, W), 0)
    ImageDraw.Draw(crease).line([((px + pw - p.fold + 0.8) * U, (py + p.fold) * U), ((px + pw - 1.0) * U, (py + p.fold + 0.6) * U)], fill=90, width=int(1.1 * U))
    crease = rotate_layer(crease.filter(ImageFilter.GaussianBlur(0.55 * U)), p.page_tilt)
    crease = ImageChops.multiply(crease, pm_rot)
    img = Image.alpha_composite(img, tinted_overlay(h, crease, (119, 76, 22), 0.42))

    # article lines: bold title, jade subhead, honey highlight and quiet body text
    bars = h.rgba()
    bd = ImageDraw.Draw(bars)
    for bx0, by0, bx1, by1, br, col in p.bars:
        bd.rounded_rectangle(h.boxes((bx0, by0, bx1, by1)), radius=br * U, fill=col)
    bars.putalpha(ImageChops.multiply(bars.getchannel('A'), pm))
    if abs(p.page_tilt) > 1e-9:
        bars = bars.rotate(p.page_tilt, resample=Image.Resampling.BICUBIC, center=(center[0] * U, center[1] * U))
    img = Image.alpha_composite(img, bars)

    # thin bright paper edge (top-left only) for a crisp, tactile finish
    edge_hi = ImageChops.subtract(pm_rot, ImageChops.offset(pm_rot, int(1.5 * U), int(1.8 * U)))
    edge_hi = edge_hi.filter(ImageFilter.GaussianBlur(0.35 * U))
    edge_hi = ImageChops.multiply(edge_hi, pm_rot)
    img = Image.alpha_composite(img, tinted_overlay(h, edge_hi.point(lambda v: int(v * 0.55 + 0.5)), (255, 255, 255), 0.72))

    # ------------------------------------------------------------ scissors
    sc = p.scissor_scale
    ox, oy = p.pivot
    smask = h.mask()
    sd = ImageDraw.Draw(smask)

    def E(cx, cy, rx, ry, fill=255):
        sd.ellipse([((ox + (cx - rx) * sc) * U), ((oy + (cy - ry) * sc) * U),
                    ((ox + (cx + rx) * sc) * U), ((oy + (cy + ry) * sc) * U)], fill=fill)

    def P(pts, fill=255):
        sd.polygon([((ox + x * sc) * U, (oy + y * sc) * U) for x, y in pts], fill=fill)

    def L(pts, width, fill=255):
        ww = width * sc
        sd.line([((ox + x * sc) * U, (oy + y * sc) * U) for x, y in pts], fill=fill, width=int(round(ww * U)), joint='curve')
        for x, y in (pts[0], pts[-1]):
            E(x, y, ww / 2.0, ww / 2.0, fill)

    for sgn in (-1, 1):
        hc = (p.handle_x, sgn * p.handle_y)
        # handle hoop
        E(hc[0], hc[1], p.ring_outer[0], p.ring_outer[1], 255)
        # shank running through the pivot
        L([hc, (p.shank_end, 0.0)], p.shank_width, 255)
        # tapered blade crossing to the opposite side
        x0b, y0b = p.blade_x0, 0.0
        x1b, y1b = p.blade_x1, -sgn * p.blade_tip_y
        dx, dy = x1b - x0b, y1b - y0b
        ln = math.hypot(dx, dy)
        nx, ny = -dy / ln, dx / ln
        left, right = [], []
        steps = 44
        for i in range(steps + 1):
            t = i / steps
            cx, cy = x0b + dx * t, y0b + dy * t
            w = p.blade_w0 + (p.blade_w1 - p.blade_w0) * (t ** p.blade_taper)
            left.append((cx + nx * w, cy + ny * w))
            right.append((cx - nx * w, cy - ny * w))
        P(left + right[::-1], 255)
        E(x1b, y1b, p.blade_tip_r, p.blade_tip_r, 255)
    # punch the finger holes last so they reveal whatever lies underneath
    for sgn in (-1, 1):
        hc = (p.handle_x, sgn * p.handle_y)
        hole = []
        th = math.radians(sgn * p.hole_tilt)
        for i in range(96):
            a = 2.0 * math.pi * i / 96
            ex, ey = p.ring_inner[0] * math.cos(a), p.ring_inner[1] * math.sin(a)
            hole.append((hc[0] + ex * math.cos(th) - ey * math.sin(th), hc[1] + ex * math.sin(th) + ey * math.cos(th)))
        P(hole, 0)
    srot = smask if abs(p.angle) < 1e-9 else smask.rotate(p.angle, resample=Image.Resampling.BICUBIC, center=(ox * U, oy * U))

    # shadow below the scissors (dark enough to separate honey gold from ivory)
    shx, shy, shblur, shalpha = p.scissor_shadow
    sshadow = ImageChops.multiply(shifted_blur(srot, shx, shy, shblur), tile)
    img = Image.alpha_composite(img, tinted_overlay(h, sshadow, (4, 32, 38), shalpha))

    # warm brushed-gold gradient running across the whole tool
    sgrad = h.lin_img((40, 58), (222, 224), p.gold_stops)
    gold = Image.new('RGBA', (W, W), (0, 0, 0, 0))
    gold.paste(sgrad, (0, 0), srot)
    img = Image.alpha_composite(img, gold)

    # soft inner bevel: light on the upper-left rims, warm shade on the lower-right
    if p.bevel > 0:
        dx = max(1, int(round(p.bevel * U)))
        dy = max(1, int(round(p.bevel * 1.12 * U)))
        hl = ImageChops.subtract(srot, ImageChops.offset(srot, dx, dy)).filter(ImageFilter.GaussianBlur(0.55 * U))
        dk = ImageChops.subtract(srot, ImageChops.offset(srot, -dx, -dy)).filter(ImageFilter.GaussianBlur(0.65 * U))
        img = Image.alpha_composite(img, tinted_overlay(h, hl, hexrgb('#FFF4CC'), 0.58))
        img = Image.alpha_composite(img, tinted_overlay(h, dk, hexrgb('#87410D'), 0.24))

    # pivot rivet: dark seat, pale gold washer and a small honey center
    rr = p.rivet_radius
    riv = h.rgba()
    rd = ImageDraw.Draw(riv)
    cx, cy = ox * U, oy * U
    rd.ellipse([cx - rr * U, cy - rr * U, cx + rr * U, cy + rr * U], fill=(112, 58, 18, 245))
    rd.ellipse([cx - rr * 0.80 * U, cy - rr * 0.80 * U, cx + rr * 0.80 * U, cy + rr * 0.80 * U], fill=hexrgb('#FFE8A6') + (255,))
    rd.ellipse([cx - rr * 0.38 * U, cy - rr * 0.38 * U, cx + rr * 0.38 * U, cy + rr * 0.38 * U], fill=hexrgb('#A45218') + (255,))
    img = Image.alpha_composite(img, riv)
    return img


def downsample_premultiplied(img: Image.Image, size: int) -> Image.Image:
    'Supersampled area reduction in premultiplied RGBA (clean edges, no Lanczos ringing).'
    arr = np.asarray(img.convert('RGBA'), dtype=np.float32)
    alpha = arr[..., 3]
    premult = arr[..., :3] * (alpha[..., None] / 255.0)
    # BOX at a reduction is an area/coverage filter: non-negative weights, so opaque
    # interiors stay exactly opaque, fully transparent pixels stay clear, and no
    # negative-lobe halo can leak outside the rounded tile. The masters are already
    # supersampled 4-8x, which supplies the smooth contour and colour antialiasing.
    resample = Image.Resampling.BOX
    a_small = np.asarray(Image.fromarray(alpha, 'F').resize((size, size), resample), dtype=np.float32)
    a_small = np.clip(a_small, 0.0, 255.0)
    a_small = np.where(a_small < 0.5, 0.0, a_small)
    a_small = np.where(a_small > 254.0, 255.0, a_small)
    rgb_small = []
    denom = np.maximum(a_small / 255.0, 1e-6)
    for c in range(3):
        ch = np.asarray(Image.fromarray(premult[..., c], 'F').resize((size, size), resample), dtype=np.float32)
        rgb_small.append(np.clip(ch / denom, 0.0, 255.0))
    rgb_small = np.stack(rgb_small, axis=-1)
    rgb_small[a_small == 0.0] = 0.0
    out = np.dstack([rgb_small, a_small])
    return Image.fromarray(np.clip(out + 0.5, 0.0, 255.0).astype(np.uint8), 'RGBA')


# Size-specific masters. Larger sizes carry the full stationery detail; small
# sizes drop quiet lines and thicken rings so the same idea survives at 16 px.
FULL = Profile(ss=4)
# At 16px and 20px the page stands upright on the pixel grid. Quiet body lines
# are dropped, and the hoops use a thicker, rounder profile with a larger hole.
MICRO16 = Profile(
    ss=4,
    page_box=(32.0, 32.0, 112.0, 176.0), page_radius=24.0, fold=40.0, page_tilt=0.0,
    bars=((48.0, 64.0, 120.0, 80.0, 8.0, INK),),
    pivot=(128.0, 131.0), angle=140.0, scissor_scale=1.05,
    ring_outer=(36.0, 32.0), ring_inner=(17.5, 14.0), handle_x=-66.0, handle_y=27.0,
    shank_width=24.0, blade_w0=14.0, blade_w1=3.6, blade_tip_r=3.6, rivet_radius=12.0,
    scissor_shadow=(0.7, 3.5, 3.2, 0.46), bevel=0.0,
    fold_colors=('#FFE9A9', '#FFD064', '#F0AE3F'),
    gold_stops=GOLD_RICH,
)
MICRO20 = Profile(
    ss=4,
    page_box=(38.4, 25.6, 115.2, 166.4), page_radius=20.5, fold=38.4, page_tilt=0.0,
    bars=((51.2, 51.2, 115.2, 64.0, 6.4, INK),),
    pivot=(132.0, 132.0), angle=140.0, scissor_scale=1.0,
    ring_outer=(34.0, 31.0), ring_inner=(17.5, 14.5), handle_x=-64.0, handle_y=30.0,
    shank_width=24.0, blade_w0=14.0, blade_w1=3.4, blade_tip_r=3.4, rivet_radius=12.0,
    scissor_shadow=(0.8, 4.0, 3.6, 0.44), bevel=0.0,
    fold_colors=('#FFE9A9', '#FFD064', '#F0AE3F'),
    gold_stops=GOLD_RICH,
)
SMALL24 = replace(FULL, page_tilt=-3.0, bars=COMPACT_BARS, pivot=(136.0, 132.0), scissor_scale=0.98,
                  ring_outer=(32.0, 28.0), ring_inner=(16.0, 12.5), scissor_shadow=(1.0, 4.5, 4.0, 0.44),
                  gold_stops=GOLD_WARM)
SMALL32 = replace(FULL, page_tilt=-4.0, bars=COMPACT_BARS, pivot=(136.0, 132.0), scissor_scale=0.97,
                  ring_outer=(31.5, 27.5), ring_inner=(15.5, 12.0), scissor_shadow=(1.0, 4.8, 4.2, 0.46), bevel=1.0,
                  gold_stops=GOLD_WARM)

PROFILES = {
    256: replace(FULL, ss=8, bevel=1.65, gold_stops=GOLD_WARM),
    128: replace(FULL, ss=6, bevel=1.6, gold_stops=GOLD_WARM),
    64: replace(FULL, ss=4, bars=FULL_BARS, bevel=1.55, gold_stops=GOLD_WARM),
    48: replace(FULL, ss=4, bars=MEDIUM_BARS, bevel=1.4, gold_stops=GOLD_WARM),
    40: replace(FULL, ss=4, bars=MEDIUM_BARS, bevel=1.25, gold_stops=GOLD_WARM),
    32: SMALL32,
    24: SMALL24,
    20: MICRO20,
    16: MICRO16,
}


# ---------------------------------------------------------------------------
# ICO container: 32-bpp BGRA DIB frames for 16..128, PNG-compressed 256 frame
# ---------------------------------------------------------------------------
def frame_to_png(im: Image.Image) -> bytes:
    buf = io.BytesIO()
    im.save(buf, format='PNG', optimize=True)
    return buf.getvalue()


def frame_to_dib(im: Image.Image) -> bytes:
    im = im.convert('RGBA')
    w, h = im.size
    arr = np.asarray(im, dtype=np.uint8)
    # bottom-up BGRA XOR bitmap
    bgra = arr[::-1, :, [2, 1, 0, 3]]
    xor = bgra.tobytes()
    # bottom-up 1-bpp AND mask, rows padded to 32 bits; 1 marks fully transparent pixels
    and_rows = bytearray()
    row_bytes = ((w + 31) // 32) * 4
    alpha = arr[::-1, :, 3]
    for row in alpha:
        bits = bytearray(row_bytes)
        for x, a in enumerate(row):
            if a == 0:
                bits[x >> 3] |= 0x80 >> (x & 7)
        and_rows.extend(bits)
    header = struct.pack('<IiiHHIIiiII', 40, w, h * 2, 1, 32, 0, len(xor) + len(and_rows), 0, 0, 0, 0)
    return header + xor + bytes(and_rows)


def write_ico(images: dict[int, Image.Image], path: Path):
    entries = []
    for size in sorted(images):
        im = images[size]
        if size == 256:
            payload = frame_to_png(im)
        else:
            payload = frame_to_dib(im)
        entries.append((size, payload))
    header = struct.pack('<HHH', 0, 1, len(entries))
    offset = 6 + 16 * len(entries)
    directory = bytearray()
    blobs = bytearray()
    for size, payload in entries:
        wb = size if size < 256 else 0
        directory.extend(struct.pack('<BBBBHHII', wb, wb, 0, 0, 1, 32, len(payload), offset))
        blobs.extend(payload)
        offset += len(payload)
    path.write_bytes(header + bytes(directory) + bytes(blobs))


# ---------------------------------------------------------------------------
# Presentation sheet
# ---------------------------------------------------------------------------
def load_font(names, size: int):
    for name in names:
        for base in (Path('C:/Windows/Fonts'), Path('/usr/share/fonts/truetype/dejavu'), Path('/System/Library/Fonts')):
            candidate = base / name
            if candidate.exists():
                return ImageFont.truetype(str(candidate), size)
    return ImageFont.load_default()


def build_preview(images: dict[int, Image.Image], path: Path):
    W, H = 1400, 920
    canvas = Image.new('RGBA', (W, H), '#F1EEE7')
    # subtle ambient gradient background
    bg = Image.new('RGB', (W, H))
    pix = np.zeros((H, W, 3), dtype=np.float32)
    yy, xx = np.mgrid[0:H, 0:W].astype(np.float32)
    t = np.clip((xx / W) * 0.55 + (yy / H) * 0.45, 0, 1)[..., None]
    c0 = np.array(hexrgb('#F8F5EF'), dtype=np.float32)
    c1 = np.array(hexrgb('#E9E5DB'), dtype=np.float32)
    pix = c0 + (c1 - c0) * t
    canvas = Image.fromarray(pix.astype(np.uint8), 'RGB').convert('RGBA')
    d = ImageDraw.Draw(canvas)
    f_title = load_font(['segoeuib.ttf', 'DejaVuSans-Bold.ttf'], 48)
    f_sub = load_font(['segoeui.ttf', 'DejaVuSans.ttf'], 19)
    f_label = load_font(['seguisb.ttf', 'DejaVuSans-Bold.ttf'], 13)
    f_small = load_font(['segoeui.ttf', 'DejaVuSans.ttf'], 13)
    f_tiny = load_font(['consola.ttf', 'DejaVuSansMono.ttf'], 12)
    ink = '#132B2F'; muted = '#5C6B6A'; accent = '#0E8075'

    def rr(box, radius, fill, outline=None, width=1):
        d.rounded_rectangle(box, radius=radius, fill=fill, outline=outline, width=width)

    # header
    d.text((64, 44), 'wx-clipper', font=f_title, fill=ink)
    d.text((64, 108), 'Clipped from WeChat. Kept locally as Markdown.', font=f_sub, fill=muted)
    # header chips
    chips = [('WINDOWS ICON SET', '#D8EDE5', '#125C54'), ('9 SIZES  ·  16–256 PX', '#F4E3BD', '#714B12'), ('32-BPP RGBA', '#E4E1DA', '#324746')]
    cx = W - 64
    for text, bgc, fgc in reversed(chips):
        w = int(d.textlength(text, font=f_label)) + 30
        cx -= w
        rr([cx, 62, cx + w, 92], 15, bgc)
        d.text((cx + 15, 69), text, font=f_label, fill=fgc)
        cx -= 10

    # hero panels
    dark_box = (64, 164, 680, 860)
    rr(dark_box, 34, '#0D252A')
    # soft radial spotlight inside dark panel
    panel = Image.new('RGB', (W, H), '#0D252A')
    yy2, xx2 = np.mgrid[0:H, 0:W].astype(np.float32)
    dist = np.sqrt(((xx2 - 372) / 320) ** 2 + ((yy2 - 446) / 290) ** 2)
    fac = np.clip(1 - dist, 0, 1) ** 2
    base = np.array(hexrgb('#0D252A'), dtype=np.float32)
    hi = np.array(hexrgb('#16535A'), dtype=np.float32)
    p_arr = base + (hi - base) * fac[..., None] * 0.80
    panel = Image.fromarray(np.clip(p_arr, 0, 255).astype(np.uint8), 'RGB').convert('RGBA')
    pmask = Image.new('L', (W, H), 0)
    ImageDraw.Draw(pmask).rounded_rectangle(dark_box, radius=34, fill=255)
    canvas.paste(panel, (0, 0), pmask)
    d = ImageDraw.Draw(canvas)
    d.text((98, 194), 'PRIMARY MARK', font=f_label, fill='#79CDBB')
    hero = images[256]
    # soft shadow behind hero
    sh = Image.new('RGBA', (W, H), (0, 0, 0, 0))
    alpha = hero.getchannel('A').filter(ImageFilter.GaussianBlur(16))
    shadow_layer = Image.new('RGBA', (W, H), (0, 0, 0, 0))
    shadow_layer.paste((0, 12, 18, 160), (212 + 6, 254 + 18), alpha.point(lambda v: int(v * 0.72)))
    canvas = Image.alpha_composite(canvas, shadow_layer)
    canvas.alpha_composite(hero, (212, 254))
    d = ImageDraw.Draw(canvas)
    d.text((98, 566), 'A golden pair of scissors cuts across an ivory article,', font=f_sub, fill='#E7F0EB')
    d.text((98, 595), 'tucked into a deep jade vessel. Warm paper + cool teal:', font=f_sub, fill='#B9D2CB')
    d.text((98, 624), 'clear on both light and dark Windows taskbars.', font=f_sub, fill='#B9D2CB')
    # swatches
    sw = [('#23B491', 'JADE'), ('#0B6B70', 'DEEP TEAL'), ('#FFF8E6', 'IVORY'), ('#FFBF52', 'HONEY')]
    sx = 98
    for color, name in sw:
        rr([sx, 696, sx + 32, 728], 9, color)
        d.text((sx + 42, 700), name, font=f_tiny, fill='#B9D2CB')
        sx += 42 + int(d.textlength(name, font=f_tiny)) + 25
    d.text((98, 804), 'Pillow  ·  vector-built  ·  4–8× supersampled  ·  premultiplied area reduction', font=f_small, fill='#7FA39A')

    # right: taskbar simulation
    rx0, rx1 = 712, W - 64
    rr([rx0, 164, rx1, 442], 28, '#FFFFFF', outline='#E1DCD1', width=2)
    d.text((rx0 + 32, 190), 'IN THE SYSTEM TRAY', font=f_label, fill=accent)
    d.text((rx0 + 32, 212), 'Actual pixel sizes — no enlargement', font=f_small, fill=muted)
    # light taskbar strip
    rr([rx0 + 30, 248, rx1 - 30, 330], 14, '#F3F3F3', outline='#E4E4E4', width=1)
    d.text((rx0 + 48, 269), 'LIGHT', font=f_tiny, fill='#687170')
    x = rx0 + 132
    for s in (16, 20, 24, 32, 40, 48, 64):
        canvas.alpha_composite(images[s], (x, 248 + (82 - s) // 2))
        x += s + 24
    # dark taskbar strip
    rr([rx0 + 30, 344, rx1 - 30, 420], 14, '#202020')
    d.text((rx0 + 48, 365), 'DARK', font=f_tiny, fill='#9FB3B0')
    x = rx0 + 132
    for s in (16, 20, 24, 32, 40, 48, 64):
        canvas.alpha_composite(images[s], (x, 344 + (76 - s) // 2))
        x += s + 24

    # right lower: pixel inspection grids
    rr([rx0, 466, rx1, 860], 28, '#FFFFFF', outline='#E1DCD1', width=2)
    d.text((rx0 + 32, 486), 'SMALL-SIZE CLARITY', font=f_label, fill=accent)
    d.text((rx0 + 32, 508), '16, 24 & 32 px masters on light / dark taskbars, enlarged with nearest-neighbour', font=f_small, fill=muted)
    cols = [(16, 8), (24, 5), (32, 4)]
    frame = 136
    gap = 20
    start_x = rx0 + (624 - (len(cols) * frame + (len(cols) - 1) * gap)) // 2
    for j, (s, z) in enumerate(cols):
        label = f'{s} PX  ·  ×{z}'
        fx = start_x + j * (frame + gap)
        tw = d.textlength(label, font=f_tiny)
        d.text((fx + (frame - tw) / 2, 534), label, font=f_tiny, fill=accent)
    for row_i, (bg_hex, frame_color) in enumerate([('#F4F3EF', '#DEDAD1'), ('#1B1F21', '#30383B')]):
        y = 556 + row_i * 144
        for j, (s, z) in enumerate(cols):
            fx = start_x + j * (frame + gap)
            rr([fx, y, fx + frame, y + frame], 13, bg_hex, outline=frame_color, width=1)
            panel2 = Image.new('RGBA', (s, s), bg_hex)
            panel2.alpha_composite(images[s])
            big = panel2.resize((s * z, s * z), Image.Resampling.NEAREST).convert('RGBA')
            canvas.alpha_composite(big, (fx + (frame - big.width) // 2, y + (frame - big.height) // 2))
            d = ImageDraw.Draw(canvas)

    canvas.convert('RGB').save(path, 'PNG', optimize=True)


def main():
    ROOT.mkdir(parents=True, exist_ok=True)
    images = {}
    for size in SIZES:
        master = render_master(PROFILES[size])
        frame = downsample_premultiplied(master, size)
        images[size] = frame
        if size == 16 or size == 256:
            a = np.asarray(frame)
            ys, xs = np.where(a[..., 3] > 0)
            print(f'rendered {size:>3}px: alpha bbox x={xs.min()}..{xs.max()} y={ys.min()}..{ys.max()}')
    images[256].save(PNG_PATH, 'PNG', optimize=True)
    write_ico(images, ICO_PATH)
    build_preview(images, PREVIEW_PATH)
    print(f'wrote {ICO_PATH.name}: {ICO_PATH.stat().st_size:,} bytes ({len(images)} frames)')
    print(f'wrote {PNG_PATH.name}: {PNG_PATH.stat().st_size:,} bytes')
    print(f'wrote {PREVIEW_PATH.name}: {PREVIEW_PATH.stat().st_size:,} bytes')


if __name__ == '__main__':
    main()

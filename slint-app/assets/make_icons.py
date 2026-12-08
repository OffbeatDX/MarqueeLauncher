"""Draws the Marquee suite's icons. Run after changing the artwork:

    python slint-app/assets/make_icons.py        (needs Pillow)

Every Marquee app has the same dark navy tile with a soft glow, and its own glyph in
its own two-colour gradient, so the apps read as one suite and still tell apart at
16 px:

    Marquee Launcher   play triangle   teal to violet   slint-app/assets/icon.{ico,png}
    Marquee ASIO       note            sky to teal      asio/marquee-asio-tray/assets/icon.ico
                       the note alone, for the tray     asio/marquee-asio-tray/assets/tray.ico

The colours are the launcher theme's (ui/theme.slint): accent-a, accent-b, and for the
tile its bg / bg-tint. Everything is laid out on a 256-unit square.
"""

import math
from pathlib import Path

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parents[2]
SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]
SS = 8  # the glyph and tile masks are drawn at 256 * SS and box-filtered down

NAVY_IN, NAVY_OUT = (26, 36, 64), (7, 10, 18)
TEAL, VIOLET, SKY = (46, 230, 200), (123, 92, 255), (92, 200, 255)


def bezier(p0, p1, p2, p3, n=40):
    out = []
    for i in range(n + 1):
        t = i / n
        a, b, c, d = (1 - t) ** 3, 3 * (1 - t) ** 2 * t, 3 * (1 - t) * t * t, t ** 3
        out.append((a * p0[0] + b * p1[0] + c * p2[0] + d * p3[0], a * p0[1] + b * p1[1] + c * p2[1] + d * p3[1]))
    return out


def play(draw, tf):
    """A play triangle with rounded corners (a filled triangle plus a round 18-unit stroke)."""
    pts = [tf(98, 76), tf(98, 180), tf(184, 128)]
    r = tf.length(9)
    draw.polygon(pts, fill=255)
    draw.line(pts + [pts[0]], fill=255, width=round(2 * r), joint="curve")
    for x, y in pts:
        draw.ellipse([x - r, y - r, x + r, y + r], fill=255)


def note(draw, tf):
    """An eighth note: a tilted head, a stem and a flag."""
    cx, cy, rx, ry, tilt = 103, 183, 37, 28, math.radians(-22)
    head = []
    for i in range(120):
        a = 2 * math.pi * i / 120
        x, y = rx * math.cos(a), ry * math.sin(a)
        head.append(tf(cx + x * math.cos(tilt) - y * math.sin(tilt), cy + x * math.sin(tilt) + y * math.cos(tilt)))
    draw.polygon(head, fill=255)
    (x0, y0), (x1, y1) = tf(122, 54), tf(141, 188)
    draw.rounded_rectangle([x0, y0, x1, y1], radius=tf.length(6), fill=255)
    flag = bezier((141, 54), (150, 96), (204, 98), (192, 150)) + bezier((192, 150), (186, 124), (164, 114), (141, 110))
    draw.polygon([tf(x, y) for x, y in flag], fill=255)


# glyph -> (draw function, bounding box in the 256 square, the point that sits at the
# tile's centre: the triangle is set a little right of its box, as play buttons are)
GLYPHS = {"play": (play, (89, 67, 193, 189), (132, 128)), "note": (note, (66, 54, 196, 214), (131, 134))}


class Transform:
    """256-square coordinates to mask pixels: scaled about (128, 128) after moving `centre` there."""

    def __init__(self, scale, centre):
        self.scale, self.centre = scale, centre

    def __call__(self, x, y):
        return ((x - self.centre[0]) * self.scale + 128) * SS, ((y - self.centre[1]) * self.scale + 128) * SS

    def length(self, v):
        return v * self.scale * SS

    def back(self, u, v):
        """A point of the 256 square back to glyph coordinates."""
        return (u - 128) / self.scale + self.centre[0], (v - 128) / self.scale + self.centre[1]


def lerp(a, b, t):
    return tuple(a[i] + (b[i] - a[i]) * t for i in range(3))


def render(glyph, colours, size, tile):
    fn, (bx0, by0, bx1, by1), centre = GLYPHS[glyph]
    if tile:
        # Small sizes get a larger glyph: at 16 px the full-size one is a smudge.
        tf = Transform(1.0 if size >= 32 else 1.22, centre)
    else:
        # Alone (the tray): centred, filling the square.
        tf = Transform(244 / max(bx1 - bx0, by1 - by0), ((bx0 + bx1) / 2, (by0 + by1) / 2))
    big = 256 * SS
    mask = Image.new("L", (big, big), 0)
    fn(ImageDraw.Draw(mask), tf)
    mask = mask.resize((size, size), Image.BOX)
    tile_mask = Image.new("L", (big, big), 0)
    if tile:
        ImageDraw.Draw(tile_mask).rounded_rectangle([4 * SS, 4 * SS, 252 * SS, 252 * SS], radius=58 * SS, fill=255)
    tile_mask = tile_mask.resize((size, size), Image.BOX)

    # One gradient across the whole glyph, top left to bottom right.
    gx0, gy0, gx1, gy1 = bx0 + 0.1 * (bx1 - bx0), by0, bx0 + 0.9 * (bx1 - bx0), by1
    dx, dy = gx1 - gx0, gy1 - gy0
    a, b = colours
    out = Image.new("RGBA", (size, size))
    px, m, tm = out.load(), mask.load(), tile_mask.load()
    for y in range(size):
        for x in range(size):
            u, v = (x + 0.5) * 256 / size, (y + 0.5) * 256 / size
            base, base_a = (0, 0, 0), 0.0
            if tm[x, y]:
                base = lerp(NAVY_IN, NAVY_OUT, min(math.hypot(u - 128, v - 107.5) / 186, 1))
                base = lerp(base, a, max(1 - math.hypot(u - 128, v - 128) / 112, 0) * 0.34)  # the glyph's glow
                base_a = tm[x, y] / 255
            g = m[x, y] / 255
            if g:
                p, q = tf.back(u, v)
                t = max(0.0, min(1.0, ((p - gx0) * dx + (q - gy0) * dy) / (dx * dx + dy * dy)))
                colour = lerp(a, b, t)
                alpha = g + base_a * (1 - g)
                base = tuple((colour[i] * g + base[i] * base_a * (1 - g)) / alpha for i in range(3))
                base_a = alpha
            px[x, y] = (round(base[0]), round(base[1]), round(base[2]), round(base_a * 255))
    return out


def ico(path, glyph, colours, tile):
    images = [render(glyph, colours, s, tile) for s in SIZES]
    path.parent.mkdir(parents=True, exist_ok=True)
    images[-1].save(path, format="ICO", sizes=[(s, s) for s in SIZES], append_images=images[:-1])
    return images[-1]


if __name__ == "__main__":
    launcher = ROOT / "slint-app" / "assets"
    ico(launcher / "icon.ico", "play", (TEAL, VIOLET), True).save(launcher / "icon.png")
    tray = ROOT / "asio" / "marquee-asio-tray" / "assets"
    ico(tray / "icon.ico", "note", (SKY, TEAL), True)
    ico(tray / "tray.ico", "note", (SKY, TEAL), False)
    print("wrote", launcher / "icon.ico", launcher / "icon.png", tray / "icon.ico", tray / "tray.ico")

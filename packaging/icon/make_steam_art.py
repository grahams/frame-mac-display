#!/usr/bin/env python3
"""Steam library artwork for Frame Display, in the app's neobrutalist style (needs Pillow).

    python3 packaging/icon/make_steam_art.py OUT_DIR

Writes capsule.png (600x900), wide.png (920x430), hero.png (1920x620) and logo.png
(transparent), named for Steam's grid folder by the installer (<appid>p.png, <appid>.png,
<appid>_hero.png, <appid>_logo.png).
"""

import math
import sys
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

sys.path.insert(0, str(Path(__file__).resolve().parent))
from make_icon import INK, LAVENDER, MINT, PINK, SKY, WHITE, brutal_screen, screen_quad  # noqa: E402

SS = 2
FONT = "/usr/share/fonts/noto/NotoSans-Black.ttf"
CREAM = (250, 246, 238, 255)


def font(px):
    try:
        return ImageFont.truetype(FONT, px)
    except OSError:
        return ImageFont.load_default()


def motif(d, cx, cy, s, stroke, shadow):
    """Three screens wrapped around you, with the grab bar: the app icon's scene, at scale s."""
    side_w, side_h, yaw = s * 0.62, s * 0.80, math.radians(42)
    left = screen_quad(cx - s * 0.90, cy, side_w, side_h, yaw, 0.9)
    right = screen_quad(cx + s * 0.90, cy, side_w, side_h, -yaw, 0.9)
    centre = screen_quad(cx, cy, s * 1.0, s * 0.72, 0.0, 0.9)
    # brutal_screen sizes its details from the canvas size; pass one that matches s
    k = s * 3.6
    brutal_screen(d, left, SKY, k, stroke, shadow)
    brutal_screen(d, right, MINT, k, stroke, shadow)
    brutal_screen(d, centre, PINK, k, stroke, shadow)
    bw, bh = s * 0.55, s * 0.16
    by = cy + s * 0.36 + s * 0.2
    d.rounded_rectangle([cx - bw / 2 + shadow, by + shadow, cx + bw / 2 + shadow, by + bh + shadow], radius=bh / 2, fill=INK)
    d.rounded_rectangle([cx - bw / 2, by, cx + bw / 2, by + bh], radius=bh / 2, fill=LAVENDER, outline=INK, width=stroke)


def title(d, cx, y, size, lines, stroke):
    """Chunky title on white label chips with hard shadows."""
    f = font(size)
    for i, text in enumerate(lines):
        l, t, r, b = d.textbbox((0, 0), text, font=f)
        w, h = r - l, b - t
        pad = size * 0.22
        x0, y0 = cx - w / 2 - pad, y + i * (h + pad * 2.6)
        box = [x0, y0, x0 + w + pad * 2, y0 + h + pad * 2]
        sh = stroke * 1.4
        d.rounded_rectangle([box[0] + sh, box[1] + sh, box[2] + sh, box[3] + sh], radius=size * 0.18, fill=INK)
        d.rounded_rectangle(box, radius=size * 0.18, fill=WHITE, outline=INK, width=stroke)
        d.text((x0 + pad - l, y0 + pad - t), text, font=f, fill=INK)


def canvas(w, h, bg):
    im = Image.new("RGBA", (w * SS, h * SS), bg)
    return im, ImageDraw.Draw(im)


def frame(d, w, h, stroke):
    d.rectangle([0, 0, w * SS - 1, h * SS - 1], outline=INK, width=stroke)


def capsule():
    w, h = 600, 900
    im, d = canvas(w, h, LAVENDER)
    st, sh = 6 * SS, 9 * SS
    motif(d, w * SS / 2, h * SS * 0.33, 185 * SS, st, sh)
    title(d, w * SS / 2, h * SS * 0.62, 70 * SS, ["FRAME", "DISPLAY"], st)
    frame(d, w, h, st * 2)
    return im.resize((w, h), Image.LANCZOS)


def wide():
    w, h = 920, 430
    im, d = canvas(w, h, LAVENDER)
    st, sh = 6 * SS, 9 * SS
    motif(d, w * SS * 0.31, h * SS * 0.44, 150 * SS, st, sh)
    title(d, w * SS * 0.73, h * SS * 0.24, 62 * SS, ["FRAME", "DISPLAY"], st)
    frame(d, w, h, st * 2)
    return im.resize((w, h), Image.LANCZOS)


def hero():
    w, h = 1920, 620
    im, d = canvas(w, h, CREAM)
    st, sh = 7 * SS, 11 * SS
    # a soft lavender floor band behind the screens
    d.rectangle([0, h * SS * 0.72, w * SS, h * SS], fill=LAVENDER)
    d.line([0, h * SS * 0.72, w * SS, h * SS * 0.72], fill=INK, width=st)
    motif(d, w * SS / 2, h * SS * 0.42, 190 * SS, st, sh)
    return im.resize((w, h), Image.LANCZOS)


def logo():
    w, h = 900, 360
    im, d = canvas(w, h, (0, 0, 0, 0))
    title(d, w * SS / 2, 30 * SS, 92 * SS, ["FRAME DISPLAY"], 7 * SS)
    return im.resize((w, h), Image.LANCZOS)


def main():
    out = Path(sys.argv[1] if len(sys.argv) > 1 else ".")
    out.mkdir(parents=True, exist_ok=True)
    for name, fn in [("capsule", capsule), ("wide", wide), ("hero", hero), ("logo", logo)]:
        fn().save(out / f"{name}.png")
    print(f"Steam art written to {out}")


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Draw the Frame Display icons in the app's neobrutalist style (needs Pillow).

    python3 packaging/icon/make_icon.py OUT_DIR

Writes:
  icon_1024.png       app icon master (macOS rounded square, with margin)
  StatusIcon.png      36x36 menu bar template image (black + alpha, used at 18 pt)
  frame-display.png   256 px icon for the SteamVR dashboard / Linux
The Mac build turns icon_1024.png into AppIcon.icns with iconutil (see bundle.sh).

Style: flat soft (pastel) colours, thick black outlines, hard offset shadows (no blur, no
gradients). The palette is shared with the VR grab bar (frame/src/client.rs).
"""

import math
import sys
from pathlib import Path

from PIL import Image, ImageDraw

SS = 4  # supersampling

INK = (17, 17, 17, 255)
CREAM = (255, 244, 224, 255)
LAVENDER = (201, 184, 255, 255)
PINK = (255, 179, 209, 255)
SKY = (159, 216, 255, 255)
MINT = (158, 230, 196, 255)
PEACH = (255, 214, 170, 255)
WHITE = (255, 255, 255, 255)


def screen_quad(cx, cy, w, h, yaw, persp):
    """Corners of a screen of width w turned by `yaw` about the vertical axis, with a little
    perspective (positive z = farther away = smaller)."""
    half = w / 2
    pts = []
    for sx, sy in ((-1, -1), (1, -1), (1, 1), (-1, 1)):
        x = sx * half * math.cos(yaw)
        z = sx * half * math.sin(yaw)
        k = 1 / (1 + persp * z / w)
        pts.append((cx + x * k, cy + sy * h / 2 * k))
    return pts


def shift(pts, dx, dy):
    return [(x + dx, y + dy) for x, y in pts]


def lerp_pt(a, b, t):
    return (a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t)


def on_quad(q, u, v):
    """Point at (u, v) in a quad's own coordinates (0..1 across, 0..1 down)."""
    top = lerp_pt(q[0], q[1], u)
    bot = lerp_pt(q[3], q[2], u)
    return lerp_pt(top, bot, v)


def brutal_poly(d, pts, fill, stroke, shadow):
    """A shape with a hard black drop shadow down-right and a thick black outline."""
    d.polygon(shift(pts, shadow, shadow), fill=INK)
    d.polygon(pts, fill=fill)
    d.line(pts + [pts[0]], fill=INK, width=stroke, joint="curve")
    r = stroke / 2  # round the corners of the outline
    for x, y in pts:
        d.ellipse([x - r, y - r, x + r, y + r], fill=INK)


def brutal_screen(d, q, fill, S, stroke, shadow):
    brutal_poly(d, q, fill, stroke, shadow)
    # title strip with three dots, and a window
    strip = [q[0], q[1], on_quad(q, 1, 0.2), on_quad(q, 0, 0.2)]
    d.polygon(strip, fill=INK)
    strip_h = abs(on_quad(q, 0.2, 0.2)[1] - on_quad(q, 0.2, 0)[1])
    for i, c in enumerate((PINK, PEACH, MINT)):
        cx, cy = on_quad(q, 0.14 + i * 0.11, 0.1)
        r = min(S * 0.009, strip_h * 0.28)
        d.ellipse([cx - r, cy - r, cx + r, cy + r], fill=c)
    win = [on_quad(q, 0.16, 0.36), on_quad(q, 0.7, 0.36), on_quad(q, 0.7, 0.82), on_quad(q, 0.16, 0.82)]
    brutal_poly(d, win, WHITE, max(2, stroke // 2), stroke // 2)


def app_icon(px=1024):
    S = px * SS
    # macOS Big Sur+ grid: 824/1024 body, radius ~185/1024.
    inset = S * 100 / 1024
    radius = S * 185 / 1024
    stroke = int(S * 0.016)
    shadow = int(S * 0.022)

    out = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    d = ImageDraw.Draw(out)
    # the tile itself: cream with a black border and a hard shadow
    box = [inset, inset, S - inset - shadow, S - inset - shadow]
    d.rounded_rectangle(shift_box(box, shadow), radius=radius, fill=INK)
    d.rounded_rectangle(box, radius=radius, fill=LAVENDER, outline=INK, width=stroke)
    cx = (box[0] + box[2]) / 2
    cy = (box[1] + box[3]) / 2 - S * 0.03
    side_w, side_h, yaw = S * 0.17, S * 0.22, math.radians(42)
    left = screen_quad(cx - S * 0.245, cy, side_w, side_h, yaw, 0.9)
    right = screen_quad(cx + S * 0.245, cy, side_w, side_h, -yaw, 0.9)
    centre = screen_quad(cx, cy, S * 0.27, S * 0.2, 0.0, 0.9)
    brutal_screen(d, left, SKY, S, stroke, shadow)
    brutal_screen(d, right, MINT, S, stroke, shadow)
    brutal_screen(d, centre, PINK, S, stroke, shadow)
    # grab bar under the centre screen (the app's handle in VR)
    bw, bh = S * 0.16, S * 0.065
    by = cy + S * 0.1 + S * 0.065
    bar = [cx - bw / 2, by, cx + bw / 2, by + bh]
    d.rounded_rectangle(shift_box(bar, shadow * 0.6), radius=bh / 2, fill=INK)
    d.rounded_rectangle(bar, radius=bh / 2, fill=WHITE, outline=INK, width=stroke)
    return out.resize((px, px), Image.LANCZOS)


def shift_box(b, s):
    return [b[0] + s, b[1] + s, b[2] + s, b[3] + s]


def status_icon(px=36):
    """Three screens in an arc and a grab bar, black on transparent (a macOS template image).
    Outlined, like the app icon, rather than solid."""
    S = px * SS * 2
    im = Image.new("L", (S, S), 0)
    d = ImageDraw.Draw(im)
    w = int(S * 0.075)
    cy = S * 0.42

    def outline(q):
        d.line(q + [q[0]], fill=255, width=w, joint="curve")
        for x, y in q:
            d.ellipse([x - w / 2, y - w / 2, x + w / 2, y + w / 2], fill=255)

    outline(screen_quad(S * 0.14, cy, S * 0.19, S * 0.42, math.radians(42), 0.9))
    outline(screen_quad(S * 0.86, cy, S * 0.19, S * 0.42, math.radians(-42), 0.9))
    c = screen_quad(S * 0.5, cy, S * 0.42, S * 0.42, 0.0, 0.9)
    d.polygon(c, fill=0)
    outline(c)
    d.polygon([c[0], c[1], on_quad(c, 1, 0.28), on_quad(c, 0, 0.28)], fill=255)  # title strip
    bw, bh, by = S * 0.24, S * 0.09, cy + S * 0.21 + S * 0.09
    d.rounded_rectangle([S / 2 - bw / 2, by, S / 2 + bw / 2, by + bh], radius=bh / 2, fill=255)
    a = im.resize((px, px), Image.LANCZOS)
    out = Image.new("RGBA", (px, px), (0, 0, 0, 0))
    out.putalpha(a)
    return out


def main():
    out = Path(sys.argv[1] if len(sys.argv) > 1 else ".")
    out.mkdir(parents=True, exist_ok=True)
    icon = app_icon(1024)
    icon.save(out / "icon_1024.png")
    icon.resize((256, 256), Image.LANCZOS).save(out / "frame-display.png")
    status_icon(36).save(out / "StatusIcon.png")
    print(f"icons written to {out}")


if __name__ == "__main__":
    main()

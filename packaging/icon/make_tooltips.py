#!/usr/bin/env python3
"""Render the control bar's tooltip labels into frame/assets/tooltips.mask.

One row per label (TIP_W x TIP_H, 8-bit coverage, text centred), in the order of
`art::TIPS` in frame/src/art.rs. The app draws the chip around each label itself.
Needs Pillow:  python3 packaging/icon/make_tooltips.py
"""
import pathlib
from PIL import Image, ImageDraw, ImageFont

TIP_W, TIP_H = 420, 64
FONT = "/usr/share/fonts/noto/NotoSans-Black.ttf"
LABELS = [
    "Smaller",
    "Bigger",
    "Hold to move",
    "Hold to turn",
    "Curve",
    "Move all screens",
    "Fade the controls",
    "Always show controls",
    "Tuck screens away",
    "Portrait / landscape",
    "Add a display",
    "Remove (tap twice)",
    "Hold, then use stick",
]

font = ImageFont.truetype(FONT, 30)
sheet = Image.new("L", (TIP_W, TIP_H * len(LABELS)), 0)
d = ImageDraw.Draw(sheet)
for i, text in enumerate(LABELS):
    l, t, r, b = d.textbbox((0, 0), text, font=font)
    w, h = r - l, b - t
    assert w < TIP_W - 60, text
    # centred in the row, nudged up to leave room for the chip's shadow
    d.text(((TIP_W - w) / 2 - l, i * TIP_H + (TIP_H - 7 - h) / 2 - t), text, font=font, fill=255)
out = pathlib.Path(__file__).resolve().parents[2] / "frame/assets/tooltips.mask"
out.write_bytes(sheet.tobytes())
print(f"wrote {out} ({len(LABELS)} labels)")

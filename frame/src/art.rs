//! Small static images for the VR controls, in the app's neobrutalist style: chips with thick
//! black outlines and hard shadows. Each is uploaded to SteamVR once; anything that changes
//! (like the size readout) switches between cells of one image instead of being redrawn,
//! because frequent raw uploads can crash the compositor.

/// Outlines, shadows and text: a soft near-black.
pub const INK: [f32; 3] = [38.0, 38.0, 46.0];
/// How much of the pastels' colour is kept (1: full strength).
const MUTE: f32 = 0.6;
pub const WHITE: [f32; 3] = [255.0, 255.0, 255.0];
pub const LAVENDER: [f32; 3] = [201.0, 184.0, 255.0];

/// The menu's background card (light mode).
pub const CARD: [f32; 3] = [250.0, 248.0, 255.0];
/// Light text, for dark chips.
pub const LIGHT_INK: [f32; 3] = [238.0, 238.0, 244.0];

static DARK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Dark mode: neutral chips (white, the card) turn dark grey with light text; the pastel
/// buttons keep their colours and black glyphs, and outlines and shadows stay black.
pub fn set_dark(on: bool) {
    DARK.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn dark() -> bool {
    DARK.load(std::sync::atomic::Ordering::Relaxed)
}

/// White and the near-whites: the fills that follow the theme.
fn neutral(c: [f32; 3]) -> bool {
    c[0].min(c[1]).min(c[2]) >= 220.0 && c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2]) < 16.0
}

/// A fill as drawn in the current theme.
pub fn themed(c: [f32; 3]) -> [f32; 3] {
    if !neutral(c) {
        // the colours, toned down: less saturated, and dimmer on a dark panel
        let l = 0.30 * c[0] + 0.59 * c[1] + 0.11 * c[2];
        let k = if dark() { 0.86 } else { 1.0 };
        c.map(|v| (l + (v - l) * MUTE) * k)
    } else if !dark() {
        c
    } else if c == CARD {
        [30.0, 30.0, 37.0]
    } else if c == WHITE {
        [52.0, 52.0, 63.0]
    } else {
        [72.0, 72.0, 86.0]
    }
}

/// Text and glyph colour on a fill (`None`: on nothing, the panel's own background).
pub fn ink_on(fill: Option<[f32; 3]>) -> [f32; 3] {
    if dark() && fill.is_none_or(neutral) {
        LIGHT_INK
    } else {
        INK
    }
}

/// Secondary (grey) text on a fill.
pub fn grey_on(fill: Option<[f32; 3]>) -> [f32; 3] {
    if dark() && fill.is_none_or(neutral) {
        [160.0, 160.0, 176.0]
    } else {
        [110.0, 110.0, 120.0]
    }
}

/// The topmost chip under a point.
pub fn fill_at(chips: &[Chip], x: f32, y: f32) -> Option<[f32; 3]> {
    chips
        .iter()
        .rev()
        .find(|c| x >= c.0 && x <= c.2 && y >= c.1 && y <= c.3)
        .map(|c| c.5)
}

/// A thick line from (x0, y0) to (x1, y1) with half-thickness r.
pub type Seg = (f32, f32, f32, f32, f32);

/// A rounded rectangle chip: (x0, y0, x1, y1, corner radius, fill).
pub type Chip = (f32, f32, f32, f32, f32, [f32; 3]);

/// Render chips (shadow, outline, fill) and then glyph lines into RGBA.
pub fn paint(w: u32, h: u32, chips: &[Chip], segs: &[Seg], shadow: f32, border: f32) -> Vec<u8> {
    let rrect = |px: f32, py: f32, c: &Chip| {
        let (cx, cy, hx, hy) = (
            (c.0 + c.2) / 2.0,
            (c.1 + c.3) / 2.0,
            (c.2 - c.0) / 2.0,
            (c.3 - c.1) / 2.0,
        );
        let (qx, qy) = ((px - cx).abs() - (hx - c.4), (py - cy).abs() - (hy - c.4));
        qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - c.4
    };
    let seg_d = |px: f32, py: f32, (x0, y0, x1, y1, r): Seg| {
        let (dx, dy) = (x1 - x0, y1 - y0);
        let t = (((px - x0) * dx + (py - y0) * dy) / (dx * dx + dy * dy).max(1e-6)).clamp(0.0, 1.0);
        (px - x0 - dx * t).hypot(py - y0 - dy * t) - r
    };
    let cov = |d: f32| (0.5 - d).clamp(0.0, 1.0);
    // glyphs take the ink for the chip they sit on
    let seg_ink: Vec<[f32; 3]> = segs
        .iter()
        .map(|g| ink_on(fill_at(chips, (g.0 + g.2) / 2.0, (g.1 + g.3) / 2.0)))
        .collect();
    let mut img = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let (mut c, mut a) = ([0.0f32; 3], 0.0f32);
            let mut over = |col: [f32; 3], k: f32| {
                let na = k + a * (1.0 - k);
                if na > 0.0 {
                    for i in 0..3 {
                        c[i] = (col[i] * k + c[i] * a * (1.0 - k)) / na;
                    }
                }
                a = na;
            };
            for ch in chips {
                over(INK, cov(rrect(px - shadow, py - shadow, ch)));
            }
            for ch in chips {
                let d = rrect(px, py, ch);
                over(INK, cov(d));
                over(themed(ch.5), cov(d + border));
            }
            for (&g, &ink) in segs.iter().zip(&seg_ink) {
                over(ink, cov(seg_d(px, py, g)));
            }
            let o = ((y * w + x) * 4) as usize;
            img[o..o + 4].copy_from_slice(&[c[0] as u8, c[1] as u8, c[2] as u8, (a * 255.0) as u8]);
        }
    }
    img
}

/// A chunky seven-segment digit in the box (l, top)–(r, bottom).
pub fn digit(segs: &mut Vec<Seg>, d: u32, l: f32, r: f32, top: f32, bot: f32, t: f32) {
    let mid = (top + bot) / 2.0;
    let on = [
        "abcdef", "bc", "abged", "abgcd", "fgbc", "afgcd", "afgedc", "abc", "abcdefg", "abcdfg",
    ][d as usize % 10];
    for c in on.chars() {
        let s = match c {
            'a' => (l, top, r, top),
            'b' => (r, top, r, mid),
            'c' => (r, mid, r, bot),
            'd' => (l, bot, r, bot),
            'e' => (l, mid, l, bot),
            'f' => (l, top, l, mid),
            _ => (l, mid, r, mid),
        };
        segs.push((s.0, s.1, s.2, s.3, t));
    }
}

/// The size readout's cells, side by side in one image: digits 0–9, then the inch mark (″),
/// then an empty cell.
pub const CELL: (u32, u32) = (96, 128);
pub const CELLS: u32 = 12;
pub const CELL_INCH: u32 = 10;
pub const CELL_BLANK: u32 = 11;

pub fn digit_sheet() -> Vec<u8> {
    let (cw, ch) = (CELL.0 as f32, CELL.1 as f32);
    let (shadow, border) = (7.0, 5.0);
    let mut chips = Vec::new();
    let mut segs = Vec::new();
    for i in 0..CELL_BLANK {
        let x0 = i as f32 * cw;
        chips.push((
            x0 + 3.0,
            3.0,
            x0 + cw - shadow - 3.0,
            ch - shadow - 3.0,
            16.0,
            WHITE,
        ));
        let (l, r) = (x0 + 26.0, x0 + cw - shadow - 26.0);
        let (top, bot) = (28.0, ch - shadow - 28.0);
        if i < 10 {
            digit(&mut segs, i, l, r, top, bot, 5.5);
        } else {
            // ″: two short slanted strokes, high up
            for dx in [-9.0, 9.0] {
                let cx = (l + r) / 2.0 + dx;
                segs.push((cx + 4.0, top, cx - 3.0, top + 26.0, 5.0));
            }
        }
    }
    paint(CELL.0 * CELLS, CELL.1, &chips, &segs, shadow, border)
}

/// The icon left behind when all screens are tucked away: click it to bring them back.
/// The hold-to-confirm ring (thumbstick and trigger holds): `RING_FRAMES` cells side by side,
/// filling clockwise from the top; shown one cell at a time with texture bounds.
pub const RING_PX: u32 = 96;
pub const RING_FRAMES: u32 = 24;

pub fn ring_sheet() -> Vec<u8> {
    let n = RING_PX as f32;
    let (c, r_out, r_in) = (n / 2.0, n / 2.0 - 6.0, n / 2.0 - 24.0);
    let fill = themed(LAVENDER);
    let track = themed(WHITE);
    let w = RING_PX * RING_FRAMES;
    let mut img = vec![0u8; (w * RING_PX * 4) as usize];
    for f in 0..RING_FRAMES {
        let p = (f + 1) as f32 / RING_FRAMES as f32;
        for y in 0..RING_PX {
            for x in 0..RING_PX {
                let (dx, dy) = (x as f32 + 0.5 - c, y as f32 + 0.5 - c);
                let d = dx.hypot(dy);
                // the band, with a black outline 3 px wide on both edges
                let band = (r_out - d).min(d - r_in);
                if band < -0.5 {
                    continue;
                }
                // clockwise from the top
                let a = dx.atan2(-dy).rem_euclid(std::f32::consts::TAU) / std::f32::consts::TAU;
                let col = if band < 3.0 {
                    INK
                } else if a <= p {
                    fill
                } else {
                    track
                };
                let alpha = (band + 0.5).clamp(0.0, 1.0);
                let o = ((y * w + f * RING_PX + x) * 4) as usize;
                img[o..o + 4].copy_from_slice(&[
                    col[0] as u8,
                    col[1] as u8,
                    col[2] as u8,
                    (alpha * 255.0) as u8,
                ]);
            }
        }
    }
    img
}

pub const STASH_PX: u32 = 160;

pub fn stash_icon() -> Vec<u8> {
    let n = STASH_PX as f32;
    let (shadow, border) = (10.0, 7.0);
    let chips = [(4.0, 4.0, n - shadow - 4.0, n - shadow - 4.0, 40.0, LAVENDER)];
    let (cx, cy) = ((n - shadow) / 2.0, (n - shadow) / 2.0);
    let mut segs = Vec::new();
    // three little screens in an arc, outlined
    for (ox, w, h, tilt) in [
        (-34.0f32, 18.0f32, 34.0f32, 8.0f32),
        (0.0, 30.0, 26.0, 0.0),
        (34.0, 18.0, 34.0, -8.0),
    ] {
        let (x0, x1) = (cx + ox - w / 2.0, cx + ox + w / 2.0);
        let (y0, y1) = (cy - 6.0 - h / 2.0, cy - 6.0 + h / 2.0);
        // side screens lean in: shift their outer corners
        let (lt, rt) = if tilt > 0.0 {
            (tilt, 0.0)
        } else {
            (0.0, -tilt)
        };
        let pts = [(x0, y0 - lt), (x1, y0 - rt), (x1, y1 + rt), (x0, y1 + lt)];
        for k in 0..4 {
            let (a, b) = (pts[k], pts[(k + 1) % 4]);
            segs.push((a.0, a.1, b.0, b.1, 4.5));
        }
    }
    // the grab bar under them
    segs.push((cx - 16.0, cy + 34.0, cx + 16.0, cy + 34.0, 5.0));
    paint(STASH_PX, STASH_PX, &chips, &segs, shadow, border)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_draw() {
        let sheet = digit_sheet();
        assert_eq!(sheet.len(), (CELL.0 * CELLS * CELL.1 * 4) as usize);
        // the blank cell is empty, the others are not
        let alpha_at = |x: u32, y: u32| sheet[((y * CELL.0 * CELLS + x) * 4 + 3) as usize];
        assert_eq!(alpha_at(CELL.0 * CELL_BLANK + CELL.0 / 2, CELL.1 / 2), 0);
        assert_eq!(alpha_at(CELL.0 * 3 + 12, CELL.1 / 2), 255);
        let icon = stash_icon();
        assert_eq!(icon[((STASH_PX / 2 * STASH_PX + 20) * 4 + 3) as usize], 255);
        if let Ok(p) = std::env::var("ART_PPM") {
            let (w, h) = (CELL.0 * CELLS, CELL.1 + STASH_PX);
            let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
            for y in 0..h {
                for x in 0..w {
                    let px = if y < CELL.1 {
                        let o = ((y * w + x) * 4) as usize;
                        [sheet[o], sheet[o + 1], sheet[o + 2], sheet[o + 3]]
                    } else if x < STASH_PX {
                        let o = (((y - CELL.1) * STASH_PX + x) * 4) as usize;
                        [icon[o], icon[o + 1], icon[o + 2], icon[o + 3]]
                    } else {
                        [0, 0, 0, 0]
                    };
                    let a = px[3] as u32;
                    out.extend(
                        [0, 1, 2].map(|k| ((px[k] as u32 * a + 120 * (255 - a)) / 255) as u8),
                    );
                }
            }
            std::fs::write(p, out).unwrap();
        }
    }
}

/// Tooltip labels, one row each in `tooltips.mask` (rendered by
/// packaging/icon/make_tooltips.py, same order).
pub const TIP_PX: (u32, u32) = (420, 64);
pub const TIPS: usize = 11;
pub mod tip {
    pub const SMALLER: usize = 0;
    pub const BIGGER: usize = 1;
    pub const MOVE: usize = 2;
    pub const TURN: usize = 3;
    pub const CURVE: usize = 4;
    pub const MOVE_ALL: usize = 5;
    pub const TUCK: usize = 6;
    pub const ROTATE: usize = 7;
    pub const ADD: usize = 8;
    pub const REMOVE: usize = 9;
    pub const STICK: usize = 10;
}
static TIP_MASK: &[u8] = include_bytes!("../assets/tooltips.mask");

/// All tooltips as one image (rows of TIP_PX): white chips sized to their text, black
/// outline and hard shadow, black text.
pub fn tooltip_sheet() -> Vec<u8> {
    let (w, h) = TIP_PX;
    let (shadow, border) = (6.0, 4.0);
    let mut chips = Vec::new();
    for r in 0..TIPS as u32 {
        let row = &TIP_MASK[(r * h * w) as usize..((r + 1) * h * w) as usize];
        let cols = (0..w).filter(|&x| (0..h).any(|y| row[(y * w + x) as usize] > 0));
        let (x0, x1) = cols.fold((w, 0), |(a, b), x| (a.min(x), b.max(x)));
        let y0 = (r * h) as f32;
        chips.push((
            x0 as f32 - 20.0,
            y0 + 3.0,
            x1 as f32 + 20.0,
            y0 + h as f32 - shadow - 3.0,
            14.0,
            WHITE,
        ));
    }
    let mut img = paint(w, h * TIPS as u32, &chips, &[], shadow, border);
    let ink = ink_on(Some(WHITE));
    for (i, &m) in TIP_MASK.iter().enumerate() {
        if m > 0 {
            let k = m as f32 / 255.0;
            for c in 0..3 {
                img[i * 4 + c] = (img[i * 4 + c] as f32 * (1.0 - k) + ink[c] * k) as u8;
            }
        }
    }
    img
}

#[cfg(test)]
mod tip_tests {
    #[test]
    fn tooltips_draw() {
        assert_eq!(
            super::TIP_MASK.len(),
            (super::TIP_PX.0 * super::TIP_PX.1) as usize * super::TIPS
        );
        let img = super::tooltip_sheet();
        if let Ok(p) = std::env::var("TIP_PPM") {
            let (w, h) = (super::TIP_PX.0, super::TIP_PX.1 * super::TIPS as u32);
            let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
            for px in img.as_chunks::<4>().0 {
                let a = px[3] as u32;
                out.extend([0, 1, 2].map(|k| ((px[k] as u32 * a + 120 * (255 - a)) / 255) as u8));
            }
            std::fs::write(p, out).unwrap();
        }
    }
}

#[cfg(test)]
mod ring_tests {
    #[test]
    fn ring_fills_up() {
        let img = super::ring_sheet();
        let (n, f) = (super::RING_PX, super::RING_FRAMES);
        assert_eq!(img.len(), (n * f * n * 4) as usize);
        // top of the band, mid-thickness: filled in the last frame
        let at = |frame: u32, x: u32, y: u32| ((y * n * f + frame * n + x) * 4) as usize;
        assert_eq!(img[at(f - 1, n / 2, 20) + 3], 255);
        if let Ok(p) = std::env::var("RING_PPM") {
            let mut out = format!("P6\n{} {n}\n255\n", n * f).into_bytes();
            for px in img.as_chunks::<4>().0 {
                let a = px[3] as u32;
                out.extend([0, 1, 2].map(|k| ((px[k] as u32 * a + 90 * (255 - a)) / 255) as u8));
            }
            std::fs::write(p, out).unwrap();
        }
    }
}

//! Arrange the Mac's displays the way the screens sit in VR, so the mouse moves from one to the
//! next where they meet (like dragging them in System Settings → Displays, done for you).

use objc2_core_graphics::{
    CGBeginDisplayConfiguration, CGCompleteDisplayConfiguration, CGConfigureDisplayOrigin,
    CGConfigureOption, CGDisplayBounds, CGMainDisplayID,
};
use proto::ScreenRect;
use tracing::{info, warn};

/// One display to place: its id, where its screen is in VR, and its size in points.
pub struct Item {
    pub cg_id: u32,
    pub rect: ScreenRect,
    pub pts: (f64, f64),
}

/// Where each display's top-left corner goes, in macOS's global point space (main display at
/// the origin, y down). The main display itself is never moved.
///
/// Screens are mapped at the main screen's scale, then pushed so that neighbours in VR touch
/// edge to edge on the Mac (displays have different points per metre, so plain scaling would
/// make them overlap or leave gaps). macOS tidies any remaining small gaps.
pub fn origins(main_id: u32, main_pts: (f64, f64), items: &[Item]) -> Vec<(u32, i32, i32)> {
    let main = items.iter().find(|i| i.cg_id == main_id);
    let mut others: Vec<&Item> = items.iter().filter(|i| i.cg_id != main_id).collect();
    let Some(scale_from) = main.or(others.first().copied()) else {
        return Vec::new();
    };
    let k = scale_from.pts.0 / scale_from.rect.w.max(0.01) as f64;
    let (ref_x, ref_y, at_x, at_y) = match main {
        Some(m) => (
            m.rect.cx as f64,
            m.rect.cy as f64,
            main_pts.0 / 2.0,
            main_pts.1 / 2.0,
        ),
        None => {
            // the main display is not in VR: keep the VR group together, to its right
            let left = others
                .iter()
                .map(|i| (i.rect.cx - i.rect.w / 2.0) as f64)
                .fold(f64::MAX, f64::min);
            let cy = others.iter().map(|i| i.rect.cy as f64).sum::<f64>() / others.len() as f64;
            (left, cy, main_pts.0, main_pts.1 / 2.0)
        }
    };
    // VR edges (x right, y up)
    let edges = |r: &ScreenRect| {
        let (w, h) = (r.w as f64 / 2.0, r.h as f64 / 2.0);
        (
            r.cx as f64 - w,
            r.cx as f64 + w,
            r.cy as f64 - h,
            r.cy as f64 + h,
        )
    };
    // placed: VR rect + Mac frame (x, y, w, h)
    let mut placed: Vec<(ScreenRect, f64, f64, f64, f64)> = Vec::new();
    if let Some(m) = main {
        placed.push((m.rect, 0.0, 0.0, main_pts.0, main_pts.1));
    }
    // nearest to the middle first, so each one can lean on an already placed neighbour
    others.sort_by(|a, b| {
        let d = |i: &Item| (i.rect.cx as f64 - ref_x).hypot(i.rect.cy as f64 - ref_y);
        d(a).total_cmp(&d(b))
    });
    const SLACK: f64 = 0.06; // metres: screens this close count as touching
    let mut out = Vec::new();
    for i in others {
        let (l, r, b, t) = edges(&i.rect);
        let (w, h) = i.pts;
        // centre mapped at the main scale
        let mut x = at_x + (i.rect.cx as f64 - ref_x) * k - w / 2.0;
        let mut y = at_y - (i.rect.cy as f64 - ref_y) * k - h / 2.0;
        for &(pr, px, py, pw, ph) in &placed {
            let (pl, prr, pb, pt) = edges(&pr);
            let v_overlap = b < pt && t > pb;
            let h_overlap = l < prr && r > pl;
            if v_overlap && l >= prr - SLACK {
                x = px + pw; // to its right: left edge on its right edge
            } else if v_overlap && r <= pl + SLACK {
                x = px - w;
            }
            if h_overlap && b >= pt - SLACK {
                y = py - h; // above it
            } else if h_overlap && t <= pb + SLACK {
                y = py + ph;
            }
        }
        placed.push((i.rect, x, y, w, h));
        out.push((i.cg_id, x.round() as i32, y.round() as i32));
    }
    out
}

/// Apply an arrangement from the headset. `displays` maps the stream's display numbers to
/// CoreGraphics display ids.
pub fn apply(rects: &[ScreenRect], cg_of: impl Fn(u32) -> Option<u32>) {
    let main_id = CGMainDisplayID();
    let size = |id: u32| {
        let b = CGDisplayBounds(id);
        (b.size.width, b.size.height)
    };
    let items: Vec<Item> = rects
        .iter()
        .filter_map(|r| {
            cg_of(r.display).map(|cg_id| Item {
                cg_id,
                rect: *r,
                pts: size(cg_id),
            })
        })
        .collect();
    let want = origins(main_id, size(main_id), &items);
    let moved = want.iter().any(|&(id, x, y)| {
        let b = CGDisplayBounds(id);
        (b.origin.x - x as f64).abs() > 4.0 || (b.origin.y - y as f64).abs() > 4.0
    });
    if !moved {
        return;
    }
    let mut cfg = std::ptr::null_mut();
    unsafe {
        if CGBeginDisplayConfiguration(&mut cfg).0 != 0 {
            warn!("arrange: could not start a display configuration");
            return;
        }
        for &(id, x, y) in &want {
            CGConfigureDisplayOrigin(cfg, id, x, y);
        }
        let err = CGCompleteDisplayConfiguration(cfg, CGConfigureOption::ForSession);
        if err.0 != 0 {
            warn!("arrange: macOS refused the arrangement ({})", err.0);
            return;
        }
    }
    info!("arranged {} displays to match the headset", want.len());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(display: u32, cx: f32, cy: f32, w: f32, h: f32) -> ScreenRect {
        ScreenRect {
            display,
            cx,
            cy,
            w,
            h,
        }
    }

    #[test]
    fn right_of_main_in_vr_is_right_of_main_on_the_mac() {
        let main = Item {
            cg_id: 1,
            rect: rect(0, 0.0, 0.0, 1.0, 0.65),
            pts: (1512.0, 982.0),
        };
        // 1 m screen whose left edge meets main's right edge (3 cm gap), level centres
        let right = Item {
            cg_id: 2,
            rect: rect(1, 1.03, 0.0, 1.0, 0.5625),
            pts: (1920.0, 1080.0),
        };
        // one above main
        let above = Item {
            cg_id: 3,
            rect: rect(2, 0.0, 0.62, 1.0, 0.5625),
            pts: (1920.0, 1080.0),
        };
        let o = origins(1, (1512.0, 982.0), &[main, right, above]);
        let get = |id| o.iter().find(|x| x.0 == id).copied().unwrap();
        let (_, rx, ry) = get(2);
        assert_eq!(rx, 1512, "left edge on main's right edge");
        assert!((ry + 1080 / 2 - 491).abs() < 5, "centres level"); // y centre = main centre
        let (_, _ax, ay) = get(3);
        assert!(ay < 0, "above main has negative y"); // macOS y grows downward
        assert!(!o.iter().any(|x| x.0 == 1), "main never moves");
    }
}

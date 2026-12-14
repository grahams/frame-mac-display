//! Where each screen sits in the room, remembered between sessions.
//!
//! Saved to `~/.config/frame-mac-display/layout.json`, keyed by Mac name + display name, in
//! SteamVR's standing space (which the Frame keeps fixed to your room).

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::openvr::sys::HmdMatrix34_t;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    /// Centre of the screen (metres, standing space).
    pub pos: [f32; 3],
    /// Rotation about the vertical axis; the screen's front faces +Z rotated by this.
    pub yaw: f32,
    pub width_m: f32,
    /// 0 = flat. OpenVR curvature (fraction of a circle the overlay spans).
    pub curvature: f32,
}

impl Placement {
    pub fn transform(&self) -> HmdMatrix34_t {
        let (s, c) = self.yaw.sin_cos();
        let [x, y, z] = self.pos;
        HmdMatrix34_t {
            m: [[c, 0.0, s, x], [0.0, 1.0, 0.0, y], [-s, 0.0, c, z]],
        }
    }

    /// The same screen's grab bar: centred just under the bottom edge, slightly in front.
    pub fn bar_transform(&self, screen_height_m: f32, bar_height_m: f32) -> HmdMatrix34_t {
        let (s, c) = self.yaw.sin_cos();
        let [x, y, z] = self.pos;
        let dy = -(screen_height_m / 2.0 + 0.02 + bar_height_m / 2.0);
        let fwd = 0.01; // towards the viewer, along the screen's +Z
        HmdMatrix34_t {
            m: [
                [c, 0.0, s, x + s * fwd],
                [0.0, 1.0, 0.0, y + dy],
                [-s, 0.0, c, z + c * fwd],
            ],
        }
    }

    /// Turn to face a point (the headset), keeping the screen upright.
    pub fn face(&mut self, eye: [f32; 3]) {
        let (dx, dz) = (eye[0] - self.pos[0], eye[2] - self.pos[2]);
        if dx.hypot(dz) > 0.05 {
            self.yaw = dx.atan2(dz);
        }
    }
}

/// Where the viewer is and which way they face (yaw about +Y, 0 = looking down +Z).
pub fn viewer(hmd: Option<&HmdMatrix34_t>) -> ([f32; 3], f32) {
    match hmd {
        Some(m) => {
            let m = &m.m;
            let (fx, fz) = (-m[0][2], -m[2][2]);
            ([m[0][3], m[1][3], m[2][3]], fx.atan2(fz))
        }
        None => ([0.0, 1.4, 0.0], std::f32::consts::PI), // looking down -Z
    }
}

/// How far left of straight ahead a point is, in radians (positive = to the left).
pub fn bearing(eye: [f32; 3], fwd_yaw: f32, pos: [f32; 3]) -> f32 {
    let a = (pos[0] - eye[0]).atan2(pos[2] - eye[2]) - fwd_yaw;
    (a + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI
}

/// Screens side by side in one curved row centred on where the viewer looks, all at the same
/// height and distance. `widths` are in left-to-right order.
pub fn arrange_row(
    hmd: Option<&HmdMatrix34_t>,
    widths: &[f32],
    dist: f32,
    curvature: &[f32],
) -> Vec<Placement> {
    let (eye, fwd_yaw) = viewer(hmd);
    let gap = 0.05;
    let total: f32 = widths.iter().sum::<f32>() + gap * widths.len().saturating_sub(1) as f32;
    let mut x = -total / 2.0;
    widths
        .iter()
        .enumerate()
        .map(|(i, &w)| {
            let offset = x + w / 2.0;
            x += w + gap;
            let a = fwd_yaw - offset / dist;
            let mut p = Placement {
                pos: [
                    eye[0] + a.sin() * dist,
                    eye[1] - 0.08,
                    eye[2] + a.cos() * dist,
                ],
                yaw: 0.0,
                width_m: w,
                curvature: curvature.get(i).copied().unwrap_or(0.0),
            };
            p.face(eye);
            p
        })
        .collect()
}

/// After a drag: line a screen up with its neighbours when it is nearly level with one
/// (centre heights within 6 cm) or nearly the same distance away (within 8 cm).
pub fn snap(p: &mut Placement, others: &[Placement], eye: [f32; 3]) {
    let dist = |q: &[f32; 3]| (q[0] - eye[0]).hypot(q[2] - eye[2]);
    if let Some(o) = others
        .iter()
        .filter(|o| (o.pos[1] - p.pos[1]).abs() < 0.06)
        .min_by(|a, b| {
            (a.pos[1] - p.pos[1])
                .abs()
                .total_cmp(&(b.pos[1] - p.pos[1]).abs())
        })
    {
        p.pos[1] = o.pos[1];
    }
    let d = dist(&p.pos);
    if let Some(o) = others
        .iter()
        .map(|o| dist(&o.pos))
        .filter(|od| (od - d).abs() < 0.08)
        .min_by(|a, b| (a - d).abs().total_cmp(&(b - d).abs()))
        && d > 0.05
    {
        let k = o / d;
        p.pos[0] = eye[0] + (p.pos[0] - eye[0]) * k;
        p.pos[2] = eye[2] + (p.pos[2] - eye[2]) * k;
    }
    p.face(eye);
}

/// Default arrangement: a gentle arc around the viewer, the first screen straight ahead and the
/// others alternating right and left of it.
pub fn default_placements(
    hmd: Option<&HmdMatrix34_t>,
    widths: &[f32],
    dist: f32,
) -> Vec<Placement> {
    let (eye, fwd_yaw) = viewer(hmd);
    let gap = 0.05;
    let mut out = Vec::new();
    let (mut right_edge, mut left_edge) = (0.0f32, 0.0f32);
    for (i, &w) in widths.iter().enumerate() {
        // Arc length along a circle of radius `dist` → angle from straight ahead.
        let offset = if i == 0 {
            right_edge = w / 2.0;
            left_edge = -w / 2.0;
            0.0
        } else if i % 2 == 1 {
            let o = right_edge + gap + w / 2.0;
            right_edge = o + w / 2.0;
            o
        } else {
            let o = left_edge - gap - w / 2.0;
            left_edge = o - w / 2.0;
            o
        };
        // Positive offset = to the viewer's right = clockwise seen from above.
        let a = fwd_yaw - offset / dist;
        let pos = [
            eye[0] + a.sin() * dist,
            eye[1] - 0.08,
            eye[2] + a.cos() * dist,
        ];
        let mut p = Placement {
            pos,
            yaw: 0.0,
            width_m: w,
            curvature: 0.0,
        };
        p.face(eye);
        out.push(p);
    }
    out
}

#[derive(Serialize, Deserialize, Default)]
pub struct Layouts {
    /// "Mac name/display name" → placement.
    pub screens: HashMap<String, Placement>,
    /// Last Mac connected to (for automatic reconnection).
    #[serde(default)]
    pub last_host: Option<String>,
}

pub fn config_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| "/tmp".into());
    base.join("frame-mac-display")
}

impl Layouts {
    fn path() -> PathBuf {
        config_dir().join("layout.json")
    }

    pub fn load() -> Self {
        std::fs::read(Self::path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let _ = std::fs::create_dir_all(config_dir());
        if let Ok(b) = serde_json::to_vec_pretty(self) {
            let tmp = Self::path().with_extension("tmp");
            if std::fs::write(&tmp, b).is_ok() {
                let _ = std::fs::rename(tmp, Self::path());
            }
        }
    }

    pub fn key(host: &str, display: &str) -> String {
        format!("{host}/{display}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_arc_faces_viewer() {
        let ps = default_placements(None, &[1.6, 1.6, 1.6], 1.4);
        assert_eq!(ps.len(), 3);
        // first screen straight ahead (-Z), others to the right then the left
        assert!(ps[0].pos[2] < -1.3 && ps[0].pos[0].abs() < 1e-4);
        assert!(ps[1].pos[0] > 0.5 && ps[2].pos[0] < -0.5);
        for p in &ps {
            // facing the origin: +Z of the screen points back at the eye
            let t = p.transform().m;
            let to_eye = [-p.pos[0], 0.0, -p.pos[2]];
            let dot = t[0][2] * to_eye[0] + t[2][2] * to_eye[2];
            assert!(dot > 0.0);
        }
    }

    #[test]
    fn arrange_row_left_to_right_level() {
        let ps = arrange_row(None, &[0.9, 0.9, 0.9], 1.1, &[]);
        let (eye, fwd) = viewer(None);
        let b: Vec<f32> = ps.iter().map(|p| bearing(eye, fwd, p.pos)).collect();
        assert!(b[0] > b[1] && b[1] > b[2], "{b:?}");
        assert!(b[1].abs() < 1e-4);
        assert!(ps.iter().all(|p| (p.pos[1] - ps[0].pos[1]).abs() < 1e-6));
    }

    #[test]
    fn snap_levels_close_screens() {
        let eye = [0.0, 1.4, 0.0];
        let other = Placement {
            pos: [0.0, 1.3, -1.1],
            yaw: 0.0,
            width_m: 1.0,
            curvature: 0.0,
        };
        let mut p = Placement {
            pos: [1.0, 1.34, -0.5],
            yaw: 0.0,
            width_m: 1.0,
            curvature: 0.0,
        };
        snap(&mut p, &[other], eye);
        assert!((p.pos[1] - 1.3).abs() < 1e-6);
        let d = p.pos[0].hypot(p.pos[2]);
        assert!((d - 1.1).abs() < 0.08);
        let mut far = Placement {
            pos: [1.0, 2.0, -0.5],
            yaw: 0.0,
            width_m: 1.0,
            curvature: 0.0,
        };
        snap(&mut far, &[other], eye);
        assert_eq!(far.pos[1], 2.0);
    }

    #[test]
    fn layout_roundtrip() {
        let mut l = Layouts::default();
        l.screens.insert(
            Layouts::key("Mac", "Main"),
            Placement {
                pos: [1.0, 2.0, 3.0],
                yaw: 0.5,
                width_m: 1.2,
                curvature: 0.1,
            },
        );
        let b = serde_json::to_vec(&l).unwrap();
        let back: Layouts = serde_json::from_slice(&b).unwrap();
        assert_eq!(back.screens[&Layouts::key("Mac", "Main")].width_m, 1.2);
    }
}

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
    /// Tilt: positive turns the screen's face downwards (for a screen above you). Screens never
    /// roll: their top edge stays level.
    #[serde(default)]
    pub pitch: f32,
    /// The display's width / height when this was saved (0 = unknown). When a display comes
    /// back turned (portrait ↔ landscape), the screen is resized to match.
    #[serde(default)]
    pub aspect: f32,
}

pub type Mat3 = [[f32; 3]; 3];

pub fn mat_mul(a: &Mat3, b: &Mat3) -> Mat3 {
    let mut m = [[0.0; 3]; 3];
    for (r, row) in m.iter_mut().enumerate() {
        for (c, v) in row.iter_mut().enumerate() {
            *v = (0..3).map(|k| a[r][k] * b[k][c]).sum();
        }
    }
    m
}

pub fn transpose(a: &Mat3) -> Mat3 {
    [0, 1, 2].map(|r| [0, 1, 2].map(|c| a[c][r]))
}

/// The rotation part of an OpenVR pose.
pub fn rotation_of(m: &HmdMatrix34_t) -> Mat3 {
    [0, 1, 2].map(|r| [0, 1, 2].map(|c| m.m[r][c]))
}

fn wrap(a: f32) -> f32 {
    (a + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI
}

impl Placement {
    pub fn new(pos: [f32; 3], width_m: f32) -> Self {
        Placement {
            pos,
            yaw: 0.0,
            width_m,
            curvature: 0.0,
            pitch: 0.0,
            aspect: 0.0,
        }
    }

    /// Yaw about +Y, then pitch about the screen's own X axis.
    pub fn rotation(&self) -> Mat3 {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        [
            [cy, sy * sp, sy * cp],
            [0.0, cp, -sp],
            [-sy, cy * sp, cy * cp],
        ]
    }

    /// Take yaw and pitch from any rotation (e.g. the controller's while dragging); its roll
    /// is dropped so the screen stays level.
    pub fn set_rotation(&mut self, r: &Mat3) {
        let n = [r[0][2], r[1][2], r[2][2]]; // where the screen faces
        self.pitch = (-n[1]).clamp(-1.0, 1.0).asin().clamp(-1.4, 1.4);
        if n[0].hypot(n[2]) > 1e-4 {
            self.yaw = n[0].atan2(n[2]);
        }
    }

    fn pose(&self, local: [f32; 3]) -> HmdMatrix34_t {
        let r = self.rotation();
        let t = [0, 1, 2].map(|i| self.pos[i] + (0..3).map(|k| r[i][k] * local[k]).sum::<f32>());
        HmdMatrix34_t {
            m: [0, 1, 2].map(|i| [r[i][0], r[i][1], r[i][2], t[i]]),
        }
    }

    pub fn transform(&self) -> HmdMatrix34_t {
        self.pose([0.0; 3])
    }

    /// The number badge shown while arranging: in the middle of the screen, just in front.
    pub fn badge_transform(&self) -> HmdMatrix34_t {
        self.pose([0.0, 0.0, 0.03])
    }

    /// The same screen's bar: centred just under the bottom edge, slightly in front.
    pub fn bar_transform(&self, screen_height_m: f32, bar_height_m: f32) -> HmdMatrix34_t {
        self.pose([
            0.0,
            -(screen_height_m / 2.0 + 0.02 + bar_height_m / 2.0),
            0.01,
        ])
    }

    /// Screen height in metres (16:9 assumed until the display's shape is known).
    pub fn height_m(&self) -> f32 {
        self.width_m
            / if self.aspect > 0.0 {
                self.aspect
            } else {
                16.0 / 9.0
            }
    }

    /// Fit a display whose shape is `aspect` (width / height). If it was saved the other way
    /// round (the display was turned), the long edge swaps: same physical screen, on its side.
    pub fn fit_aspect(&mut self, aspect: f32) {
        if self.aspect > 0.0 && (self.aspect > 1.0) != (aspect > 1.0) {
            self.width_m = (self.width_m / self.aspect).clamp(0.3, 4.0); // = the old height
        }
        self.aspect = aspect;
    }

    /// Turn to face a point (the headset), upright.
    pub fn face(&mut self, eye: [f32; 3]) {
        let (dx, dz) = (eye[0] - self.pos[0], eye[2] - self.pos[2]);
        if dx.hypot(dz) > 0.05 {
            self.yaw = dx.atan2(dz);
        }
        self.pitch = 0.0;
    }

    /// Nearly facing the viewer → exactly facing; nearly upright → exactly upright.
    pub fn square_up(&mut self, eye: [f32; 3]) {
        let (dx, dz) = (eye[0] - self.pos[0], eye[2] - self.pos[2]);
        if dx.hypot(dz) > 0.05 {
            let facing = dx.atan2(dz);
            if wrap(self.yaw - facing).abs() < 10f32.to_radians() {
                self.yaw = facing;
            }
        }
        if self.pitch.abs() < 6f32.to_radians() {
            self.pitch = 0.0;
        }
    }

    /// The next spot to the viewer's right of this screen, at the same distance and height,
    /// for a new screen of width `w`.
    pub fn beside(&self, eye: [f32; 3], w: f32) -> Placement {
        let (dx, dz) = (self.pos[0] - eye[0], self.pos[2] - eye[2]);
        let dist = dx.hypot(dz).max(0.3);
        let a = dx.atan2(dz) - (self.width_m / 2.0 + 0.05 + w / 2.0) / dist;
        let mut p = Placement::new(
            [
                eye[0] + a.sin() * dist,
                self.pos[1],
                eye[2] + a.cos() * dist,
            ],
            w,
        );
        p.face(eye);
        p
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
                pitch: 0.0,
                aspect: 0.0,
            };
            p.face(eye);
            p
        })
        .collect()
}

/// Live snapping while a screen is dragged, so screens line up exactly:
/// - depth: the same distance from you as a neighbour (within 10 cm), else 5 cm steps;
/// - height: centre, top or bottom level with a neighbour (within 6 cm), else 5 cm steps;
/// - side by side: an edge next to a neighbour's edge (within 8 cm), 3 cm apart, on the
///   same curve around you;
/// - facing you when nearly facing you, upright when nearly upright.
///
/// `raw` is where the controller puts the screen; the result is where it is shown.
pub fn snap_live(raw: &Placement, others: &[Placement], eye: [f32; 3]) -> Placement {
    const GRID: f32 = 0.05;
    const GAP: f32 = 0.03;
    let mut p = *raw;
    let (dx, dz) = (p.pos[0] - eye[0], p.pos[2] - eye[2]);
    let mut d = dx.hypot(dz);
    if d < 0.2 {
        return p; // right at your head: leave it alone
    }
    let mut a = dx.atan2(dz);
    let dist_of = |q: &Placement| (q.pos[0] - eye[0]).hypot(q.pos[2] - eye[2]);
    let nearest = |cands: &mut dyn Iterator<Item = f32>, v: f32, within: f32| {
        cands
            .filter(|c| (c - v).abs() < within)
            .min_by(|x, y| (x - v).abs().total_cmp(&(y - v).abs()))
    };

    // depth
    d = nearest(&mut others.iter().map(dist_of), d, 0.10)
        .unwrap_or_else(|| (d / GRID).round() * GRID);

    // height: my centre such that centres, tops or bottoms line up
    let h = p.height_m();
    let y = p.pos[1];
    let cands = others.iter().flat_map(|o| {
        let oh = o.height_m();
        [
            o.pos[1],
            o.pos[1] + oh / 2.0 - h / 2.0,
            o.pos[1] - oh / 2.0 + h / 2.0,
        ]
    });
    p.pos[1] = nearest(&mut cands.collect::<Vec<_>>().into_iter(), y, 0.06)
        .unwrap_or_else(|| eye[1] + ((y - eye[1]) / GRID).round() * GRID);

    // side by side: angles (around you, at my distance) where my edge meets a neighbour's
    let side = others.iter().flat_map(|o| {
        let ob = (o.pos[0] - eye[0]).atan2(o.pos[2] - eye[2]);
        let off = (o.width_m / 2.0 + GAP + p.width_m / 2.0) / d;
        [ob + off, ob - off]
    });
    let wrap = |x: f32| {
        (x + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI
    };
    if let Some(t) = side.min_by(|x, y| wrap(x - a).abs().total_cmp(&wrap(y - a).abs()))
        && wrap(t - a).abs() * d < 0.08
    {
        a = t;
    }

    p.pos[0] = eye[0] + a.sin() * d;
    p.pos[2] = eye[2] + a.cos() * d;
    p.square_up(eye);
    p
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
            pitch: 0.0,
            aspect: 0.0,
        };
        p.face(eye);
        out.push(p);
    }
    out
}

#[derive(Serialize, Deserialize)]
pub struct Layouts {
    /// "Mac name/display name" → placement.
    pub screens: HashMap<String, Placement>,
    /// Last Mac connected to (for automatic reconnection).
    #[serde(default)]
    pub last_host: Option<String>,
    /// Which tracking space the placements are in: "room" (raw, unaffected by recentring).
    /// Older files are in SteamVR's standing space and are converted once.
    #[serde(default)]
    pub space: String,
    /// How solid the screens are: 1 = opaque; lower lets the room show through.
    #[serde(default = "opaque")]
    pub opacity: f32,
}

fn opaque() -> f32 {
    1.0
}

pub fn config_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| "/tmp".into());
    base.join("frame-mac-display")
}

impl Default for Layouts {
    fn default() -> Self {
        Layouts {
            screens: HashMap::new(),
            last_host: None,
            space: "room".into(),
            opacity: 1.0,
        }
    }
}

impl Layouts {
    /// Move placements saved in standing space into the room space, given the room → standing
    /// transform (OpenVR's raw-zero-pose-to-standing pose).
    pub fn convert_from_standing(&mut self, raw_to_standing: &HmdMatrix34_t) {
        let r = rotation_of(raw_to_standing);
        let rt = transpose(&r);
        let t = [0, 1, 2].map(|i| raw_to_standing.m[i][3]);
        for p in self.screens.values_mut() {
            let d = [0, 1, 2].map(|i| p.pos[i] - t[i]);
            p.pos = [0, 1, 2].map(|i| (0..3).map(|k| rt[i][k] * d[k]).sum());
            let rot = mat_mul(&rt, &p.rotation());
            p.set_rotation(&rot);
        }
        self.space = "room".into();
    }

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
    fn snap_live_lines_screens_up() {
        let eye = [0.0, 1.4, 0.0];
        let mut a = Placement::new([0.0, 1.3, -1.2], 1.0);
        a.aspect = 16.0 / 9.0;
        a.face(eye);
        // a second screen dropped roughly to the right, a bit off in depth, height and gap
        // near where it would sit edge to edge (5 cm along the curve off), 5 cm deeper, 3 cm higher
        let t = std::f32::consts::PI - (0.5 + 0.03 + 0.5) / 1.2 + 0.05 / 1.2;
        let mut raw = Placement::new([t.sin() * 1.25, 1.33, t.cos() * 1.25], 1.0);
        raw.aspect = 16.0 / 9.0;
        raw.face(eye);
        raw.yaw += 0.05;
        let p = snap_live(&raw, &[a], eye);
        let dist = |q: &Placement| q.pos[0].hypot(q.pos[2]);
        assert!((dist(&p) - 1.2).abs() < 1e-4, "same depth: {}", dist(&p));
        assert!((p.pos[1] - 1.3).abs() < 1e-5, "same height");
        // edge to edge: angle between centres = (half widths + gap) / distance
        let ang = |q: &Placement| q.pos[0].atan2(q.pos[2]);
        let want = (0.5 + 0.03 + 0.5) / 1.2;
        assert!(((ang(&a) - ang(&p)).abs() - want).abs() < 1e-4);
        // squared up to face you
        let mut f = p;
        f.face(eye);
        assert!((p.yaw - f.yaw).abs() < 1e-5);

        // far from anything: plain 5 cm grid
        let lone = snap_live(&Placement::new([3.0, 2.12, 0.0], 1.0), &[a], eye);
        assert!(((lone.pos[1] - 1.4) / 0.05 - ((lone.pos[1] - 1.4) / 0.05).round()).abs() < 1e-3);
        assert!(
            ((lone.pos[0].hypot(lone.pos[2]) / 0.05) % 1.0)
                .min(1.0 - (lone.pos[0].hypot(lone.pos[2]) / 0.05) % 1.0)
                < 1e-3
        );
    }

    #[test]
    fn rotation_roundtrip_and_old_files() {
        let mut p = Placement::new([0.0, 1.0, -1.0], 1.0);
        p.yaw = 0.7;
        p.pitch = -0.3;
        let r = p.rotation();
        let mut q = Placement::new([0.0; 3], 1.0);
        q.set_rotation(&r);
        assert!((q.yaw - 0.7).abs() < 1e-5 && (q.pitch + 0.3).abs() < 1e-5);
        // orthonormal
        let i = mat_mul(&r, &transpose(&r));
        assert!((0..3).all(|k| (i[k][k] - 1.0).abs() < 1e-5));
        // files written before pitch existed still load
        let old: Placement =
            serde_json::from_str(r#"{"pos":[0,1,2],"yaw":0.5,"width_m":1.0,"curvature":0.0}"#)
                .unwrap();
        assert_eq!(old.pitch, 0.0);
    }

    #[test]
    fn square_up_snaps_small_angles_only() {
        let eye = [0.0, 1.4, 0.0];
        let mut p = Placement::new([0.0, 1.4, -1.0], 1.0);
        p.face(eye);
        let facing = p.yaw;
        p.yaw += 0.1;
        p.pitch = 0.05;
        p.square_up(eye);
        assert!((p.yaw - facing).abs() < 1e-6 && p.pitch == 0.0);
        p.yaw += 0.5;
        p.pitch = 0.4;
        p.square_up(eye);
        assert!((p.yaw - facing - 0.5).abs() < 1e-6 && p.pitch == 0.4);
    }

    #[test]
    fn convert_from_standing_undoes_the_offset() {
        // standing = raw turned 90° and shifted
        let (sn, cs) = 1.0f32.sin_cos();
        let m = HmdMatrix34_t {
            m: [
                [cs, 0.0, sn, 1.0],
                [0.0, 1.0, 0.0, 0.5],
                [-sn, 0.0, cs, -2.0],
            ],
        };
        let mut raw = Placement::new([0.3, 1.2, -1.0], 1.0);
        raw.yaw = 0.2;
        // the same placement expressed in standing space
        let r = rotation_of(&m);
        let mut std_p = raw;
        std_p.pos =
            [0, 1, 2].map(|i| (0..3).map(|k| r[i][k] * raw.pos[k]).sum::<f32>() + m.m[i][3]);
        std_p.set_rotation(&mat_mul(&r, &raw.rotation()));
        let mut l = Layouts::default();
        l.screens.insert("a".into(), std_p);
        l.convert_from_standing(&m);
        let back = l.screens["a"];
        assert!(
            (0..3).all(|i| (back.pos[i] - raw.pos[i]).abs() < 1e-5),
            "{back:?}"
        );
        assert!((back.yaw - raw.yaw).abs() < 1e-5);
        assert_eq!(l.space, "room");
    }

    #[test]
    fn turning_a_display_keeps_its_size() {
        let mut p = Placement::new([0.0; 3], 0.96);
        p.fit_aspect(16.0 / 9.0);
        assert_eq!(p.width_m, 0.96);
        p.fit_aspect(16.0 / 9.0); // same shape again: unchanged
        assert_eq!(p.width_m, 0.96);
        p.fit_aspect(9.0 / 16.0); // now portrait: width = old height
        assert!((p.width_m - 0.54).abs() < 1e-4);
        p.fit_aspect(16.0 / 9.0); // and back
        assert!((p.width_m - 0.96).abs() < 1e-4);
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
                pitch: 0.0,
                aspect: 0.0,
            },
        );
        let b = serde_json::to_vec(&l).unwrap();
        let back: Layouts = serde_json::from_slice(&b).unwrap();
        assert_eq!(back.screens[&Layouts::key("Mac", "Main")].width_m, 1.2);
    }
}

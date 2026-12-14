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

/// Sizes the + / − buttons step through (diagonal, inches): common monitor and TV sizes.
pub const STANDARD_SIZES_IN: [f32; 24] = [
    15.0, 17.0, 20.0, 22.0, 24.0, 27.0, 30.0, 32.0, 34.0, 38.0, 40.0, 43.0, 49.0, 55.0, 60.0, 65.0,
    70.0, 75.0, 85.0, 98.0, 110.0, 120.0, 140.0, 160.0,
];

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

    /// A point on (or in front of) the screen, in the screen's own frame, as a pose.
    pub fn pose(&self, local: [f32; 3]) -> HmdMatrix34_t {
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
    /// Screen size as a monitor would be sold: the diagonal in inches.
    pub fn diagonal_in(&self) -> f32 {
        self.width_m.hypot(self.height_m()) / 0.0254
    }

    /// Resize to a diagonal (whole inches), keeping the shape.
    pub fn set_diagonal_in(&mut self, inches: f32) {
        let k = self.width_m / self.width_m.hypot(self.height_m());
        self.width_m = (inches.round() * 0.0254 * k).clamp(0.3, 4.0);
    }

    /// The next standard monitor size up or down, so screens are easy to make the same size.
    pub fn step_size(&mut self, up: bool) {
        let now = self.diagonal_in().round();
        let next = if up {
            STANDARD_SIZES_IN.iter().copied().find(|&s| s > now + 0.5)
        } else {
            STANDARD_SIZES_IN
                .iter()
                .rev()
                .copied()
                .find(|&s| s < now - 0.5)
        };
        if let Some(s) = next {
            self.set_diagonal_in(s);
        }
    }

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

/// Where a screen goes when the viewer has moved from `from` to `to` (eye position and
/// heading, as `viewer` gives them): the whole arrangement keeps its shape around you,
/// turned to face the way you face now and at the same height relative to your eyes.
pub fn carry(p: &Placement, from: ([f32; 3], f32), to: ([f32; 3], f32)) -> Placement {
    let dyaw = to.1 - from.1;
    let (sn, cs) = dyaw.sin_cos();
    let rel = [0, 1, 2].map(|i| p.pos[i] - from.0[i]);
    let mut q = *p;
    q.pos = [
        to.0[0] + rel[0] * cs + rel[2] * sn,
        to.0[1] + rel[1],
        to.0[2] - rel[0] * sn + rel[2] * cs,
    ];
    q.yaw = p.yaw + dyaw;
    q
}

/// Whether the viewer has moved or turned enough that screens should come along.
pub fn moved_enough(from: ([f32; 3], f32), to: ([f32; 3], f32)) -> bool {
    let turn = (to.1 - from.1 + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU)
        - std::f32::consts::PI;
    (to.0[0] - from.0[0]).hypot(to.0[2] - from.0[2]) > 0.4 || turn.abs() > 0.5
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

/// Snap a dragged screen to a screen it touches: once an edge comes within 6 cm of a
/// neighbour's, the edges meet (1 cm apart, same depth, same curve). Side by side, tops,
/// centres or bottoms also click level when they are within 6 cm of it, and stacked, centres
/// or sides line up the same way; further off, it slides freely along the edge. None when not
/// touching: the screen stays exactly where it is held.
pub fn align_to_neighbors(
    raw: &Placement,
    others: &[Placement],
    eye: [f32; 3],
) -> Option<Placement> {
    const GAP: f32 = 0.01;
    const TOUCH: f32 = 0.06;
    let wrap = |x: f32| {
        (x + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI
    };
    let polar = |p: &Placement| {
        let (dx, dz) = (p.pos[0] - eye[0], p.pos[2] - eye[2]);
        (dx.atan2(dz), dx.hypot(dz).max(0.2))
    };
    // the nearest of the lined-up spots if it is close (`scale` turns it into metres),
    // else where it is
    let closest = |cands: &[f32], v: f32, scale: f32| {
        let c = cands
            .iter()
            .copied()
            .min_by(|a, b| (a - v).abs().total_cmp(&(b - v).abs()))
            .unwrap();
        if (c - v).abs() * scale < TOUCH { c } else { v }
    };
    let (a, d) = polar(raw);
    let h = raw.height_m();
    let mut best: Option<(f32, Placement)> = None;
    let mut consider = |err: f32, angle: f32, dist: f32, y: f32, o: &Placement| {
        if err < TOUCH && best.as_ref().is_none_or(|b| err < b.0) {
            let mut p = *raw;
            p.pos = [eye[0] + angle.sin() * dist, y, eye[2] + angle.cos() * dist];
            p.face(eye);
            p.pitch = o.pitch;
            best = Some((err, p));
        }
    };
    for o in others {
        let (ob, od) = polar(o);
        if (d - od).abs() > 0.3 {
            continue; // much nearer or farther: not touching
        }
        let oh = o.height_m();
        // side by side
        let v_overlap = raw.pos[1] - h / 2.0 < o.pos[1] + oh / 2.0
            && raw.pos[1] + h / 2.0 > o.pos[1] - oh / 2.0;
        if v_overlap {
            for sgn in [1.0, -1.0] {
                let t = ob + sgn * (o.width_m / 2.0 + GAP + raw.width_m / 2.0) / od;
                let err = wrap(t - a).abs() * od;
                let y = closest(
                    &[
                        o.pos[1],
                        o.pos[1] + oh / 2.0 - h / 2.0,
                        o.pos[1] - oh / 2.0 + h / 2.0,
                    ],
                    raw.pos[1],
                    1.0,
                );
                consider(err, t, od, y, o);
            }
        }
        // stacked
        let h_overlap = wrap(a - ob).abs() * od < (o.width_m + raw.width_m) / 2.0;
        if h_overlap {
            for sgn in [1.0, -1.0] {
                let y = o.pos[1] + sgn * (oh / 2.0 + GAP + h / 2.0);
                let err = (raw.pos[1] - y).abs();
                let side = (o.width_m - raw.width_m) / 2.0 / od;
                // a measured from the neighbour, so ±180° doesn't split them
                let t = closest(&[ob, ob + side, ob - side], ob + wrap(a - ob), od);
                consider(err, t, od, y, o);
            }
        }
    }
    best.map(|b| b.1)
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

/// A saved setup, picked from the headset's menu: where each screen goes, and which virtual
/// displays the Mac should have (None until first connected with it).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Session {
    pub name: String,
    #[serde(default)]
    pub screens: HashMap<String, Placement>,
    #[serde(default)]
    pub slots: Option<Vec<u32>>,
    #[serde(default)]
    pub portrait: Vec<u32>,
    /// Seconds since 1970, for "most recent first".
    #[serde(default)]
    pub last_used: u64,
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
    /// Control bars always shown (true) or faded out until you point at their screen.
    #[serde(default)]
    pub bars_pinned: bool,
    /// All screens tucked away (the tuck-away button); `stash` is where their
    /// restore icon was left.
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub stash: Option<[f32; 3]>,
    /// Where you were (eye, heading) when the screens were tucked away: they come back
    /// arranged the same way around wherever you are when you restore them.
    #[serde(default)]
    pub stash_view: Option<([f32; 3], f32)>,
    /// Saved sessions; `screens` above is the active one's working copy.
    #[serde(default)]
    pub sessions: Vec<Session>,
    #[serde(default)]
    pub active: Option<usize>,
    /// Where the menu panel was left.
    #[serde(default)]
    pub menu: Option<Placement>,
    /// Holding the trigger at empty space brings the menu (setting).
    #[serde(default = "yes")]
    pub summon: bool,
    /// "auto" (the Mac's, else the headset's, else the time of day), "light" or "dark".
    #[serde(default = "auto")]
    pub theme: String,
}

fn auto() -> String {
    "auto".into()
}

fn yes() -> bool {
    true
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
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
            bars_pinned: false,
            hidden: false,
            stash: None,
            stash_view: None,
            sessions: Vec::new(),
            active: None,
            menu: None,
            summon: true,
            theme: auto(),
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
        let mut l: Self = std::fs::read(Self::path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        l.migrate();
        l
    }

    /// Files from before sessions: the screens become "Session 1".
    fn migrate(&mut self) {
        if self.sessions.is_empty() && !self.screens.is_empty() {
            self.sessions.push(Session {
                name: "Session 1".into(),
                screens: self.screens.clone(),
                last_used: now_secs(),
                ..Default::default()
            });
            self.active = Some(0);
        }
        if self.active.is_some_and(|i| i >= self.sessions.len()) {
            self.active = None;
        }
    }

    /// Copy the working screens back into the active session.
    fn store_active(&mut self) {
        if let Some(i) = self.active {
            self.sessions[i].screens = self.screens.clone();
        }
    }

    /// Switch to session `i` (saving the current one first).
    pub fn activate(&mut self, i: usize) {
        self.store_active();
        self.active = Some(i);
        self.screens = self.sessions[i].screens.clone();
        self.sessions[i].last_used = now_secs();
    }

    /// A new, empty session ("Session N"), made active. Returns its index.
    pub fn new_session(&mut self) -> usize {
        let n = self
            .sessions
            .iter()
            .filter_map(|s| s.name.strip_prefix("Session ")?.parse::<u32>().ok())
            .max()
            .unwrap_or(0)
            + 1;
        self.sessions.push(Session {
            name: format!("Session {n}"),
            ..Default::default()
        });
        let i = self.sessions.len() - 1;
        self.activate(i);
        i
    }

    pub fn delete_session(&mut self, i: usize) {
        self.store_active();
        self.sessions.remove(i);
        self.active = match self.active {
            Some(a) if a == i => {
                self.screens.clear();
                None
            }
            Some(a) if a > i => Some(a - 1),
            a => a,
        };
    }

    /// Sessions, most recently used first (indices into `sessions`).
    pub fn recent(&self) -> Vec<usize> {
        let mut v: Vec<usize> = (0..self.sessions.len()).collect();
        v.sort_by_key(|&i| std::cmp::Reverse(self.sessions[i].last_used));
        v
    }

    pub fn save(&mut self) {
        self.store_active();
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
    fn screens_come_along_keeping_their_shape() {
        // a screen 1.2 m straight ahead (looking down -Z), facing you
        let from = ([0.0, 1.4, 0.0], std::f32::consts::PI);
        let mut p = Placement::new([0.0, 1.3, -1.2], 1.0);
        p.face(from.0);
        // walk 3 m to the right, sit lower, turn to face +X
        let to = ([3.0, 1.0, 0.5], std::f32::consts::FRAC_PI_2);
        assert!(moved_enough(from, to));
        let q = carry(&p, from, to);
        // still 1.2 m straight ahead (now +X), 10 cm below the eyes, facing you
        assert!(
            (q.pos[0] - 4.2).abs() < 1e-4 && (q.pos[2] - 0.5).abs() < 1e-4,
            "{:?}",
            q.pos
        );
        assert!((q.pos[1] - 0.9).abs() < 1e-5);
        let mut f = q;
        f.face(to.0);
        let d = (f.yaw - q.yaw + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU)
            - std::f32::consts::PI;
        assert!(d.abs() < 1e-4);
        // a small shuffle doesn't count
        assert!(!moved_enough(
            from,
            ([0.1, 1.4, 0.1], std::f32::consts::PI + 0.1)
        ));
    }

    #[test]
    fn sessions_keep_their_own_screens() {
        let mut l = Layouts::default();
        l.screens
            .insert("Mac/A".into(), Placement::new([0.0, 1.0, -1.0], 1.0));
        l.migrate();
        assert_eq!(l.sessions.len(), 1);
        assert_eq!(l.active, Some(0));
        let b = l.new_session();
        assert_eq!(l.sessions[b].name, "Session 2");
        assert!(l.screens.is_empty(), "a new session starts empty");
        l.screens
            .insert("Mac/B".into(), Placement::new([1.0, 1.0, -1.0], 1.0));
        l.activate(0);
        assert!(l.screens.contains_key("Mac/A") && !l.screens.contains_key("Mac/B"));
        l.activate(b);
        assert!(
            l.screens.contains_key("Mac/B"),
            "switching back keeps its screens"
        );
        l.delete_session(0);
        assert_eq!(l.active, Some(0));
        assert_eq!(l.sessions[0].name, "Session 2");
        l.delete_session(0);
        assert_eq!(l.active, None);
        assert!(l.screens.is_empty());
    }

    #[test]
    fn sizes_step_through_standard_diagonals() {
        let mut p = Placement::new([0.0, 1.3, -1.2], 0.95);
        p.aspect = 16.0 / 9.0;
        p.step_size(true);
        assert!((p.diagonal_in() - 49.0).abs() < 0.01, "{}", p.diagonal_in()); // 43″ → 49″
        p.step_size(false);
        p.step_size(false);
        assert!((p.diagonal_in() - 40.0).abs() < 0.01);
        // a portrait screen at the same size has the same diagonal (and the same height as
        // the landscape one's width)
        let mut q = p;
        q.fit_aspect(9.0 / 16.0);
        assert!((q.diagonal_in() - 40.0).abs() < 0.01);
        // never past the ends
        for _ in 0..40 {
            p.step_size(true);
        }
        assert!(p.width_m <= 4.0);
    }

    #[test]
    fn aligns_only_when_touching() {
        let eye = [0.0, 1.4, 0.0];
        let mut a = Placement::new([0.0, 1.3, -1.2], 1.0);
        a.aspect = 16.0 / 9.0;
        a.face(eye);
        let at = |ang: f32, dist: f32, y: f32| {
            let mut p = Placement::new([ang.sin() * dist, y, ang.cos() * dist], 1.0);
            p.aspect = 16.0 / 9.0;
            p.face(eye);
            p.yaw += 0.04;
            p
        };
        let edge = std::f32::consts::PI - (0.5 + 0.01 + 0.5) / 1.2;
        // nearly touching on the right, a bit deeper and higher: lines up exactly
        let p =
            align_to_neighbors(&at(edge + 0.03 / 1.2, 1.28, 1.33), &[a], eye).expect("touching");
        assert!((p.pos[0].hypot(p.pos[2]) - 1.2).abs() < 1e-4);
        assert!((p.pos[1] - 1.3).abs() < 1e-5);
        assert!((p.pos[0].atan2(p.pos[2]) - edge).abs() < 1e-4);
        // 20 cm away: left alone
        assert!(align_to_neighbors(&at(edge + 0.2 / 1.2, 1.2, 1.3), &[a], eye).is_none());
        // just above it: stacks with centres lined up
        let above = align_to_neighbors(
            &at(std::f32::consts::PI + 0.02, 1.25, 1.3 + 0.5625 + 0.06),
            &[a],
            eye,
        )
        .expect("stacked");
        assert!((above.pos[1] - (1.3 + 0.5625 + 0.01)).abs() < 1e-4);
        // touching on the right but 15 cm lower: edges meet, the height is left alone
        let low = align_to_neighbors(&at(edge, 1.2, 1.15), &[a], eye).expect("touching");
        assert!((low.pos[1] - 1.15).abs() < 1e-5);
        assert!((low.pos[0].atan2(low.pos[2]) - edge).abs() < 1e-4);
        assert!((above.pos[0].atan2(above.pos[2]).abs() - std::f32::consts::PI).abs() < 1e-4);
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

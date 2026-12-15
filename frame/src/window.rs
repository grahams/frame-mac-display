//! Window zones: each zone shows the Arcturus colour camera's live picture of the spot it
//! covers, lined up with the real room, so it looks like a hole in VR.
//!
//! Every new camera picture, each zone is drawn on the GPU (shaders/camera.frag): its pixels are
//! points in the room, seen from where the camera was when it took the picture (the headset's
//! pose then, plus the camera's factory calibration), through the camera's fisheye lens. Drawn
//! only when a new picture comes (60 a second while the headset is worn; none in standby).

#![allow(dead_code)] // camera windows are set aside for now (zones are Room View peeks)

use std::time::{Duration, Instant};

use tracing::{info, warn};

use crate::camera::{self, Camera, Lens};
use crate::gpu::{Converter, Gpu, Nv12Layout, Style};
use crate::openvr::{Vr, sys::HmdMatrix34_t};
use crate::peek::Zone;

/// The window texture: zones are drawn into its top rows (their aspect).
const TEX: u32 = 1024;
/// The edge fade, metres.
const FADE_M: f64 = 0.02;
/// From the moment XRService gets a picture back to the middle of its exposure (seconds);
/// `FRAME_CAMERA_LAG_MS` overrides it while tuning.
const LAG_S: f64 = 0.012;

pub struct Windows {
    cam: Option<Camera>,
    lenses: Option<[Lens; 2]>,
    conv: Option<Converter>,
    /// A helper run's number, so a new run's buffers are imported afresh.
    run: u32,
    retry_at: Instant,
    problem: Option<String>,
    /// The latest picture drawn, per eye.
    drawn: [Option<u32>; 2],
    lag_s: f64,
    pub frames: u64,
}

impl Windows {
    pub fn new() -> Self {
        let lag_s = std::env::var("FRAME_CAMERA_LAG_MS")
            .ok()
            .and_then(|v| v.parse::<f64>().ok())
            .map(|ms| ms / 1000.0)
            .unwrap_or(LAG_S);
        Windows {
            cam: None,
            lenses: None,
            conv: None,
            run: 0,
            retry_at: Instant::now(),
            problem: None,
            drawn: [None, None],
            lag_s,
            frames: 0,
        }
    }

    /// Why the windows show nothing, for the menu.
    pub fn problem(&self) -> Option<String> {
        self.problem.clone()
    }

    /// Running (the main loop should not idle).
    pub fn active(&self) -> bool {
        self.cam.is_some()
    }

    /// Window mode off, or no zones: let the cameras go.
    pub fn stop(&mut self, vr: &Vr, gpu: &Gpu, zones: &mut [Zone]) {
        for z in zones.iter_mut() {
            z.hide_video(vr);
        }
        if self.cam.take().is_some() {
            info!(
                "window zones: camera released ({} pictures drawn)",
                self.frames
            );
        }
        if let Some(c) = self.conv.take() {
            c.destroy(gpu);
        }
        self.drawn = [None, None];
        self.problem = None;
    }

    fn fail(&mut self, vr: &Vr, gpu: &Gpu, zones: &mut [Zone], why: String, retry: Duration) {
        if self.problem.as_deref() != Some(why.as_str()) {
            warn!("window zones: {why}");
        }
        self.stop(vr, gpu, zones);
        self.problem = Some(why);
        self.retry_at = Instant::now() + retry;
    }

    pub fn update(&mut self, vr: &Vr, gpu: &Gpu, zones: &mut [Zone]) {
        if self.lenses.is_none() {
            match camera::load_lenses() {
                Ok(l) => self.lenses = Some(l),
                Err(e) => {
                    let why = format!("no camera calibration: {e:#}");
                    return self.fail(vr, gpu, zones, why, Duration::from_secs(30));
                }
            }
        }
        if self.cam.is_none() {
            if Instant::now() < self.retry_at {
                return;
            }
            match Camera::start() {
                Ok(c) => {
                    self.cam = Some(c);
                    self.run = self.run.wrapping_add(1);
                    self.problem = None;
                    info!("window zones: camera on");
                }
                Err(e) => {
                    let why = format!("{e:#}");
                    return self.fail(vr, gpu, zones, why, Duration::from_secs(5));
                }
            }
        }
        if let Err(e) = self.cam.as_mut().unwrap().poll() {
            let why = format!("{e:#}");
            return self.fail(vr, gpu, zones, why, Duration::from_secs(2));
        }
        if self.conv.is_none() {
            match Converter::with_style(gpu, TEX, TEX, Style::CAMERA) {
                Ok(c) => self.conv = Some(c),
                Err(e) => {
                    let why = format!("GPU: {e:#}");
                    return self.fail(vr, gpu, zones, why, Duration::from_secs(30));
                }
            }
        }
        let cam = self.cam.as_ref().unwrap();
        let fresh: [Option<camera::Picture>; 2] =
            [0, 1].map(|eye| cam.latest(eye).filter(|p| self.drawn[eye] != Some(p.seq)));
        if fresh.iter().all(Option::is_none) {
            return;
        }
        let lenses = self.lenses.as_ref().unwrap();
        let now = camera::now_ns();
        // the headset when each fresh picture was taken
        let poses: [Option<HmdMatrix34_t>; 2] = [0, 1].map(|eye| {
            let p = fresh[eye]?;
            let ago = now.saturating_sub(p.time_ns) as f64 / 1e9 + self.lag_s;
            vr.hmd_pose_at(-(ago as f32))
        });
        let conv = self.conv.as_mut().unwrap();
        for z in zones.iter_mut() {
            // the camera that sees the zone's centre nearest the middle of its picture
            let best = (0..2)
                .filter_map(|eye| {
                    let hmd = poses[eye].as_ref()?;
                    let geo = Geometry::new(&z.place, hmd, &lenses[eye]);
                    let px = lenses[eye].project(geo.point(0.5, 0.5))?;
                    let c = &cam.cams[eye];
                    let (w, h) = (c.width as f64, c.height as f64);
                    if px[0] < 0.0 || px[1] < 0.0 || px[0] > w || px[1] > h {
                        return None;
                    }
                    let off = (px[0] / w - 0.5).powi(2) + (px[1] / h - 0.5).powi(2);
                    Some((off, eye, geo))
                })
                .min_by(|a, b| a.0.total_cmp(&b.0));
            let Some((_, eye, geo)) = best else {
                // out of both cameras' view; keep the last picture up
                continue;
            };
            let pic = fresh[eye].unwrap();
            let c = &cam.cams[eye];
            let layout = Nv12Layout {
                // the whole row is picture in 8-bit NV12 (the helper's valid_width is for
                // the 10-bit packed format)
                coded_width: c.width,
                coded_height: c.height,
                stride: c.pitch,
                uv_offset: c.pitch * c.height,
            };
            let push = geo.push(&lenses[eye], c.width, c.height, &z.place);
            let rows_frac = (z.place.height_m() / z.place.width_m).clamp(0.05, 1.0);
            let rows = (TEX as f32 * rows_frac).round() as u32;
            let key = eye as u32 * 64 + pic.index;
            let r = conv.render(gpu, self.run, key, &layout, &push, rows, || {
                cam.buffer_fd(eye, pic.index)
            });
            match r {
                Ok(ti) => {
                    let mut tex = conv.texture_data(gpu, ti);
                    z.show_video(vr, &mut tex, rows as f32 / TEX as f32);
                    self.frames += 1;
                }
                Err(e) => {
                    let why = format!("drawing a window: {e:#}");
                    return self.fail(vr, gpu, zones, why, Duration::from_secs(10));
                }
            }
        }
        for eye in 0..2 {
            if let Some(p) = fresh[eye] {
                self.drawn[eye] = Some(p.seq);
            }
        }
    }
}

/// A zone as seen by one camera at one moment: its corner and edges in the camera's frame.
struct Geometry {
    /// camera-frame point of the zone's (u, v) = corner + u * across + v * down
    corner: [f64; 3],
    across: [f64; 3],
    down: [f64; 3],
}

fn col(m: &HmdMatrix34_t, j: usize) -> [f64; 3] {
    [m.m[0][j] as f64, m.m[1][j] as f64, m.m[2][j] as f64]
}

impl Geometry {
    fn new(place: &crate::layout::Placement, hmd: &HmdMatrix34_t, lens: &Lens) -> Self {
        let t = place.transform();
        let (x, y, c) = (col(&t, 0), col(&t, 1), col(&t, 3));
        let w = place.width_m as f64;
        let h = place.height_m() as f64;
        // world_from_camera = world_from_head · head_from_camera
        let rwh = [col(hmd, 0), col(hmd, 1), col(hmd, 2)]; // columns
        let twh = col(hmd, 3);
        let rot = |v: [f64; 3]| -> [f64; 3] {
            // R_wh · v
            [0, 1, 2].map(|i| rwh[0][i] * v[0] + rwh[1][i] * v[1] + rwh[2][i] * v[2])
        };
        // the camera's axes and centre in the world
        let axes = [0, 1, 2].map(|j| rot([lens.r[0][j], lens.r[1][j], lens.r[2][j]]));
        let o = {
            let r = rot(lens.t);
            [r[0] + twh[0], r[1] + twh[1], r[2] + twh[2]]
        };
        let to_cam =
            |v: [f64; 3]| -> [f64; 3] { axes.map(|a| a[0] * v[0] + a[1] * v[1] + a[2] * v[2]) };
        let corner_w = [0, 1, 2].map(|i| c[i] - 0.5 * w * x[i] + 0.5 * h * y[i] - o[i]);
        Geometry {
            corner: to_cam(corner_w),
            across: to_cam(x.map(|v| v * w)),
            down: to_cam(y.map(|v| -v * h)),
        }
    }

    fn point(&self, u: f64, v: f64) -> [f64; 3] {
        [0, 1, 2].map(|i| self.corner[i] + u * self.across[i] + v * self.down[i])
    }

    /// shaders/camera.frag's push constants.
    fn push(
        &self,
        lens: &Lens,
        width: u32,
        height: u32,
        place: &crate::layout::Placement,
    ) -> Vec<u8> {
        let w = place.width_m as f64;
        let h = place.height_m() as f64;
        let v4 = |a: [f64; 4]| a.map(|v| v as f32);
        let vals = [
            v4([self.across[0], self.across[1], self.across[2], 0.0]),
            v4([self.down[0], self.down[1], self.down[2], 0.0]),
            v4([self.corner[0], self.corner[1], self.corner[2], 0.0]),
            v4([lens.fx, lens.fy, lens.cx, lens.cy]),
            v4(lens.k),
            v4([
                1.0 / width as f64,
                1.0 / height as f64,
                width as f64,
                height as f64,
            ]),
            v4([(FADE_M / w).min(0.5), (FADE_M / h).min(0.5), 1.0, 0.0]),
        ];
        vals.iter()
            .flatten()
            .flat_map(|f| f.to_ne_bytes())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Placement;

    fn identity_hmd(y: f32) -> HmdMatrix34_t {
        HmdMatrix34_t {
            m: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, y],
                [0.0, 0.0, 1.0, 0.0],
            ],
        }
    }

    #[test]
    fn a_zone_straight_ahead_is_in_the_middle_of_a_forward_camera() {
        // a camera at the head's centre looking forward (-z), image +x right, +y down
        let lens = Lens {
            fx: 1000.0,
            fy: 1000.0,
            cx: 1000.0,
            cy: 1000.0,
            k: [0.0; 4],
            r: [[1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, -1.0]],
            t: [0.0; 3],
        };
        let hmd = identity_hmd(1.5);
        // 1 m ahead at eye height, facing the viewer
        let place = Placement::new([0.0, 1.5, -1.0], 0.4);
        let g = Geometry::new(&place, &hmd, &lens);
        let c = lens.project(g.point(0.5, 0.5)).unwrap();
        assert!(
            (c[0] - 1000.0).abs() < 1e-3 && (c[1] - 1000.0).abs() < 1e-3,
            "{c:?}"
        );
        // its left edge is left in the picture, its top edge up
        let l = lens.project(g.point(0.0, 0.5)).unwrap();
        let t = lens.project(g.point(0.5, 0.0)).unwrap();
        assert!(l[0] < 1000.0 && (l[1] - 1000.0).abs() < 1e-3, "{l:?}");
        assert!(t[1] < 1000.0 && (t[0] - 1000.0).abs() < 1e-3, "{t:?}");
        assert_eq!(g.push(&lens, 1972, 2464, &place).len(), 112);
    }
}

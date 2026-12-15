//! The Arcturus colour cameras, borrowed from SteamVR through `frame-display-camgrab`
//! (`frame/camgrab`), and their factory calibration, for window zones.
//!
//! The helper hands over the DMABUFs XRService fills for Room View (8-bit NV12: the luma rows,
//! then the interleaved chroma rows, `pitch` bytes a row; only the first `valid_width` pixels of
//! a row are picture) and then a note for every new picture. Nothing here writes to them.

#![allow(dead_code)]

use std::io::{IoSliceMut, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use tracing::info;

pub const HELPER: &str = "frame-display-camgrab";

#[repr(C)]
#[derive(Clone, Copy)]
struct RawCam {
    width: u32,
    height: u32,
    pitch: u32,
    valid_width: u32,
    nbuf: u32,
    minor: u32,
    plane_size: u64,
    sensor: [u8; 48],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RawHello {
    magic: [u8; 8],
    version: u32,
    ncams: u32,
    cam: [RawCam; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawFrame {
    eye: u32,
    index: u32,
    seq: u32,
    reserved: u32,
    time_ns: u64,
}

/// One camera's buffers as the helper describes them.
#[derive(Clone, Debug)]
pub struct CamInfo {
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub valid_width: u32,
    pub plane_size: u64,
    pub sensor: String,
}

/// A new picture: which buffer, and when XRService got it (CLOCK_MONOTONIC ns).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Picture {
    pub index: u32,
    pub seq: u32,
    pub time_ns: u64,
}

pub struct Camera {
    child: Child,
    sock: OwnedFd,
    pub cams: [CamInfo; 2],
    bufs: [Vec<OwnedFd>; 2],
    latest: [Option<Picture>; 2],
    /// Pictures seen, per eye.
    pub count: [u64; 2],
}

/// Where the helper is: next to this program (installed), or the build's (a clone).
pub fn helper_path() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    let beside = exe.with_file_name(HELPER);
    if beside.exists() {
        return beside;
    }
    // a build in a clone uses the installed helper: only that one has the permission
    if let Some(home) = std::env::var_os("HOME") {
        let installed = PathBuf::from(home)
            .join(".local/share/frame-mac-display/bin")
            .join(HELPER);
        if installed.exists() {
            return installed;
        }
    }
    for up in exe.ancestors().skip(1) {
        let p = up.join("camgrab").join(HELPER);
        if p.exists() {
            return p;
        }
    }
    beside
}

fn cstr(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}

pub fn now_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

fn wait_readable(fd: RawFd, timeout: Duration) -> bool {
    let mut p = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    unsafe { libc::poll(&mut p, 1, timeout.as_millis() as i32) > 0 }
}

impl Camera {
    /// Start the helper and take the buffers. Fails with the helper's own reason (no
    /// permission, SteamVR not running the colour cameras...).
    pub fn start() -> Result<Self> {
        let path = helper_path();
        if !path.exists() {
            bail!("the camera helper isn't installed ({})", path.display());
        }
        let mut sv = [0 as RawFd; 2];
        if unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
                0,
                sv.as_mut_ptr(),
            )
        } < 0
        {
            bail!("socketpair: {}", std::io::Error::last_os_error());
        }
        let ours = unsafe { OwnedFd::from_raw_fd(sv[0]) };
        let theirs = unsafe { OwnedFd::from_raw_fd(sv[1]) };
        let theirs_raw = theirs.as_raw_fd();
        let mut cmd = Command::new(&path);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        unsafe {
            cmd.pre_exec(move || {
                // dup2 leaves the copy without CLOEXEC, so it survives exec as fd 3
                if libc::dup2(theirs_raw, 3) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = cmd
            .spawn()
            .with_context(|| format!("starting {}", path.display()))?;
        drop(theirs);

        let fail = |child: &mut Child, why: String| -> anyhow::Error {
            let _ = child.kill();
            let _ = child.wait();
            anyhow!(why)
        };
        if !wait_readable(ours.as_raw_fd(), Duration::from_secs(5)) {
            let why = "the camera helper didn't answer".to_string();
            return Err(fail(&mut child, why));
        }
        let mut buf = vec![0u8; std::mem::size_of::<RawHello>() + 64];
        let mut cmsg = vec![0u8; unsafe { libc::CMSG_SPACE((64 * 4) as u32) } as usize];
        let (n, fds) = recv_with_fds(ours.as_raw_fd(), &mut buf, &mut cmsg)?;
        if n >= 8 && &buf[..8] == b"FDCAMERR" {
            let why = cstr(&buf[8..n]);
            return Err(fail(&mut child, why));
        }
        if n != std::mem::size_of::<RawHello>() || &buf[..8] != b"FDCAM001" {
            // (its stderr is only read once it has been stopped: reading first would wait forever)
            let _ = child.kill();
            let mut err = String::new();
            if let Some(e) = child.stderr.as_mut() {
                let _ = e.read_to_string(&mut err);
            }
            let why = format!("the camera helper said something unexpected ({n} bytes) {err}");
            return Err(fail(&mut child, why));
        }
        let hello: RawHello = unsafe { std::ptr::read_unaligned(buf.as_ptr().cast()) };
        let cams = hello.cam.map(|c| CamInfo {
            width: c.width,
            height: c.height,
            pitch: c.pitch,
            valid_width: c.valid_width,
            plane_size: c.plane_size,
            sensor: cstr(&c.sensor),
        });
        let n0 = hello.cam[0].nbuf as usize;
        let n1 = hello.cam[1].nbuf as usize;
        if fds.len() != n0 + n1 {
            let why = format!("expected {} camera buffers, got {}", n0 + n1, fds.len());
            return Err(fail(&mut child, why));
        }
        let mut fds = fds;
        let right = fds.split_off(n0);
        info!(
            "camera: {} and {}, {}x{} NV12 (pitch {}, {} valid a row), {} + {} buffers",
            cams[0].sensor,
            cams[1].sensor,
            cams[0].width,
            cams[0].height,
            cams[0].pitch,
            cams[0].valid_width,
            n0,
            n1
        );
        Ok(Camera {
            child,
            sock: ours,
            cams,
            bufs: [fds, right],
            latest: [None, None],
            count: [0, 0],
        })
    }

    /// Take the helper's notes so far. Err once it has gone (headset off for good, SteamVR
    /// gone): start again later.
    pub fn poll(&mut self) -> Result<()> {
        loop {
            let mut f = RawFrame::default();
            let n = unsafe {
                libc::recv(
                    self.sock.as_raw_fd(),
                    (&mut f as *mut RawFrame).cast(),
                    std::mem::size_of::<RawFrame>(),
                    libc::MSG_DONTWAIT,
                )
            };
            if n < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::WouldBlock {
                    return Ok(());
                }
                bail!("camera helper: {e}");
            }
            if n == 0 {
                bail!("the camera helper stopped");
            }
            if n as usize == std::mem::size_of::<RawFrame>() && f.eye < 2 {
                let eye = f.eye as usize;
                if (f.index as usize) < self.bufs[eye].len() {
                    self.latest[eye] = Some(Picture {
                        index: f.index,
                        seq: f.seq,
                        time_ns: f.time_ns,
                    });
                    self.count[eye] += 1;
                }
            }
        }
    }

    pub fn latest(&self, eye: usize) -> Option<Picture> {
        self.latest[eye]
    }

    pub fn buffers(&self, eye: usize) -> usize {
        self.bufs[eye].len()
    }

    /// A descriptor of buffer `index` (for import into Vulkan, which takes ownership).
    pub fn buffer_fd(&self, eye: usize, index: u32) -> Result<OwnedFd> {
        let fd = self.bufs[eye]
            .get(index as usize)
            .context("no such camera buffer")?;
        Ok(fd.try_clone()?)
    }

    /// Copy picture `index` out (tests and snapshots), between DMA_BUF_IOCTL_SYNC start/end.
    pub fn copy(&self, eye: usize, index: u32) -> Result<Vec<u8>> {
        let fd = self.bufs[eye]
            .get(index as usize)
            .context("no such camera buffer")?;
        let c = &self.cams[eye];
        let len = c.pitch as usize * (c.height as usize * 3 / 2);
        unsafe {
            let m = libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            );
            if m == libc::MAP_FAILED {
                bail!("mmap camera buffer: {}", std::io::Error::last_os_error());
            }
            sync(fd.as_raw_fd(), true);
            let v = std::slice::from_raw_parts(m as *const u8, len).to_vec();
            sync(fd.as_raw_fd(), false);
            libc::munmap(m, len);
            Ok(v)
        }
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        // closing the socket stops it; kill in case it's stuck
        unsafe { libc::shutdown(self.sock.as_raw_fd(), libc::SHUT_RDWR) };
        let deadline = Instant::now() + Duration::from_millis(600);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// DMA_BUF_IOCTL_SYNC = _IOW('b', 0, struct dma_buf_sync { u64 flags })
const DMA_BUF_IOCTL_SYNC: libc::c_ulong = 0x4008_6200;
const DMA_BUF_SYNC_READ: u64 = 1;
const DMA_BUF_SYNC_START: u64 = 0;
const DMA_BUF_SYNC_END: u64 = 4;

fn sync(fd: RawFd, start: bool) {
    let flags: u64 = DMA_BUF_SYNC_READ
        | if start {
            DMA_BUF_SYNC_START
        } else {
            DMA_BUF_SYNC_END
        };
    unsafe { libc::ioctl(fd, DMA_BUF_IOCTL_SYNC, &flags) };
}

fn recv_with_fds(sock: RawFd, buf: &mut [u8], cmsg: &mut [u8]) -> Result<(usize, Vec<OwnedFd>)> {
    let mut iov = [IoSliceMut::new(buf)];
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = iov.as_mut_ptr().cast();
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg.as_mut_ptr().cast();
    msg.msg_controllen = cmsg.len() as _;
    let n = unsafe { libc::recvmsg(sock, &mut msg, libc::MSG_CMSG_CLOEXEC) };
    if n < 0 {
        bail!("camera helper: {}", std::io::Error::last_os_error());
    }
    let mut fds = Vec::new();
    unsafe {
        let mut c = libc::CMSG_FIRSTHDR(&msg);
        while !c.is_null() {
            if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
                let data = libc::CMSG_DATA(c) as *const RawFd;
                let count = ((*c).cmsg_len as usize - libc::CMSG_LEN(0) as usize)
                    / std::mem::size_of::<RawFd>();
                for i in 0..count {
                    fds.push(OwnedFd::from_raw_fd(std::ptr::read_unaligned(data.add(i))));
                }
            }
            c = libc::CMSG_NXTHDR(&msg, c);
        }
    }
    if msg.msg_flags & libc::MSG_CTRUNC != 0 {
        bail!("camera helper: too many buffers");
    }
    Ok((n as usize, fds))
}

// ---------------------------------------------------------------------------------------------
// Calibration

/// A colour camera's lens and where it sits on the headset, for the delivered pictures.
/// Kannala-Brandt (OpenCV fisheye): a camera-frame point (x, y, z), +z along the axis, +x right
/// and +y down the picture, is at θ = atan2(r, z), r = √(x² + y²); θd = θ (1 + k1 θ² + k2 θ⁴ +
/// k3 θ⁶ + k4 θ⁸); pixel u = fx θd x / r + cx, v = fy θd y / r + cy (pixel centres at integers).
#[derive(Clone, Debug, PartialEq)]
pub struct Lens {
    pub fx: f64,
    pub fy: f64,
    pub cx: f64,
    pub cy: f64,
    pub k: [f64; 4],
    /// Columns are the camera's axes in the head frame (OpenVR's HMD frame: +x right, +y up,
    /// -z forward, metres).
    pub r: [[f64; 3]; 3],
    /// The camera's centre in the head frame.
    pub t: [f64; 3],
}

impl Lens {
    /// Pixel of a camera-frame point, None behind the camera.
    pub fn project(&self, p: [f64; 3]) -> Option<[f64; 2]> {
        if p[2] <= 1e-6 {
            return None;
        }
        let r = (p[0] * p[0] + p[1] * p[1]).sqrt();
        let th = r.atan2(p[2]);
        let t2 = th * th;
        let k = &self.k;
        let thd = th * (1.0 + t2 * (k[0] + t2 * (k[1] + t2 * (k[2] + t2 * k[3]))));
        let s = if r > 1e-12 { thd / r } else { 0.0 };
        Some([self.fx * p[0] * s + self.cx, self.fy * p[1] * s + self.cy])
    }
}

const EEPROM: &str = "/sys/devices/platform/soc@0/ac15000.cci/i2c-0/0-0050/eeprom";
const DEVICE_CONFIG: &str = "/persist/device_config.json";

/// {plus_x, plus_z, position} → rotation columns and translation (position scaled).
fn pose(v: &serde_json::Value, scale: f64) -> Option<([[f64; 3]; 3], [f64; 3])> {
    let vec3 = |k: &str| -> Option<[f64; 3]> {
        let a = v.get(k)?.as_array()?;
        Some([
            a.first()?.as_f64()?,
            a.get(1)?.as_f64()?,
            a.get(2)?.as_f64()?,
        ])
    };
    let x = vec3("plus_x")?;
    let z = vec3("plus_z")?;
    let p = vec3("position")?;
    let y = cross(z, x);
    // r[i][j]: axis j's component i
    let r = [[x[0], y[0], z[0]], [x[1], y[1], z[1]], [x[2], y[2], z[2]]];
    Some((r, [p[0] * scale, p[1] * scale, p[2] * scale]))
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn mat_mul(a: &[[f64; 3]; 3], b: &[[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut c = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            c[i][j] = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    c
}

fn mat_vec(a: &[[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [
        a[0][0] * v[0] + a[0][1] * v[1] + a[0][2] * v[2],
        a[1][0] * v[0] + a[1][1] * v[1] + a[1][2] * v[2],
        a[2][0] * v[0] + a[2][1] * v[1] + a[2][2] * v[2],
    ]
}

fn transpose(a: &[[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut t = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            t[i][j] = a[j][i];
        }
    }
    t
}

/// The camera module's calibration (in its EEPROM, readable by anyone; only ever read here),
/// for pictures cropped at the calibration's cropRegion: [left, right].
pub fn load_lenses() -> Result<[Lens; 2]> {
    let raw = std::fs::read(EEPROM).context("reading the camera module's calibration")?;
    let dev: serde_json::Value = serde_json::from_slice(
        &std::fs::read(DEVICE_CONFIG).context("reading the headset's device config")?,
    )?;
    lenses_from(&raw, &dev)
}

fn lenses_from(eeprom: &[u8], dev: &serde_json::Value) -> Result<[Lens; 2]> {
    let key = find(eeprom, b"\"alignment_method\"").context("no calibration in the module")?;
    let start = eeprom[..key]
        .iter()
        .rposition(|&c| c == b'{')
        .context("no calibration in the module")?;
    let text: String = eeprom[start..].iter().map(|&b| b as char).collect();
    let rig: serde_json::Value = serde_json::Deserializer::from_str(&text)
        .into_iter::<serde_json::Value>()
        .next()
        .context("no calibration in the module")??;
    let (cad_from_head_r, cad_from_head_t) =
        pose(&dev["head"], 1.0).context("device config: head")?;
    // head_from_cad = inverse
    let hr = transpose(&cad_from_head_r);
    let ht = mat_vec(&hr, cad_from_head_t).map(|v| -v);
    let mut out: [Option<Lens>; 2] = [None, None];
    for c in rig["cameras"].as_array().context("calibration: cameras")? {
        let eye = match c["sourceCamera"].as_str() {
            Some("passthrough_left") => 0,
            Some("passthrough_right") => 1,
            _ => continue,
        };
        let kb = c["intrinsics"]
            .as_array()
            .and_then(|a| a.iter().find(|i| i["cameraModel"] == "kb"))
            .context("calibration: no kb intrinsics")?;
        let f = |k: &str| kb[k].as_f64().unwrap_or(0.0);
        // XRService's 8-bit pictures are the whole sensor (measured 2026-12-15: the image
        // circle sits where the intrinsics say, all 2464 columns are picture), so the
        // calibration's cropRegion doesn't apply.
        let (cr, ct) = pose(&c["extrinsics"], 1e-3).context("calibration: extrinsics")?;
        let r = mat_mul(&hr, &cr);
        let t = mat_vec(&hr, ct);
        out[eye] = Some(Lens {
            fx: f("fx"),
            fy: f("fy"),
            cx: f("cx"),
            cy: f("cy"),
            k: [f("k1"), f("k2"), f("k3"), f("k4")],
            r,
            t: [t[0] + ht[0], t[1] + ht[1], t[2] + ht[2]],
        });
    }
    match out {
        [Some(l), Some(r)] => Ok([l, r]),
        _ => bail!("calibration: expected passthrough_left and passthrough_right"),
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

// ---------------------------------------------------------------------------------------------
// `frame-display camera ...`

pub fn run_test(args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("snap") => snap(args.get(1).map(String::as_str).unwrap_or("camera.ppm")),
        Some("lens") => {
            for (eye, l) in load_lenses()?.iter().enumerate() {
                println!("{}: {l:?}", ["left", "right"][eye]);
            }
            Ok(())
        }
        // SteamVR settings, for tests that must put them back (int settings only)
        Some("vrsetting") => {
            let vr = crate::openvr::Vr::init_overlay()?;
            let s = vr.settings;
            match (
                args.get(1).map(String::as_str),
                args.get(2),
                args.get(3),
                args.get(4),
            ) {
                (Some("get"), Some(sec), Some(key), None) => println!("{}", s.get_i32(sec, key)?),
                (Some("set"), Some(sec), Some(key), Some(v)) => s.set_i32(sec, key, v.parse()?)?,
                (Some("remove"), Some(sec), Some(key), None) => s.remove(sec, key)?,
                (Some("getb"), Some(sec), Some(key), None) => println!("{}", s.get_bool(sec, key)?),
                (Some("setb"), Some(sec), Some(key), Some(v)) => {
                    s.set_bool(sec, key, v == "true")?
                }
                _ => bail!(
                    "usage: frame-display camera vrsetting get|set|remove SECTION KEY [VALUE]"
                ),
            }
            Ok(())
        }
        _ => bail!("usage: frame-display camera snap [FILE.ppm] | lens | vrsetting ..."),
    }
}

/// Save the left and right cameras' latest pictures side by side, quarter size, as a PPM.
fn snap(path: &str) -> Result<()> {
    let mut cam = Camera::start()?;
    let deadline = Instant::now() + Duration::from_secs(3);
    while (cam.latest(0).is_none() || cam.latest(1).is_none()) && Instant::now() < deadline {
        wait_readable(cam.sock.as_raw_fd(), Duration::from_millis(100));
        cam.poll()?;
    }
    let mut halves = Vec::new();
    for eye in 0..2 {
        let p = cam
            .latest(eye)
            .context("no pictures came: is the headset on?")?;
        let c = cam.cams[eye].clone();
        let data = cam.copy(eye, p.index)?;
        println!(
            "{}: buffer {} seq {} ({} ms ago)",
            ["left", "right"][eye],
            p.index,
            p.seq,
            (now_ns().saturating_sub(p.time_ns)) / 1_000_000
        );
        if let Ok(dir) = std::env::var("CAMERA_RAW_DIR") {
            let luma = c.pitch as usize * c.height as usize;
            std::fs::write(format!("{dir}/eye{eye}.y"), &data[..luma])?;
        }
        halves.push((c, data));
    }
    let step = 4usize;
    let (c0, _) = &halves[0];
    let w = c0.width as usize / step;
    let h = c0.height as usize / step;
    let mut out = format!("P6\n{} {}\n255\n", w * 2, h).into_bytes();
    for y in 0..h {
        for (c, data) in &halves {
            let pitch = c.pitch as usize;
            let uv0 = pitch * c.height as usize;
            for x in 0..w {
                let (sx, sy) = (x * step, y * step);
                let yy = data[sy * pitch + sx] as f32;
                let ui = uv0 + (sy / 2) * pitch + (sx / 2) * 2;
                let (u, v) = (data[ui] as f32 - 128.0, data[ui + 1] as f32 - 128.0);
                // BT.601 full range, for a first look
                let r = yy + 1.402 * v;
                let g = yy - 0.344 * u - 0.714 * v;
                let b = yy + 1.772 * u;
                out.extend([r, g, b].map(|v| v.clamp(0.0, 255.0) as u8));
            }
        }
    }
    std::fs::write(path, out)?;
    println!("saved {path} ({}x{})", w * 2, h);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lens_projects_the_axis_to_the_centre() {
        let l = Lens {
            fx: 1000.0,
            fy: 1000.0,
            cx: 500.0,
            cy: 400.0,
            k: [0.0; 4],
            r: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            t: [0.0; 3],
        };
        assert_eq!(l.project([0.0, 0.0, 1.0]), Some([500.0, 400.0]));
        assert_eq!(l.project([0.0, 0.0, -1.0]), None);
        // 45° right: θ = π/4, so u = fx · π/4 + cx
        let p = l.project([1.0, 0.0, 1.0]).unwrap();
        assert!((p[0] - (500.0 + 1000.0 * std::f64::consts::FRAC_PI_4)).abs() < 1e-9);
    }

    #[test]
    fn calibration_parses() {
        let dev = serde_json::json!({"head": {"plus_x": [-1, 0, 0], "plus_z": [0, 0, -1], "position": [0, 0, 0]}});
        let rig = br#"junk{"alignment_method": "x", "cameras": [
          {"sourceCamera": "passthrough_left", "cropRegion": {"x": 550, "y": 0},
           "intrinsics": [{"cameraModel": "kb", "fx": 1470, "fy": 1471, "cx": 1081, "cy": 1228,
                           "k1": 0.1, "k2": 0.2, "k3": 0.3, "k4": 0.4}],
           "extrinsics": {"plus_x": [0, 1, 0], "plus_z": [0, 0, 1], "position": [32, -5, 57]}},
          {"sourceCamera": "passthrough_right", "cropRegion": {"x": 250, "y": 0},
           "intrinsics": [{"cameraModel": "kb", "fx": 1470, "fy": 1471, "cx": 1375, "cy": 1226,
                           "k1": 0, "k2": 0, "k3": 0, "k4": 0}],
           "extrinsics": {"plus_x": [0, -1, 0], "plus_z": [0, 0, 1], "position": [-32, -5, 57]}}
        ]}trailing"#;
        let [l, r] = lenses_from(rig, &dev).unwrap();
        assert_eq!(l.cx, 1081.0);
        assert_eq!(r.cx, 1375.0);
        // CAD +x is the head's left, +z its front: the left camera is left (-x) and forward (-z)
        assert!((l.t[0] + 0.032).abs() < 1e-9 && (l.t[2] + 0.057).abs() < 1e-9);
        // its optical axis (CAD +z) looks forward: head -z
        assert!((l.r[2][2] + 1.0).abs() < 1e-9);
    }
}

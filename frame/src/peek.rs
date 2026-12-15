//! Peek zones: rectangles you place over the real world (your keyboard, your mouse). Looking at
//! one turns Room View on, so you see your desk through the headset's cameras; looking away
//! turns it off again, but only if a zone turned it on.
//!
//! An app can't switch Room View through OpenVR, and SteamVR's chroma key only cuts holes in
//! PC-streamed content. What works is pressing the Room View button on the SteamVR dashboard
//! bar, which is a page in Steam's UI, through Steam's local debug port (127.0.0.1:8080, open
//! on the Frame by default). The same approach as SquintThru/KnockThru; this is our own code.
//!
//! Each zone is a faint outline (no laser input) with a small bar under it: − / + size, grip
//! to move it, shape, and × to remove it (tap twice). Raw image uploads are costly for the
//! compositor, so images are only drawn when a zone's shape or the theme changes, or × is armed.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use tracing::{info, warn};

use crate::art::{self, Chip, INK, LAVENDER, Seg, WHITE};
use crate::layout::{self, Mat3, Placement};
use crate::openvr::{OverlayHandle, Vr, sys};

// ---------------------------------------------------------------------------------------------
// Room View, through the dashboard bar's button

const DEBUG_PORT: u16 = 8080;
/// Installed in the dashboard bar page once (it outlives this app, so the name carries a
/// version: change it when the script changes). `set(on)` presses the Room View button if it
/// isn't already in that state; both calls return the state before: "on", "off" or "missing".
/// The button is the one whose React props carry Room View's dashboard action. Steam's own
/// `active` prop lags a press by up to a couple of seconds, so a press is trusted for 2 s.
const HELPER_NAME: &str = "__frameDisplayPeek1";
const HELPER: &str = r#"
window.__frameDisplayPeek1 = (() => {
  const isRoomView = (a) =>
    !!a && a.invocation === 2 && !!a.icon && a.icon.enum === 2 && !!a.icon_active && a.icon_active.enum === 1;
  const roomViewAction = (el) => {
    const k = Object.keys(el).find((n) => n.startsWith("__reactFiber"));
    let f = k ? el[k] : null;
    for (let i = 0; f && i < 16; i++, f = f.return) {
      const a = f.memoizedProps ? f.memoizedProps.action : null;
      if (isRoomView(a)) return a;
    }
    return null;
  };
  let button = null, pressed = null, pressedAt = 0;
  const find = () => {
    if (!(button && button.isConnected && roomViewAction(button))) {
      button = Array.from(document.querySelectorAll('[role="button"]')).find(roomViewAction) || null;
    }
    return button;
  };
  const isOn = (b) =>
    pressed !== null && performance.now() - pressedAt < 2000 ? pressed : !!roomViewAction(b).active;
  return {
    get() { const b = find(); return b ? (isOn(b) ? "on" : "off") : "missing"; },
    set(on) {
      const b = find();
      if (!b) return "missing";
      const was = isOn(b);
      if (was !== on) { b.click(); pressed = on; pressedAt = performance.now(); }
      return was ? "on" : "off";
    },
  };
})();
"ok"
"#;

/// A websocket to the dashboard bar page (Chrome DevTools protocol), kept open.
struct Bar {
    sock: TcpStream,
    rd: BufReader<TcpStream>,
    next_id: u64,
}

/// Steam's debug page list. Steam's server wants HTTP/1.1 (it drops 1.0) and keeps the
/// connection open, so the body is read by its Content-Length.
fn bar_ws_path() -> Result<String> {
    let s =
        TcpStream::connect_timeout(&([127, 0, 0, 1], DEBUG_PORT).into(), Duration::from_secs(2))
            .context("Steam's debug port isn't open")?;
    s.set_read_timeout(Some(Duration::from_secs(3)))?;
    write!(
        &s,
        "GET /json/list HTTP/1.1\r\nHost: 127.0.0.1:{DEBUG_PORT}\r\nConnection: close\r\n\r\n"
    )?;
    let mut rd = BufReader::new(&s);
    let mut line = String::new();
    let mut len = None;
    loop {
        line.clear();
        if rd.read_line(&mut line)? == 0 || line == "\r\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            len = v.trim().parse::<usize>().ok();
        }
    }
    let len = len.context("Steam's debug page list had no length")?;
    anyhow::ensure!(len < 4 << 20, "Steam's debug page list is too big");
    let mut body = vec![0u8; len];
    rd.read_exact(&mut body)?;
    let body = String::from_utf8_lossy(&body);
    let pages: Vec<serde_json::Value> =
        serde_json::from_str(&body).context("Steam's debug page list didn't parse")?;
    for p in pages {
        let url = p["url"].as_str().unwrap_or("");
        if url.ends_with("vrOverlayKey=valve.steam.gamepadui.bar")
            && let Some(ws) = p["webSocketDebuggerUrl"].as_str()
        {
            // ws://127.0.0.1:8080/devtools/page/ID → /devtools/page/ID
            let rest = ws.split_once("://").map_or(ws, |r| r.1);
            return Ok(rest[rest.find('/').unwrap_or(0)..].to_string());
        }
    }
    bail!("the SteamVR dashboard bar isn't there (is SteamVR running?)")
}

impl Bar {
    fn open() -> Result<Self> {
        let path = bar_ws_path()?;
        let sock = TcpStream::connect_timeout(
            &([127, 0, 0, 1], DEBUG_PORT).into(),
            Duration::from_secs(2),
        )?;
        sock.set_nodelay(true)?;
        sock.set_read_timeout(Some(Duration::from_secs(3)))?;
        let mut w = sock.try_clone()?;
        write!(
            w,
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{DEBUG_PORT}\r\nUpgrade: websocket\r\n\
             Connection: Upgrade\r\nSec-WebSocket-Key: ZnJhbWUtZGlzcGxheS1wZWVr\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        )?;
        let mut rd = BufReader::new(sock.try_clone()?);
        let mut line = String::new();
        rd.read_line(&mut line)?;
        if !line.starts_with("HTTP/1.1 101") {
            bail!(
                "Steam's debug port refused the connection ({})",
                line.trim()
            );
        }
        loop {
            line.clear();
            if rd.read_line(&mut line)? == 0 || line == "\r\n" {
                break;
            }
        }
        Ok(Bar {
            sock,
            rd,
            next_id: 0,
        })
    }

    fn send(&mut self, opcode: u8, payload: &[u8]) -> Result<()> {
        let n = payload.len();
        let mut frame = vec![0x80 | opcode];
        if n < 126 {
            frame.push(0x80 | n as u8);
        } else if n < 65536 {
            frame.push(0x80 | 126);
            frame.extend((n as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend((n as u64).to_be_bytes());
        }
        // clients must mask; any mask will do on localhost
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0x5eed, |d| d.subsec_nanos());
        let mask = (nanos ^ 0x9e37_79b9).to_be_bytes();
        frame.extend(mask);
        frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.sock.write_all(&frame)?;
        Ok(())
    }

    fn read_frame(&mut self) -> Result<(u8, Vec<u8>)> {
        let mut h = [0u8; 2];
        self.rd.read_exact(&mut h)?;
        let mut n = (h[1] & 0x7f) as u64;
        if n == 126 {
            let mut b = [0u8; 2];
            self.rd.read_exact(&mut b)?;
            n = u16::from_be_bytes(b) as u64;
        } else if n == 127 {
            let mut b = [0u8; 8];
            self.rd.read_exact(&mut b)?;
            n = u64::from_be_bytes(b);
        }
        anyhow::ensure!(n < 16 << 20, "oversized reply");
        let mut data = vec![0u8; n as usize];
        self.rd.read_exact(&mut data)?;
        Ok((h[0] & 0x0f, data))
    }

    /// Run `expr` in the page; its value as a string.
    fn eval(&mut self, expr: &str) -> Result<String> {
        self.next_id += 1;
        let id = self.next_id;
        let msg = serde_json::json!({
            "id": id,
            "method": "Runtime.evaluate",
            "params": { "expression": expr, "returnByValue": true },
        });
        self.send(0x1, msg.to_string().as_bytes())?;
        let mut text = Vec::new();
        loop {
            let (op, data) = self.read_frame()?;
            match op {
                0x8 => bail!("Steam closed the debug connection"),
                0x9 => self.send(0xA, &data)?, // ping → pong
                0x0..=0x2 => {
                    text.extend(data);
                    let Ok(reply) = serde_json::from_slice::<serde_json::Value>(&text) else {
                        continue; // a fragment: wait for the rest
                    };
                    text.clear();
                    if reply["id"].as_u64() != Some(id) {
                        continue; // an event, or an older reply
                    }
                    let r = &reply["result"];
                    if !r["exceptionDetails"].is_null() {
                        bail!("dashboard script failed: {}", r["exceptionDetails"]);
                    }
                    return Ok(r["result"]["value"].as_str().unwrap_or("").to_string());
                }
                _ => {}
            }
        }
    }

    /// Call the helper (installing it first if the page was reloaded).
    fn helper(&mut self, call: &str) -> Result<String> {
        let expr = format!("window.{HELPER_NAME} ? window.{HELPER_NAME}.{call} : 'nohelper'");
        let mut v = self.eval(&expr)?;
        if v == "nohelper" {
            self.eval(HELPER)?;
            v = self.eval(&expr)?;
        }
        if v == "missing" {
            bail!("no Room View button on the SteamVR dashboard bar");
        }
        Ok(v)
    }
}

enum Cmd {
    /// Looking at a zone: Room View on (remembering whether it was already on).
    Peek,
    /// Looking away: Room View off again, if a peek turned it on.
    Unpeek,
    Quit,
}

/// Switches Room View from a thread of its own, so a slow reply never holds up the screens.
pub struct RoomView {
    tx: Sender<Cmd>,
    /// The last problem reaching the button (shown in the menu), cleared when it works again.
    pub problem: Arc<Mutex<Option<String>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl RoomView {
    pub fn start() -> Self {
        let (tx, rx) = mpsc::channel();
        let problem = Arc::new(Mutex::new(None));
        let p = problem.clone();
        let thread = std::thread::Builder::new()
            .name("room-view".into())
            .spawn(move || room_view_thread(rx, p))
            .ok();
        RoomView {
            tx,
            problem,
            thread,
        }
    }

    pub fn peek(&self) {
        let _ = self.tx.send(Cmd::Peek);
    }

    pub fn unpeek(&self) {
        let _ = self.tx.send(Cmd::Unpeek);
    }

    pub fn problem(&self) -> Option<String> {
        self.problem.lock().ok().and_then(|p| p.clone())
    }

    /// Put Room View back if a peek turned it on, then stop (waits up to about 3 s).
    pub fn stop(mut self) {
        let _ = self.tx.send(Cmd::Unpeek);
        let _ = self.tx.send(Cmd::Quit);
        if let Some(t) = self.thread.take() {
            let deadline = Instant::now() + Duration::from_secs(3);
            while !t.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            if t.is_finished() {
                let _ = t.join();
            }
        }
    }
}

fn room_view_thread(rx: Receiver<Cmd>, problem: Arc<Mutex<Option<String>>>) {
    let mut bar: Option<Bar> = None;
    // Room View was off and a peek turned it on: looking away turns it off again.
    let mut turned_on = false;
    let mut last_fail: Option<Instant> = None;
    let mut run = |bar: &mut Option<Bar>, call: &str| -> Option<String> {
        // after a failure, don't hammer Steam: one try every 2 s
        if bar.is_none() && last_fail.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
            return None;
        }
        for attempt in 0..2 {
            let r = (|| -> Result<String> {
                if bar.is_none() {
                    *bar = Some(Bar::open()?);
                }
                bar.as_mut().unwrap().helper(call)
            })();
            match r {
                Ok(v) => {
                    if let Ok(mut p) = problem.lock()
                        && p.take().is_some()
                    {
                        info!("Room View: reachable again");
                    }
                    last_fail = None;
                    return Some(v);
                }
                Err(e) => {
                    *bar = None; // reconnect (Steam's UI may have restarted)
                    if attempt == 1 {
                        let msg = format!("{e:#}");
                        if let Ok(mut p) = problem.lock() {
                            if p.as_deref() != Some(&msg) {
                                warn!("Room View: {msg}");
                            }
                            *p = Some(msg);
                        }
                        last_fail = Some(Instant::now());
                    }
                }
            }
        }
        None
    };
    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Peek => {
                if let Some(was) = run(&mut bar, "set(true)") {
                    turned_on |= was == "off";
                    if was == "off" {
                        info!("peek: Room View on");
                    } else {
                        info!("peek: Room View was already on (left as it is)");
                    }
                }
            }
            Cmd::Unpeek => {
                if turned_on && run(&mut bar, "set(false)").is_some() {
                    turned_on = false;
                    info!("peek: Room View off");
                }
            }
            Cmd::Quit => break,
        }
    }
}

/// `frame-display peek [on|off]`: read Room View's state through the dashboard bar, or switch it.
pub fn run_test(args: &[String]) -> Result<()> {
    if args.first().map(String::as_str) == Some("gaze") {
        return gaze_test();
    }
    let mut bar = Bar::open()?;
    let call = match args.first().map(String::as_str) {
        Some("on") => "set(true)",
        Some("off") => "set(false)",
        _ => "get()",
    };
    let before = bar.helper(call)?;
    println!("Room View was {before}");
    if call != "get()" {
        std::thread::sleep(Duration::from_millis(300));
        println!("now asked to be {}", args[0]);
    }
    Ok(())
}

/// `frame-display peek gaze`: for 30 s, print where the headset looks relative to each saved
/// zone (to see why a peek does or doesn't happen). Read-only.
fn gaze_test() -> Result<()> {
    let vr = Vr::init_overlay()?;
    let l = layout::Layouts::load();
    println!(
        "{} zones; peek {}",
        l.zones.len(),
        if l.peek { "on" } else { "off" }
    );
    for _ in 0..60 {
        let dash = vr.dashboard_visible();
        match vr.hmd_pose() {
            Some(h) => {
                let (eye, dir) = gaze(&h);
                let mut line = format!(
                    "eye {:.2},{:.2},{:.2} looking {:.2},{:.2},{:.2} dashboard {}",
                    eye[0], eye[1], eye[2], dir[0], dir[1], dir[2], dash
                );
                for (i, z) in l.zones.iter().enumerate() {
                    match zone_hit(eye, dir, z) {
                        Some((t, x, y)) => {
                            line += &format!(
                                " | zone {i}: {t:.2} m away, {x:+.2} across, {y:+.2} up (half size {:.2}×{:.2}){}",
                                z.width_m / 2.0,
                                z.height_m() / 2.0,
                                if looks_at(eye, dir, z, GAZE_MARGIN_M) {
                                    " LOOKING"
                                } else {
                                    ""
                                }
                            )
                        }
                        None => line += &format!(" | zone {i}: not in front"),
                    }
                }
                println!("{line}");
            }
            None => println!("headset not tracking"),
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Looking at a zone

/// Where the headset looks: its position and forward direction.
pub fn gaze(hmd: &sys::HmdMatrix34_t) -> ([f32; 3], [f32; 3]) {
    let m = &hmd.m;
    ([m[0][3], m[1][3], m[2][3]], [-m[0][2], -m[1][2], -m[2][2]])
}

/// How close to a zone the gaze must pass (metres beyond its edges): head direction isn't
/// exactly where the eyes look, so zones are a little generous.
pub const GAZE_MARGIN_M: f32 = 0.07;

/// Whether a ray from `eye` along `dir` passes through the zone (within `margin` of it), and
/// the zone is no more than 3 m away.
pub fn looks_at(eye: [f32; 3], dir: [f32; 3], z: &Placement, margin: f32) -> bool {
    zone_hit(eye, dir, z).is_some_and(|(_, x, y)| {
        x.abs() <= z.width_m / 2.0 + margin && y.abs() <= z.height_m() / 2.0 + margin
    })
}

/// Where a ray from `eye` along `dir` meets the zone's plane: distance, and the point's offset
/// from the zone's centre (across, up), if it's in front and within 3 m.
pub fn zone_hit(eye: [f32; 3], dir: [f32; 3], z: &Placement) -> Option<(f32, f32, f32)> {
    let r = z.rotation();
    let col = |c: usize| [r[0][c], r[1][c], r[2][c]];
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let n = col(2);
    let denom = dot(dir, n);
    if denom.abs() < 1e-4 {
        return None;
    }
    let to = [0, 1, 2].map(|i| z.pos[i] - eye[i]);
    let t = dot(to, n) / denom;
    if !(0.0..=3.0).contains(&t) {
        return None;
    }
    let hit = [0, 1, 2].map(|i| eye[i] + dir[i] * t - z.pos[i]);
    Some((t, dot(hit, col(0)), dot(hit, col(1))))
}

/// A new zone: low and ahead, lying back to face you like a keyboard on a desk.
pub fn new_zone(hmd: Option<&sys::HmdMatrix34_t>, others: usize) -> Placement {
    let (eye, fwd) = layout::viewer(hmd);
    // a little to the side for each zone already there, so they don't land on each other
    let side = match others {
        0 => 0.0,
        n if n % 2 == 1 => 0.45 * n.div_ceil(2) as f32,
        n => -0.45 * (n / 2) as f32,
    };
    let (d, drop) = (0.5f32, 0.5f32);
    let a = fwd - side / d.max(0.3);
    let mut p = Placement::new(
        [eye[0] + a.sin() * d, eye[1] - drop, eye[2] + a.cos() * d],
        0.45,
    );
    p.aspect = SHAPES[0];
    p.face(eye);
    p.pitch = -(drop / d).atan(); // tilted back, face up towards you
    p
}

/// The shapes the shape button steps through (width / height): keyboard, mouse pad, square.
pub const SHAPES: [f32; 3] = [2.6, 1.5, 1.0];

/// The next standard shape after `aspect`, keeping the zone's area about the same.
pub fn next_shape(p: &mut Placement) {
    let i = SHAPES
        .iter()
        .position(|&s| (s - p.aspect).abs() < 0.01)
        .map_or(0, |i| (i + 1) % SHAPES.len());
    let area = p.width_m * p.height_m();
    p.aspect = SHAPES[i];
    p.width_m = (area * p.aspect).sqrt().clamp(ZONE_MIN_W, ZONE_MAX_W);
}

pub const ZONE_MIN_W: f32 = 0.12;
pub const ZONE_MAX_W: f32 = 1.6;

// ---------------------------------------------------------------------------------------------
// Zones in VR

/// The outline image's width in pixels (its height follows the zone's shape).
const FRAME_PX: u32 = 512;
const BAR_PX: (u32, u32) = (536, 72);
/// Same scale as the screens' bars.
const BAR_W_M: f32 = 0.575 * BAR_PX.0 as f32 / 1176.0;
const B_MINUS: (f32, f32) = (0.0, 84.0);
const B_PLUS: (f32, f32) = (92.0, 176.0);
const B_GRIP: (f32, f32) = (188.0, 340.0);
const B_SHAPE: (f32, f32) = (352.0, 436.0);
const B_REMOVE: (f32, f32) = (444.0, 528.0);
/// The thin outline's opacity while you're not working on the zone: hardly there.
const FAINT_ALPHA: f32 = 0.12;
/// How long a zone stays solid after the laser leaves it (time to reach its bar).
const EDIT_LINGER: Duration = Duration::from_millis(1500);
/// Thumbstick on a zone: metres per frame at full deflection.
const STICK_MOVE_M: f32 = 0.006;
const REMOVE_CONFIRM: Duration = Duration::from_secs(2);

/// A zone's outline, twice, one above the other: on top a thin line (how a zone sits while
/// you're not working on it), below it the solid frame with corner marks (while you are).
/// Switching is a change of texture bounds, not an upload. Returns the image and the height
/// of one version.
pub fn frame_image(aspect: f32) -> (Vec<u8>, u32) {
    let w = FRAME_PX;
    let h = ((w as f32 / aspect.max(0.2)).round() as u32).clamp(32, 1024);
    let thin = frame_version(aspect, true);
    let mut img = thin.0;
    img.extend(frame_version(aspect, false).0);
    (img, h)
}

fn frame_version(aspect: f32, thin: bool) -> (Vec<u8>, u32) {
    let w = FRAME_PX;
    let h = ((w as f32 / aspect.max(0.2)).round() as u32).clamp(32, 1024);
    let col = art::themed(LAVENDER);
    let ink = INK;
    let (wf, hf) = (w as f32, h as f32);
    let r = 28.0;
    let mut img = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            // distance inside the rounded rectangle's edge (positive = inside)
            let (qx, qy) = (
                (px - wf / 2.0).abs() - (wf / 2.0 - r),
                (py - hf / 2.0).abs() - (hf / 2.0 - r),
            );
            let d = -(qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r);
            if thin {
                // a 3 px line just inside the edge
                let k = (1.0 - ((d - 3.0).abs() - 1.5).clamp(0.0, 1.0)).max(0.0);
                let o = ((y * w + x) * 4) as usize;
                img[o..o + 4].copy_from_slice(&[
                    col[0] as u8,
                    col[1] as u8,
                    col[2] as u8,
                    (k * 255.0) as u8,
                ]);
                continue;
            }
            // a thick lavender band with a thin dark line inside it, so it shows on any room
            let band = (d.clamp(0.0, 1.0)) * (1.0 - ((d - 10.0).clamp(0.0, 1.0)));
            let line = (1.0 - ((d - 10.0).abs() - 1.5).clamp(0.0, 1.0)) * band.max(0.0);
            let corner = {
                let (cx, cy) = (px.min(wf - px), py.min(hf - py));
                // L-shaped marks in each corner, inside the band
                let arm = 70.0;
                ((cx < arm && (14.0..22.0).contains(&cy))
                    || (cy < arm && (14.0..22.0).contains(&cx)))
                    && d > 0.0
            };
            let (c, a) = if line > 0.0 {
                (ink, 0.9 * line + band * 0.1)
            } else if band > 0.0 || corner {
                (col, if corner { 1.0 } else { band })
            } else {
                ([0.0; 3], 0.0)
            };
            let o = ((y * w + x) * 4) as usize;
            img[o..o + 4].copy_from_slice(&[c[0] as u8, c[1] as u8, c[2] as u8, (a * 255.0) as u8]);
        }
    }
    (img, h)
}

/// A zone's bar: [ − ][ + ][ grip ][ shape ][ × ]. `armed`: × shows a check (tap again).
pub fn bar_image(armed: bool) -> Vec<u8> {
    let shadow = 6.0;
    let (top, bot) = (2.0, BAR_PX.1 as f32 - shadow - 2.0);
    let cy = (top + bot) / 2.0;
    let chip =
        |(x0, x1): (f32, f32), r: f32, fill: [f32; 3]| -> Chip { (x0, top, x1, bot, r, fill) };
    let pink = if armed {
        [255.0, 128.0, 128.0]
    } else {
        [255.0, 179.0, 209.0]
    };
    let chips = [
        chip(B_MINUS, 14.0, WHITE),
        chip(B_PLUS, 14.0, WHITE),
        chip(B_GRIP, 32.0, LAVENDER),
        chip(B_SHAPE, 14.0, [170.0, 232.0, 226.0]),
        chip(B_REMOVE, 14.0, pink),
    ];
    let mid = |(a, b): (f32, f32)| (a + b) / 2.0;
    let mut segs: Vec<Seg> = Vec::new();
    let (m, p) = (mid(B_MINUS), mid(B_PLUS));
    segs.push((m - 13.0, cy, m + 13.0, cy, 4.0));
    segs.push((p - 13.0, cy, p + 13.0, cy, 4.0));
    segs.push((p, cy - 13.0, p, cy + 13.0, 4.0));
    for i in 0..3 {
        let x = mid(B_GRIP) + (i as f32 - 1.0) * 16.0;
        segs.push((x, cy - 10.0, x, cy + 10.0, 3.0));
    }
    // shape: a wide box with a narrower one inside it
    let s = mid(B_SHAPE);
    for (hw, hh) in [(22.0f32, 10.0f32), (9.0, 9.0)] {
        let (x0, x1, y0, y1) = (s - hw, s + hw, cy - hh, cy + hh);
        segs.push((x0, y0, x1, y0, 2.5));
        segs.push((x1, y0, x1, y1, 2.5));
        segs.push((x1, y1, x0, y1, 2.5));
        segs.push((x0, y1, x0, y0, 2.5));
    }
    let x = mid(B_REMOVE);
    if armed {
        segs.push((x - 13.0, cy, x - 4.0, cy + 10.0, 4.0));
        segs.push((x - 4.0, cy + 10.0, x + 14.0, cy - 11.0, 4.0));
    } else {
        segs.push((x - 11.0, cy - 11.0, x + 11.0, cy + 11.0, 4.0));
        segs.push((x - 11.0, cy + 11.0, x + 11.0, cy - 11.0, 4.0));
    }
    art::paint(BAR_PX.0, BAR_PX.1, &chips, &segs, shadow, 4.5)
}

struct ZoneDrag {
    device: u32,
    rot: Mat3,
    offset: [f32; 3],
}

/// What happened to a zone this frame.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
pub enum ZoneAction {
    None,
    /// Moved, resized or reshaped: save.
    Changed,
    /// × confirmed.
    Remove,
}

pub struct Zone {
    pub place: Placement,
    frame: OverlayHandle,
    bar: OverlayHandle,
    /// Window mode: the camera's picture of the spot, under the outline (window.rs).
    video: OverlayHandle,
    video_shown: bool,
    drag: Option<ZoneDrag>,
    remove_armed: Option<Instant>,
    /// When the laser was last on the zone or its bar: it's solid (with its bar) until a
    /// moment after, otherwise a thin faded outline.
    last_hover: Instant,
    /// Drawn solid (Some(true)) or thin (Some(false)); None: not set up yet.
    solid: Option<bool>,
    /// The thin outline shows while you're not working on the zone (off: invisible, but
    /// pointing at it still brings it up).
    outline: bool,
    frame_h: u32,
    shown: bool,
}

impl Zone {
    /// `n`: a number unique among live zones (overlay keys must differ).
    pub fn new(vr: &Vr, n: u64, place: Placement) -> Result<Self> {
        let frame = vr.create_overlay(
            &format!("frame-mac-display.zone.{n}"),
            &format!("Peek zone {n}"),
        )?;
        let bar = vr.create_overlay(
            &format!("frame-mac-display.zonebar.{n}"),
            &format!("Peek zone {n} handle"),
        )?;
        let video = vr.create_overlay(
            &format!("frame-mac-display.zonevideo.{n}"),
            &format!("Window zone {n}"),
        )?;
        vr.set_sort_order(video, 0);
        vr.set_sort_order(frame, 1);
        vr.set_sort_order(bar, 2);
        vr.set_width(bar, BAR_W_M)?;
        vr.enable_mouse(bar, BAR_PX.0 as f32, BAR_PX.1 as f32)?;
        vr.set_raw_once(bar, &mut bar_image(false), BAR_PX.0, BAR_PX.1)?;
        let mut z = Zone {
            place,
            frame,
            bar,
            video,
            video_shown: false,
            drag: None,
            remove_armed: None,
            last_hover: Instant::now() - Duration::from_secs(10),
            solid: None,
            outline: true,
            frame_h: 0,
            shown: false,
        };
        z.redraw_frame(vr);
        z.apply(vr);
        Ok(z)
    }

    fn redraw_frame(&mut self, vr: &Vr) {
        let (mut img, h) = frame_image(self.place.aspect);
        let _ = vr.set_raw_once(self.frame, &mut img, FRAME_PX, h * 2);
        if h != self.frame_h {
            // the laser on the zone itself: pointing at it, grabbing it, the thumbstick
            let _ = vr.enable_mouse(self.frame, FRAME_PX as f32, h as f32);
            self.frame_h = h;
        }
        self.solid = None; // set the bounds again
    }

    /// Thin and faded, or solid with its bar.
    fn set_solid(&mut self, vr: &Vr, solid: bool) {
        if self.solid == Some(solid) {
            return;
        }
        if solid {
            vr.set_texture_bounds(self.frame, 0.0, 0.5, 1.0, 1.0);
            vr.set_alpha(self.frame, 1.0);
            if self.shown {
                let _ = vr.show(self.bar);
            }
        } else {
            vr.set_texture_bounds(self.frame, 0.0, 0.0, 1.0, 0.5);
            // invisible still takes the laser, so pointing at it brings it up
            vr.set_alpha(self.frame, if self.outline { FAINT_ALPHA } else { 0.0 });
            vr.hide(self.bar);
        }
        self.solid = Some(solid);
    }

    /// Light/dark changed: draw it again (two uploads, once).
    pub fn retheme(&mut self, vr: &Vr) {
        self.redraw_frame(vr);
        let _ = vr.set_raw_once(
            self.bar,
            &mut bar_image(self.remove_armed.is_some()),
            BAR_PX.0,
            BAR_PX.1,
        );
    }

    fn apply(&self, vr: &Vr) {
        let _ = vr.set_width(self.frame, self.place.width_m);
        let _ = vr.set_transform(self.frame, &self.place.transform());
        let _ = vr.set_width(self.video, self.place.width_m);
        let _ = vr.set_transform(self.video, &self.place.transform());
        let bar_h = BAR_W_M * BAR_PX.1 as f32 / BAR_PX.0 as f32;
        let _ = vr.set_transform(
            self.bar,
            &self.place.bar_transform(self.place.height_m(), bar_h),
        );
    }

    /// Show the faint outline, or nothing, while you're not working on the zone.
    pub fn set_outline(&mut self, vr: &Vr, on: bool) {
        if on != self.outline {
            self.outline = on;
            if self.solid == Some(false) {
                self.solid = None; // set the alpha again
                self.set_solid(vr, false);
            }
        }
    }

    pub fn set_shown(&mut self, vr: &Vr, on: bool) {
        if on == self.shown {
            return;
        }
        if on {
            let _ = vr.show(self.frame);
            if self.solid == Some(true) {
                let _ = vr.show(self.bar);
            }
        } else {
            vr.hide(self.frame);
            vr.hide(self.bar);
            self.hide_video(vr);
        }
        self.shown = on;
    }

    /// Move it (bring it to you); its shape and size stay.
    pub fn set_place(&mut self, vr: &Vr, mut p: Placement) {
        p.aspect = self.place.aspect;
        p.width_m = self.place.width_m;
        self.place = p;
        self.drag = None;
        self.apply(vr);
    }

    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub fn hovered(&self, vr: &Vr) -> bool {
        vr.is_hover_target(self.bar) || vr.is_hover_target(self.frame)
    }

    fn start_drag(&mut self, vr: &Vr, dev: u32) {
        if let Some(c) = vr.device_pose(dev) {
            let rc = layout::rotation_of(&c);
            let cm = c.m;
            let rel = [0, 1, 2].map(|i| self.place.pos[i] - cm[i][3]);
            let offset = [0, 1, 2].map(|i| (0..3).map(|r| cm[r][i] * rel[r]).sum());
            let rot = layout::mat_mul(&layout::transpose(&rc), &self.place.rotation());
            self.drag = Some(ZoneDrag {
                device: dev,
                rot,
                offset,
            });
        }
    }

    /// Thumbstick: slide the zone in its own plane (left/right across it, up/down along it:
    /// for a zone lying on the desk, up moves it away from you).
    fn stick_move(&mut self, vr: &Vr, x: f32, y: f32) {
        let r = self.place.rotation();
        for i in 0..3 {
            self.place.pos[i] += (r[i][0] * x + r[i][1] * y) * STICK_MOVE_M;
        }
        self.apply(vr);
    }

    /// Laser input on the zone and its bar, carrying it while held, and solid or faint.
    pub fn handle(&mut self, vr: &Vr, _dt: f32) -> ZoneAction {
        let mut action = ZoneAction::None;
        // the zone itself: pointing at it shows it solid; holding the trigger on it moves it;
        // the thumbstick slides it
        while let Some(ev) = vr.poll_overlay_event(self.frame) {
            let t = ev.eventType;
            if matches!(
                t,
                sys::EVREventType_EVREventType_VREvent_MouseMove
                    | sys::EVREventType_EVREventType_VREvent_MouseEnter
                    | sys::EVREventType_EVREventType_VREvent_MouseButtonDown
                    | sys::EVREventType_EVREventType_VREvent_ScrollSmooth
            ) {
                self.last_hover = Instant::now();
            }
            if t == sys::EVREventType_EVREventType_VREvent_MouseButtonDown {
                self.start_drag(vr, ev.trackedDeviceIndex);
            } else if t == sys::EVREventType_EVREventType_VREvent_MouseButtonUp
                && self.drag.take().is_some()
            {
                action = action.max(ZoneAction::Changed);
            } else if t == sys::EVREventType_EVREventType_VREvent_ScrollSmooth {
                let s = unsafe { ev.data.scroll };
                if s.xdelta != 0.0 || s.ydelta != 0.0 {
                    self.stick_move(vr, s.xdelta, s.ydelta);
                    action = action.max(ZoneAction::Changed);
                }
            }
        }
        while let Some(ev) = vr.poll_overlay_event(self.bar) {
            let t = ev.eventType;
            if matches!(
                t,
                sys::EVREventType_EVREventType_VREvent_MouseMove
                    | sys::EVREventType_EVREventType_VREvent_MouseEnter
                    | sys::EVREventType_EVREventType_VREvent_MouseButtonDown
                    | sys::EVREventType_EVREventType_VREvent_MouseButtonUp
                    | sys::EVREventType_EVREventType_VREvent_ScrollSmooth
            ) {
                self.last_hover = Instant::now();
            }
            if t == sys::EVREventType_EVREventType_VREvent_MouseButtonDown {
                let x = unsafe { ev.data.mouse }.x;
                let within = |(x0, x1): (f32, f32)| x >= x0 - 4.0 && x <= x1 + 4.0;
                if within(B_MINUS) || within(B_PLUS) {
                    let k = if within(B_PLUS) { 1.15 } else { 1.0 / 1.15 };
                    self.place.width_m = (self.place.width_m * k).clamp(ZONE_MIN_W, ZONE_MAX_W);
                    self.apply(vr);
                    action = action.max(ZoneAction::Changed);
                } else if within(B_SHAPE) {
                    next_shape(&mut self.place);
                    self.redraw_frame(vr);
                    self.apply(vr);
                    action = action.max(ZoneAction::Changed);
                } else if within(B_REMOVE) {
                    if self.remove_armed.is_some_and(|t| t > Instant::now()) {
                        action = action.max(ZoneAction::Remove);
                    } else {
                        self.remove_armed = Some(Instant::now() + REMOVE_CONFIRM);
                        let _ = vr.set_raw_once(self.bar, &mut bar_image(true), BAR_PX.0, BAR_PX.1);
                    }
                } else if within(B_GRIP) {
                    self.start_drag(vr, ev.trackedDeviceIndex);
                }
            } else if t == sys::EVREventType_EVREventType_VREvent_MouseButtonUp
                && self.drag.take().is_some()
            {
                action = action.max(ZoneAction::Changed);
            } else if t == sys::EVREventType_EVREventType_VREvent_ScrollSmooth {
                // thumbstick on the bar: moves the zone too (size is − / +)
                let s = unsafe { ev.data.scroll };
                if s.xdelta != 0.0 || s.ydelta != 0.0 {
                    self.stick_move(vr, s.xdelta, s.ydelta);
                    action = action.max(ZoneAction::Changed);
                }
            }
        }
        if self.remove_armed.is_some_and(|t| t <= Instant::now()) {
            self.remove_armed = None;
            let _ = vr.set_raw_once(self.bar, &mut bar_image(false), BAR_PX.0, BAR_PX.1);
        }
        if let Some(d) = &self.drag
            && let Some(c) = vr.device_pose(d.device)
        {
            // carried like it's held: it turns and tilts with the controller (no roll)
            let r = layout::mat_mul(&layout::rotation_of(&c), &d.rot);
            let cm = c.m;
            self.place.pos =
                [0, 1, 2].map(|r| cm[r][3] + (0..3).map(|i| cm[r][i] * d.offset[i]).sum::<f32>());
            self.place.set_rotation(&r);
            self.apply(vr);
        }
        let solid = self.drag.is_some()
            || self.remove_armed.is_some()
            || self.last_hover.elapsed() < EDIT_LINGER;
        self.set_solid(vr, solid);
        action
    }

    /// Window mode: show this picture (a rendered Vulkan image whose top `rows_frac` of rows
    /// is the zone).
    pub fn show_video(&mut self, vr: &Vr, tex: &mut sys::VRVulkanTextureData_t, rows_frac: f32) {
        if !self.shown {
            return;
        }
        vr.set_texture_bounds(self.video, 0.0, 0.0, 1.0, rows_frac);
        if vr.set_texture_vulkan(self.video, tex).is_ok() && !self.video_shown {
            let _ = vr.show(self.video);
            self.video_shown = true;
        }
    }

    pub fn hide_video(&mut self, vr: &Vr) {
        if self.video_shown {
            vr.hide(self.video);
            self.video_shown = false;
        }
    }

    pub fn destroy(self, vr: &Vr) {
        vr.destroy_overlay(self.video);
        vr.destroy_overlay(self.frame);
        vr.destroy_overlay(self.bar);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zone_ahead() -> Placement {
        // 1 m ahead (-Z), facing back at the origin
        let mut p = Placement::new([0.0, 1.0, -1.0], 0.5);
        p.aspect = 2.0;
        p.face([0.0, 1.0, 0.0]);
        p
    }

    #[test]
    fn looking_straight_at_a_zone_hits_it() {
        let z = zone_ahead();
        let eye = [0.0, 1.0, 0.0];
        assert!(looks_at(eye, [0.0, 0.0, -1.0], &z, 0.0));
        // 0.2 m to the side at 1 m: inside a 0.5 m wide zone
        let d = [0.2, 0.0, -1.0];
        assert!(looks_at(eye, d, &z, 0.0));
        // 0.4 m to the side: outside, but within a generous margin
        let d = [0.4, 0.0, -1.0];
        assert!(!looks_at(eye, d, &z, 0.0));
        assert!(looks_at(eye, d, &z, 0.2));
        // looking the other way never hits it
        assert!(!looks_at(eye, [0.0, 0.0, 1.0], &z, 0.5));
        // height: 0.5 / 2 = 0.25 m tall, so 0.2 m up is outside
        assert!(!looks_at(eye, [0.0, 0.2, -1.0], &z, 0.0));
    }

    #[test]
    fn a_new_zone_lies_on_the_desk_and_you_can_look_down_at_it() {
        // no headset: the viewer is at 1.4 m looking down -Z
        let z = new_zone(None, 0);
        let (eye, _) = layout::viewer(None);
        assert!(z.pos[1] < eye[1] - 0.3, "below the eyes");
        assert!(z.pitch < -0.5, "tilted back to face you: {}", z.pitch);
        // look at its centre
        let dir = [0, 1, 2].map(|i| z.pos[i] - eye[i]);
        assert!(looks_at(eye, dir, &z, 0.0));
        // straight ahead misses it
        assert!(!looks_at(eye, [0.0, 0.0, -1.0], &z, GAZE_MARGIN_M));
        // more zones go beside it, not on top of it
        let z2 = new_zone(None, 1);
        let z3 = new_zone(None, 2);
        assert!((z2.pos[0] - z.pos[0]).abs() > 0.3 && (z3.pos[0] - z.pos[0]).abs() > 0.3);
        assert!((z2.pos[0] - z3.pos[0]).abs() > 0.3);
    }

    #[test]
    fn shapes_cycle_and_keep_the_area() {
        let mut p = new_zone(None, 0);
        let area = p.width_m * p.height_m();
        for _ in 0..SHAPES.len() {
            next_shape(&mut p);
            assert!((p.width_m * p.height_m() - area).abs() < 0.01);
        }
        assert!(
            (p.aspect - SHAPES[0]).abs() < 1e-6,
            "back to the first shape"
        );
    }

    #[test]
    fn images_draw() {
        let (img, h) = frame_image(2.6);
        assert_eq!(img.len(), (FRAME_PX * h * 2 * 4) as usize);
        // both versions: the middle is see-through, the edge isn't; the thin one's line is
        // thinner
        let a = |x: u32, y: u32| img[((y * FRAME_PX + x) * 4 + 3) as usize];
        for top in [0, h] {
            assert_eq!(a(FRAME_PX / 2, top + h / 2), 0);
            assert!(a(FRAME_PX / 2, top + 3) > 100);
        }
        assert_eq!(a(FRAME_PX / 2, 9), 0, "thin: nothing 9 px in");
        assert!(a(FRAME_PX / 2, h + 9) > 100, "solid: a thick band");
        let bar = bar_image(false);
        assert_eq!(bar.len(), (BAR_PX.0 * BAR_PX.1 * 4) as usize);
        if let Ok(p) = std::env::var("PEEK_PPM") {
            let h = h * 2;
            let mut out = format!("P6\n{} {}\n255\n", FRAME_PX, h + BAR_PX.1).into_bytes();
            for y in 0..h + BAR_PX.1 {
                for x in 0..FRAME_PX {
                    let px = if y < h {
                        let o = ((y * FRAME_PX + x) * 4) as usize;
                        [img[o], img[o + 1], img[o + 2], img[o + 3]]
                    } else if x < BAR_PX.0 {
                        let o = (((y - h) * BAR_PX.0 + x) * 4) as usize;
                        [bar[o], bar[o + 1], bar[o + 2], bar[o + 3]]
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

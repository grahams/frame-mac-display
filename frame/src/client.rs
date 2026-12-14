//! `frame-display connect [MAC]`: show the Mac's displays as screens in the room.
//!
//! - Finds the Mac by Bonjour (or takes an address), and reconnects by itself.
//! - One SteamVR overlay per display, each with its own hardware decoder, placed where you
//!   left it last time (or in an arc in front of you).
//! - A grab bar under each screen: drag it with the laser to move the screen; scroll on it to
//!   resize (up/down) or curve (left/right) the screen.
//! - Pointing at a screen moves the Mac's cursor there; the trigger clicks; the thumbstick
//!   scrolls.
//!
//! Lost video frames are dropped, never waited for: the screen resyncs on the next keyframe,
//! which it asks the Mac for (the same approach as Valve's own streaming client).

use std::collections::HashMap;
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use proto::{ClientMsg, DisplayInfo, HostMsg, MouseButton};
use tracing::{info, warn};

use crate::codec::{self, Codec, Decoder};
use crate::gpu::{Converter, Gpu, Nv12Layout};
use crate::layout::{self, Layouts, Placement};
use crate::openvr::{OverlayHandle, Vr, sys};

const BAR_W_M: f32 = 0.30;
const BAR_PX: (u32, u32) = (600, 72);
/// Bar layout (pixels across): [ − ][ + ]  ═══ grip ═══  [ arrange ]
const ZONE_MINUS: (f32, f32) = (0.0, 84.0);
const ZONE_PLUS: (f32, f32) = (92.0, 176.0);
const ZONE_GRIP: (f32, f32) = (188.0, 500.0);
const ZONE_ARRANGE: (f32, f32) = (512.0, 592.0);
const SIZE_STEP: f32 = 1.15;

enum NetEvent {
    Connected(String),
    Displays(Vec<DisplayInfo>),
    Frame(proto::Frame),
    Disconnected(String),
}

fn opt<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

pub fn run(args: &[String]) -> Result<()> {
    let target = args.first().filter(|a| !a.starts_with("--")).cloned();
    let width_m: f32 = opt(args, "--width-m")
        .map(str::parse)
        .transpose()?
        .unwrap_or(0.95);
    let dist: f32 = opt(args, "--dist")
        .map(str::parse)
        .transpose()?
        .unwrap_or(1.1);
    let seconds: Option<f64> = opt(args, "--seconds").map(str::parse).transpose()?;
    let snapshot = opt(args, "--snapshot").map(str::to_owned);

    let (ev_tx, ev_rx) = mpsc::sync_channel::<NetEvent>(8);
    let (ctl_tx, ctl_rx) = tokio::sync::mpsc::unbounded_channel::<ClientMsg>();
    let net_thread = std::thread::Builder::new()
        .name("net".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(network_loop(target, ev_tx, ctl_rx));
        })?;
    let r = show(ev_rx, ctl_tx, width_m, dist, seconds, snapshot);
    let _ = net_thread.join();
    r
}

// ---------------------------------------------------------------------------------------------
// Network

/// Find the Mac: an explicit address, else Bonjour (preferring the last Mac used).
async fn resolve(target: &Option<String>) -> Result<SocketAddr> {
    if let Some(t) = target {
        let with_port = if t.contains(':') {
            t.clone()
        } else {
            format!("{t}:{}", proto::DEFAULT_PORT)
        };
        return with_port
            .to_socket_addrs()?
            .next()
            .context("could not resolve host");
    }
    let last = Layouts::load().last_host;
    tokio::task::spawn_blocking(move || discover(last.as_deref(), Duration::from_secs(4))).await?
}

fn discover(prefer: Option<&str>, wait: Duration) -> Result<SocketAddr> {
    let mdns = mdns_sd::ServiceDaemon::new()?;
    let rx = mdns.browse(proto::SERVICE_TYPE)?;
    let deadline = Instant::now() + wait;
    let mut found: Vec<(String, SocketAddr)> = Vec::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let Ok(ev) = rx.recv_timeout(left) else { break };
        if let mdns_sd::ServiceEvent::ServiceResolved(info) = ev {
            let name = info
                .get_fullname()
                .split('.')
                .next()
                .unwrap_or("")
                .to_string();
            if let Some(ip) = info.get_addresses_v4().into_iter().next() {
                let addr = SocketAddr::from((*ip, info.get_port()));
                info!("found \"{name}\" at {addr}");
                if prefer.is_none_or(|p| p == name) {
                    let _ = mdns.shutdown();
                    return Ok(addr);
                }
                found.push((name, addr));
            }
        }
    }
    let _ = mdns.shutdown();
    found
        .into_iter()
        .next()
        .map(|f| f.1)
        .context("no Mac found: is Frame Display running on it, on the same network?")
}

async fn network_loop(
    target: Option<String>,
    events: SyncSender<NetEvent>,
    mut ctl: tokio::sync::mpsc::UnboundedReceiver<ClientMsg>,
) {
    let mut backoff = Duration::from_millis(500);
    loop {
        let r = async {
            let addr = resolve(&target).await?;
            session(addr, &events, &mut ctl).await
        }
        .await;
        match r {
            Ok(Stop::Quit) => return,
            Ok(Stop::Reconnect) => backoff = Duration::from_millis(300),
            Err(e) => {
                warn!("{e:#}");
                backoff = (backoff * 2).min(Duration::from_secs(5));
            }
        }
        if events
            .send(NetEvent::Disconnected("reconnecting".into()))
            .is_err()
        {
            return;
        }
        // Quit promptly if the display side has finished meanwhile.
        if tokio::time::timeout(backoff, ctl.recv())
            .await
            .is_ok_and(|m| m.is_none())
        {
            return;
        }
    }
}

enum Stop {
    Quit,
    Reconnect,
}

async fn session(
    addr: SocketAddr,
    events: &SyncSender<NetEvent>,
    ctl: &mut tokio::sync::mpsc::UnboundedReceiver<ClientMsg>,
) -> Result<Stop> {
    info!("connecting to {addr}");
    let conn = net::connect(addr).await?;
    let (mut tx, mut rx) = conn.open_bi().await?;
    let device_name = std::fs::read_to_string("/etc/hostname")
        .unwrap_or_else(|_| "Steam Frame".into())
        .trim()
        .to_string();
    net::send_msg(
        &mut tx,
        &ClientMsg::Hello {
            version: proto::PROTOCOL_VERSION,
            device_name,
            decoders: vec![proto::Codec::Hevc],
        },
    )
    .await?;
    let mut reasm: HashMap<u32, proto::Reassembler> = HashMap::new();
    loop {
        tokio::select! {
            msg = net::recv_msg::<HostMsg>(&mut rx) => match msg {
                Ok(HostMsg::Welcome { host_name, .. }) => {
                    info!("connected to {host_name}");
                    if events.send(NetEvent::Connected(host_name)).is_err() { return Ok(Stop::Quit) }
                }
                Ok(HostMsg::Displays(d)) => {
                    reasm.clear();
                    if events.send(NetEvent::Displays(d)).is_err() { return Ok(Stop::Quit) }
                }
                Ok(HostMsg::Error(e)) => bail!("Mac: {e}"),
                Ok(_) => {}
                Err(e) => {
                    if let Some(quinn::ConnectionError::ApplicationClosed(c)) = conn.close_reason() {
                        info!("Mac closed the session ({}): reconnecting", String::from_utf8_lossy(&c.reason));
                        return Ok(Stop::Reconnect);
                    }
                    return Err(e);
                }
            },
            d = conn.read_datagram() => {
                let d = d?;
                let Ok((hdr, payload)) = proto::decode_video(&d) else { continue };
                if let Some(frame) = reasm.entry(hdr.display).or_default().push(hdr, payload) {
                    match events.try_send(NetEvent::Frame(frame)) {
                        Ok(()) | Err(TrySendError::Full(_)) => {} // behind: drop, resync on a keyframe
                        Err(TrySendError::Disconnected(_)) => return Ok(Stop::Quit),
                    }
                }
            },
            m = ctl.recv() => match m {
                Some(m) => net::send_msg(&mut tx, &m).await?,
                None => {
                    conn.close(0u32.into(), b"bye");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    return Ok(Stop::Quit);
                }
            },
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Screens

struct Drag {
    device: u32,
    /// Screen centre in the controller's frame.
    offset: [f32; 3],
}

struct Screen {
    info: DisplayInfo,
    key: String,
    overlay: OverlayHandle,
    bar: OverlayHandle,
    decoder: Decoder,
    conv: Converter,
    place: Placement,
    need_key: bool,
    last_frame: Option<u32>,
    last_push: Option<Instant>,
    last_output: Instant,
    last_key_req: Instant,
    drag: Option<Drag>,
    pointer: (f32, f32),
}

/// The bar under each screen, in the app's neobrutalist style (same palette as the icon):
/// chunky chips with thick black outlines and hard shadows.
///   [ − ][ + ]  ═══ grip ═══  [ arrange ]
fn bar_image() -> Vec<u8> {
    const INK: [f32; 3] = [17.0, 17.0, 17.0];
    const YELLOW: [f32; 3] = [255.0, 214.0, 10.0];
    const WHITE: [f32; 3] = [255.0, 255.0, 255.0];
    const CYAN: [f32; 3] = [56.0, 200.0, 255.0];
    let shadow = 6.0;
    let border = 4.5;
    let (top, bottom) = (2.0, BAR_PX.1 as f32 - shadow - 2.0);
    let chips = [
        (ZONE_MINUS, WHITE, 14.0),
        (ZONE_PLUS, WHITE, 14.0),
        (ZONE_GRIP, YELLOW, 32.0),
        (ZONE_ARRANGE, CYAN, 14.0),
    ];
    // signed distance to a rounded rectangle
    let rrect = |px: f32, py: f32, (x0, x1): (f32, f32), r: f32| {
        let (cx, cy, hx, hy) = (
            (x0 + x1) / 2.0,
            (top + bottom) / 2.0,
            (x1 - x0) / 2.0,
            (bottom - top) / 2.0,
        );
        let (qx, qy) = ((px - cx).abs() - (hx - r), (py - cy).abs() - (hy - r));
        qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
    };
    let cov = |d: f32| (0.5 - d).clamp(0.0, 1.0);
    let cy = (top + bottom) / 2.0;
    let mid = |(x0, x1): (f32, f32)| (x0 + x1) / 2.0;
    // glyphs, as unions of boxes: (centre x, centre y, half w, half h)
    let mut glyph: Vec<(f32, f32, f32, f32)> = vec![
        (mid(ZONE_MINUS), cy, 15.0, 4.0),
        (mid(ZONE_PLUS), cy, 15.0, 4.0),
        (mid(ZONE_PLUS), cy, 4.0, 15.0),
    ];
    for i in 0..3 {
        glyph.push((mid(ZONE_GRIP) + (i as f32 - 1.0) * 16.0, cy, 3.0, 12.0));
    }
    // arrange: three little screens side by side
    for i in 0..3 {
        let h = if i == 1 { 10.0 } else { 8.0 };
        glyph.push((mid(ZONE_ARRANGE) + (i as f32 - 1.0) * 17.0, cy, 6.5, h));
    }
    let mut img = vec![0u8; (BAR_PX.0 * BAR_PX.1 * 4) as usize];
    for y in 0..BAR_PX.1 {
        for x in 0..BAR_PX.0 {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            // composite back to front: shadows, then each chip (outline, fill), then glyphs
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
            for &(z, _, r) in &chips {
                over(INK, cov(rrect(px - shadow, py - shadow, z, r)));
            }
            for &(z, fill, r) in &chips {
                let d = rrect(px, py, z, r);
                over(INK, cov(d));
                over(fill, cov(d + border));
            }
            for &(gx, gy, hw, hh) in &glyph {
                let (qx, qy) = ((px - gx).abs() - hw, (py - gy).abs() - hh);
                over(INK, cov(qx.max(qy)));
            }
            let o = ((y * BAR_PX.0 + x) * 4) as usize;
            img[o..o + 4].copy_from_slice(&[c[0] as u8, c[1] as u8, c[2] as u8, (a * 255.0) as u8]);
        }
    }
    img
}

/// What the laser did to a screen this frame.
#[derive(PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
enum Action {
    None,
    /// Size or curve changed: save it.
    Changed,
    /// A drag ended: snap to neighbours, then save.
    Dropped,
    /// The arrange button: put every screen in a tidy row.
    Arrange,
}

impl Screen {
    fn new(vr: &Vr, gpu: &Gpu, info: DisplayInfo, key: String, place: Placement) -> Result<Self> {
        let decoder = Decoder::new(Codec::from_proto(info.codec), info.width, info.height)?;
        let conv = Converter::new(gpu, info.width, info.height)?;
        let overlay =
            vr.create_overlay(&format!("frame-mac-display.screen.{}", info.id), &info.name)?;
        vr.enable_mouse(overlay, info.width as f32, info.height as f32)?;
        let bar = vr.create_overlay(
            &format!("frame-mac-display.bar.{}", info.id),
            &format!("{} handle", info.name),
        )?;
        vr.set_width(bar, BAR_W_M)?;
        vr.enable_mouse(bar, BAR_PX.0 as f32, BAR_PX.1 as f32)?;
        vr.set_raw_once(bar, &mut bar_image(), BAR_PX.0, BAR_PX.1)?;
        let s = Screen {
            info,
            key,
            overlay,
            bar,
            decoder,
            conv,
            place,
            need_key: true,
            last_frame: None,
            last_push: None,
            last_output: Instant::now(),
            last_key_req: Instant::now() - Duration::from_secs(1),
            drag: None,
            pointer: (0.5, 0.5),
        };
        s.apply_placement(vr)?;
        vr.show(overlay)?;
        vr.show(bar)?;
        Ok(s)
    }

    fn height_m(&self) -> f32 {
        self.place.width_m * self.info.height as f32 / self.info.width as f32
    }

    fn apply_placement(&self, vr: &Vr) -> Result<()> {
        vr.set_width(self.overlay, self.place.width_m)?;
        vr.set_curvature(self.overlay, self.place.curvature)?;
        vr.set_transform(self.overlay, &self.place.transform())?;
        let bar_h = BAR_W_M * BAR_PX.1 as f32 / BAR_PX.0 as f32;
        vr.set_transform(self.bar, &self.place.bar_transform(self.height_m(), bar_h))
    }

    fn request_key(&mut self, ctl: &tokio::sync::mpsc::UnboundedSender<ClientMsg>) {
        if self.last_key_req.elapsed() > Duration::from_millis(200) {
            let _ = ctl.send(ClientMsg::RequestKeyframe {
                display: self.info.id,
            });
            self.last_key_req = Instant::now();
        }
    }

    /// Decode one received frame and put it on the overlay. Returns the target shown, if any.
    fn on_frame(
        &mut self,
        vr: &Vr,
        gpu: &Gpu,
        f: proto::Frame,
        ctl: &tokio::sync::mpsc::UnboundedSender<ClientMsg>,
    ) -> Result<Option<usize>> {
        if self
            .last_frame
            .is_some_and(|l| f.hdr.frame != l.wrapping_add(1))
        {
            self.need_key = true; // a frame went missing
        }
        self.last_frame = Some(f.hdr.frame);
        if self.need_key && !f.hdr.keyframe {
            self.request_key(ctl);
            return Ok(None);
        }
        self.need_key = false;
        self.decoder.push(&f.data, f.hdr.frame as u64)?;
        self.last_push = Some(Instant::now());
        let Some(out) = self.decoder.poll_frame(Duration::from_millis(30))? else {
            return Ok(None);
        };
        let (fmt, _) = self.decoder.capture_format().unwrap();
        let (stride, uv_off) = codec::nv12_layout(&fmt);
        let layout = Nv12Layout {
            coded_width: fmt.width,
            coded_height: fmt.height,
            stride: stride as u32,
            uv_offset: uv_off as u32,
        };
        let dec = &self.decoder;
        let ti = self
            .conv
            .convert(gpu, out.generation, out.index, &layout, || {
                dec.export_dmabuf(out.index)
            })?;
        let mut tex = self.conv.texture_data(gpu, ti);
        vr.set_texture_vulkan(self.overlay, &mut tex)?;
        self.decoder.release(&out)?;
        self.last_output = Instant::now();
        Ok(Some(ti))
    }

    /// A stuck decoder (input but no output) resyncs on a fresh keyframe.
    fn check_stuck(&mut self, ctl: &tokio::sync::mpsc::UnboundedSender<ClientMsg>) {
        if let Some(p) = self.last_push
            && p > self.last_output
            && self.last_output.elapsed() > Duration::from_millis(300)
        {
            warn!(
                "{}: decoder made no progress for 300 ms; asking for a keyframe",
                self.info.name
            );
            self.need_key = true;
            self.last_push = None;
            self.request_key(ctl);
        }
    }

    /// Laser input on the screen (forwarded to the Mac) and its bar (move, resize, arrange).
    fn handle_input(
        &mut self,
        vr: &Vr,
        ctl: &tokio::sync::mpsc::UnboundedSender<ClientMsg>,
    ) -> Action {
        let mut action = Action::None;
        let (w, h) = (self.info.width as f32, self.info.height as f32);
        let id = self.info.id;
        while let Some(ev) = vr.poll_overlay_event(self.overlay) {
            let t = ev.eventType;
            if t == sys::EVREventType_EVREventType_VREvent_MouseMove {
                let m = unsafe { ev.data.mouse };
                self.pointer = ((m.x / w).clamp(0.0, 1.0), (1.0 - m.y / h).clamp(0.0, 1.0));
                let _ = ctl.send(ClientMsg::PointerMove {
                    display: id,
                    x: self.pointer.0,
                    y: self.pointer.1,
                });
            } else if t == sys::EVREventType_EVREventType_VREvent_MouseButtonDown
                || t == sys::EVREventType_EVREventType_VREvent_MouseButtonUp
            {
                let m = unsafe { ev.data.mouse };
                let button = match m.button {
                    sys::EVRMouseButton_EVRMouseButton_VRMouseButton_Right => MouseButton::Right,
                    sys::EVRMouseButton_EVRMouseButton_VRMouseButton_Middle => MouseButton::Middle,
                    _ => MouseButton::Left,
                };
                self.pointer = ((m.x / w).clamp(0.0, 1.0), (1.0 - m.y / h).clamp(0.0, 1.0));
                let _ = ctl.send(ClientMsg::PointerMove {
                    display: id,
                    x: self.pointer.0,
                    y: self.pointer.1,
                });
                let down = t == sys::EVREventType_EVREventType_VREvent_MouseButtonDown;
                let _ = ctl.send(ClientMsg::PointerButton {
                    display: id,
                    button,
                    down,
                });
            } else if t == sys::EVREventType_EVREventType_VREvent_ScrollSmooth {
                let s = unsafe { ev.data.scroll };
                // Thumbstick deflection per frame → pixels.
                let _ = ctl.send(ClientMsg::Scroll {
                    display: id,
                    dx: s.xdelta * 40.0,
                    dy: s.ydelta * 40.0,
                });
            }
        }
        while let Some(ev) = vr.poll_overlay_event(self.bar) {
            let t = ev.eventType;
            if t == sys::EVREventType_EVREventType_VREvent_MouseButtonDown {
                let x = unsafe { ev.data.mouse }.x;
                let within = |(x0, x1): (f32, f32)| x >= x0 - 4.0 && x <= x1 + 4.0;
                if within(ZONE_MINUS) || within(ZONE_PLUS) {
                    let k = if within(ZONE_PLUS) {
                        SIZE_STEP
                    } else {
                        1.0 / SIZE_STEP
                    };
                    self.place.width_m = (self.place.width_m * k).clamp(0.3, 4.0);
                    let _ = self.apply_placement(vr);
                    action = action.max(Action::Changed);
                } else if within(ZONE_ARRANGE) {
                    action = Action::Arrange;
                } else {
                    let dev = ev.trackedDeviceIndex;
                    if let Some(c) = vr.device_pose(dev) {
                        let c = c.m;
                        let rel = [
                            self.place.pos[0] - c[0][3],
                            self.place.pos[1] - c[1][3],
                            self.place.pos[2] - c[2][3],
                        ];
                        // Rᵀ · rel: the screen centre in the controller's own frame.
                        let offset = [0, 1, 2].map(|i| (0..3).map(|r| c[r][i] * rel[r]).sum());
                        self.drag = Some(Drag {
                            device: dev,
                            offset,
                        });
                    }
                }
            } else if t == sys::EVREventType_EVREventType_VREvent_MouseButtonUp
                && self.drag.take().is_some()
            {
                action = action.max(Action::Dropped);
            } else if t == sys::EVREventType_EVREventType_VREvent_ScrollSmooth {
                // Thumbstick on the bar: up/down resizes smoothly, left/right curves.
                let s = unsafe { ev.data.scroll };
                self.place.width_m = (self.place.width_m * (1.0 + s.ydelta * 0.04)).clamp(0.3, 4.0);
                self.place.curvature = (self.place.curvature + s.xdelta * 0.01).clamp(0.0, 0.5);
                let _ = self.apply_placement(vr);
                action = action.max(Action::Changed);
            }
        }
        if let Some(d) = &self.drag
            && let Some(c) = vr.device_pose(d.device)
        {
            let c = c.m;
            self.place.pos =
                [0, 1, 2].map(|r| c[r][3] + (0..3).map(|i| c[r][i] * d.offset[i]).sum::<f32>());
            if let Some(hmd) = vr.hmd_pose() {
                self.place.face([hmd.m[0][3], hmd.m[1][3], hmd.m[2][3]]);
            }
            let _ = self.apply_placement(vr);
        }
        action
    }

    fn destroy(self, vr: &Vr, gpu: &Gpu) {
        vr.destroy_overlay(self.overlay);
        vr.destroy_overlay(self.bar);
        self.conv.destroy(gpu);
    }
}

fn show(
    events: Receiver<NetEvent>,
    ctl: tokio::sync::mpsc::UnboundedSender<ClientMsg>,
    width_m: f32,
    dist: f32,
    seconds: Option<f64>,
    mut snapshot: Option<String>,
) -> Result<()> {
    let vr = Vr::init_overlay()?;
    let gpu = Gpu::new(&vr.vulkan_instance_extensions(), |pd| {
        use ash::vk::Handle;
        vr.vulkan_device_extensions(pd.as_raw() as *mut _)
    })?;
    let mut layouts = Layouts::load();
    let mut host = String::from("Mac");
    let mut screens: Vec<Screen> = Vec::new();
    let start = Instant::now();
    let (mut shown, mut stat_t, mut dirty_since) = (0u32, Instant::now(), None::<Instant>);

    let result = (|| -> Result<()> {
        loop {
            if seconds.is_some_and(|s| start.elapsed().as_secs_f64() > s) || vr.poll_quit() {
                return Ok(());
            }
            // Wait briefly for network events, then drain what is queued.
            let mut batch = Vec::new();
            match events.recv_timeout(Duration::from_millis(8)) {
                Ok(e) => batch.push(e),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => bail!("network thread ended"),
            }
            batch.extend(events.try_iter());
            for ev in batch {
                match ev {
                    NetEvent::Connected(h) => {
                        host = h;
                        layouts.last_host = Some(host.clone());
                        layouts.save();
                    }
                    NetEvent::Displays(list) => {
                        for s in screens.drain(..) {
                            s.destroy(&vr, &gpu);
                        }
                        let widths: Vec<f32> = list.iter().map(|_| width_m).collect();
                        let defaults =
                            layout::default_placements(vr.hmd_pose().as_ref(), &widths, dist);
                        for (d, def) in list.into_iter().zip(defaults) {
                            let key = Layouts::key(&host, &d.name);
                            let place = layouts.screens.get(&key).copied().unwrap_or(def);
                            info!(
                                "screen {:?}: {}x{} at {:?}",
                                d.name, d.width, d.height, place.pos
                            );
                            screens.push(Screen::new(&vr, &gpu, d, key, place)?);
                        }
                    }
                    NetEvent::Frame(f) => {
                        if let Some(s) = screens.iter_mut().find(|s| s.info.id == f.hdr.display)
                            && let Some(ti) = s.on_frame(&vr, &gpu, f, &ctl)?
                        {
                            shown += 1;
                            if snapshot.is_some() && start.elapsed() > Duration::from_secs(4) {
                                let path = snapshot.take().unwrap();
                                save_ppm(
                                    &path,
                                    s.info.width,
                                    s.info.height,
                                    &s.conv.read_back(&gpu, ti)?,
                                )?;
                                info!("snapshot of {:?} saved to {path}", s.info.name);
                            }
                        }
                    }
                    NetEvent::Disconnected(why) => {
                        if !screens.is_empty() {
                            info!("disconnected ({why}); screens hidden until the Mac is back");
                        }
                        for s in screens.drain(..) {
                            s.destroy(&vr, &gpu);
                        }
                    }
                }
            }
            let mut arrange = false;
            for i in 0..screens.len() {
                screens[i].check_stuck(&ctl);
                let action = screens[i].handle_input(&vr, &ctl);
                if action == Action::Dropped {
                    let others: Vec<Placement> = screens
                        .iter()
                        .enumerate()
                        .filter(|(j, _)| *j != i)
                        .map(|(_, o)| o.place)
                        .collect();
                    let (eye, _) = layout::viewer(vr.hmd_pose().as_ref());
                    layout::snap(&mut screens[i].place, &others, eye);
                    let _ = screens[i].apply_placement(&vr);
                }
                arrange |= action == Action::Arrange;
                if action != Action::None {
                    layouts
                        .screens
                        .insert(screens[i].key.clone(), screens[i].place);
                    dirty_since.get_or_insert(Instant::now());
                }
            }
            if arrange {
                // Keep the screens' current left-to-right order and sizes.
                let hmd = vr.hmd_pose();
                let (eye, fwd) = layout::viewer(hmd.as_ref());
                screens.sort_by(|a, b| {
                    layout::bearing(eye, fwd, b.place.pos).total_cmp(&layout::bearing(
                        eye,
                        fwd,
                        a.place.pos,
                    ))
                });
                let widths: Vec<f32> = screens.iter().map(|s| s.place.width_m).collect();
                let curves: Vec<f32> = screens.iter().map(|s| s.place.curvature).collect();
                for (s, p) in screens.iter_mut().zip(layout::arrange_row(
                    hmd.as_ref(),
                    &widths,
                    dist,
                    &curves,
                )) {
                    s.place = p;
                    let _ = s.apply_placement(&vr);
                    layouts.screens.insert(s.key.clone(), p);
                }
                dirty_since.get_or_insert(Instant::now());
            }
            if dirty_since.is_some_and(|t| t.elapsed() > Duration::from_millis(500)) {
                layouts.save();
                dirty_since = None;
            }
            if stat_t.elapsed() >= Duration::from_secs(10) && !screens.is_empty() {
                info!(
                    "{} screens, {:.1} frames/s shown",
                    screens.len(),
                    shown as f32 / stat_t.elapsed().as_secs_f32()
                );
                (shown, stat_t) = (0, Instant::now());
            }
        }
    })();
    for s in screens.drain(..) {
        s.destroy(&vr, &gpu);
    }
    if dirty_since.is_some() {
        layouts.save();
    }
    drop(ctl); // the network thread says goodbye to the Mac
    drop(vr);
    drop(gpu);
    result
}

/// Debug aid: write an RGBA frame as a binary PPM.
fn save_ppm(path: &str, w: u32, h: u32, rgba: &[u8]) -> Result<()> {
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    out.extend(
        rgba.as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2]]),
    );
    std::fs::write(path, out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn bar_image_is_opaque_in_the_middle() {
        let img = super::bar_image();
        let (w, h) = super::BAR_PX;
        let mid = (((h / 2) * w + w / 4) * 4) as usize;
        assert_eq!(img[mid + 3], 255);
        assert_eq!(img[3], 0); // top-left corner is transparent
        if let Ok(p) = std::env::var("BAR_PPM") {
            let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
            for px in img.as_chunks::<4>().0 {
                let a = px[3] as u32;
                out.extend([0, 1, 2].map(|k| ((px[k] as u32 * a + 236 * (255 - a)) / 255) as u8));
            }
            std::fs::write(p, out).unwrap();
        }
    }
}

//! `frame-display connect HOST`: receive a Mac display and show it on a SteamVR overlay.
//!
//! Network (tokio, background thread) → reassembled frames → main thread: decoder → Vulkan →
//! overlay. Frames are dropped, never queued up: after any loss we skip to the next keyframe
//! (and ask the Mac for one), like Valve's own streaming client does.

use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use proto::{ClientMsg, DisplayInfo, HostMsg};
use tracing::{info, warn};

use crate::codec::{self, Codec, Decoder};
use crate::gpu::{Converter, Gpu, Nv12Layout};
use crate::openvr::{self, Vr};

enum NetEvent {
    Displays(Vec<DisplayInfo>),
    Frame(proto::Frame),
    Closed(String),
}

fn opt<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

pub fn run(args: &[String]) -> Result<()> {
    let host = args
        .first()
        .filter(|a| !a.starts_with("--"))
        .context("usage: connect HOST[:PORT]")?;
    let addr: SocketAddr = if host.contains(':') {
        host.to_socket_addrs()?
    } else {
        (host.as_str(), proto::DEFAULT_PORT).to_socket_addrs()?
    }
    .next()
    .context("could not resolve host")?;
    let width_m: f32 = opt(args, "--width-m")
        .map(str::parse)
        .transpose()?
        .unwrap_or(1.8);
    let dist: f32 = opt(args, "--dist")
        .map(str::parse)
        .transpose()?
        .unwrap_or(1.4);
    let seconds: Option<f64> = opt(args, "--seconds").map(str::parse).transpose()?;

    let (ev_tx, ev_rx) = mpsc::sync_channel::<NetEvent>(4);
    let (ctl_tx, ctl_rx) = tokio::sync::mpsc::unbounded_channel::<ClientMsg>();
    std::thread::Builder::new()
        .name("net".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            if let Err(e) = rt.block_on(network(addr, ev_tx.clone(), ctl_rx)) {
                let _ = ev_tx.send(NetEvent::Closed(format!("{e:#}")));
            }
        })?;
    show(ev_rx, ctl_tx, width_m, dist, seconds)
}

async fn network(
    addr: SocketAddr,
    events: SyncSender<NetEvent>,
    mut ctl: tokio::sync::mpsc::UnboundedReceiver<ClientMsg>,
) -> Result<()> {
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
    let mut reasm = proto::Reassembler::default();
    loop {
        tokio::select! {
            msg = net::recv_msg::<HostMsg>(&mut rx) => match msg? {
                HostMsg::Welcome { host_name, .. } => info!("connected to {host_name}"),
                HostMsg::Displays(d) => { let _ = events.send(NetEvent::Displays(d)); }
                HostMsg::Error(e) => bail!("host error: {e}"),
                _ => {}
            },
            d = conn.read_datagram() => {
                let d = d?;
                let Ok((hdr, payload)) = proto::decode_video(&d) else { continue };
                if let Some(frame) = reasm.push(hdr, payload) {
                    match events.try_send(NetEvent::Frame(frame)) {
                        Ok(()) => {}
                        // The display path fell behind: drop the frame; it will resync on a keyframe.
                        Err(TrySendError::Full(_)) => {}
                        Err(TrySendError::Disconnected(_)) => return Ok(()),
                    }
                }
            },
            m = ctl.recv() => match m {
                Some(m) => net::send_msg(&mut tx, &m).await?,
                None => return Ok(()),
            },
        }
    }
}

fn show(
    events: Receiver<NetEvent>,
    ctl: tokio::sync::mpsc::UnboundedSender<ClientMsg>,
    width_m: f32,
    dist: f32,
    seconds: Option<f64>,
) -> Result<()> {
    // Wait for the display list before touching SteamVR.
    let disp = loop {
        match events
            .recv_timeout(Duration::from_secs(15))
            .context("no answer from the Mac")?
        {
            NetEvent::Displays(d) if !d.is_empty() => break d[0].clone(),
            NetEvent::Closed(e) => bail!("connection failed: {e}"),
            _ => {}
        }
    };
    info!(
        "showing {:?}: {}x{} {:?}",
        disp.name, disp.width, disp.height, disp.codec
    );
    let (w, h) = (disp.width, disp.height);

    let vr = Vr::init_overlay()?;
    let gpu = Gpu::new(&vr.vulkan_instance_extensions(), |pd| {
        use ash::vk::Handle;
        vr.vulkan_device_extensions(pd.as_raw() as *mut _)
    })?;
    let overlay = vr.create_overlay("frame-mac-display.display0", &disp.name)?;
    vr.set_width(overlay, width_m)?;
    let pose = vr
        .hmd_pose()
        .map(|p| openvr::in_front_of(&p, dist))
        .unwrap_or(openvr::sys::HmdMatrix34_t {
            m: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 1.4],
                [0.0, 0.0, 1.0, -dist],
            ],
        });
    vr.set_transform(overlay, &pose)?;
    vr.show(overlay)?;

    let result = (|| -> Result<()> {
        let mut dec = Decoder::new(Codec::from_proto(disp.codec), w, h)?;
        let mut conv = Converter::new(&gpu, w, h)?;
        let start = Instant::now();
        let mut need_key = true;
        let mut last_frame: Option<u32> = None;
        let mut last_output = Instant::now();
        let mut last_key_req = Instant::now() - Duration::from_secs(1);
        let (mut shown, mut skipped, mut bytes, mut stat_t, mut worst_ms) =
            (0u32, 0u32, 0usize, Instant::now(), 0f64);
        let request_key = |last: &mut Instant| {
            if last.elapsed() > Duration::from_millis(200) {
                let _ = ctl.send(ClientMsg::RequestKeyframe { display: disp.id });
                *last = Instant::now();
            }
        };
        loop {
            if seconds.is_some_and(|s| start.elapsed().as_secs_f64() > s) || vr.poll_quit() {
                break;
            }
            let frame = match events.recv_timeout(Duration::from_millis(20)) {
                Ok(NetEvent::Frame(f)) => f,
                Ok(NetEvent::Closed(e)) => bail!("connection lost: {e}"),
                Ok(NetEvent::Displays(_)) => continue,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => bail!("network thread ended"),
            };
            let t0 = Instant::now();
            // A gap in frame numbers means a frame was lost: wait for the next keyframe.
            if last_frame.is_some_and(|l| frame.hdr.frame != l.wrapping_add(1)) {
                need_key = true;
            }
            last_frame = Some(frame.hdr.frame);
            if need_key && !frame.hdr.keyframe {
                skipped += 1;
                request_key(&mut last_key_req);
                continue;
            }
            need_key = false;
            bytes += frame.data.len();
            dec.push(&frame.data, frame.hdr.frame as u64)?;
            // The iris decoder returns each frame right away (no reordering).
            match dec.poll_frame(Duration::from_millis(30))? {
                Some(out) => {
                    let (fmt, _) = dec.capture_format().unwrap();
                    let (stride, uv_off) = codec::nv12_layout(&fmt);
                    let layout = Nv12Layout {
                        coded_width: fmt.width,
                        coded_height: fmt.height,
                        stride: stride as u32,
                        uv_offset: uv_off as u32,
                    };
                    let ti = conv.convert(&gpu, out.generation, out.index, &layout, || {
                        dec.export_dmabuf(out.index)
                    })?;
                    let mut tex = conv.texture_data(&gpu, ti);
                    vr.set_texture_vulkan(overlay, &mut tex)?;
                    dec.release(&out)?;
                    shown += 1;
                    last_output = Instant::now();
                    worst_ms = worst_ms.max(t0.elapsed().as_secs_f64() * 1e3);
                }
                None if last_output.elapsed() > Duration::from_millis(300) => {
                    warn!("decoder made no progress for 300 ms; asking for a keyframe");
                    need_key = true;
                    request_key(&mut last_key_req);
                }
                None => {}
            }
            if stat_t.elapsed() >= Duration::from_secs(5) {
                let secs = stat_t.elapsed().as_secs_f64();
                info!(
                    "client: {:.1} fps shown, {:.1} Mbit/s, {skipped} frames skipped, worst receive→overlay {worst_ms:.1} ms",
                    shown as f64 / secs,
                    bytes as f64 * 8.0 / secs / 1e6
                );
                (shown, skipped, bytes, stat_t, worst_ms) = (0, 0, 0, Instant::now(), 0.0);
            }
        }
        conv.destroy(&gpu);
        Ok(())
    })();
    vr.destroy_overlay(overlay);
    drop(vr);
    drop(gpu);
    result
}

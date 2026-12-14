//! The host: waits for the Frame, then streams the Mac's main display to it.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use proto::{ClientMsg, DisplayInfo, DisplayKind, HostMsg};
use tracing::{info, warn};

use crate::capture::{self, Capture};
use crate::encode::{EncodedFrame, Encoder};

fn opt<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

pub struct Settings {
    pub port: u16,
    pub fps: u32,
    pub bitrate: u32,
    pub max_width: u32,
}

pub fn run(args: Vec<String>) -> Result<()> {
    if args.first().map(String::as_str) == Some("--help") {
        eprintln!(
            "frame-display-mac {}\n\nUsage: frame-display-mac [--port N] [--fps N] [--mbps N] [--max-width PX]\n  Waits for the Steam Frame and streams the Mac's main display to it.",
            env!("CARGO_PKG_VERSION")
        );
        return Ok(());
    }
    let s = Settings {
        port: opt(&args, "--port")
            .map(str::parse)
            .transpose()?
            .unwrap_or(proto::DEFAULT_PORT),
        fps: opt(&args, "--fps")
            .map(str::parse)
            .transpose()?
            .unwrap_or(60),
        bitrate: opt(&args, "--mbps")
            .map(str::parse::<u32>)
            .transpose()?
            .unwrap_or(40)
            * 1_000_000,
        max_width: opt(&args, "--max-width")
            .map(str::parse)
            .transpose()?
            .unwrap_or(3840),
    };
    // Check Screen Recording permission up front, with a clear message.
    let content = capture::shareable_content()?;
    let main_id = objc2_core_graphics::CGMainDisplayID();
    capture::find_display(&content, main_id)?;
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(serve(s))
}

async fn serve(s: Settings) -> Result<()> {
    let ep = net::server(SocketAddr::from(([0, 0, 0, 0], s.port)))?;
    info!(
        "listening on UDP port {} (QUIC); waiting for the Frame",
        s.port
    );
    while let Some(incoming) = ep.accept().await {
        let conn = match incoming.await {
            Ok(c) => c,
            Err(e) => {
                warn!("handshake failed: {e}");
                continue;
            }
        };
        info!("Frame connected from {}", conn.remote_address());
        if let Err(e) = session(&s, conn).await {
            warn!("session ended: {e:#}");
        } else {
            info!("session ended");
        }
    }
    Ok(())
}

async fn session(s: &Settings, conn: quinn::Connection) -> Result<()> {
    let (mut tx, mut rx) = conn.accept_bi().await.context("control stream")?;
    let hello: ClientMsg = net::recv_msg(&mut rx).await?;
    info!("client: {hello:?}");
    let host_name = std::process::Command::new("scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "Mac".into());
    net::send_msg(
        &mut tx,
        &HostMsg::Welcome {
            version: proto::PROTOCOL_VERSION,
            host_name,
        },
    )
    .await?;

    // Main display, scaled down to max_width if needed (even dimensions for 4:2:0).
    let main_id = objc2_core_graphics::CGMainDisplayID();
    let (pw, ph) = capture::display_pixels(main_id)?;
    let scale = (s.max_width as f64 / pw as f64).min(1.0);
    let (w, h) = (
        ((pw as f64 * scale) as u32) & !1,
        ((ph as f64 * scale) as u32) & !1,
    );
    let info = DisplayInfo {
        id: 0,
        name: "Main display".into(),
        kind: DisplayKind::Mirror,
        width: w,
        height: h,
        scale: 2.0,
        refresh_hz: s.fps,
        codec: proto::Codec::Hevc,
    };
    net::send_msg(&mut tx, &HostMsg::Displays(vec![info])).await?;

    let (frames_tx, mut frames_rx) = tokio::sync::mpsc::unbounded_channel::<EncodedFrame>();
    let encoder = Arc::new(Encoder::new(w, h, s.fps, s.bitrate, frames_tx)?);
    let content = capture::shareable_content()?;
    let display = capture::find_display(&content, main_id)?;
    let _capture = Capture::start(&display, w, h, s.fps, encoder.clone())?;

    let payload = net::video_payload(&conn);
    let sender = {
        let conn = conn.clone();
        tokio::spawn(async move {
            let (mut n, mut bytes, mut t) = (0u32, 0usize, Instant::now());
            let mut frame_no = 0u32;
            while let Some(f) = frames_rx.recv().await {
                frame_no = frame_no.wrapping_add(1);
                bytes += f.data.len();
                n += 1;
                for d in proto::chunk_frame(0, frame_no, f.keyframe, f.capture_us, &f.data, payload)
                {
                    if conn.send_datagram(d.into()).is_err() {
                        return;
                    }
                }
                if t.elapsed() >= Duration::from_secs(5) {
                    let secs = t.elapsed().as_secs_f64();
                    info!(
                        "stream: {:.1} fps, {:.1} Mbit/s",
                        n as f64 / secs,
                        bytes as f64 * 8.0 / secs / 1e6
                    );
                    (n, bytes, t) = (0, 0, Instant::now());
                }
            }
        })
    };

    loop {
        tokio::select! {
            msg = net::recv_msg::<ClientMsg>(&mut rx) => match msg? {
                ClientMsg::RequestKeyframe { .. } => encoder.request_keyframe(),
                ClientMsg::Ping { t_us } => net::send_msg(&mut tx, &HostMsg::Pong { t_us }).await?,
                ClientMsg::Quality { bitrate_kbps, .. } => encoder.set_bitrate(bitrate_kbps * 1000),
                other => info!("client: {other:?} (not handled yet)"),
            },
            e = conn.closed() => {
                sender.abort();
                return Err(e.into());
            }
        }
    }
}

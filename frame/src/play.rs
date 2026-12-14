//! `frame-display play CLIP`: the whole Frame-side display path without a Mac.
//! Clip → iris decoder → DMABUF → Vulkan NV12→RGBA → SteamVR overlay, looped.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use tracing::{info, warn};

use crate::codec::{self, Codec, Decoder};
use crate::gpu::{Converter, Gpu, Nv12Layout};
use crate::openvr::{self, Vr};

fn opt<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

fn load_clip(path: &str) -> Result<Vec<Vec<u8>>> {
    let bytes = std::fs::read(path).with_context(|| format!("read {path}"))?;
    let mut aus = Vec::new();
    let mut rest = &bytes[..];
    while rest.len() >= 4 {
        let n = u32::from_le_bytes(rest[..4].try_into().unwrap()) as usize;
        if rest.len() < 4 + n {
            bail!("truncated clip");
        }
        aus.push(rest[4..4 + n].to_vec());
        rest = &rest[4 + n..];
    }
    if aus.is_empty() {
        bail!("empty clip (make one with `frame-display selftest --out CLIP`)");
    }
    Ok(aus)
}

pub fn run(args: &[String]) -> Result<()> {
    let clip = args
        .first()
        .filter(|a| !a.starts_with("--"))
        .context("usage: play CLIP")?;
    let (w, h) = opt(args, "--size")
        .map(|s| {
            let (a, b) = s.split_once('x').context("--size WxH")?;
            Ok::<_, anyhow::Error>((a.parse()?, b.parse()?))
        })
        .transpose()?
        .unwrap_or((1920u32, 1080u32));
    let fps: u32 = opt(args, "--fps")
        .map(str::parse)
        .transpose()?
        .unwrap_or(60);
    let seconds: f64 = opt(args, "--seconds")
        .map(str::parse)
        .transpose()?
        .unwrap_or(30.0);
    let width_m: f32 = opt(args, "--width-m")
        .map(str::parse)
        .transpose()?
        .unwrap_or(1.6);
    let dist: f32 = opt(args, "--dist")
        .map(str::parse)
        .transpose()?
        .unwrap_or(1.5);
    let aus = load_clip(clip)?;
    info!(
        "play: {} frames from {clip}, {w}x{h} @ {fps} fps for {seconds} s",
        aus.len()
    );

    let vr = Vr::init_overlay()?;
    let gpu = Gpu::new(&vr.vulkan_instance_extensions(), |pd| {
        use ash::vk::Handle;
        vr.vulkan_device_extensions(pd.as_raw() as *mut _)
    })?;
    let overlay = vr.create_overlay("frame-mac-display.play", "Frame Mac Display (test)")?;
    vr.set_width(overlay, width_m)?;
    let pose = vr.hmd_pose().map(|p| openvr::in_front_of(&p, dist));
    match pose {
        Some(m) => vr.set_transform(overlay, &m)?,
        None => {
            warn!("no headset pose; placing the overlay at a fixed spot");
            let m = openvr::sys::HmdMatrix34_t {
                m: [
                    [1.0, 0.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0, 1.5],
                    [0.0, 0.0, 1.0, -dist],
                ],
            };
            vr.set_transform(overlay, &m)?;
        }
    }
    vr.show(overlay)?;

    let result = (|| -> Result<()> {
        let mut dec = Decoder::new(Codec::Hevc, w, h)?;
        let mut conv = Converter::new(&gpu, w, h)?;
        let frame_time = Duration::from_secs_f64(1.0 / fps as f64);
        let start = Instant::now();
        let mut next = start;
        let (mut shown, mut stat_t, mut stat_n, mut worst_ms) = (0u64, Instant::now(), 0u32, 0f64);
        let mut i = 0usize;
        while start.elapsed().as_secs_f64() < seconds {
            if vr.poll_quit() {
                info!("SteamVR asked us to quit");
                break;
            }
            let t0 = Instant::now();
            dec.push(&aus[i % aus.len()], i as u64)?;
            i += 1;
            if let Some(frame) = dec.poll_frame(Duration::from_millis(100))? {
                let (fmt, _) = dec.capture_format().unwrap();
                let (stride, uv_off) = codec::nv12_layout(&fmt);
                let layout = Nv12Layout {
                    coded_width: fmt.width,
                    coded_height: fmt.height,
                    stride: stride as u32,
                    uv_offset: uv_off as u32,
                };
                let ti = conv.convert(&gpu, frame.generation, frame.index, &layout, || {
                    dec.export_dmabuf(frame.index)
                })?;
                let mut tex = conv.texture_data(&gpu, ti);
                vr.set_texture_vulkan(overlay, &mut tex)?;
                dec.release(&frame)?;
                shown += 1;
                stat_n += 1;
                worst_ms = worst_ms.max(t0.elapsed().as_secs_f64() * 1e3);
            }
            if stat_t.elapsed() >= Duration::from_secs(5) {
                info!(
                    "play: {:.1} fps shown, worst decode→overlay {worst_ms:.2} ms",
                    stat_n as f64 / stat_t.elapsed().as_secs_f64()
                );
                stat_t = Instant::now();
                stat_n = 0;
                worst_ms = 0.0;
            }
            next += frame_time;
            let now = Instant::now();
            if next > now {
                std::thread::sleep(next - now);
            } else {
                next = now;
            }
        }
        info!("play: done, {shown} frames shown");
        conv.destroy(&gpu);
        Ok(())
    })();
    vr.destroy_overlay(overlay);
    // SteamVR keeps resources on our VkDevice: disconnect from it before destroying the device.
    drop(vr);
    drop(gpu);
    result
}

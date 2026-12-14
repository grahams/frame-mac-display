//! frame-display: the Steam Frame side of Frame Mac Display.

#[cfg(target_os = "linux")]
mod codec;
#[cfg(target_os = "linux")]
mod v4l2;

use anyhow::Result;

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        #[cfg(target_os = "linux")]
        Some("selftest") => selftest::run(&args[1..]),
        _ => {
            eprintln!(
                "frame-display {}\n\nUsage:\n  frame-display selftest [--size WxH] [--frames N] [--out FILE]\n      Encode a test pattern on the hardware encoder, decode it on the hardware\n      decoder and check the pixels (no VR needed).",
                env!("CARGO_PKG_VERSION")
            );
            Ok(())
        }
    }
}

#[cfg(target_os = "linux")]
mod selftest {
    use std::io::Write;
    use std::time::{Duration, Instant};

    use anyhow::{Context, Result, bail};
    use tracing::info;

    use crate::codec::{self, Codec, Decoder, Encoder, EncoderConfig};

    const BLOCK: (usize, usize, usize) = (64, 64, 128); // x, y, size of the luma test block
    const CBLOCK: (usize, usize, usize) = (320, 64, 128); // chroma test block
    const U: u8 = 60;
    const V: u8 = 200;

    fn luma_for(i: u64) -> u8 {
        16 + ((i * 37) % 200) as u8
    }

    fn opt<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .map(String::as_str)
    }

    pub fn run(args: &[String]) -> Result<()> {
        let (w, h) = opt(args, "--size")
            .map(|s| {
                let (a, b) = s.split_once('x').context("--size WxH")?;
                Ok::<_, anyhow::Error>((a.parse()?, b.parse()?))
            })
            .transpose()?
            .unwrap_or((1920u32, 1080u32));
        let frames: u64 = opt(args, "--frames")
            .map(str::parse)
            .transpose()?
            .unwrap_or(120);
        let mut out = opt(args, "--out").map(std::fs::File::create).transpose()?;

        let mut enc = Encoder::new(&EncoderConfig {
            codec: Codec::Hevc,
            width: w,
            height: h,
            fps: 90,
            bitrate: 30_000_000,
        })?;
        let mut dec = Decoder::new(Codec::Hevc, w, h)?;

        let (mut enc_ms, mut dec_ms, mut bytes, mut checked, mut bad) =
            (Vec::new(), Vec::new(), 0usize, 0u64, 0u64);
        for i in 0..frames {
            let t0 = Instant::now();
            enc.encode(i, |y, uv, stride| {
                for row in 0..h as usize {
                    let line = &mut y[row * stride..row * stride + w as usize];
                    for (x, p) in line.iter_mut().enumerate() {
                        *p = 16 + ((x + row + i as usize * 8) % 220) as u8;
                    }
                }
                let (bx, by, bs) = BLOCK;
                for row in by..by + bs {
                    y[row * stride + bx..row * stride + bx + bs].fill(luma_for(i));
                }
                for row in 0..(h as usize / 2) {
                    let line = &mut uv[row * stride..row * stride + w as usize];
                    for px in line.chunks_mut(2) {
                        px[0] = 128;
                        px[1] = 128;
                    }
                }
                let (cx, cy, cs) = CBLOCK;
                for row in cy / 2..(cy + cs) / 2 {
                    for x in (cx / 2)..((cx + cs) / 2) {
                        uv[row * stride + x * 2] = U;
                        uv[row * stride + x * 2 + 1] = V;
                    }
                }
            })?;
            let pkt = enc
                .poll_packet(Duration::from_millis(500))?
                .with_context(|| format!("encoder produced nothing for frame {i}"))?;
            enc_ms.push(t0.elapsed().as_secs_f64() * 1e3);
            bytes += pkt.data.len();
            if let Some(f) = out.as_mut() {
                f.write_all(&pkt.data)?;
            }
            if i == 0 && !pkt.keyframe {
                tracing::warn!("first packet not flagged as keyframe");
            }

            let t1 = Instant::now();
            dec.push(&pkt.data, pkt.timestamp_us)?;
            let Some(frame) = dec.poll_frame(Duration::from_millis(300))? else {
                info!("frame {i}: decoder has no output yet");
                continue;
            };
            dec_ms.push(t1.elapsed().as_secs_f64() * 1e3);
            let (fmt, _) = dec.capture_format().unwrap();
            let (stride, uv_off) = codec::nv12_layout(&fmt);
            let data = dec.capture_plane(frame.index);
            let fi = frame.timestamp_us;
            let (bx, by, bs) = BLOCK;
            let luma = avg(data, stride, 0, bx + 16, by + 16, bs - 32, bs - 32, 1);
            let (cx, cy, cs) = CBLOCK;
            let u = avg(
                data,
                stride,
                uv_off,
                cx + 16,
                (cy + 16) / 2,
                (cs - 32) / 2,
                (cs - 32) / 2,
                2,
            );
            let v = avg(
                data,
                stride,
                uv_off + 1,
                cx + 16,
                (cy + 16) / 2,
                (cs - 32) / 2,
                (cs - 32) / 2,
                2,
            );
            let want = luma_for(fi) as f64;
            checked += 1;
            if (luma - want).abs() > 8.0 || (u - U as f64).abs() > 8.0 || (v - V as f64).abs() > 8.0
            {
                bad += 1;
                if bad <= 5 {
                    info!(
                        "frame {fi}: MISMATCH luma {luma:.1} (want {want}) u {u:.1} (want {U}) v {v:.1} (want {V})"
                    );
                }
            }
            dec.release(&frame)?;
        }

        let stat = |v: &[f64]| {
            let mut s = v.to_vec();
            s.sort_by(f64::total_cmp);
            if s.is_empty() {
                (0.0, 0.0)
            } else {
                (s[s.len() / 2], s[s.len() * 95 / 100])
            }
        };
        let (em, e95) = stat(&enc_ms);
        let (dm, d95) = stat(&dec_ms);
        println!("selftest {w}x{h} HEVC, {frames} frames");
        println!(
            "  encode: median {em:.2} ms, p95 {e95:.2} ms; avg {:.1} KiB/frame",
            bytes as f64 / frames as f64 / 1024.0
        );
        println!(
            "  decode: median {dm:.2} ms, p95 {d95:.2} ms ({} frames out)",
            dec_ms.len()
        );
        println!("  pixels: {checked} frames checked, {bad} mismatched");
        if checked == 0 || bad > 0 {
            bail!("selftest FAILED");
        }
        println!("selftest OK");
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn avg(
        d: &[u8],
        stride: usize,
        off: usize,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        step: usize,
    ) -> f64 {
        let mut sum = 0u64;
        let mut n = 0u64;
        for row in y..y + h {
            for col in 0..w {
                let px = if step == 2 {
                    (x / 2 + col) * 2
                } else {
                    x + col
                };
                sum += d[off + row * stride + px] as u64;
                n += 1;
            }
        }
        sum as f64 / n as f64
    }
}

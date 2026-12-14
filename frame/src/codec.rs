//! Hardware video encode/decode on the Frame's iris codec (V4L2 stateful API).
//!
//! The decoder is what the client uses to show Mac displays. The encoder exists so the Frame
//! can test itself without a Mac: `frame-display selftest` and `frame-display fake-host`.

// Parts of this API are used by milestones still in progress.
#![allow(dead_code)]

use std::os::fd::OwnedFd;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use tracing::{debug, info, warn};

use crate::v4l2::{self, CAPTURE, Device, MappedBuf, OUTPUT, PixFormat};

pub const DECODER_PATH: &str = "/dev/video-dec0";
pub const ENCODER_PATH: &str = "/dev/video-enc0";
const BITSTREAM_BUF_SIZE: u32 = 4 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
    Av1,
}

impl Codec {
    pub fn fourcc(self) -> u32 {
        match self {
            Codec::H264 => v4l2::FMT_H264,
            Codec::Hevc => v4l2::FMT_HEVC,
            Codec::Av1 => v4l2::FMT_AV1,
        }
    }
    pub fn from_proto(c: proto::Codec) -> Self {
        match c {
            proto::Codec::H264 => Codec::H264,
            proto::Codec::Hevc => Codec::Hevc,
            proto::Codec::Av1 => Codec::Av1,
        }
    }
}

/// NV12 layout inside a single-plane buffer: (luma stride, byte offset of the UV plane).
/// The iris driver pads luma rows to 32 lines; the selftest verifies this against real output.
pub fn nv12_layout(fmt: &PixFormat) -> (usize, usize) {
    let stride = fmt.bytesperline[0] as usize;
    let y_lines = (fmt.height as usize).div_ceil(32) * 32;
    (stride, stride * y_lines)
}

fn align(v: u32, a: u32) -> u32 {
    v.div_ceil(a) * a
}

// ------------------------------------------------------------------------------------------
// Decoder

pub struct DecodedFrame {
    pub index: u32,
    pub timestamp_us: u64,
    /// Bumped whenever the capture buffers are reallocated (new resolution).
    pub generation: u32,
}

struct CaptureSet {
    fmt: PixFormat,
    /// Visible size (the coded size can be padded, e.g. 1080 → 1088).
    visible: (u32, u32),
    bufs: Vec<MappedBuf>,
}

pub struct Decoder {
    dev: Device,
    out_bufs: Vec<MappedBuf>,
    out_free: Vec<u32>,
    cap: Option<CaptureSet>,
    generation: u32,
}

impl Decoder {
    pub fn new(codec: Codec, width_hint: u32, height_hint: u32) -> Result<Self> {
        let dev = Device::open(DECODER_PATH)?;
        dev.s_fmt(
            OUTPUT,
            width_hint,
            height_hint,
            codec.fourcc(),
            BITSTREAM_BUF_SIZE,
        )?;
        dev.subscribe(v4l2::EVENT_SOURCE_CHANGE)?;
        dev.subscribe(v4l2::EVENT_EOS).ok();
        // Output each frame as soon as it is decoded (no reordering delay): the same setting
        // Valve's own Steam Link client (vrlink) uses on this decoder.
        if let Err(e) = dev
            .s_ctrl(v4l2::CID_DEC_DISPLAY_DELAY_ENABLE, 1)
            .and_then(|_| dev.s_ctrl(v4l2::CID_DEC_DISPLAY_DELAY, 0))
        {
            debug!(
                "decoder: zero display delay control not supported ({e}); iris outputs frames immediately anyway"
            );
        }
        let out_bufs = dev.alloc_mmap(OUTPUT, 6)?;
        let out_free = (0..out_bufs.len() as u32).collect();
        dev.streamon(OUTPUT)?;
        info!(
            "decoder: {} on {}",
            v4l2::fourcc_str(codec.fourcc()),
            dev.path
        );
        Ok(Decoder {
            dev,
            out_bufs,
            out_free,
            cap: None,
            generation: 0,
        })
    }

    pub fn capture_format(&self) -> Option<(PixFormat, (u32, u32))> {
        self.cap.as_ref().map(|c| (c.fmt, c.visible))
    }

    /// CPU view of a decoded buffer (selftest and debugging only; the client uses DMABUF).
    pub fn capture_plane(&self, index: u32) -> &[u8] {
        self.cap.as_ref().expect("capture not set up").bufs[index as usize].plane(0)
    }

    pub fn export_dmabuf(&self, index: u32) -> Result<OwnedFd> {
        self.dev.expbuf(CAPTURE, index, 0)
    }

    fn reclaim_output(&mut self) -> Result<()> {
        while let Some(d) = self.dev.dqbuf(OUTPUT)? {
            self.out_free.push(d.index);
        }
        Ok(())
    }

    /// Queue one access unit (a whole encoded frame).
    pub fn push(&mut self, au: &[u8], timestamp_us: u64) -> Result<()> {
        if au.len() > BITSTREAM_BUF_SIZE as usize {
            bail!("access unit too large: {} bytes", au.len());
        }
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            self.reclaim_output()?;
            self.handle_events()?;
            if !self.out_free.is_empty() {
                break;
            }
            if Instant::now() > deadline {
                bail!("decoder stuck: no free bitstream buffer");
            }
            self.dev.poll(5)?;
        }
        let idx = self.out_free.pop().unwrap();
        let buf = &mut self.out_bufs[idx as usize];
        buf.plane_mut(0)[..au.len()].copy_from_slice(au);
        self.dev
            .qbuf(OUTPUT, idx, &[au.len() as u32], timestamp_us, 0)
    }

    fn handle_events(&mut self) -> Result<()> {
        while let Some(ev) = self.dev.dqevent() {
            if ev == v4l2::EVENT_SOURCE_CHANGE {
                self.setup_capture()?;
            }
        }
        Ok(())
    }

    fn setup_capture(&mut self) -> Result<()> {
        if self.cap.take().is_some() {
            self.dev.streamoff(CAPTURE)?;
            self.dev.alloc_mmap(CAPTURE, 0)?;
        }
        let mut fmt = self.dev.g_fmt(CAPTURE)?;
        if fmt.fourcc != v4l2::FMT_NV12 {
            fmt = self
                .dev
                .s_fmt(CAPTURE, fmt.width, fmt.height, v4l2::FMT_NV12, 0)?;
        }
        let visible = (fmt.width, fmt.height);
        let bufs = self.dev.alloc_mmap(CAPTURE, 8)?;
        for i in 0..bufs.len() as u32 {
            self.dev.qbuf(CAPTURE, i, &[0], 0, 0)?;
        }
        self.dev.streamon(CAPTURE)?;
        self.generation += 1;
        info!(
            "decoder: capture {}x{} {} stride {} size {} planes {} ({} buffers)",
            fmt.width,
            fmt.height,
            v4l2::fourcc_str(fmt.fourcc),
            fmt.bytesperline[0],
            fmt.sizeimage[0],
            fmt.num_planes,
            bufs.len()
        );
        self.cap = Some(CaptureSet { fmt, visible, bufs });
        Ok(())
    }

    /// Next decoded frame, waiting up to `timeout`. Hand it back with `release`.
    pub fn poll_frame(&mut self, timeout: Duration) -> Result<Option<DecodedFrame>> {
        let deadline = Instant::now() + timeout;
        loop {
            self.handle_events()?;
            self.reclaim_output()?;
            if self.cap.is_some() {
                match self.dev.dqbuf(CAPTURE) {
                    Ok(Some(d)) => {
                        if d.bytesused[0] == 0 || d.flags & v4l2::BUF_FLAG_ERROR != 0 {
                            debug!("decoder: dropping empty/errored capture buffer {}", d.index);
                            self.dev.qbuf(CAPTURE, d.index, &[0], 0, 0)?;
                            continue;
                        }
                        return Ok(Some(DecodedFrame {
                            index: d.index,
                            timestamp_us: d.timestamp_us,
                            generation: self.generation,
                        }));
                    }
                    Ok(None) => {}
                    Err(e) if e.raw_os_error() == Some(libc::EPIPE) => return Ok(None),
                    Err(e) => return Err(e).context("VIDIOC_DQBUF capture"),
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            self.dev.poll((deadline - now).as_millis().max(1) as i32)?;
        }
    }

    pub fn release(&mut self, frame: &DecodedFrame) -> Result<()> {
        if frame.generation == self.generation {
            self.dev.qbuf(CAPTURE, frame.index, &[0], 0, 0)?;
        }
        Ok(())
    }
}

// ------------------------------------------------------------------------------------------
// Encoder

pub struct EncodedPacket {
    pub data: Vec<u8>,
    pub timestamp_us: u64,
    pub keyframe: bool,
}

pub struct Encoder {
    dev: Device,
    raw: PixFormat,
    out_bufs: Vec<MappedBuf>,
    out_free: Vec<u32>,
    cap_bufs: Vec<MappedBuf>,
}

pub struct EncoderConfig {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
}

impl Encoder {
    pub fn new(cfg: &EncoderConfig) -> Result<Self> {
        let dev = Device::open(ENCODER_PATH)?;
        // Encoders: set the coded (CAPTURE) format first, then the raw (OUTPUT) format.
        dev.s_fmt(
            CAPTURE,
            cfg.width,
            cfg.height,
            cfg.codec.fourcc(),
            BITSTREAM_BUF_SIZE,
        )?;
        let raw = dev.s_fmt(OUTPUT, cfg.width, cfg.height, v4l2::FMT_NV12, 0)?;
        if raw.fourcc != v4l2::FMT_NV12 {
            bail!(
                "encoder refused NV12 input (got {})",
                v4l2::fourcc_str(raw.fourcc)
            );
        }
        dev.s_framerate(OUTPUT, cfg.fps).ok();
        for (name, id, v) in [
            ("b_frames", v4l2::CID_B_FRAMES, 0),
            (
                "bitrate_mode",
                v4l2::CID_BITRATE_MODE,
                v4l2::BITRATE_MODE_CBR,
            ),
            ("bitrate", v4l2::CID_BITRATE, cfg.bitrate as i32),
            ("gop", v4l2::CID_GOP_SIZE, (cfg.fps * 60) as i32),
        ] {
            if let Err(e) = dev.s_ctrl(id, v) {
                warn!("encoder: {name}={v} rejected: {e}");
            }
        }
        let out_bufs = dev.alloc_mmap(OUTPUT, 4)?;
        let cap_bufs = dev.alloc_mmap(CAPTURE, 4)?;
        for i in 0..cap_bufs.len() as u32 {
            dev.qbuf(CAPTURE, i, &[0], 0, 0)?;
        }
        dev.streamon(OUTPUT)?;
        dev.streamon(CAPTURE)?;
        info!(
            "encoder: {}x{} {} → {} @ {} fps {} kbit/s (raw stride {} size {} planes {})",
            cfg.width,
            cfg.height,
            v4l2::fourcc_str(raw.fourcc),
            v4l2::fourcc_str(cfg.codec.fourcc()),
            cfg.fps,
            cfg.bitrate / 1000,
            raw.bytesperline[0],
            raw.sizeimage[0],
            raw.num_planes
        );
        let out_free = (0..out_bufs.len() as u32).collect();
        Ok(Encoder {
            dev,
            raw,
            out_bufs,
            out_free,
            cap_bufs,
        })
    }

    pub fn raw_format(&self) -> PixFormat {
        self.raw
    }

    pub fn force_keyframe(&self) {
        if let Err(e) = self.dev.s_ctrl(v4l2::CID_FORCE_KEY_FRAME, 1) {
            warn!("encoder: force keyframe failed: {e}");
        }
    }

    /// Fill a raw NV12 frame with `fill(y, uv, stride)` and queue it for encoding.
    pub fn encode(
        &mut self,
        timestamp_us: u64,
        fill: impl FnOnce(&mut [u8], &mut [u8], usize),
    ) -> Result<()> {
        let deadline = Instant::now() + Duration::from_millis(500);
        while self.out_free.is_empty() {
            while let Some(d) = self.dev.dqbuf(OUTPUT)? {
                self.out_free.push(d.index);
            }
            if self.out_free.is_empty() {
                if Instant::now() > deadline {
                    bail!("encoder stuck: no free raw buffer");
                }
                self.dev.poll(5)?;
            }
        }
        let idx = self.out_free.pop().unwrap();
        let (stride, uv_off) = nv12_layout(&self.raw);
        let size = self.raw.sizeimage[0];
        let plane = self.out_bufs[idx as usize].plane_mut(0);
        let (y, uv) = plane.split_at_mut(uv_off);
        fill(y, uv, stride);
        self.dev.qbuf(OUTPUT, idx, &[size], timestamp_us, 0)
    }

    /// Next encoded packet, waiting up to `timeout`.
    pub fn poll_packet(&mut self, timeout: Duration) -> Result<Option<EncodedPacket>> {
        let deadline = Instant::now() + timeout;
        loop {
            while let Some(d) = self.dev.dqbuf(OUTPUT)? {
                self.out_free.push(d.index);
            }
            if let Some(d) = self.dev.dqbuf(CAPTURE)? {
                let n = d.bytesused[0] as usize;
                let data = self.cap_bufs[d.index as usize].plane(0)[..n].to_vec();
                self.dev.qbuf(CAPTURE, d.index, &[0], 0, 0)?;
                if n == 0 {
                    continue;
                }
                return Ok(Some(EncodedPacket {
                    data,
                    timestamp_us: d.timestamp_us,
                    keyframe: d.flags & v4l2::BUF_FLAG_KEYFRAME != 0,
                }));
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            self.dev.poll((deadline - now).as_millis().max(1) as i32)?;
        }
    }
}

/// Coded height the hardware pads to (used for test patterns).
pub fn padded(h: u32) -> u32 {
    align(h, 16)
}

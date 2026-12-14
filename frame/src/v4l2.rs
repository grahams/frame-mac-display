//! Minimal V4L2 memory-to-memory helpers for the Frame's Qualcomm iris codec
//! (`/dev/video-dec0`, `/dev/video-enc0`). Multi-planar API, MMAP buffers, DMABUF export.
//!
//! We use the kernel structs from `v4l2r::bindings` and issue the ioctls directly: the codec
//! flow is small and this keeps every step explicit.

// Parts of this API are used by milestones still in progress.
#![allow(dead_code)]

use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

use anyhow::{Context, Result, bail};
use v4l2r::bindings as b;

pub const OUTPUT: u32 = b::v4l2_buf_type_V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
pub const CAPTURE: u32 = b::v4l2_buf_type_V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
const MEMORY_MMAP: u32 = b::v4l2_memory_V4L2_MEMORY_MMAP;
pub const MAX_PLANES: usize = 4;

pub const fn fourcc(s: &[u8; 4]) -> u32 {
    (s[0] as u32) | (s[1] as u32) << 8 | (s[2] as u32) << 16 | (s[3] as u32) << 24
}
pub const FMT_HEVC: u32 = fourcc(b"HEVC");
pub const FMT_H264: u32 = fourcc(b"H264");
pub const FMT_AV1: u32 = fourcc(b"AV01");
pub const FMT_NV12: u32 = fourcc(b"NV12");

// ---- ioctl request codes (asm-generic encoding, as used on aarch64) ----
const fn ioc(dir: u32, nr: u32, size: usize) -> libc::c_ulong {
    ((dir << 30) | ((size as u32) << 16) | ((b'V' as u32) << 8) | nr) as libc::c_ulong
}
const W: u32 = 1;
const R: u32 = 2;
const WR: u32 = 3;
use std::mem::size_of as sz;
const VIDIOC_QUERYCAP: libc::c_ulong = ioc(R, 0, sz::<b::v4l2_capability>());
const VIDIOC_G_FMT: libc::c_ulong = ioc(WR, 4, sz::<b::v4l2_format>());
const VIDIOC_S_FMT: libc::c_ulong = ioc(WR, 5, sz::<b::v4l2_format>());
const VIDIOC_REQBUFS: libc::c_ulong = ioc(WR, 8, sz::<b::v4l2_requestbuffers>());
const VIDIOC_QUERYBUF: libc::c_ulong = ioc(WR, 9, sz::<b::v4l2_buffer>());
const VIDIOC_QBUF: libc::c_ulong = ioc(WR, 15, sz::<b::v4l2_buffer>());
const VIDIOC_EXPBUF: libc::c_ulong = ioc(WR, 16, sz::<b::v4l2_exportbuffer>());
const VIDIOC_DQBUF: libc::c_ulong = ioc(WR, 17, sz::<b::v4l2_buffer>());
const VIDIOC_STREAMON: libc::c_ulong = ioc(W, 18, sz::<libc::c_int>());
const VIDIOC_STREAMOFF: libc::c_ulong = ioc(W, 19, sz::<libc::c_int>());
const VIDIOC_S_PARM: libc::c_ulong = ioc(WR, 22, sz::<b::v4l2_streamparm>());
const VIDIOC_S_CTRL: libc::c_ulong = ioc(WR, 28, sz::<b::v4l2_control>());
const VIDIOC_DQEVENT: libc::c_ulong = ioc(R, 89, sz::<b::v4l2_event>());
const VIDIOC_SUBSCRIBE_EVENT: libc::c_ulong = ioc(W, 90, sz::<b::v4l2_event_subscription>());
const VIDIOC_DECODER_CMD: libc::c_ulong = ioc(WR, 96, sz::<b::v4l2_decoder_cmd>());

pub struct Device {
    fd: OwnedFd,
    pub path: String,
}

/// Result of a non-blocking dequeue.
pub struct Dequeued {
    pub index: u32,
    pub flags: u32,
    pub bytesused: [u32; MAX_PLANES],
    pub timestamp_us: u64,
    pub sequence: u32,
}

/// Formats as negotiated with the driver (multi-planar).
#[derive(Clone, Copy, Debug)]
pub struct PixFormat {
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub num_planes: u32,
    pub bytesperline: [u32; MAX_PLANES],
    pub sizeimage: [u32; MAX_PLANES],
}

/// One MMAP'ed buffer (all of its planes).
pub struct MappedBuf {
    pub planes: Vec<(*mut u8, usize)>,
}
unsafe impl Send for MappedBuf {}

impl MappedBuf {
    pub fn plane(&self, i: usize) -> &[u8] {
        let (p, l) = self.planes[i];
        unsafe { std::slice::from_raw_parts(p, l) }
    }
    pub fn plane_mut(&mut self, i: usize) -> &mut [u8] {
        let (p, l) = self.planes[i];
        unsafe { std::slice::from_raw_parts_mut(p, l) }
    }
}
impl Drop for MappedBuf {
    fn drop(&mut self) {
        for &(p, l) in &self.planes {
            unsafe { libc::munmap(p as *mut _, l) };
        }
    }
}

fn zeroed<T>() -> T {
    unsafe { std::mem::zeroed() }
}

impl Device {
    pub fn open(path: &str) -> Result<Self> {
        let c = CString::new(path)?;
        let fd = unsafe {
            libc::open(
                c.as_ptr(),
                libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error()).with_context(|| format!("open {path}"));
        }
        let dev = Device {
            fd: unsafe { OwnedFd::from_raw_fd(fd) },
            path: path.into(),
        };
        let mut cap: b::v4l2_capability = zeroed();
        dev.ioctl(VIDIOC_QUERYCAP, &mut cap)
            .context("VIDIOC_QUERYCAP")?;
        let caps = if cap.capabilities & b::V4L2_CAP_DEVICE_CAPS != 0 {
            cap.device_caps
        } else {
            cap.capabilities
        };
        if caps & b::V4L2_CAP_VIDEO_M2M_MPLANE == 0 {
            bail!("{path} is not a multi-planar mem2mem device (caps {caps:#x})");
        }
        Ok(dev)
    }

    pub fn raw(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    fn ioctl<T>(&self, req: libc::c_ulong, arg: &mut T) -> std::io::Result<()> {
        loop {
            let r = unsafe { libc::ioctl(self.raw(), req, arg as *mut T) };
            if r == 0 {
                return Ok(());
            }
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::EINTR) {
                return Err(e);
            }
        }
    }

    pub fn s_fmt(
        &self,
        queue: u32,
        width: u32,
        height: u32,
        fourcc: u32,
        sizeimage: u32,
    ) -> Result<PixFormat> {
        let mut f: b::v4l2_format = zeroed();
        f.type_ = queue;
        unsafe {
            let p = &mut f.fmt.pix_mp;
            p.width = width;
            p.height = height;
            p.pixelformat = fourcc;
            p.field = b::v4l2_field_V4L2_FIELD_NONE;
            p.num_planes = 1;
            p.plane_fmt[0].sizeimage = sizeimage;
        }
        self.ioctl(VIDIOC_S_FMT, &mut f)
            .with_context(|| format!("VIDIOC_S_FMT {}", fourcc_str(fourcc)))?;
        Ok(Self::to_pix(&f))
    }

    pub fn g_fmt(&self, queue: u32) -> Result<PixFormat> {
        let mut f: b::v4l2_format = zeroed();
        f.type_ = queue;
        self.ioctl(VIDIOC_G_FMT, &mut f).context("VIDIOC_G_FMT")?;
        Ok(Self::to_pix(&f))
    }

    fn to_pix(f: &b::v4l2_format) -> PixFormat {
        let p = unsafe { &f.fmt.pix_mp };
        let mut out = PixFormat {
            width: p.width,
            height: p.height,
            fourcc: p.pixelformat,
            num_planes: p.num_planes as u32,
            bytesperline: [0; MAX_PLANES],
            sizeimage: [0; MAX_PLANES],
        };
        for i in 0..(p.num_planes as usize).min(MAX_PLANES) {
            out.bytesperline[i] = p.plane_fmt[i].bytesperline;
            out.sizeimage[i] = p.plane_fmt[i].sizeimage;
        }
        out
    }

    /// Frame interval for an encoder's OUTPUT queue.
    pub fn s_framerate(&self, queue: u32, fps: u32) -> Result<()> {
        let mut p: b::v4l2_streamparm = zeroed();
        p.type_ = queue;
        p.parm.output.timeperframe.numerator = 1;
        p.parm.output.timeperframe.denominator = fps;
        self.ioctl(VIDIOC_S_PARM, &mut p).context("VIDIOC_S_PARM")?;
        Ok(())
    }

    pub fn s_ctrl(&self, id: u32, value: i32) -> std::io::Result<()> {
        let mut c = b::v4l2_control { id, value };
        self.ioctl(VIDIOC_S_CTRL, &mut c)
    }

    /// REQBUFS + QUERYBUF + mmap. `count == 0` frees the queue's buffers.
    pub fn alloc_mmap(&self, queue: u32, count: u32) -> Result<Vec<MappedBuf>> {
        let mut rb: b::v4l2_requestbuffers = zeroed();
        rb.count = count;
        rb.type_ = queue;
        rb.memory = MEMORY_MMAP;
        self.ioctl(VIDIOC_REQBUFS, &mut rb)
            .context("VIDIOC_REQBUFS")?;
        let mut bufs = Vec::with_capacity(rb.count as usize);
        for index in 0..rb.count {
            let mut planes: [b::v4l2_plane; MAX_PLANES] = zeroed();
            let mut buf: b::v4l2_buffer = zeroed();
            buf.index = index;
            buf.type_ = queue;
            buf.memory = MEMORY_MMAP;
            buf.m.planes = planes.as_mut_ptr();
            buf.length = MAX_PLANES as u32;
            self.ioctl(VIDIOC_QUERYBUF, &mut buf)
                .context("VIDIOC_QUERYBUF")?;
            let mut mapped = MappedBuf { planes: Vec::new() };
            for pl in planes.iter().take(buf.length as usize) {
                let len = pl.length as usize;
                let off = unsafe { pl.m.mem_offset } as libc::off_t;
                let p = unsafe {
                    libc::mmap(
                        std::ptr::null_mut(),
                        len,
                        libc::PROT_READ | libc::PROT_WRITE,
                        libc::MAP_SHARED,
                        self.raw(),
                        off,
                    )
                };
                if p == libc::MAP_FAILED {
                    return Err(std::io::Error::last_os_error()).context("mmap V4L2 buffer");
                }
                mapped.planes.push((p as *mut u8, len));
            }
            bufs.push(mapped);
        }
        Ok(bufs)
    }

    /// Export one plane of a buffer as a DMABUF (for Vulkan import).
    pub fn expbuf(&self, queue: u32, index: u32, plane: u32) -> Result<OwnedFd> {
        let mut e: b::v4l2_exportbuffer = zeroed();
        e.type_ = queue;
        e.index = index;
        e.plane = plane;
        e.flags = (libc::O_CLOEXEC | libc::O_RDONLY) as u32;
        self.ioctl(VIDIOC_EXPBUF, &mut e).context("VIDIOC_EXPBUF")?;
        Ok(unsafe { OwnedFd::from_raw_fd(e.fd) })
    }

    pub fn qbuf(
        &self,
        queue: u32,
        index: u32,
        bytesused: &[u32],
        timestamp_us: u64,
        flags: u32,
    ) -> Result<()> {
        let mut planes: [b::v4l2_plane; MAX_PLANES] = zeroed();
        for (i, &n) in bytesused.iter().enumerate() {
            planes[i].bytesused = n;
        }
        let mut buf: b::v4l2_buffer = zeroed();
        buf.index = index;
        buf.type_ = queue;
        buf.memory = MEMORY_MMAP;
        buf.flags = flags;
        buf.m.planes = planes.as_mut_ptr();
        buf.length = bytesused.len().max(1) as u32;
        buf.timestamp.tv_sec = (timestamp_us / 1_000_000) as _;
        buf.timestamp.tv_usec = (timestamp_us % 1_000_000) as _;
        self.ioctl(VIDIOC_QBUF, &mut buf)
            .with_context(|| format!("VIDIOC_QBUF type {queue} index {index}"))
    }

    /// Non-blocking dequeue. `Ok(None)` when nothing is ready (EAGAIN).
    /// `Err` with EPIPE means the queue drained after a STOP command.
    pub fn dqbuf(&self, queue: u32) -> std::io::Result<Option<Dequeued>> {
        let mut planes: [b::v4l2_plane; MAX_PLANES] = zeroed();
        let mut buf: b::v4l2_buffer = zeroed();
        buf.type_ = queue;
        buf.memory = MEMORY_MMAP;
        buf.m.planes = planes.as_mut_ptr();
        buf.length = MAX_PLANES as u32;
        match self.ioctl(VIDIOC_DQBUF, &mut buf) {
            Ok(()) => {
                let mut bytesused = [0; MAX_PLANES];
                for i in 0..(buf.length as usize).min(MAX_PLANES) {
                    bytesused[i] = planes[i].bytesused;
                }
                Ok(Some(Dequeued {
                    index: buf.index,
                    flags: buf.flags,
                    bytesused,
                    timestamp_us: buf.timestamp.tv_sec as u64 * 1_000_000
                        + buf.timestamp.tv_usec as u64,
                    sequence: buf.sequence,
                }))
            }
            Err(e) if e.raw_os_error() == Some(libc::EAGAIN) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn streamon(&self, queue: u32) -> Result<()> {
        let mut t = queue as libc::c_int;
        self.ioctl(VIDIOC_STREAMON, &mut t)
            .context("VIDIOC_STREAMON")
    }

    pub fn streamoff(&self, queue: u32) -> Result<()> {
        let mut t = queue as libc::c_int;
        self.ioctl(VIDIOC_STREAMOFF, &mut t)
            .context("VIDIOC_STREAMOFF")
    }

    pub fn subscribe(&self, event: u32) -> Result<()> {
        let mut s: b::v4l2_event_subscription = zeroed();
        s.type_ = event;
        self.ioctl(VIDIOC_SUBSCRIBE_EVENT, &mut s)
            .context("VIDIOC_SUBSCRIBE_EVENT")
    }

    /// Returns the next pending event type, if any.
    pub fn dqevent(&self) -> Option<u32> {
        let mut ev: b::v4l2_event = zeroed();
        self.ioctl(VIDIOC_DQEVENT, &mut ev).ok().map(|_| ev.type_)
    }

    pub fn decoder_cmd(&self, cmd: u32) -> Result<()> {
        let mut c: b::v4l2_decoder_cmd = zeroed();
        c.cmd = cmd;
        self.ioctl(VIDIOC_DECODER_CMD, &mut c)
            .context("VIDIOC_DECODER_CMD")
    }

    /// Wait until the device is readable/writable or has an event. Returns false on timeout.
    pub fn poll(&self, timeout_ms: i32) -> Result<bool> {
        let mut p = libc::pollfd {
            fd: self.raw(),
            events: libc::POLLIN | libc::POLLOUT | libc::POLLPRI,
            revents: 0,
        };
        let r = unsafe { libc::poll(&mut p, 1, timeout_ms) };
        if r < 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::EINTR) {
                return Ok(true);
            }
            return Err(e).context("poll");
        }
        Ok(r > 0)
    }
}

pub fn fourcc_str(f: u32) -> String {
    f.to_le_bytes().iter().map(|&c| c as char).collect()
}

pub const BUF_FLAG_LAST: u32 = b::V4L2_BUF_FLAG_LAST;
pub const BUF_FLAG_KEYFRAME: u32 = b::V4L2_BUF_FLAG_KEYFRAME;
pub const BUF_FLAG_ERROR: u32 = b::V4L2_BUF_FLAG_ERROR;
pub const EVENT_SOURCE_CHANGE: u32 = b::V4L2_EVENT_SOURCE_CHANGE;
pub const EVENT_EOS: u32 = b::V4L2_EVENT_EOS;
pub const DEC_CMD_STOP: u32 = b::V4L2_DEC_CMD_STOP;
pub const CID_DEC_DISPLAY_DELAY: u32 = b::V4L2_CID_MPEG_VIDEO_DEC_DISPLAY_DELAY;
pub const CID_DEC_DISPLAY_DELAY_ENABLE: u32 = b::V4L2_CID_MPEG_VIDEO_DEC_DISPLAY_DELAY_ENABLE;
pub const CID_BITRATE: u32 = b::V4L2_CID_MPEG_VIDEO_BITRATE;
pub const CID_BITRATE_MODE: u32 = b::V4L2_CID_MPEG_VIDEO_BITRATE_MODE;
pub const CID_GOP_SIZE: u32 = b::V4L2_CID_MPEG_VIDEO_GOP_SIZE;
pub const CID_B_FRAMES: u32 = b::V4L2_CID_MPEG_VIDEO_B_FRAMES;
pub const CID_FORCE_KEY_FRAME: u32 = b::V4L2_CID_MPEG_VIDEO_FORCE_KEY_FRAME;
pub const BITRATE_MODE_CBR: i32 =
    b::v4l2_mpeg_video_bitrate_mode_V4L2_MPEG_VIDEO_BITRATE_MODE_CBR as i32;

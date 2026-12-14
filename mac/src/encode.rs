//! Low-latency HEVC encoding with VideoToolbox (the Mac's hardware media engine).
//!
//! Output is Annex B (start codes), with VPS/SPS/PPS in front of every keyframe, which is what
//! the Frame's V4L2 decoder expects.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, bail};
use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    CMFormatDescription, CMSampleBuffer, CMTime,
    CMVideoFormatDescriptionGetHEVCParameterSetAtIndex, kCMSampleAttachmentKey_NotSync,
    kCMTimeInvalid, kCMVideoCodecType_HEVC,
};
use objc2_core_video::CVImageBuffer;
use objc2_video_toolbox::{
    VTCompressionSession, VTEncodeInfoFlags, VTSessionSetProperty,
    kVTCompressionPropertyKey_AllowFrameReordering, kVTCompressionPropertyKey_AverageBitRate,
    kVTCompressionPropertyKey_ExpectedFrameRate, kVTCompressionPropertyKey_MaxKeyFrameInterval,
    kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality,
    kVTCompressionPropertyKey_ProfileLevel, kVTCompressionPropertyKey_RealTime,
    kVTEncodeFrameOptionKey_ForceKeyFrame, kVTProfileLevel_HEVC_Main_AutoLevel,
    kVTVideoEncoderSpecification_EnableLowLatencyRateControl,
};
use tokio::sync::mpsc::UnboundedSender;
use tracing::{info, warn};

pub struct EncodedFrame {
    pub display: u32,
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub capture_us: u64,
}

struct Ctx {
    display: u32,
    out: UnboundedSender<EncodedFrame>,
}

pub struct Encoder {
    session: CFRetained<VTCompressionSession>,
    ctx: *mut Ctx,
    force_key: AtomicBool,
}

unsafe impl Send for Encoder {}
unsafe impl Sync for Encoder {}

fn dict(pairs: &[(&CFString, &CFType)]) -> CFRetained<CFDictionary<CFString, CFType>> {
    let keys: Vec<&CFString> = pairs.iter().map(|p| p.0).collect();
    let vals: Vec<&CFType> = pairs.iter().map(|p| p.1).collect();
    CFDictionary::from_slices(&keys, &vals)
}

fn set(session: &VTCompressionSession, key: &CFString, value: &CFType) {
    let st = unsafe { VTSessionSetProperty(session, key, Some(value)) };
    if st != 0 {
        tracing::debug!("encoder: setting {key} not supported ({st})");
    }
}

impl Encoder {
    pub fn new(
        display: u32,
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
        out: UnboundedSender<EncodedFrame>,
    ) -> Result<Self> {
        let spec = dict(&[(
            unsafe { kVTVideoEncoderSpecification_EnableLowLatencyRateControl },
            CFBoolean::new(true).as_ref(),
        )]);
        let ctx = Box::into_raw(Box::new(Ctx { display, out }));
        let mut session: *mut VTCompressionSession = std::ptr::null_mut();
        let st = unsafe {
            VTCompressionSession::create(
                None,
                width as i32,
                height as i32,
                kCMVideoCodecType_HEVC,
                Some(spec.as_opaque()),
                None,
                None,
                Some(output_callback),
                ctx.cast(),
                NonNull::from(&mut session),
            )
        };
        if st != 0 || session.is_null() {
            drop(unsafe { Box::from_raw(ctx) });
            bail!("VTCompressionSessionCreate failed ({st})");
        }
        let session = unsafe { CFRetained::from_raw(NonNull::new_unchecked(session)) };
        unsafe {
            set(
                &session,
                kVTCompressionPropertyKey_RealTime,
                CFBoolean::new(true).as_ref(),
            );
            set(
                &session,
                kVTCompressionPropertyKey_AllowFrameReordering,
                CFBoolean::new(false).as_ref(),
            );
            set(
                &session,
                kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality,
                CFBoolean::new(true).as_ref(),
            );
            set(
                &session,
                kVTCompressionPropertyKey_ProfileLevel,
                kVTProfileLevel_HEVC_Main_AutoLevel.as_ref(),
            );
            set(
                &session,
                kVTCompressionPropertyKey_AverageBitRate,
                CFNumber::new_i32(bitrate as i32).as_ref(),
            );
            set(
                &session,
                kVTCompressionPropertyKey_ExpectedFrameRate,
                CFNumber::new_i32(fps as i32).as_ref(),
            );
            // Keyframes only on request (stream start, loss): they are large.
            set(
                &session,
                kVTCompressionPropertyKey_MaxKeyFrameInterval,
                CFNumber::new_i32((fps * 600) as i32).as_ref(),
            );
            session.prepare_to_encode_frames();
        }
        info!(
            "encoder: HEVC {width}x{height} @ {fps} fps, {} kbit/s, low-latency rate control",
            bitrate / 1000
        );
        Ok(Encoder {
            session,
            ctx,
            force_key: AtomicBool::new(true),
        })
    }

    pub fn request_keyframe(&self) {
        self.force_key.store(true, Ordering::Relaxed);
    }

    pub fn set_bitrate(&self, bitrate: u32) {
        unsafe {
            set(
                &self.session,
                kVTCompressionPropertyKey_AverageBitRate,
                CFNumber::new_i32(bitrate as i32).as_ref(),
            )
        };
    }

    /// Encode one captured frame (called on the capture queue).
    pub fn encode(&self, image: &CVImageBuffer, pts: CMTime, capture_us: u64) {
        let props = if self.force_key.swap(false, Ordering::Relaxed) {
            Some(dict(&[(
                unsafe { kVTEncodeFrameOptionKey_ForceKeyFrame },
                CFBoolean::new(true).as_ref(),
            )]))
        } else {
            None
        };
        let mut flags = VTEncodeInfoFlags::empty();
        let st = unsafe {
            self.session.encode_frame(
                image,
                pts,
                kCMTimeInvalid,
                props.as_ref().map(|d| d.as_opaque()),
                capture_us as *mut c_void,
                &mut flags,
            )
        };
        if st != 0 {
            warn!("encoder: encode_frame failed ({st})");
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            self.session.complete_frames(kCMTimeInvalid);
            self.session.invalidate();
            drop(Box::from_raw(self.ctx));
        }
    }
}

unsafe extern "C-unwind" fn output_callback(
    refcon: *mut c_void,
    frame_refcon: *mut c_void,
    status: i32,
    _flags: VTEncodeInfoFlags,
    sample: *mut CMSampleBuffer,
) {
    if status != 0 || sample.is_null() {
        warn!("encoder: frame dropped (status {status})");
        return;
    }
    let ctx = unsafe { &*(refcon as *const Ctx) };
    let sample = unsafe { &*sample };
    match unsafe { to_annex_b(sample) } {
        Ok((data, keyframe)) => {
            let _ = ctx.out.send(EncodedFrame {
                display: ctx.display,
                data,
                keyframe,
                capture_us: frame_refcon as u64,
            });
        }
        Err(e) => warn!("encoder: {e}"),
    }
}

unsafe fn is_keyframe(sample: &CMSampleBuffer) -> bool {
    let Some(arr) = (unsafe { sample.sample_attachments_array(false) }) else {
        return true;
    };
    if arr.count() == 0 {
        return true;
    }
    let d = unsafe { arr.value_at_index(0) } as *const CFDictionary;
    if d.is_null() {
        return true;
    }
    let key: &CFString = unsafe { kCMSampleAttachmentKey_NotSync };
    let not_sync = unsafe { (*d).value(key as *const CFString as *const c_void) };
    not_sync.is_null() || not_sync == (CFBoolean::new(false) as *const CFBoolean as *const c_void)
}

unsafe fn parameter_sets(fd: &CMFormatDescription, out: &mut Vec<u8>) -> Result<()> {
    let mut count = 0usize;
    let st = unsafe {
        CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
            fd,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut count,
            std::ptr::null_mut(),
        )
    };
    if st != 0 {
        bail!("no HEVC parameter sets ({st})");
    }
    for i in 0..count {
        let (mut p, mut n) = (std::ptr::null::<u8>(), 0usize);
        let st = unsafe {
            CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                fd,
                i,
                &mut p,
                &mut n,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if st != 0 || p.is_null() {
            bail!("parameter set {i} ({st})");
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(unsafe { std::slice::from_raw_parts(p, n) });
    }
    Ok(())
}

/// VideoToolbox gives length-prefixed NAL units (4-byte big-endian lengths); convert to
/// Annex B start codes, adding parameter sets to keyframes.
unsafe fn to_annex_b(sample: &CMSampleBuffer) -> Result<(Vec<u8>, bool)> {
    let keyframe = unsafe { is_keyframe(sample) };
    let Some(block) = (unsafe { sample.data_buffer() }) else {
        bail!("sample has no data")
    };
    let len = unsafe { block.data_length() };
    let mut avcc = vec![0u8; len];
    let st =
        unsafe { block.copy_data_bytes(0, len, NonNull::new(avcc.as_mut_ptr().cast()).unwrap()) };
    if st != 0 {
        bail!("copy encoded bytes ({st})");
    }
    let mut out = Vec::with_capacity(len + 256);
    if keyframe && let Some(fd) = unsafe { sample.format_description() } {
        unsafe { parameter_sets(&fd, &mut out)? };
    }
    let mut i = 0;
    while i + 4 <= avcc.len() {
        let n = u32::from_be_bytes(avcc[i..i + 4].try_into().unwrap()) as usize;
        i += 4;
        if i + n > avcc.len() {
            bail!("malformed NAL length");
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&avcc[i..i + n]);
        i += n;
    }
    Ok((out, keyframe))
}

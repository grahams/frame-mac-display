//! Virtual displays: real monitors as far as macOS is concerned (they appear in System Settings →
//! Displays, windows can move onto them), but with no hardware behind them. We capture them like
//! any display and show them in the headset.
//!
//! Uses CoreGraphics' private `CGVirtualDisplay` classes (the same ones DeskPad, BetterDisplay and
//! Apple's own Sidecar/visionOS paths use). They are looked up at runtime, so a future macOS that
//! drops them makes `create` fail cleanly instead of crashing.

use anyhow::{Context, Result, bail};
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{ClassType, msg_send};
use objc2_core_foundation::CGSize;
use objc2_foundation::{NSArray, NSString};
use tracing::info;

/// A live virtual display; dropping it removes the display from macOS.
pub struct VirtualDisplay {
    obj: Retained<AnyObject>,
    pub display_id: u32,
    /// Size in points (what macOS calls the resolution).
    pub width: u32,
    pub height: u32,
    pub hidpi: bool,
    pub name: String,
}

unsafe impl Send for VirtualDisplay {}
unsafe impl Sync for VirtualDisplay {}

fn class(name: &std::ffi::CStr) -> Result<&'static AnyClass> {
    AnyClass::get(name)
        .with_context(|| format!("{} is not available on this macOS", name.to_string_lossy()))
}

impl VirtualDisplay {
    /// Create a display of `width`×`height` points (doubled in pixels when `hidpi`).
    /// `serial` keeps the identity stable, so macOS remembers its arrangement between sessions.
    pub fn create(
        name: &str,
        width: u32,
        height: u32,
        refresh_hz: f64,
        hidpi: bool,
        serial: u32,
    ) -> Result<Self> {
        let desc_cls = class(c"CGVirtualDisplayDescriptor")?;
        let disp_cls = class(c"CGVirtualDisplay")?;
        let settings_cls = class(c"CGVirtualDisplaySettings")?;
        let mode_cls = class(c"CGVirtualDisplayMode")?;
        let scale = if hidpi { 2 } else { 1 };
        unsafe {
            let desc: Retained<AnyObject> = msg_send![msg_send![desc_cls, alloc], init];
            let main = DispatchQueue::main();
            let queue: &AnyObject = &*((main as *const DispatchQueue).cast::<AnyObject>());
            let _: () = msg_send![&desc, setQueue: queue];
            let _: () = msg_send![&desc, setName: &*NSString::from_str(name)];
            let _: () = msg_send![&desc, setMaxPixelsWide: width * scale];
            let _: () = msg_send![&desc, setMaxPixelsHigh: height * scale];
            // ~110 ppi at the point size: a comfortable desktop monitor.
            let mm = CGSize {
                width: width as f64 * 25.4 / 110.0,
                height: height as f64 * 25.4 / 110.0,
            };
            let _: () = msg_send![&desc, setSizeInMillimeters: mm];
            let _: () = msg_send![&desc, setVendorID: 0xF4A3u32];
            let _: () = msg_send![&desc, setProductID: 0x0D15u32];
            let _: () = msg_send![&desc, setSerialNum: serial];

            let obj: Option<Retained<AnyObject>> =
                msg_send![msg_send![disp_cls, alloc], initWithDescriptor: &*desc];
            let obj = obj.context("CGVirtualDisplay init failed")?;

            let settings: Retained<AnyObject> = msg_send![msg_send![settings_cls, alloc], init];
            let _: () = msg_send![&settings, setHiDPI: hidpi as u32];
            let mode: Retained<AnyObject> = msg_send![msg_send![mode_cls, alloc], initWithWidth: width, height: height, refreshRate: refresh_hz];
            let modes = NSArray::from_retained_slice(&[mode]);
            let _: () = msg_send![&settings, setModes: &*modes];
            let ok: Bool = msg_send![&obj, applySettings: &*settings];
            if !ok.as_bool() {
                bail!("CGVirtualDisplay rejected {width}x{height}@{refresh_hz}");
            }
            let display_id: u32 = msg_send![&obj, displayID];
            info!(
                "virtual display {display_id} \"{name}\": {width}x{height} pt{}",
                if hidpi { " (HiDPI)" } else { "" }
            );
            Ok(VirtualDisplay {
                obj,
                display_id,
                width,
                height,
                hidpi,
                name: name.into(),
            })
        }
    }

    pub fn pixel_size(&self) -> (u32, u32) {
        let s = if self.hidpi { 2 } else { 1 };
        (self.width * s, self.height * s)
    }
}

impl Drop for VirtualDisplay {
    fn drop(&mut self) {
        info!("removing virtual display {}", self.display_id);
        let _ = &self.obj; // released here; macOS removes the display
    }
}

#[allow(dead_code)]
fn _assert_class_type<T: ClassType>() {}

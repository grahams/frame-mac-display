//! Headset only: while the Mac's own display is shown in the headset, the Mac's physical
//! screens go dark. Other displays (external monitors, Sidecar) are disconnected as if
//! unplugged, so the mouse and windows can't wander onto them; the main display stays (it's the
//! one in the headset) but is blacked out.
//!
//! Everything is undone when this is dropped (the headset disconnects, the option is turned
//! off, Frame Display is turned off) and when the app quits from its menu. macOS restores the
//! blacked-out screen's colours by itself whenever the app exits, but a disconnected display
//! stays off (the private call ignores "for this app only"): so the displays turned off are
//! written down, and turned back on at the next start if the app crashed or was killed, or
//! from the menu ("Turn Mac Displays Back On").

use std::ffi::{c_char, c_void};

use tracing::{info, warn};

type Cfg = *mut c_void;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGGetOnlineDisplayList(max: u32, ids: *mut u32, count: *mut u32) -> i32;
    fn CGMainDisplayID() -> u32;
    fn CGBeginDisplayConfiguration(cfg: *mut Cfg) -> i32;
    fn CGCompleteDisplayConfiguration(cfg: Cfg, option: u32) -> i32;
    fn CGCancelDisplayConfiguration(cfg: Cfg) -> i32;
    fn CGConfigureDisplayMirrorOfDisplay(cfg: Cfg, display: u32, master: u32) -> i32;
    #[allow(clippy::too_many_arguments)]
    fn CGSetDisplayTransferByFormula(
        display: u32,
        r_min: f32,
        r_max: f32,
        r_gamma: f32,
        g_min: f32,
        g_max: f32,
        g_gamma: f32,
        b_min: f32,
        b_max: f32,
        b_gamma: f32,
    ) -> i32;
    fn CGDisplayRestoreColorSyncSettings();
}

unsafe extern "C" {
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

/// kCGConfigureForAppOnly: reverted when the app exits (mirroring and arrangement).
const APP_ONLY: u32 = 0;
/// kCGConfigurePermanently: turning displays back on must outlast the app.
const PERMANENT: u32 = 2;
/// kCGNullDirectDisplay: "mirror nothing" (stop mirroring).
const NO_DISPLAY: u32 = 0;

/// Turns a display on or off as if plugged in or unplugged. Private (SkyLight, reached through
/// CoreGraphics), used by display utilities; looked up at run time so a macOS without it
/// falls back to mirroring.
type EnableFn = unsafe extern "C" fn(Cfg, u32, bool) -> i32;

fn enable_fn() -> Option<EnableFn> {
    const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;
    let p = unsafe { dlsym(RTLD_DEFAULT, c"CGSConfigureDisplayEnabled".as_ptr()) };
    (!p.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, EnableFn>(p) })
}

fn online() -> Vec<u32> {
    let mut ids = [0u32; 32];
    let mut n = 0;
    if unsafe { CGGetOnlineDisplayList(32, ids.as_mut_ptr(), &mut n) } != 0 {
        return Vec::new();
    }
    ids[..n as usize].to_vec()
}

fn black(id: u32) {
    let err =
        unsafe { CGSetDisplayTransferByFormula(id, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0) };
    if err != 0 {
        warn!("couldn't black out display {id} ({err})");
    }
}

/// Apply display changes (`option`: app only or permanent); false if macOS refused them.
fn configure(option: u32, mut f: impl FnMut(Cfg)) -> bool {
    let mut cfg: Cfg = std::ptr::null_mut();
    unsafe {
        if CGBeginDisplayConfiguration(&mut cfg) != 0 {
            return false;
        }
        f(cfg);
        let err = CGCompleteDisplayConfiguration(cfg, option);
        if err != 0 {
            warn!("display configuration refused ({err})");
            CGCancelDisplayConfiguration(cfg);
            return false;
        }
    }
    true
}

pub struct HeadsetOnly {
    /// Disconnected displays.
    off: Vec<u32>,
    /// Displays that couldn't be disconnected: mirrored onto the main display instead.
    mirrored: Vec<u32>,
}

impl HeadsetOnly {
    /// Darken the Mac's own screens. `ours`: Frame Display's virtual displays (left alone).
    pub fn start(ours: &[u32]) -> HeadsetOnly {
        let main = unsafe { CGMainDisplayID() };
        let others: Vec<u32> = online()
            .into_iter()
            .filter(|d| *d != main && !ours.contains(d))
            .collect();
        let mut off = Vec::new();
        let mut mirrored = Vec::new();
        if !others.is_empty() {
            let enable = enable_fn();
            let mut tried_off = Vec::new();
            let mut tried_mirror = Vec::new();
            let ok = configure(APP_ONLY, |cfg| {
                for &d in &others {
                    match enable {
                        Some(f) if unsafe { f(cfg, d, false) } == 0 => tried_off.push(d),
                        _ => {
                            if unsafe { CGConfigureDisplayMirrorOfDisplay(cfg, d, main) } == 0 {
                                tried_mirror.push(d);
                            }
                        }
                    }
                }
            });
            if ok {
                off = tried_off;
                mirrored = tried_mirror;
                remember_off(&off);
            }
        }
        black(main);
        for &d in &mirrored {
            black(d);
        }
        info!(
            "headset only: Mac screens dark (main {main} blacked out; disconnected {off:?}; mirrored {mirrored:?})"
        );
        crate::ui::indicate_headset_only(true);
        HeadsetOnly { off, mirrored }
    }
}

/// Where the displays turned off are written down (removed once they're back on).
fn off_file() -> std::path::PathBuf {
    crate::settings::support_dir().join("displays-turned-off.json")
}

fn remember_off(ids: &[u32]) {
    if ids.is_empty() {
        let _ = std::fs::remove_file(off_file());
    } else if let Ok(j) = serde_json::to_string(ids) {
        let _ = std::fs::write(off_file(), j);
    }
}

/// Turn displays back on, for good.
fn turn_on(ids: &[u32]) -> bool {
    let Some(enable) = enable_fn() else {
        return false;
    };
    configure(PERMANENT, |cfg| {
        for &d in ids {
            unsafe { enable(cfg, d, true) };
        }
    })
}

/// Displays Frame Display turned off and hasn't turned back on (it crashed or was killed).
pub fn left_off() -> Vec<u32> {
    std::fs::read_to_string(off_file())
        .ok()
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default()
}

/// Turn back on any displays left off (at start, on quit, or from the menu).
pub fn recover() {
    let ids = left_off();
    if ids.is_empty() {
        return;
    }
    if turn_on(&ids) {
        info!("Mac displays {ids:?} turned back on");
        remember_off(&[]);
    } else {
        warn!("couldn't turn Mac displays {ids:?} back on");
    }
}

impl Drop for HeadsetOnly {
    fn drop(&mut self) {
        unsafe { CGDisplayRestoreColorSyncSettings() };
        if !self.off.is_empty() {
            if turn_on(&self.off) {
                remember_off(&[]);
            } else {
                warn!("couldn't turn Mac displays {:?} back on", self.off);
            }
        }
        if !self.mirrored.is_empty() {
            configure(APP_ONLY, |cfg| {
                for &d in &self.mirrored {
                    unsafe { CGConfigureDisplayMirrorOfDisplay(cfg, d, NO_DISPLAY) };
                }
            });
        }
        info!("headset only ended: Mac screens back");
        crate::ui::indicate_headset_only(false);
    }
}

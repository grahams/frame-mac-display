//! Thin OpenVR wrapper: loads SteamVR's `libopenvr_api.so` at runtime and uses the C function
//! tables (`FnTable:IVR...`) from the vendored 2.18.4 header (`frame/openvr`).
//!
//! Safety notes for the Frame (see project notes): never feed video through `SetOverlayRaw`
//! (it allocates a shared-memory block per call and crashed the compositor); video goes through
//! `SetOverlayTexture` with Vulkan images, once per new decoded frame.

#![allow(dead_code)]

use std::ffi::{CStr, CString, c_char};
use std::ptr;

use anyhow::{Context, Result, bail};

#[allow(
    clippy::all,
    unused_imports,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code
)]
pub mod sys {
    include!("../openvr/bindings.rs");
}
use sys::*;

const LIB_PATHS: &[&str] = &[
    "/opt/steamvr/bin/linuxarm64/libopenvr_api.so",
    "libopenvr_api.so",
];

pub type OverlayHandle = VROverlayHandle_t;

/// The space screens live in: SteamVR's raw tracking space, fixed to the room. The standing
/// space would move them whenever you recentre (hold the Steam button).
pub const ROOM: ETrackingUniverseOrigin =
    ETrackingUniverseOrigin_ETrackingUniverseOrigin_TrackingUniverseRawAndUncalibrated;

pub struct Vr {
    _lib: libloading::Library,
    shutdown: unsafe extern "C" fn(),
    pub system: &'static VR_IVRSystem_FnTable,
    pub overlay: &'static VR_IVROverlay_FnTable,
    pub compositor: &'static VR_IVRCompositor_FnTable,
    pub input: &'static VR_IVRInput_FnTable,
}

/// This app's input actions (SteamVR Input): its own bindings, which SteamVR delivers to an
/// overlay app like this one (the older controller-state calls don't).
pub struct Actions {
    /// Action sets: the thumbstick's and the trigger's, switched on separately.
    bring_set: VRActionSetHandle_t,
    menu_set: VRActionSetHandle_t,
    bring: VRActionHandle_t,
    menu: VRActionHandle_t,
    hands: [VRInputValueHandle_t; 2],
    /// What SteamVR last said about the actions (logged when it changes, to diagnose input).
    status: std::cell::RefCell<String>,
}

impl Actions {
    fn log_status(&self, s: String) {
        let mut last = self.status.borrow_mut();
        if *last != s {
            tracing::info!("controller actions: {s}");
            *last = s;
        }
    }
}

/// What each hand (left, right) is doing with this app's actions.
#[derive(Clone, Copy, Default, Debug)]
pub struct HandInput {
    /// "Bring screens to me" (thumbstick click by default) is held.
    pub bring: bool,
    /// "Menu" (trigger by default) is held.
    pub menu: bool,
}

/// The action manifest and default bindings, written next to the app's data on start.
const INPUT_FILES: [(&str, &str); 4] = [
    ("actions.json", include_str!("../assets/input/actions.json")),
    (
        "bindings_frame_controller.json",
        include_str!("../assets/input/bindings_frame_controller.json"),
    ),
    (
        "bindings_knuckles.json",
        include_str!("../assets/input/bindings_knuckles.json"),
    ),
    (
        "bindings_vive_controller.json",
        include_str!("../assets/input/bindings_vive_controller.json"),
    ),
];

macro_rules! call {
    ($table:expr, $f:ident ( $($arg:expr),* )) => {
        unsafe { ($table.$f.expect(concat!(stringify!($f), " missing")))($($arg),*) }
    };
}

fn overlay_err(e: EVROverlayError, what: &str) -> Result<()> {
    if e == 0 {
        Ok(())
    } else {
        bail!("{what}: EVROverlayError {e}")
    }
}

impl Vr {
    /// Connect to the running SteamVR as an overlay application.
    pub fn init_overlay() -> Result<Self> {
        let lib = LIB_PATHS
            .iter()
            .find_map(|p| unsafe { libloading::Library::new(p) }.ok())
            .context("could not load libopenvr_api.so (is SteamVR installed?)")?;
        unsafe {
            let init: libloading::Symbol<
                unsafe extern "C" fn(*mut EVRInitError, EVRApplicationType) -> isize,
            > = lib.get(b"VR_InitInternal\0")?;
            let shutdown: libloading::Symbol<unsafe extern "C" fn()> =
                lib.get(b"VR_ShutdownInternal\0")?;
            let get_iface: libloading::Symbol<
                unsafe extern "C" fn(*const c_char, *mut EVRInitError) -> isize,
            > = lib.get(b"VR_GetGenericInterface\0")?;
            let describe: libloading::Symbol<unsafe extern "C" fn(EVRInitError) -> *const c_char> =
                lib.get(b"VR_GetVRInitErrorAsEnglishDescription\0")?;

            let mut err: EVRInitError = 0;
            init(
                &mut err,
                EVRApplicationType_EVRApplicationType_VRApplication_Overlay,
            );
            if err != 0 {
                bail!(
                    "VR_Init failed: {}",
                    CStr::from_ptr(describe(err)).to_string_lossy()
                );
            }
            let table = |version: &[u8]| -> Result<usize> {
                let v = CStr::from_bytes_with_nul(version)
                    .unwrap()
                    .to_str()
                    .unwrap();
                let name = CString::new(format!("FnTable:{v}")).unwrap();
                let mut err: EVRInitError = 0;
                let p = get_iface(name.as_ptr(), &mut err);
                if err != 0 || p == 0 {
                    bail!(
                        "{v} unavailable: {}",
                        CStr::from_ptr(describe(err)).to_string_lossy()
                    );
                }
                Ok(p as usize)
            };
            let system = &*(table(IVRSystem_Version)? as *const VR_IVRSystem_FnTable);
            let overlay = &*(table(IVROverlay_Version)? as *const VR_IVROverlay_FnTable);
            let compositor = &*(table(IVRCompositor_Version)? as *const VR_IVRCompositor_FnTable);
            let input = &*(table(IVRInput_Version)? as *const VR_IVRInput_FnTable);
            let shutdown = *shutdown;
            Ok(Vr {
                _lib: lib,
                shutdown,
                system,
                overlay,
                compositor,
                input,
            })
        }
    }

    pub fn vulkan_instance_extensions(&self) -> Vec<String> {
        let mut buf = vec![0 as c_char; 4096];
        let n = call!(
            self.compositor,
            GetVulkanInstanceExtensionsRequired(buf.as_mut_ptr(), buf.len() as u32)
        );
        split_exts(&buf, n)
    }

    pub fn vulkan_device_extensions(&self, physical_device: *mut std::ffi::c_void) -> Vec<String> {
        let mut buf = vec![0 as c_char; 4096];
        let n = call!(
            self.compositor,
            GetVulkanDeviceExtensionsRequired(
                physical_device.cast(),
                buf.as_mut_ptr(),
                buf.len() as u32
            )
        );
        split_exts(&buf, n)
    }

    pub fn hmd_pose(&self) -> Option<HmdMatrix34_t> {
        let mut poses: [TrackedDevicePose_t; 1] = unsafe { std::mem::zeroed() };
        call!(
            self.system,
            GetDeviceToAbsoluteTrackingPose(ROOM, 0.0, poses.as_mut_ptr(), 1)
        );
        poses[0]
            .bPoseIsValid
            .then_some(poses[0].mDeviceToAbsoluteTracking)
    }

    /// Returns true if SteamVR asked us to quit.
    #[allow(non_upper_case_globals)]
    pub fn poll_quit(&self) -> bool {
        let mut ev: VREvent_t = unsafe { std::mem::zeroed() };
        while call!(
            self.system,
            PollNextEvent(&mut ev, std::mem::size_of::<VREvent_t>() as u32)
        ) {
            match ev.eventType {
                EVREventType_EVREventType_VREvent_Quit => return true,
                // Recentring (holding the Steam button) moves the standing/seated spaces, not
                // ROOM: logged to confirm screens stay put.
                EVREventType_EVREventType_VREvent_StandingZeroPoseReset
                | EVREventType_EVREventType_VREvent_SeatedZeroPoseReset
                | EVREventType_EVREventType_VREvent_ChaperoneUniverseHasChanged => {
                    tracing::info!(
                        "SteamVR recentred (event {}); screens stay where they are",
                        ev.eventType
                    )
                }
                _ => {}
            }
        }
        false
    }

    /// Standing space in terms of ROOM: maps a raw (room) pose to a standing one. Used once to
    /// move layouts saved in standing space (before ROOM) into the room.
    pub fn raw_to_standing(&self) -> HmdMatrix34_t {
        call!(self.system, GetRawZeroPoseToStandingAbsoluteTrackingPose())
    }

    pub fn create_overlay(&self, key: &str, name: &str) -> Result<OverlayHandle> {
        let k = CString::new(key)?;
        let n = CString::new(name)?;
        let mut h: OverlayHandle = 0;
        overlay_err(
            call!(
                self.overlay,
                CreateOverlay(k.as_ptr() as *mut _, n.as_ptr() as *mut _, &mut h)
            ),
            "CreateOverlay",
        )?;
        Ok(h)
    }

    pub fn destroy_overlay(&self, h: OverlayHandle) {
        call!(self.overlay, DestroyOverlay(h));
    }

    /// Show only part of the overlay's image (u, v in 0..1): picks a cell of a sprite sheet.
    pub fn set_texture_bounds(&self, h: OverlayHandle, u0: f32, v0: f32, u1: f32, v1: f32) {
        let mut b = VRTextureBounds_t {
            uMin: u0,
            vMin: v0,
            uMax: u1,
            vMax: v1,
        };
        call!(self.overlay, SetOverlayTextureBounds(h, &mut b));
    }

    /// Register this app's input actions (manifest and default bindings under `dir`).
    pub fn load_actions(&self, dir: &std::path::Path) -> Result<Actions> {
        std::fs::create_dir_all(dir)?;
        for (name, text) in INPUT_FILES {
            std::fs::write(dir.join(name), text)?;
        }
        let cs = |s: &str| CString::new(s).unwrap();
        let manifest = cs(dir.join("actions.json").to_str().context("path")?);
        let e = call!(
            self.input,
            SetActionManifestPath(manifest.as_ptr() as *mut c_char)
        );
        if e != 0 {
            bail!("SetActionManifestPath failed ({e})");
        }
        let handle = |what: &str,
                      f: unsafe extern "C" fn(*mut c_char, *mut u64) -> EVRInputError|
         -> Result<u64> {
            let name = cs(what);
            let mut h = 0u64;
            let e = unsafe { f(name.as_ptr() as *mut c_char, &mut h) };
            if e != 0 {
                bail!("input handle for {what} failed ({e})");
            }
            Ok(h)
        };
        let set_f = self
            .input
            .GetActionSetHandle
            .context("GetActionSetHandle")?;
        let act_f = self.input.GetActionHandle.context("GetActionHandle")?;
        let src_f = self
            .input
            .GetInputSourceHandle
            .context("GetInputSourceHandle")?;
        Ok(Actions {
            bring_set: handle("/actions/bring", set_f)?,
            menu_set: handle("/actions/menu", set_f)?,
            bring: handle("/actions/bring/in/bring", act_f)?,
            menu: handle("/actions/menu/in/menu", act_f)?,
            hands: [
                handle("/user/hand/left", src_f)?,
                handle("/user/hand/right", src_f)?,
            ],
            status: Default::default(),
        })
    }

    /// Read this app's actions for each hand (left, right). An overlay app only gets input
    /// for action sets it marks global, which then take those buttons from everything else:
    /// so each set is switched on only while it's wanted (`bring`: the thumbstick; `menu`:
    /// the trigger), and with neither on the buttons are left alone.
    pub fn poll_actions(&self, a: &Actions, bring: bool, menu: bool) -> [HandInput; 2] {
        let global = |set| VRActiveActionSet_t {
            ulActionSet: set,
            ulRestrictedToDevice: 0,
            ulSecondaryActionSet: 0,
            unPadding: 0,
            nPriority: k_nActionSetOverlayGlobalPriorityMin,
        };
        let mut sets: Vec<VRActiveActionSet_t> = [(bring, a.bring_set), (menu, a.menu_set)]
            .iter()
            .filter(|(on, _)| *on)
            .map(|(_, s)| global(*s))
            .collect();
        let e = call!(
            self.input,
            UpdateActionState(
                sets.as_mut_ptr(),
                std::mem::size_of::<VRActiveActionSet_t>() as u32,
                sets.len() as u32
            )
        );
        let mut status = format!("sets on: bring {bring} menu {menu}; update {e}");
        if e != 0 {
            a.log_status(status);
            return [HandInput::default(); 2];
        }
        let mut held = |action: u64, hand: u64, what: &str| {
            let mut d: InputDigitalActionData_t = unsafe { std::mem::zeroed() };
            let e = call!(
                self.input,
                GetDigitalActionData(
                    action,
                    &mut d,
                    std::mem::size_of::<InputDigitalActionData_t>() as u32,
                    hand
                )
            );
            status += &format!("; {what}: err {e} active {}", d.bActive);
            e == 0 && d.bActive && d.bState
        };
        let out = [0, 1].map(|k| HandInput {
            bring: held(
                a.bring,
                a.hands[k],
                if k == 0 { "L stick" } else { "R stick" },
            ),
            menu: held(
                a.menu,
                a.hands[k],
                if k == 0 { "L trigger" } else { "R trigger" },
            ),
        });
        a.log_status(status);
        out
    }

    /// A hand controller's device index (for its pose).
    pub fn hand_device(&self, right: bool) -> Option<u32> {
        let role = if right {
            ETrackedControllerRole_ETrackedControllerRole_TrackedControllerRole_RightHand
        } else {
            ETrackedControllerRole_ETrackedControllerRole_TrackedControllerRole_LeftHand
        };
        let dev = call!(self.system, GetTrackedDeviceIndexForControllerRole(role));
        (u64::from(dev) != k_unTrackedDeviceIndexInvalid).then_some(dev)
    }

    /// The process with the scene focus (a game), or 0.
    pub fn scene_focus_pid(&self) -> u32 {
        call!(self.compositor, GetCurrentSceneFocusProcess())
    }

    /// Whether the laser is on this overlay right now.
    pub fn is_hover_target(&self, h: OverlayHandle) -> bool {
        call!(self.overlay, IsHoverTargetOverlay(h))
    }

    pub fn dashboard_visible(&self) -> bool {
        call!(self.overlay, IsDashboardVisible())
    }

    pub fn set_alpha(&self, h: OverlayHandle, alpha: f32) {
        let e = call!(self.overlay, SetOverlayAlpha(h, alpha));
        if e != 0 {
            tracing::warn!("SetOverlayAlpha({alpha}): EVROverlayError {e}");
        }
    }

    pub fn set_width(&self, h: OverlayHandle, meters: f32) -> Result<()> {
        overlay_err(
            call!(self.overlay, SetOverlayWidthInMeters(h, meters)),
            "SetOverlayWidthInMeters",
        )
    }

    pub fn set_curvature(&self, h: OverlayHandle, curvature: f32) -> Result<()> {
        overlay_err(
            call!(self.overlay, SetOverlayCurvature(h, curvature)),
            "SetOverlayCurvature",
        )
    }

    pub fn set_transform(&self, h: OverlayHandle, m: &HmdMatrix34_t) -> Result<()> {
        let mut m = *m;
        overlay_err(
            call!(self.overlay, SetOverlayTransformAbsolute(h, ROOM, &mut m)),
            "SetOverlayTransformAbsolute",
        )
    }

    pub fn show(&self, h: OverlayHandle) -> Result<()> {
        overlay_err(call!(self.overlay, ShowOverlay(h)), "ShowOverlay")
    }

    pub fn hide(&self, h: OverlayHandle) {
        call!(self.overlay, HideOverlay(h));
    }

    /// Laser-pointer input as mouse events in `w`×`h` units (origin bottom-left), plus smooth
    /// scrolling from the thumbstick.
    pub fn enable_mouse(&self, h: OverlayHandle, w: f32, hgt: f32) -> Result<()> {
        overlay_err(
            call!(
                self.overlay,
                SetOverlayInputMethod(h, VROverlayInputMethod_VROverlayInputMethod_Mouse)
            ),
            "SetOverlayInputMethod",
        )?;
        let mut scale = HmdVector2_t { v: [w, hgt] };
        overlay_err(
            call!(self.overlay, SetOverlayMouseScale(h, &mut scale)),
            "SetOverlayMouseScale",
        )?;
        overlay_err(
            call!(
                self.overlay,
                SetOverlayFlag(
                    h,
                    VROverlayFlags_VROverlayFlags_SendVRSmoothScrollEvents,
                    true
                )
            ),
            "SetOverlayFlag",
        )
    }

    /// Upload a static RGBA image. Only for images that rarely change: each call allocates a
    /// shared-memory block in the compositor (see the module notes).
    pub fn set_raw_once(&self, h: OverlayHandle, rgba: &mut [u8], w: u32, hgt: u32) -> Result<()> {
        overlay_err(
            call!(
                self.overlay,
                SetOverlayRaw(h, rgba.as_mut_ptr().cast(), w, hgt, 4)
            ),
            "SetOverlayRaw",
        )
    }

    pub fn poll_overlay_event(&self, h: OverlayHandle) -> Option<VREvent_t> {
        let mut ev: VREvent_t = unsafe { std::mem::zeroed() };
        call!(
            self.overlay,
            PollNextOverlayEvent(h, &mut ev, std::mem::size_of::<VREvent_t>() as u32)
        )
        .then_some(ev)
    }

    /// Pose of any tracked device (controller, headset) in standing space.
    pub fn device_pose(&self, device: u32) -> Option<HmdMatrix34_t> {
        let mut poses: [TrackedDevicePose_t; k_unMaxTrackedDeviceCount as usize] =
            unsafe { std::mem::zeroed() };
        call!(
            self.system,
            GetDeviceToAbsoluteTrackingPose(ROOM, 0.0, poses.as_mut_ptr(), poses.len() as u32)
        );
        let p = poses.get(device as usize)?;
        p.bPoseIsValid.then_some(p.mDeviceToAbsoluteTracking)
    }

    /// Hand a rendered Vulkan image to the compositor. The image must be in
    /// TRANSFER_SRC_OPTIMAL layout and finished rendering.
    pub fn set_texture_vulkan(
        &self,
        h: OverlayHandle,
        data: &mut VRVulkanTextureData_t,
    ) -> Result<()> {
        let mut tex = Texture_t {
            handle: (data as *mut VRVulkanTextureData_t).cast(),
            eType: ETextureType_ETextureType_TextureType_Vulkan,
            eColorSpace: EColorSpace_EColorSpace_ColorSpace_Gamma,
        };
        overlay_err(
            call!(self.overlay, SetOverlayTexture(h, &mut tex)),
            "SetOverlayTexture",
        )
    }
}

impl Drop for Vr {
    fn drop(&mut self) {
        unsafe { (self.shutdown)() };
    }
}

fn split_exts(buf: &[c_char], n: u32) -> Vec<String> {
    if n == 0 {
        return Vec::new();
    }
    let s = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy();
    s.split(' ')
        .filter(|e| !e.is_empty())
        .map(str::to_owned)
        .collect()
}

/// A pose `dist` metres in front of the headset, upright and facing it (yaw only).
pub fn in_front_of(hmd: &HmdMatrix34_t, dist: f32) -> HmdMatrix34_t {
    let m = &hmd.m;
    let pos = [m[0][3], m[1][3], m[2][3]];
    // Headset forward is -Z; flatten it onto the floor plane.
    let (mut fx, mut fz) = (-m[0][2], -m[2][2]);
    let len = (fx * fx + fz * fz).sqrt().max(1e-4);
    fx /= len;
    fz /= len;
    let (cx, cy, cz) = (pos[0] + fx * dist, pos[1], pos[2] + fz * dist);
    // Overlay +Z must point back at the viewer: z = -forward, x = up × z.
    let z = [-fx, 0.0, -fz];
    let x = [z[2], 0.0, -z[0]];
    HmdMatrix34_t {
        m: [
            [x[0], 0.0, z[0], cx],
            [x[1], 1.0, z[1], cy],
            [x[2], 0.0, z[2], cz],
        ],
    }
}

pub fn null_mut() -> *mut std::ffi::c_void {
    ptr::null_mut()
}

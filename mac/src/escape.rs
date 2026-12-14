//! "Mouse into VR": pushing the Mac's cursor out past the outer edge of a display shown in the
//! headset (one with no other display beyond it) turns it into a dot in VR. The Mac's cursor
//! stops at the edge and hides; mouse movement and clicks go to the headset instead of the Mac
//! (the keyboard keeps working as usual). When the dot reaches a screen, the headset sends
//! `PointerEnter` and the cursor comes back there. Esc, a laser on a screen, the session
//! ending or the option turning off all bring it back too.
//!
//! Built on a session-wide event tap (needs the Accessibility permission the app already asks
//! for), on its own thread with a run loop.

use std::ffi::{c_char, c_void};
use std::sync::Mutex;

use proto::HostMsg;
use tokio::sync::mpsc::UnboundedSender;
use tracing::{info, warn};

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Point {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Rect {
    origin: Point,
    size: Point,
}

impl Rect {
    fn contains(&self, p: Point) -> bool {
        p.x >= self.origin.x
            && p.x < self.origin.x + self.size.x
            && p.y >= self.origin.y
            && p.y < self.origin.y + self.size.y
    }
}

type TapCallback = unsafe extern "C" fn(
    proxy: *mut c_void,
    kind: u32,
    event: *mut c_void,
    user: *mut c_void,
) -> *mut c_void;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        mask: u64,
        callback: TapCallback,
        user: *mut c_void,
    ) -> *mut c_void;
    fn CGEventTapEnable(tap: *mut c_void, enable: bool);
    fn CGEventGetLocation(event: *mut c_void) -> Point;
    fn CGEventGetIntegerValueField(event: *mut c_void, field: u32) -> i64;
    fn CGDisplayBounds(display: u32) -> Rect;
    fn CGGetDisplaysWithPoint(p: Point, max: u32, ids: *mut u32, count: *mut u32) -> i32;
    fn CGAssociateMouseAndMouseCursorPosition(connected: bool) -> i32;
    fn CGWarpMouseCursorPosition(p: Point) -> i32;
    fn CGDisplayHideCursor(display: u32) -> i32;
    fn CGDisplayShowCursor(display: u32) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFMachPortCreateRunLoopSource(
        alloc: *const c_void,
        port: *mut c_void,
        order: isize,
    ) -> *mut c_void;
    fn CFRunLoopGetCurrent() -> *mut c_void;
    fn CFRunLoopAddSource(rl: *mut c_void, source: *mut c_void, mode: *const c_void);
    fn CFRunLoopRun();
    fn CFStringCreateWithCString(
        alloc: *const c_void,
        s: *const c_char,
        encoding: u32,
    ) -> *const c_void;
    static kCFRunLoopCommonModes: *const c_void;
    static kCFBooleanTrue: *const c_void;
}

unsafe extern "C" {
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

// event types
const MOUSE_MOVED: u32 = 5;
const LEFT_DOWN: u32 = 1;
const LEFT_UP: u32 = 2;
const RIGHT_DOWN: u32 = 3;
const RIGHT_UP: u32 = 4;
const LEFT_DRAGGED: u32 = 6;
const RIGHT_DRAGGED: u32 = 7;
const KEY_DOWN: u32 = 10;
const SCROLL: u32 = 22;
const OTHER_DOWN: u32 = 25;
const OTHER_UP: u32 = 26;
const OTHER_DRAGGED: u32 = 27;
const TAP_DISABLED_TIMEOUT: u32 = 0xFFFF_FFFE;
const TAP_DISABLED_INPUT: u32 = 0xFFFF_FFFF;
// fields
const DELTA_X: u32 = 4;
const DELTA_Y: u32 = 5;
const KEYCODE: u32 = 9;
const SOURCE_PID: u32 = 41;
const ESC: i64 = 53;
/// How far (points) the mouse must push past the edge before the cursor leaves.
const PUSH: f64 = 40.0;

struct State {
    enabled: bool,
    /// The session's link to the headset, and the displays it shows: (CG id, display index).
    tx: Option<UnboundedSender<HostMsg>>,
    displays: Vec<(u32, u32)>,
    /// The cursor is out in VR: where it left (CG point), to put it back on Esc.
    out: Option<Point>,
    push: f64,
    tap: *mut c_void,
}

unsafe impl Send for State {}

static STATE: Mutex<State> = Mutex::new(State {
    enabled: false,
    tx: None,
    displays: Vec::new(),
    out: None,
    push: 0.0,
    tap: std::ptr::null_mut(),
});

/// Start watching the mouse (once, at launch).
pub fn start(enabled: bool) {
    STATE.lock().unwrap().enabled = enabled;
    let _ = std::thread::Builder::new()
        .name("mouse".into())
        .spawn(|| unsafe {
            let mask: u64 = [
                MOUSE_MOVED,
                LEFT_DOWN,
                LEFT_UP,
                RIGHT_DOWN,
                RIGHT_UP,
                LEFT_DRAGGED,
                RIGHT_DRAGGED,
                KEY_DOWN,
                SCROLL,
                OTHER_DOWN,
                OTHER_UP,
                OTHER_DRAGGED,
            ]
            .iter()
            .fold(0, |m, t| m | (1u64 << t));
            // session tap (1), at the head (0), able to swallow events (0)
            let tap = CGEventTapCreate(1, 0, 0, mask, callback, std::ptr::null_mut());
            if tap.is_null() {
                warn!("mouse into VR unavailable: no Accessibility permission for the event tap");
                return;
            }
            STATE.lock().unwrap().tap = tap;
            let src = CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0);
            CFRunLoopAddSource(CFRunLoopGetCurrent(), src, kCFRunLoopCommonModes);
            CGEventTapEnable(tap, true);
            allow_hiding_cursor();
            CFRunLoopRun();
        });
}

/// A background app may only hide the cursor with this (private) connection property.
unsafe fn allow_hiding_cursor() {
    const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;
    unsafe {
        let conn = dlsym(RTLD_DEFAULT, c"_CGSDefaultConnection".as_ptr());
        let set = dlsym(RTLD_DEFAULT, c"CGSSetConnectionProperty".as_ptr());
        if conn.is_null() || set.is_null() {
            return;
        }
        let conn: unsafe extern "C" fn() -> i32 = std::mem::transmute(conn);
        let set: unsafe extern "C" fn(i32, i32, *const c_void, *const c_void) -> i32 =
            std::mem::transmute(set);
        let key = CFStringCreateWithCString(
            std::ptr::null(),
            c"SetsCursorInBackground".as_ptr(),
            0x0800_0100,
        );
        let c = conn();
        set(c, c, key, kCFBooleanTrue);
    }
}

pub fn set_enabled(on: bool) {
    let mut st = STATE.lock().unwrap();
    st.enabled = on;
    if !on {
        come_back(&mut st, None);
    }
}

/// A session's link to the headset and its displays (CG id, display index).
pub type Session = (UnboundedSender<HostMsg>, Vec<(u32, u32)>);

/// A session started or ended (None).
pub fn set_session(s: Option<Session>) {
    let mut st = STATE.lock().unwrap();
    come_back(&mut st, None);
    match s {
        Some((tx, d)) => {
            st.tx = Some(tx);
            st.displays = d;
        }
        None => {
            st.tx = None;
            st.displays.clear();
        }
    }
}

/// The dot reached display `index` at (x, y) (0..1 from the top left): the cursor comes back
/// there.
pub fn enter(index: u32, x: f32, y: f32) {
    let mut st = STATE.lock().unwrap();
    let Some(&(cg, _)) = st.displays.iter().find(|d| d.1 == index) else {
        return;
    };
    let b = unsafe { CGDisplayBounds(cg) };
    let p = Point {
        x: b.origin.x + b.size.x * x.clamp(0.0, 0.999) as f64,
        y: b.origin.y + b.size.y * y.clamp(0.0, 0.999) as f64,
    };
    come_back(&mut st, Some(p));
}

/// The laser took over a screen: the cursor is the Mac's again (where the laser puts it).
pub fn laser_used() {
    let mut st = STATE.lock().unwrap();
    if st.out.is_some() {
        let tx = st.tx.clone();
        come_back(&mut st, None);
        if let Some(tx) = tx {
            let _ = tx.send(HostMsg::PointerBack);
        }
    }
}

/// Bring the cursor back from VR (to `at`, or where it left), visible and moving again.
fn come_back(st: &mut State, at: Option<Point>) {
    if let Some(left) = st.out.take() {
        unsafe {
            CGWarpMouseCursorPosition(at.unwrap_or(left));
            CGAssociateMouseAndMouseCursorPosition(true);
            CGDisplayShowCursor(0);
        }
        info!("mouse back on the Mac");
    }
    st.push = 0.0;
}

unsafe extern "C" fn callback(
    _proxy: *mut c_void,
    kind: u32,
    event: *mut c_void,
    _user: *mut c_void,
) -> *mut c_void {
    let mut st = STATE.lock().unwrap();
    if kind == TAP_DISABLED_TIMEOUT || kind == TAP_DISABLED_INPUT {
        if !st.tap.is_null() {
            unsafe { CGEventTapEnable(st.tap, true) };
        }
        return event;
    }
    // our own injected events (the laser) pass untouched
    if unsafe { CGEventGetIntegerValueField(event, SOURCE_PID) } == std::process::id() as i64 {
        return event;
    }
    if !st.enabled || st.tx.is_none() {
        return event;
    }
    let field = |f| unsafe { CGEventGetIntegerValueField(event, f) };
    if st.out.is_some() {
        let tx = st.tx.clone().unwrap();
        match kind {
            MOUSE_MOVED | LEFT_DRAGGED | RIGHT_DRAGGED | OTHER_DRAGGED => {
                let _ = tx.send(HostMsg::PointerDelta {
                    dx: field(DELTA_X) as f32,
                    dy: field(DELTA_Y) as f32,
                });
            }
            LEFT_DOWN | LEFT_UP => {
                let _ = tx.send(HostMsg::PointerClick {
                    down: kind == LEFT_DOWN,
                });
            }
            KEY_DOWN if field(KEYCODE) == ESC => {
                come_back(&mut st, None);
                let _ = tx.send(HostMsg::PointerBack);
            }
            KEY_DOWN => return event, // typing still goes to the Mac
            _ => {}
        }
        return std::ptr::null_mut(); // the Mac doesn't see the mouse while it's in VR
    }
    if kind != MOUSE_MOVED {
        st.push = 0.0;
        return event;
    }
    let p = unsafe { CGEventGetLocation(event) };
    let (dx, dy) = (field(DELTA_X) as f64, field(DELTA_Y) as f64);
    let Some(&(cg, index, b)) = st
        .displays
        .iter()
        .map(|&(cg, i)| (cg, i, unsafe { CGDisplayBounds(cg) }))
        .find(|(_, _, b)| b.contains(p))
        .as_ref()
    else {
        st.push = 0.0;
        return event;
    };
    let _ = cg;
    // pushing against an edge with no display beyond it?
    let edge = 1.5;
    let (l, t) = (b.origin.x, b.origin.y);
    let (r, bt) = (l + b.size.x, t + b.size.y);
    let outward = if p.x <= l + edge && dx < 0.0 {
        Some((-dx, Point { x: l - 4.0, y: p.y }))
    } else if p.x >= r - edge && dx > 0.0 {
        Some((dx, Point { x: r + 4.0, y: p.y }))
    } else if p.y <= t + edge && dy < 0.0 {
        Some((-dy, Point { x: p.x, y: t - 4.0 }))
    } else if p.y >= bt - edge && dy > 0.0 {
        Some((
            dy,
            Point {
                x: p.x,
                y: bt + 4.0,
            },
        ))
    } else {
        None
    };
    let open = outward.filter(|(_, beyond)| {
        let mut n = 0u32;
        let mut ids = [0u32; 4];
        unsafe { CGGetDisplaysWithPoint(*beyond, 4, ids.as_mut_ptr(), &mut n) };
        n == 0
    });
    match open {
        Some((d, _)) => {
            st.push += d;
            if st.push > PUSH {
                st.push = 0.0;
                st.out = Some(p);
                unsafe {
                    CGAssociateMouseAndMouseCursorPosition(false);
                    CGDisplayHideCursor(0);
                }
                let x = ((p.x - l) / b.size.x) as f32;
                let y = ((p.y - t) / b.size.y) as f32;
                info!("mouse out into VR from display {index} at ({x:.2}, {y:.2})");
                if let Some(tx) = &st.tx {
                    let _ = tx.send(HostMsg::PointerLeft {
                        display: index,
                        x,
                        y,
                    });
                }
            }
        }
        None => st.push = 0.0,
    }
    event
}

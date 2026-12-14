//! Input from the headset (laser pointer, pinch) injected as real mouse events.
//! Needs the Accessibility permission (System Settings → Privacy & Security → Accessibility).

use std::ffi::c_void;

use objc2_core_foundation::{CFBoolean, CFDictionary, CFString, CGPoint};
use objc2_core_graphics::{
    CGDisplayBounds, CGEvent, CGEventField, CGEventTapLocation, CGEventType, CGMouseButton,
    CGScrollEventUnit,
};
use proto::MouseButton;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
}

/// True if we may post events; with `prompt`, macOS shows its permission dialog.
pub fn accessibility_trusted(prompt: bool) -> bool {
    let key = CFString::from_static_str("AXTrustedCheckOptionPrompt");
    let dict =
        CFDictionary::<CFString, CFBoolean>::from_slices(&[&*key], &[CFBoolean::new(prompt)]);
    unsafe {
        AXIsProcessTrustedWithOptions((&*dict as *const CFDictionary<CFString, CFBoolean>).cast())
    }
}

#[derive(Default)]
pub struct Injector {
    left_down: bool,
    right_down: bool,
    last: Option<CGPoint>,
}

impl Injector {
    fn point(display: u32, x: f32, y: f32) -> CGPoint {
        let b = CGDisplayBounds(display);
        CGPoint {
            x: b.origin.x + (x.clamp(0.0, 1.0) as f64) * (b.size.width - 1.0),
            y: b.origin.y + (y.clamp(0.0, 1.0) as f64) * (b.size.height - 1.0),
        }
    }

    fn post(kind: CGEventType, p: CGPoint, button: CGMouseButton) {
        if let Some(ev) = CGEvent::new_mouse_event(None, kind, p, button) {
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&ev));
        }
    }

    pub fn move_to(&mut self, display: u32, x: f32, y: f32) {
        let p = Self::point(display, x, y);
        let (kind, button) = if self.left_down {
            (CGEventType::LeftMouseDragged, CGMouseButton::Left)
        } else if self.right_down {
            (CGEventType::RightMouseDragged, CGMouseButton::Right)
        } else {
            (CGEventType::MouseMoved, CGMouseButton::Left)
        };
        Self::post(kind, p, button);
        self.last = Some(p);
    }

    pub fn button(&mut self, display: u32, button: MouseButton, down: bool, x: f32, y: f32) {
        let p = Self::point(display, x, y);
        let (kind, b) = match (button, down) {
            (MouseButton::Left, true) => (CGEventType::LeftMouseDown, CGMouseButton::Left),
            (MouseButton::Left, false) => (CGEventType::LeftMouseUp, CGMouseButton::Left),
            (MouseButton::Right, true) => (CGEventType::RightMouseDown, CGMouseButton::Right),
            (MouseButton::Right, false) => (CGEventType::RightMouseUp, CGMouseButton::Right),
            (MouseButton::Middle, true) => (CGEventType::OtherMouseDown, CGMouseButton::Center),
            (MouseButton::Middle, false) => (CGEventType::OtherMouseUp, CGMouseButton::Center),
        };
        match button {
            MouseButton::Left => self.left_down = down,
            MouseButton::Right => self.right_down = down,
            MouseButton::Middle => {}
        }
        if let Some(ev) = CGEvent::new_mouse_event(None, kind, p, b) {
            CGEvent::set_integer_value_field(Some(&ev), CGEventField::MouseEventClickState, 1);
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&ev));
        }
        self.last = Some(p);
    }

    /// Scroll by `dx`/`dy` in pixels (positive dy scrolls content down, like a trackpad).
    pub fn scroll(&mut self, dx: f32, dy: f32) {
        if let Some(ev) = CGEvent::new_scroll_wheel_event2(
            None,
            CGScrollEventUnit::Pixel,
            2,
            dy as i32,
            dx as i32,
            0,
        ) {
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&ev));
        }
    }
}

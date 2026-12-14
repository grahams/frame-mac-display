//! frame-display-mac: the Mac host of Frame Mac Display.
//!
//! Creates virtual displays (CGVirtualDisplay), captures displays with ScreenCaptureKit,
//! encodes them with VideoToolbox and streams them to the Steam Frame. Built on macOS only;
//! on other platforms this binary just explains that.

fn main() {
    #[cfg(not(target_os = "macos"))]
    {
        eprintln!("frame-display-mac only runs on macOS. On the Steam Frame, use `frame-display`.");
        std::process::exit(1);
    }
    #[cfg(target_os = "macos")]
    {
        eprintln!(
            "frame-display-mac {}: host not implemented yet (milestone 3)",
            env!("CARGO_PKG_VERSION")
        );
    }
}

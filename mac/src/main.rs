//! frame-display-mac: the Mac host of Frame Mac Display.
//!
//! Captures displays with ScreenCaptureKit, encodes them with VideoToolbox (HEVC) and streams
//! them to the Steam Frame over QUIC. Virtual displays (CGVirtualDisplay) come next.

#[cfg(target_os = "macos")]
mod capture;
#[cfg(target_os = "macos")]
mod encode;
#[cfg(target_os = "macos")]
mod host;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let filter =
        tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    // `--log FILE`: an app started from Finder or `open` has no terminal.
    match args
        .iter()
        .position(|a| a == "--log")
        .and_then(|i| args.get(i + 1))
    {
        Some(path) => {
            let file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)?;
            tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_ansi(false)
                .with_writer(std::sync::Mutex::new(file))
                .init();
        }
        None => tracing_subscriber::fmt().with_env_filter(filter).init(),
    }
    #[cfg(not(target_os = "macos"))]
    {
        eprintln!("frame-display-mac only runs on macOS. On the Steam Frame, use `frame-display`.");
        std::process::exit(1);
    }
    #[cfg(target_os = "macos")]
    if let Err(e) = host::run(args) {
        tracing::error!("{e:#}");
        std::process::exit(1);
    }
    Ok(())
}

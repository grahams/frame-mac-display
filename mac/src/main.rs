//! Frame Display for Mac: streams the Mac's screens, including extra virtual displays, to a
//! Steam Frame headset. A menu bar app; the streaming host runs on a background thread.

#[cfg(target_os = "macos")]
mod arrange;
#[cfg(target_os = "macos")]
mod blackout;
#[cfg(target_os = "macos")]
mod capture;
#[cfg(target_os = "macos")]
mod encode;
#[cfg(target_os = "macos")]
mod host;
#[cfg(target_os = "macos")]
mod input;
#[cfg(target_os = "macos")]
mod settings;
#[cfg(target_os = "macos")]
mod ui;
#[cfg(target_os = "macos")]
mod virtual_display;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        eprintln!(
            "Frame Display {}\n\nA menu bar app that streams your Mac's screens to a Steam Frame.\n\nOptions:\n  --log FILE   log here (default: ~/Library/Logs/Frame Display.log)\n  --stderr     log to the terminal instead\n  --no-menu    run without the menu bar icon",
            env!("CARGO_PKG_VERSION")
        );
        return Ok(());
    }
    #[cfg(not(target_os = "macos"))]
    {
        eprintln!("frame-display-mac only runs on macOS. On the Steam Frame, use `frame-display`.");
        std::process::exit(1);
    }
    #[cfg(target_os = "macos")]
    {
        init_logging(&args)?;
        tracing::info!("Frame Display {} starting", env!("CARGO_PKG_VERSION"));
        let app = settings::App::new();
        // displays left off by a crash or forced quit during "headset only": back on
        blackout::recover();
        // Ask for Screen Recording up front (macOS shows its prompt the first time).
        if let Err(e) = capture::shareable_content() {
            tracing::error!("{e:#}");
            app.set_status(|s| {
                s.error = Some(
                    "Screen Recording permission needed (System Settings → Privacy & Security)"
                        .into(),
                )
            });
        }
        let host_app = app.clone();
        std::thread::Builder::new()
            .name("host".into())
            .spawn(move || host::run(host_app))?;
        ui::run(app, !args.iter().any(|a| a == "--no-menu"));
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn init_logging(args: &[String]) -> anyhow::Result<()> {
    let filter =
        tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    if args.iter().any(|a| a == "--stderr") {
        tracing_subscriber::fmt().with_env_filter(filter).init();
        return Ok(());
    }
    let path = args
        .iter()
        .position(|a| a == "--log")
        .and_then(|i| args.get(i + 1))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(settings::log_path);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(std::sync::Mutex::new(file))
        .init();
    Ok(())
}

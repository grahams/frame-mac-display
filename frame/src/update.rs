//! Updates from the GitHub releases: a check at start and every few hours, and installing a
//! newer release when asked (menu > Settings).
//!
//! The install runs `get.sh` (installed beside the program by install.sh): it downloads the
//! release's package, checks its SHA-256 against GitHub's, and runs its install.sh. That
//! restarts this app's service, so it runs as a systemd unit of its own
//! (`frame-display-update`, log: `journalctl --user -u frame-display-update`).

use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tracing::{info, warn};

const REPO: &str = "roylet/frame-mac-display";
const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);
/// An install still running after this long has failed if the unit says so.
const INSTALL_WATCH: Duration = Duration::from_secs(150);
const UNIT: &str = "frame-display-update";

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Checking,
    UpToDate,
    /// A newer release's tag ("v0.5.1").
    Available(String),
    Installing(String),
    /// Why the check or the install failed (shown short).
    Failed(String),
}

impl State {
    /// The menu's words for it.
    pub fn label(&self) -> String {
        match self {
            State::Checking => "Checking…".into(),
            State::UpToDate => "Up to date".into(),
            State::Available(t) => format!("Update to {t}"),
            State::Installing(t) => format!("Installing {t}…"),
            State::Failed(why) => why.clone(),
        }
    }
}

pub struct Updater {
    state: Arc<Mutex<State>>,
    wake: Sender<()>,
}

impl Updater {
    /// Starts checking in the background.
    pub fn start() -> Self {
        let state = Arc::new(Mutex::new(State::Checking));
        let (wake, rx) = mpsc::channel::<()>();
        let st = state.clone();
        std::thread::Builder::new()
            .name("update-check".into())
            .spawn(move || {
                loop {
                    if !matches!(*st.lock().unwrap(), State::Installing(_)) {
                        let next = match latest() {
                            Ok(tag) if newer(&tag, VERSION) => {
                                info!("update available: {tag} (running {VERSION})");
                                State::Available(tag)
                            }
                            Ok(_) => State::UpToDate,
                            Err(e) => {
                                warn!("update check: {e:#}");
                                State::Failed("Couldn't check".into())
                            }
                        };
                        *st.lock().unwrap() = next;
                    }
                    match rx.recv_timeout(CHECK_EVERY) {
                        Ok(()) | Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .expect("update thread");
        Updater { state, wake }
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }

    /// The menu row was tapped: install the newer release, or check again.
    pub fn tapped(&self) {
        let now = self.state();
        match now {
            State::Available(tag) => self.install(tag),
            State::Installing(_) | State::Checking => {}
            _ => {
                *self.state.lock().unwrap() = State::Checking;
                let _ = self.wake.send(());
            }
        }
    }

    fn install(&self, tag: String) {
        match start_install(&tag) {
            Ok(()) => {
                info!("installing {tag}: the app restarts when it's done");
                *self.state.lock().unwrap() = State::Installing(tag);
                // still here after a while: the install failed (success restarts the app)
                let st = self.state.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(INSTALL_WATCH);
                    let failed = Command::new("systemctl")
                        .args(["--user", "is-failed", "--quiet", UNIT])
                        .status()
                        .is_ok_and(|s| s.success());
                    if failed {
                        warn!("update failed: journalctl --user -u {UNIT}");
                        *st.lock().unwrap() = State::Failed("Update failed (see log)".into());
                    }
                });
            }
            Err(e) => {
                warn!("update: {e:#}");
                *self.state.lock().unwrap() = State::Failed("Couldn't start update".into());
            }
        }
    }
}

fn data_dir() -> PathBuf {
    let home = std::env::var_os("HOME").unwrap_or_default();
    PathBuf::from(home).join(".local/share/frame-mac-display")
}

fn start_install(tag: &str) -> Result<()> {
    let script = data_dir().join("get.sh");
    if !script.exists() {
        bail!(
            "{} is missing: install once with the README's command",
            script.display()
        );
    }
    // a unit of its own: install.sh stops and starts this app's service
    let _ = Command::new("systemctl")
        .args(["--user", "reset-failed", UNIT])
        .status();
    let ok = Command::new("systemd-run")
        .args(["--user", "--quiet", &format!("--unit={UNIT}")])
        .arg(format!("--setenv=FRAME_DISPLAY_VERSION={tag}"))
        .arg("bash")
        .arg(&script)
        .arg("--no-steam-library")
        .status()
        .context("systemd-run")?;
    if !ok.success() {
        bail!("systemd-run failed: {ok}");
    }
    Ok(())
}

/// The latest release's tag, from GitHub's API (curl does the HTTPS).
fn latest() -> Result<String> {
    let out = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            "20",
            "-H",
            "Accept: application/vnd.github+json",
        ])
        .arg(format!(
            "https://api.github.com/repos/{REPO}/releases/latest"
        ))
        .output()
        .context("curl")?;
    if !out.status.success() {
        bail!("curl: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).context("release JSON")?;
    v["tag_name"]
        .as_str()
        .map(str::to_string)
        .context("no tag_name")
}

/// "v0.5.1" is newer than "0.5.0".
pub fn newer(tag: &str, current: &str) -> bool {
    let parse = |s: &str| -> Option<(u32, u32, u32)> {
        let mut it = s.trim_start_matches('v').split('.').map(|p| p.parse().ok());
        Some((it.next()??, it.next()??, it.next()??))
    };
    match (parse(tag), parse(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::newer;

    #[test]
    fn versions_compare_by_number() {
        assert!(newer("v0.5.1", "0.5.0"));
        assert!(newer("v0.10.0", "0.9.9"));
        assert!(!newer("v0.5.0", "0.5.0"));
        assert!(!newer("v0.4.9", "0.5.0"));
        assert!(!newer("nightly", "0.5.0"));
    }
}

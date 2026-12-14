//! User settings (saved to ~/Library/Application Support/Frame Display/settings.json) and the
//! live state shared between the streaming host and the menu bar.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resolution {
    /// Size in points (what System Settings shows).
    pub width: u32,
    pub height: u32,
    /// Render at 2× pixels (sharper text, 4× the pixels to stream).
    pub hidpi: bool,
}

impl Resolution {
    pub const PRESETS: [Resolution; 5] = [
        Resolution {
            width: 1920,
            height: 1080,
            hidpi: false,
        },
        Resolution {
            width: 2560,
            height: 1440,
            hidpi: false,
        },
        Resolution {
            width: 3440,
            height: 1440,
            hidpi: false,
        },
        Resolution {
            width: 1280,
            height: 720,
            hidpi: true,
        },
        Resolution {
            width: 1920,
            height: 1080,
            hidpi: true,
        },
    ];

    pub fn label(&self) -> String {
        if self.hidpi {
            format!(
                "{} × {} HiDPI ({} × {} px)",
                self.width,
                self.height,
                self.width * 2,
                self.height * 2
            )
        } else if self.width * 9 > self.height * 16 + 100 {
            format!("{} × {} ultrawide", self.width, self.height)
        } else {
            format!("{} × {}", self.width, self.height)
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    /// Show the Mac's main display in the headset.
    pub mirror_main: bool,
    /// Extra virtual displays that extend the desktop (0–4).
    pub virtual_displays: u32,
    pub resolution: Resolution,
    pub fps: u32,
    /// Bitrate per display while it changes (static screens send almost nothing).
    pub bitrate_mbps: u32,
    pub port: u16,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            mirror_main: true,
            virtual_displays: 2,
            resolution: Resolution::PRESETS[0],
            fps: 60,
            bitrate_mbps: 40,
            port: proto::DEFAULT_PORT,
        }
    }
}

pub fn support_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/tmp".into());
    home.join("Library/Application Support/Frame Display")
}

pub fn log_path() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/tmp".into());
    home.join("Library/Logs/Frame Display.log")
}

impl Settings {
    fn path() -> PathBuf {
        support_dir().join("settings.json")
    }

    pub fn load() -> Self {
        std::fs::read(Self::path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let _ = std::fs::create_dir_all(support_dir());
        if let Ok(b) = serde_json::to_vec_pretty(self) {
            let _ = std::fs::write(Self::path(), b);
        }
    }
}

#[derive(Clone, Debug, Default)]
pub enum Connection {
    #[default]
    Waiting,
    Connected {
        device: String,
        address: String,
    },
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub connection: Connection,
    /// "Name — W × H" for each streamed display.
    pub displays: Vec<String>,
    pub fps: f32,
    pub mbps: f32,
    pub error: Option<String>,
}

/// State shared by the host thread and the menu bar.
pub struct App {
    pub settings: Mutex<Settings>,
    pub status: Mutex<Status>,
    /// Signalled when settings change: the current session restarts with them.
    pub reconfigure: Notify,
}

impl App {
    pub fn new() -> Arc<Self> {
        Arc::new(App {
            settings: Mutex::new(Settings::load()),
            status: Mutex::new(Status::default()),
            reconfigure: Notify::new(),
        })
    }

    pub fn update_settings(&self, f: impl FnOnce(&mut Settings)) {
        let mut s = self.settings.lock().unwrap();
        f(&mut s);
        s.save();
        drop(s);
        self.reconfigure.notify_waiters();
    }

    pub fn settings(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    pub fn set_status(&self, f: impl FnOnce(&mut Status)) {
        f(&mut self.status.lock().unwrap());
    }
}

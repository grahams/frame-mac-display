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
    /// Number of virtual displays (older settings files; `slots` wins when present).
    pub virtual_displays: u32,
    /// Which virtual displays exist, by number ("Frame Display 2" is slot 2). Kept stable so
    /// removing one display leaves the others (and their windows and placement) alone.
    pub slots: Option<Vec<u32>>,
    /// Virtual displays (by slot) turned to portrait.
    pub portrait: Vec<u32>,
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
            slots: None,
            portrait: Vec::new(),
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

pub const MAX_VIRTUAL: usize = 6;

impl Settings {
    pub fn slots(&self) -> Vec<u32> {
        self.slots
            .clone()
            .unwrap_or_else(|| (1..=self.virtual_displays.min(MAX_VIRTUAL as u32)).collect())
    }

    fn set_slots(&mut self, mut v: Vec<u32>) {
        v.sort_unstable();
        v.dedup();
        self.virtual_displays = v.len() as u32;
        self.slots = Some(v);
    }

    /// Add the lowest free slot. False if already at the maximum.
    pub fn add_slot(&mut self) -> bool {
        let mut v = self.slots();
        if v.len() >= MAX_VIRTUAL {
            return false;
        }
        let free = (1..).find(|n| !v.contains(n)).unwrap();
        v.push(free);
        self.set_slots(v);
        true
    }

    pub fn set_portrait(&mut self, slot: u32, on: bool) {
        self.portrait.retain(|&s| s != slot);
        if on {
            self.portrait.push(slot);
        }
    }

    pub fn is_portrait(&self, slot: u32) -> bool {
        self.portrait.contains(&slot)
    }

    pub fn remove_slot(&mut self, slot: u32) {
        self.set_portrait(slot, false); // a display added later in this slot starts landscape
        let v = self.slots().into_iter().filter(|&s| s != slot).collect();
        self.set_slots(v);
    }

    /// Menu: "N displays". Keeps existing ones, removing the highest or adding the lowest free.
    pub fn set_count(&mut self, n: usize) {
        let mut v = self.slots();
        v.truncate(n.min(MAX_VIRTUAL));
        while v.len() < n.min(MAX_VIRTUAL) {
            let free = (1..).find(|k| !v.contains(k)).unwrap();
            v.push(free);
        }
        self.set_slots(v);
    }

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
        // notify_one keeps a permit when the session is not waiting right now (e.g. it is
        // handling the very message that changed the settings), so the change is never lost.
        self.reconfigure.notify_one();
    }

    pub fn settings(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    pub fn set_status(&self, f: impl FnOnce(&mut Status)) {
        f(&mut self.status.lock().unwrap());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_stay_stable() {
        let mut s = Settings {
            virtual_displays: 3,
            ..Default::default()
        };
        assert_eq!(s.slots(), vec![1, 2, 3]);
        s.remove_slot(2);
        assert_eq!(s.slots(), vec![1, 3]);
        assert!(s.add_slot());
        assert_eq!(s.slots(), vec![1, 2, 3]);
        s.set_count(1);
        assert_eq!(s.slots(), vec![1]);
        s.set_count(MAX_VIRTUAL + 3);
        assert_eq!(s.slots().len(), MAX_VIRTUAL);
        assert!(!s.add_slot());
    }
}

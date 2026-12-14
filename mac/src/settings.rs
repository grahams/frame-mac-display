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
    /// Off: not on the network at all (no Bonjour, no connections) until turned on again.
    pub enabled: bool,
    /// Mouse into VR: the cursor can leave a screen's outer edge and become a dot in VR.
    pub mouse_escape: bool,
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
            enabled: true,
            mouse_escape: false,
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

/// Stream quality choices: (label, Mbit/s per display).
pub const QUALITY: [(&str, u32); 3] = [
    ("Standard (20 Mbit/s)", 20),
    ("High (40 Mbit/s)", 40),
    ("Maximum (80 Mbit/s)", 80),
];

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

    /// The settings as the headset's menu shows them.
    pub fn for_headset(&self) -> proto::HostSettings {
        proto::HostSettings {
            mirror: self.mirror_main,
            virtual_count: self.slots().len() as u32,
            max_virtual: MAX_VIRTUAL as u32,
            resolutions: Resolution::PRESETS.iter().map(Resolution::label).collect(),
            resolution: Resolution::PRESETS
                .iter()
                .position(|r| *r == self.resolution)
                .unwrap_or(0) as u32,
            qualities: QUALITY.iter().map(|q| q.0.to_string()).collect(),
            quality: QUALITY
                .iter()
                .position(|q| q.1 == self.bitrate_mbps)
                .unwrap_or(1) as u32,
            mouse_escape: self.mouse_escape,
        }
    }

    /// A change from the headset's menu. True if anything changed.
    pub fn apply(&mut self, c: &proto::SettingChange) -> bool {
        use proto::SettingChange as C;
        let before = self.for_headset();
        match *c {
            C::Mirror(on) => self.mirror_main = on,
            C::VirtualCount(n) => self.set_count(n as usize),
            C::Resolution(i) => {
                if let Some(r) = Resolution::PRESETS.get(i as usize) {
                    self.resolution = *r;
                }
            }
            C::Quality(i) => {
                if let Some(q) = QUALITY.get(i as usize) {
                    self.bitrate_mbps = q.1;
                }
            }
            C::MouseEscape(on) => self.mouse_escape = on,
        }
        self.for_headset() != before
    }

    /// Use exactly these virtual displays (a session picked in the headset). True if anything
    /// changed.
    pub fn set_layout(&mut self, slots: &[u32], portrait: &[u32]) -> bool {
        let mut v: Vec<u32> = slots
            .iter()
            .copied()
            .filter(|&s| s >= 1)
            .take(MAX_VIRTUAL)
            .collect();
        v.sort_unstable();
        v.dedup();
        let mut p: Vec<u32> = portrait.iter().copied().filter(|s| v.contains(s)).collect();
        p.sort_unstable();
        p.dedup();
        let mut now = self.portrait.clone();
        now.sort_unstable();
        if self.slots() == v && now == p {
            return false;
        }
        self.set_slots(v);
        self.portrait = p;
        true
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
    /// The headset's sessions (names), and the one in use.
    pub sessions: Vec<String>,
    pub active_session: Option<u32>,
    /// The Mac's own screens are dark (its display is in the headset).
    pub headset_only: bool,
}

/// State shared by the host thread and the menu bar.
pub struct App {
    pub settings: Mutex<Settings>,
    pub status: Mutex<Status>,
    /// Signalled when settings change: the current session restarts with them.
    pub reconfigure: Notify,
    /// Signalled when Frame Display is turned on or off.
    pub power: Notify,
    /// A session picked in the menu (None: a new one), for the headset.
    pub pick: Mutex<Option<Option<u32>>>,
    pub picked: Notify,
}

impl App {
    pub fn new() -> Arc<Self> {
        Arc::new(App {
            settings: Mutex::new(Settings::load()),
            status: Mutex::new(Status::default()),
            reconfigure: Notify::new(),
            power: Notify::new(),
            pick: Mutex::new(None),
            picked: Notify::new(),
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

    /// Change a setting that doesn't need the stream restarted.
    pub fn update_settings_quietly(&self, f: impl FnOnce(&mut Settings)) {
        let mut s = self.settings.lock().unwrap();
        f(&mut s);
        s.save();
    }

    /// Turn Frame Display on or off (remembered).
    pub fn set_enabled(&self, on: bool) {
        let mut s = self.settings.lock().unwrap();
        s.enabled = on;
        s.save();
        drop(s);
        self.power.notify_one();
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
    fn headset_setting_changes() {
        let mut s = Settings::default();
        let h = s.for_headset();
        assert_eq!(h.resolutions.len(), Resolution::PRESETS.len());
        assert!(
            !s.apply(&proto::SettingChange::Mirror(h.mirror)),
            "no change"
        );
        assert!(s.apply(&proto::SettingChange::Quality(2)));
        assert_eq!(s.bitrate_mbps, 80);
        assert!(s.apply(&proto::SettingChange::VirtualCount(4)));
        assert_eq!(s.slots().len(), 4);
        assert!(s.apply(&proto::SettingChange::Resolution(1)));
        assert_eq!(s.for_headset().resolution, 1);
    }

    #[test]
    fn session_layout_is_applied_exactly() {
        let mut s = Settings::default();
        assert!(s.set_layout(&[3, 1, 3], &[3, 5]));
        assert_eq!(s.slots(), vec![1, 3]);
        assert_eq!(s.portrait, vec![3]); // 5 isn't a display in this layout
        assert!(!s.set_layout(&[1, 3], &[3]), "same layout: nothing to do");
        assert!(s.set_layout(&[], &[]));
        assert!(s.slots().is_empty());
    }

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

//! Taking the headset off: after a while off, the app disconnects (the Mac's virtual displays
//! go and its own screens come back); putting it on again reconnects.

use std::time::{Duration, Instant};

use anyhow::Result;

use crate::openvr::Vr;

/// Off this long before the displays go (a quick lift to rub your eyes doesn't count).
pub const OFF_FOR: Duration = Duration::from_secs(10);

/// Is the headset on someone's head? None: SteamVR doesn't know.
/// Activity levels: 1 in use (worn); 0 idle, 2 in-use timeout, 3 standby, 4 idle timeout.
pub fn worn(level: i32) -> Option<bool> {
    match level {
        1 => Some(true),
        0 | 2 | 3 | 4 => Some(false),
        _ => None,
    }
}

#[derive(Debug, PartialEq)]
pub enum Change {
    /// Off for OFF_FOR: disconnect.
    Away,
    /// Worn again after an Away: reconnect.
    Back,
}

/// Times how long the headset has been off.
#[derive(Default)]
pub struct AwayTimer {
    off_since: Option<Instant>,
    away: bool,
}

impl AwayTimer {
    /// `connected`: the app is connected (or connecting) to a Mac; only then is there
    /// anything to turn off.
    pub fn update(&mut self, worn: Option<bool>, connected: bool, now: Instant) -> Option<Change> {
        match worn {
            Some(true) => {
                self.off_since = None;
                if std::mem::take(&mut self.away) {
                    return Some(Change::Back);
                }
            }
            Some(false) => {
                let since = *self.off_since.get_or_insert(now);
                if connected && !self.away && now.duration_since(since) >= OFF_FOR {
                    self.away = true;
                    return Some(Change::Away);
                }
            }
            None => {}
        }
        None
    }

    /// Connected or disconnected by hand (or the setting turned off): don't reconnect by
    /// itself.
    pub fn forget(&mut self) {
        self.away = false;
    }
}

/// `frame-display headset`: print the headset's activity level once a second for 60 s (to see
/// what taking it off and putting it on reports). Read-only.
pub fn probe() -> Result<()> {
    let vr = Vr::init_overlay()?;
    let start = Instant::now();
    let mut last = i32::MIN;
    while start.elapsed() < Duration::from_secs(60) {
        let l = vr.hmd_activity();
        if l != last {
            println!(
                "{:5.1}s  level {l}  worn: {:?}",
                start.elapsed().as_secs_f32(),
                worn(l)
            );
            last = l;
        }
        vr.poll_quit();
        std::thread::sleep(Duration::from_millis(250));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ten_seconds_off_then_back_on() {
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let mut a = AwayTimer::default();
        assert_eq!(a.update(Some(true), true, s(0)), None);
        assert_eq!(a.update(Some(false), true, s(1)), None);
        assert_eq!(a.update(Some(false), true, s(10)), None, "only 9 s off");
        assert_eq!(a.update(Some(false), true, s(11)), Some(Change::Away));
        assert_eq!(a.update(Some(false), true, s(30)), None, "once");
        assert_eq!(a.update(Some(true), false, s(31)), Some(Change::Back));
        assert_eq!(a.update(Some(true), true, s(32)), None);
    }

    #[test]
    fn a_short_lift_does_nothing() {
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let mut a = AwayTimer::default();
        a.update(Some(false), true, s(0));
        assert_eq!(a.update(Some(true), true, s(5)), None);
        assert_eq!(a.update(Some(false), true, s(6)), None);
        assert_eq!(
            a.update(Some(false), true, s(15)),
            None,
            "the timer started again"
        );
        assert_eq!(a.update(Some(false), true, s(16)), Some(Change::Away));
    }

    #[test]
    fn nothing_when_not_connected_or_forgotten() {
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let mut a = AwayTimer::default();
        a.update(Some(false), false, s(0));
        assert_eq!(a.update(Some(false), false, s(20)), None, "not connected");
        assert_eq!(a.update(Some(false), true, s(21)), Some(Change::Away));
        a.forget();
        assert_eq!(
            a.update(Some(true), false, s(22)),
            None,
            "disconnected by hand"
        );
        assert_eq!(a.update(None, true, s(23)), None);
    }
}

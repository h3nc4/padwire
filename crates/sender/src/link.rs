//! Keeps one DS4 open across disconnects and applies feedback with its time to live.

use std::io;
use std::os::fd::BorrowedFd;
use std::time::Duration;

use padwire_time::{Clock, Instant};

use crate::discover::{self, Paths};
use crate::pad::Pad;
use crate::state::{Caps, PadState};
use crate::sys;

/// How often a missing pad is looked for again.
pub const RESCAN: Duration = Duration::from_secs(1);
/// How often the battery is reread from sysfs.
pub const BATTERY: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Connected(Caps),
    /// One or more evdev frames changed the state.
    Frame,
    /// The pad's nodes were removed, and `state` is neutral until it is found again.
    Disconnected,
}

/// Rumble and lightbar as the receiver last asked for them, with the instant the rumble stops.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Feedback {
    pub large: u8,
    pub small: u8,
    pub rgb: Option<[u8; 3]>,
    pub expires: Option<Instant>,
}

impl Feedback {
    /// The motors to drive at `now`, which are off once the time to live has run out.
    pub fn motors(&self, now: Instant) -> (u8, u8) {
        match self.expires {
            Some(t) if now < t => (self.large, self.small),
            _ => (0, 0),
        }
    }
}

pub struct PadLink<C: Clock> {
    paths: Paths,
    clock: C,
    pad: Option<Pad>,
    next_scan: Instant,
    next_battery: Instant,
    feedback: Feedback,
    scans: u32,
}

impl<C: Clock> PadLink<C> {
    pub fn new(paths: Paths, clock: C) -> Self {
        let now = clock.now();
        Self {
            paths,
            clock,
            pad: None,
            next_scan: now,
            next_battery: now + BATTERY,
            feedback: Feedback::default(),
            scans: 0,
        }
    }

    pub fn caps(&self) -> Option<Caps> {
        self.pad.as_ref().map(Pad::caps)
    }

    pub fn state(&self) -> PadState {
        self.pad.as_ref().map_or(PadState::NEUTRAL, Pad::state)
    }

    /// The fds to add to the caller's own `poll` for `POLLIN`.
    pub fn fds(&self) -> Vec<BorrowedFd<'_>> {
        self.pad.as_ref().map_or_else(Vec::new, Pad::fds)
    }

    /// The clock time by which `service` has to run again, for a rescan, a rumble stop or a battery read.
    pub fn deadline(&self) -> Instant {
        let mut due = if self.pad.is_some() {
            self.next_battery
        } else {
            self.next_scan
        };
        if let Some(t) = self.feedback.expires.filter(|_| self.pad.is_some()) {
            due = due.min(t);
        }
        due
    }

    /// Grabs or releases the open pad's nodes. A pad opened later starts released.
    pub fn set_grab(&mut self, on: bool) -> io::Result<()> {
        self.pad.as_mut().map_or(Ok(()), |p| p.set_grab(on))
    }

    /// Applies the newest feedback, with the time to live counted from now.
    pub fn feedback(
        &mut self,
        large: u8,
        small: u8,
        rgb: [u8; 3],
        ttl: Duration,
    ) -> io::Result<()> {
        let now = self.clock.now();
        let rgb_changed = self.feedback.rgb != Some(rgb);
        self.feedback = Feedback {
            large,
            small,
            rgb: Some(rgb),
            expires: Some(now + ttl),
        };
        let Some(pad) = self.pad.as_mut() else {
            return Ok(());
        };
        let (l, s) = self.feedback.motors(now);
        pad.set_rumble(l, s)?;
        if rgb_changed {
            pad.set_lightbar(rgb)?;
        }
        Ok(())
    }

    /// Reads the pad or rescans for it, and stops rumble whose time to live has run out, all without blocking.
    pub fn service(&mut self) -> Vec<Change> {
        let mut changes = Vec::new();
        let now = self.clock.now();
        if let Some(pad) = self.pad.as_mut() {
            match pad.read() {
                Ok(0) => {}
                Ok(_) => changes.push(Change::Frame),
                Err(_) => {
                    self.pad = None;
                    self.next_scan = now + RESCAN;
                    changes.push(Change::Disconnected);
                }
            }
        } else if now >= self.next_scan {
            self.scans += 1;
            self.next_scan = now + RESCAN;
            if let Some(pad) = discover::find(&self.paths)
                .first()
                .and_then(|d| Pad::open(d).ok())
            {
                self.next_battery = now + BATTERY;
                changes.push(Change::Connected(pad.caps()));
                self.pad = Some(pad);
                self.restore(now);
            }
        }
        if let Some(pad) = self.pad.as_mut() {
            let (l, s) = self.feedback.motors(now);
            if self.feedback.expires.is_some_and(|t| now >= t) {
                self.feedback.expires = None;
            }
            let _ = pad.set_rumble(l, s);
            if now >= self.next_battery {
                pad.refresh_battery();
                self.next_battery = now + BATTERY;
            }
        }
        changes
    }

    fn restore(&mut self, now: Instant) {
        let Some(pad) = self.pad.as_mut() else {
            return;
        };
        if let Some(rgb) = self.feedback.rgb {
            let _ = pad.set_lightbar(rgb);
        }
        let (l, s) = self.feedback.motors(now);
        let _ = pad.set_rumble(l, s);
    }

    /// Blocks on the pad's fds until one is readable or `deadline` passes, capped at `max`, for callers without their own loop.
    pub fn wait(&self, max: Duration) -> io::Result<()> {
        let left = self
            .deadline()
            .saturating_duration_since(self.clock.now())
            .min(max);
        let ms = i32::try_from(left.as_millis()).unwrap_or(i32::MAX);
        sys::poll(&self.fds(), ms).map(|_| ())
    }

    #[cfg(test)]
    fn scans(&self) -> u32 {
        self.scans
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use padwire_time::FakeClock;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn rumble_stops_at_its_time_to_live() {
        let f = Feedback {
            large: 200,
            small: 50,
            rgb: None,
            expires: Some(Instant::ZERO + 150 * MS),
        };
        let at = |ms: u32| Instant::ZERO + ms * MS;
        assert_eq!(f.motors(at(0)), (200, 50));
        assert_eq!(f.motors(at(149)), (200, 50));
        assert_eq!(f.motors(at(150)), (0, 0));
        assert_eq!(Feedback::default().motors(at(0)), (0, 0));
    }

    #[test]
    fn rescans_once_a_second_while_absent() {
        let clock = FakeClock::default();
        let paths = Paths {
            sys: std::env::temp_dir().join("padwire-no-such-sysfs"),
            dev_input: std::env::temp_dir().join("padwire-no-such-dev"),
        };
        let mut link = PadLink::new(paths, &clock);
        assert!(link.service().is_empty());
        assert_eq!(link.scans(), 1);
        assert_eq!(link.deadline(), Instant::ZERO + RESCAN);
        clock.advance(999 * MS);
        link.service();
        assert_eq!(link.scans(), 1);
        clock.advance(MS);
        link.service();
        assert_eq!(link.scans(), 2);
        assert_eq!(link.state(), PadState::NEUTRAL);
    }

    #[test]
    fn feedback_without_a_pad_is_kept_for_later() {
        let clock = FakeClock::default();
        let mut link = PadLink::new(
            Paths {
                sys: "/nonexistent".into(),
                dev_input: "/nonexistent".into(),
            },
            &clock,
        );
        link.feedback(10, 20, [1, 2, 3], 150 * MS).unwrap();
        assert_eq!(link.feedback.rgb, Some([1, 2, 3]));
        assert_eq!(link.feedback.motors(clock.now()), (10, 20));
        clock.advance(150 * MS);
        assert_eq!(link.feedback.motors(clock.now()), (0, 0));
    }
}

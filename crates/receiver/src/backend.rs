//! The interface the receiver loop drives, whichever backend is behind it.

use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use padwire_time::Instant;

use crate::state::{Feedback, PadKind, PadState};

/// Receives each change in rumble or lightbar, on whichever thread the backend learns of it.
pub type FeedbackSink = Arc<dyn Fn(Feedback) + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    NotPlugged,
    /// `vigem_connect` did not find a ViGEmBus device, so the driver is not installed.
    BusNotFound,
    /// A ViGEmClient call failed with this `VIGEM_ERROR`.
    Vigem(u32),
    /// `vigem_alloc` or a target allocation returned null.
    OutOfMemory,
    /// The null backend could not write its log.
    Io(std::io::ErrorKind),
    /// `XInputSetState` failed with this Win32 error.
    Xinput(u32),
    /// No single XInput slot reads the state last sent to the Xbox 360 pad, so the probe cannot tell which is its own.
    SlotUnknown,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotPlugged => write!(f, "no virtual pad is plugged in"),
            Self::BusNotFound => write!(
                f,
                "ViGEmBus is not installed, install it with `winget install ViGEm.ViGEmBus` and start the receiver again"
            ),
            Self::Vigem(code) => write!(f, "ViGEm error 0x{code:08X}"),
            Self::OutOfMemory => write!(f, "ViGEm allocation failed"),
            Self::Io(kind) => write!(f, "log write failed: {kind}"),
            Self::Xinput(code) => write!(f, "XInputSetState error {code}"),
            Self::SlotUnknown => write!(f, "no single XInput slot reads this pad's state"),
        }
    }
}

impl std::error::Error for Error {}

/// A virtual pad the receiver plugs in, feeds and unplugs.
pub trait Backend {
    /// Plugs in a pad of this kind, unplugging the current one first.
    fn plug(&mut self, kind: PadKind) -> Result<(), Error>;

    fn unplug(&mut self);

    fn plugged(&self) -> Option<PadKind>;

    fn submit(&mut self, state: &PadState) -> Result<(), Error>;

    /// Runs whatever timer is due, so far the DS4 report repeat.
    fn tick(&mut self) -> Result<(), Error>;

    /// When `tick` next has work, or `None` while no timer runs.
    fn deadline(&self) -> Option<Instant>;

    /// Turns both motors fully on or off the way a game would, for `--latency-probe`.
    fn probe_rumble(&mut self, on: bool) -> Result<(), Error>;
}

/// Hands deduplicated feedback to the sink, from the current pad only.
pub struct FeedbackHub {
    sink: FeedbackSink,
    current: AtomicUsize,
    last: Mutex<Option<Feedback>>,
}

impl FeedbackHub {
    /// No pad has this id. A fresh hub drops everything until `start`.
    const NONE: usize = 0;

    pub fn new(sink: FeedbackSink) -> Self {
        Self {
            sink,
            current: AtomicUsize::new(Self::NONE),
            last: Mutex::new(None),
        }
    }

    /// Accepts feedback from the pad with this non-zero id from now on, and forgets the last value.
    pub fn start(&self, pad: usize) {
        *self.last.lock().unwrap_or_else(PoisonError::into_inner) = None;
        self.current.store(pad, Ordering::SeqCst);
    }

    pub fn stop(&self) {
        self.current.store(Self::NONE, Ordering::SeqCst);
    }

    /// Passes feedback on when it comes from the current pad and differs from the last value passed.
    pub fn offer(&self, pad: usize, fb: Feedback) {
        if pad == Self::NONE || self.current.load(Ordering::SeqCst) != pad {
            return;
        }
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if *last != Some(fb) {
            *last = Some(fb);
            (self.sink)(fb);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hub() -> (FeedbackHub, Arc<Mutex<Vec<Feedback>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = Arc::clone(&seen);
        let hub = FeedbackHub::new(Arc::new(move |fb| s.lock().unwrap().push(fb)));
        (hub, seen)
    }

    #[test]
    fn duplicates_and_other_pads_are_dropped() {
        let (hub, seen) = hub();
        let a = Feedback {
            large: 1,
            ..Feedback::default()
        };
        hub.offer(7, a);
        hub.start(7);
        hub.offer(7, a);
        hub.offer(7, a);
        hub.offer(8, Feedback::default());
        hub.offer(7, Feedback::default());
        hub.stop();
        hub.offer(7, a);
        assert_eq!(*seen.lock().unwrap(), [a, Feedback::default()]);
    }

    #[test]
    fn a_missing_bus_names_its_install() {
        let msg = Error::BusNotFound.to_string();
        assert!(msg.contains("ViGEmBus"), "{msg}");
        assert!(msg.contains("winget install ViGEm.ViGEmBus"), "{msg}");
    }

    #[test]
    fn a_new_pad_repeats_the_first_value() {
        let (hub, seen) = hub();
        hub.start(1);
        hub.offer(1, Feedback::default());
        hub.start(2);
        hub.offer(2, Feedback::default());
        assert_eq!(seen.lock().unwrap().len(), 2);
    }
}

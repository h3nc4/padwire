//! The force feedback a client sent to the pad node, kept for a test to read back.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfKind {
    /// `EVIOCSFF` stored a rumble effect.
    Upload {
        effect: i16,
        strong: u16,
        weak: u16,
        length_ms: u16,
        delay_ms: u16,
    },
    /// An `EV_FF` write started the effect `count` times.
    Play {
        effect: i16,
        count: i32,
    },
    /// An `EV_FF` write with value 0 stopped it.
    Stop {
        effect: i16,
    },
    /// `EVIOCRMFF` removed it, or the client closed the node.
    Erase {
        effect: i16,
    },
    Gain {
        value: i32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FfEvent {
    /// `CLOCK_MONOTONIC` in microseconds.
    pub t_us: u64,
    pub kind: FfKind,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Motors {
    pub strong: u16,
    pub weak: u16,
}

#[derive(Default)]
struct Inner {
    queue: VecDeque<FfEvent>,
    effects: HashMap<i16, Motors>,
    playing: HashMap<i16, bool>,
}

/// A shared handle on the feedback log, cheap to clone into another thread.
#[derive(Clone, Default)]
pub struct Feedback {
    inner: Arc<(Mutex<Inner>, Condvar)>,
}

impl Feedback {
    pub(crate) fn record(&self, event: FfEvent) {
        let (lock, cvar) = &*self.inner;
        let mut inner = lock.lock().unwrap_or_else(|e| e.into_inner());
        match event.kind {
            FfKind::Upload {
                effect,
                strong,
                weak,
                ..
            } => {
                inner.effects.insert(effect, Motors { strong, weak });
            }
            FfKind::Play { effect, count } => {
                inner.playing.insert(effect, count > 0);
            }
            FfKind::Stop { effect } => {
                inner.playing.insert(effect, false);
            }
            FfKind::Erase { effect } => {
                inner.effects.remove(&effect);
                inner.playing.remove(&effect);
            }
            FfKind::Gain { .. } => {}
        }
        inner.queue.push_back(event);
        cvar.notify_all();
    }

    /// Takes the next event, waiting up to `timeout` for one to arrive.
    pub fn next(&self, timeout: Duration) -> Option<FfEvent> {
        let (lock, cvar) = &*self.inner;
        let deadline = Instant::now() + timeout;
        let mut inner = lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(event) = inner.queue.pop_front() {
                return Some(event);
            }
            let left = deadline.checked_duration_since(Instant::now())?;
            inner = cvar
                .wait_timeout(inner, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    pub fn drain(&self) -> Vec<FfEvent> {
        let mut inner = self.inner.0.lock().unwrap_or_else(|e| e.into_inner());
        inner.queue.drain(..).collect()
    }

    /// The strongest magnitude of each motor over the effects playing now.
    pub fn motors(&self) -> Motors {
        let inner = self.inner.0.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .playing
            .iter()
            .filter(|(_, on)| **on)
            .filter_map(|(id, _)| inner.effects.get(id))
            .fold(Motors::default(), |acc, m| Motors {
                strong: acc.strong.max(m.strong),
                weak: acc.weak.max(m.weak),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(kind: FfKind) -> FfEvent {
        FfEvent { t_us: 0, kind }
    }

    #[test]
    fn motors_follow_play_and_stop() {
        let fb = Feedback::default();
        let upload = |effect, strong, weak| FfKind::Upload {
            effect,
            strong,
            weak,
            length_ms: 0,
            delay_ms: 0,
        };
        fb.record(at(upload(0, 1000, 10)));
        fb.record(at(upload(1, 500, 2000)));
        assert_eq!(fb.motors(), Motors::default());
        fb.record(at(FfKind::Play {
            effect: 0,
            count: 1,
        }));
        fb.record(at(FfKind::Play {
            effect: 1,
            count: 1,
        }));
        assert_eq!(
            fb.motors(),
            Motors {
                strong: 1000,
                weak: 2000
            }
        );
        fb.record(at(FfKind::Stop { effect: 1 }));
        assert_eq!(
            fb.motors(),
            Motors {
                strong: 1000,
                weak: 10
            }
        );
        fb.record(at(FfKind::Erase { effect: 0 }));
        assert_eq!(fb.motors(), Motors::default());
        assert_eq!(fb.drain().len(), 6);
        assert_eq!(fb.next(Duration::ZERO), None);
    }
}

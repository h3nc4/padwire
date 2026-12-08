//! What became of each feedback's copies. The first to arrive is applied, and every later one is a repeat.
//! The copies are identical on the wire. Only the order they arrive in tells them apart.

use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

use padwire_time::Instant;

use crate::rtt::{Rtt, Summary};

/// How long an applied feedback waits for its repeats, past the next few keepalives that release a held copy.
pub const WINDOW: Duration = Duration::from_secs(5);
/// A round trip or repeat gap from which a feedback gets a `slow` line of its own.
pub const SLOW: Duration = Duration::from_millis(100);
/// Feedbacks kept at once, far above the 100 that feedback every 50 ms gives in [`WINDOW`].
const CAP: usize = 512;

struct Applied {
    seq: u32,
    at: Instant,
    rtt_us: Option<u32>,
    repeats: u32,
    max_gap_us: u32,
}

/// One feedback whose round trip or repeat reached [`SLOW`], logged once its window closes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slow {
    pub seq: u32,
    /// The round trip of the copy applied, or `None` when it gave no sample.
    pub rtt_us: Option<u32>,
    pub repeats: u32,
    /// How long after the applied copy the latest repeat arrived.
    pub gap_us: Option<u32>,
}

/// The copies counted since the last summary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    /// Feedbacks applied, each from the first copy to arrive.
    pub applied: u32,
    /// Repeats of an applied feedback within its window, and how long after it each one arrived.
    pub repeats: Summary,
    /// Feedbacks whose window closed without a repeat.
    pub lone: u32,
    /// Copies of a sequence that was never applied or whose window had closed.
    pub stale: u32,
}

#[derive(Default)]
pub struct Copies {
    open: VecDeque<Applied>,
    applied: u32,
    gaps: Rtt,
    lone: u32,
    stale: u32,
}

fn micros(d: Duration) -> u32 {
    u32::try_from(d.as_micros()).unwrap_or(u32::MAX)
}

impl Copies {
    /// Opens the window of a feedback just applied, and returns a feedback that [`CAP`] closed early.
    pub fn applied(&mut self, seq: u32, at: Instant, rtt_us: Option<u32>) -> Option<Slow> {
        self.applied += 1;
        let evicted = if self.open.len() >= CAP {
            self.open.pop_front().and_then(|a| self.closed(&a))
        } else {
            None
        };
        self.open.push_back(Applied {
            seq,
            at,
            rtt_us,
            repeats: 0,
            max_gap_us: 0,
        });
        evicted
    }

    /// Counts a copy of a sequence that is not newer than the last one applied.
    pub fn repeat(&mut self, seq: u32, at: Instant) {
        let Some(a) = self.open.iter_mut().rev().find(|a| a.seq == seq) else {
            self.stale += 1;
            return;
        };
        let gap = micros(at.saturating_duration_since(a.at));
        a.repeats += 1;
        a.max_gap_us = a.max_gap_us.max(gap);
        self.gaps.record(gap);
    }

    /// Closes every window that ended by `now`, returning the slow feedbacks among them.
    pub fn close(&mut self, now: Instant) -> Vec<Slow> {
        let mut slow = Vec::new();
        while let Some(a) = self.open.front()
            && now >= a.at + WINDOW
        {
            let a = self.open.pop_front().expect("front exists");
            slow.extend(self.closed(&a));
        }
        slow
    }

    /// Closes every window at a new session, since copies under the old key no longer verify.
    pub fn close_all(&mut self) -> Vec<Slow> {
        let open = std::mem::take(&mut self.open);
        open.iter().filter_map(|a| self.closed(a)).collect()
    }

    fn closed(&mut self, a: &Applied) -> Option<Slow> {
        if a.repeats == 0 {
            self.lone += 1;
        }
        let slow = micros(SLOW);
        (a.rtt_us.is_some_and(|r| r >= slow) || a.max_gap_us >= slow).then_some(Slow {
            seq: a.seq,
            rtt_us: a.rtt_us,
            repeats: a.repeats,
            gap_us: (a.repeats > 0).then_some(a.max_gap_us),
        })
    }

    pub fn take(&mut self) -> Tally {
        Tally {
            applied: std::mem::take(&mut self.applied),
            repeats: self.gaps.take(),
            lone: std::mem::take(&mut self.lone),
            stale: std::mem::take(&mut self.stale),
        }
    }
}

impl fmt::Display for Tally {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "fb={} rep={}", self.applied, self.repeats.count)?;
        if self.repeats.count > 0 {
            write!(
                f,
                " gap_p50_us={} gap_max_us={}",
                self.repeats.p50_us, self.repeats.max_us
            )?;
        }
        write!(f, " lone={} stale={}", self.lone, self.stale)
    }
}

impl fmt::Display for Slow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "slow seq={}", self.seq)?;
        match self.rtt_us {
            Some(r) => write!(f, " rtt_us={r}")?,
            None => write!(f, " rtt_us=-")?,
        }
        write!(f, " rep={}", self.repeats)?;
        match self.gap_us {
            Some(g) => write!(f, " gap_us={g}"),
            None => write!(f, " gap_us=-"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    fn at(ms: u64) -> Instant {
        Instant::ZERO + MS * u32::try_from(ms).unwrap()
    }

    #[test]
    fn repeats_are_timed_from_the_copy_applied() {
        let mut c = Copies::default();
        assert_eq!(c.applied(1, at(0), Some(800)), None);
        c.repeat(1, at(8));
        c.applied(2, at(1000), Some(900));
        c.repeat(2, at(1017));
        c.applied(3, at(2000), Some(700));
        assert!(c.close(at(5999)).is_empty());
        assert!(c.close(at(7000)).is_empty());
        let t = c.take();
        assert_eq!(
            (
                t.applied,
                t.repeats.count,
                t.repeats.max_us,
                t.lone,
                t.stale
            ),
            (3, 2, 17_000, 1, 0)
        );
        assert_eq!(
            t.to_string(),
            "fb=3 rep=2 gap_p50_us=8000 gap_max_us=17000 lone=1 stale=0"
        );
        assert_eq!(c.take().to_string(), "fb=0 rep=0 lone=0 stale=0");
    }

    #[test]
    fn a_repeat_after_a_newer_feedback_still_counts() {
        let mut c = Copies::default();
        c.applied(1, at(0), Some(800));
        c.applied(2, at(50), Some(800));
        c.repeat(1, at(1000));
        let slow = c.close(at(6000));
        assert_eq!(
            slow,
            [Slow {
                seq: 1,
                rtt_us: Some(800),
                repeats: 1,
                gap_us: Some(1_000_000)
            }],
            "a held repeat is slow though the copy applied was not"
        );
        assert_eq!(
            slow[0].to_string(),
            "slow seq=1 rtt_us=800 rep=1 gap_us=1000000"
        );
        let t = c.take();
        assert_eq!((t.repeats.count, t.lone), (1, 1));
    }

    #[test]
    fn both_copies_held_give_a_slow_line_with_a_short_gap() {
        let mut c = Copies::default();
        c.applied(7, at(0), Some(1_002_860));
        c.repeat(7, at(0));
        c.applied(8, at(1000), None);
        assert_eq!(
            c.close(at(10_000))
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["slow seq=7 rtt_us=1002860 rep=1 gap_us=0"]
        );
        c.applied(9, at(20_000), Some(400_000));
        assert_eq!(
            c.close_all()[0].to_string(),
            "slow seq=9 rtt_us=400000 rep=0 gap_us=-"
        );
        assert_eq!(c.take().lone, 2);
    }

    #[test]
    fn copies_outside_any_window_are_stale() {
        let mut c = Copies::default();
        c.repeat(4, at(0));
        c.applied(5, at(0), None);
        c.close(at(5000));
        c.repeat(5, at(5000));
        let t = c.take();
        assert_eq!((t.stale, t.repeats.count, t.lone), (2, 0, 1));
    }

    #[test]
    fn the_cap_closes_the_oldest_window_early() {
        let mut c = Copies::default();
        assert_eq!(c.applied(0, at(0), Some(500_000)), None);
        for seq in 1..CAP {
            c.applied(u32::try_from(seq).unwrap(), at(1), None);
        }
        let evicted = c.applied(9999, at(2), None);
        assert_eq!(evicted.map(|s| s.seq), Some(0));
        c.repeat(0, at(3));
        assert_eq!(c.take().stale, 1);
    }
}

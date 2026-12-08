//! Round-trip samples from feedback's echoed sender time, summarised as p50, p99 and max.

use std::fmt;

/// Samples kept per period, far above the 200 that feedback every 50 ms gives in 10 s.
const CAP: usize = 4096;

#[derive(Clone, Debug, Default)]
pub struct Rtt {
    samples: Vec<u32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub count: usize,
    pub p50_us: u32,
    pub p99_us: u32,
    pub max_us: u32,
}

impl Rtt {
    /// Adds one round trip, dropping a value above 2^31 us, which only a hold time longer than the trip gives.
    pub fn record(&mut self, micros: u32) {
        if micros < 1 << 31 && self.samples.len() < CAP {
            self.samples.push(micros);
        }
    }

    /// Summarises the samples since the last call and starts a new period.
    pub fn take(&mut self) -> Summary {
        let mut s = std::mem::take(&mut self.samples);
        s.sort_unstable();
        let rank = |p: usize| s[(s.len() * p).div_ceil(100).max(1) - 1];
        if s.is_empty() {
            return Summary::default();
        }
        Summary {
            count: s.len(),
            p50_us: rank(50),
            p99_us: rank(99),
            max_us: s[s.len() - 1],
        }
    }
}

impl fmt::Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "rtt n={}", self.count)?;
        if self.count > 0 {
            write!(
                f,
                " p50_us={} p99_us={} max_us={}",
                self.p50_us, self.p99_us, self.max_us
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_rank_percentiles() {
        let mut rtt = Rtt::default();
        for v in (1..=200).rev() {
            rtt.record(v * 10);
        }
        let s = rtt.take();
        assert_eq!(
            s,
            Summary {
                count: 200,
                p50_us: 1000,
                p99_us: 1980,
                max_us: 2000
            }
        );
        assert_eq!(
            s.to_string(),
            "rtt n=200 p50_us=1000 p99_us=1980 max_us=2000"
        );
        assert_eq!(rtt.take().to_string(), "rtt n=0");
    }

    #[test]
    fn one_sample_is_every_percentile() {
        let mut rtt = Rtt::default();
        rtt.record(1234);
        rtt.record(u32::MAX - 5);
        let s = rtt.take();
        assert_eq!(
            (s.count, s.p50_us, s.p99_us, s.max_us),
            (1, 1234, 1234, 1234)
        );
    }
}

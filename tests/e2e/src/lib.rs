//! The end-to-end suite's scripts, log parsing and verdicts, kept apart from the processes so they test on any host.

use std::collections::HashMap;
use std::fmt::Write as _;

/// Scripted states before the rumble phase, one every `STEP_MS`.
pub const ORDERED: u32 = 750;
pub const STEP_MS: u64 = 8;
/// The code of the last scripted state, which the pad keeps while the sender is stopped.
pub const FINAL: u32 = 1000;
pub const RUMBLE_HOLD_MS: u64 = 3000;
pub const NEUTRAL_AFTER_MS: u64 = 500;
/// The feedback time to live from protocol.md, 15 units of 10 ms.
pub const TTL_MS: u64 = 150;
pub const RESUME_MS: u64 = 3000;
/// Slack for real processes on a shared host: scheduling, the pipe to the suite and the `kill` command.
pub const TOLERANCE_MS: u64 = 25;
/// How early a neutral pad may come before 500 ms of silence, for the pipe and the receiver's poll.
pub const EARLY_MS: u64 = 5;
/// How long the script holds PS and Share, past the 2 s after which the sender sends a switch.
pub const CHORD_HOLD_MS: u64 = 2500;
pub const SWITCH_AFTER_MS: u64 = 2000;
/// Room for a switch request lost to netem, or held by a stall, before a retry gets through.
pub const SWITCH_SLACK_MS: u64 = 300;
/// How long a frame may wait at the sender before it goes out, from protocol.md.
pub const FRAME_WAIT_US: u64 = 1000;

/// The network a run crosses, either the loopback alone or a netem preset from testing.md.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Preset {
    pub name: &'static str,
    pub delay_ms: f64,
    pub jitter_ms: f64,
    pub lossless: bool,
    pub stalls: bool,
    pub outage: bool,
}

impl Preset {
    /// The longest one-way delay outside a stall.
    pub fn worst_ms(&self) -> u64 {
        (self.delay_ms + self.jitter_ms).ceil() as u64
    }
}

const fn preset(name: &'static str, delay_ms: f64, jitter_ms: f64) -> Preset {
    Preset {
        name,
        delay_ms,
        jitter_ms,
        lossless: false,
        stalls: false,
        outage: false,
    }
}

pub const DIRECT: Preset = Preset {
    lossless: true,
    ..preset("direct", 0.0, 0.0)
};

pub const PRESETS: [Preset; 5] = [
    Preset {
        lossless: true,
        ..preset("lan", 0.2, 0.1)
    },
    preset("wifi", 3.0, 2.0),
    preset("wifi-bad", 5.0, 20.0),
    Preset {
        stalls: true,
        ..preset("spikes", 3.0, 0.0)
    },
    Preset {
        outage: true,
        ..preset("outage", 0.2, 0.1)
    },
];

pub fn find_preset(name: &str) -> Option<Preset> {
    std::iter::once(DIRECT)
        .chain(PRESETS)
        .find(|p| p.name == name)
}

/// The left stick encodes each state's code, and the right stick stays at 0 so no code reads as neutral.
fn code_fields(k: u32) -> String {
    format!("lx={} ly={}", k & 0xff, k >> 8)
}

/// The ordered states, the touchpad held for the latency probe's rumble, the chord that switches to the DS4, and a final state to stop the sender on.
pub fn run_script() -> String {
    let mut s = String::from("# written by padwire-e2e\n");
    for k in 0..ORDERED {
        let (wait, reset) = if k == 0 {
            (0, " neutral rx=0 ry=0")
        } else {
            (STEP_MS, "")
        };
        let _ = writeln!(s, "{wait} s{k}{reset} {}", code_fields(k));
    }
    let _ = writeln!(s, "{STEP_MS} rumble-on press=touchpad");
    let _ = writeln!(s, "{RUMBLE_HOLD_MS} rumble-off release=touchpad");
    let _ = writeln!(s, "300 chord press=share+ps");
    let _ = writeln!(s, "{CHORD_HOLD_MS} unchord release=share+ps");
    let _ = writeln!(s, "300 final {}", code_fields(FINAL));
    s
}

/// How many press codes the left stick encodes before the latency run reuses them.
const PRESS_CODES: u32 = 1024;
const TOUCHPAD: u32 = 1 << 11;
const SHARE: u32 = 1 << 8;
const PS: u32 = 1 << 10;

/// Presses and releases the touchpad, `half_ms` each, for the closed-loop latency probe.
/// Each press sets its own code, so a state at the receiver identifies the press it came from.
pub fn latency_script(presses: u32, half_ms: u64) -> String {
    let mut s = String::from("# written by padwire-e2e\n0 start neutral rx=0 ry=0\n");
    for i in 0..presses {
        let code = code_fields(i % PRESS_CODES);
        let _ = writeln!(s, "{half_ms} p{i} press=touchpad {code}");
        let _ = writeln!(s, "{half_ms} r{i} release=touchpad");
    }
    s
}

pub fn word<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.split_whitespace()
        .find_map(|w| w.strip_prefix(key)?.strip_prefix('='))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fake {
    Ready {
        pad: String,
        touchpad: String,
        motion: String,
    },
    Step {
        t: u64,
        id: String,
    },
    Play {
        t: u64,
    },
    Stop {
        t: u64,
    },
    Done {
        t: u64,
    },
    Other,
}

pub fn fakepad_line(line: &str) -> Fake {
    let t = || word(line, "t").and_then(|v| v.parse().ok());
    let head = line.split_whitespace().next().unwrap_or("");
    let parsed = match head {
        "ready" => (|| {
            Some(Fake::Ready {
                pad: word(line, "pad")?.to_owned(),
                touchpad: word(line, "touchpad")?.to_owned(),
                motion: word(line, "motion")?.to_owned(),
            })
        })(),
        "state" => t().zip(word(line, "id")).map(|(t, id)| Fake::Step {
            t,
            id: id.to_owned(),
        }),
        "ff-play" => t().map(|t| Fake::Play { t }),
        "ff-stop" => t().map(|t| Fake::Stop { t }),
        "done" => t().map(|t| Fake::Done { t }),
        _ => None,
    };
    parsed.unwrap_or(Fake::Other)
}

/// What one line of the null receiver's JSON says the pad did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pad {
    Plug { ds4: bool },
    Unplug,
    Neutral,
    Code { k: u32, buttons: u32 },
    Unscripted,
}

fn json_int(line: &str, key: &str) -> Option<i64> {
    let at = line.find(&format!("\"{key}\":"))? + key.len() + 3;
    let digits: String = line[at..]
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    digits.parse().ok()
}

pub fn receiver_line(line: &str) -> Pad {
    if line.contains("\"event\":\"plug\"") {
        return Pad::Plug {
            ds4: line.contains("\"pad\":\"ds4\""),
        };
    }
    if line.contains("\"event\":\"unplug\"") {
        return Pad::Unplug;
    }
    if !line.contains("\"event\":\"state\"") {
        return Pad::Unscripted;
    }
    let f = |k| json_int(line, k).unwrap_or(-1);
    let (lx, ly, rx, ry) = (f("lx"), f("ly"), f("rx"), f("ry"));
    let (buttons, l2, r2, hat) = (f("buttons"), f("l2"), f("r2"), f("hat"));
    if [lx, ly, rx, ry] == [128; 4] && [buttons, l2, r2] == [0; 3] && hat == 8 {
        return Pad::Neutral;
    }
    if rx == 0 && ry == 0 && (0..256).contains(&lx) && (0..4).contains(&ly) {
        return Pad::Code {
            k: (ly * 256 + lx) as u32,
            buttons: buttons as u32,
        };
    }
    Pad::Unscripted
}

/// The stale states that the receiver's drop reports count, in its `t_us=` log.
pub fn stale_drops(log: &str) -> u64 {
    log.lines()
        .filter(|l| l.contains(" dropped "))
        .filter_map(|l| word(l, "stale")?.parse::<u64>().ok())
        .sum()
}

/// Datagrams the kernel dropped at the UDP sockets bound to `port` because their buffer was full, from `/proc/net/udp`.
pub fn socket_drops(proc_net_udp: &str, port: u16) -> u64 {
    let local = format!(":{port:04X}");
    proc_net_udp
        .lines()
        .skip(1)
        .filter_map(|l| {
            let fields: Vec<&str> = l.split_whitespace().collect();
            fields.get(1)?.ends_with(&local).then_some(())?;
            fields.last()?.parse::<u64>().ok()
        })
        .sum()
}

/// Microsecond percentiles of a sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stats {
    pub n: usize,
    pub min: u64,
    pub p50: u64,
    pub p90: u64,
    pub p99: u64,
    pub p999: u64,
    pub max: u64,
}

pub fn stats(samples: &[u64]) -> Option<Stats> {
    let mut v = samples.to_vec();
    v.sort_unstable();
    let at = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
    (!v.is_empty()).then(|| Stats {
        n: v.len(),
        min: v[0],
        p50: at(0.5),
        p90: at(0.9),
        p99: at(0.99),
        p999: at(0.999),
        max: v[v.len() - 1],
    })
}

pub fn ms(us: u64) -> String {
    format!("{:.1}", us as f64 / 1000.0)
}

impl std::fmt::Display for Stats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "n={} min={} p50={} p90={} p99={} max={} ms",
            self.n,
            ms(self.min),
            ms(self.p50),
            ms(self.p90),
            ms(self.p99),
            ms(self.max)
        )
    }
}

/// What the suite read from `/proc` at one moment of a run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Held {
    pub t: u64,
    /// Datagrams the receiver's socket dropped so far, from [`socket_drops`].
    pub drops: u64,
    /// Microseconds the sender's main thread has spent runnable without a CPU, from its `schedstat`.
    pub sender_wait: u64,
    /// The same for fakepad's main thread, which stamps each step before it writes it.
    pub fakepad_wait: u64,
}

/// Why a scripted state the receiver never applied is not the receiver's fault, if it is not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Excuse {
    /// The receiver's socket dropped datagrams between the state leaving fakepad and a later one applied.
    Socket,
    /// The sender and fakepad waited for a CPU for as long as the state lasted on the pad, so it went out inside the next.
    Merged,
}

/// Explains a state on the pad from `from` until `until`, which the receiver never applied, by what `held` saw
/// between `from` and `applied`, when the receiver applied a later state.
pub fn excuse(held: &[Held], from: u64, until: u64, applied: u64) -> Option<Excuse> {
    let (drops, wait) = held_between(held, from, applied)?;
    if drops > 0 {
        Some(Excuse::Socket)
    } else if wait + FRAME_WAIT_US >= until - from {
        Some(Excuse::Merged)
    } else {
        None
    }
}

/// The socket's drops and the run-queue wait of the sender and fakepad from the last reading at or before `from` to the first at or
/// after `to`.
fn held_between(held: &[Held], from: u64, to: u64) -> Option<(u64, u64)> {
    let a = held.iter().rfind(|h| h.t <= from)?;
    let b = held.iter().find(|h| h.t >= to)?;
    Some((
        b.drops.saturating_sub(a.drops),
        b.sender_wait.saturating_sub(a.sender_wait) + b.fakepad_wait.saturating_sub(a.fakepad_wait),
    ))
}

/// Everything one run saw, each time in microseconds of `CLOCK_MONOTONIC`.
#[derive(Clone, Debug, Default)]
pub struct Timeline {
    pub steps: Vec<(u64, String)>,
    pub rx: Vec<(u64, Pad)>,
    /// Force feedback on fakepad, true for a play and false for a stop.
    pub ff: Vec<(u64, bool)>,
    pub netem: Vec<(u64, String)>,
    pub held: Vec<Held>,
    /// States the receiver's drop reports count as stale, older than one it had applied.
    pub stale: u64,
    pub sigstop: u64,
    pub sigcont: u64,
    pub kill: u64,
}

#[derive(Debug, Default)]
pub struct Verdict {
    pub notes: Vec<String>,
    pub failures: Vec<String>,
}

impl Verdict {
    fn note(&mut self, s: String) {
        self.notes.push(s);
    }

    fn fail(&mut self, s: String) {
        self.failures.push(s);
    }

    fn within(&mut self, what: &str, us: u64, low_ms: u64, high_ms: u64) {
        let text = format!("{what} {} ms, allowed {low_ms} to {high_ms}", ms(us));
        if us < low_ms * 1000 || us > high_ms * 1000 {
            self.fail(text);
        } else {
            self.note(text);
        }
    }
}

fn step_code(id: &str) -> Option<u32> {
    match id {
        "final" => Some(FINAL),
        _ => id.strip_prefix('s')?.parse().ok(),
    }
}

impl Timeline {
    fn step(&self, id: &str) -> Option<u64> {
        self.steps.iter().find(|(_, s)| s == id).map(|(t, _)| *t)
    }

    fn netem_at(&self, what: &str) -> Vec<u64> {
        self.netem
            .iter()
            .filter(|(_, l)| l.ends_with(what))
            .map(|(t, _)| *t)
            .collect()
    }

    fn last_code_before(&self, t: u64) -> Option<u64> {
        self.rx
            .iter()
            .filter(|(at, p)| *at < t && matches!(p, Pad::Code { .. }))
            .map(|(at, _)| *at)
            .next_back()
    }

    pub fn verdict(&self, preset: &Preset) -> Verdict {
        let mut v = Verdict::default();
        self.check_states(preset, &mut v);
        self.check_neutral(preset, &mut v);
        self.check_rumble(preset, &mut v);
        self.check_switch(preset, &mut v);
        v
    }

    fn check_switch(&self, preset: &Preset, v: &mut Verdict) {
        let Some(chord) = self.step("chord") else {
            v.fail("fakepad never held the chord".into());
            return;
        };
        let plugs: Vec<(u64, bool)> = self
            .rx
            .iter()
            .filter_map(|(t, p)| match p {
                Pad::Plug { ds4 } if *t > chord => Some((*t, *ds4)),
                _ => None,
            })
            .collect();
        match plugs.as_slice() {
            [(t, true)] => v.within(
                "chord to a plugged DS4",
                t - chord,
                SWITCH_AFTER_MS,
                SWITCH_AFTER_MS + SWITCH_SLACK_MS + preset.worst_ms() + TOLERANCE_MS,
            ),
            _ => v.fail(format!(
                "expected one DS4 plugged after the chord, got {plugs:?}"
            )),
        }
        let both = self
            .rx
            .iter()
            .filter(|(_, p)| matches!(p, Pad::Code { buttons, .. } if buttons & (SHARE | PS) == SHARE | PS))
            .count();
        if both > 0 {
            v.fail(format!("{both} states pressed PS beside Share"));
        }
    }

    fn check_states(&self, preset: &Preset, v: &mut Verdict) {
        let scripted: HashMap<u32, u64> = self
            .steps
            .iter()
            .filter_map(|(t, id)| Some((step_code(id)?, *t)))
            .collect();
        let mut first: HashMap<u32, u64> = HashMap::new();
        let (mut newest, mut older, mut unscripted) = (None, 0, 0);
        for (t, pad) in &self.rx {
            match *pad {
                Pad::Code { k, .. } if scripted.contains_key(&k) => {
                    first.entry(k).or_insert(*t);
                    if newest.is_some_and(|n| k < n) {
                        older += 1;
                    }
                    newest = newest.max(Some(k));
                }
                Pad::Code { .. } | Pad::Unscripted => unscripted += 1,
                _ => {}
            }
        }
        if older > 0 {
            v.fail(format!("{older} states older than one already applied"));
        }
        if unscripted > 0 {
            v.fail(format!("{unscripted} states that no step scripted"));
        }
        let seen = format!(
            "{} of {} scripted states applied, in order",
            first.len(),
            scripted.len()
        );
        let (socket, merged, mut unexplained) = self.missing(&first);
        // Jitter reorders a burst, and the receiver drops the older state as protocol.md says.
        let reordered = unexplained.len().min(self.stale as usize);
        unexplained.drain(..reordered);
        if scripted.is_empty() {
            v.fail(seen);
        } else if preset.lossless && !unexplained.is_empty() {
            v.fail(format!(
                "{seen}, missing for no reason seen: {}",
                unexplained.join(", ")
            ));
        } else {
            v.note(seen);
        }
        if preset.lossless && socket + merged + reordered > 0 {
            v.note(format!(
                "{socket} of the missing states were dropped at the receiver's socket, {merged} merged into the next \
                 while the sender or fakepad waited for a CPU, and {reordered} arrived behind a newer one"
            ));
        }
        let lag: Vec<u64> = first
            .iter()
            .map(|(k, t)| t.saturating_sub(scripted[k]))
            .collect();
        if let Some(s) = stats(&lag) {
            v.note(format!("step to applied state {s}"));
        }
        if preset.stalls {
            let stalls = self.netem_at("stall start").len();
            let ran: Vec<(u64, Pad)> = self
                .rx
                .iter()
                .filter(|(t, _)| *t < self.kill)
                .copied()
                .collect();
            let gap = ran.windows(2).map(|w| w[1].0 - w[0].0).max().unwrap_or(0);
            v.note(format!(
                "{stalls} stalls, longest gap between states {} ms",
                ms(gap)
            ));
        }
    }

    /// Sorts the scripted steps the receiver never applied into lost at its socket, merged at the sender, and the rest.
    fn missing(&self, first: &HashMap<u32, u64>) -> (usize, usize, Vec<String>) {
        let steps: Vec<(u64, u32)> = self
            .steps
            .iter()
            .filter_map(|(t, id)| Some((*t, step_code(id)?)))
            .collect();
        let mut out = (0, 0, Vec::new());
        for (i, (from, k)) in steps.iter().enumerate() {
            if first.contains_key(k) {
                continue;
            }
            let until = steps.get(i + 1).map_or(u64::MAX, |s| s.0);
            let applied = steps[i + 1..]
                .iter()
                .find_map(|(_, k)| first.get(k).copied());
            match applied.and_then(|a| excuse(&self.held, *from, until, a)) {
                Some(Excuse::Socket) => out.0 += 1,
                Some(Excuse::Merged) => out.1 += 1,
                None => {
                    let to = applied.unwrap_or(u64::MAX);
                    let read = held_between(&self.held, *from, to).map_or_else(
                        || "no readings around it".to_owned(),
                        |(_, wait)| {
                            format!("the sender and fakepad waited {} ms for a CPU", ms(wait))
                        },
                    );
                    out.2.push(format!(
                        "s{k} lasted {} ms on the pad and {read}",
                        ms(until.saturating_sub(*from))
                    ));
                }
            }
        }
        out
    }

    fn check_neutral(&self, preset: &Preset, v: &mut Verdict) {
        let start = self
            .rx
            .iter()
            .position(|(_, p)| matches!(p, Pad::Code { .. }))
            .unwrap_or(self.rx.len());
        let neutrals: Vec<u64> = self.rx[start..]
            .iter()
            .filter(|(_, p)| *p == Pad::Neutral)
            .map(|(t, _)| *t)
            .collect();
        let (early, late): (Vec<u64>, Vec<u64>) = neutrals.iter().partition(|t| **t < self.kill);
        let after_silence = |v: &mut Verdict, what: &str, n: u64| match self.last_code_before(n) {
            Some(last) => v.within(
                &format!("{what}, neutral after the last state"),
                n - last,
                NEUTRAL_AFTER_MS - EARLY_MS,
                NEUTRAL_AFTER_MS + TOLERANCE_MS,
            ),
            None => v.fail(format!("{what}, neutral with no state before it")),
        };
        match late.first() {
            Some(&n) => {
                v.within(
                    "sender stopped, neutral after the stop",
                    n - self.kill,
                    0,
                    NEUTRAL_AFTER_MS + preset.worst_ms() + TOLERANCE_MS,
                );
                after_silence(v, "sender stopped", n);
            }
            None => v.fail("no neutral pad after the sender stopped".into()),
        }
        if !preset.outage {
            if !early.is_empty() {
                v.fail(format!("{} neutral pads while the sender ran", early.len()));
            }
            return;
        }
        let (Some(&on), Some(&off)) = (
            self.netem_at("blackhole start").first(),
            self.netem_at("blackhole end").first(),
        ) else {
            v.fail("the rig never reported the blackhole".into());
            return;
        };
        match early.as_slice() {
            [n] if (on..off).contains(n) => {
                v.within(
                    "outage, neutral after the blackhole began",
                    n - on,
                    0,
                    NEUTRAL_AFTER_MS + preset.worst_ms() + TOLERANCE_MS,
                );
                after_silence(v, "outage", *n);
            }
            _ => v.fail(format!(
                "{} neutral pads while the sender ran, expected one inside the blackhole",
                early.len()
            )),
        }
        match self
            .rx
            .iter()
            .find(|(t, p)| *t > off && matches!(p, Pad::Code { .. }))
        {
            Some((t, _)) => v.within(
                "outage, input back after the blackhole",
                t - off,
                0,
                RESUME_MS,
            ),
            None => v.fail("no input after the blackhole".into()),
        }
    }

    fn check_rumble(&self, preset: &Preset, v: &mut Verdict) {
        let Some(on) = self.step("rumble-on") else {
            v.fail("fakepad never pressed the touchpad".into());
            return;
        };
        match self.ff.iter().find(|(t, play)| *t > on && *play) {
            Some((t, _)) => v.note(format!("touchpad to rumble {} ms", ms(t - on))),
            None => v.fail("rumble never played on fakepad".into()),
        }
        let before = self.ff.iter().rfind(|(t, _)| *t < self.sigstop);
        if !matches!(before, Some((t, true)) if *t > on) {
            v.fail("rumble was not playing when the receiver froze".into());
        }
        match self.ff.iter().find(|(t, play)| *t > self.sigstop && !*play) {
            Some((t, _)) => v.within(
                "receiver frozen, rumble stopped by its time to live",
                t - self.sigstop,
                0,
                TTL_MS + preset.worst_ms() + TOLERANCE_MS,
            ),
            None => v.fail("rumble kept playing with the receiver frozen".into()),
        }
        match self.ff.iter().rfind(|(t, _)| *t < self.kill) {
            Some((_, false)) => {}
            _ => v.fail("rumble still playing after the touchpad was released".into()),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Latency {
    /// Each press the receiver saw go down, from its `EV_KEY` on fakepad to its rumble starting.
    pub samples: Vec<u64>,
    /// Presses the receiver saw go down that never got rumble.
    pub missing: usize,
    /// Presses that reached the receiver in no state of their own, merged into a neighbour's.
    pub merged: usize,
}

/// Pairs the presses the receiver applied as a touchpad going down with the rumble that starts on fakepad.
/// Each rumble goes to the latest unpaired press before it, so a press that lost its rumble shifts no other.
pub fn latency_samples(steps: &[(u64, String)], rx: &[(u64, Pad)], ff: &[(u64, bool)]) -> Latency {
    let press = |i: u32| {
        let id = format!("p{i}");
        steps.iter().find(|(_, s)| *s == id).map(|(t, _)| *t)
    };
    let presses = (0..).take_while(|i| press(*i).is_some()).count();
    let mut seen: Vec<(u64, bool)> = Vec::new();
    let mut last: Option<u32> = None;
    let mut down = false;
    for (_, pad) in rx {
        let (code, is) = match *pad {
            Pad::Code { k, buttons } => (Some(k), buttons & TOUCHPAD != 0),
            _ => (None, false),
        };
        let edge = is && !down;
        down = is;
        let Some(code) = code.filter(|_| edge) else {
            continue;
        };
        // A press that goes down again after a neutral pad is the same press.
        if last.is_some_and(|i| i % PRESS_CODES == code) {
            continue;
        }
        let next = last.map_or(0, |i| i + 1);
        let i = next + (code + PRESS_CODES - next % PRESS_CODES) % PRESS_CODES;
        if let Some(at) = press(i) {
            last = Some(i);
            seen.push((at, false));
        }
    }
    let mut out = Latency::default();
    let mut playing = false;
    for &(t, play) in ff {
        let starts = play && !playing;
        playing = play;
        if !starts {
            continue;
        }
        if let Some(p) = seen
            .iter_mut()
            .rev()
            .find(|(at, paired)| !paired && *at < t)
        {
            p.1 = true;
            out.samples.push(t - p.0);
        }
    }
    out.missing = seen.iter().filter(|(_, paired)| !paired).count();
    out.merged = presses - seen.len();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_carry_one_code_per_step() {
        let s = run_script();
        let lines: Vec<&str> = s.lines().skip(1).collect();
        assert_eq!(lines.len(), ORDERED as usize + 5);
        assert_eq!(lines[0], "0 s0 neutral rx=0 ry=0 lx=0 ly=0");
        assert_eq!(lines[257], "8 s257 lx=1 ly=1");
        assert_eq!(lines[lines.len() - 1], "300 final lx=232 ly=3");
        let l = latency_script(2, 25);
        assert!(l.ends_with("25 p1 press=touchpad lx=1 ly=0\n25 r1 release=touchpad\n"));
        assert!(latency_script(1025, 25).contains("25 p1024 press=touchpad lx=0 ly=0\n"));
    }

    #[test]
    fn parses_fakepad_lines() {
        assert_eq!(
            fakepad_line(
                "ready pad=/dev/input/event4 touchpad=/dev/input/event5 motion=/dev/input/event6"
            ),
            Fake::Ready {
                pad: "/dev/input/event4".into(),
                touchpad: "/dev/input/event5".into(),
                motion: "/dev/input/event6".into()
            }
        );
        assert_eq!(
            fakepad_line("state t=12 id=s3"),
            Fake::Step {
                t: 12,
                id: "s3".into()
            }
        );
        assert_eq!(
            fakepad_line("ff-play t=5 effect=0 count=1"),
            Fake::Play { t: 5 }
        );
        assert_eq!(fakepad_line("ff-stop t=6 effect=0"), Fake::Stop { t: 6 });
        assert_eq!(fakepad_line("ff-upload t=6 effect=0 strong=1"), Fake::Other);
    }

    fn state(buttons: u32, lx: u8, ly: u8, rx: u8, ry: u8) -> String {
        format!(
            "{{\"event\":\"state\",\"pad\":\"x360\",\"buttons\":{buttons},\"lx\":{lx},\"ly\":{ly},\"rx\":{rx},\"ry\":{ry},\"l2\":0,\"r2\":0,\"hat\":8,\"battery\":null,\"gyro\":null,\"accel\":null,\"touch\":null}}"
        )
    }

    #[test]
    fn decodes_receiver_lines() {
        assert_eq!(
            receiver_line(r#"{"event":"plug","pad":"x360"}"#),
            Pad::Plug { ds4: false }
        );
        assert_eq!(
            receiver_line(r#"{"event":"plug","pad":"ds4"}"#),
            Pad::Plug { ds4: true }
        );
        assert_eq!(receiver_line(&state(0, 128, 128, 128, 128)), Pad::Neutral);
        assert_eq!(
            receiver_line(&state(2048, 232, 3, 0, 0)),
            Pad::Code {
                k: FINAL,
                buttons: 2048
            }
        );
        assert_eq!(receiver_line(&state(0, 1, 1, 0, 5)), Pad::Unscripted);
    }

    #[test]
    fn percentiles() {
        let s = stats(&(1..=1000).collect::<Vec<u64>>()).unwrap();
        assert_eq!((s.min, s.p50, s.p99, s.max), (1, 501, 990, 1000));
        assert!(stats(&[]).is_none());
    }

    const MS: u64 = 1000;

    /// A clean run on the loopback: three states, rumble, a freeze, and a stop.
    fn clean() -> Timeline {
        let code = |k| Pad::Code { k, buttons: 0 };
        Timeline {
            steps: vec![
                (0, "s0".into()),
                (8 * MS, "s1".into()),
                (16 * MS, "s2".into()),
                (20 * MS, "rumble-on".into()),
                (100 * MS, "chord".into()),
                (1000 * MS, "rumble-off".into()),
                (1300 * MS, "final".into()),
            ],
            rx: vec![
                (MS, Pad::Plug { ds4: false }),
                (MS, code(0)),
                (9 * MS, code(1)),
                (8 * MS, code(0)),
                (17 * MS, code(2)),
                (1301 * MS, code(FINAL)),
                (1504 * MS, code(FINAL)),
                (2004 * MS, Pad::Neutral),
                (2101 * MS, Pad::Unplug),
                (2101 * MS, Pad::Plug { ds4: true }),
            ],
            ff: vec![(22 * MS, true), (420 * MS, false), (1002 * MS, false)],
            netem: Vec::new(),
            sigstop: 300 * MS,
            sigcont: 430 * MS,
            held: Vec::new(),
            stale: 0,
            kill: 1505 * MS,
        }
    }

    #[test]
    fn verdict_catches_each_rule() {
        let v = clean().verdict(&DIRECT);
        assert_eq!(v.failures, ["1 states older than one already applied"]);

        let mut t = clean();
        t.rx.remove(3);
        assert!(
            t.verdict(&DIRECT).failures.is_empty(),
            "{:?}",
            t.verdict(&DIRECT)
        );

        let mut late = t.clone();
        let neutral = late
            .rx
            .iter()
            .rposition(|(_, p)| *p == Pad::Neutral)
            .unwrap();
        late.rx[neutral].0 = 2100 * MS;
        assert_eq!(late.verdict(&DIRECT).failures.len(), 2);

        let mut ttl = t.clone();
        ttl.ff[1].0 = 500 * MS;
        assert_eq!(ttl.verdict(&DIRECT).failures.len(), 1);

        let mut lost = t.clone();
        lost.rx.remove(2);
        assert_eq!(lost.verdict(&DIRECT).failures.len(), 1);
        assert!(lost.verdict(&PRESETS[1]).failures.is_empty());

        let mut stuck = t.clone();
        stuck.rx.pop();
        assert_eq!(
            stuck.verdict(&DIRECT).failures,
            ["expected one DS4 plugged after the chord, got []"]
        );
        let mut early = t.clone();
        early.rx.last_mut().unwrap().0 = 1900 * MS;
        assert_eq!(early.verdict(&DIRECT).failures.len(), 1);
        let mut guide = t.clone();
        guide.rx[1].1 = Pad::Code {
            k: 0,
            buttons: SHARE | PS,
        };
        assert_eq!(
            guide.verdict(&DIRECT).failures,
            ["1 states pressed PS beside Share"]
        );
        // s1 lasted 8 ms on the pad, and the receiver applied s2 at 17 ms.
        let held = |t, drops, sender_wait| Held {
            t,
            drops,
            sender_wait,
            fakepad_wait: 0,
        };
        lost.held = vec![held(7 * MS, 0, 0), held(18 * MS, 0, 6 * MS)];
        assert_eq!(lost.verdict(&DIRECT).failures.len(), 1);
        lost.held[1].sender_wait = 7 * MS;
        assert!(lost.verdict(&DIRECT).failures.is_empty());
        lost.held[1] = held(18 * MS, 2, 0);
        assert!(lost.verdict(&DIRECT).failures.is_empty());
        lost.held[1].t = 16 * MS;
        assert_eq!(lost.verdict(&DIRECT).failures.len(), 1);
    }

    #[test]
    fn stale_drops_excuse_as_many_missing_states() {
        let mut t = clean();
        t.rx.remove(3);
        t.rx.remove(2);
        assert_eq!(t.verdict(&DIRECT).failures.len(), 1);
        t.stale = stale_drops(
            "t_us=1 plug pad=x360\nt_us=9 dropped source=0 forged=2 stale=1 replay=0 busy=0\n",
        );
        assert_eq!(t.stale, 1);
        assert!(t.verdict(&DIRECT).failures.is_empty());
    }

    #[test]
    fn excuses_need_a_reading_on_both_sides() {
        let h = |t, drops, sender_wait| Held {
            t,
            drops,
            sender_wait,
            fakepad_wait: 0,
        };
        let held = [h(0, 0, 0), h(5000, 0, 0), h(20_000, 1, 9000)];
        assert_eq!(excuse(&held, 1000, 9000, 12_000), Some(Excuse::Socket));
        assert_eq!(excuse(&held[..2], 1000, 9000, 4000), None);
        assert_eq!(excuse(&held[1..], 1000, 9000, 12_000), None);
        let mut held = [h(0, 0, 0), h(20_000, 0, 7000)];
        assert_eq!(excuse(&held, 1000, 9000, 12_000), Some(Excuse::Merged));
        assert_eq!(excuse(&held, 1000, 9001, 12_000), None);
        held[1].sender_wait = 0;
        held[1].fakepad_wait = 7000;
        assert_eq!(excuse(&held, 1000, 9000, 12_000), Some(Excuse::Merged));
    }

    #[test]
    fn outage_wants_one_neutral_inside_the_blackhole() {
        let outage = PRESETS[4];
        let mut t = clean();
        t.rx.remove(3);
        assert_eq!(
            t.verdict(&outage).failures,
            ["the rig never reported the blackhole"]
        );
        t.netem = vec![
            (100 * MS, "netem: blackhole start".into()),
            (900 * MS, "netem: blackhole end".into()),
        ];
        t.rx.insert(4, (517 * MS, Pad::Neutral));
        t.rx.insert(5, (901 * MS, Pad::Code { k: 2, buttons: 0 }));
        assert!(
            t.verdict(&outage).failures.is_empty(),
            "{:?}",
            t.verdict(&outage)
        );
        assert_eq!(
            t.verdict(&DIRECT).failures,
            ["1 neutral pads while the sender ran"]
        );
    }

    #[test]
    fn latency_pairs_presses_the_receiver_saw_with_rumble() {
        let steps: Vec<(u64, String)> = (0..4)
            .flat_map(|i| {
                [
                    (i * 50 * MS, format!("p{i}")),
                    ((i * 50 + 25) * MS, format!("r{i}")),
                ]
            })
            .collect();
        let state = |k, down| Pad::Code {
            k,
            buttons: if down { TOUCHPAD } else { 0 },
        };
        // p1 reached the receiver only inside r1's state, and p2 went down again after a neutral pad but didn't get rumble.
        let rx = [
            state(0, true),
            state(0, false),
            state(1, false),
            state(2, true),
            Pad::Neutral,
            state(2, true),
            state(2, false),
            state(3, true),
        ]
        .map(|p| (0, p));
        let ff = [(2 * MS, true), (26 * MS, false), (180 * MS, true)];
        let want = Latency {
            samples: vec![2 * MS, 30 * MS],
            missing: 1,
            merged: 1,
        };
        assert_eq!(latency_samples(&steps, &rx, &ff), want);
    }

    #[test]
    fn reads_socket_drops_for_one_port() {
        let udp = "   sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops\n\
             1: 0100007F:B928 00000000:0000 07 00000000:00000000 00:00000000 00000000     0        0 1 2 0000000000000000 7\n\
             2: 0100007F:B929 00000000:0000 07 00000000:00000000 00:00000000 00000000     0        0 1 2 0000000000000000 5\n";
        assert_eq!(socket_drops(udp, 47400), 7);
        assert_eq!(socket_drops(udp, 1), 0);
    }
}

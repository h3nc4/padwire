//! The sender's half of the protocol without I/O: handshake, send rates, sequence and feedback.
//! It reads time from its clock and queues datagrams and events for the loop to carry out.

use std::time::Duration;

use padwire_proto::{
    self as proto, Feedback, Hello, HelloAck, MsgType, NONCE_LEN, Psk, SessionKey, State, Switch,
};
use padwire_time::{Clock, Instant};

use crate::copies::{Copies, Slow, Tally};
use crate::rtt::{Rtt, Summary};
use crate::state::{Caps, PadState, button};

pub const HELLO_RETRY: Duration = Duration::from_secs(1);
/// Time without an accepted hello-ack or feedback after which the sender shakes hands again.
pub const SILENCE: Duration = Duration::from_secs(3);
pub const ACTIVE_INTERVAL: Duration = Duration::from_millis(4);
pub const IDLE_INTERVAL: Duration = Duration::from_millis(20);
/// The shortest gap between two states, so frames from three nodes cap the rate at 1000 Hz.
pub const FRAME_GAP: Duration = Duration::from_millis(1);
pub const RTT_PERIOD: Duration = Duration::from_secs(10);
pub const TTL_UNIT: Duration = Duration::from_millis(10);
/// Distance from centre within which a stick counts as at rest, for the choice of send rate.
pub const STICK_DEADZONE: u8 = 8;
/// Held down together for [`SWITCH_HOLD`], these buttons send a switch to the other pad type.
pub const SWITCH_CHORD: u32 = button::PS | button::SHARE;
pub const SWITCH_HOLD: Duration = Duration::from_secs(2);
pub const SWITCH_RETRY: Duration = Duration::from_millis(100);
/// How long a switch is repeated while no feedback gives its pad, the same as [`SILENCE`].
pub const SWITCH_GIVE_UP: Duration = SILENCE;

pub type Nonce = [u8; NONCE_LEN];
pub type NonceSource = Box<dyn FnMut() -> Option<Nonce> + Send>;

pub fn random_nonce() -> Option<Nonce> {
    let mut nonce = [0; NONCE_LEN];
    getrandom::fill(&mut nonce).ok().map(|()| nonce)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Start,
    Silence,
    Caps,
    /// The state or switch sequence reached its last value, which a new session key must follow.
    Rekey,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Handshake(Reason),
    /// The generator gave no nonce. The hello waits for the next retry.
    NonceFailed,
    Connected {
        session: u16,
        pad: u8,
    },
    Feedback {
        seq: u32,
        large: u8,
        small: u8,
        rgb: [u8; 3],
        ttl: Duration,
    },
    Rtt {
        rtt: Summary,
        copies: Tally,
    },
    Slow(Slow),
    /// The chord asked for this [`proto::pad`] value.
    Switch {
        pad: u8,
    },
    /// A feedback gave a pad other than the one in use.
    Switched {
        pad: u8,
    },
    SwitchFailed {
        pad: u8,
    },
}

/// A switch the receiver has not yet confirmed.
struct Pending {
    seq: u32,
    pad: u8,
    next: Instant,
    until: Instant,
}

struct Live {
    id: u16,
    nonce: Nonce,
    host_nonce: Nonce,
    key: SessionKey,
    seq: u32,
    feedback_seq: u32,
    /// Whether a feedback arrived, after which a replayed ack for the same hello cannot move the session.
    confirmed: bool,
    /// The sender time of this session's first state, which no echo can be older than.
    first_time_us: Option<u32>,
    heard: Instant,
    last_sent: Option<Instant>,
    next_state: Instant,
    frame: bool,
    /// The pad in use, from the hello-ack and then from each feedback.
    pad: u8,
    switch_seq: u32,
    switch: Option<Pending>,
}

impl Live {
    fn state_due(&self) -> Instant {
        match self.last_sent {
            Some(t) if self.frame => t + FRAME_GAP,
            _ => self.next_state,
        }
    }

    fn due(&self) -> Instant {
        let state = self.state_due();
        self.switch.as_ref().map_or(state, |p| state.min(p.next))
    }
}

enum Phase {
    /// `nonce` is `None` until the first hello of this handshake goes out.
    Hello {
        nonce: Option<Nonce>,
        next: Instant,
    },
    Live(Box<Live>),
}

pub struct Session<C: Clock> {
    clock: C,
    psk: Psk,
    pad: u8,
    caps: Caps,
    nonces: NonceSource,
    phase: Phase,
    /// The last accepted hello-ack or feedback, kept across handshakes.
    heard: Option<Instant>,
    rtt: Rtt,
    copies: Copies,
    next_rtt: Instant,
    /// Since when the chord is held, and whether it already asked for a switch in this hold.
    chord: Option<(Instant, bool)>,
    out: Vec<Vec<u8>>,
    events: Vec<Event>,
}

impl<C: Clock> Session<C> {
    /// `pad` is the requested pad, a [`proto::pad`] value.
    pub fn new(clock: C, psk: Psk, pad: u8, caps: Caps, nonces: NonceSource) -> Self {
        let now = clock.now();
        Self {
            clock,
            psk,
            pad,
            caps,
            nonces,
            phase: Phase::Hello {
                nonce: None,
                next: now,
            },
            heard: None,
            rtt: Rtt::default(),
            copies: Copies::default(),
            next_rtt: now + RTT_PERIOD,
            chord: None,
            out: Vec::new(),
            events: vec![Event::Handshake(Reason::Start)],
        }
    }

    pub fn caps(&self) -> Caps {
        self.caps
    }

    pub fn session(&self) -> Option<u16> {
        match &self.phase {
            Phase::Live(l) => Some(l.id),
            Phase::Hello { .. } => None,
        }
    }

    /// Whether the receiver was heard within [`SILENCE`], which is while the sender keeps the pad from the screen.
    /// A handshake for new capabilities keeps it until then, and one after silence releases it at once.
    pub fn holds_pad(&self) -> bool {
        self.heard.is_some_and(|t| self.clock.now() < t + SILENCE)
    }

    /// Shakes hands again when the pad's capabilities differ from the ones announced.
    pub fn set_caps(&mut self, caps: Caps) {
        if caps == self.caps {
            return;
        }
        self.caps = caps;
        if !matches!(self.phase, Phase::Hello { nonce: None, .. }) {
            self.handshake(Reason::Caps);
        }
    }

    /// Notes an evdev frame, which sends a state as soon as the frame gap allows.
    pub fn frame(&mut self) {
        if let Phase::Live(l) = &mut self.phase {
            l.frame = true;
        }
    }

    /// Takes one datagram from the receiver, dropping anything not authentic, current and newer.
    /// A hello or state only ever leaves the sender, so it is dropped before its tag is checked.
    pub fn handle(&mut self, datagram: &[u8]) {
        let Ok(header) = proto::peek(datagram) else {
            return;
        };
        match (header.kind, &self.phase) {
            (MsgType::HelloAck, _) => {
                if let Ok(ack) = HelloAck::decode(datagram, &self.psk) {
                    self.ack(&ack);
                }
            }
            (MsgType::Feedback, Phase::Live(l)) => {
                if let Ok(fb) = Feedback::decode(datagram, &l.key) {
                    self.feedback(&fb);
                }
            }
            _ => {}
        }
    }

    fn ack(&mut self, ack: &HelloAck) {
        let nonce = match &self.phase {
            Phase::Hello { nonce: Some(n), .. } => *n,
            // A late ack to a retried hello means the receiver moved to a newer session.
            Phase::Live(l)
                if !l.confirmed && (l.id != ack.session || l.host_nonce != ack.host_nonce) =>
            {
                l.nonce
            }
            _ => return,
        };
        if ack.client_nonce != nonce {
            return;
        }
        let now = self.clock.now();
        let slow = self.copies.close_all();
        self.events.extend(slow.into_iter().map(Event::Slow));
        self.phase = Phase::Live(Box::new(Live {
            id: ack.session,
            nonce,
            host_nonce: ack.host_nonce,
            key: ack.session_key(&self.psk),
            seq: 0,
            feedback_seq: 0,
            confirmed: false,
            first_time_us: None,
            heard: now,
            last_sent: None,
            next_state: now,
            frame: false,
            pad: ack.pad,
            switch_seq: 0,
            switch: None,
        }));
        self.heard = Some(now);
        self.events.push(Event::Connected {
            session: ack.session,
            pad: ack.pad,
        });
    }

    fn feedback(&mut self, fb: &Feedback) {
        let Phase::Live(l) = &mut self.phase else {
            return;
        };
        if fb.session != l.id {
            return;
        }
        let now = self.clock.now();
        if !proto::seq_newer(fb.seq, l.feedback_seq) {
            self.copies.repeat(fb.seq, now);
            return;
        }
        l.feedback_seq = fb.seq;
        l.confirmed = true;
        l.heard = now;
        self.heard = Some(now);
        // A feedback sent before any state arrived echoes 0, which would measure the sender's uptime.
        let age = now.wire_micros().wrapping_sub(fb.echo_time_us);
        let sample = l
            .first_time_us
            .is_some_and(|first| age <= now.wire_micros().wrapping_sub(first))
            .then(|| age.wrapping_sub(fb.hold_us))
            .filter(|&s| s < 1 << 31);
        if let Some(s) = sample {
            self.rtt.record(s);
        }
        if let Some(slow) = self.copies.applied(fb.seq, now, sample) {
            self.events.push(Event::Slow(slow));
        }
        if matches!(fb.pad, proto::pad::XBOX360 | proto::pad::DS4) && fb.pad != l.pad {
            l.pad = fb.pad;
            self.pad = fb.pad;
            self.events.push(Event::Switched { pad: fb.pad });
        }
        if l.switch.as_ref().is_some_and(|p| p.pad == l.pad) {
            l.switch = None;
        }
        self.events.push(Event::Feedback {
            seq: fb.seq,
            large: fb.large_motor,
            small: fb.small_motor,
            rgb: fb.lightbar,
            ttl: TTL_UNIT * u32::from(fb.ttl),
        });
    }

    /// Asks for the other pad once the chord has been held for [`SWITCH_HOLD`], once per hold.
    fn chord(&mut self, state: &PadState, now: Instant) {
        if state.buttons & SWITCH_CHORD != SWITCH_CHORD {
            self.chord = None;
            return;
        }
        let (since, fired) = self.chord.get_or_insert((now, false));
        if *fired || now < *since + SWITCH_HOLD {
            return;
        }
        *fired = true;
        let Phase::Live(l) = &mut self.phase else {
            return;
        };
        let pad = if l.pad == proto::pad::DS4 {
            proto::pad::XBOX360
        } else {
            proto::pad::DS4
        };
        l.switch_seq = l.switch_seq.wrapping_add(1);
        l.switch = Some(Pending {
            seq: l.switch_seq,
            pad,
            next: now,
            until: now + SWITCH_GIVE_UP,
        });
        self.events.push(Event::Switch { pad });
    }

    fn handshake(&mut self, reason: Reason) {
        self.phase = Phase::Hello {
            nonce: None,
            next: self.clock.now(),
        };
        self.events.push(Event::Handshake(reason));
    }

    /// Queues what is due at the clock's time, and starts a new handshake once the receiver has gone silent.
    pub fn tick(&mut self, state: &PadState) {
        let now = self.clock.now();
        let slow = self.copies.close(now);
        self.events.extend(slow.into_iter().map(Event::Slow));
        if now >= self.next_rtt {
            self.events.push(Event::Rtt {
                rtt: self.rtt.take(),
                copies: self.copies.take(),
            });
            self.next_rtt = (self.next_rtt + RTT_PERIOD).max(now);
        }
        if let Phase::Live(l) = &self.phase
            && now >= l.heard + SILENCE
        {
            self.handshake(Reason::Silence);
        }
        // A state's or switch's nonce is its sequence, so the session ends before either would repeat.
        if let Phase::Live(l) = &self.phase
            && (l.seq == u32::MAX || l.switch_seq == u32::MAX)
        {
            self.handshake(Reason::Rekey);
        }
        self.chord(state, now);
        match &mut self.phase {
            Phase::Hello { nonce, next } => {
                if now < *next {
                    return;
                }
                *next = now + HELLO_RETRY;
                let Some(n) = nonce.or_else(&mut self.nonces) else {
                    self.events.push(Event::NonceFailed);
                    return;
                };
                *nonce = Some(n);
                let hello = Hello {
                    caps: self.caps.flags(),
                    client_nonce: n,
                    requested_pad: self.pad,
                };
                self.out.push(hello.encode(&self.psk).to_vec());
            }
            Phase::Live(l) => {
                if let Some(p) = l.switch.as_mut()
                    && now >= p.next
                {
                    if now >= p.until {
                        self.events.push(Event::SwitchFailed { pad: p.pad });
                        l.switch = None;
                    } else {
                        p.next = now + SWITCH_RETRY;
                        let msg = Switch {
                            session: l.id,
                            seq: p.seq,
                            pad: p.pad,
                        };
                        self.out.push(msg.encode(&l.key).to_vec());
                    }
                }
                if now < l.state_due() {
                    return;
                }
                l.seq = l.seq.wrapping_add(1);
                l.first_time_us.get_or_insert(now.wire_micros());
                l.last_sent = Some(now);
                l.frame = false;
                l.next_state = now
                    + if state.is_active(STICK_DEADZONE) {
                        ACTIVE_INTERVAL
                    } else {
                        IDLE_INTERVAL
                    };
                self.out
                    .push(wire_state(state, l, now).encode(&l.key).to_vec());
            }
        }
    }

    /// The clock time by which `tick` has to run again.
    pub fn deadline(&self) -> Instant {
        let due = match &self.phase {
            Phase::Hello { next, .. } => {
                let release = self.heard.map(|t| t + SILENCE);
                release
                    .filter(|&t| t > self.clock.now())
                    .map_or(*next, |t| t.min(*next))
            }
            Phase::Live(l) => l.due().min(l.heard + SILENCE),
        };
        let chord = self
            .chord
            .filter(|(_, fired)| !fired)
            .map(|(since, _)| since + SWITCH_HOLD);
        chord.map_or(due, |c| due.min(c)).min(self.next_rtt)
    }

    /// Datagrams queued for the receiver since the last call.
    pub fn outgoing(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.out)
    }

    pub fn events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    #[cfg(test)]
    fn set_seq(&mut self, seq: u32) {
        if let Phase::Live(l) = &mut self.phase {
            l.seq = seq;
        }
    }

    #[cfg(test)]
    fn set_switch_seq(&mut self, seq: u32) {
        if let Phase::Live(l) = &mut self.phase {
            l.switch_seq = seq;
        }
    }
}

fn wire_state(s: &PadState, l: &Live, now: Instant) -> State {
    let flags = s.flags();
    let motion = flags & proto::state_flags::MOTION != 0;
    let touch = |t: crate::state::Touch| proto::Touch {
        id: (t.id & 0x7f) | if t.down { proto::Touch::DOWN } else { 0 },
        x: t.x,
        y: t.y,
    };
    // PS opens Steam or the Xbox Game Bar. The chord keeps it from the PC.
    let buttons = if s.buttons & button::SHARE != 0 {
        s.buttons & !button::PS
    } else {
        s.buttons
    };
    State {
        session: l.id,
        flags,
        seq: l.seq,
        time_us: now.wire_micros(),
        buttons,
        sticks: s.sticks,
        l2: s.l2,
        r2: s.r2,
        hat: s.hat,
        battery: s.battery.map_or(0, |b| b.to_byte()),
        gyro: s.gyro.filter(|_| motion).unwrap_or_default(),
        accel: s.accel.filter(|_| motion).unwrap_or_default(),
        touches: s.touches.map_or_else(Default::default, |t| t.map(touch)),
        feedback_seq: l.feedback_seq,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Battery, Touch};
    use padwire_proto::{HelloAck, pad};
    use padwire_time::FakeClock;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU8, Ordering};

    const MS: Duration = Duration::from_millis(1);
    const PSK: Psk = Psk::new([7; 32]);
    const CAPS: Caps = Caps {
        motion: true,
        touchpad: false,
        rumble: true,
        lightbar: true,
    };

    /// Nonces 1, 2, 3 and so on in every byte, so each handshake's nonce is predictable.
    fn counter() -> (NonceSource, Arc<AtomicU8>) {
        let n = Arc::new(AtomicU8::new(0));
        let c = n.clone();
        (
            Box::new(move || Some([c.fetch_add(1, Ordering::SeqCst) + 1; NONCE_LEN])),
            n,
        )
    }

    struct Rig {
        clock: FakeClock,
        s: Session<FakeClock>,
        state: PadState,
    }

    impl Rig {
        fn new() -> Self {
            let clock = FakeClock::new();
            let s = Session::new(clock.clone(), PSK, pad::DS4, CAPS, counter().0);
            Self {
                clock,
                s,
                state: PadState::NEUTRAL,
            }
        }

        fn at(&mut self, by: Duration) -> Vec<Vec<u8>> {
            self.clock.advance(by);
            self.s.tick(&self.state);
            self.s.outgoing()
        }

        fn hellos(&mut self, by: Duration) -> Vec<Hello> {
            self.at(by)
                .iter()
                .map(|d| Hello::decode(d, &PSK).expect("a hello"))
                .collect()
        }

        fn ack(&mut self, session: u16, nonce: Nonce) -> SessionKey {
            let ack = HelloAck {
                session,
                host_nonce: [0xaa; NONCE_LEN],
                client_nonce: nonce,
                pad: pad::XBOX360,
            };
            self.s.handle(&ack.encode(&PSK));
            ack.session_key(&PSK)
        }

        fn states(&mut self, by: Duration, key: &SessionKey) -> Vec<State> {
            self.at(by)
                .iter()
                .map(|d| State::decode(d, key).expect("a state"))
                .collect()
        }

        fn connect(&mut self) -> SessionKey {
            let hello = self.hellos(Duration::ZERO).remove(0);
            let key = self.ack(9, hello.client_nonce);
            self.s.events();
            key
        }
    }

    fn feedback(session: u16, seq: u32, ttl: u8) -> Feedback {
        Feedback {
            session,
            seq,
            echo_time_us: 0,
            hold_us: 0,
            large_motor: 200,
            small_motor: 100,
            lightbar: [1, 2, 3],
            ttl,
            pad: pad::XBOX360,
        }
    }

    #[test]
    fn hello_carries_caps_and_retries_every_second() {
        let mut r = Rig::new();
        assert_eq!(r.s.events(), [Event::Handshake(Reason::Start)]);
        let first = r.hellos(Duration::ZERO);
        assert_eq!(
            first,
            [Hello {
                caps: 0b1101,
                client_nonce: [1; NONCE_LEN],
                requested_pad: pad::DS4
            }]
        );
        assert_eq!(r.s.deadline(), Instant::ZERO + HELLO_RETRY);
        assert!(r.hellos(999 * MS).is_empty());
        assert_eq!(r.hellos(MS), first, "a retry keeps the nonce");
        assert_eq!(r.hellos(1000 * MS), first);
        assert_eq!(r.s.session(), None);
    }

    #[test]
    fn ack_needs_our_nonce_and_key() {
        let mut r = Rig::new();
        r.hellos(Duration::ZERO);
        r.ack(4, [9; NONCE_LEN]);
        let forged = HelloAck {
            session: 4,
            host_nonce: [0; NONCE_LEN],
            client_nonce: [1; NONCE_LEN],
            pad: 1,
        };
        r.s.handle(&forged.encode(&Psk::new([8; 32])));
        assert_eq!(r.s.session(), None);

        let key = r.ack(4, [1; NONCE_LEN]);
        assert_eq!(r.s.session(), Some(4));
        assert_eq!(
            r.s.events(),
            [
                Event::Handshake(Reason::Start),
                Event::Connected {
                    session: 4,
                    pad: pad::XBOX360
                }
            ]
        );
        let derived = SessionKey::derive(&PSK, &[1; NONCE_LEN], &[0xaa; NONCE_LEN]);
        assert_eq!(key.as_bytes(), derived.as_bytes());
        let s = r.states(Duration::ZERO, &derived);
        assert_eq!((s[0].session, s[0].seq), (4, 1));
    }

    #[test]
    fn idle_and_active_rates() {
        let mut r = Rig::new();
        let key = r.connect();
        assert_eq!(r.states(Duration::ZERO, &key).len(), 1);
        assert!(r.states(19 * MS, &key).is_empty());
        assert_eq!(r.s.deadline(), Instant::ZERO + 20 * MS);
        assert_eq!(r.states(MS, &key).len(), 1);

        r.state.buttons = crate::state::button::CROSS;
        assert_eq!(r.states(20 * MS, &key)[0].buttons, 1);
        assert!(r.states(3 * MS, &key).is_empty());
        assert_eq!(r.states(MS, &key).len(), 1);
        assert_eq!(r.states(4 * MS, &key).len(), 1);

        r.state = PadState {
            sticks: [128 + STICK_DEADZONE, 128, 128, 128],
            ..PadState::NEUTRAL
        };
        r.states(4 * MS, &key);
        assert!(
            r.states(4 * MS, &key).is_empty(),
            "inside the deadzone is idle"
        );
        assert_eq!(r.states(16 * MS, &key).len(), 1);
    }

    #[test]
    fn frames_send_at_once_with_a_gap_cap() {
        let mut r = Rig::new();
        let key = r.connect();
        r.states(Duration::ZERO, &key);
        r.s.frame();
        assert_eq!(r.states(5 * MS, &key).len(), 1, "a frame sends at once");
        r.s.frame();
        assert!(r.states(Duration::from_micros(400), &key).is_empty());
        r.s.frame();
        assert_eq!(r.s.deadline(), Instant::ZERO + 6 * MS);
        let s = r.states(Duration::from_micros(600), &key);
        assert_eq!(s.len(), 1, "two frames inside the gap make one state");
        assert_eq!(s[0].time_us, 6_000);
        assert!(r.states(19 * MS, &key).is_empty());
        assert_eq!(r.states(MS, &key).len(), 1);
    }

    #[test]
    fn sequence_starts_at_one_and_never_wraps_under_one_key() {
        let mut r = Rig::new();
        let key = r.connect();
        let seqs: Vec<u32> = (0..3)
            .flat_map(|_| r.states(20 * MS, &key))
            .map(|s| s.seq)
            .collect();
        assert_eq!(seqs, [1, 2, 3]);
        r.s.set_seq(u32::MAX - 1);
        let last: Vec<u32> = r.states(20 * MS, &key).iter().map(|s| s.seq).collect();
        assert_eq!(last, [u32::MAX]);
        r.s.events();
        let hellos = r.hellos(20 * MS);
        assert_eq!(r.s.events(), [Event::Handshake(Reason::Rekey)]);
        assert_eq!(hellos.len(), 1);
        assert_eq!(hellos[0].client_nonce, [2; NONCE_LEN]);
        assert!(r.s.holds_pad(), "a rekey keeps the grab");
        let next = r.ack(10, hellos[0].client_nonce);
        assert_eq!(r.states(Duration::ZERO, &next)[0].seq, 1);
    }

    #[test]
    fn state_carries_pad_fields() {
        let mut r = Rig::new();
        let key = r.connect();
        r.state = PadState {
            buttons: 0x801,
            sticks: [1, 2, 3, 4],
            l2: 5,
            r2: 6,
            hat: 2,
            battery: Some(Battery {
                level: 7,
                charging: true,
            }),
            gyro: Some([1, -2, 3]),
            accel: None,
            touches: Some([
                Touch {
                    id: 0x83,
                    down: true,
                    x: 100,
                    y: 200,
                },
                Touch::default(),
            ]),
        };
        let s = r.states(Duration::ZERO, &key).remove(0);
        assert_eq!(s.flags, 0b110, "motion is invalid without accel");
        assert_eq!(s.gyro, [0; 3]);
        assert_eq!(
            (s.buttons, s.sticks, s.l2, s.r2, s.hat),
            (0x801, [1, 2, 3, 4], 5, 6, 2)
        );
        assert_eq!(s.battery, 0x17);
        assert_eq!(
            (s.touches[0].id, s.touches[0].x, s.touches[0].y),
            (0x83, 100, 200)
        );
        assert_eq!(s.touches[1].id, 0);
    }

    #[test]
    fn feedback_applies_newer_sequences_only() {
        let mut r = Rig::new();
        let key = r.connect();
        r.s.handle(&feedback(9, 2, 15).encode(&key));
        assert_eq!(
            r.s.events(),
            [Event::Feedback {
                seq: 2,
                large: 200,
                small: 100,
                rgb: [1, 2, 3],
                ttl: 150 * MS
            }]
        );
        r.s.handle(&feedback(9, 2, 15).encode(&key));
        r.s.handle(&feedback(9, 1, 15).encode(&key));
        r.s.handle(&feedback(8, 3, 15).encode(&key));
        r.s.handle(&feedback(9, 3, 15).encode(&SessionKey::new([0; 32])));
        assert!(
            r.s.events().is_empty(),
            "stale, wrong session and forged are dropped"
        );
        assert_eq!(r.states(Duration::ZERO, &key)[0].feedback_seq, 2);
        r.s.handle(&feedback(9, 3, 0).encode(&key));
        assert!(matches!(
            r.s.events()[..],
            [Event::Feedback {
                seq: 3,
                ttl: Duration::ZERO,
                ..
            }]
        ));
    }

    #[test]
    fn own_hello_and_state_sent_back_are_dropped() {
        let mut r = Rig::new();
        let hello = r.at(Duration::ZERO).remove(0);
        r.s.handle(&hello);
        assert_eq!(r.s.session(), None);
        let key = r.ack(9, [1; NONCE_LEN]);
        r.s.events();
        let state = r.at(Duration::ZERO).remove(0);
        assert!(State::decode(&state, &key).is_ok());
        r.clock.advance(SILENCE - MS);
        r.s.handle(&hello);
        r.s.handle(&state);
        assert!(r.s.events().is_empty());
        r.at(MS);
        assert_eq!(r.s.session(), None, "neither one is the receiver heard");
    }

    #[test]
    fn silence_restarts_the_handshake() {
        let mut r = Rig::new();
        let key = r.connect();
        r.at(2900 * MS);
        r.s.handle(&feedback(9, 1, 0).encode(&key));
        r.s.events();
        assert_eq!(r.s.deadline(), Instant::ZERO + 2900 * MS + IDLE_INTERVAL);
        r.clock.set(Instant::ZERO + 5899 * MS);
        r.s.tick(&r.state);
        assert_eq!(r.s.session(), Some(9));
        r.s.outgoing();
        r.clock.set(Instant::ZERO + 5900 * MS);
        r.s.tick(&r.state);
        assert_eq!(r.s.session(), None);
        assert_eq!(r.s.events(), [Event::Handshake(Reason::Silence)]);
        let out = r.s.outgoing();
        assert_eq!(out.len(), 1);
        let hello = Hello::decode(&out[0], &PSK).unwrap();
        assert_eq!(
            hello.client_nonce, [2; NONCE_LEN],
            "a new handshake takes a new nonce"
        );
    }

    #[test]
    fn receiver_restart_gets_a_fresh_session() {
        let mut r = Rig::new();
        let old = r.connect();
        r.s.set_seq(41);
        r.hellos(SILENCE);
        r.ack(9, [1; NONCE_LEN]);
        assert_eq!(r.s.session(), None, "an ack to the old nonce is dropped");
        let key = r.ack(10, [2; NONCE_LEN]);
        assert_eq!(r.s.session(), Some(10));
        let s = r.states(Duration::ZERO, &key);
        assert_eq!((s[0].session, s[0].seq, s[0].feedback_seq), (10, 1, 0));
        assert!(State::decode(&r.at(20 * MS)[0], &old).is_err());
    }

    #[test]
    fn late_ack_to_a_retry_moves_to_its_session() {
        let mut r = Rig::new();
        let key = r.connect();
        r.ack(9, [1; NONCE_LEN]);
        assert!(r.s.events().is_empty(), "a duplicate ack changes nothing");
        assert_eq!(r.states(Duration::ZERO, &key)[0].seq, 1);
        let ack = HelloAck {
            session: 11,
            host_nonce: [0xbb; NONCE_LEN],
            client_nonce: [1; NONCE_LEN],
            pad: pad::DS4,
        };
        r.s.handle(&ack.encode(&PSK));
        assert_eq!(r.s.session(), Some(11));
        let s = r.states(Duration::ZERO, &ack.session_key(&PSK));
        assert_eq!((s[0].session, s[0].seq), (11, 1));
    }

    #[test]
    fn ack_after_feedback_keeps_the_session() {
        let mut r = Rig::new();
        let key = r.connect();
        r.s.handle(&feedback(9, 1, 15).encode(&key));
        let other = HelloAck {
            session: 11,
            host_nonce: [0xbb; NONCE_LEN],
            client_nonce: [1; NONCE_LEN],
            pad: pad::DS4,
        };
        r.s.handle(&other.encode(&PSK));
        assert_eq!(r.s.session(), Some(9));
        assert_eq!(r.states(Duration::ZERO, &key)[0].session, 9);
    }

    #[test]
    fn caps_change_shakes_hands_again() {
        let clock = FakeClock::new();
        let mut s = Session::new(clock.clone(), PSK, 0, Caps::default(), counter().0);
        s.set_caps(CAPS);
        assert_eq!(
            s.events(),
            [Event::Handshake(Reason::Start)],
            "nothing sent yet"
        );
        s.tick(&PadState::NEUTRAL);
        let h = Hello::decode(&s.outgoing()[0], &PSK).unwrap();
        assert_eq!((h.caps, h.client_nonce), (CAPS.flags(), [1; NONCE_LEN]));
        s.set_caps(Caps::default());
        assert_eq!(s.events(), [Event::Handshake(Reason::Caps)]);
        s.tick(&PadState::NEUTRAL);
        let h = Hello::decode(&s.outgoing()[0], &PSK).unwrap();
        assert_eq!((h.caps, h.client_nonce), (0, [2; NONCE_LEN]));
    }

    #[test]
    fn holds_the_pad_while_the_receiver_is_heard() {
        let mut r = Rig::new();
        assert!(!r.s.holds_pad(), "nothing heard yet");
        let key = r.connect();
        assert!(r.s.holds_pad());
        r.clock.advance(1000 * MS);
        r.s.handle(&feedback(9, 1, 0).encode(&key));
        r.at(2999 * MS);
        assert!(r.s.holds_pad());
        let hello = Hello::decode(r.at(MS).last().unwrap(), &PSK).unwrap();
        assert_eq!(r.s.session(), None);
        assert!(!r.s.holds_pad(), "silence releases it at once");
        r.ack(10, hello.client_nonce);
        assert!(r.s.holds_pad(), "a new session takes it again");
    }

    #[test]
    fn caps_handshake_holds_the_pad_until_silence() {
        let mut r = Rig::new();
        r.connect();
        r.clock.advance(500 * MS);
        r.s.set_caps(Caps::default());
        r.s.tick(&r.state);
        assert_eq!(r.s.session(), None);
        assert!(r.s.holds_pad(), "a quick handshake keeps the pad");
        r.clock.advance(2000 * MS);
        r.s.tick(&r.state);
        assert_eq!(
            r.s.deadline(),
            Instant::ZERO + SILENCE,
            "the release is a deadline before the next hello"
        );
        r.clock.set(Instant::ZERO + SILENCE);
        r.s.tick(&r.state);
        assert!(!r.s.holds_pad(), "a failed handshake releases it");
        assert_eq!(r.s.deadline(), Instant::ZERO + 3500 * MS);
    }

    #[test]
    fn nonce_failure_waits_for_the_retry() {
        let clock = FakeClock::new();
        let mut tries = 0;
        let nonces: NonceSource = Box::new(move || {
            tries += 1;
            (tries > 1).then_some([5; NONCE_LEN])
        });
        let mut s = Session::new(clock.clone(), PSK, 0, CAPS, nonces);
        s.tick(&PadState::NEUTRAL);
        assert!(s.outgoing().is_empty());
        assert_eq!(
            s.events(),
            [Event::Handshake(Reason::Start), Event::NonceFailed]
        );
        clock.advance(HELLO_RETRY);
        s.tick(&PadState::NEUTRAL);
        assert_eq!(s.outgoing().len(), 1);
    }

    #[test]
    fn round_trip_from_echo_and_hold() {
        let mut r = Rig::new();
        r.clock.set(Instant::from_micros((1 << 32) - 2_001));
        let key = r.connect();
        assert_eq!(r.states(Duration::ZERO, &key)[0].time_us, u32::MAX - 2_000);
        r.clock.set(Instant::from_micros((1 << 32) + 1_000));
        let mut fb = feedback(9, 1, 0);
        fb.echo_time_us = u32::MAX - 2_000;
        fb.hold_us = 500;
        r.s.handle(&fb.encode(&key));
        fb.seq = 2;
        fb.hold_us = 10_000;
        r.s.handle(&fb.encode(&key));
        r.s.events();
        r.clock
            .set(Instant::ZERO + RTT_PERIOD + Duration::from_secs(4300));
        r.s.tick(&r.state);
        let rtt: Vec<Summary> =
            r.s.events()
                .into_iter()
                .filter_map(|e| match e {
                    Event::Rtt { rtt, .. } => Some(rtt),
                    _ => None,
                })
                .collect();
        assert_eq!(
            rtt,
            [Summary {
                count: 1,
                p50_us: 2_501,
                p99_us: 2_501,
                max_us: 2_501
            }],
            "the wrapped time gives 3001 us, and a hold above it is dropped"
        );
    }

    #[test]
    fn round_trip_summary_every_ten_seconds() {
        let mut r = Rig::new();
        let key = r.connect();
        let mut at = Vec::new();
        for seq in 1..=1500 {
            let mut fb = feedback(9, seq, 0);
            fb.echo_time_us = r.states(20 * MS, &key)[0].time_us;
            r.s.handle(&fb.encode(&key));
            for e in r.s.events() {
                if let Event::Rtt { rtt, .. } = e {
                    at.push((r.clock.now().as_micros() / 1_000_000, rtt.count));
                }
            }
        }
        assert_eq!(at, [(10, 499), (20, 500), (30, 500)]);
    }

    #[test]
    fn a_resent_feedback_is_one_sample_and_one_event() {
        let mut r = Rig::new();
        let key = r.connect();
        let mut fb = feedback(9, 1, 15);
        fb.echo_time_us = r.states(Duration::ZERO, &key)[0].time_us;
        r.clock.advance(MS);
        r.s.handle(&fb.encode(&key));
        r.clock.advance(2 * MS);
        r.s.handle(&fb.encode(&key));
        let feedbacks =
            r.s.events()
                .into_iter()
                .filter(|e| matches!(e, Event::Feedback { .. }))
                .count();
        assert_eq!(feedbacks, 1, "the copy is dropped");
        r.clock.set(Instant::ZERO + RTT_PERIOD);
        r.s.tick(&r.state);
        let counts: Vec<usize> =
            r.s.events()
                .into_iter()
                .filter_map(|e| match e {
                    Event::Rtt { rtt, .. } => Some(rtt.count),
                    _ => None,
                })
                .collect();
        assert_eq!(counts, [1]);
    }

    #[test]
    fn copies_reach_the_summary_and_held_ones_their_own_line() {
        let mut r = Rig::new();
        let key = r.connect();
        let sent = r.states(Duration::ZERO, &key)[0].time_us;
        let fb = |seq| {
            let mut f = feedback(9, seq, 0);
            f.echo_time_us = sent;
            f.encode(&key)
        };
        r.clock.advance(MS);
        r.s.handle(&fb(1));
        r.clock.advance(8 * MS);
        r.s.handle(&fb(1));
        r.clock.set(Instant::ZERO + 1000 * MS);
        r.s.handle(&fb(2));
        r.s.handle(&fb(2));
        r.clock.set(Instant::ZERO + 2000 * MS);
        r.s.handle(&fb(3));
        r.clock.set(Instant::ZERO + 3000 * MS);
        r.s.handle(&fb(3));
        r.s.handle(&fb(1));
        r.s.handle(&fb(4));
        r.s.events();
        r.clock.set(Instant::ZERO + RTT_PERIOD);
        r.s.tick(&r.state);
        let events = r.s.events();
        let slow: Vec<String> = events
            .iter()
            .filter_map(|e| match e {
                Event::Slow(s) => Some(s.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(
            slow,
            [
                "slow seq=1 rtt_us=1000 rep=2 gap_us=2999000",
                "slow seq=2 rtt_us=1000000 rep=1 gap_us=0",
                "slow seq=3 rtt_us=2000000 rep=1 gap_us=1000000",
                "slow seq=4 rtt_us=3000000 rep=0 gap_us=-",
            ]
        );
        let copies = events.iter().find_map(|e| match e {
            Event::Rtt { copies, .. } => Some(*copies),
            _ => None,
        });
        assert_eq!(
            copies.map(|c| c.to_string()).as_deref(),
            Some("fb=4 rep=4 gap_p50_us=8000 gap_max_us=2999000 lone=1 stale=0")
        );
    }

    fn switches(out: &[Vec<u8>], key: &SessionKey) -> Vec<Switch> {
        out.iter()
            .filter_map(|d| Switch::decode(d, key).ok())
            .collect()
    }

    fn with_pad(mut fb: Feedback, pad: u8) -> Feedback {
        fb.pad = pad;
        fb
    }

    #[test]
    fn chord_held_two_seconds_asks_for_the_other_pad_once() {
        let mut r = Rig::new();
        let key = r.connect();
        r.state.buttons = SWITCH_CHORD;
        assert!(switches(&r.at(Duration::ZERO), &key).is_empty());
        assert_eq!(r.s.deadline(), Instant::ZERO + ACTIVE_INTERVAL);
        r.clock.set(Instant::ZERO + (SWITCH_HOLD - MS));
        assert!(switches(&r.at(Duration::ZERO), &key).is_empty());
        assert_eq!(
            switches(&r.at(MS), &key),
            [Switch {
                session: 9,
                seq: 1,
                pad: pad::DS4
            }]
        );
        assert_eq!(r.s.events(), [Event::Switch { pad: pad::DS4 }]);
        let retry = r.at(SWITCH_RETRY);
        assert_eq!(
            switches(&retry, &key)[0].seq,
            1,
            "a retry keeps its sequence"
        );

        r.s.handle(&with_pad(feedback(9, 1, 0), pad::DS4).encode(&key));
        assert!(r.s.events().contains(&Event::Switched { pad: pad::DS4 }));
        for _ in 0..10 {
            assert!(switches(&r.at(SWITCH_RETRY), &key).is_empty(), "confirmed");
        }
        assert!(r.s.events().is_empty(), "the hold asks once");

        r.s.handle(&with_pad(feedback(9, 2, 0), pad::DS4).encode(&key));
        r.state.buttons = 0;
        r.at(4 * MS);
        r.state.buttons = SWITCH_CHORD;
        r.at(4 * MS);
        let back = switches(&r.at(SWITCH_HOLD), &key);
        assert_eq!((back[0].seq, back[0].pad), (2, pad::XBOX360));
    }

    #[test]
    fn switch_sequence_never_wraps_under_one_key() {
        let mut r = Rig::new();
        let key = r.connect();
        r.s.set_switch_seq(u32::MAX - 1);
        r.state.buttons = SWITCH_CHORD;
        r.at(Duration::ZERO);
        assert_eq!(switches(&r.at(SWITCH_HOLD), &key)[0].seq, u32::MAX);
        r.s.events();
        r.state.buttons = 0;
        assert_eq!(r.hellos(20 * MS).len(), 1);
        assert_eq!(r.s.events(), [Event::Handshake(Reason::Rekey)]);
    }

    #[test]
    fn unconfirmed_switch_gives_up_after_three_seconds() {
        let mut r = Rig::new();
        let key = r.connect();
        r.state.buttons = SWITCH_CHORD;
        r.at(Duration::ZERO);
        let mut sent = switches(&r.at(SWITCH_HOLD), &key).len();
        r.s.events();
        let mut seq = 0;
        while r.clock.now() < Instant::ZERO + SWITCH_HOLD + SWITCH_GIVE_UP {
            seq += 1;
            r.s.handle(&feedback(9, seq, 0).encode(&key));
            sent += switches(&r.at(4 * MS), &key).len();
        }
        assert_eq!(sent, 30, "every 100 ms for 3 s");
        assert!(
            r.s.events()
                .contains(&Event::SwitchFailed { pad: pad::DS4 })
        );
        assert!(switches(&r.at(SWITCH_RETRY), &key).is_empty());
    }

    #[test]
    fn chord_keeps_ps_from_the_game() {
        let mut r = Rig::new();
        let key = r.connect();
        r.state.buttons = button::PS;
        assert_eq!(r.states(Duration::ZERO, &key)[0].buttons, button::PS);
        r.state.buttons = SWITCH_CHORD | button::CROSS;
        assert_eq!(
            r.states(4 * MS, &key)[0].buttons,
            button::SHARE | button::CROSS
        );
    }

    #[test]
    fn switched_pad_is_requested_by_the_next_hello() {
        let mut r = Rig::new();
        let key = r.connect();
        r.s.handle(&with_pad(feedback(9, 1, 0), pad::XBOX360).encode(&key));
        assert!(
            r.s.events()
                .iter()
                .all(|e| !matches!(e, Event::Switched { .. }))
        );
        r.s.handle(&with_pad(feedback(9, 2, 0), 0).encode(&key));
        r.s.handle(&with_pad(feedback(9, 3, 0), pad::DS4).encode(&key));
        assert!(r.s.events().contains(&Event::Switched { pad: pad::DS4 }));
        let hello = r.hellos(SILENCE).remove(0);
        assert_eq!(hello.requested_pad, pad::DS4);
    }

    #[test]
    fn chord_before_a_session_sends_nothing() {
        let mut r = Rig::new();
        r.state.buttons = SWITCH_CHORD;
        r.at(Duration::ZERO);
        let out = r.at(SWITCH_HOLD);
        assert!(out.iter().all(|d| Hello::decode(d, &PSK).is_ok()));
        assert!(
            r.s.events()
                .iter()
                .all(|e| !matches!(e, Event::Switch { .. }))
        );
    }

    #[test]
    fn feedback_echoing_no_state_gives_no_round_trip() {
        let mut r = Rig::new();
        let key = r.connect();
        r.clock.advance(5 * MS);
        r.s.handle(&feedback(9, 1, 0).encode(&key));
        let sent = r.states(Duration::from_secs(1), &key)[0].time_us;
        r.clock.advance(2 * MS);
        r.s.handle(&feedback(9, 2, 0).encode(&key));
        let mut fb = feedback(9, 3, 0);
        fb.echo_time_us = sent;
        fb.hold_us = 500;
        r.s.handle(&fb.encode(&key));
        r.clock.set(Instant::ZERO + RTT_PERIOD);
        r.s.tick(&r.state);
        let rtt: Vec<Summary> =
            r.s.events()
                .into_iter()
                .filter_map(|e| match e {
                    Event::Rtt { rtt, .. } => Some(rtt),
                    _ => None,
                })
                .collect();
        assert_eq!(
            rtt,
            [Summary {
                count: 1,
                p50_us: 1_500,
                p99_us: 1_500,
                max_us: 1_500
            }],
            "the receiver echoes 0 until a state arrives, which is the sender's uptime and not a round trip"
        );
    }
}

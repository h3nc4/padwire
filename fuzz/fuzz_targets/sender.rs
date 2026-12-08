#![no_main]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Duration;

use libfuzzer_sys::fuzz_target;
use padwire_proto::{
    Feedback, Hello, HelloAck, NONCE_LEN, Psk, SessionKey, State, Switch, pad, seq_newer,
};
use padwire_sender::session::{Reason, SILENCE, SWITCH_CHORD, SWITCH_HOLD, TTL_UNIT};
use padwire_sender::{Caps, Event, PadState, Session};
use padwire_time::{Clock, FakeClock, Instant};

const PSK: Psk = Psk::new([3; 32]);
const PAD: u8 = 2;

type Nonce = [u8; NONCE_LEN];

struct Live {
    id: u16,
    host: Nonce,
    key: SessionKey,
    seq: u32,
    feedback_seq: u32,
    /// Whether a feedback of this session was applied, after which no hello-ack may move the sender.
    heard_feedback: bool,
    pad: u8,
    switch_seq: u32,
    /// The pad the last switch asked for, until a feedback gives it or the sender gives up.
    pending: Option<u8>,
}

/// The session the sender ought to be on, rebuilt from its events after checking each against the datagram that caused it.
#[derive(Default)]
struct Model {
    hello: Option<Nonce>,
    live: Option<Live>,
    heard: Option<Instant>,
    /// The pad a hello requests, which a confirmed switch changes.
    pad: u8,
    /// Since when the chord is held, and whether that hold already reached [`SWITCH_HOLD`].
    chord: Option<(Instant, bool)>,
}

#[derive(Clone, Copy)]
enum Cause<'a> {
    Datagram(&'a [u8]),
    Tick,
    Caps,
    Other,
}

impl Model {
    fn apply(&mut self, event: Event, cause: Cause, now: Instant, nonce_failing: bool) {
        match event {
            Event::Handshake(reason) => {
                match reason {
                    Reason::Silence => {
                        assert!(matches!(cause, Cause::Tick) && self.live.is_some());
                        assert!(self.heard.is_some_and(|h| now >= h + SILENCE));
                    }
                    Reason::Caps => assert!(matches!(cause, Cause::Caps)),
                    Reason::Rekey => {
                        assert!(matches!(cause, Cause::Tick));
                        let l = self.live.as_ref().expect("a rekey outside a session");
                        assert!(l.seq == u32::MAX || l.switch_seq == u32::MAX);
                    }
                    Reason::Start => panic!("a second start handshake"),
                }
                self.hello = None;
                self.live = None;
            }
            Event::NonceFailed => assert!(matches!(cause, Cause::Tick) && nonce_failing),
            Event::Connected { session, pad } => {
                let Cause::Datagram(d) = cause else {
                    panic!("connected outside a datagram");
                };
                let ack = HelloAck::decode(d, &PSK).expect("connected without a valid hello-ack");
                assert_eq!((ack.session, ack.pad), (session, pad));
                assert_eq!(Some(ack.client_nonce), self.hello, "ack to another hello");
                if let Some(l) = &self.live {
                    assert_ne!((l.id, l.host), (ack.session, ack.host_nonce));
                    assert!(
                        !l.heard_feedback,
                        "a hello-ack moved a session that heard feedback"
                    );
                }
                self.live = Some(Live {
                    id: ack.session,
                    host: ack.host_nonce,
                    key: ack.session_key(&PSK),
                    seq: 0,
                    feedback_seq: 0,
                    heard_feedback: false,
                    pad: ack.pad,
                    switch_seq: 0,
                    pending: None,
                });
                self.heard = Some(now);
            }
            Event::Feedback {
                seq,
                large,
                small,
                rgb,
                ttl,
            } => {
                let Cause::Datagram(d) = cause else {
                    panic!("feedback outside a datagram");
                };
                let l = self.live.as_mut().expect("feedback without a session");
                let fb = Feedback::decode(d, &l.key).expect("feedback applied with a bad tag");
                assert_eq!(fb.session, l.id);
                assert!(seq_newer(fb.seq, l.feedback_seq));
                assert_eq!(
                    (fb.seq, fb.large_motor, fb.small_motor, fb.lightbar),
                    (seq, large, small, rgb)
                );
                assert_eq!(TTL_UNIT * u32::from(fb.ttl), ttl);
                assert!(
                    !is_pad(fb.pad) || fb.pad == l.pad,
                    "pad change without a switched event"
                );
                if l.pending == Some(l.pad) {
                    l.pending = None;
                }
                l.feedback_seq = fb.seq;
                l.heard_feedback = true;
                self.heard = Some(now);
            }
            Event::Switch { pad } => {
                assert!(matches!(cause, Cause::Tick));
                let (since, reached) = self.chord.expect("a switch without the chord");
                assert!(
                    now >= since + SWITCH_HOLD && !reached,
                    "a switch before the hold"
                );
                let l = self.live.as_mut().expect("a switch without a session");
                assert_eq!(pad, other(l.pad));
                l.switch_seq = l.switch_seq.wrapping_add(1);
                l.pending = Some(pad);
            }
            Event::Switched { pad } => {
                let Cause::Datagram(d) = cause else {
                    panic!("switched outside a datagram");
                };
                let l = self.live.as_mut().expect("switched without a session");
                let fb = Feedback::decode(d, &l.key).expect("switched by a bad tag");
                assert!(is_pad(pad) && pad == fb.pad && pad != l.pad);
                l.pad = pad;
                self.pad = pad;
            }
            Event::SwitchFailed { pad } => {
                assert!(matches!(cause, Cause::Tick));
                let l = self
                    .live
                    .as_mut()
                    .expect("a failed switch without a session");
                assert_eq!(l.pending.take(), Some(pad));
            }
            Event::Rtt { .. } | Event::Slow(_) => {}
        }
    }

    fn sent(&mut self, datagram: &[u8], caps: Caps) {
        if let Ok(hello) = Hello::decode(datagram, &PSK) {
            assert!(self.live.is_none(), "hello from a live session");
            assert_eq!((hello.caps, hello.requested_pad), (caps.flags(), self.pad));
            if let Some(n) = self.hello {
                assert_eq!(n, hello.client_nonce, "retry with a new nonce");
            }
            self.hello = Some(hello.client_nonce);
            return;
        }
        let l = self.live.as_mut().expect("state without a session");
        if let Ok(switch) = Switch::decode(datagram, &l.key) {
            assert_eq!(switch.session, l.id);
            assert_eq!(Some(switch.pad), l.pending, "a switch nobody asked for");
            assert_eq!(switch.seq, l.switch_seq, "a switch outside its sequence");
            return;
        }
        let state = State::decode(datagram, &l.key).expect("state under another key");
        assert_eq!(state.session, l.id);
        assert_eq!(state.seq, l.seq.wrapping_add(1));
        assert_eq!(state.feedback_seq, l.feedback_seq);
        l.seq = state.seq;
    }
}

fn is_pad(p: u8) -> bool {
    matches!(p, pad::XBOX360 | pad::DS4)
}

fn other(p: u8) -> u8 {
    if p == pad::DS4 {
        pad::XBOX360
    } else {
        pad::DS4
    }
}

// Each step is an opcode with its operands, which builds a signed hello-ack or encrypted feedback, raw bytes, a
// replay, a clock step, a capability change or a press or release of the switch chord.
fuzz_target!(|data: &[u8]| {
    let clock = FakeClock::new();
    let mut caps = Caps {
        motion: true,
        touchpad: true,
        rumble: true,
        lightbar: true,
    };
    let failing = Arc::new(AtomicBool::new(false));
    let nonces = {
        let (failing, n) = (Arc::clone(&failing), AtomicU8::new(0));
        Box::new(move || {
            (!failing.load(Ordering::Relaxed))
                .then(|| [n.fetch_add(1, Ordering::Relaxed); NONCE_LEN])
        })
    };
    let mut s = Session::new(clock.clone(), PSK, PAD, caps, nonces);
    assert_eq!(s.events(), [Event::Handshake(Reason::Start)]);
    let mut m = Model {
        pad: PAD,
        ..Model::default()
    };
    let mut held = false;
    let mut hellos: Vec<Nonce> = Vec::new();
    let mut keys: Vec<(u16, SessionKey)> = Vec::new();
    let mut history: Vec<Vec<u8>> = Vec::new();

    let mut bytes = data.iter().copied();
    while let Some(op) = bytes.next() {
        let mut next = || bytes.next().unwrap_or(0);
        let mut datagram: Option<Vec<u8>> = None;
        let mut cause = Cause::Other;
        match op % 9 {
            0 => {
                let session = u16::from(next() % 4);
                let host_nonce = [next() % 4; NONCE_LEN];
                let pick = next();
                let client_nonce = match pick % 4 {
                    0 | 1 => m.hello.unwrap_or([pick; NONCE_LEN]),
                    2 => hellos
                        .get(usize::from(next()) % hellos.len().max(1))
                        .copied()
                        .unwrap_or_default(),
                    _ => [next(); NONCE_LEN],
                };
                let ack = HelloAck {
                    session,
                    host_nonce,
                    client_nonce,
                    pad: next(),
                };
                keys.push((session, ack.session_key(&PSK)));
                datagram = Some(ack.encode(&PSK).to_vec());
            }
            1 => {
                let Some((id, key)) = keys.get(usize::from(next()) % keys.len().max(1)) else {
                    continue;
                };
                let flags = next();
                let b = next();
                let seq = if b & 0x80 == 0 {
                    u32::from(b)
                } else {
                    u32::from_le_bytes([b, next(), next(), next()])
                };
                let fb = Feedback {
                    session: if flags & 1 == 0 {
                        *id
                    } else {
                        u16::from(next() % 4)
                    },
                    seq,
                    echo_time_us: clock
                        .now()
                        .wire_micros()
                        .wrapping_sub(u32::from(next()) * 1000),
                    hold_us: u32::from(next()) * 100,
                    large_motor: next(),
                    small_motor: next(),
                    lightbar: [next(), next(), next()],
                    ttl: next(),
                    pad: (flags >> 2) % 4,
                };
                let mut d = fb.encode(key).to_vec();
                if flags & 2 != 0 {
                    let at = usize::from(next()) % d.len();
                    d[at] ^= next() | 1;
                }
                datagram = Some(d);
            }
            2 => {
                let len = usize::from(next() % 72);
                datagram = Some((0..len).map(|_| next()).collect());
            }
            3 => {
                let Some(d) = history.get(usize::from(next()) % history.len().max(1)) else {
                    continue;
                };
                datagram = Some(d.clone());
            }
            4 => {
                let step = next();
                clock.advance(if step & 0x80 == 0 {
                    Duration::from_millis(u64::from(step))
                } else {
                    Duration::from_millis(50) * u32::from(step & 0x7f)
                });
                let mut state = if next() & 1 == 0 {
                    PadState::NEUTRAL
                } else {
                    PadState {
                        sticks: [0; 4],
                        ..PadState::NEUTRAL
                    }
                };
                if held {
                    state.buttons |= SWITCH_CHORD;
                    m.chord.get_or_insert((clock.now(), false));
                } else {
                    m.chord = None;
                }
                s.tick(&state);
                cause = Cause::Tick;
            }
            5 => s.frame(),
            6 => {
                let bit = next() % 4;
                caps = Caps {
                    motion: caps.motion ^ (bit == 0),
                    touchpad: caps.touchpad ^ (bit == 1),
                    rumble: caps.rumble ^ (bit == 2),
                    lightbar: caps.lightbar ^ (bit == 3),
                };
                s.set_caps(caps);
                cause = Cause::Caps;
            }
            7 => failing.store(next() & 1 == 1, Ordering::Relaxed),
            _ => held = !held,
        }
        if let Some(d) = &datagram {
            s.handle(d);
            cause = Cause::Datagram(d);
        }
        let now = clock.now();
        for event in s.events() {
            m.apply(event, cause, now, failing.load(Ordering::Relaxed));
        }
        let out = s.outgoing();
        assert!(out.is_empty() || matches!(cause, Cause::Tick));
        for d in &out {
            m.sent(d, s.caps());
        }
        if let Some(h) = m.hello
            && !hellos.contains(&h)
        {
            hellos.push(h);
        }
        if matches!(cause, Cause::Tick) {
            if let Some((since, reached)) = &mut m.chord {
                *reached |= now >= *since + SWITCH_HOLD;
            }
            assert!(s.deadline() >= now);
            if m.live.is_some() {
                assert!(
                    m.heard.is_some_and(|h| now < h + SILENCE),
                    "dead session kept"
                );
            }
        }
        assert_eq!(s.session(), m.live.as_ref().map(|l| l.id));
        assert_eq!(s.holds_pad(), m.heard.is_some_and(|h| now < h + SILENCE));
        if let Some(d) = datagram
            && history.len() < 32
        {
            history.push(d);
        }
    }
});

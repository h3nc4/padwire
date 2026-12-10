//! The receiver loop against a fake sender built on padwire-proto, with the null backend and a fake clock.
#![cfg(feature = "null")]

use std::io::{self, Write};
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use padwire_proto::{self as proto, Hello, HelloAck, Psk, SessionKey, buttons, state_flags};
use padwire_receiver::net::{
    self, Config, Downlink, Drops, Event, KEEPALIVE, NEUTRAL_AFTER, PENDING_GUARD, PENDING_SLOTS,
    PROBE_REPEAT, REACK_AFTER, REPEAT, RESEND_AFTER, Receiver, Resend, TTL, Transport,
    UNPLUG_AFTER,
};
use padwire_receiver::{Backend, Feedback, FeedbackSink, NullBackend, PadKind};
use padwire_time::{FakeClock, SystemClock};

const PSK: Psk = Psk::new([7; 32]);
const MS: Duration = Duration::from_millis(1);

#[derive(Default)]
struct Recorder(Mutex<Vec<(SocketAddr, Vec<u8>)>>);

impl Transport for Recorder {
    fn send(&self, to: SocketAddr, datagram: &[u8]) {
        self.0.lock().unwrap().push((to, datagram.to_vec()));
    }
}

impl Recorder {
    fn take(&self) -> Vec<(SocketAddr, Vec<u8>)> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

#[derive(Clone, Default)]
struct Shared(Arc<Mutex<Vec<u8>>>);

impl Write for Shared {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Shared {
    fn take_lines(&self) -> Vec<String> {
        let bytes = std::mem::take(&mut *self.0.lock().unwrap());
        String::from_utf8(bytes)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

/// Counts up from a seed, so every nonce and session id differs and runs repeat.
fn counter(seed: u8) -> net::Random {
    let mut n = seed;
    Box::new(move |buf: &mut [u8]| {
        for b in buf {
            n = n.wrapping_add(1);
            *b = n;
        }
    })
}

type Rx = Receiver<NullBackend<Shared>, FakeClock, Arc<Recorder>>;

struct Rig {
    rx: Rx,
    clock: FakeClock,
    sent: Arc<Recorder>,
    log: Shared,
    events: Vec<Event>,
    /// The last feedback seq seen, so [`Rig::feedback`] skips each resent copy as the sender does.
    feedback_seq: std::cell::Cell<u32>,
}

fn rig(config: Config) -> Rig {
    rig_with(config, Resend::default())
}

fn rig_with(config: Config, resend: Resend) -> Rig {
    let clock = FakeClock::new();
    let sent = Arc::new(Recorder::default());
    let downlink = Arc::new(Downlink::new(clock.clone(), Arc::clone(&sent)).with_resend(resend));
    let sink: FeedbackSink = {
        let d = Arc::clone(&downlink);
        Arc::new(move |fb| d.offer(fb))
    };
    let log = Shared::default();
    let backend = NullBackend::new(log.clone(), sink);
    let rx = Receiver::new(PSK, config, backend, downlink, counter(0));
    Rig {
        rx,
        clock,
        sent,
        log,
        events: Vec::new(),
        feedback_seq: std::cell::Cell::new(0),
    }
}

impl Rig {
    fn feed(&mut self, from: SocketAddr, datagram: &[u8]) {
        self.rx.on_datagram(from, datagram);
        self.drain();
    }

    fn advance(&mut self, by: Duration) {
        self.clock.advance(by);
        self.rx.tick();
        self.drain();
    }

    fn drain(&mut self) {
        let events = &mut self.events;
        self.rx.drain_events(|e| events.push(*e));
    }

    fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    /// Feedback sent since the last call, decoded under `key`, leaving out copies of a seq already seen.
    fn feedback(&self, key: &SessionKey) -> Vec<proto::Feedback> {
        self.all_feedback(key)
            .into_iter()
            .filter(|fb| {
                let copy = fb.seq == self.feedback_seq.get();
                self.feedback_seq.set(fb.seq);
                !copy
            })
            .collect()
    }

    fn all_feedback(&self, key: &SessionKey) -> Vec<proto::Feedback> {
        self.sent
            .take()
            .iter()
            .map(|(_, d)| {
                proto::Feedback::decode(d, key).expect("a feedback under the session key")
            })
            .collect()
    }
}

fn addr(port: u16) -> SocketAddr {
    SocketAddr::from(([192, 168, 0, 9], port))
}

/// The sender's half of a session.
struct Sender {
    psk: Psk,
    nonce: [u8; 16],
    requested: u8,
    session: u16,
    key: Option<SessionKey>,
    seq: u32,
}

impl Sender {
    fn new(nonce: u8) -> Self {
        Self {
            psk: PSK,
            nonce: [nonce; 16],
            requested: proto::pad::RECEIVER_CHOICE,
            session: 0,
            key: None,
            seq: 0,
        }
    }

    fn hello(&self) -> [u8; Hello::LEN] {
        Hello {
            caps: proto::hello_flags::ALL,
            client_nonce: self.nonce,
            requested_pad: self.requested,
        }
        .encode(&self.psk)
    }

    fn accept(&mut self, datagram: &[u8]) -> HelloAck {
        let ack = HelloAck::decode(datagram, &self.psk).expect("a hello-ack under the psk");
        assert_eq!(ack.client_nonce, self.nonce);
        self.session = ack.session;
        self.key = Some(ack.session_key(&self.psk));
        ack
    }

    fn key(&self) -> &SessionKey {
        self.key.as_ref().unwrap()
    }

    fn state_at(&self, seq: u32, buttons: u32) -> [u8; proto::State::LEN] {
        proto::State {
            session: self.session,
            flags: 0,
            seq,
            time_us: seq.wrapping_add(1000),
            buttons,
            sticks: [128; 4],
            l2: 0,
            r2: 0,
            hat: proto::hat::CENTRED,
            battery: 0,
            gyro: [0; 3],
            accel: [0; 3],
            touches: [proto::Touch::default(); 2],
            feedback_seq: 0,
        }
        .encode(self.key())
    }

    fn timed_state(&mut self, time_us: u32) -> [u8; proto::State::LEN] {
        self.seq = self.seq.wrapping_add(1);
        let mut state = proto::State::decode(&self.state_at(self.seq, 0), self.key()).unwrap();
        state.time_us = time_us;
        state.encode(self.key())
    }

    fn state(&mut self, buttons: u32) -> [u8; proto::State::LEN] {
        self.seq = self.seq.wrapping_add(1);
        self.state_at(self.seq, buttons)
    }

    fn switch(&self, seq: u32, pad: u8) -> [u8; proto::Switch::LEN] {
        proto::Switch {
            session: self.session,
            seq,
            pad,
        }
        .encode(self.key())
    }
}

/// A rig with a session open to `sender` at port 5000.
fn connected(config: Config, sender: &mut Sender) -> Rig {
    connected_with(config, Resend::default(), sender)
}

fn connected_with(config: Config, resend: Resend, sender: &mut Sender) -> Rig {
    let mut r = rig_with(config, resend);
    r.feed(addr(5000), &sender.hello());
    let sent = r.sent.take();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, addr(5000));
    sender.accept(&sent[0].1);
    r.take_events();
    r
}

fn state_lines(lines: &[String]) -> Vec<&String> {
    lines.iter().filter(|l| l.contains("\"state\"")).collect()
}

#[test]
fn handshake_acks_and_derives_session_key() {
    let mut r = rig(Config::default());
    let mut s = Sender::new(1);
    r.feed(addr(5000), &s.hello());
    let sent = r.sent.take();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1.len(), HelloAck::LEN);
    let ack = s.accept(&sent[0].1);
    assert_eq!(ack.pad, proto::pad::XBOX360);
    assert_ne!(ack.session, 0);
    assert_eq!(r.rx.session(), Some(ack.session));
    assert!(matches!(
        r.take_events()[..],
        [Event::Session {
            replaced: None,
            pad: PadKind::X360,
            caps: 0x0f,
            ..
        }]
    ));

    r.feed(addr(5000), &s.state(buttons::CROSS));
    assert_eq!(r.take_events(), [Event::Plug(PadKind::X360)]);
    let lines = r.log.take_lines();
    assert_eq!(lines[0], r#"{"event":"plug","pad":"x360"}"#);
    assert!(lines.last().unwrap().contains(r#""buttons":1,"#));
}

#[test]
fn held_time_ignores_the_clock_until_released() {
    let mut r = rig(Config::default());
    let held = r.rx.hold();
    r.clock.advance(5 * MS);
    assert_eq!(r.rx.now(), held);
    r.rx.release();
    assert_eq!(r.rx.now(), held + 5 * MS);
}

#[test]
fn requested_pad_wins_over_default() {
    let mut s = Sender::new(1);
    s.requested = proto::pad::DS4;
    let mut r = connected(Config::default(), &mut s);
    r.feed(addr(5000), &s.state(0));
    assert_eq!(r.take_events(), [Event::Plug(PadKind::Ds4)]);
}

#[test]
fn wrong_psk_never_acks_or_moves_the_pad() {
    let mut r = rig(Config::default());
    let mut s = Sender::new(1);
    s.psk = Psk::new([8; 32]);
    for _ in 0..5 {
        r.feed(addr(5000), &s.hello());
    }
    // A state under a key derived from the wrong psk, for every session id it might guess.
    s.key = Some(SessionKey::new([9; 32]));
    for id in [0, 1, 2] {
        s.session = id;
        let st = s.state(buttons::CROSS);
        r.feed(addr(5000), &st);
    }
    assert!(r.sent.take().is_empty());
    assert_eq!(r.rx.session(), None);
    assert!(r.log.take_lines().is_empty());
    r.advance(Duration::from_secs(1));
    assert_eq!(
        r.take_events(),
        [Event::Dropped(Drops {
            forged: 5,
            session: 3,
            ..Drops::default()
        })]
    );
}

#[test]
fn replay_within_a_session_is_rejected() {
    let mut s = Sender::new(1);
    let mut r = connected(Config::default(), &mut s);
    let first = s.state_at(5, buttons::CROSS);
    r.feed(addr(5000), &first);
    r.feed(addr(5000), &first);
    r.feed(addr(5000), &s.state_at(3, buttons::CIRCLE));
    r.feed(addr(5000), &s.state_at(6, buttons::SQUARE));
    r.feed(addr(5000), &first);
    let lines = r.log.take_lines();
    let states = state_lines(&lines);
    assert_eq!(states.len(), 2);
    assert!(states[0].contains(r#""buttons":1,"#));
    assert!(states[1].contains(r#""buttons":4,"#));
}

#[test]
fn replay_across_sessions_is_rejected() {
    let mut old = Sender::new(1);
    let mut r = connected(Config::default(), &mut old);
    let old_hello = old.hello();
    let captured = old.state(buttons::CROSS);
    r.feed(addr(5000), &captured);
    let first_id = r.rx.session().unwrap();

    let mut new = Sender::new(2);
    r.feed(addr(5001), &new.hello());
    new.accept(&r.sent.take()[0].1);
    assert_ne!(new.session, first_id);
    r.feed(addr(5001), &new.state(0));
    r.log.take_lines();
    r.take_events();

    r.feed(addr(5000), &captured);
    assert!(state_lines(&r.log.take_lines()).is_empty());
    // The old hello was valid once, and replaying it must not reopen that session.
    r.advance(REACK_AFTER);
    r.feed(addr(5000), &old_hello);
    assert_eq!(r.rx.session(), Some(new.session));
    assert!(r.sent.take().iter().all(|(to, _)| *to == addr(5001)));
    r.advance(Duration::from_secs(1));
    assert!(r.take_events().contains(&Event::Dropped(Drops {
        session: 1,
        replay: 1,
        ..Drops::default()
    })));
}

#[test]
fn sequence_wraps_and_stale_states_are_dropped() {
    let mut s = Sender::new(1);
    let mut r = connected(Config::default(), &mut s);
    for seq in [u32::MAX - 1, u32::MAX, 0, 1] {
        r.feed(addr(5000), &s.state_at(seq, buttons::CROSS));
    }
    for seq in [u32::MAX, 0, 1, 1 + (1 << 31)] {
        r.feed(addr(5000), &s.state_at(seq, buttons::CIRCLE));
    }
    let lines = r.log.take_lines();
    let states = state_lines(&lines);
    assert_eq!(states.len(), 4);
    assert!(states.iter().all(|l| l.contains(r#""buttons":1,"#)));
    r.advance(Duration::from_secs(1));
    assert!(r.take_events().contains(&Event::Dropped(Drops {
        stale: 4,
        ..Drops::default()
    })));
}

#[test]
fn switch_replugs_the_other_pad_and_names_it_in_feedback() {
    let mut s = Sender::new(1);
    let mut r = connected(Config::default(), &mut s);
    let key = s.key().clone();
    r.feed(addr(5000), &s.state(0));
    r.rx.backend().inject_feedback(Feedback {
        large: 200,
        ..Feedback::default()
    });
    r.log.take_lines();
    r.take_events();
    r.feedback(&key);

    r.feed(addr(5000), &s.switch(1, proto::pad::DS4));
    assert_eq!(
        r.take_events(),
        [
            Event::Switch {
                id: s.session,
                pad: PadKind::Ds4
            },
            Event::Plug(PadKind::Ds4)
        ]
    );
    assert_eq!(
        r.log.take_lines(),
        [
            r#"{"event":"unplug","pad":"x360"}"#,
            r#"{"event":"plug","pad":"ds4"}"#
        ]
    );
    let fb = r.feedback(&key);
    assert_eq!(fb.len(), 1, "one feedback at once");
    assert_eq!((fb[0].pad, fb[0].large_motor), (proto::pad::DS4, 0));
    r.feed(addr(5000), &s.state(buttons::CROSS));
    assert!(r.log.take_lines()[0].contains(r#""pad":"ds4","buttons":1,"#));

    r.feed(addr(5000), &s.switch(2, proto::pad::DS4));
    assert_eq!(
        r.take_events(),
        [Event::Switch {
            id: s.session,
            pad: PadKind::Ds4
        }]
    );
    assert!(r.log.take_lines().is_empty(), "the same type stays plugged");
    assert_eq!(r.feedback(&key)[0].pad, proto::pad::DS4);
    r.advance(KEEPALIVE);
    assert_eq!(r.feedback(&key)[0].pad, proto::pad::DS4);
}

#[test]
fn switch_before_the_first_state_picks_the_pad_it_plugs() {
    let mut s = Sender::new(1);
    let mut r = connected(Config::default(), &mut s);
    r.feed(addr(5000), &s.switch(1, proto::pad::DS4));
    assert!(r.log.take_lines().is_empty());
    r.take_events();
    r.feed(addr(5000), &s.state(0));
    assert_eq!(r.take_events(), [Event::Plug(PadKind::Ds4)]);
}

#[test]
fn switch_keeps_the_silence_timers() {
    let mut s = Sender::new(1);
    let mut r = connected(Config::default(), &mut s);
    r.feed(addr(5000), &s.state(buttons::CROSS));
    r.advance(NEUTRAL_AFTER - 10 * MS);
    r.feed(addr(5000), &s.switch(1, proto::pad::DS4));
    r.take_events();
    r.advance(10 * MS);
    assert_eq!(r.take_events(), [Event::Neutral]);
}

#[test]
fn replayed_forged_and_foreign_switches_are_dropped() {
    let mut s = Sender::new(1);
    let mut r = connected(Config::default(), &mut s);
    r.feed(addr(5000), &s.state(0));
    let applied = s.switch(5, proto::pad::DS4);
    r.feed(addr(5000), &applied);
    r.take_events();
    r.log.take_lines();

    r.feed(addr(5000), &applied);
    r.feed(addr(5000), &s.switch(4, proto::pad::XBOX360));
    r.feed(addr(5000), &s.switch(5 + (1 << 31), proto::pad::XBOX360));
    let mut forged = s.switch(6, proto::pad::XBOX360);
    forged[proto::Switch::LEN - 1] ^= 1;
    r.feed(addr(5000), &forged);
    let other = |session, key: &SessionKey| {
        proto::Switch {
            session,
            seq: 6,
            pad: proto::pad::XBOX360,
        }
        .encode(key)
    };
    r.feed(
        addr(5000),
        &other(s.session, &SessionKey::new(*PSK.as_bytes())),
    );
    r.feed(addr(5000), &other(s.session ^ 1, s.key()));
    r.feed(addr(5000), &s.switch(7, 0));
    r.feed(addr(5000), &s.switch(8, 3));

    // A waiting session's switch does not end its wait, and the old session's switch dies with it.
    let mut waiting = Sender::new(2);
    r.sent.take();
    r.feed(addr(5001), &waiting.hello());
    waiting.accept(&r.sent.take()[0].1);
    r.feed(addr(5001), &waiting.switch(1, proto::pad::DS4));
    assert_eq!(r.rx.pending().collect::<Vec<_>>(), [waiting.session]);
    assert!(r.log.take_lines().is_empty());
    r.feed(addr(5001), &waiting.state(0));
    r.feed(addr(5000), &s.switch(9, proto::pad::DS4));

    let events = r.take_events();
    assert!(
        !events.iter().any(|e| matches!(e, Event::Switch { .. })),
        "{events:?}"
    );
    assert_eq!(r.rx.backend().plugged(), Some(PadKind::X360));
    r.advance(Duration::from_secs(1));
    assert!(r.take_events().contains(&Event::Dropped(Drops {
        stale: 3,
        forged: 2,
        session: 3,
        malformed: 2,
        ..Drops::default()
    })));
}

#[test]
fn silence_goes_neutral_at_500_ms_and_unplugs_at_30_s() {
    let mut s = Sender::new(1);
    let mut r = connected(Config::default(), &mut s);
    r.feed(addr(5000), &s.state(buttons::CROSS));
    r.log.take_lines();
    r.take_events();
    let start = r.rx.now();
    assert!(r.rx.deadline().unwrap() <= start + NEUTRAL_AFTER);

    r.advance(NEUTRAL_AFTER - MS);
    assert!(!r.take_events().contains(&Event::Neutral));
    r.advance(MS);
    assert_eq!(r.take_events(), [Event::Neutral]);
    let lines = r.log.take_lines();
    assert_eq!(state_lines(&lines).len(), 1);
    assert!(lines[0].contains(r#""buttons":0,"#));

    r.advance(UNPLUG_AFTER - NEUTRAL_AFTER - MS);
    assert!(r.take_events().is_empty());
    r.advance(MS);
    assert_eq!(r.take_events(), [Event::Unplug]);
    assert_eq!(r.log.take_lines(), [r#"{"event":"unplug","pad":"x360"}"#]);

    r.feed(addr(5000), &s.state(buttons::CROSS));
    assert_eq!(r.take_events(), [Event::Plug(PadKind::X360)]);
}

#[test]
fn a_new_hello_replaces_the_session() {
    let mut a = Sender::new(1);
    let mut r = connected(Config::default(), &mut a);
    for _ in 0..10 {
        r.feed(addr(5000), &a.state(buttons::CROSS));
    }
    let old_id = a.session;
    r.take_events();
    r.log.take_lines();

    let mut b = Sender::new(2);
    r.feed(addr(6000), &b.hello());
    b.accept(&r.sent.take()[0].1);
    assert_ne!(b.session, old_id);
    assert!(r.take_events().is_empty());
    assert_eq!(
        (r.rx.session(), r.rx.pending().collect::<Vec<_>>()),
        (Some(old_id), vec![b.session])
    );
    // The live session keeps working until the new one sends a state, which a replayed hello never does.
    r.feed(addr(5000), &a.state(buttons::CIRCLE));
    assert_eq!(state_lines(&r.log.take_lines()).len(), 1);

    // The new session counts from 1 again, below the old session's last sequence.
    r.feed(addr(6000), &b.state(buttons::SQUARE));
    assert!(matches!(
        r.take_events()[..],
        [Event::Session { replaced: Some(id), .. }] if id == old_id
    ));
    assert_eq!(
        (r.rx.session(), r.rx.pending().count()),
        (Some(b.session), 0)
    );
    r.feed(addr(5000), &a.state(buttons::CROSS));
    let lines = r.log.take_lines();
    assert_eq!(lines.len(), 1, "the pad stays plugged: {lines:?}");
    assert!(lines[0].contains(r#""buttons":4,"#));

    let mut c = Sender::new(3);
    c.requested = proto::pad::DS4;
    r.feed(addr(6000), &c.hello());
    c.accept(&r.sent.take()[0].1);
    r.feed(addr(6000), &c.state(0));
    let events = r.take_events();
    assert!(events.contains(&Event::Unplug));
    assert!(events.contains(&Event::Plug(PadKind::Ds4)));
}

/// Feeds the hello of `s` from `from` and returns whether it got a hello-ack, accepting it if so.
fn shake(r: &mut Rig, from: SocketAddr, s: &mut Sender) -> bool {
    r.feed(from, &s.hello());
    let acks: Vec<_> = r
        .sent
        .take()
        .into_iter()
        .filter(|(_, d)| HelloAck::decode(d, &PSK).is_ok())
        .collect();
    if let Some((_, d)) = acks.first() {
        s.accept(d);
    }
    !acks.is_empty()
}

#[test]
fn replays_inside_the_window_never_evict_a_real_hello() {
    for live in [false, true] {
        let mut r = rig(Config::default());
        if live {
            let mut a = Sender::new(1);
            assert!(shake(&mut r, addr(5000), &mut a));
            r.feed(addr(5000), &a.state(0));
        }
        let mut real = Sender::new(2);
        assert!(shake(&mut r, addr(5000), &mut real));
        // More replays than there are slots, all between the real hello and its first state.
        for n in 0..PENDING_SLOTS as u8 + 2 {
            r.advance(MS);
            shake(&mut r, addr(5000), &mut Sender::new(10 + n));
        }
        r.log.take_lines();
        r.feed(addr(5000), &real.state(buttons::CROSS));
        assert_eq!(r.rx.session(), Some(real.session), "live={live}");
        let lines = r.log.take_lines();
        assert!(state_lines(&lines)[0].contains(r#""buttons":1,"#));
        r.advance(Duration::from_secs(1));
        let busy = r.take_events().iter().find_map(|e| match e {
            Event::Dropped(d) => Some(d.busy),
            _ => None,
        });
        // Without a live session the real hello is current, so one more replay fits.
        let expect = if live { 3 } else { 2 };
        assert_eq!(busy, Some(expect), "live={live}");
    }
}

#[test]
fn replays_before_a_hello_delay_it_by_their_guard_at_most() {
    let mut a = Sender::new(1);
    let mut r = connected(Config::default(), &mut a);
    r.feed(addr(5000), &a.state(0));
    for n in 0..PENDING_SLOTS as u8 {
        assert!(shake(&mut r, addr(5000), &mut Sender::new(10 + n)));
    }
    let mut real = Sender::new(2);
    assert!(!shake(&mut r, addr(5000), &mut real), "every slot is young");
    // A replay sent again is reacked, which must not renew its guard.
    r.advance(PENDING_GUARD - MS);
    shake(&mut r, addr(5000), &mut Sender::new(10));
    assert!(!shake(&mut r, addr(5000), &mut real));
    r.advance(MS);
    assert!(
        shake(&mut r, addr(5000), &mut real),
        "the sender's retry a second later gets in"
    );
    assert_eq!(r.rx.pending().count(), PENDING_SLOTS);
    r.feed(addr(5000), &real.state(0));
    assert_eq!(r.rx.session(), Some(real.session));
    assert_eq!(r.rx.pending().count(), PENDING_SLOTS - 1);
}

#[test]
fn a_repeated_hello_gets_the_same_ack_at_a_limited_rate() {
    let mut s = Sender::new(1);
    let mut r = rig(Config::default());
    r.feed(addr(5000), &s.hello());
    let first = r.sent.take();
    r.feed(addr(5000), &s.hello());
    assert!(r.sent.take().is_empty());
    r.clock.advance(REACK_AFTER);
    r.feed(addr(5000), &s.hello());
    let again = r.sent.take();
    assert_eq!(again, first);
    s.accept(&again[0].1);
    assert_eq!(r.rx.session(), Some(s.session));
}

#[test]
fn feedback_echoes_time_and_repeats_while_rumbling() {
    let mut s = Sender::new(1);
    let mut r = connected(Config::default(), &mut s);
    let st = s.state(0);
    r.feed(addr(5000), &st);
    let key = s.key().clone();
    assert_eq!(r.feedback(&key).len(), 0);

    r.clock.advance(2 * MS);
    r.rx.backend().inject_feedback(Feedback {
        large: 200,
        small: 100,
        lightbar: Some([1, 2, 3]),
    });
    let fb = r.feedback(&key);
    assert_eq!(fb.len(), 1);
    assert_eq!(fb[0].session, s.session);
    assert_eq!(fb[0].seq, 1);
    assert_eq!(fb[0].echo_time_us, 1001);
    assert_eq!(fb[0].hold_us, 2000);
    assert_eq!((fb[0].large_motor, fb[0].small_motor), (200, 100));
    assert_eq!(fb[0].lightbar, [1, 2, 3]);
    assert_eq!(fb[0].ttl, TTL);

    r.advance(REPEAT - MS);
    assert!(r.feedback(&key).is_empty());
    r.advance(MS);
    let fb = r.feedback(&key);
    assert_eq!(fb.len(), 1);
    assert_eq!(fb[0].seq, 2);
    assert_eq!(fb[0].hold_us, 52_000);

    r.rx.backend().inject_feedback(Feedback::default());
    assert_eq!(r.feedback(&key)[0].large_motor, 0);
    r.advance(REPEAT);
    assert!(r.feedback(&key).is_empty());
    r.advance(KEEPALIVE - REPEAT);
    assert_eq!(r.feedback(&key).len(), 1);
}

#[test]
fn feedback_starts_right_after_the_handshake_and_follows_the_sender() {
    let mut s = Sender::new(1);
    let mut r = connected(Config::default(), &mut s);
    r.advance(MS);
    let fb = r.feedback(&s.key().clone());
    assert_eq!(fb.len(), 1);
    assert_eq!(fb[0].lightbar, net::DEFAULT_LIGHTBAR);

    r.feed(addr(5002), &s.state(0));
    assert!(r.take_events().contains(&Event::Moved { peer: addr(5002) }));
    r.rx.backend().inject_feedback(Feedback {
        large: 1,
        ..Feedback::default()
    });
    assert_eq!(r.sent.take()[0].0, addr(5002));
}

#[test]
fn keepalive_every_second_with_motors_off_echoes_newest_state() {
    let mut s = Sender::new(1);
    let mut r = connected(Config::default(), &mut s);
    let key = s.key().clone();
    r.advance(MS);
    assert_eq!(r.feedback(&key).len(), 1);
    r.feed(addr(5000), &s.state(0));
    r.feed(addr(5000), &s.state(0));
    // A stale state is dropped and leaves the echo alone.
    r.feed(addr(5000), &s.state_at(1, 0));
    let mut seqs = Vec::new();
    for second in 1..=4u32 {
        r.advance(KEEPALIVE - MS);
        assert!(
            r.feedback(&key).is_empty(),
            "early keepalive in second {second}"
        );
        r.advance(MS);
        let fb = r.feedback(&key);
        assert_eq!(fb.len(), 1);
        assert_eq!((fb[0].large_motor, fb[0].small_motor), (0, 0));
        assert_eq!(fb[0].echo_time_us, 1002);
        assert_eq!(fb[0].hold_us, second * 1_000_000);
        seqs.push(fb[0].seq);
    }
    assert_eq!(seqs, [2, 3, 4, 5]);
}

#[test]
fn every_feedback_measures_the_link_and_not_its_own_age() {
    const UP: Duration = Duration::from_millis(3);
    const DOWN: Duration = Duration::from_millis(5);
    let mut s = Sender::new(1);
    let mut r = connected(Config::default(), &mut s);
    let key = s.key().clone();
    let rumble = Feedback {
        large: 90,
        ..Feedback::default()
    };
    let mut in_flight = std::collections::VecDeque::new();
    let mut trips = Vec::new();
    let mut first = true;
    for ms in 1..=4_000u64 {
        r.advance(MS);
        let now = r.rx.now().as_micros();
        // States every 20 ms, except for a 400 ms gap that ages the echo.
        if ms % 20 == 0 && !(2_000..2_400).contains(&ms) {
            in_flight.push_back((now + UP.as_micros() as u64, s.timed_state(now as u32)));
        }
        while in_flight.front().is_some_and(|(at, _)| *at <= now) {
            let (_, d) = in_flight.pop_front().unwrap();
            r.feed(addr(5000), &d);
        }
        match ms {
            1_234 | 2_100 => r.rx.backend().inject_feedback(rumble),
            1_500 | 2_300 => r.rx.backend().inject_feedback(Feedback::default()),
            _ => {}
        }
        for fb in r.feedback(&key) {
            if std::mem::take(&mut first) {
                assert_eq!(
                    (fb.echo_time_us, fb.hold_us),
                    (0, 0),
                    "no state has arrived yet"
                );
                continue;
            }
            let arrival = now + DOWN.as_micros() as u64;
            trips.push(arrival - u64::from(fb.echo_time_us) - u64::from(fb.hold_us));
        }
    }
    assert!(trips.len() > 10, "only {} feedbacks", trips.len());
    assert!(
        trips.iter().all(|&t| t == (UP + DOWN).as_micros() as u64),
        "{trips:?}"
    );
}

#[test]
fn every_feedback_goes_out_again_after_two_ms() {
    let mut s = Sender::new(1);
    let mut r = connected(Config::default(), &mut s);
    let key = s.key().clone();
    r.feed(addr(5000), &s.state(0));
    r.advance(MS);
    let first = r.sent.take();
    assert_eq!(first.len(), 1);
    assert_eq!(r.rx.deadline(), Some(r.rx.now() + RESEND_AFTER));
    r.advance(RESEND_AFTER - MS);
    assert!(r.sent.take().is_empty());
    r.advance(MS);
    assert_eq!(r.sent.take(), first, "the copy is the same datagram");
    r.advance(KEEPALIVE - RESEND_AFTER - MS);
    assert!(r.sent.take().is_empty(), "one copy only");
    r.advance(MS);
    r.rx.backend().inject_feedback(Feedback {
        large: 9,
        ..Feedback::default()
    });
    r.advance(RESEND_AFTER);
    let fb = r.all_feedback(&key);
    let seqs: Vec<u32> = fb.iter().map(|f| f.seq).collect();
    assert_eq!(seqs, [2, 3, 3], "only the newest feedback goes out again");
}

#[test]
fn resend_sets_the_copies_and_their_gap() {
    let mut s = Sender::new(1);
    let three = Resend {
        copies: 3,
        after: 5 * MS,
    };
    let mut r = connected_with(Config::default(), three, &mut s);
    r.feed(addr(5000), &s.state(0));
    r.advance(MS);
    let first = r.sent.take();
    assert_eq!(first.len(), 1);
    r.advance(5 * MS);
    assert_eq!(r.sent.take(), first);
    r.advance(4 * MS);
    assert!(r.sent.take().is_empty());
    r.advance(MS);
    assert_eq!(r.sent.take(), first, "the third copy");
    r.advance(KEEPALIVE - 12 * MS);
    assert!(r.sent.take().is_empty(), "two copies only");

    let mut s = Sender::new(1);
    let at_once = Resend {
        copies: 9,
        after: Duration::ZERO,
    };
    let mut r = connected_with(Config::default(), at_once, &mut s);
    r.feed(addr(5000), &s.state(0));
    r.advance(MS);
    let sent = r.sent.take();
    assert_eq!(
        sent.len(),
        3,
        "a zero gap sends all copies at once, capped at three"
    );
    assert!(sent.iter().all(|d| *d == sent[0]));
    r.advance(KEEPALIVE - 2 * MS);
    assert!(r.sent.take().is_empty());

    let mut s = Sender::new(1);
    let one = Resend {
        copies: 1,
        after: RESEND_AFTER,
    };
    let mut r = connected_with(Config::default(), one, &mut s);
    r.feed(addr(5000), &s.state(0));
    r.advance(MS);
    assert_eq!(r.sent.take().len(), 1);
    r.advance(RESEND_AFTER);
    assert!(r.sent.take().is_empty(), "one copy, none resent");
}

#[test]
fn latency_probe_rumbles_while_touchpad_is_down() {
    let mut s = Sender::new(1);
    let config = Config {
        latency_probe: true,
        ..Config::default()
    };
    let mut r = connected(config, &mut s);
    let key = s.key().clone();
    r.feed(addr(5000), &s.state(0));
    r.feed(addr(5000), &s.state(buttons::TOUCHPAD));
    let fb = r.feedback(&key);
    assert_eq!(fb.len(), 1);
    assert_eq!((fb[0].large_motor, fb[0].small_motor), (255, 255));
    r.feed(addr(5000), &s.state(buttons::TOUCHPAD | buttons::CROSS));
    assert!(r.feedback(&key).is_empty());
    r.feed(addr(5000), &s.state(0));
    assert_eq!(r.feedback(&key)[0].large_motor, 0);
    let events = r.take_events();
    assert!(events.contains(&Event::Probe { on: true }));
    assert!(events.contains(&Event::Probe { on: false }));
}

#[test]
fn latency_probe_sets_its_rumble_again_while_the_touchpad_is_held() {
    let mut s = Sender::new(1);
    let config = Config {
        latency_probe: true,
        ..Config::default()
    };
    let mut r = connected(config, &mut s);
    let key = s.key().clone();
    r.feed(addr(5000), &s.state(buttons::TOUCHPAD));
    assert_eq!(r.feedback(&key)[0].large_motor, 255);
    for _ in 0..65 {
        r.advance(20 * MS);
        r.feed(addr(5000), &s.state(buttons::TOUCHPAD));
    }
    assert!(r.feedback(&key).iter().all(|fb| fb.large_motor == 255));
    // Windows can turn the motors off while the button is still down.
    r.rx.backend().inject_feedback(Feedback::default());
    assert_eq!(r.feedback(&key)[0].large_motor, 0);
    r.feed(addr(5000), &s.state(buttons::TOUCHPAD));
    r.advance(PROBE_REPEAT - MS);
    assert!(r.feedback(&key).iter().all(|fb| fb.large_motor == 0));
    r.advance(MS);
    let fb = r.feedback(&key);
    assert_eq!(fb.last().map(|f| f.large_motor), Some(255), "{fb:?}");
    r.feed(addr(5000), &s.state(0));
    assert_eq!(r.feedback(&key)[0].large_motor, 0);
    r.advance(PROBE_REPEAT * 3);
    assert!(r.feedback(&key).iter().all(|fb| fb.large_motor == 0));
    let probes = r
        .take_events()
        .into_iter()
        .filter(|e| matches!(e, Event::Probe { .. }))
        .count();
    assert_eq!(probes, 2, "only changes of the button are logged");
}

#[test]
fn other_sources_are_dropped_when_one_is_allowed() {
    let mut r = rig(Config {
        allowed: Some(addr(0).ip()),
        ..Config::default()
    });
    let s = Sender::new(1);
    r.feed(SocketAddr::from(([10, 0, 0, 1], 5000)), &s.hello());
    assert!(r.sent.take().is_empty());
    r.feed(addr(5000), &s.hello());
    assert_eq!(r.sent.take().len(), 1);
}

#[test]
fn malformed_and_wrong_direction_datagrams_are_dropped() {
    let mut s = Sender::new(1);
    let mut r = connected(Config::default(), &mut s);
    let ack = HelloAck {
        session: s.session,
        host_nonce: [0; 16],
        client_nonce: [0; 16],
        pad: 1,
    }
    .encode(&PSK);
    let feedback = proto::Feedback {
        session: s.session,
        seq: 1,
        echo_time_us: 0,
        hold_us: 0,
        large_motor: 255,
        small_motor: 255,
        lightbar: [255; 3],
        ttl: TTL,
        pad: proto::pad::XBOX360,
    }
    .encode(s.key.as_ref().unwrap());
    let mut bad_tag = feedback;
    bad_tag[proto::Feedback::LEN - 1] ^= 1;
    r.feed(addr(5000), &ack);
    r.feed(addr(5000), &feedback);
    r.feed(addr(5000), &bad_tag);
    r.feed(addr(5000), &[]);
    r.feed(addr(5000), &[0x50; 300]);
    let mut long = s.state(0).to_vec();
    long.push(0);
    r.feed(addr(5000), &long);
    assert!(r.sent.take().is_empty());
    assert_eq!(r.rx.downlink().current(), Feedback::default());
    r.advance(Duration::from_secs(1));
    assert!(r.take_events().contains(&Event::Dropped(Drops {
        malformed: 3,
        direction: 3,
        ..Drops::default()
    })));
}

#[test]
fn state_fields_follow_their_flags() {
    let st = proto::State {
        session: 1,
        flags: state_flags::MOTION | state_flags::TOUCH,
        seq: 1,
        time_us: 0,
        buttons: buttons::PS | 1 << 20,
        sticks: [1, 2, 3, 4],
        l2: 5,
        r2: 6,
        hat: 200,
        battery: 0x15,
        gyro: [1, 2, 3],
        accel: [4, 5, 6],
        touches: [
            proto::Touch {
                id: 0x85,
                x: 100,
                y: 200,
            },
            proto::Touch::default(),
        ],
        feedback_seq: 0,
    };
    let p = net::pad_state(&st);
    assert_eq!(p.buttons.0, buttons::PS);
    assert_eq!((p.left.x, p.left.y, p.right.x, p.right.y), (1, 2, 3, 4));
    assert_eq!((p.l2, p.r2, p.hat.0), (5, 6, 8));
    assert_eq!(p.battery, None);
    assert_eq!(p.motion.unwrap().accel, [4, 5, 6]);
    let t = p.touch.unwrap()[0];
    assert_eq!((t.id, t.down, t.x, t.y), (5, true, 100, 200));
    let p = net::pad_state(&proto::State {
        flags: state_flags::BATTERY,
        ..st
    });
    assert_eq!((p.battery, p.motion, p.touch), (Some(0x15), None, None));
}

/// The real loop on loopback sockets, with the probe closing the feedback path.
#[test]
fn loopback_handshake_state_and_feedback() {
    let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
    let listen = socket.local_addr().unwrap();
    let clock = SystemClock::new();
    let downlink = Arc::new(Downlink::new(clock, Arc::clone(&socket)));
    let sink: FeedbackSink = {
        let d = Arc::clone(&downlink);
        Arc::new(move |fb| d.offer(fb))
    };
    let log = Shared::default();
    let backend = NullBackend::new(log.clone(), sink);
    let config = Config {
        latency_probe: true,
        ..Config::default()
    };
    let mut rx = Receiver::new(PSK, config, backend, downlink, Box::new(net::os_random));
    let stop = Arc::new(AtomicBool::new(false));
    let worker = {
        let stop = Arc::clone(&stop);
        let socket = Arc::clone(&socket);
        thread::spawn(move || {
            let mut events = Vec::new();
            net::run(&socket, &mut rx, &stop, &mut |_, e| events.push(*e)).unwrap();
            events
        })
    };

    let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut s = Sender::new(1);
    peer.send_to(&s.hello(), listen).unwrap();
    let mut buf = [0u8; 128];
    let (n, _) = peer.recv_from(&mut buf).unwrap();
    s.accept(&buf[..n]);
    peer.send_to(&s.state(buttons::TOUCHPAD), listen).unwrap();
    let key = s.key().clone();
    // Keepalives may come first, and the probe's rumble follows within a few of them.
    let rumble = (0..5)
        .find_map(|_| {
            let (n, _) = peer.recv_from(&mut buf).unwrap();
            let fb = proto::Feedback::decode(&buf[..n], &key).unwrap();
            (fb.large_motor != 0).then_some(fb)
        })
        .expect("rumble from the probe");
    assert_eq!((rumble.large_motor, rumble.small_motor), (255, 255));
    assert_eq!(rumble.echo_time_us, 1001);

    stop.store(true, Ordering::Relaxed);
    let events = worker.join().unwrap();
    assert!(events.contains(&Event::Plug(PadKind::X360)));
    assert!(events.contains(&Event::Probe { on: true }));
    let lines = log.take_lines();
    assert!(lines[1].contains(r#""buttons":2048,"#), "{lines:?}");
}

/// The real loop on a loopback socket, where Windows fails a receive into a buffer shorter than the datagram.
#[test]
fn an_oversized_datagram_is_dropped_and_the_loop_keeps_running() {
    let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
    let listen = socket.local_addr().unwrap();
    let clock = SystemClock::new();
    let downlink = Arc::new(Downlink::new(clock, Arc::clone(&socket)));
    let sink: FeedbackSink = {
        let d = Arc::clone(&downlink);
        Arc::new(move |fb| d.offer(fb))
    };
    let backend = NullBackend::new(Shared::default(), sink);
    let mut rx = Receiver::new(
        PSK,
        Config::default(),
        backend,
        downlink,
        Box::new(net::os_random),
    );
    let stop = Arc::new(AtomicBool::new(false));
    let worker = {
        let stop = Arc::clone(&stop);
        let socket = Arc::clone(&socket);
        thread::spawn(move || {
            let mut events = Vec::new();
            let result = net::run(&socket, &mut rx, &stop, &mut |_, e| events.push(*e));
            (result.map_err(|e| e.to_string()), events)
        })
    };

    let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    for len in [proto::State::LEN + 2, 1500, 65_507] {
        peer.send_to(&vec![0x50; len], listen).unwrap();
    }
    let mut s = Sender::new(1);
    peer.send_to(&s.hello(), listen).unwrap();
    let mut buf = [0u8; 128];
    let (n, _) = peer.recv_from(&mut buf).unwrap();
    s.accept(&buf[..n]);

    stop.store(true, Ordering::Relaxed);
    let (result, events) = worker.join().unwrap();
    assert_eq!(result, Ok(()));
    assert!(
        events.iter().any(|e| matches!(e, Event::Session { .. })),
        "{events:?}"
    );
}

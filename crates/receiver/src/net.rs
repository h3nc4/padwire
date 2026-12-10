//! The receiver's half of docs/protocol.md as a [`Receiver`] state machine that tests drive on a fake clock.
//! [`run`] feeds it from a UDP socket.

use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use padwire_proto::{
    self as proto, Hello, HelloAck, MsgType, NONCE_LEN, Psk, SessionKey, pad, seq_newer,
    state_flags,
};
use padwire_time::{Clock, Instant};

use crate::backend::{Backend, Error};
use crate::state::{Buttons, Feedback, Hat, Motion, PadKind, PadState, Stick, Touch};

/// Silence after which the pad goes neutral.
pub const NEUTRAL_AFTER: Duration = Duration::from_millis(500);
/// Silence after which the pad is unplugged.
pub const UNPLUG_AFTER: Duration = Duration::from_secs(30);
/// Feedback repeat while a motor is on.
pub const REPEAT: Duration = Duration::from_millis(50);
/// Feedback repeat while the motors are off, which keeps the sender's 3 s reconnect timer quiet.
pub const KEEPALIVE: Duration = Duration::from_secs(1);
/// Delay before each feedback goes out a second time. The screen's eth0 holds some datagrams until another arrives.
pub const RESEND_AFTER: Duration = Duration::from_millis(2);
/// Most copies of each feedback that [`Resend`] allows, the first one included.
pub const MAX_COPIES: u8 = 3;
/// Time to live of each feedback, in units of 10 ms.
pub const TTL: u8 = 15;
/// The lightbar sent while no game has set one, the DS4's own dim blue.
pub const DEFAULT_LIGHTBAR: [u8; 3] = [0, 0, 64];
/// The shortest gap between two hello-acks for the same hello, which bounds reflection.
pub const REACK_AFTER: Duration = Duration::from_millis(500);
/// How long after the first drop its count is logged, and the shortest gap between two such lines.
const DROP_REPORT_DELAY: Duration = Duration::from_secs(1);
const DROP_REPORT_GAP: Duration = Duration::from_secs(10);
/// How many past client nonces a replayed hello is checked against.
const NONCE_MEMORY: usize = 32;
/// How often the latency probe sets its rumble again while the touchpad is held, since Windows can reset it.
pub const PROBE_REPEAT: Duration = Duration::from_millis(100);
/// How many sessions may wait for their first state at once, which bounds what replayed hellos can hold.
pub const PENDING_SLOTS: usize = 4;
/// How long a session without a state is safe from a newer hello, far longer than one round trip.
pub const PENDING_GUARD: Duration = Duration::from_secs(1);
/// Upper bound on one socket wait, so a stop request is seen quickly.
const MAX_WAIT: Duration = Duration::from_millis(100);
/// The largest UDP payload, over IPv6 without jumbograms.
const MAX_DATAGRAM: usize = 65_527;

/// Sends a datagram and ignores failures, because UDP does not promise delivery anyway.
pub trait Transport: Send + Sync {
    fn send(&self, to: SocketAddr, datagram: &[u8]);
}

impl Transport for UdpSocket {
    fn send(&self, to: SocketAddr, datagram: &[u8]) {
        let _ = self.send_to(datagram, to);
    }
}

impl<T: Transport + ?Sized> Transport for Arc<T> {
    fn send(&self, to: SocketAddr, datagram: &[u8]) {
        (**self).send(to, datagram);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    /// The pad plugged when a hello's requested pad is 0, the receiver's choice.
    pub default_pad: PadKind,
    /// The only source address accepted, when set.
    pub allowed: Option<IpAddr>,
    pub latency_probe: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            default_pad: PadKind::X360,
            allowed: None,
            latency_probe: false,
        }
    }
}

/// Datagrams dropped since the last report, by reason.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Drops {
    /// From an address other than `--allow`.
    pub source: u32,
    /// Wrong magic, version, type or length, or an authentic switch to no known pad.
    pub malformed: u32,
    /// A hello-ack or feedback, which only the receiver sends, dropped before its tag is checked.
    pub direction: u32,
    /// A tag that does not verify.
    pub forged: u32,
    /// A state for no current or waiting session, or a switch for any session but the current one.
    pub session: u32,
    /// A state or switch not newer than the last one of its kind applied.
    pub stale: u32,
    /// A hello whose client nonce an earlier session already used.
    pub replay: u32,
    /// A new hello while every waiting session is younger than [`PENDING_GUARD`].
    pub busy: u32,
}

/// Something the receiver did, for the log and for tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Session {
        id: u16,
        peer: SocketAddr,
        pad: PadKind,
        caps: u16,
        replaced: Option<u16>,
    },
    Reack {
        id: u16,
        peer: SocketAddr,
    },
    /// An authenticated state came from a new address, where feedback now goes.
    Moved {
        peer: SocketAddr,
    },
    /// The current session's sender asked for this pad.
    Switch {
        id: u16,
        pad: PadKind,
    },
    Plug(PadKind),
    PlugFailed(PadKind, Error),
    SubmitFailed(Error),
    Neutral,
    Unplug,
    Probe {
        on: bool,
    },
    ProbeFailed(Error),
    Dropped(Drops),
}

impl fmt::Display for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Session {
                id,
                peer,
                pad,
                caps,
                replaced,
            } => {
                write!(
                    f,
                    "session id={id:#06x} peer={peer} pad={} caps={caps:#06x}",
                    pad.name()
                )?;
                match replaced {
                    Some(old) => write!(f, " replaced={old:#06x}"),
                    None => Ok(()),
                }
            }
            Self::Reack { id, peer } => write!(f, "reack id={id:#06x} peer={peer}"),
            Self::Moved { peer } => write!(f, "moved peer={peer}"),
            Self::Switch { id, pad } => write!(f, "switch id={id:#06x} pad={}", pad.name()),
            Self::Plug(kind) => write!(f, "plug pad={}", kind.name()),
            Self::PlugFailed(kind, e) => write!(f, "plug-failed pad={} error=\"{e}\"", kind.name()),
            Self::SubmitFailed(e) => write!(f, "submit-failed error=\"{e}\""),
            Self::Neutral => write!(f, "neutral after_ms={}", NEUTRAL_AFTER.as_millis()),
            Self::Unplug => write!(f, "unplug after_ms={}", UNPLUG_AFTER.as_millis()),
            Self::Probe { on } => write!(f, "probe rumble={}", if *on { "on" } else { "off" }),
            Self::ProbeFailed(e) => write!(f, "probe-failed error=\"{e}\""),
            Self::Dropped(d) => write!(
                f,
                "dropped source={} malformed={} direction={} forged={} session={} stale={} replay={} busy={}",
                d.source, d.malformed, d.direction, d.forged, d.session, d.stale, d.replay, d.busy
            ),
        }
    }
}

/// How many times each feedback goes out and how far apart, two copies [`RESEND_AFTER`] apart by default.
/// A zero gap sends every copy at once, closer than the Windows timer tick lets a wait end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resend {
    pub copies: u8,
    pub after: Duration,
}

impl Default for Resend {
    fn default() -> Self {
        Self {
            copies: 2,
            after: RESEND_AFTER,
        }
    }
}

/// Where feedback goes, shared between the loop and the backend's feedback threads.
struct Peer {
    addr: SocketAddr,
    session: u16,
    key: SessionKey,
    pad: PadKind,
}

struct DownlinkState {
    peer: Option<Peer>,
    seq: u32,
    /// The newest applied state's sender time and when it arrived.
    echo: Option<(u32, Instant)>,
    current: Feedback,
    last_sent: Option<Instant>,
    /// The last feedback's bytes, when they go out again and how many copies are left, which the sender drops as repeats.
    resend: Option<(Instant, SocketAddr, [u8; proto::Feedback::LEN], u8)>,
}

/// Sends feedback as soon as the backend reports it, and repeats it on [`Receiver::tick`].
pub struct Downlink<C, T> {
    clock: C,
    transport: T,
    resend: Resend,
    state: Mutex<DownlinkState>,
}

impl<C: Clock, T: Transport> Downlink<C, T> {
    pub fn new(clock: C, transport: T) -> Self {
        Self {
            clock,
            transport,
            resend: Resend::default(),
            state: Mutex::new(DownlinkState {
                peer: None,
                seq: 1,
                echo: None,
                current: Feedback::default(),
                last_sent: None,
                resend: None,
            }),
        }
    }

    /// Sends each feedback as `resend` says, with at least one copy and at most [`MAX_COPIES`].
    #[must_use]
    pub fn with_resend(mut self, resend: Resend) -> Self {
        self.resend = Resend {
            copies: resend.copies.clamp(1, MAX_COPIES),
            ..resend
        };
        self
    }

    /// Takes a change of rumble or lightbar, from any thread. A [`crate::FeedbackSink`] calls this.
    pub fn offer(&self, fb: Feedback) {
        let mut st = self.lock();
        if st.current != fb {
            st.current = fb;
            self.send(&mut st);
        }
    }

    pub fn current(&self) -> Feedback {
        self.lock().current
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, DownlinkState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn send(&self, st: &mut DownlinkState) {
        let Some(peer) = &st.peer else { return };
        let now = self.clock.now();
        let (echo_time_us, hold_us) = st.echo.map_or((0, 0), |(t, at)| {
            let hold = u32::try_from((now - at).as_micros()).unwrap_or(u32::MAX);
            (t, hold)
        });
        let msg = proto::Feedback {
            session: peer.session,
            seq: st.seq,
            echo_time_us,
            hold_us,
            large_motor: st.current.large,
            small_motor: st.current.small,
            lightbar: st.current.lightbar.unwrap_or(DEFAULT_LIGHTBAR),
            ttl: TTL,
            pad: peer.pad as u8,
        };
        let wire = msg.encode(&peer.key);
        let mut left = self.resend.copies - 1;
        self.transport.send(peer.addr, &wire);
        while left > 0 && self.resend.after.is_zero() {
            self.transport.send(peer.addr, &wire);
            left -= 1;
        }
        st.last_sent = Some(now);
        st.resend = (left > 0).then_some((now + self.resend.after, peer.addr, wire, left));
        // Each feedback's nonce is its sequence, so none follows the last one and the sender's silence rule rekeys.
        match st.seq.checked_add(1) {
            Some(next) => st.seq = next,
            None => st.peer = None,
        }
    }

    fn due(st: &DownlinkState) -> Option<Instant> {
        st.peer.as_ref()?;
        let Some(last) = st.last_sent else {
            return Some(Instant::ZERO);
        };
        let motors = st.current.large != 0 || st.current.small != 0;
        Some(last + if motors { REPEAT } else { KEEPALIVE })
    }

    fn deadline(&self) -> Option<Instant> {
        let st = self.lock();
        let resend = st.resend.map(|(at, ..)| at);
        [Self::due(&st), resend].into_iter().flatten().min()
    }

    fn tick(&self, now: Instant) {
        let mut st = self.lock();
        if let Some((at, addr, wire, left)) = st.resend
            && now >= at
        {
            self.transport.send(addr, &wire);
            st.resend = (left > 1).then_some((at + self.resend.after, addr, wire, left - 1));
        }
        if Self::due(&st).is_some_and(|t| now >= t) {
            self.send(&mut st);
        }
    }

    fn open(&self, peer: Peer) {
        let mut st = self.lock();
        st.peer = Some(peer);
        st.seq = 1;
        st.echo = None;
        st.last_sent = None;
        st.resend = None;
    }

    /// Names `pad` in every feedback from now on, starting with one sent at once, with the motors off for a new pad.
    fn switched(&self, pad: PadKind, replugged: bool) {
        let mut st = self.lock();
        if replugged {
            st.current = Feedback::default();
        }
        if let Some(peer) = st.peer.as_mut() {
            peer.pad = pad;
            self.send(&mut st);
        }
    }

    fn applied(&self, addr: SocketAddr, time_us: u32, at: Instant) {
        let mut st = self.lock();
        st.echo = Some((time_us, at));
        if let Some(peer) = st.peer.as_mut() {
            peer.addr = addr;
        }
    }
}

struct Session {
    id: u16,
    key: SessionKey,
    peer: SocketAddr,
    client_nonce: [u8; NONCE_LEN],
    ack: [u8; HelloAck::LEN],
    /// When the hello arrived, which a repeated hello does not move.
    opened: Instant,
    acked_at: Instant,
    kind: PadKind,
    caps: u16,
    last_seq: Option<u32>,
    last_switch: Option<u32>,
}

/// Fills a buffer with random bytes. [`os_random`] is the production one.
pub type Random = Box<dyn FnMut(&mut [u8]) + Send>;

/// Random bytes from the operating system.
pub fn os_random(buf: &mut [u8]) {
    getrandom::fill(buf).expect("the operating system's random source failed");
}

/// Holds at most one session and one virtual pad at a time.
pub struct Receiver<B, C, T> {
    psk: Psk,
    config: Config,
    backend: B,
    downlink: Arc<Downlink<C, T>>,
    random: Random,
    session: Option<Session>,
    /// Newer sessions, each replacing `session` once its first state arrives, which a replayed hello never sends.
    pending: [Option<Session>; PENDING_SLOTS],
    last_id: Option<u16>,
    nonces: [[u8; NONCE_LEN]; NONCE_MEMORY],
    nonce_next: usize,
    nonce_count: usize,
    /// When the last state was applied, while a pad is plugged.
    last_state: Option<Instant>,
    neutral: bool,
    failing: bool,
    buttons: Buttons,
    /// When the probe next sets its rumble again, while the touchpad is held.
    probe_again: Option<Instant>,
    drops: Drops,
    drop_report: Option<Instant>,
    held: Option<Instant>,
    quiet_until: Instant,
    events: Vec<Event>,
}

impl<B: Backend, C: Clock, T: Transport> Receiver<B, C, T> {
    pub fn new(
        psk: Psk,
        config: Config,
        backend: B,
        downlink: Arc<Downlink<C, T>>,
        random: Random,
    ) -> Self {
        Self {
            psk,
            config,
            backend,
            downlink,
            random,
            session: None,
            pending: [const { None }; PENDING_SLOTS],
            last_id: None,
            nonces: [[0; NONCE_LEN]; NONCE_MEMORY],
            nonce_next: 0,
            nonce_count: 0,
            last_state: None,
            neutral: false,
            failing: false,
            buttons: Buttons::default(),
            probe_again: None,
            drops: Drops::default(),
            drop_report: None,
            held: None,
            quiet_until: Instant::ZERO,
            events: Vec::with_capacity(16),
        }
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    pub fn downlink(&self) -> &Arc<Downlink<C, T>> {
        &self.downlink
    }

    /// The current session's id, if a hello was accepted.
    pub fn session(&self) -> Option<u16> {
        self.session.as_ref().map(|s| s.id)
    }

    /// The sessions waiting for their first state before one replaces the current one.
    pub fn pending(&self) -> impl Iterator<Item = u16> + '_ {
        self.pending.iter().flatten().map(|s| s.id)
    }

    pub fn now(&self) -> Instant {
        self.held.unwrap_or_else(|| self.downlink.clock.now())
    }

    /// Reads the clock once and answers every [`Receiver::now`] with that reading until [`Receiver::release`].
    pub fn hold(&mut self) -> Instant {
        let now = self.downlink.clock.now();
        self.held = Some(now);
        now
    }

    pub fn release(&mut self) {
        self.held = None;
    }

    pub fn has_events(&self) -> bool {
        !self.events.is_empty()
    }

    /// Hands every event since the last call to `f`, oldest first.
    pub fn drain_events(&mut self, mut f: impl FnMut(&Event)) {
        for e in self.events.drain(..) {
            f(&e);
        }
    }

    /// Handles one datagram. Checks run cheapest first and nothing allocates.
    pub fn on_datagram(&mut self, from: SocketAddr, buf: &[u8]) {
        if self.config.allowed.is_some_and(|ip| ip != from.ip()) {
            return self.drop_one(|d| &mut d.source);
        }
        let Ok(header) = proto::peek(buf) else {
            return self.drop_one(|d| &mut d.malformed);
        };
        match header.kind {
            MsgType::Hello => match Hello::decode(buf, &self.psk) {
                Ok(hello) => self.hello(from, &hello),
                Err(_) => self.drop_one(|d| &mut d.forged),
            },
            MsgType::State => {
                let current = self.session.as_ref().filter(|s| s.id == header.session);
                let slot = self
                    .pending
                    .iter()
                    .position(|p| p.as_ref().is_some_and(|s| s.id == header.session));
                let pending = slot.and_then(|i| self.pending[i].as_ref());
                let Some(session) = current.or(pending) else {
                    return self.drop_one(|d| &mut d.session);
                };
                let promote = if current.is_none() { slot } else { None };
                match proto::State::decode(buf, &session.key) {
                    Ok(state) => {
                        if let Some(p) = promote.and_then(|i| self.pending[i].take()) {
                            self.open(p);
                        }
                        self.state(from, &state);
                    }
                    Err(_) => self.drop_one(|d| &mut d.forged),
                }
            }
            MsgType::Switch => {
                let Some(session) = self.session.as_ref().filter(|s| s.id == header.session) else {
                    return self.drop_one(|d| &mut d.session);
                };
                match proto::Switch::decode(buf, &session.key) {
                    Ok(switch) => self.switch(&switch),
                    Err(_) => self.drop_one(|d| &mut d.forged),
                }
            }
            MsgType::HelloAck | MsgType::Feedback => self.drop_one(|d| &mut d.direction),
        }
    }

    /// Runs every timer that is due, from the silence rules to feedback repeats and the drop report.
    pub fn tick(&mut self) {
        let now = self.now();
        if let Some(last) = self.last_state {
            if now - last >= UNPLUG_AFTER {
                self.unplug();
            } else if !self.neutral && now - last >= NEUTRAL_AFTER {
                self.neutral = true;
                self.events.push(Event::Neutral);
                self.apply(&PadState::NEUTRAL);
            }
        }
        if let Err(e) = self.backend.tick() {
            self.submit_result(Err(e));
        }
        if self.probe_again.is_some_and(|t| now >= t) {
            self.probe_again = Some(now + PROBE_REPEAT);
            if let Err(e) = self.backend.probe_rumble(true) {
                self.events.push(Event::ProbeFailed(e));
            }
        }
        self.downlink.tick(now);
        if self.drop_report.is_some_and(|t| now >= t) {
            self.events.push(Event::Dropped(self.drops));
            self.drops = Drops::default();
            self.drop_report = None;
            self.quiet_until = now + DROP_REPORT_GAP;
        }
    }

    /// When `tick` next has work, or `None` while nothing is pending.
    pub fn deadline(&self) -> Option<Instant> {
        let silence = self.last_state.map(|last| {
            if self.neutral {
                last + UNPLUG_AFTER
            } else {
                last + NEUTRAL_AFTER
            }
        });
        [
            silence,
            self.backend.deadline(),
            self.probe_again,
            self.downlink.deadline(),
            self.drop_report,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn drop_one(&mut self, field: impl FnOnce(&mut Drops) -> &mut u32) {
        let n = field(&mut self.drops);
        *n = n.saturating_add(1);
        if self.drop_report.is_none() {
            let now = self.now();
            self.drop_report = Some((now + DROP_REPORT_DELAY).max(self.quiet_until));
        }
    }

    fn seen_nonce(&self, nonce: &[u8; NONCE_LEN]) -> bool {
        self.nonces[..self.nonce_count].contains(nonce)
    }

    fn remember_nonce(&mut self, nonce: [u8; NONCE_LEN]) {
        self.nonces[self.nonce_next] = nonce;
        self.nonce_next = (self.nonce_next + 1) % NONCE_MEMORY;
        self.nonce_count = (self.nonce_count + 1).min(NONCE_MEMORY);
    }

    fn hello(&mut self, from: SocketAddr, hello: &Hello) {
        let now = self.now();
        if let Some(s) = self
            .session
            .iter_mut()
            .chain(self.pending.iter_mut().flatten())
            .find(|s| s.client_nonce == hello.client_nonce)
        {
            // The sender repeats its hello until an ack arrives, so a lost ack is sent again.
            if now - s.acked_at >= REACK_AFTER {
                s.acked_at = now;
                self.downlink.transport.send(from, &s.ack);
                self.events.push(Event::Reack {
                    id: s.id,
                    peer: from,
                });
            }
            return;
        }
        if self.seen_nonce(&hello.client_nonce) {
            return self.drop_one(|d| &mut d.replay);
        }
        // A current session without a state is replaced at once only after its guard, so a replay cannot evict a real hello.
        let slot = match &self.session {
            None => None,
            Some(s) if s.last_seq.is_none() && now - s.opened >= PENDING_GUARD => None,
            Some(_) => match self.free_slot(now) {
                Some(i) => Some(i),
                // Not remembering the nonce lets the sender's retry of this hello in 1 s get in.
                None => return self.drop_one(|d| &mut d.busy),
            },
        };
        self.remember_nonce(hello.client_nonce);

        let kind = match hello.requested_pad {
            pad::XBOX360 => PadKind::X360,
            pad::DS4 => PadKind::Ds4,
            _ => self.config.default_pad,
        };
        let id = self.new_id();
        let mut host_nonce = [0; NONCE_LEN];
        (self.random)(&mut host_nonce);
        let ack = HelloAck {
            session: id,
            host_nonce,
            client_nonce: hello.client_nonce,
            pad: kind as u8,
        };
        let wire = ack.encode(&self.psk);
        self.downlink.transport.send(from, &wire);
        let session = Session {
            id,
            key: ack.session_key(&self.psk),
            peer: from,
            client_nonce: hello.client_nonce,
            ack: wire,
            opened: now,
            acked_at: now,
            kind,
            caps: hello.caps,
            last_seq: None,
            last_switch: None,
        };
        self.last_id = Some(id);
        match slot {
            Some(i) => self.pending[i] = Some(session),
            None => self.open(session),
        }
    }

    /// An empty waiting slot, or else the oldest one past its guard.
    fn free_slot(&self, now: Instant) -> Option<usize> {
        if let Some(i) = self.pending.iter().position(Option::is_none) {
            return Some(i);
        }
        self.pending
            .iter()
            .enumerate()
            .filter_map(|(i, p)| p.as_ref().map(|s| (i, s.opened)))
            .filter(|(_, at)| now - *at >= PENDING_GUARD)
            .min_by_key(|(_, at)| *at)
            .map(|(i, _)| i)
    }

    fn open(&mut self, session: Session) {
        let replaced = self.session.take().map(|s| s.id);
        if self.backend.plugged().is_some_and(|k| k != session.kind) {
            self.unplug();
        }
        self.downlink.open(Peer {
            addr: session.peer,
            session: session.id,
            key: session.key.clone(),
            pad: session.kind,
        });
        self.events.push(Event::Session {
            id: session.id,
            peer: session.peer,
            pad: session.kind,
            caps: session.caps,
            replaced,
        });
        self.session = Some(session);
    }

    /// A random session id, never 0, the previous one or one still open or waiting.
    fn new_id(&mut self) -> u16 {
        loop {
            let mut b = [0; 2];
            (self.random)(&mut b);
            let id = u16::from_le_bytes(b);
            if id != 0
                && Some(id) != self.last_id
                && Some(id) != self.session()
                && !self.pending().any(|p| p == id)
            {
                return id;
            }
        }
    }

    fn state(&mut self, from: SocketAddr, msg: &proto::State) {
        let now = self.now();
        let Some(s) = self.session.as_mut() else {
            return;
        };
        if s.last_seq.is_some_and(|last| !seq_newer(msg.seq, last)) {
            return self.drop_one(|d| &mut d.stale);
        }
        s.last_seq = Some(msg.seq);
        let kind = s.kind;
        if s.peer != from {
            s.peer = from;
            self.events.push(Event::Moved { peer: from });
        }
        self.downlink.applied(from, msg.time_us, now);

        if self.backend.plugged() != Some(kind) {
            match self.backend.plug(kind) {
                Ok(()) => self.events.push(Event::Plug(kind)),
                Err(e) => {
                    self.events.push(Event::PlugFailed(kind, e));
                    return;
                }
            }
            self.buttons = Buttons::default();
            self.probe_again = None;
        }
        self.last_state = Some(now);
        self.neutral = false;
        self.apply(&pad_state(msg));
    }

    /// Replugs the other pad type for the current session, which keeps its silence timers.
    fn switch(&mut self, msg: &proto::Switch) {
        let Some(s) = self.session.as_mut() else {
            return;
        };
        if s.last_switch.is_some_and(|last| !seq_newer(msg.seq, last)) {
            return self.drop_one(|d| &mut d.stale);
        }
        let Some(kind) = PadKind::from_wire(msg.pad) else {
            return self.drop_one(|d| &mut d.malformed);
        };
        s.last_switch = Some(msg.seq);
        s.kind = kind;
        let id = s.id;
        self.events.push(Event::Switch { id, pad: kind });
        let replug = self.backend.plugged().is_some_and(|k| k != kind);
        if replug {
            self.backend.unplug();
            match self.backend.plug(kind) {
                Ok(()) => self.events.push(Event::Plug(kind)),
                Err(e) => self.events.push(Event::PlugFailed(kind, e)),
            }
            self.buttons = Buttons::default();
            self.probe_again = None;
        }
        self.downlink.switched(kind, replug);
    }

    fn apply(&mut self, state: &PadState) {
        let r = self.backend.submit(state);
        self.submit_result(r);
        if self.config.latency_probe {
            let was = self.buttons.contains(Buttons::TOUCHPAD);
            let is = state.buttons.contains(Buttons::TOUCHPAD);
            if was != is {
                self.probe_again = is.then(|| self.now() + PROBE_REPEAT);
                match self.backend.probe_rumble(is) {
                    Ok(()) => self.events.push(Event::Probe { on: is }),
                    Err(e) => self.events.push(Event::ProbeFailed(e)),
                }
            }
        }
        self.buttons = state.buttons;
    }

    /// Logs the first failure of a run of failures, and nothing while submits succeed.
    fn submit_result(&mut self, r: Result<(), Error>) {
        match r {
            Ok(()) => self.failing = false,
            Err(e) if !self.failing => {
                self.failing = true;
                self.events.push(Event::SubmitFailed(e));
            }
            Err(_) => {}
        }
    }

    fn unplug(&mut self) {
        if self.backend.plugged().is_some() {
            self.backend.unplug();
            self.events.push(Event::Unplug);
        }
        self.last_state = None;
        self.neutral = false;
        self.buttons = Buttons::default();
        self.probe_again = None;
        self.downlink.offer(Feedback::default());
    }
}

/// The backend's pad state for a state message, with fields whose flag is clear left out.
pub fn pad_state(s: &proto::State) -> PadState {
    let touch = |t: proto::Touch| Touch {
        id: t.id & !proto::Touch::DOWN,
        down: t.id & proto::Touch::DOWN != 0,
        x: t.x,
        y: t.y,
    };
    PadState {
        buttons: Buttons(s.buttons & 0xfff),
        left: Stick {
            x: s.sticks[0],
            y: s.sticks[1],
        },
        right: Stick {
            x: s.sticks[2],
            y: s.sticks[3],
        },
        l2: s.l2,
        r2: s.r2,
        hat: Hat(s.hat.min(Hat::CENTRED.0)),
        battery: (s.flags & state_flags::BATTERY != 0).then_some(s.battery & 0x1f),
        motion: (s.flags & state_flags::MOTION != 0).then_some(Motion {
            gyro: s.gyro,
            accel: s.accel,
        }),
        touch: (s.flags & state_flags::TOUCH != 0).then(|| s.touches.map(touch)),
    }
}

/// Feeds `receiver` from `socket` until `stop` is set, handing each event to `log` with its time.
pub fn run<B, C, T>(
    socket: &UdpSocket,
    receiver: &mut Receiver<B, C, T>,
    stop: &AtomicBool,
    log: &mut dyn FnMut(Instant, &Event),
) -> io::Result<()>
where
    B: Backend,
    C: Clock,
    T: Transport,
{
    // Room for any UDP datagram, since Windows fails a receive into a shorter buffer where Linux truncates.
    // An oversized datagram then fails the length check.
    let mut buf = [0u8; MAX_DATAGRAM];
    let mut wait = SocketWait::default();
    let mut now = receiver.now();
    while !stop.load(Ordering::Relaxed) {
        let next = receiver
            .deadline()
            .map_or(MAX_WAIT, |d| d.saturating_duration_since(now))
            .clamp(Duration::from_millis(1), MAX_WAIT);
        let received = wait.recv(socket, &mut buf, next);
        now = receiver.hold();
        match received {
            Ok((n, from)) => receiver.on_datagram(from, &buf[..n]),
            // Windows reports an ICMP port unreachable from an earlier send as a reset on the next receive.
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(e),
        }
        receiver.tick();
        receiver.release();
        if receiver.has_events() {
            now = receiver.now();
            receiver.drain_events(|e| log(now, e));
        }
    }
    Ok(())
}

/// Waits for one datagram until a timeout passes, or fails with [`io::ErrorKind::TimedOut`] or [`io::ErrorKind::WouldBlock`].
/// `SO_RCVTIMEO` rounds up to whole kernel ticks plus one, 4 to 8 ms for 2 ms at 250 Hz, while `ppoll` keeps the time.
#[cfg(target_os = "linux")]
#[derive(Default)]
struct SocketWait {
    /// The `SO_RCVTIMEO` last set, zero before the first.
    timeout: Duration,
}

/// How long before a deadline a blocking receive stops and `ppoll` waits out the rest, two ticks at 250 Hz and some margin.
#[cfg(target_os = "linux")]
const TICK_SLACK: Duration = Duration::from_millis(10);

#[cfg(target_os = "linux")]
impl SocketWait {
    fn recv(
        &mut self,
        socket: &UdpSocket,
        buf: &mut [u8],
        timeout: Duration,
    ) -> io::Result<(usize, SocketAddr)> {
        use std::os::fd::AsRawFd;
        // A blocking receive costs one syscall per datagram where ppoll costs two, so it waits while the deadline is far.
        let early = Duration::from_millis(timeout.saturating_sub(TICK_SLACK).as_millis() as u64);
        if !early.is_zero() {
            self.set(socket, early)?;
            return socket.recv_from(buf);
        }
        // A datagram that ppoll saw and the kernel then dropped for its checksum blocks the receive only this long.
        self.set(socket, Duration::from_millis(1))?;
        let mut pfd = libc::pollfd {
            fd: socket.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ts = libc::timespec {
            tv_sec: timeout.as_secs().min(i32::MAX as u64) as _,
            tv_nsec: timeout.subsec_nanos() as _,
        };
        // SAFETY: both pointers name locals of this frame, and a null signal mask is allowed.
        let ret = unsafe { libc::ppoll(&raw mut pfd, 1, &raw const ts, std::ptr::null()) };
        match ret {
            0 => Err(io::ErrorKind::TimedOut.into()),
            r if r < 0 => Err(io::Error::last_os_error()),
            _ => socket.recv_from(buf),
        }
    }

    fn set(&mut self, socket: &UdpSocket, timeout: Duration) -> io::Result<()> {
        if timeout != self.timeout {
            socket.set_read_timeout(Some(timeout))?;
            self.timeout = timeout;
        }
        Ok(())
    }
}

/// Waits for one datagram until a timeout passes, or fails with [`io::ErrorKind::TimedOut`].
/// `SO_RCVTIMEO` ends on the timer tick of about 16 ms, so the socket's event shares a wait with a high-resolution timer.
#[cfg(windows)]
#[derive(Default)]
struct SocketWait {
    handles: Option<win::WaitHandles>,
}

#[cfg(windows)]
impl SocketWait {
    fn recv(
        &mut self,
        socket: &UdpSocket,
        buf: &mut [u8],
        timeout: Duration,
    ) -> io::Result<(usize, SocketAddr)> {
        let h = match &mut self.handles {
            Some(h) => h,
            none => none.insert(win::WaitHandles::new(socket)?),
        };
        if h.wait(timeout)? {
            // A nonblocking receive with nothing queued fails with WouldBlock, which `run` passes over.
            socket.recv_from(buf)
        } else {
            Err(io::ErrorKind::TimedOut.into())
        }
    }
}

/// Hand-written bindings, since windows-sys here would share its features with padwire-xprobe's and change this exe's bytes.
#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::io;
    use std::net::UdpSocket;
    use std::os::windows::io::AsRawSocket;
    use std::time::Duration;

    type Handle = *mut c_void;

    const FD_READ: i32 = 1;
    const CREATE_WAITABLE_TIMER_HIGH_RESOLUTION: u32 = 2;
    const TIMER_ALL_ACCESS: u32 = 0x001F_0003;
    const INFINITE: u32 = u32::MAX;
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_FAILED: u32 = u32::MAX;

    /// `WSANETWORKEVENTS`, with one error code for each of the 10 `FD_` events.
    #[repr(C)]
    #[derive(Default)]
    struct WsaNetworkEvents {
        network_events: i32,
        error_code: [i32; 10],
    }

    #[link(name = "ws2_32")]
    unsafe extern "system" {
        fn WSACreateEvent() -> Handle;
        fn WSACloseEvent(event: Handle) -> i32;
        fn WSAEventSelect(socket: usize, event: Handle, network_events: i32) -> i32;
        fn WSAEnumNetworkEvents(socket: usize, event: Handle, events: *mut WsaNetworkEvents)
        -> i32;
        fn WSAGetLastError() -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateWaitableTimerExW(
            attributes: *const c_void,
            name: *const u16,
            flags: u32,
            access: u32,
        ) -> Handle;
        fn SetWaitableTimer(
            timer: Handle,
            due: *const i64,
            period: i32,
            completion: *const c_void,
            completion_arg: *const c_void,
            resume: i32,
        ) -> i32;
        fn WaitForMultipleObjects(
            count: u32,
            handles: *const Handle,
            wait_all: i32,
            ms: u32,
        ) -> u32;
        fn CloseHandle(handle: Handle) -> i32;
    }

    pub struct WaitHandles {
        socket: usize,
        event: Handle,
        timer: Handle,
    }

    impl WaitHandles {
        /// WSAEventSelect also turns `socket` nonblocking.
        pub fn new(socket: &UdpSocket) -> io::Result<Self> {
            // SAFETY: takes no arguments.
            let event = unsafe { WSACreateEvent() };
            if event.is_null() {
                return Err(wsa_error());
            }
            let mut handles = Self {
                socket: socket.as_raw_socket() as usize,
                event,
                timer: std::ptr::null_mut(),
            };
            // SAFETY: null attributes and name are allowed, and Windows 10 1803 and later know the flag.
            handles.timer = unsafe {
                CreateWaitableTimerExW(
                    std::ptr::null(),
                    std::ptr::null(),
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS,
                )
            };
            if handles.timer.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: the socket and the event are both open.
            if unsafe { WSAEventSelect(handles.socket, handles.event, FD_READ) } != 0 {
                return Err(wsa_error());
            }
            Ok(handles)
        }

        /// Returns true once the socket has a datagram to read, or false once `timeout` passed.
        pub fn wait(&mut self, timeout: Duration) -> io::Result<bool> {
            // A negative due time is relative, in units of 100 ns.
            let due = -i64::try_from(timeout.as_nanos() / 100)
                .unwrap_or(i64::MAX)
                .max(1);
            let null = std::ptr::null();
            // SAFETY: the timer is open, `due` is a local, and no completion routine is given.
            if unsafe { SetWaitableTimer(self.timer, &raw const due, 0, null, null, 0) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let objects = [self.event, self.timer];
            // SAFETY: `objects` holds two open handles and outlives the call.
            let ret = unsafe { WaitForMultipleObjects(2, objects.as_ptr(), 0, INFINITE) };
            match ret {
                WAIT_OBJECT_0 => {
                    let mut events = WsaNetworkEvents::default();
                    // SAFETY: the socket and event are open, and `events` is a local. This also resets the event.
                    if unsafe { WSAEnumNetworkEvents(self.socket, self.event, &raw mut events) }
                        != 0
                    {
                        return Err(wsa_error());
                    }
                    Ok(true)
                }
                r if r == WAIT_OBJECT_0 + 1 => Ok(false),
                WAIT_FAILED => Err(io::Error::last_os_error()),
                r => Err(io::Error::other(format!(
                    "WaitForMultipleObjects returned {r}"
                ))),
            }
        }
    }

    impl Drop for WaitHandles {
        fn drop(&mut self) {
            // SAFETY: each handle is open or null, and the socket outlives the run that owns these handles.
            unsafe {
                WSAEventSelect(self.socket, std::ptr::null_mut(), 0);
                if !self.timer.is_null() {
                    CloseHandle(self.timer);
                }
                WSACloseEvent(self.event);
            }
        }
    }

    fn wsa_error() -> io::Error {
        // SAFETY: takes no arguments and reads this thread's last Winsock error.
        io::Error::from_raw_os_error(unsafe { WSAGetLastError() })
    }
}

/// Waits for one datagram through `SO_RCVTIMEO`, in whole milliseconds.
#[cfg(not(any(target_os = "linux", windows)))]
#[derive(Default)]
struct SocketWait {
    wait: Duration,
}

#[cfg(not(any(target_os = "linux", windows)))]
impl SocketWait {
    fn recv(
        &mut self,
        socket: &UdpSocket,
        buf: &mut [u8],
        timeout: Duration,
    ) -> io::Result<(usize, SocketAddr)> {
        // Whole milliseconds keep the setsockopt calls rare under a flood.
        let next = Duration::from_millis(timeout.as_millis() as u64);
        if next != self.wait {
            socket.set_read_timeout(Some(next))?;
            self.wait = next;
        }
        socket.recv_from(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use padwire_time::FakeClock;

    #[derive(Default)]
    struct Sent(Mutex<Vec<Vec<u8>>>);

    impl Transport for Sent {
        fn send(&self, _to: SocketAddr, datagram: &[u8]) {
            self.0.lock().unwrap().push(datagram.to_vec());
        }
    }

    #[test]
    fn feedback_stops_after_the_last_sequence() {
        let clock = FakeClock::new();
        let sent = Arc::new(Sent::default());
        let downlink = Downlink::new(clock.clone(), Arc::clone(&sent));
        let key = SessionKey::new([1; 32]);
        downlink.open(Peer {
            addr: SocketAddr::from(([127, 0, 0, 1], 9)),
            session: 3,
            key: key.clone(),
            pad: PadKind::X360,
        });
        downlink.lock().seq = u32::MAX;
        downlink.tick(clock.now());
        clock.advance(RESEND_AFTER);
        downlink.tick(clock.now());
        clock.advance(10 * KEEPALIVE);
        downlink.offer(Feedback {
            large: 9,
            ..Feedback::default()
        });
        downlink.tick(clock.now());
        let seqs: Vec<u32> = sent
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|w| proto::Feedback::decode(w, &key).unwrap().seq)
            .collect();
        assert_eq!(
            seqs,
            [u32::MAX, u32::MAX],
            "the last feedback and its copy, then nothing"
        );
        assert_eq!(downlink.deadline(), None);
    }
}

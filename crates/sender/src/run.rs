//! Drives a [`Session`] from one poll over the socket and the pad's nodes.

use std::io;
use std::net::UdpSocket;
use std::os::fd::{AsFd, BorrowedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub use padwire_log::Log;
use padwire_time::{Clock, Instant};

use crate::link::{Change, PadLink};
use crate::session::{Event, Reason, Session};
use crate::state::{Caps, PadState};
use crate::sys;

/// The pad side of the loop, a [`PadLink`] in production and a fake in tests.
pub trait Device {
    fn caps(&self) -> Option<Caps>;
    fn state(&self) -> PadState;
    fn fds(&self) -> Vec<BorrowedFd<'_>>;
    fn deadline(&self) -> Instant;
    fn service(&mut self) -> Vec<Change>;
    fn feedback(&mut self, large: u8, small: u8, rgb: [u8; 3], ttl: Duration) -> io::Result<()>;
    /// Grabs or releases the pad's nodes, which a pad opened later starts without.
    fn set_grab(&mut self, on: bool) -> io::Result<()>;
}

impl<C: Clock> Device for PadLink<C> {
    fn caps(&self) -> Option<Caps> {
        PadLink::caps(self)
    }
    fn state(&self) -> PadState {
        PadLink::state(self)
    }
    fn fds(&self) -> Vec<BorrowedFd<'_>> {
        PadLink::fds(self)
    }
    fn deadline(&self) -> Instant {
        PadLink::deadline(self)
    }
    fn service(&mut self) -> Vec<Change> {
        PadLink::service(self)
    }
    fn feedback(&mut self, large: u8, small: u8, rgb: [u8; 3], ttl: Duration) -> io::Result<()> {
        PadLink::feedback(self, large, small, rgb, ttl)
    }
    fn set_grab(&mut self, on: bool) -> io::Result<()> {
        PadLink::set_grab(self, on)
    }
}

/// The network side of the loop: a connected, non-blocking UDP socket, or a queue in tests.
pub trait Transport {
    fn send(&mut self, datagram: &[u8]) -> io::Result<()>;
    /// Returns `None` once nothing is queued.
    fn recv(&mut self, buf: &mut [u8]) -> io::Result<Option<usize>>;
    /// The fd to poll, or `None` for a transport that is never waited on.
    fn fd(&self) -> Option<BorrowedFd<'_>>;
}

impl Transport for UdpSocket {
    fn send(&mut self, datagram: &[u8]) -> io::Result<()> {
        UdpSocket::send(self, datagram).map(|_| ())
    }
    fn recv(&mut self, buf: &mut [u8]) -> io::Result<Option<usize>> {
        match UdpSocket::recv(self, buf) {
            Ok(n) => Ok(Some(n)),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn fd(&self) -> Option<BorrowedFd<'_>> {
        Some(self.as_fd())
    }
}

fn pad_name(pad: u8) -> &'static str {
    match pad {
        padwire_proto::pad::XBOX360 => "x360",
        padwire_proto::pad::DS4 => "ds4",
        _ => "unknown",
    }
}

fn caps_text(c: Caps) -> String {
    let b = u8::from;
    format!(
        "motion={} touchpad={} rumble={} lightbar={}",
        b(c.motion),
        b(c.touchpad),
        b(c.rumble),
        b(c.lightbar)
    )
}

pub struct Sender<C: Clock, D: Device, T: Transport> {
    clock: C,
    session: Session<C>,
    device: D,
    transport: T,
    log: Log,
    send_failed: bool,
    grab: bool,
    grabbed: bool,
}

impl<C: Clock, D: Device, T: Transport> Sender<C, D, T> {
    pub fn new(clock: C, session: Session<C>, device: D, transport: T, log: Log) -> Self {
        Self {
            clock,
            session,
            device,
            transport,
            log,
            send_failed: false,
            grab: true,
            grabbed: false,
        }
    }

    /// Whether the pad is grabbed while a session holds it, which `--no-grab` turns off.
    pub fn with_grab(mut self, on: bool) -> Self {
        self.grab = on;
        self
    }

    pub fn session(&self) -> &Session<C> {
        &self.session
    }

    pub fn device(&self) -> &D {
        &self.device
    }

    pub fn device_mut(&mut self) -> &mut D {
        &mut self.device
    }

    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }

    /// Does everything due at the clock's time without blocking, from reading the pad to sending.
    pub fn turn(&mut self) {
        let now = self.clock.now();
        let mut reopened = false;
        for change in self.device.service() {
            match change {
                Change::Connected(caps) => {
                    reopened = true;
                    self.log
                        .line(now, format_args!("pad connected {}", caps_text(caps)));
                    self.session.set_caps(caps);
                }
                Change::Frame => self.session.frame(),
                Change::Disconnected => {
                    self.log.line(now, format_args!("pad disconnected"));
                    self.session.frame();
                }
            }
        }
        let mut buf = [0; 128];
        loop {
            match self.transport.recv(&mut buf) {
                Ok(Some(n)) => self.session.handle(&buf[..n]),
                Ok(None) => break,
                // A connected socket reports the receiver's ICMP port unreachable here.
                Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {}
                Err(_) => break,
            }
            self.apply();
        }
        self.session.tick(&self.device.state());
        self.apply();
        self.update_grab(now, reopened);
        for datagram in self.session.outgoing() {
            match self.transport.send(&datagram) {
                Ok(()) if self.send_failed => {
                    self.send_failed = false;
                    self.log.line(now, format_args!("send resumed"));
                }
                Ok(()) => {}
                Err(e) if !self.send_failed => {
                    self.send_failed = true;
                    self.log.line(now, format_args!("send failed error={e}"));
                }
                Err(_) => {}
            }
        }
    }

    /// Grabs the pad while the session holds it, so the screen's own UI stops acting on it, and a reopened pad again.
    fn update_grab(&mut self, now: Instant, reopened: bool) {
        let want = self.grab && self.session.holds_pad();
        if want != self.grabbed {
            let word = if want { "on" } else { "off" };
            self.log.line(now, format_args!("grab {word}"));
        } else if !(want && reopened) {
            return;
        }
        self.grabbed = want;
        if let Err(e) = self.device.set_grab(want) {
            self.log.line(now, format_args!("grab failed error={e}"));
        }
    }

    fn apply(&mut self) {
        let now = self.clock.now();
        for event in self.session.events() {
            match event {
                Event::Handshake(reason) => {
                    let reason = match reason {
                        Reason::Start => "start",
                        Reason::Silence => "silence",
                        Reason::Caps => "caps",
                        Reason::Rekey => "rekey",
                    };
                    self.log.line(
                        now,
                        format_args!(
                            "handshake reason={reason} {}",
                            caps_text(self.session.caps())
                        ),
                    );
                }
                Event::NonceFailed => self.log.line(now, format_args!("nonce failed")),
                Event::Connected { session, pad } => self.log.line(
                    now,
                    format_args!("session id={session} pad={}", pad_name(pad)),
                ),
                Event::Feedback {
                    large,
                    small,
                    rgb,
                    ttl,
                    ..
                } => {
                    if let Err(e) = self.device.feedback(large, small, rgb, ttl) {
                        self.log
                            .line(now, format_args!("feedback failed error={e}"));
                    }
                }
                Event::Rtt { rtt, copies } => self.log.line(now, format_args!("{rtt} {copies}")),
                Event::Slow(slow) => self.log.line(now, format_args!("{slow}")),
                Event::Switch { pad } => {
                    self.log
                        .line(now, format_args!("switch pad={}", pad_name(pad)));
                }
                Event::Switched { pad } => {
                    self.log
                        .line(now, format_args!("switched pad={}", pad_name(pad)));
                }
                Event::SwitchFailed { pad } => {
                    self.log
                        .line(now, format_args!("switch failed pad={}", pad_name(pad)));
                }
            }
        }
    }

    /// Time until the session or the pad next needs a turn.
    pub fn timeout(&self) -> Duration {
        self.session
            .deadline()
            .min(self.device.deadline())
            .saturating_duration_since(self.clock.now())
    }

    /// Blocks in one poll over the socket and the pad's nodes until one is readable or [`Self::timeout`] passes.
    pub fn wait(&self) -> io::Result<()> {
        let mut fds = self.device.fds();
        fds.extend(self.transport.fd());
        sys::poll_for(&fds, self.timeout()).map(|_| ())
    }

    /// Turns and waits until `stop` is set, which it reads once per turn.
    pub fn run(&mut self, stop: &AtomicBool) -> io::Result<()> {
        while !stop.load(Ordering::Relaxed) {
            self.turn();
            if let Err(e) = self.wait() {
                self.log
                    .line(self.clock.now(), format_args!("poll failed error={e}"));
                return Err(e);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::Feedback as Motors;
    use crate::session::{IDLE_INTERVAL, NonceSource, SILENCE};
    use padwire_proto::{Feedback, Hello, HelloAck, Psk, SessionKey, State};
    use padwire_time::FakeClock;
    use std::collections::VecDeque;
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    const MS: Duration = Duration::from_millis(1);
    const PSK: Psk = Psk::new([3; 32]);

    struct FakeDevice {
        clock: FakeClock,
        changes: Vec<Change>,
        state: PadState,
        motors: Motors,
        calls: Vec<(u8, u8, [u8; 3], Duration)>,
        grabs: Vec<bool>,
        deadline: Instant,
    }

    impl Device for FakeDevice {
        fn caps(&self) -> Option<Caps> {
            None
        }
        fn state(&self) -> PadState {
            self.state
        }
        fn fds(&self) -> Vec<BorrowedFd<'_>> {
            Vec::new()
        }
        fn deadline(&self) -> Instant {
            self.motors
                .expires
                .map_or(self.deadline, |t| t.min(self.deadline))
        }
        fn service(&mut self) -> Vec<Change> {
            if self.motors.expires.is_some_and(|t| self.clock.now() >= t) {
                self.motors.expires = None;
            }
            std::mem::take(&mut self.changes)
        }
        fn feedback(
            &mut self,
            large: u8,
            small: u8,
            rgb: [u8; 3],
            ttl: Duration,
        ) -> io::Result<()> {
            self.calls.push((large, small, rgb, ttl));
            self.motors = Motors {
                large,
                small,
                rgb: Some(rgb),
                expires: Some(self.clock.now() + ttl),
            };
            Ok(())
        }
        fn set_grab(&mut self, on: bool) -> io::Result<()> {
            self.grabs.push(on);
            Ok(())
        }
    }

    #[derive(Default)]
    struct Queue {
        inbox: VecDeque<Vec<u8>>,
        sent: Vec<Vec<u8>>,
    }

    impl Transport for Queue {
        fn send(&mut self, datagram: &[u8]) -> io::Result<()> {
            self.sent.push(datagram.to_vec());
            Ok(())
        }
        fn recv(&mut self, buf: &mut [u8]) -> io::Result<Option<usize>> {
            Ok(self.inbox.pop_front().map(|d| {
                buf[..d.len()].copy_from_slice(&d);
                d.len()
            }))
        }
        fn fd(&self) -> Option<BorrowedFd<'_>> {
            None
        }
    }

    #[derive(Clone, Default)]
    struct Lines(Arc<Mutex<Vec<u8>>>);

    impl Write for Lines {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Lines {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    fn rig() -> (FakeClock, Sender<FakeClock, FakeDevice, Queue>, Lines) {
        let lines = Lines::default();
        let (clock, sender) = rig_with(Log::new(lines.clone()).unwrap());
        (clock, sender, lines)
    }

    fn rig_with(log: Log) -> (FakeClock, Sender<FakeClock, FakeDevice, Queue>) {
        let clock = FakeClock::new();
        let nonces: NonceSource = Box::new(|| Some([4; 16]));
        let session = Session::new(clock.clone(), PSK, 0, Caps::default(), nonces);
        let device = FakeDevice {
            clock: clock.clone(),
            changes: vec![Change::Connected(Caps {
                rumble: true,
                ..Caps::default()
            })],
            state: PadState::NEUTRAL,
            motors: Motors::default(),
            calls: Vec::new(),
            grabs: Vec::new(),
            deadline: Instant::ZERO + Duration::from_secs(60),
        };
        let sender = Sender::new(clock.clone(), session, device, Queue::default(), log);
        (clock, sender)
    }

    fn connect(s: &mut Sender<FakeClock, FakeDevice, Queue>) -> SessionKey {
        s.turn();
        let hello = Hello::decode(&s.transport_mut().sent.remove(0), &PSK).unwrap();
        assert_eq!(hello.caps, padwire_proto::hello_flags::RUMBLE);
        let ack = HelloAck {
            session: 5,
            host_nonce: [6; 16],
            client_nonce: hello.client_nonce,
            pad: padwire_proto::pad::XBOX360,
        };
        s.transport_mut().inbox.push_back(ack.encode(&PSK).to_vec());
        s.turn();
        ack.session_key(&PSK)
    }

    #[test]
    fn feedback_reaches_the_pad_and_expires_with_its_ttl() {
        let (clock, mut s, _) = rig();
        let key = connect(&mut s);
        let fb = Feedback {
            session: 5,
            seq: 1,
            echo_time_us: 0,
            hold_us: 0,
            large_motor: 255,
            small_motor: 9,
            lightbar: [0, 0, 255],
            ttl: 15,
            pad: padwire_proto::pad::XBOX360,
        };
        s.transport_mut().inbox.push_back(fb.encode(&key).to_vec());
        clock.advance(MS);
        s.turn();
        assert_eq!(s.device().calls, [(255, 9, [0, 0, 255], 150 * MS)]);
        clock.advance(19 * MS);
        s.turn();
        let state = State::decode(s.transport_mut().sent.last().unwrap(), &key).unwrap();
        assert_eq!((state.seq, state.feedback_seq), (2, 1));

        s.transport_mut().inbox.push_back(fb.encode(&key).to_vec());
        clock.advance(MS);
        s.turn();
        assert_eq!(s.device().calls.len(), 1, "a replayed feedback is dropped");
        assert_eq!(s.device().motors.motors(clock.now()), (255, 9));
        clock.advance(130 * MS);
        assert_eq!(s.device().motors.motors(clock.now()), (0, 0));
    }

    #[test]
    fn timeout_takes_the_earlier_of_session_and_pad() {
        let (clock, mut s, _) = rig();
        connect(&mut s);
        assert_eq!(s.timeout(), IDLE_INTERVAL);
        s.device_mut().deadline = Instant::ZERO + 7 * MS;
        assert_eq!(s.timeout(), 7 * MS);
        clock.advance(8 * MS);
        assert_eq!(
            s.timeout(),
            Duration::ZERO,
            "an overdue pad deadline does not wait"
        );
    }

    #[test]
    fn frames_and_disconnects_send_at_once() {
        let (clock, mut s, _) = rig();
        let key = connect(&mut s);
        s.transport_mut().sent.clear();
        clock.advance(5 * MS);
        s.device_mut().state.buttons = 1;
        s.device_mut().changes.push(Change::Frame);
        s.turn();
        clock.advance(2 * MS);
        s.device_mut().state = PadState::NEUTRAL;
        s.device_mut().changes.push(Change::Disconnected);
        s.turn();
        let got: Vec<(u32, u32)> = s
            .transport_mut()
            .sent
            .iter()
            .map(|d| State::decode(d, &key).unwrap())
            .map(|st| (st.time_us, st.buttons))
            .collect();
        assert_eq!(got, [(5_000, 1), (7_000, 0)]);
    }

    #[test]
    fn logs_handshake_session_and_round_trip() {
        let (clock, mut s, lines) = rig();
        let key = connect(&mut s);
        clock.advance(Duration::from_millis(9_990));
        let fb = Feedback {
            session: 5,
            seq: 1,
            echo_time_us: 9_990_000 - 1_500,
            hold_us: 300,
            large_motor: 0,
            small_motor: 0,
            lightbar: [0; 3],
            ttl: 0,
            pad: padwire_proto::pad::XBOX360,
        };
        s.transport_mut().inbox.push_back(fb.encode(&key).to_vec());
        s.turn();
        clock.advance(10 * MS);
        s.turn();
        drop(s);
        assert_eq!(
            lines.text(),
            "t_us=0 pad connected motion=0 touchpad=0 rumble=1 lightbar=0\n\
             t_us=0 handshake reason=start motion=0 touchpad=0 rumble=1 lightbar=0\n\
             t_us=0 session id=5 pad=x360\n\
             t_us=0 grab on\n\
             t_us=10000000 rtt n=1 p50_us=1200 p99_us=1200 max_us=1200 fb=1 rep=0 lone=0 stale=0\n"
        );
    }

    /// Never returns from a write, like a log on a disk that hangs or a pipe nobody reads.
    struct Stuck;

    impl Write for Stuck {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            loop {
                std::thread::park();
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_stuck_log_holds_neither_states_nor_feedback() {
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (clock, mut s) = rig_with(Log::with_queue(Stuck, 1).unwrap());
            let key = connect(&mut s);
            s.transport_mut().sent.clear();
            for seq in 1..=100 {
                let fb = Feedback {
                    session: 5,
                    seq,
                    echo_time_us: 0,
                    hold_us: 0,
                    large_motor: 255,
                    small_motor: 0,
                    lightbar: [0; 3],
                    ttl: 15,
                    pad: padwire_proto::pad::XBOX360,
                };
                s.transport_mut().inbox.push_back(fb.encode(&key).to_vec());
                s.device_mut().changes.push(Change::Disconnected);
                clock.advance(4 * MS);
                s.turn();
            }
            let played = s.device().calls.len();
            let echoed = s.transport_mut().sent.iter();
            let echoed = echoed.filter_map(|d| State::decode(d, &key).ok());
            let _ = done.send((played, echoed.map(|st| st.feedback_seq).max()));
        });
        let got = finished.recv_timeout(Duration::from_secs(10));
        assert_eq!(
            got,
            Ok((100, Some(100))),
            "every feedback played and echoed"
        );
    }

    fn ack(s: &mut Sender<FakeClock, FakeDevice, Queue>, session: u16) {
        let hello = Hello::decode(s.transport_mut().sent.last().unwrap(), &PSK).unwrap();
        let ack = HelloAck {
            session,
            host_nonce: [7; 16],
            client_nonce: hello.client_nonce,
            pad: padwire_proto::pad::XBOX360,
        };
        s.transport_mut().inbox.push_back(ack.encode(&PSK).to_vec());
        s.turn();
    }

    #[test]
    fn grab_follows_the_session() {
        let (clock, mut s, lines) = rig();
        s.turn();
        assert!(s.device().grabs.is_empty(), "no grab before a session");
        ack(&mut s, 5);
        assert_eq!(s.device().grabs, [true]);
        clock.advance(SILENCE - MS);
        s.turn();
        assert_eq!(s.device().grabs, [true]);
        clock.advance(MS);
        s.turn();
        assert_eq!(s.device().grabs, [true, false], "silence releases the pad");
        ack(&mut s, 6);
        assert_eq!(s.device().grabs, [true, false, true]);

        s.device_mut().changes.push(Change::Disconnected);
        s.turn();
        s.device_mut().changes.push(Change::Connected(Caps {
            rumble: true,
            ..Caps::default()
        }));
        s.turn();
        assert_eq!(
            s.device().grabs,
            [true, false, true, true],
            "a reopened pad is grabbed again"
        );
        drop(s);
        let text = lines.text();
        let grabs: Vec<&str> = text.lines().filter(|l| l.contains(" grab ")).collect();
        assert_eq!(
            grabs,
            [
                "t_us=0 grab on",
                "t_us=3000000 grab off",
                "t_us=3000000 grab on"
            ]
        );
    }

    #[test]
    fn caps_handshake_keeps_the_grab_until_silence() {
        let (clock, mut s, _) = rig();
        connect(&mut s);
        clock.advance(500 * MS);
        s.device_mut()
            .changes
            .push(Change::Connected(Caps::default()));
        s.turn();
        assert_eq!(s.session().session(), None);
        assert_eq!(s.device().grabs, [true, true]);
        clock.set(Instant::ZERO + (SILENCE - MS));
        s.turn();
        assert_eq!(s.device().grabs, [true, true]);
        assert_eq!(s.timeout(), MS, "the release wakes the loop");
        clock.advance(MS);
        s.turn();
        assert_eq!(s.device().grabs, [true, true, false]);
    }

    #[test]
    fn no_grab_leaves_the_pad_alone() {
        let (_, s, lines) = rig();
        let mut s = s.with_grab(false);
        connect(&mut s);
        assert_eq!(s.session().session(), Some(5));
        assert!(s.device().grabs.is_empty());
        assert!(!lines.text().contains("grab"));
    }
}

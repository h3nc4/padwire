//! The release sender for the screen against a fakepad and a minimal receiver, inside a 32-bit ARM guest.
//! `scripts/qemu/boot.sh` builds the guest and runs this with `PADWIRE_SENDER` naming the binary.

#![cfg(target_os = "linux")]

use std::fs;
use std::net::{SocketAddr, UdpSocket};
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

use padwire_fakepad::{Fakepad, Feedback as Rumble, FfKind, Motors, Options, monotonic_us, script};
use padwire_proto::{
    Feedback, Hello, HelloAck, Psk, SessionKey, State, hello_flags, pad, state_flags,
};

const SCRIPT: &str = include_str!("fixtures/qemu.pad");
const PSK: [u8; 32] = [0x6b; 32];
const CAPS: u16 = hello_flags::MOTION | hello_flags::TOUCHPAD | hello_flags::RUMBLE;
const WAIT: Duration = Duration::from_secs(10);

/// The fields a script sets, in the units of a state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pad {
    buttons: u32,
    sticks: [u8; 4],
    triggers: [u8; 2],
    hat: u8,
    gyro: [i16; 3],
    accel: [i16; 3],
}

impl Pad {
    fn of_state(s: &State) -> Self {
        Self {
            buttons: s.buttons,
            sticks: s.sticks,
            triggers: [s.l2, s.r2],
            hat: s.hat,
            gyro: s.gyro,
            accel: s.accel,
        }
    }

    fn of_step(s: &padwire_fakepad::State) -> Self {
        Self {
            buttons: s.buttons,
            sticks: [s.lx, s.ly, s.rx, s.ry],
            triggers: [s.l2, s.r2],
            hat: s.hat,
            gyro: s.gyro,
            accel: s.accel,
        }
    }
}

/// Answers every hello, keeps each state decoded under the newest session and sends feedback.
struct Receiver {
    socket: UdpSocket,
    psk: Psk,
    peer: Option<SocketAddr>,
    session: u16,
    key: Option<SessionKey>,
    caps: u16,
    feedback_seq: u32,
    last_time_us: u32,
}

impl Receiver {
    fn bind() -> Self {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        Self {
            socket,
            psk: Psk::new(PSK),
            peer: None,
            session: 0,
            key: None,
            caps: 0,
            feedback_seq: 0,
            last_time_us: 0,
        }
    }

    /// The next state, or `None` once nothing arrived within the socket's timeout.
    fn next(&mut self) -> Option<State> {
        let mut buf = [0; 128];
        let (n, from) = self.socket.recv_from(&mut buf).ok()?;
        if let Ok(hello) = Hello::decode(&buf[..n], &self.psk) {
            self.session = self.session.wrapping_add(1);
            let ack = HelloAck {
                session: self.session,
                host_nonce: [self.session as u8; 16],
                client_nonce: hello.client_nonce,
                pad: pad::DS4,
            };
            self.socket.send_to(&ack.encode(&self.psk), from).unwrap();
            self.key = Some(ack.session_key(&self.psk));
            (self.peer, self.caps) = (Some(from), hello.caps);
            return None;
        }
        let state = State::decode(&buf[..n], self.key.as_ref()?).ok()?;
        self.last_time_us = state.time_us;
        Some(state)
    }

    /// The first state of a session whose hello offered `caps`.
    fn connected(&mut self, caps: u16) -> State {
        let deadline = Instant::now() + WAIT;
        while Instant::now() < deadline {
            if let Some(s) = self.next()
                && s.session == self.session
                && self.caps == caps
            {
                return s;
            }
        }
        panic!("no session with caps {caps:#x} within {WAIT:?}");
    }

    fn feedback(&mut self, large_motor: u8, small_motor: u8, ttl: u8) {
        self.feedback_seq += 1;
        let fb = Feedback {
            session: self.session,
            seq: self.feedback_seq,
            echo_time_us: self.last_time_us,
            hold_us: 0,
            large_motor,
            small_motor,
            lightbar: [0; 3],
            ttl,
            pad: pad::DS4,
        };
        let key = self.key.as_ref().expect("a session");
        self.socket
            .send_to(&fb.encode(key), self.peer.unwrap())
            .unwrap();
    }
}

/// Kills the sender when a failed assertion unwinds past it.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn next_ff(rumble: &Rumble) -> (u64, FfKind) {
    let ev = rumble.next(WAIT).expect("a force feedback event");
    (ev.t_us, ev.kind)
}

#[test]
#[ignore = "needs a 32-bit ARM guest with uinput, run by scripts/qemu/boot.sh"]
fn release_sender_on_arm() {
    let sender = std::env::var("PADWIRE_SENDER").expect("PADWIRE_SENDER names the sender binary");
    let dir = std::env::temp_dir().join(format!("padwire-qemu-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let psk: String = PSK.iter().map(|b| format!("{b:02x}")).collect();
    fs::write(dir.join("psk"), psk).unwrap();

    let steps = script::parse(SCRIPT).unwrap();
    let mut pad = Fakepad::create(&Options::default()).unwrap();
    let rumble = pad.feedback();
    let mut rx = Receiver::bind();
    let mut child = Running(
        Command::new(&sender)
            .arg("--receiver")
            .arg(rx.socket.local_addr().unwrap().to_string())
            .arg("--psk")
            .arg(dir.join("psk"))
            .args(["--pad", "ds4", "--sys", "/sys", "--dev", "/dev/input"])
            .spawn()
            .unwrap(),
    );

    let first = rx.connected(CAPS);
    assert_eq!(
        Pad::of_state(&first),
        Pad::of_step(&padwire_fakepad::State::NEUTRAL)
    );

    let player = thread::spawn(move || {
        let mut due = Instant::now();
        for step in &steps {
            due += Duration::from_millis(step.wait_ms);
            thread::sleep(due.saturating_duration_since(Instant::now()));
            pad.apply(&step.state).unwrap();
        }
        (pad, steps)
    });
    let mut got = Vec::new();
    let mut idle = Instant::now();
    while !player.is_finished() {
        got.extend(rx.next());
        if idle.elapsed() > Duration::from_millis(250) {
            // Feedback without rumble keeps the sender from timing the session out.
            rx.feedback(0, 0, 0);
            idle = Instant::now();
        }
    }
    let (pad, steps) = player.join().unwrap();
    let settle = Instant::now() + Duration::from_millis(300);
    while Instant::now() < settle {
        got.extend(rx.next());
    }

    let want: Vec<Pad> = steps.iter().map(|s| Pad::of_step(&s.state)).collect();
    let mut at = 0;
    for s in &got {
        assert_ne!(
            s.flags & state_flags::MOTION,
            0,
            "every state carries motion"
        );
        let p = Pad::of_state(s);
        if p != want[at] {
            assert!(
                want.get(at + 1) == Some(&p),
                "state {p:?} after step `{}` matches neither it nor the next",
                steps[at].id
            );
            at += 1;
        }
    }
    assert_eq!(
        at,
        steps.len() - 1,
        "every step arrived, the last was `{}`",
        steps[at].id
    );

    assert!(
        rumble.drain().is_empty(),
        "no rumble before the receiver asks"
    );
    let sent = monotonic_us();
    rx.feedback(200, 100, 15);
    let (_, upload) = next_ff(&rumble);
    let FfKind::Upload {
        effect,
        strong,
        weak,
        ..
    } = upload
    else {
        panic!("{upload:?} instead of an upload");
    };
    assert_eq!((strong, weak), (200 * 257, 100 * 257));
    assert_eq!(next_ff(&rumble).1, FfKind::Play { effect, count: 1 });
    let (stopped, kind) = next_ff(&rumble);
    assert_eq!(kind, FfKind::Stop { effect });
    // The time to live starts when the sender reads the feedback, after it was sent.
    let ttl_ms = (stopped - sent) / 1000;
    assert!(
        (150..400).contains(&ttl_ms),
        "rumble stopped after {ttl_ms} ms for a 150 ms time to live"
    );

    rx.feedback(255, 0, 255);
    assert_eq!(
        next_ff(&rumble).1,
        FfKind::Upload {
            effect,
            strong: 65535,
            weak: 0,
            length_ms: 0,
            delay_ms: 0
        }
    );
    assert_eq!(next_ff(&rumble).1, FfKind::Play { effect, count: 1 });
    assert_eq!(
        rumble.motors(),
        Motors {
            strong: 65535,
            weak: 0
        }
    );

    let killed = monotonic_us();
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    loop {
        let (t, kind) = next_ff(&rumble);
        assert!(
            !matches!(kind, FfKind::Play { .. } | FfKind::Upload { .. }),
            "{kind:?} after the kill"
        );
        if kind == (FfKind::Erase { effect }) {
            assert!(t >= killed);
            break;
        }
    }
    assert_eq!(
        rumble.motors(),
        Motors::default(),
        "nothing plays once the sender is gone"
    );
    drop(pad);
    fs::remove_dir_all(&dir).unwrap();
}

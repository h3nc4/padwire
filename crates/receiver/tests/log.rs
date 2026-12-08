//! The receiver binary with its log on a full pipe that nobody reads, as when the disk under its log stalls.
#![cfg(all(feature = "null", target_os = "linux"))]

use std::io::{self, BufRead, BufReader, PipeReader, PipeWriter, Write};
use std::net::UdpSocket;
use std::os::fd::AsRawFd;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use std::{fs, thread};

use padwire_proto::{self as proto, Hello, HelloAck, Psk, SessionKey, buttons};

const BIN: &str = env!("CARGO_BIN_EXE_padwire-receiver");
const PSK: Psk = Psk::new([7; 32]);
const PRESSES: u32 = 20;
/// The slowest rumble allowed after a press, far below the 500 ms after which the receiver goes neutral.
const ON_TIME: Duration = Duration::from_millis(250);

struct Killed(Child);

impl Drop for Killed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn set_nonblocking(w: &PipeWriter, on: bool) {
    let fd = w.as_raw_fd();
    // SAFETY: fcntl on a pipe fd this test owns, with flags read from that fd.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        let flags = if on {
            flags | libc::O_NONBLOCK
        } else {
            flags & !libc::O_NONBLOCK
        };
        assert_eq!(libc::fcntl(fd, libc::F_SETFL, flags), 0);
    }
}

/// A pipe filled to the last byte, whose next write blocks until someone reads the other end.
fn full_pipe() -> (PipeReader, PipeWriter) {
    let (unread, mut w) = io::pipe().unwrap();
    set_nonblocking(&w, true);
    for chunk in [&[b'x'; 4096][..], b"x"] {
        loop {
            match w.write(chunk) {
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("filling the pipe: {e}"),
            }
        }
    }
    set_nonblocking(&w, false);
    (unread, w)
}

fn state(key: &SessionKey, session: u16, seq: u32, buttons: u32) -> [u8; proto::State::LEN] {
    proto::State {
        session,
        flags: 0,
        seq,
        time_us: seq * 1000,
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
    .encode(key)
}

#[test]
fn a_stalled_log_holds_neither_states_nor_rumble() {
    let dir = std::env::temp_dir().join(format!("padwire-rx-log-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let psk = dir.join("psk");
    fs::write(&psk, "07".repeat(32)).unwrap();
    let port = UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let listen = format!("127.0.0.1:{port}");
    let (_unread, log) = full_pipe();
    let mut child = Command::new(BIN)
        .args([
            "--listen",
            &listen,
            "--allow",
            "127.0.0.1",
            "--latency-probe",
        ])
        .arg("--psk-file")
        .arg(&psk)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(log)
        .spawn()
        .unwrap();
    let applied = BufReader::new(child.stdout.take().unwrap());
    let _child = Killed(child);
    let (tx, states) = mpsc::channel();
    thread::spawn(move || {
        for line in applied.lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
    peer.connect(&listen).unwrap();
    peer.set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let hello = Hello {
        caps: proto::hello_flags::ALL,
        client_nonce: [3; 16],
        requested_pad: proto::pad::RECEIVER_CHOICE,
    }
    .encode(&PSK);
    let mut buf = [0; 128];
    let deadline = Instant::now() + Duration::from_secs(5);
    let ack = loop {
        assert!(Instant::now() < deadline, "no hello-ack within 5 s");
        // The receiver may still be binding, and its refusal comes back as an error on the next call.
        let _ = peer.send(&hello);
        if let Ok(n) = peer.recv(&mut buf)
            && let Ok(ack) = HelloAck::decode(&buf[..n], &PSK)
        {
            break ack;
        }
    };
    let key = ack.session_key(&PSK);
    peer.set_read_timeout(Some(4 * ON_TIME)).unwrap();

    let mut slowest = Duration::ZERO;
    let mut seq = 0;
    for _ in 0..PRESSES {
        for (pressed, large) in [(buttons::TOUCHPAD, u8::MAX), (0, 0)] {
            seq += 1;
            let sent = Instant::now();
            peer.send(&state(&key, ack.session, seq, pressed)).unwrap();
            loop {
                let n = peer.recv(&mut buf).expect("feedback within 1 s");
                let fb = proto::Feedback::decode(&buf[..n], &key).unwrap();
                if fb.large_motor == large && fb.echo_time_us == seq * 1000 {
                    break;
                }
            }
            slowest = slowest.max(sent.elapsed());
        }
    }
    assert!(slowest < ON_TIME, "slowest rumble {slowest:?}");

    let pressed = format!("\"buttons\":{},", buttons::TOUCHPAD);
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut applied = 0;
    while applied < PRESSES {
        let left = deadline.saturating_duration_since(Instant::now());
        let line = states.recv_timeout(left).expect("every press applied");
        applied += u32::from(line.contains(&pressed));
    }
}

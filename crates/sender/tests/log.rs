//! The sender binary with its log on a full pipe that nobody reads, as when the screen's flash stalls a log write.

#![cfg(target_os = "linux")]

use std::fs;
use std::io::{self, PipeReader, PipeWriter, Write};
use std::net::UdpSocket;
use std::os::fd::AsRawFd;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use padwire_proto::{Feedback, Hello, HelloAck, Psk, State};

const BIN: &str = env!("CARGO_BIN_EXE_padwire-sender");
const PSK: Psk = Psk::new([5; 32]);
const FEEDBACKS: u32 = 20;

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

#[test]
fn a_stalled_log_holds_neither_states_nor_feedback() {
    let dir = std::env::temp_dir().join(format!("padwire-tx-log-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let psk = dir.join("psk");
    fs::write(&psk, "05".repeat(32)).unwrap();
    let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
    rx.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let (_unread, log) = full_pipe();
    let child = Command::new(BIN)
        .arg("--receiver")
        .arg(rx.local_addr().unwrap().to_string())
        .arg("--psk")
        .arg(&psk)
        .args(["--sys", "/nonexistent", "--dev", "/nonexistent"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .unwrap();
    let _child = Killed(child);

    let mut buf = [0; 128];
    let (n, from) = rx.recv_from(&mut buf).expect("a hello within 5 s");
    let hello = Hello::decode(&buf[..n], &PSK).unwrap();
    rx.connect(from).unwrap();
    let ack = HelloAck {
        session: 9,
        host_nonce: [1; 16],
        client_nonce: hello.client_nonce,
        pad: padwire_proto::pad::XBOX360,
    };
    rx.send(&ack.encode(&PSK)).unwrap();
    let key = ack.session_key(&PSK);

    let mut slowest = Duration::ZERO;
    for seq in 1..=FEEDBACKS {
        let fb = Feedback {
            session: 9,
            seq,
            echo_time_us: 0,
            hold_us: 0,
            large_motor: 255,
            small_motor: 0,
            lightbar: [0; 3],
            ttl: 15,
            pad: padwire_proto::pad::XBOX360,
        };
        let sent = Instant::now();
        rx.send(&fb.encode(&key)).unwrap();
        loop {
            let n = rx.recv(&mut buf).expect("a state within 5 s");
            if State::decode(&buf[..n], &key).is_ok_and(|s| s.feedback_seq == seq) {
                break;
            }
        }
        slowest = slowest.max(sent.elapsed());
    }
    // The sender echoes a feedback in its next state, at most 20 ms later while the pad is idle.
    assert!(
        slowest < Duration::from_millis(250),
        "slowest echo {slowest:?}"
    );
}

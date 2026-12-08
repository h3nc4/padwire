//! The sender's loop over a real UDP socket on loopback, against a minimal receiver built from padwire-proto.

#![cfg(target_os = "linux")]

use std::io::{self, Write};
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use padwire_proto::{Feedback, Hello, HelloAck, Psk, SessionKey, State, pad};
use padwire_sender::session::random_nonce;
use padwire_sender::{Caps, Log, PadLink, Paths, Sender, Session};
use padwire_time::SystemClock;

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

fn next_state(rx: &UdpSocket, key: &SessionKey) -> State {
    let mut buf = [0; 128];
    loop {
        let n = rx.recv(&mut buf).expect("a datagram within the timeout");
        if let Ok(s) = State::decode(&buf[..n], key) {
            return s;
        }
    }
}

#[test]
fn handshake_states_and_feedback_over_loopback() {
    let psk = Psk::new([0x42; 32]);
    let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
    rx.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
    tx.connect(rx.local_addr().unwrap()).unwrap();
    tx.set_nonblocking(true).unwrap();

    let clock = SystemClock::new();
    let paths = Paths {
        sys: "/nonexistent".into(),
        dev_input: "/nonexistent".into(),
    };
    let link = PadLink::new(paths, clock);
    let session = Session::new(
        clock,
        psk.clone(),
        pad::DS4,
        Caps::default(),
        Box::new(random_nonce),
    );
    let lines = Lines::default();
    let mut sender = Sender::new(clock, session, link, tx, Log::new(lines.clone()).unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let running = {
        let stop = stop.clone();
        thread::spawn(move || sender.run(&stop))
    };

    let mut buf = [0; 128];
    let (n, from) = rx.recv_from(&mut buf).unwrap();
    let hello = Hello::decode(&buf[..n], &psk).unwrap();
    assert_eq!((hello.caps, hello.requested_pad), (0, pad::DS4));
    rx.connect(from).unwrap();
    let ack = HelloAck {
        session: 77,
        host_nonce: [9; 16],
        client_nonce: hello.client_nonce,
        pad: pad::XBOX360,
    };
    rx.send(&ack.encode(&psk)).unwrap();
    let key = ack.session_key(&psk);

    let first = next_state(&rx, &key);
    assert_eq!((first.session, first.seq, first.feedback_seq), (77, 1, 0));
    assert_eq!((first.buttons, first.sticks, first.hat), (0, [128; 4], 8));
    let mut last = first;
    for _ in 0..5 {
        let s = next_state(&rx, &key);
        assert_eq!(s.seq, last.seq + 1, "loopback loses nothing");
        last = s;
    }

    let fb = Feedback {
        session: 77,
        seq: 1,
        echo_time_us: last.time_us,
        hold_us: 100,
        large_motor: 10,
        small_motor: 20,
        lightbar: [1, 2, 3],
        ttl: 15,
        pad: pad::XBOX360,
    };
    rx.send(&fb.encode(&key)).unwrap();
    let echoed = (0..50)
        .map(|_| next_state(&rx, &key))
        .any(|s| s.feedback_seq == 1);
    assert!(echoed, "a state echoes the feedback sequence");

    stop.store(true, Ordering::Relaxed);
    running.join().unwrap().unwrap();
    let log = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
    assert!(log.contains(" handshake reason=start "), "{log}");
    assert!(log.contains(" session id=77 pad=x360\n"), "{log}");
}

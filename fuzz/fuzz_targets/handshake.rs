#![no_main]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use libfuzzer_sys::fuzz_target;
use padwire_proto::{Hello, HelloAck, Psk, SessionKey, State, Switch, Touch, seq_newer};
use padwire_receiver::net::{Config, Downlink, Event, Receiver, Transport};
use padwire_receiver::{Backend, FeedbackSink, NullBackend, PadKind};
use padwire_time::FakeClock;

const PSK: Psk = Psk::new([3; 32]);

#[derive(Default)]
struct Last(Mutex<Option<Vec<u8>>>);

impl Transport for Last {
    fn send(&self, _to: SocketAddr, datagram: &[u8]) {
        *self.0.lock().unwrap() = Some(datagram.to_vec());
    }
}

// Each step is an opcode with its operands, which builds a signed or encrypted message, raw bytes, a clock step or
// feedback. A state or switch may go first with one bit flipped, which the receiver must drop.
fuzz_target!(|data: &[u8]| {
    let clock = FakeClock::new();
    let sent = Arc::new(Last::default());
    let downlink = Arc::new(Downlink::new(clock.clone(), Arc::clone(&sent)));
    let sink: FeedbackSink = {
        let d = Arc::clone(&downlink);
        Arc::new(move |fb| d.offer(fb))
    };
    let mut n = 0u8;
    let random = Box::new(move |buf: &mut [u8]| {
        for b in buf {
            n = n.wrapping_add(17);
            *b = n;
        }
    });
    let backend = NullBackend::new(std::io::sink(), sink);
    let mut rx = Receiver::new(PSK, Config::default(), backend, downlink, random);
    let from = |port: u8| SocketAddr::from(([10, 0, 0, 1], 5000 + u16::from(port % 4)));
    let mut key: Option<(u16, SessionKey, [u8; 16])> = None;
    // The last sequence applied in each session, by its id and host nonce, which the counter random source repeats.
    let mut applied: Vec<(u16, [u8; 16], u32)> = Vec::new();
    let mut switched: Vec<(u16, [u8; 16], u32)> = Vec::new();

    let mut bytes = data.iter().copied();
    while let Some(op) = bytes.next() {
        let mut next = || bytes.next().unwrap_or(0);
        match op % 6 {
            0 => {
                let hello = Hello {
                    caps: u16::from(next()),
                    client_nonce: [next(); 16],
                    requested_pad: next() % 4,
                };
                rx.on_datagram(from(next()), &hello.encode(&PSK));
                let mut reack = false;
                rx.drain_events(|e| reack |= matches!(e, Event::Reack { .. }));
                if let Some(d) = sent.0.lock().unwrap().take()
                    && let Ok(ack) = HelloAck::decode(&d, &PSK)
                {
                    assert_ne!(ack.session, 0);
                    assert!(
                        rx.session() == Some(ack.session) || rx.pending().any(|p| p == ack.session)
                    );
                    if !reack {
                        applied.retain(|(id, h, _)| (*id, *h) != (ack.session, ack.host_nonce));
                        switched.retain(|(id, h, _)| (*id, *h) != (ack.session, ack.host_nonce));
                    }
                    key = Some((ack.session, ack.session_key(&PSK), ack.host_nonce));
                }
            }
            1 => {
                let Some((session, k, host)) = &key else {
                    continue;
                };
                let seq = u32::from_le_bytes([next(), next(), next(), next()]);
                let state = State {
                    session: *session,
                    flags: u16::from(next()),
                    seq,
                    time_us: seq,
                    buttons: u32::from(next()) << 4,
                    sticks: [next(), next(), next(), next()],
                    l2: next(),
                    r2: next(),
                    hat: next(),
                    battery: next(),
                    gyro: [i16::from(next()); 3],
                    accel: [i16::from(next()); 3],
                    touches: [Touch {
                        id: next(),
                        x: u16::from(next()) << 3,
                        y: u16::from(next()) << 2,
                    }; 2],
                    feedback_seq: 0,
                };
                let wire = state.encode(k);
                let before = rx.backend().plugged();
                let flip = usize::from(next()) | usize::from(next()) << 8;
                if flip & 1 == 1 {
                    let bit = (flip >> 1) % (wire.len() * 8);
                    let mut forged = wire;
                    forged[bit / 8] ^= 1 << (bit % 8);
                    rx.on_datagram(from(next()), &forged);
                    assert_eq!(rx.backend().plugged(), before);
                }
                rx.on_datagram(from(next()), &wire);
                let last = applied
                    .iter_mut()
                    .find(|(id, h, _)| (id, h) == (session, host));
                let newer = last.as_ref().is_none_or(|(_, _, l)| seq_newer(seq, *l));
                if newer && rx.session() == Some(*session) {
                    match last {
                        Some((_, _, l)) => *l = seq,
                        None => applied.push((*session, *host, seq)),
                    }
                    assert!(rx.backend().plugged().is_some());
                } else {
                    assert_eq!(rx.backend().plugged(), before);
                }
            }
            2 => {
                let len = usize::from(next() % 72);
                let raw: Vec<u8> = (0..len).map(|_| next()).collect();
                rx.on_datagram(from(next()), &raw);
            }
            5 => {
                let Some((session, k, host)) = &key else {
                    continue;
                };
                let seq = u32::from(next());
                let pad = next() % 4;
                let switch = Switch {
                    session: *session,
                    seq,
                    pad,
                };
                let wire = switch.encode(k);
                let before = rx.backend().plugged();
                let flip = usize::from(next()) | usize::from(next()) << 8;
                if flip & 1 == 1 {
                    let bit = (flip >> 1) % (wire.len() * 8);
                    let mut forged = wire;
                    forged[bit / 8] ^= 1 << (bit % 8);
                    rx.on_datagram(from(next()), &forged);
                    assert_eq!(rx.backend().plugged(), before);
                }
                rx.on_datagram(from(next()), &wire);
                let last = switched
                    .iter_mut()
                    .find(|(id, h, _)| (id, h) == (session, host));
                let newer = last.as_ref().is_none_or(|(_, _, l)| seq_newer(seq, *l));
                let kind = PadKind::from_wire(pad);
                if let Some(kind) = kind.filter(|_| newer && rx.session() == Some(*session)) {
                    match last {
                        Some((_, _, l)) => *l = seq,
                        None => switched.push((*session, *host, seq)),
                    }
                    assert_eq!(rx.backend().plugged(), before.map(|_| kind));
                } else {
                    assert_eq!(rx.backend().plugged(), before);
                }
            }
            3 => {
                clock.advance(Duration::from_millis(u64::from(next()) * 200));
                rx.tick();
            }
            _ => rx.backend().inject_feedback(padwire_receiver::Feedback {
                large: next(),
                small: next(),
                lightbar: None,
            }),
        }
        rx.drain_events(|_| {});
    }
});

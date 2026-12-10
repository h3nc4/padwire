//! The adversarial suite from docs/testing.md, against the release binaries over loopback.
//! `scripts/check.sh` builds them and runs these with `--ignored --test-threads 1`. The flood then has the host to itself.

#![cfg(target_os = "linux")]

use std::collections::{HashMap, HashSet};
use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use padwire_adversarial::{
    Dir, Drops, Process, Proxy, Rng, Scratch, Seen, Sink, forge, free_port, percentile, receiver,
    sender, sessions, socket_drops, socket_queue, wait_for,
};
use padwire_proto::{Feedback, MsgType, Psk, SessionKey, State, Switch, buttons, pad};

const PSK: Psk = Psk::new([0x5a; 32]);
const OTHER: Psk = Psk::new([0xa5; 32]);
const ALLOWED: &str = "127.0.0.1";
const STATE_LINE: &str = "\"event\":\"state\"";
const SECOND: Duration = Duration::from_secs(1);

struct Rig {
    scratch: Scratch,
    port: u16,
    rx: Process,
    proxy: Proxy,
    tx: Process,
}

impl Rig {
    /// A receiver, a proxy and a sender with one session open and states arriving.
    fn new(name: &str) -> Self {
        let scratch = Scratch::new(name);
        let psk = scratch.psk("psk", &PSK);
        let port = free_port();
        let rx = receiver(&psk, port, ALLOWED);
        let proxy = Proxy::new(SocketAddr::from(([127, 0, 0, 1], port)));
        let tx = sender(&psk, proxy.addr());
        tx.err.wait(" session id=", 1, 5 * SECOND);
        rx.out.wait(STATE_LINE, 1, 5 * SECOND);
        Self {
            scratch,
            port,
            rx,
            proxy,
            tx,
        }
    }

    fn sessions(&self) -> Vec<Seen> {
        sessions(&self.proxy.captured(), &PSK)
    }

    /// Waits until the newest session has sent `n` feedbacks, the first right after the ack and then one a second.
    /// Waits for `n` feedbacks of distinct seq, since the receiver sends each one twice.
    fn feedbacks(&self, n: usize) -> Seen {
        wait_for(5 * SECOND, "feedback", || {
            self.sessions().pop().filter(|s| {
                let mut seqs: Vec<u32> = s.feedback.iter().map(|(_, f, _)| f.seq).collect();
                seqs.dedup();
                seqs.len() >= n
            })
        })
    }

    fn restart_receiver(&mut self) -> Instant {
        self.rx.kill();
        let killed = Instant::now();
        self.rx = receiver(&self.scratch.psk("psk", &PSK), self.port, ALLOWED);
        killed
    }

    /// Waits for the receiver's next drop report after `since` and returns it.
    fn drops_after(&self, since: Instant, timeout: Duration) -> Drops {
        let line = wait_for(timeout, "a drop report", || {
            self.rx
                .err
                .matching(" dropped ")
                .into_iter()
                .find(|(at, _)| *at > since)
        });
        Drops::parse(&line.1).expect("a drop report")
    }
}

/// Checks that every state echoes a feedback sequence the receiver really sent before it, and never goes back.
fn echoes_only_real_feedback(s: &Seen) {
    let mut last = 0;
    for (at, state, _) in &s.states {
        let sent = s
            .feedback
            .iter()
            .filter(|(f_at, _, _)| f_at < at)
            .map(|(_, f, _)| f.seq)
            .max()
            .unwrap_or(0);
        assert!(
            state.feedback_seq <= sent && state.feedback_seq >= last,
            "state {} echoes feedback {} with {sent} sent and {last} echoed before",
            state.seq,
            state.feedback_seq
        );
        last = state.feedback_seq;
    }
}

#[test]
#[ignore = "needs the release binaries, scripts/check.sh runs it"]
fn replay_within_a_session_is_rejected() {
    let r = Rig::new("replay-within");
    let s = r.feedbacks(2);
    let sessions_before = r.rx.err.count(" session id=");

    // Holding the live sender back makes any applied replay show up as a state line.
    r.proxy.hold(true);
    thread::sleep(Duration::from_millis(30));
    let lines = r.rx.out.count(STATE_LINE);
    let replayed = Instant::now();
    for (_, _, bytes) in &s.states {
        r.proxy.to_receiver(bytes);
    }
    r.proxy.to_receiver(&s.hello);
    r.proxy.to_receiver(&s.ack);
    for (_, _, bytes) in &s.feedback {
        r.proxy.to_receiver(bytes);
    }
    thread::sleep(Duration::from_millis(200));
    assert_eq!(
        r.rx.out.count(STATE_LINE),
        lines,
        "a replayed state was applied"
    );
    r.proxy.hold(false);

    r.proxy.to_sender(&s.ack);
    for (_, _, bytes) in &s.feedback {
        r.proxy.to_sender(bytes);
    }
    let drops = r.drops_after(replayed, 3 * SECOND);
    assert_eq!(
        drops,
        Drops {
            direction: 1 + s.feedback.len() as u64,
            stale: s.states.len() as u64,
            ..Drops::default()
        }
    );
    assert_eq!(
        r.rx.err.count(" reack "),
        1,
        "the hello is acked again once"
    );
    assert_eq!(r.rx.err.count(" session id="), sessions_before);
    assert_eq!(r.tx.err.count(" session id="), 1);

    let mark = Instant::now();
    let after = wait_for(2 * SECOND, "states after the replay", || {
        let s = r.sessions().pop()?;
        (s.states.iter().filter(|(at, _, _)| *at > mark).count() >= 10).then_some(s)
    });
    assert_eq!(after.id, s.id);
    echoes_only_real_feedback(&after);
    let newest = s.feedback.iter().map(|(_, f, _)| f.seq).max().unwrap();
    let last = after.states.last().unwrap().1.feedback_seq;
    assert!(
        last >= newest,
        "the sender went back to feedback {last} from {newest}"
    );
}

#[test]
#[ignore = "needs the release binaries, scripts/check.sh runs it"]
fn replay_across_sessions_is_rejected() {
    let mut r = Rig::new("replay-across");
    let old = r.feedbacks(3);

    r.tx.kill();
    r.tx = sender(&r.scratch.psk("psk", &PSK), r.proxy.addr());
    r.tx.err.wait(" session id=", 1, 5 * SECOND);
    r.rx.err.wait(" session id=", 2, 5 * SECOND);
    let new = wait_for(2 * SECOND, "the new session's states", || {
        r.sessions()
            .pop()
            .filter(|s| s.id != old.id && !s.states.is_empty())
    });
    let lines = r.rx.out.count(STATE_LINE);

    let replayed = Instant::now();
    r.proxy.to_receiver(&old.hello);
    for (_, _, bytes) in &old.states {
        r.proxy.to_receiver(bytes);
    }
    r.proxy.to_receiver(&old.ack);
    for (_, _, bytes) in &old.feedback {
        r.proxy.to_receiver(bytes);
        r.proxy.to_sender(bytes);
    }
    r.proxy.to_sender(&old.ack);

    let drops = r.drops_after(replayed, 3 * SECOND);
    assert_eq!(
        drops,
        Drops {
            direction: 1 + old.feedback.len() as u64,
            session: old.states.len() as u64,
            replay: 1,
            ..Drops::default()
        }
    );
    assert_eq!(r.rx.err.count(" session id="), 2);
    assert_eq!(r.tx.err.count(" session id="), 1);
    assert!(
        r.rx.out.count(STATE_LINE) > lines,
        "the new session's states keep coming"
    );
    let now = r.sessions().pop().unwrap();
    assert_eq!(now.id, new.id);
    echoes_only_real_feedback(&now);
}

const DS4_PLUG: &str = r#"{"event":"plug","pad":"ds4"}"#;

#[test]
#[ignore = "needs the release binaries, scripts/check.sh runs it"]
fn switch_requests_are_authenticated_and_never_replayed() {
    let mut r = Rig::new("switch");
    let s = r.feedbacks(1);
    let switch = |seq, pad, key: &SessionKey| {
        Switch {
            session: s.id,
            seq,
            pad,
        }
        .encode(key)
    };

    // A feedback the sender cannot verify must not move its pad either.
    let old_fb = s.feedback[0].1;
    let forged_fb = Feedback {
        seq: old_fb.seq + 1000,
        pad: pad::DS4,
        ..old_fb
    };
    r.proxy
        .to_sender(&forged_fb.encode(&SessionKey::new([7; 32])));

    let genuine = switch(1, pad::DS4, &s.key);
    r.proxy.to_receiver(&genuine);
    r.rx.err.wait(" switch id=", 1, 2 * SECOND);
    r.rx.out.wait(DS4_PLUG, 1, 2 * SECOND);
    r.tx.err.wait(" switched pad=ds4", 1, 2 * SECOND);

    let burst = Instant::now();
    let mut bit = genuine;
    bit[Switch::LEN - 1] ^= 1;
    for bytes in [
        bit,
        switch(2, pad::XBOX360, &SessionKey::new(*PSK.as_bytes())),
        switch(2, pad::XBOX360, &SessionKey::new([7; 32])),
        genuine,
        genuine,
        switch(0, pad::XBOX360, &s.key),
        switch(3, 3, &s.key),
    ] {
        r.proxy.to_receiver(&bytes);
    }
    let mut foreign = Switch::decode(&switch(4, pad::XBOX360, &s.key), &s.key).unwrap();
    foreign.session ^= 1;
    r.proxy.to_receiver(&foreign.encode(&s.key));
    for (_, _, bytes) in &s.feedback {
        r.proxy.to_sender(bytes);
    }
    let drops = r.drops_after(burst, 3 * SECOND);
    assert_eq!(
        drops,
        Drops {
            forged: 3,
            stale: 3,
            malformed: 1,
            session: 1,
            ..Drops::default()
        }
    );
    assert_eq!(r.rx.err.count(" switch id="), 1);
    assert_eq!(r.rx.out.count(DS4_PLUG), 1);
    assert_eq!(
        r.tx.err.count(" switched "),
        1,
        "old feedback naming the x360 sent the sender back"
    );

    // A new sender process, because the old one's next hello would request the DS4.
    r.tx.kill();
    r.tx = sender(&r.scratch.psk("psk", &PSK), r.proxy.addr());
    r.rx.err.wait(" session id=", 2, 5 * SECOND);
    r.rx.out
        .wait(r#"{"event":"plug","pad":"x360"}"#, 2, 5 * SECOND);
    let replayed = Instant::now();
    r.proxy.to_receiver(&genuine);
    let drops = r.drops_after(replayed, 12 * SECOND);
    assert_eq!(
        drops,
        Drops {
            session: 1,
            ..Drops::default()
        }
    );
    assert_eq!(r.rx.err.count(" switch id="), 1);
    assert_eq!(r.rx.out.count(DS4_PLUG), 1);
}

#[test]
#[ignore = "needs the release binaries, scripts/check.sh runs it"]
fn wrong_key_never_gets_an_ack_or_moves_the_pad() {
    let r = Rig::new("wrong-key");
    let other = r.scratch.psk("other", &OTHER);
    let proxy = Proxy::new(SocketAddr::from(([127, 0, 0, 1], r.port)));
    let start = Instant::now();
    let tx = sender(&other, proxy.addr());
    thread::sleep(Duration::from_millis(2500));

    let captured = proxy.captured();
    let hellos = captured
        .iter()
        .filter(|d| d.kind() == Some(MsgType::Hello))
        .count();
    assert!(
        hellos >= 3,
        "the sender retries its hello every second, sent {hellos}"
    );
    assert!(
        captured.iter().all(|d| d.dir == Dir::Up),
        "the receiver answered a hello under another key"
    );
    assert_eq!(tx.err.count(" session id="), 0);
    assert_eq!(r.rx.err.count(" session id="), 1);
    assert_eq!(r.rx.out.count("\"event\":\"plug\""), 1);
    let drops = r.drops_after(start, 2 * SECOND);
    assert!(
        drops.forged >= 1 && drops.forged <= hellos as u64,
        "{drops:?}"
    );
    assert_eq!(drops.total(), drops.forged, "{drops:?}");
    assert_eq!(r.sessions().len(), 1);
}

fn flipped(wire: &[u8], byte: usize, bit: u8) -> Vec<u8> {
    let mut out = wire.to_vec();
    out[byte] ^= 1 << bit;
    out
}

#[test]
#[ignore = "needs the release binaries, scripts/check.sh runs it"]
fn forged_and_bit_flipped_session_messages_are_refused() {
    let r = Rig::new("aead-forgery");
    let s = r.feedbacks(2);
    r.proxy.hold(true);
    thread::sleep(Duration::from_millis(30));
    let lines = r.rx.out.count(STATE_LINE);

    // The receiver opens a state before its sequence check, so even a stale state is refused as forged.
    let wrong = SessionKey::new([0x33; 32]);
    let (_, last, wire) = s.states.last().unwrap();
    let ahead = State {
        seq: last.seq + 1000,
        buttons: buttons::CROSS,
        ..*last
    };
    let states = [
        flipped(wire, 20, 0),
        flipped(wire, State::LEN - 1, 7),
        flipped(wire, 11, 0),
        ahead.encode(&wrong).to_vec(),
        [&ahead.encode(&s.key)[..State::LEN - 16], &[0u8; 16][..]].concat(),
    ];
    let (_, newest, fb) = s.feedback.last().unwrap();
    let rumble = Feedback {
        seq: newest.seq + 1000,
        large_motor: 255,
        ..*newest
    };
    let feedback = [
        flipped(fb, 20, 0),
        flipped(fb, 11, 0),
        rumble.encode(&wrong).to_vec(),
    ];
    let sent = Instant::now();
    for bytes in &states {
        r.proxy.to_receiver(bytes);
    }
    for bytes in &feedback {
        r.proxy.to_sender(bytes);
    }
    thread::sleep(Duration::from_millis(200));
    assert_eq!(
        r.rx.out.count(STATE_LINE),
        lines,
        "a forged state was applied"
    );
    let drops = r.drops_after(sent, 3 * SECOND);
    assert_eq!(
        drops,
        Drops {
            forged: states.len() as u64,
            ..Drops::default()
        }
    );
    r.proxy.hold(false);

    let mark = Instant::now();
    let after = wait_for(2 * SECOND, "states after the forgeries", || {
        let s = r.sessions().pop()?;
        (s.states.iter().filter(|(at, _, _)| *at > mark).count() >= 10).then_some(s)
    });
    assert_eq!(after.id, s.id);
    echoes_only_real_feedback(&after);
    assert_eq!(r.tx.err.count(" session id="), 1);
}

const FLOOD_RATE: u64 = 100_000;
const FLOOD_FOR: Duration = Duration::from_secs(10);
const BASELINE_FOR: Duration = Duration::from_secs(3);
/// Added p99 latency the flood may cost the real sender's states.
const LATENCY_BOUND: Duration = Duration::from_millis(1);
/// Added delay of the slowest real state during the flood, over the slowest before it.
const MAX_BOUND: Duration = Duration::from_millis(5);

/// Sends forged datagrams at `rate` per second for `length` from `threads` threads, the even ones from the allowed
/// address, each datagram to every address in `to`.
fn flood(
    to: &[SocketAddr],
    session: u16,
    rate: u64,
    length: Duration,
    threads: u64,
) -> (u64, Duration) {
    let stop = Arc::new(AtomicBool::new(false));
    let start = Instant::now();
    let workers: Vec<_> = (0..threads)
        .map(|t| {
            let stop = Arc::clone(&stop);
            let to = to.to_vec();
            thread::spawn(move || {
                let ip = if t % 2 == 0 { "127.0.0.1" } else { "127.0.0.2" };
                let sockets: Vec<UdpSocket> = (0..4)
                    .map(|_| UdpSocket::bind((ip, 0)).expect("a flood socket"))
                    .collect();
                let mut rng = Rng::new(0x9e37_79b9_7f4a_7c15 ^ t);
                let mut buf = [0u8; 256];
                let per = rate / threads;
                let batch = 50u64;
                let mut sent = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    let due = start + Duration::from_secs_f64(sent as f64 / per as f64);
                    if let Some(wait) = due.checked_duration_since(Instant::now()) {
                        thread::sleep(wait);
                    }
                    for _ in 0..batch {
                        let n = forge(&mut rng, session, &mut buf);
                        let s = &sockets[(rng.next_u64() % 4) as usize];
                        for to in &to {
                            let _ = s.send_to(&buf[..n], to);
                        }
                        sent += 1;
                    }
                }
                sent
            })
        })
        .collect();
    thread::sleep(length);
    stop.store(true, Ordering::Relaxed);
    let elapsed = start.elapsed();
    let sent = workers.into_iter().map(|w| w.join().unwrap()).sum();
    (sent, elapsed)
}

#[test]
#[ignore = "needs the release binaries, scripts/check.sh runs it"]
fn flood_leaves_the_real_sender_unaffected() {
    let r = Rig::new("flood");
    r.proxy.count_queued(r.rx.queued());
    let s = r.feedbacks(2);
    thread::sleep(BASELINE_FOR);

    let cpu_before = r.rx.cpu();
    let waits_before = r.rx.queued().total();
    let socket_before = socket_drops(r.port);
    let start = Instant::now();
    let to = SocketAddr::from(([127, 0, 0, 1], r.port));
    let (sent, elapsed) = flood(&[to], s.id, FLOOD_RATE, FLOOD_FOR, 2);
    let cpu = r.rx.cpu() - cpu_before;
    let held_off = r.rx.queued().total() - waits_before >= cpu;
    let end = Instant::now();
    let cores = cpu.as_secs_f64() / (end - start).as_secs_f64();
    let rate = sent as f64 / elapsed.as_secs_f64();

    thread::sleep(Duration::from_millis(200));
    r.proxy.hold(true);
    thread::sleep(Duration::from_millis(100));
    let seen = r.sessions();
    assert_eq!(seen.len(), 1, "the flood opened a session");
    let states = &seen[0].states;
    for w in states.windows(2) {
        assert_eq!(w[1].1.seq, w[0].1.seq + 1, "states arrive in order");
    }
    let applied = r.rx.out.queued(STATE_LINE);
    let captured = r.proxy.captured();
    let queued: HashMap<&[u8], Duration> = captured
        .iter()
        .filter_map(|d| Some((d.bytes.as_slice(), d.queued?)))
        .collect();
    let backlog: HashMap<&[u8], u64> = captured
        .iter()
        .map(|d| (d.bytes.as_slice(), d.backlog))
        .collect();
    let overflowed: HashSet<&[u8]> = captured
        .iter()
        .filter(|d| d.overflow)
        .map(|d| d.bytes.as_slice())
        .collect();
    // The kernel drops a datagram that finds the receiver's socket full, before the receiver can see it. A state
    // counts as lost there when the socket overflowed as it was sent and no line came before the next state.
    let mut lines = applied.iter().copied().peekable();
    let mut paired = Vec::new();
    let mut lost = 0;
    for (i, (sent_at, _, bytes)) in states.iter().enumerate() {
        let next = states.get(i + 1).map(|s| s.0);
        let dropped = overflowed.contains(bytes.as_slice())
            && match (lines.peek(), next) {
                (None, _) => true,
                (Some((line, _)), Some(next)) => *line >= next,
                (Some(_), None) => false,
            };
        if dropped {
            lost += 1;
        } else if let Some((applied_at, waited)) = lines.next() {
            let waited = queued
                .get(bytes.as_slice())
                .map_or(Duration::ZERO, |q| waited.saturating_sub(*q));
            paired.push((*sent_at, applied_at, waited, backlog[bytes.as_slice()]));
        }
    }
    let socket = socket_drops(r.port) - socket_before;
    assert_eq!(
        applied.len(),
        states.len() - lost,
        "the receiver applied {} of the {} states that reached its socket, which dropped {lost} of the {} \
         the sender sent and {socket} datagrams in all",
        applied.len(),
        states.len() - lost,
        states.len()
    );

    // A state's latency leaves out the time the receiver and the harness's reader sat runnable without a CPU, and the
    // time this cgroup waited for memory, since both belong to the host's other work, as on a host that swaps.
    let mut base = Vec::new();
    let mut flooded = Vec::new();
    let mut raw = (Vec::new(), Vec::new());
    // A state sent behind datagrams already in the receiver's socket waits for them, and on a loaded host that queue
    // grew while other work held the receiver off the CPU. Those states answer only to the max bound.
    let mut behind = Vec::new();
    for (sent_at, applied_at, waited, queue) in &paired {
        let d = *applied_at - *sent_at;
        if *sent_at + BASELINE_FOR >= start && *sent_at < start {
            base.push(d.saturating_sub(*waited));
            raw.0.push(d);
        } else if *sent_at >= start && *sent_at < end && *queue > 0 {
            behind.push(d.saturating_sub(*waited));
        } else if *sent_at >= start && *sent_at < end {
            flooded.push(d.saturating_sub(*waited));
            raw.1.push(d);
        }
    }
    let (b50, b99) = (percentile(&mut base, 0.5), percentile(&mut base, 0.99));
    let (f50, f99) = (
        percentile(&mut flooded, 0.5),
        percentile(&mut flooded, 0.99),
    );
    let bmax = *base.iter().max().unwrap();
    let fmax = *flooded.iter().chain(&behind).max().unwrap();
    let (raw_b99, raw_f99) = (percentile(&mut raw.0, 0.99), percentile(&mut raw.1, 0.99));
    let behind_max = behind.iter().max().copied().unwrap_or_default();

    let drops = r.drops_after(end, 12 * SECOND);
    let reported = Drops::sum(&r.rx.err.matching(" dropped "));
    eprintln!(
        "flood: {sent} datagrams in {elapsed:?}, {rate:.0}/s, receiver {cores:.3} cores, \
         {} of them reached it ({drops:?} in the last report), its socket dropped {socket} and {lost} of the {} \
         states, states {} in the flood and {} more behind a queue in its socket, \
         latency p50 {b50:?} p99 {b99:?} max {bmax:?} before and p50 {f50:?} p99 {f99:?} max {fmax:?} during, \
         max {behind_max:?} behind a queue, p99 {raw_b99:?} before and {raw_f99:?} during with the host's waits",
        reported.total(),
        states.len(),
        flooded.len(),
        behind.len()
    );
    assert!(
        rate >= 0.95 * FLOOD_RATE as f64,
        "the flood reached {rate:.0}/s"
    );
    assert!(cores < 1.0, "the receiver used {cores:.3} cores");
    // A receiver the host kept off the CPU for longer than it ran cannot keep its socket empty, and that is the
    // host's doing, so the rule judges only a receiver that got the CPU it asked for.
    assert!(
        held_off || flooded.len() * 4 >= flooded.len() + behind.len(),
        "{} of the {} states in the flood found a queue in the receiver's socket",
        behind.len(),
        flooded.len() + behind.len()
    );
    assert!(
        f99 <= b99 + LATENCY_BOUND,
        "p99 rose from {b99:?} to {f99:?}"
    );
    assert!(
        fmax <= bmax + MAX_BOUND,
        "the slowest state rose from {bmax:?} to {fmax:?}"
    );
    assert_eq!(reported.replay + reported.stale, 0, "{reported:?}");
}

const COST_RATE: u64 = 50_000;
const COST_FOR: Duration = Duration::from_secs(4);
/// CPU time the receiver may spend on one forged datagram, as a multiple of what a bare receive loop spends on it.
/// Load slows both alike, since they read the same datagrams at the same moment, which a bound in time cannot allow for.
const COST_BOUND: f64 = 1.75;

#[test]
#[ignore = "needs the release binaries, scripts/check.sh runs it"]
fn forged_datagram_costs_near_a_bare_receive() {
    let r = Rig::new("cost");
    let s = r.feedbacks(1);
    let idle_from = (Instant::now(), r.rx.cpu());
    thread::sleep(BASELINE_FOR);
    let idle = (r.rx.cpu() - idle_from.1).as_secs_f64() / idle_from.0.elapsed().as_secs_f64();

    let sink = Sink::new();
    let start = (Instant::now(), r.rx.cpu());
    let to = SocketAddr::from(([127, 0, 0, 1], r.port));
    let (sent, _) = flood(&[to, sink.addr()], s.id, COST_RATE, COST_FOR, 1);
    let end = Instant::now();
    wait_for(5 * SECOND, "an empty receiver socket", || {
        (socket_queue(r.port) == 0).then_some(())
    });
    let (stop, cpu) = (Instant::now(), r.rx.cpu());
    let (read, sink_cpu) = sink.finish();
    let _ = r.drops_after(end, 12 * SECOND);
    let reported = Drops::sum(&r.rx.err.matching(" dropped "));
    let work = (cpu - start.1).as_secs_f64() - idle * (stop - start.0).as_secs_f64();
    let per = Duration::from_secs_f64(work / reported.total() as f64);
    let bare = Duration::from_secs_f64(sink_cpu.as_secs_f64() / read as f64);
    let ratio = per.as_secs_f64() / bare.as_secs_f64();
    eprintln!(
        "cost: {sent} forged datagrams, {} reached the receiver at {per:?} each and {read} a bare \
         receive loop at {bare:?} each, {ratio:.2} times as much, receiver {:?} in all over {:?} with {:.4} cores idle",
        reported.total(),
        cpu - start.1,
        stop - start.0,
        idle
    );
    assert!(
        ratio <= COST_BOUND,
        "each forged datagram cost the receiver {ratio:.2} times what a bare receive does"
    );
}

#[test]
#[ignore = "needs the release binaries, scripts/check.sh runs it"]
fn restarted_receiver_resumes_within_3_s() {
    let mut r = Rig::new("restart");
    r.feedbacks(2);
    let killed = r.restart_receiver();
    let listening = r.rx.started;
    let last_feedback = r
        .proxy
        .captured()
        .iter()
        .filter(|d| d.kind() == Some(MsgType::Feedback) && d.at < killed)
        .map(|d| d.at)
        .max()
        .unwrap();
    let resumed = r.rx.out.wait(STATE_LINE, 1, 5 * SECOND)[0].0;
    eprintln!(
        "restart: resumed {:?} after the restart, {:?} after the old receiver's last feedback",
        resumed - listening,
        resumed - last_feedback
    );
    // The sender shakes hands again 3 s after the last feedback it heard, and one round trip later it is back.
    assert!(resumed - last_feedback <= Duration::from_millis(3100));
    assert!(resumed - listening <= Duration::from_millis(3100));
    assert_eq!(r.tx.err.count(" handshake reason=silence "), 1);
}

#[test]
#[ignore = "needs the release binaries, scripts/check.sh runs it"]
fn old_hello_after_a_restart_leaves_the_live_session() {
    let mut r = Rig::new("restart-replay");
    let old = r.feedbacks(1);
    r.restart_receiver();
    r.rx.out.wait(STATE_LINE, 1, 5 * SECOND);
    let live = wait_for(SECOND, "the new session", || {
        r.sessions().pop().filter(|s| s.id != old.id)
    });
    thread::sleep(Duration::from_millis(200));

    // The new receiver has no memory of the old nonce, so only the live session's state decides.
    let replayed = Instant::now();
    r.proxy.to_receiver(&old.hello);
    thread::sleep(Duration::from_millis(3500));

    let lines: Vec<Instant> =
        r.rx.out
            .matching(STATE_LINE)
            .into_iter()
            .map(|(at, _)| at)
            .filter(|at| *at > replayed)
            .collect();
    let gap = lines
        .windows(2)
        .map(|w| w[1] - w[0])
        .chain(lines.first().map(|f| *f - replayed))
        .max()
        .unwrap_or(Duration::MAX);
    let neutral = r.rx.err.count(" neutral ");
    let replaced = r.rx.err.count(" replaced=");
    eprintln!(
        "restart replay: longest gap {gap:?}, neutral {neutral}, sessions replaced {replaced}"
    );
    assert_eq!(replaced, 0, "the old hello replaced the live session");
    assert_eq!(neutral, 0, "the pad went neutral");
    assert!(
        gap < Duration::from_millis(200),
        "states stopped for {gap:?}"
    );
    let sending = r.sessions().into_iter().rfind(|s| !s.states.is_empty());
    assert_eq!(sending.map(|s| s.id), Some(live.id));
}

/// Longest pause in applied states that an old hello inside the handshake window may cause.
const WINDOW_GAP_BOUND: Duration = Duration::from_millis(200);
/// Long enough to see the sender's 3 s silence rule, which is what a lost handshake would cost.
const WINDOW_WATCH: Duration = Duration::from_millis(3500);

impl Rig {
    /// Waits for the armed replay to follow a hello, watches the states after it, and returns the longest pause.
    fn gap_after_replay(&self) -> Duration {
        let sent = wait_for(5 * SECOND, "the replay behind a hello", || {
            self.proxy.sent_behind()
        });
        thread::sleep(WINDOW_WATCH);
        let end = Instant::now();
        let mut marks = vec![sent];
        marks.extend(
            self.rx
                .out
                .matching(STATE_LINE)
                .into_iter()
                .map(|(at, _)| at)
                .filter(|at| *at > sent),
        );
        marks.push(end);
        marks.windows(2).map(|w| w[1] - w[0]).max().unwrap()
    }

    fn acks_for(&self, hello: &[u8]) -> usize {
        self.sessions().iter().filter(|s| s.hello == hello).count()
    }
}

#[test]
#[ignore = "needs the release binaries, scripts/check.sh runs it"]
fn old_hello_inside_the_handshake_window_costs_no_input() {
    let mut r = Rig::new("replay-window");
    let first = r.feedbacks(1);
    r.tx.kill();
    r.tx = sender(&r.scratch.psk("psk", &PSK), r.proxy.addr());
    let second = wait_for(5 * SECOND, "the second session's states", || {
        r.sessions()
            .pop()
            .filter(|s| s.id != first.id && !s.states.is_empty())
    });
    // The restarted receiver forgets both hellos, so each opens a session again.
    r.restart_receiver();

    // With no session open, the first hello lands between the silence rule's hello and its first state.
    r.proxy.behind_next_hello(&first.hello);
    let idle = r.gap_after_replay();
    assert_eq!(r.acks_for(&first.hello), 2, "the replay got a session");
    let replaced = r.rx.err.count(" replaced=");

    // With a live session, the second hello lands right behind a restarted sender's first hello.
    r.proxy.behind_next_hello(&second.hello);
    r.tx.kill();
    r.tx = sender(&r.scratch.psk("psk", &PSK), r.proxy.addr());
    let live = r.gap_after_replay();
    assert_eq!(r.acks_for(&second.hello), 2, "the replay got a session");
    eprintln!("replay window: longest gap {idle:?} with no session, {live:?} with a live one");

    assert!(idle <= WINDOW_GAP_BOUND, "states stopped for {idle:?}");
    assert!(live <= WINDOW_GAP_BOUND, "states stopped for {live:?}");
    assert_eq!(replaced, 0, "the replay replaced the session it raced");
    assert_eq!(
        r.rx.err.count(" replaced="),
        1,
        "only the restarted sender's session replaced the live one"
    );
    assert_eq!(r.tx.err.count(" session id="), 1);
    assert_eq!(r.tx.err.count(" handshake reason=silence "), 0);
}

#[test]
#[ignore = "needs the release binaries, scripts/check.sh runs it"]
fn second_ack_for_a_heard_hello_keeps_the_sender_off_a_dead_session() {
    let mut r = Rig::new("ack-flip");
    let old = r.feedbacks(1);
    r.restart_receiver();
    // The restarted receiver has forgotten the live hello, so it acks it again with a new session.
    r.proxy.to_receiver(&old.hello);
    let new = wait_for(SECOND, "a second ack for the live hello", || {
        r.sessions()
            .into_iter()
            .find(|s| s.hello == old.hello && s.id != old.id)
    });
    let start = Instant::now();
    while start.elapsed() < 8 * SECOND {
        r.proxy.to_sender(&new.ack);
        r.proxy.to_sender(&old.ack);
        thread::sleep(Duration::from_millis(500));
    }
    let late =
        r.rx.out
            .matching(STATE_LINE)
            .into_iter()
            .filter(|(at, _)| *at > start + 5 * SECOND)
            .count();
    eprintln!("ack flip: {late} states applied in the last 3 s");
    assert!(
        late >= 50,
        "the sender stayed on a session the receiver no longer has"
    );
}

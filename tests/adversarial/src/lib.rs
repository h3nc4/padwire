//! The real `padwire-receiver` and `padwire-sender` as child processes, joined on loopback by a proxy that records
//! every datagram, so a test can replay, forge and flood them and read what each end did from its output.

#![cfg(target_os = "linux")]

use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::net::{SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use padwire_proto::{
    self as proto, Feedback, Hello, HelloAck, MsgType, Psk, SessionKey, State, Switch,
};

/// How often a wait polls what it waits on.
const POLL: Duration = Duration::from_millis(5);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A binary built by `cargo build --release`, from `PADWIRE_BIN_DIR` or the workspace's `target/release`.
pub fn bin(name: &str) -> PathBuf {
    let dir = std::env::var_os("PADWIRE_BIN_DIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/release"),
        PathBuf::from,
    );
    let path = dir.join(name);
    assert!(
        path.is_file(),
        "{} is missing, build it with cargo build --release -p padwire-sender -p padwire-receiver --features padwire-receiver/null",
        path.display()
    );
    path
}

/// Polls `f` until it returns `Some`, and panics with `what` after `timeout`.
pub fn wait_for<T>(timeout: Duration, what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + timeout;
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(
            Instant::now() < end,
            "timed out after {timeout:?} waiting for {what}"
        );
        thread::sleep(POLL);
    }
}

/// A directory of its own under the temporary directory, removed on drop.
pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("padwire-adv-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("a scratch directory");
        Self(dir)
    }

    /// Writes `psk` as the 64 hex characters both ends read.
    pub fn psk(&self, name: &str, psk: &Psk) -> PathBuf {
        let path = self.0.join(name);
        let hex: String = psk.as_bytes().iter().map(|b| format!("{b:02x}")).collect();
        fs::write(&path, format!("{hex}\n")).expect("a key file");
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// One field of a thread's schedstat: 0 is its time on a CPU, 1 its time runnable but waiting for one.
fn schedstat(path: impl AsRef<Path>, field: usize) -> Duration {
    let ns = fs::read_to_string(path)
        .ok()
        .and_then(|t| t.split_whitespace().nth(field)?.parse::<u64>().ok())
        .unwrap_or(0);
    Duration::from_nanos(ns)
}

fn run_delay(path: &str) -> Duration {
    schedstat(path, 1)
}

/// Time this cgroup's tasks waited for memory, such as for a swap-in or reclaim, from `memory.pressure`.
/// It counts as zero where the file doesn't exist, as without cgroup v2.
fn memory_stall() -> Duration {
    let us = fs::read_to_string("/sys/fs/cgroup/memory.pressure")
        .ok()
        .and_then(|t| {
            t.lines()
                .next()?
                .rsplit_once("total=")?
                .1
                .trim()
                .parse()
                .ok()
        })
        .unwrap_or(0);
    Duration::from_micros(us)
}

/// Run-queue wait of a child's main thread, which runs its receive loop, and of the harness thread reading its stdout,
/// plus the memory stall of the cgroup holding both.
#[derive(Clone)]
pub struct Queued {
    pid: u32,
    reader: Arc<AtomicU32>,
}

impl Queued {
    /// The wait so far. The kernel adds each wait only once the thread gets the CPU back.
    pub fn total(&self) -> Duration {
        let child = run_delay(&format!("/proc/{0}/task/{0}/schedstat", self.pid));
        let reader = match self.reader.load(Ordering::Relaxed) {
            0 => Duration::ZERO,
            tid => run_delay(&format!("/proc/self/task/{tid}/schedstat")),
        };
        child + reader + memory_stall()
    }
}

/// The calling thread's id, from the `/proc/thread-self` link to `<pid>/task/<tid>`.
fn thread_id() -> u32 {
    fs::read_link("/proc/thread-self")
        .ok()
        .and_then(|p| p.file_name()?.to_str()?.parse().ok())
        .unwrap_or(0)
}

/// The lines a child writes to one stream, each with the time the harness read it and the [`Queued`] wait then.
#[derive(Clone, Default)]
pub struct Lines(Arc<Mutex<Vec<(Instant, String, Duration)>>>);

impl Lines {
    fn follow(stream: impl Read + Send + 'static, queued: Option<Queued>) -> Self {
        let lines = Self::default();
        let sink = Arc::clone(&lines.0);
        thread::spawn(move || {
            if let Some(q) = &queued {
                q.reader.store(thread_id(), Ordering::Relaxed);
            }
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { break };
                let at = Instant::now();
                let waited = queued.as_ref().map_or(Duration::ZERO, Queued::total);
                lock(&sink).push((at, line, waited));
            }
        });
        lines
    }

    pub fn all(&self) -> Vec<(Instant, String)> {
        lock(&self.0)
            .iter()
            .map(|(at, l, _)| (*at, l.clone()))
            .collect()
    }

    pub fn matching(&self, pat: &str) -> Vec<(Instant, String)> {
        lock(&self.0)
            .iter()
            .filter(|(_, l, _)| l.contains(pat))
            .map(|(at, l, _)| (*at, l.clone()))
            .collect()
    }

    /// The lines that contain `pat`, each as when it was read and the [`Queued`] wait then.
    pub fn queued(&self, pat: &str) -> Vec<(Instant, Duration)> {
        lock(&self.0)
            .iter()
            .filter(|(_, l, _)| l.contains(pat))
            .map(|(at, _, q)| (*at, *q))
            .collect()
    }

    pub fn count(&self, pat: &str) -> usize {
        lock(&self.0)
            .iter()
            .filter(|(_, l, _)| l.contains(pat))
            .count()
    }

    /// Waits until `n` lines contain `pat`, and returns them.
    pub fn wait(&self, pat: &str, n: usize, timeout: Duration) -> Vec<(Instant, String)> {
        let end = Instant::now() + timeout;
        loop {
            let found = self.matching(pat);
            if found.len() >= n {
                return found;
            }
            if Instant::now() >= end {
                let text: Vec<String> = self.all().into_iter().map(|(_, l)| l).collect();
                panic!(
                    "timed out waiting for {n} lines with {pat:?}:\n{}",
                    text.join("\n")
                );
            }
            thread::sleep(POLL);
        }
    }
}

/// A child process with both output streams followed, killed on drop.
pub struct Process {
    child: Child,
    pub out: Lines,
    pub err: Lines,
    pub started: Instant,
    queued: Queued,
}

impl Process {
    fn spawn(cmd: &mut Command) -> Self {
        let started = Instant::now();
        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the binary starts");
        let queued = Queued {
            pid: child.id(),
            reader: Arc::default(),
        };
        let out = Lines::follow(child.stdout.take().expect("stdout"), Some(queued.clone()));
        let err = Lines::follow(child.stderr.take().expect("stderr"), None);
        Self {
            child,
            out,
            err,
            started,
            queued,
        }
    }

    /// The run-queue wait that [`Lines`] records for each line of `out`.
    pub fn queued(&self) -> Queued {
        self.queued.clone()
    }

    /// CPU time of every thread, from the scheduler's nanosecond count in `/proc`.
    pub fn cpu(&self) -> Duration {
        let tasks = format!("/proc/{}/task", self.child.id());
        fs::read_dir(&tasks)
            .expect("the process is alive")
            .map(|task| schedstat(task.expect("a task").path().join("schedstat"), 0))
            .sum()
    }

    /// Kills the process with SIGKILL and reaps it, as a crash would end it.
    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Datagrams the kernel dropped at the UDP sockets bound to `port` because their buffer was full, from `/proc/net/udp`.
pub fn socket_drops(port: u16) -> u64 {
    socket_stats(port).1
}

/// Bytes waiting in the receive queues of the UDP sockets bound to `port`, from `/proc/net/udp`.
pub fn socket_queue(port: u16) -> u64 {
    socket_stats(port).0
}

/// Bytes waiting in the receive queues of the UDP sockets bound to `port`, and the datagrams those sockets dropped.
fn socket_stats(port: u16) -> (u64, u64) {
    let local = format!(":{port:04X}");
    fs::read_to_string("/proc/net/udp")
        .unwrap_or_default()
        .lines()
        .skip(1)
        .filter_map(|l| {
            let fields: Vec<&str> = l.split_whitespace().collect();
            fields.get(1)?.ends_with(&local).then_some(())?;
            let rx = fields.get(4)?.split_once(':')?.1;
            Some((
                u64::from_str_radix(rx, 16).ok()?,
                fields.last()?.parse::<u64>().ok()?,
            ))
        })
        .fold((0, 0), |(q, d), (lq, ld)| (q + lq, d + ld))
}

/// A bare receive loop on loopback that reads the clock once per datagram, as the receiver does. Its CPU time per
/// datagram is the yardstick for the receiver's on the same host.
pub struct Sink {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: JoinHandle<(u64, Duration)>,
}

impl Sink {
    pub fn new() -> Self {
        let socket = UdpSocket::bind("127.0.0.1:0").expect("a socket");
        socket
            .set_read_timeout(Some(Duration::from_millis(50)))
            .expect("a timeout");
        let addr = socket.local_addr().expect("an address");
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            let mut buf = [0u8; proto::State::LEN + 1];
            let mut n = 0u64;
            let start = schedstat("/proc/thread-self/schedstat", 0);
            while !done.load(Ordering::Relaxed) {
                if socket.recv_from(&mut buf).is_ok() {
                    // The receiver reads the clock once per datagram, which costs a system call without a TSC.
                    std::hint::black_box(Instant::now());
                    n += 1;
                }
            }
            (n, schedstat("/proc/thread-self/schedstat", 0) - start)
        });
        Self { addr, stop, thread }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Waits for its socket to empty, then returns how many datagrams it read and its CPU time.
    pub fn finish(self) -> (u64, Duration) {
        wait_for(Duration::from_secs(5), "an empty sink socket", || {
            (socket_queue(self.addr.port()) == 0).then_some(())
        });
        self.stop.store(true, Ordering::Relaxed);
        self.thread.join().expect("the sink thread")
    }
}

impl Default for Sink {
    fn default() -> Self {
        Self::new()
    }
}

/// A port on loopback that was free a moment ago.
pub fn free_port() -> u16 {
    let s = UdpSocket::bind("127.0.0.1:0").expect("a socket");
    s.local_addr().expect("an address").port()
}

/// Starts the receiver with the null backend on `127.0.0.1:port`, and waits for it to listen.
pub fn receiver(psk: &Path, port: u16, allow: &str) -> Process {
    let p = Process::spawn(
        Command::new(bin("padwire-receiver"))
            .arg("--listen")
            .arg(format!("127.0.0.1:{port}"))
            .args(["--allow", allow])
            .arg("--psk-file")
            .arg(psk),
    );
    p.err.wait(" listen ", 1, Duration::from_secs(5));
    p
}

/// Starts the sender with no pad, so it sends neutral states at the idle rate.
pub fn sender(psk: &Path, to: SocketAddr) -> Process {
    Process::spawn(
        Command::new(bin("padwire-sender"))
            .args(["--sys", "/nonexistent", "--dev", "/nonexistent"])
            .arg("--receiver")
            .arg(to.to_string())
            .arg("--psk")
            .arg(psk),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    /// Sender to receiver.
    Up,
    /// Receiver to sender.
    Down,
}

#[derive(Clone, Debug)]
pub struct Datagram {
    pub dir: Dir,
    /// When the proxy passed it on.
    pub at: Instant,
    pub bytes: Vec<u8>,
    /// Whether the receiver's socket dropped a datagram while the proxy passed this one on, so the receiver may never have read it.
    pub overflow: bool,
    /// Bytes already waiting in the receiver's socket as the proxy passed this one on, which the receiver reads first.
    pub backlog: u64,
    /// The [`Queued`] wait given to [`Proxy::count_queued`], read as the proxy passed this one on.
    pub queued: Option<Duration>,
}

impl Datagram {
    pub fn kind(&self) -> Option<MsgType> {
        proto::peek(&self.bytes).ok().map(|h| h.kind)
    }
}

/// A datagram sent to the receiver right behind the sender's next hello, and when that happened.
#[derive(Default)]
struct Behind {
    bytes: Option<Vec<u8>>,
    sent: Option<Instant>,
}

/// Relays between one sender and the receiver and records every datagram both ways.
pub struct Proxy {
    up: Arc<UdpSocket>,
    down: Arc<UdpSocket>,
    receiver: SocketAddr,
    sender: Arc<Mutex<Option<SocketAddr>>>,
    log: Arc<Mutex<Vec<Datagram>>>,
    hold: Arc<AtomicBool>,
    behind: Arc<Mutex<Behind>>,
    queued: Arc<Mutex<Option<Queued>>>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl Proxy {
    pub fn new(receiver: SocketAddr) -> Self {
        let up = Arc::new(UdpSocket::bind("127.0.0.1:0").expect("a socket"));
        let down = Arc::new(UdpSocket::bind("127.0.0.1:0").expect("a socket"));
        for s in [&up, &down] {
            s.set_read_timeout(Some(Duration::from_millis(50)))
                .expect("a timeout");
        }
        let mut p = Self {
            up,
            down,
            receiver,
            sender: Arc::default(),
            log: Arc::default(),
            hold: Arc::default(),
            behind: Arc::default(),
            queued: Arc::default(),
            stop: Arc::default(),
            threads: Vec::new(),
        };
        p.threads.push(p.relay(Dir::Up));
        p.threads.push(p.relay(Dir::Down));
        p
    }

    fn relay(&self, dir: Dir) -> JoinHandle<()> {
        let (from, to) = match dir {
            Dir::Up => (Arc::clone(&self.up), Arc::clone(&self.down)),
            Dir::Down => (Arc::clone(&self.down), Arc::clone(&self.up)),
        };
        let receiver = self.receiver;
        let sender = Arc::clone(&self.sender);
        let log = Arc::clone(&self.log);
        let hold = Arc::clone(&self.hold);
        let behind = Arc::clone(&self.behind);
        let queued = Arc::clone(&self.queued);
        let stop = Arc::clone(&self.stop);
        thread::spawn(move || {
            let mut buf = [0u8; 2048];
            while !stop.load(Ordering::Relaxed) {
                let Ok((n, src)) = from.recv_from(&mut buf) else {
                    continue;
                };
                let dest = match dir {
                    Dir::Up => {
                        // A restarted sender binds a new port, and replies follow the newest one.
                        *lock(&sender) = Some(src);
                        if hold.load(Ordering::Relaxed) {
                            continue;
                        }
                        receiver
                    }
                    Dir::Down => match *lock(&sender) {
                        Some(s) => s,
                        None => continue,
                    },
                };
                let stats = (dir == Dir::Up).then(|| socket_stats(receiver.port()));
                let waited = lock(&queued)
                    .as_ref()
                    .filter(|_| dir == Dir::Up)
                    .map(Queued::total);
                let at = Instant::now();
                let _ = to.send_to(&buf[..n], dest);
                let overflow = stats.is_some_and(|(_, d)| socket_drops(receiver.port()) > d);
                if dir == Dir::Up && proto::peek(&buf[..n]).is_ok_and(|h| h.kind == MsgType::Hello)
                {
                    let mut b = lock(&behind);
                    if let Some(bytes) = b.bytes.take() {
                        let _ = to.send_to(&bytes, dest);
                        b.sent = Some(Instant::now());
                    }
                }
                lock(&log).push(Datagram {
                    dir,
                    at,
                    bytes: buf[..n].to_vec(),
                    overflow,
                    backlog: stats.map_or(0, |(q, _)| q),
                    queued: waited,
                });
            }
        })
    }

    /// Where the sender sends.
    pub fn addr(&self) -> SocketAddr {
        self.up.local_addr().expect("an address")
    }

    /// The address the receiver sees as the sender's.
    pub fn peer(&self) -> SocketAddr {
        self.down.local_addr().expect("an address")
    }

    pub fn captured(&self) -> Vec<Datagram> {
        lock(&self.log).clone()
    }

    /// Reads `q` as each datagram from the sender passes, into [`Datagram::queued`].
    pub fn count_queued(&self, q: Queued) {
        *lock(&self.queued) = Some(q);
    }

    /// Drops the sender's datagrams while set, as a stalled link would.
    pub fn hold(&self, on: bool) {
        self.hold.store(on, Ordering::Relaxed);
    }

    /// Sends `bytes` to the receiver from the sender's address as the receiver knows it.
    pub fn to_receiver(&self, bytes: &[u8]) {
        self.down
            .send_to(bytes, self.receiver)
            .expect("a send on loopback");
    }

    /// Sends `bytes` to the receiver from the sender's address right after the sender's next hello passes.
    pub fn behind_next_hello(&self, bytes: &[u8]) {
        *lock(&self.behind) = Behind {
            bytes: Some(bytes.to_vec()),
            sent: None,
        };
    }

    /// When the datagram from [`Proxy::behind_next_hello`] went out.
    pub fn sent_behind(&self) -> Option<Instant> {
        lock(&self.behind).sent
    }

    /// Sends `bytes` to the sender from the address it sends to.
    pub fn to_sender(&self, bytes: &[u8]) {
        let to = lock(&self.sender).expect("the sender has sent something");
        self.up.send_to(bytes, to).expect("a send on loopback");
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// A session as the proxy saw it, decoded with the pre-shared key and the key derived from its hello-ack.
pub struct Seen {
    pub id: u16,
    pub key: SessionKey,
    pub hello: Vec<u8>,
    pub ack: Vec<u8>,
    /// Each authentic state with its datagram and when the proxy passed it on.
    pub states: Vec<(Instant, State, Vec<u8>)>,
    pub feedback: Vec<(Instant, Feedback, Vec<u8>)>,
}

/// Every session in `captured` whose hello-ack answered a captured hello, oldest first.
pub fn sessions(captured: &[Datagram], psk: &Psk) -> Vec<Seen> {
    let hellos: Vec<(Hello, &Datagram)> = captured
        .iter()
        .filter(|d| d.dir == Dir::Up)
        .filter_map(|d| Hello::decode(&d.bytes, psk).ok().map(|h| (h, d)))
        .collect();
    let mut seen: Vec<Seen> = Vec::new();
    for d in captured.iter().filter(|d| d.dir == Dir::Down) {
        let Ok(ack) = HelloAck::decode(&d.bytes, psk) else {
            continue;
        };
        if seen.iter().any(|s| s.id == ack.session) {
            continue;
        }
        let Some((_, hello)) = hellos
            .iter()
            .find(|(h, _)| h.client_nonce == ack.client_nonce)
        else {
            continue;
        };
        let key = ack.session_key(psk);
        let states = captured
            .iter()
            .filter(|d| d.dir == Dir::Up)
            .filter_map(|d| {
                State::decode(&d.bytes, &key)
                    .ok()
                    .filter(|s| s.session == ack.session)
                    .map(|s| (d.at, s, d.bytes.clone()))
            })
            .collect();
        let feedback = captured
            .iter()
            .filter(|d| d.dir == Dir::Down)
            .filter_map(|d| {
                Feedback::decode(&d.bytes, &key)
                    .ok()
                    .filter(|f| f.session == ack.session)
                    .map(|f| (d.at, f, d.bytes.clone()))
            })
            .collect();
        seen.push(Seen {
            id: ack.session,
            key,
            hello: hello.bytes.clone(),
            ack: d.bytes.clone(),
            states,
            feedback,
        });
    }
    seen
}

/// The receiver's drop counts from one `dropped` log line, in the order it prints them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Drops {
    pub source: u64,
    pub malformed: u64,
    pub direction: u64,
    pub forged: u64,
    pub session: u64,
    pub stale: u64,
    pub replay: u64,
    pub busy: u64,
}

impl Drops {
    pub fn parse(line: &str) -> Option<Self> {
        let field = |name: &str| -> Option<u64> {
            let at = line.find(&format!(" {name}="))? + name.len() + 2;
            line[at..].split_whitespace().next()?.parse().ok()
        };
        line.contains(" dropped ").then_some(())?;
        Some(Self {
            source: field("source")?,
            malformed: field("malformed")?,
            direction: field("direction")?,
            forged: field("forged")?,
            session: field("session")?,
            stale: field("stale")?,
            replay: field("replay")?,
            busy: field("busy")?,
        })
    }

    pub fn total(&self) -> u64 {
        self.source
            + self.malformed
            + self.direction
            + self.forged
            + self.session
            + self.stale
            + self.replay
            + self.busy
    }

    /// The sum of every `dropped` line in `lines`.
    pub fn sum<'a>(lines: impl IntoIterator<Item = &'a (Instant, String)>) -> Self {
        lines
            .into_iter()
            .filter_map(|(_, l)| Self::parse(l))
            .fold(Self::default(), |a, d| Self {
                source: a.source + d.source,
                malformed: a.malformed + d.malformed,
                direction: a.direction + d.direction,
                forged: a.forged + d.forged,
                session: a.session + d.session,
                stale: a.stale + d.stale,
                replay: a.replay + d.replay,
                busy: a.busy + d.busy,
            })
    }
}

/// A xorshift generator, which repeats a flood from its seed.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn fill(&mut self, buf: &mut [u8]) {
        for chunk in buf.chunks_mut(8) {
            let r = self.next_u64().to_le_bytes();
            chunk.copy_from_slice(&r[..chunk.len()]);
        }
    }
}

/// Writes one forged datagram into `buf` and returns its length: a well-formed header with a bad tag, or a random size.
pub fn forge(rng: &mut Rng, session: u16, buf: &mut [u8; 256]) -> usize {
    rng.fill(buf);
    let pick = rng.next_u64() % 10;
    let (kind, len, session) = match pick {
        // Hellos, and states and switches for the live session, each cost the receiver a tag check.
        0..=2 => (MsgType::Hello, Hello::LEN, 0),
        3..=4 => (MsgType::State, State::LEN, session),
        5 => (MsgType::Switch, Switch::LEN, session),
        6 => (MsgType::State, State::LEN, rng.next_u64() as u16),
        7 => (MsgType::HelloAck, HelloAck::LEN, session),
        8 => (MsgType::Feedback, Feedback::LEN, session),
        _ => {
            let kinds = [
                MsgType::Hello,
                MsgType::State,
                MsgType::Switch,
                MsgType::HelloAck,
                MsgType::Feedback,
            ];
            let kind = kinds[(rng.next_u64() % kinds.len() as u64) as usize];
            (kind, (rng.next_u64() % 200) as usize, session)
        }
    };
    let header = [b'P', b'W', proto::VERSION, kind as u8];
    let n = header.len().min(len);
    buf[..n].copy_from_slice(&header[..n]);
    if len >= proto::HEADER_LEN {
        buf[4..6].copy_from_slice(&session.to_le_bytes());
        buf[6..8].fill(0);
    }
    len
}

/// The `p`th percentile of `v`, which it sorts.
pub fn percentile(v: &mut [Duration], p: f64) -> Duration {
    if v.is_empty() {
        return Duration::ZERO;
    }
    v.sort_unstable();
    let i = ((v.len() - 1) as f64 * p).round() as usize;
    v[i]
}

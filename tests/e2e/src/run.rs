//! Starts the processes for each run, feeds their output into a `Timeline` and prints the verdict.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitCode, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::Duration;
use std::{fs, thread};

use padwire_e2e::{
    CHORD_HOLD_MS, DIRECT, FINAL, Fake, Held, ORDERED, Pad, Preset, RUMBLE_HOLD_MS, STEP_MS,
    Timeline, fakepad_line, find_preset, latency_samples, latency_script, ms, receiver_line,
    run_script, socket_drops, stale_drops, stats,
};
use padwire_fakepad::monotonic_us;

const USAGE: &str = "usage: padwire-e2e --bins DIR --rig NETEM_SH [--presses N] [direct|lan|wifi|wifi-bad|spikes|outage|latency]...";
const PSK: &str = "4242424242424242424242424242424242424242424242424242424242424242";
const ALL: [&str; 7] = [
    "direct", "lan", "wifi", "wifi-bad", "spikes", "outage", "latency",
];
const LATENCY_HALF_MS: u64 = 25;
/// How long fakepad waits after the last release, so the last press's rumble arrives before the receiver stops.
const LATENCY_HOLD_MS: u64 = 500;
const RECEIVER_PORT: u16 = 47400;
/// Room for about 14 s of the receiver's state lines, so a suite thread the host stalls never blocks the receiver on a full pipe.
const RX_PIPE_BYTES: libc::c_int = 1 << 20;

struct Env {
    bins: PathBuf,
    rig: PathBuf,
    presses: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Src {
    Fake,
    Rx,
    Rig,
}

struct Ev {
    t: u64,
    src: Src,
    line: String,
}

fn reader(src: Src, input: impl Read + Send + 'static, tx: Sender<Ev>) -> JoinHandle<()> {
    thread::spawn(move || {
        for line in BufReader::new(input).lines() {
            let Ok(line) = line else { break };
            let t = monotonic_us();
            if tx.send(Ev { t, src, line }).is_err() {
                break;
            }
        }
    })
}

fn sh(cmd: &str) -> Command {
    let mut c = Command::new("sh");
    c.arg("-c").arg(cmd).process_group(0);
    c
}

/// Sends a signal with the shell's `kill`, since trixie-slim has no kill binary, and returns the time after.
fn signal(sig: &str, pid: &str) -> Result<u64, String> {
    let ok = Command::new("sh")
        .args(["-c", "kill -s \"$1\" -- \"$2\"", "sh", sig, pid])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    let t = monotonic_us();
    ok.then_some(t)
        .ok_or_else(|| format!("kill -{sig} {pid} failed"))
}

fn run_ok(cmd: &mut Command) -> Result<(), String> {
    match cmd.status() {
        Ok(s) if s.success() => Ok(()),
        other => Err(format!("{cmd:?}: {other:?}")),
    }
}

/// The processes of one run, stopped in `Drop` whatever happened.
struct Procs {
    fakepad: Child,
    fake_in: Option<ChildStdin>,
    rig: Option<Child>,
    shells: Vec<Child>,
}

impl Drop for Procs {
    fn drop(&mut self) {
        if let Some(rig) = self.rig.as_mut() {
            // TERM lets the rig kill both namespaces' processes and delete the namespaces.
            let _ = signal("TERM", &rig.id().to_string());
            for _ in 0..100 {
                if !matches!(rig.try_wait(), Ok(None)) {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
            let _ = signal("KILL", &format!("-{}", rig.id()));
            let _ = rig.wait();
        }
        for shell in &mut self.shells {
            let _ = signal("KILL", &format!("-{}", shell.id()));
            let _ = shell.wait();
        }
        let _ = self.fakepad.kill();
        let _ = self.fakepad.wait();
    }
}

struct Session {
    preset: Preset,
    dir: PathBuf,
    events: Receiver<Ev>,
    log: Vec<Ev>,
    tl: Timeline,
    /// Ends once the receiver's output is closed and every line of it is in `events`.
    rx_done: JoinHandle<()>,
    procs: Procs,
}

impl Session {
    fn take(&mut self, ev: Ev) {
        match ev.src {
            Src::Fake => match fakepad_line(&ev.line) {
                Fake::Step { t, id } => self.tl.steps.push((t, id)),
                Fake::Play { t } => self.tl.ff.push((t, true)),
                Fake::Stop { t } => self.tl.ff.push((t, false)),
                _ => {}
            },
            Src::Rx => self.tl.rx.push((ev.t, receiver_line(&ev.line))),
            Src::Rig if ev.line.starts_with("netem:") => {
                self.tl.netem.push((ev.t, ev.line.clone()));
            }
            Src::Rig => {}
        }
        self.log.push(ev);
    }

    /// The time of the first event after `after` that `pred` accepts, from the log or as it arrives.
    fn wait(
        &mut self,
        what: &str,
        after: u64,
        timeout_ms: u64,
        pred: impl Fn(&Ev) -> bool,
    ) -> Result<u64, String> {
        let time = |e: &Ev| match (e.src, fakepad_line(&e.line)) {
            (Src::Fake, Fake::Step { t, .. } | Fake::Play { t } | Fake::Stop { t }) => t,
            _ => e.t,
        };
        if let Some(e) = self.log.iter().find(|e| time(e) > after && pred(e)) {
            return Ok(time(e));
        }
        let deadline = monotonic_us() + timeout_ms * 1000;
        loop {
            let left = deadline.saturating_sub(monotonic_us());
            match self.events.recv_timeout(Duration::from_micros(left)) {
                Ok(e) => {
                    let (t, hit) = (time(&e), pred(&e));
                    self.take(e);
                    if hit && t > after {
                        return Ok(t);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(format!("no {what} within {timeout_ms} ms"));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(format!("no {what}, every output closed"));
                }
            }
        }
    }

    fn drain_until(&mut self, t: u64) {
        let _ = self.wait(
            "",
            u64::MAX,
            t.saturating_sub(monotonic_us()) / 1000,
            |_| false,
        );
    }

    fn pid(&self, name: &str) -> Result<String, String> {
        let path = self.dir.join(name);
        fs::read_to_string(&path)
            .map(|s| s.trim().to_owned())
            .map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Lets the sender's shell exit and checks how the run ended.
    fn finish(&mut self) -> Result<(), String> {
        fs::write(self.dir.join("tx-done"), "").map_err(|e| e.to_string())?;
        if self.procs.rig.is_none() {
            let _ = signal("TERM", &self.pid("rx.pid")?);
        }
        let deadline = monotonic_us() + 10_000_000;
        let mut statuses = Vec::new();
        let children = self
            .procs
            .rig
            .iter_mut()
            .chain(self.procs.shells.iter_mut());
        for child in children {
            loop {
                if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
                    statuses.push(s);
                    break;
                }
                if monotonic_us() > deadline {
                    return Err("the run did not end within 10 s".into());
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
        if self.procs.rig.is_some() && !statuses[0].success() {
            return Err(format!("the rig exited with {}", statuses[0]));
        }
        Ok(())
    }

    /// Takes every receiver line still queued, once the receiver has exited.
    fn drain_rx(&mut self) {
        let deadline = monotonic_us() + 5_000_000;
        while !self.rx_done.is_finished() && monotonic_us() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        while let Ok(e) = self.events.try_recv() {
            self.take(e);
        }
    }

    fn tail(&self) -> String {
        let mut out = String::new();
        for name in ["rx.err", "tx.err"] {
            let text = fs::read_to_string(self.dir.join(name)).unwrap_or_default();
            let lines: Vec<&str> = text.lines().collect();
            out += &format!("--- {name}\n");
            for l in &lines[lines.len().saturating_sub(20)..] {
                out += &format!("{l}\n");
            }
        }
        for e in self.log.iter().filter(|e| e.src == Src::Rig) {
            out += &format!("rig: {}\n", e.line);
        }
        out
    }
}

fn mknod_copy(dev: &str, into: &Path) -> Result<(), String> {
    let name = Path::new(dev)
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("bad node {dev}"))?;
    let number = fs::read_to_string(format!("/sys/class/input/{name}/dev"))
        .map_err(|e| format!("{name}: {e}"))?;
    let (major, minor) = number
        .trim()
        .split_once(':')
        .ok_or_else(|| format!("{name}: bad device number {number}"))?;
    run_ok(
        Command::new("mknod")
            .arg(into.join(name))
            .args(["c", major, minor]),
    )
}

/// Starts fakepad, then the receiver and sender, and lets the script run once the receiver has plugged a pad.
fn start(
    env: &Env,
    preset: Preset,
    label: &str,
    script: &str,
    hold_ms: u64,
) -> Result<Session, String> {
    let dir = std::env::temp_dir().join(format!("padwire-e2e-{}-{label}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let dev = dir.join("dev/input");
    fs::create_dir_all(&dev).map_err(|e| e.to_string())?;
    fs::write(dir.join("psk"), PSK).map_err(|e| e.to_string())?;
    fs::write(dir.join("script.pad"), script).map_err(|e| e.to_string())?;
    run_ok(Command::new("mkfifo").arg(dir.join("rx.out")))?;

    let (tx, events) = mpsc::channel();
    let mut fakepad = Command::new(env.bins.join("padwire-fakepad"))
        .args(["--wait", "--mknod", "--hold", &hold_ms.to_string()])
        .arg(dir.join("script.pad"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("padwire-fakepad: {e}"))?;
    let fake_in = fakepad.stdin.take();
    reader(Src::Fake, fakepad.stdout.take().expect("piped"), tx.clone());
    let fifo = dir.join("rx.out");
    let rx_tx = tx.clone();
    let rx_done = thread::spawn(move || {
        if let Ok(f) = fs::File::open(fifo) {
            // SAFETY: `f` owns the descriptor for the whole call.
            unsafe { libc::fcntl(f.as_raw_fd(), libc::F_SETPIPE_SZ, RX_PIPE_BYTES) };
            let _ = reader(Src::Rx, f, rx_tx).join();
        }
    });

    let q = |p: &Path| format!("'{}'", p.display());
    let rx_cmd = format!(
        "echo $$ >{pid}; exec {bin} --listen \"$NETEM_RECEIVER_ADDR:{RECEIVER_PORT}\" --allow \"$NETEM_SENDER_ADDR\" --psk-file {psk} --latency-probe >{out} 2>{err}",
        pid = q(&dir.join("rx.pid")),
        bin = q(&env.bins.join("padwire-receiver")),
        psk = q(&dir.join("psk")),
        out = q(&dir.join("rx.out")),
        err = q(&dir.join("rx.err")),
    );
    let tx_cmd = format!(
        "{bin} --receiver \"$NETEM_RECEIVER_ADDR\" --psk {psk} --dev {dev} 2>{err} & echo $! >{pid}; while [ ! -e {done} ]; do sleep 0.05; done",
        bin = q(&env.bins.join("padwire-sender")),
        psk = q(&dir.join("psk")),
        dev = q(&dev),
        err = q(&dir.join("tx.err")),
        pid = q(&dir.join("tx.pid")),
        done = q(&dir.join("tx-done")),
    );

    let mut s = Session {
        preset,
        dir,
        events,
        log: Vec::new(),
        tl: Timeline::default(),
        rx_done,
        procs: Procs {
            fakepad,
            fake_in,
            rig: None,
            shells: Vec::new(),
        },
    };
    s.wait("fakepad ready", 0, 5000, |e| e.line.starts_with("ready "))?;
    let ready = s.log.iter().find_map(|e| match fakepad_line(&e.line) {
        Fake::Ready {
            pad,
            touchpad,
            motion,
        } => Some([pad, touchpad, motion]),
        _ => None,
    });
    for node in ready.into_iter().flatten() {
        mknod_copy(&node, &dev)?;
    }

    if preset == DIRECT {
        for cmd in [&rx_cmd, &tx_cmd] {
            let child = sh(cmd)
                .env("NETEM_SENDER_ADDR", "127.0.0.1")
                .env("NETEM_RECEIVER_ADDR", "127.0.0.1")
                .spawn()
                .map_err(|e| e.to_string())?;
            s.procs.shells.push(child);
        }
    } else {
        let mut rig = Command::new("sh")
            .arg(&env.rig)
            .args([preset.name, &tx_cmd, &rx_cmd])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .map_err(|e| format!("{}: {e}", env.rig.display()))?;
        reader(Src::Rig, rig.stderr.take().expect("piped"), tx);
        s.procs.rig = Some(rig);
    }
    s.wait("plugged pad", 0, 10_000, |e| {
        e.src == Src::Rx && matches!(receiver_line(&e.line), Pad::Plug { .. })
    })?;
    let go = s.procs.fake_in.as_mut().map(|i| i.write_all(b"go\n"));
    go.transpose().map_err(|e| format!("fakepad stdin: {e}"))?;
    Ok(s)
}

fn is_step(e: &Ev, id: &str) -> bool {
    e.src == Src::Fake && matches!(fakepad_line(&e.line), Fake::Step { id: i, .. } if i == id)
}

fn is_ff(e: &Ev, play: bool) -> bool {
    e.src == Src::Fake
        && matches!(
            (fakepad_line(&e.line), play),
            (Fake::Play { .. }, true) | (Fake::Stop { .. }, false)
        )
}

/// The ordered states, the rumble frozen by `SIGSTOP` on the receiver, then the sender stopped on a held state.
fn drive(s: &mut Session) -> Result<(), String> {
    let script_ms = u64::from(ORDERED) * STEP_MS;
    let on = s.wait("touchpad press", 0, script_ms + 10_000, |e| {
        is_step(e, "rumble-on")
    })?;
    let play = s.wait("rumble on fakepad", on, 2000, |e| is_ff(e, true))?;
    let mut freeze = play + 300_000;
    if s.preset.stalls {
        // Freezing right after a stall keeps the next one out of the time to live being measured.
        let end = s.wait("stall end", play, 2500, |e| e.line.ends_with("stall end"))?;
        freeze = end + 300_000;
    }
    s.drain_until(freeze);
    let rx_pid = s.pid("rx.pid")?;
    s.tl.sigstop = signal("STOP", &rx_pid)?;
    let stopped = s.wait("rumble stop", s.tl.sigstop, 1500, |e| is_ff(e, false));
    s.tl.sigcont = signal("CONT", &rx_pid)?;
    stopped?;
    let fin = s.wait(
        "final step",
        on,
        RUMBLE_HOLD_MS + CHORD_HOLD_MS + 2000,
        |e| is_step(e, "final"),
    )?;
    let applied = s.wait("final state", fin, 2000, |e| {
        e.src == Src::Rx && matches!(receiver_line(&e.line), Pad::Code { k: FINAL, .. })
    })?;
    s.drain_until(applied + 200_000);
    s.tl.kill = signal("TERM", &s.pid("tx.pid")?)?;
    let kill = s.tl.kill;
    s.wait("neutral pad", kill, 2000, |e| {
        e.src == Src::Rx && receiver_line(&e.line) == Pad::Neutral
    })?;
    s.drain_until(monotonic_us() + 100_000);
    s.finish()
}

/// Reads the receiver socket's drops, in the receiver's own network namespace, and the run-queue wait of the sender
/// and fakepad, every half millisecond until `stop` is set.
fn watch(rx: String, tx: String, fakepad: u32, stop: Arc<AtomicBool>) -> JoinHandle<Vec<Held>> {
    thread::spawn(move || {
        let wait = format!("/proc/{tx}/task/{tx}/schedstat");
        let fake = format!("/proc/{fakepad}/task/{fakepad}/schedstat");
        let run_wait = |path: &str| {
            fs::read_to_string(path)
                .ok()
                .and_then(|t| t.split_whitespace().nth(1)?.parse::<u64>().ok())
        };
        let udp = format!("/proc/{rx}/net/udp");
        let mut held = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            let drops = fs::read_to_string(&udp).map(|t| socket_drops(&t, RECEIVER_PORT));
            if let (Some(tx), Some(fake), Ok(drops)) = (run_wait(&wait), run_wait(&fake), drops) {
                held.push(Held {
                    t: monotonic_us(),
                    drops,
                    sender_wait: tx / 1000,
                    fakepad_wait: fake / 1000,
                });
            }
            thread::sleep(Duration::from_micros(500));
        }
        held
    })
}

fn suite(env: &Env, preset: Preset) -> bool {
    println!("\n== e2e {}", preset.name);
    let mut s = match start(env, preset, preset.name, &run_script(), 60_000) {
        Ok(s) => s,
        Err(e) => {
            println!("fail: {e}");
            return false;
        }
    };
    let stop = Arc::new(AtomicBool::new(false));
    let watched = s.pid("rx.pid").and_then(|rx| {
        let tx = s.pid("tx.pid")?;
        Ok(watch(rx, tx, s.procs.fakepad.id(), Arc::clone(&stop)))
    });
    let driven = drive(&mut s);
    stop.store(true, Ordering::Relaxed);
    if let Ok(held) = watched.map(|h| h.join()) {
        s.tl.held = held.unwrap_or_default();
    }
    s.tl.stale = stale_drops(&fs::read_to_string(s.dir.join("rx.err")).unwrap_or_default());
    let v = s.tl.verdict(&preset);
    for n in &v.notes {
        println!("ok: {n}");
    }
    for f in &v.failures {
        println!("fail: {f}");
    }
    if let Err(e) = &driven {
        println!("fail: {e}");
    }
    let passed = driven.is_ok() && v.failures.is_empty();
    if !passed {
        print!("{}", s.tail());
    }
    passed
}

fn latency(env: &Env) -> bool {
    println!("\n== e2e latency, {} presses on the loopback", env.presses);
    let script = latency_script(env.presses, LATENCY_HALF_MS);
    let result = start(env, DIRECT, "latency", &script, LATENCY_HOLD_MS).and_then(|mut s| {
        let budget = u64::from(env.presses) * 2 * LATENCY_HALF_MS + LATENCY_HOLD_MS + 10_000;
        s.wait("end of the presses", 0, budget, |e| {
            e.line.starts_with("done ")
        })?;
        let dropped =
            fs::read_to_string("/proc/net/udp").map_or(0, |t| socket_drops(&t, RECEIVER_PORT));
        s.finish()?;
        s.drain_rx();
        let refused = fs::read_to_string(s.dir.join("rx.err"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains(" dropped "))
            .count();
        Ok((
            latency_samples(&s.tl.steps, &s.tl.rx, &s.tl.ff),
            dropped,
            refused,
        ))
    });
    let (l, dropped, refused) = match result {
        Ok(r) => r,
        Err(e) => {
            println!("fail: {e}");
            return false;
        }
    };
    match stats(&l.samples) {
        Some(st) => println!("ok: touchpad to rumble {st}, p99.9={} ms", ms(st.p999)),
        None => println!("fail: no samples"),
    }
    let lost = dropped > 0 || refused > 0;
    if l.merged > 0 {
        let text = format!(
            "{} presses reached the receiver only inside a neighbour's state",
            l.merged
        );
        if lost {
            println!(
                "fail: {text}, while {dropped} datagrams dropped at its socket and it logged {refused} drop reports"
            );
        } else {
            println!("ok: {text}, with no state lost");
        }
    }
    if l.missing > 0 {
        println!("fail: {} presses without rumble", l.missing);
    }
    l.missing == 0 && !(lost && l.merged > 0) && !l.samples.is_empty()
}

fn parse() -> Result<(Env, Vec<String>), String> {
    let mut bins = None;
    let mut rig = None;
    let mut presses = 1000;
    let mut names = Vec::new();
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--bins" => bins = it.next().map(PathBuf::from),
            "--rig" => rig = it.next().map(PathBuf::from),
            "--presses" => {
                presses = it.next().and_then(|v| v.parse().ok()).ok_or(USAGE)?;
            }
            n if ALL.contains(&n) => names.push(n.to_owned()),
            _ => return Err(USAGE.into()),
        }
    }
    if names.is_empty() {
        names = ALL.iter().map(|n| (*n).to_owned()).collect();
    }
    let env = Env {
        bins: bins.ok_or(USAGE)?,
        rig: rig.ok_or(USAGE)?,
        presses,
    };
    Ok((env, names))
}

pub fn main() -> ExitCode {
    let (env, names) = match parse() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let mut failed = Vec::new();
    for name in &names {
        let passed = match find_preset(name) {
            Some(p) => suite(&env, p),
            None => latency(&env),
        };
        if !passed {
            failed.push(name.as_str());
        }
    }
    if failed.is_empty() {
        println!("\n== e2e passed: {}", names.join(" "));
        ExitCode::SUCCESS
    } else {
        println!("\n== e2e failed: {}", failed.join(" "));
        ExitCode::FAILURE
    }
}

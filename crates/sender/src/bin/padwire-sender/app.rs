use std::fs;
use std::io::{self, Write};
use std::net::{Ipv6Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use padwire_log::Rotating;
use padwire_proto::{PORT, Psk, pad};
use padwire_sender::session::random_nonce;
use padwire_sender::{Log, PadLink, Paths, Sender, Session, sys};
use padwire_time::{Clock, SystemClock};

const USAGE: &str = "usage: padwire-sender [--receiver HOST[:PORT]] [--psk PATH] [--pad auto|x360|ds4] [--log PATH] [--detach] [--stop-file PATH] [--no-grab] [--sys DIR] [--dev DIR] [--version]";
/// The file beside the key that holds the receiver's address, since the service starts without arguments.
const RECEIVER_FILE: &str = "receiver";
/// Outside the app's directory, which the screen's installer leaves root-owned and 0755 until a boot opens it to the Developer Mode shell.
const PSK: &str = "/media/developer/apps/var/lib/com.h3nc4.padwire/psk";
/// The stop file beside the key, where an app outside Developer Mode cannot reach it, unlike the screen's shared `/tmp`.
const STOP_FILE: &str = "stop";
/// The log and its one older copy stay under this size each, since the screen keeps them on flash.
const LOG_CAP: u64 = 256 * 1024;
/// The name the `.ipk` gives this binary in the native service, which ls-hubd starts.
const SERVICE_NAME: &str = "padwire-service";

struct Args {
    receiver: Option<String>,
    psk: PathBuf,
    pad: u8,
    log: Option<PathBuf>,
    detach: bool,
    stop_file: Option<PathBuf>,
    grab: bool,
    paths: Paths,
}

/// Returns `None` for `--version`, which prints the version and runs nothing.
fn parse() -> Result<Option<Args>, String> {
    let mut argv = std::env::args();
    let service = argv
        .next()
        .is_some_and(|a| Path::new(&a).file_name() == Some(SERVICE_NAME.as_ref()));
    let mut args = Args {
        receiver: None,
        psk: PSK.into(),
        pad: pad::RECEIVER_CHOICE,
        log: None,
        detach: false,
        stop_file: None,
        grab: true,
        paths: Paths::default(),
    };
    let mut it = argv;
    while let Some(arg) = it.next() {
        let mut value = || it.next().ok_or_else(|| USAGE.to_owned());
        match arg.as_str() {
            "--receiver" => args.receiver = Some(value()?),
            "--psk" => args.psk = value()?.into(),
            "--pad" => {
                args.pad = match value()?.as_str() {
                    "auto" => pad::RECEIVER_CHOICE,
                    "x360" => pad::XBOX360,
                    "ds4" => pad::DS4,
                    _ => return Err(USAGE.to_owned()),
                }
            }
            "--log" => args.log = Some(value()?.into()),
            "--detach" => args.detach = true,
            "--stop-file" => args.stop_file = Some(value()?.into()),
            "--no-grab" => args.grab = false,
            "--sys" => args.paths.sys = value()?.into(),
            "--dev" => args.paths.dev_input = value()?.into(),
            "--version" => return Ok(None),
            // webOS starts a native app with its launch parameters as one JSON object. The app
            // detaches, since the app manager kills the launched process on a switch to HDMI.
            json if json.starts_with('{') => args.detach |= !service,
            _ => return Err(USAGE.to_owned()),
        }
    }
    if service || args.detach {
        let (psk, log, stop) = (&args.psk, &mut args.log, &mut args.stop_file);
        log.get_or_insert_with(|| psk.with_file_name(own_log()));
        stop.get_or_insert_with(|| psk.with_file_name(STOP_FILE));
    }
    Ok(Some(args))
}

/// A log per uid, since the app and the service run as different uids and neither can append to the other's file.
fn own_log() -> String {
    let uid = fs::metadata("/proc/self").map_or(0, |m| m.uid());
    format!("sender-{uid}.log")
}

#[derive(Debug, PartialEq, Eq)]
struct Target {
    host: String,
    port: u16,
}

/// Parses `HOST[:PORT]`, where the port defaults to 47400 and an IPv6 address followed by a port goes in brackets.
fn target(text: &str) -> Result<Target, String> {
    let bad = || format!("bad receiver address {text:?}, expected HOST[:PORT]");
    let (host, port) = if let Some(rest) = text.strip_prefix('[') {
        let (host, after) = rest.split_once(']').ok_or_else(bad)?;
        host.parse::<Ipv6Addr>().map_err(|_| bad())?;
        match after {
            "" => (host, None),
            _ => (host, Some(after.strip_prefix(':').ok_or_else(bad)?)),
        }
    } else if text.parse::<Ipv6Addr>().is_ok() {
        (text, None)
    } else {
        match text.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (text, None),
        }
    };
    let port = match port {
        None => PORT,
        Some(p) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
            p.parse().ok().filter(|&p| p != 0).ok_or_else(bad)?
        }
        Some(_) => return Err(bad()),
    };
    let name = host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
    if host.is_empty() || !(name || host.parse::<Ipv6Addr>().is_ok()) {
        return Err(bad());
    }
    Ok(Target {
        host: host.to_owned(),
        port,
    })
}

/// The receiver from `--receiver`, or else from the file beside the key, which may end in one newline.
fn receiver(args: &Args) -> Result<Target, String> {
    if let Some(text) = &args.receiver {
        return target(text);
    }
    let path = args.psk.with_file_name(RECEIVER_FILE);
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(format!(
                "no receiver address, write HOST[:PORT] to {} or pass --receiver",
                path.display()
            ));
        }
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    target(text.strip_suffix('\n').unwrap_or(&text)).map_err(|e| format!("{}: {e}", path.display()))
}

fn resolve(to: &Target) -> io::Result<SocketAddr> {
    (to.host.as_str(), to.port)
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no address"))
}

fn socket(to: SocketAddr) -> io::Result<UdpSocket> {
    let any: SocketAddr = if to.is_ipv4() {
        "0.0.0.0:0".parse().expect("a valid address")
    } else {
        "[::]:0".parse().expect("a valid address")
    };
    let socket = UdpSocket::bind(any)?;
    socket.connect(to)?;
    socket.set_nonblocking(true)?;
    Ok(socket)
}

fn log_output(args: &Args) -> io::Result<Box<dyn Write + Send>> {
    let Some(path) = &args.log else {
        return Ok(Box::new(io::stderr()));
    };
    Ok(Box::new(Rotating::open(path, LOG_CAP)?))
}

fn mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Sets `stop` once the stop file appears or changes from `before`, since the shell runs as another uid and cannot signal this one.
fn watch(path: &Path, before: Option<SystemTime>, stop: &AtomicBool, seen: &AtomicBool) {
    while !stop.load(Ordering::Relaxed) {
        let now = mtime(path);
        if now.is_some() && now != before {
            seen.store(true, Ordering::Relaxed);
            stop.store(true, Ordering::Relaxed);
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn setup(args: &Args, out: &mut dyn Write) -> Result<(Psk, SocketAddr, UdpSocket), String> {
    let result = (|| {
        let text = fs::read_to_string(&args.psk)
            .map_err(|e| format!("cannot read {}: {e}", args.psk.display()))?;
        let psk = Psk::from_hex(&text).map_err(|e| format!("{}: {e}", args.psk.display()))?;
        let to = receiver(args)?;
        let addr = resolve(&to).map_err(|e| format!("cannot resolve {}: {e}", to.host))?;
        let socket = socket(addr).map_err(|e| format!("cannot open a socket to {addr}: {e}"))?;
        Ok((psk, addr, socket))
    })();
    // The log gets the reason too, since a launch or a service shows stderr to nobody.
    if let Err(e) = &result
        && args.log.is_some()
    {
        let _ = writeln!(out, "padwire-sender: {e}");
    }
    result
}

pub fn main() -> ExitCode {
    let mut args = match parse() {
        Ok(Some(a)) => a,
        Ok(None) => {
            println!("padwire-sender {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let mut out = match log_output(&args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("padwire-sender: cannot open the log: {e}");
            return ExitCode::FAILURE;
        }
    };
    let (psk, addr, socket) = match setup(&args, &mut out) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("padwire-sender: {e}");
            return ExitCode::FAILURE;
        }
    };
    if args.detach {
        match sys::detach() {
            Ok(Some(pid)) => {
                println!("pid={pid}");
                return ExitCode::SUCCESS;
            }
            Ok(None) => {}
            Err(e) => {
                eprintln!("padwire-sender: cannot detach: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    let clock = SystemClock::new();
    let mut log = match Log::new(out) {
        Ok(log) => log,
        Err(e) => {
            eprintln!("padwire-sender: cannot start the log: {e}");
            return ExitCode::FAILURE;
        }
    };
    log.line(
        clock.now(),
        format_args!(
            "start receiver={addr} psk={} pid={} grab={}",
            args.psk.display(),
            std::process::id(),
            u8::from(args.grab)
        ),
    );
    let link = PadLink::new(std::mem::take(&mut args.paths), clock);
    let caps = link.caps().unwrap_or_default();
    let session = Session::new(clock, psk, args.pad, caps, Box::new(random_nonce));
    let mut sender = Sender::new(clock, session, link, socket, log).with_grab(args.grab);
    let stop = AtomicBool::new(false);
    let seen = AtomicBool::new(false);
    let result = std::thread::scope(|s| {
        if let Some(path) = &args.stop_file {
            // Read before the first hello, since a watcher thread scheduled late would take a stop written since as its baseline.
            let (before, stop, seen) = (mtime(path), &stop, &seen);
            s.spawn(move || watch(path, before, stop, seen));
        }
        let result = sender.run(&stop);
        stop.store(true, Ordering::Relaxed);
        result
    });
    // Dropping the log writes out the queued lines, which the exit line follows.
    drop(sender);
    if seen.load(Ordering::Relaxed)
        && let Ok(mut out) = log_output(&args)
    {
        let _ = writeln!(out, "padwire-sender: stop file seen, exiting");
    }
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("padwire-sender: poll failed: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(text: &str, host: &str, port: u16) {
        let want = Target {
            host: host.to_owned(),
            port,
        };
        assert_eq!(target(text), Ok(want), "{text}");
    }

    #[test]
    fn addresses_take_the_default_port() {
        ok("192.0.2.20", "192.0.2.20", PORT);
        ok("pc.example", "pc.example", PORT);
        ok("fe80::1", "fe80::1", PORT);
        ok("[fe80::1]", "fe80::1", PORT);
    }

    #[test]
    fn addresses_carry_a_port() {
        ok("192.0.2.20:5000", "192.0.2.20", 5000);
        ok("pc-1.example:65535", "pc-1.example", 65535);
        ok("[::1]:1", "::1", 1);
    }

    #[test]
    fn malformed_addresses_are_refused() {
        for text in [
            "", " pc", "pc ", "pc\n", "pc:", ":47400", "pc:0", "pc:65536", "pc:+80", "pc:80:80",
            "pc:http", "pc_1", "[::1", "[::1]80", "[pc]:80", "[]", "fe80::g", "a\nb",
        ] {
            assert!(target(text).is_err(), "{text:?}");
        }
    }

    fn args(dir: &Path, receiver: Option<&str>) -> Args {
        Args {
            receiver: receiver.map(str::to_owned),
            psk: dir.join("psk"),
            pad: pad::RECEIVER_CHOICE,
            log: None,
            detach: false,
            stop_file: None,
            grab: true,
            paths: Paths::default(),
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("padwire-app-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn receiver_file_sits_beside_the_key() {
        let dir = scratch("file");
        fs::write(dir.join("receiver"), "198.51.100.2:5000\n").unwrap();
        let to = receiver(&args(&dir, None)).unwrap();
        assert_eq!((to.host.as_str(), to.port), ("198.51.100.2", 5000));
        fs::write(dir.join("receiver"), "198.51.100.3").unwrap();
        assert_eq!(receiver(&args(&dir, None)).unwrap().host, "198.51.100.3");
    }

    #[test]
    fn flag_overrides_the_file() {
        let dir = scratch("flag");
        fs::write(dir.join("receiver"), "198.51.100.2\n").unwrap();
        let to = receiver(&args(&dir, Some("198.51.100.9"))).unwrap();
        assert_eq!(to.host, "198.51.100.9");
    }

    #[test]
    fn missing_or_malformed_file_names_it() {
        let dir = scratch("missing");
        let file = dir.join("receiver").display().to_string();
        let missing = receiver(&args(&dir, None)).unwrap_err();
        assert!(missing.starts_with("no receiver address"), "{missing}");
        assert!(missing.contains(&file), "{missing}");
        for text in [
            "",
            "\n",
            "198.51.100.2\n\n",
            "198.51.100.2 \n",
            "198.51.100.2\r\n",
        ] {
            fs::write(dir.join("receiver"), text).unwrap();
            let bad = receiver(&args(&dir, None)).unwrap_err();
            assert!(bad.starts_with(&file), "{text:?} {bad}");
        }
    }
}

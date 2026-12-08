//! `padwire-receiver`, which plugs a virtual pad for the sender on the screen and returns its feedback.

use std::fmt;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use padwire_log::Log;
use padwire_proto::{PORT, Psk};
use padwire_receiver::net::{self, Config, Downlink, Event, MAX_COPIES, Receiver, Resend};
use padwire_receiver::{Backend, FeedbackSink, PadKind};
use padwire_time::{Clock, Instant, SystemClock};

const USAGE: &str = "\
usage: padwire-receiver [options]
  --listen ADDR:PORT  address to bind, default 0.0.0.0:47400
  --allow IP          accept datagrams from this address alone
  --psk-file PATH     the pre-shared key as 64 hex characters, default C:\\ProgramData\\padwire\\psk on Windows
  --pad x360|ds4      pad to plug when the sender leaves the choice to the receiver, default x360
  --latency-probe     rumble the pad while its touchpad button is down
  --copies N          send each feedback N times, 1 to 3, default 2
  --resend-ms MS      milliseconds between copies, 0 sends them at once, default 2
  --help              print this and exit
  --version           print the version and exit";

#[cfg(windows)]
const DEFAULT_PSK: Option<&str> = Some(r"C:\ProgramData\padwire\psk");
#[cfg(not(windows))]
const DEFAULT_PSK: Option<&str> = None;

struct Args {
    listen: SocketAddr,
    psk_file: PathBuf,
    config: Config,
    resend: Resend,
}

enum Parsed {
    Run(Args),
    Help,
    Version,
}

fn parse(mut args: impl Iterator<Item = String>) -> Result<Parsed, String> {
    let mut listen = SocketAddr::from(([0, 0, 0, 0], PORT));
    let mut psk_file = DEFAULT_PSK.map(PathBuf::from);
    let mut config = Config::default();
    let mut resend = Resend::default();
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--listen" => {
                let v = value()?;
                listen = v.parse().map_err(|_| format!("bad --listen {v}"))?;
            }
            "--allow" => {
                let v = value()?;
                config.allowed = Some(
                    v.parse::<IpAddr>()
                        .map_err(|_| format!("bad --allow {v}"))?,
                );
            }
            "--psk-file" => psk_file = Some(PathBuf::from(value()?)),
            "--pad" => {
                config.default_pad = match value()?.as_str() {
                    "x360" => PadKind::X360,
                    "ds4" => PadKind::Ds4,
                    other => return Err(format!("unknown pad {other}, expected x360 or ds4")),
                };
            }
            "--latency-probe" => config.latency_probe = true,
            "--copies" => {
                let v = value()?;
                resend.copies = v
                    .parse()
                    .ok()
                    .filter(|n| (1..=MAX_COPIES).contains(n))
                    .ok_or_else(|| format!("bad --copies {v}, expected 1 to {MAX_COPIES}"))?;
            }
            "--resend-ms" => {
                let v = value()?;
                let ms: u64 = v
                    .parse()
                    .ok()
                    .filter(|ms| *ms <= 1000)
                    .ok_or_else(|| format!("bad --resend-ms {v}, expected 0 to 1000"))?;
                resend.after = std::time::Duration::from_millis(ms);
            }
            "--help" | "-h" => return Ok(Parsed::Help),
            "--version" => return Ok(Parsed::Version),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    let psk_file = psk_file.ok_or("--psk-file is required on this platform")?;
    Ok(Parsed::Run(Args {
        listen,
        psk_file,
        config,
        resend,
    }))
}

fn fatal(log: &mut Log, at: Instant, what: fmt::Arguments<'_>) -> ExitCode {
    log.line(at, format_args!("fatal error=\"{what}\""));
    ExitCode::FAILURE
}

#[cfg_attr(not(any(windows, feature = "null")), allow(dead_code))]
fn serve<B: Backend>(
    log: &mut Log,
    args: &Args,
    psk: Psk,
    socket: &UdpSocket,
    clock: SystemClock,
    downlink: Arc<Downlink<SystemClock, Arc<UdpSocket>>>,
    backend: B,
) -> ExitCode {
    let mut rx = Receiver::new(
        psk,
        args.config,
        backend,
        downlink,
        Box::new(net::os_random),
    );
    let probe = if args.config.latency_probe {
        " latency-probe"
    } else {
        ""
    };
    let allow = args
        .config
        .allowed
        .map_or_else(|| "any".to_owned(), |ip| ip.to_string());
    log.line(
        clock.now(),
        format_args!(
            "listen addr={} allow={allow} pad={} copies={} resend_ms={}{probe}",
            args.listen,
            args.config.default_pad.name(),
            args.resend.copies,
            args.resend.after.as_millis()
        ),
    );
    let stop = AtomicBool::new(false);
    match net::run(socket, &mut rx, &stop, &mut |at, e: &Event| {
        log.line(at, format_args!("{e}"));
    }) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fatal(log, clock.now(), format_args!("socket: {e}")),
    }
}

fn main() -> ExitCode {
    let args = match parse(std::env::args().skip(1)) {
        Ok(Parsed::Run(a)) => a,
        Ok(Parsed::Help) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Ok(Parsed::Version) => {
            println!("padwire-receiver {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("{e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let clock = SystemClock::new();
    let mut log = match Log::new(std::io::stderr()) {
        Ok(log) => log,
        Err(e) => {
            eprintln!("t_us={} fatal error=\"log: {e}\"", clock.now().as_micros());
            return ExitCode::FAILURE;
        }
    };
    start(&args, clock, &mut log)
}

fn start(args: &Args, clock: SystemClock, log: &mut Log) -> ExitCode {
    let psk = match std::fs::read_to_string(&args.psk_file) {
        Ok(text) => match Psk::from_hex(&text) {
            Ok(psk) => psk,
            Err(e) => {
                return fatal(
                    log,
                    clock.now(),
                    format_args!("{}: {e}", args.psk_file.display()),
                );
            }
        },
        Err(e) => {
            return fatal(
                log,
                clock.now(),
                format_args!("{}: {e}", args.psk_file.display()),
            );
        }
    };
    if let Err(e) = getrandom::fill(&mut [0u8; 1]) {
        return fatal(log, clock.now(), format_args!("random source: {e}"));
    }
    let socket = match UdpSocket::bind(args.listen) {
        Ok(s) => Arc::new(s),
        Err(e) => return fatal(log, clock.now(), format_args!("bind {}: {e}", args.listen)),
    };
    let downlink = Arc::new(Downlink::new(clock, Arc::clone(&socket)).with_resend(args.resend));
    let sink: FeedbackSink = {
        let d = Arc::clone(&downlink);
        Arc::new(move |fb| d.offer(fb))
    };
    #[cfg(windows)]
    {
        match padwire_receiver::VigemBackend::new(clock, sink) {
            Ok(b) => serve(log, args, psk, &socket, clock, downlink, b),
            Err(e) => fatal(log, clock.now(), format_args!("connect to ViGEmBus: {e}")),
        }
    }
    #[cfg(all(not(windows), feature = "null"))]
    {
        let b = padwire_receiver::NullBackend::new(std::io::stdout(), sink);
        serve(log, args, psk, &socket, clock, downlink, b)
    }
    #[cfg(all(not(windows), not(feature = "null")))]
    {
        let _ = (psk, socket, downlink, sink);
        fatal(
            log,
            clock.now(),
            format_args!("built without a backend, enable the null feature"),
        )
    }
}

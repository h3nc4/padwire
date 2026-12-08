//! The `padwire-fakepad` command line, part of the binary rather than the library.

use padwire_fakepad::{Fakepad, FfKind, Options, monotonic_us, script};
use std::io::BufRead;
use std::process::ExitCode;
use std::time::{Duration, Instant};

const USAGE: &str = "usage: padwire-fakepad [--wait] [--hold MS] [--mknod] SCRIPT";

struct Args {
    wait: bool,
    hold_ms: u64,
    mknod: bool,
    script: String,
}

fn parse_args() -> Result<Args, String> {
    let mut args = std::env::args().skip(1);
    let (mut wait, mut hold_ms, mut mknod, mut script) = (false, 0, false, None);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--wait" => wait = true,
            "--mknod" => mknod = true,
            "--hold" => {
                let value = args.next().ok_or("--hold needs milliseconds")?;
                hold_ms = value
                    .parse()
                    .map_err(|_| format!("--hold `{value}` is not a number"))?;
            }
            "-h" | "--help" => return Err(String::new()),
            s if s.starts_with('-') => return Err(format!("unknown option `{s}`")),
            _ if script.is_some() => return Err("only one script".into()),
            _ => script = Some(arg),
        }
    }
    Ok(Args {
        wait,
        hold_ms,
        mknod,
        script: script.ok_or("missing SCRIPT")?,
    })
}

pub fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(args) => args,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("padwire-fakepad: {e}");
            }
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("padwire-fakepad: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    let text =
        std::fs::read_to_string(&args.script).map_err(|e| format!("{}: {e}", args.script))?;
    let steps = script::parse(&text).map_err(|e| format!("{}: {e}", args.script))?;
    let mut pad = Fakepad::create(&Options {
        mknod: args.mknod,
        ..Options::default()
    })
    .map_err(|e| format!("cannot create the uinput device: {e}"))?;

    let feedback = pad.feedback();
    std::thread::spawn(move || {
        loop {
            if let Some(event) = feedback.next(Duration::from_secs(3600)) {
                println!("{}", ff_line(event.t_us, &event.kind));
            }
        }
    });

    let paths = pad.paths();
    println!(
        "ready pad={} touchpad={} motion={}",
        paths.pad.display(),
        paths.touchpad.display(),
        paths.motion.display()
    );
    if args.wait {
        std::io::stdin().lock().read_line(&mut String::new())?;
    }
    let mut due = Instant::now();
    for step in &steps {
        due += Duration::from_millis(step.wait_ms);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        // Stamped before the write, so a fast round trip never lands before its own step.
        let t = monotonic_us();
        pad.apply(&step.state)?;
        println!("state t={t} id={}", step.id);
    }
    std::thread::sleep(Duration::from_millis(args.hold_ms));
    println!("done t={}", monotonic_us());
    Ok(())
}

fn ff_line(t_us: u64, kind: &FfKind) -> String {
    match *kind {
        FfKind::Upload {
            effect,
            strong,
            weak,
            length_ms,
            delay_ms,
        } => format!(
            "ff-upload t={t_us} effect={effect} strong={strong} weak={weak} length={length_ms} delay={delay_ms}"
        ),
        FfKind::Play { effect, count } => format!("ff-play t={t_us} effect={effect} count={count}"),
        FfKind::Stop { effect } => format!("ff-stop t={t_us} effect={effect}"),
        FfKind::Erase { effect } => format!("ff-erase t={t_us} effect={effect}"),
        FfKind::Gain { value } => format!("ff-gain t={t_us} value={value}"),
    }
}

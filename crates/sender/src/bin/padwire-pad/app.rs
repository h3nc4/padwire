use std::process::ExitCode;
use std::time::Duration;

use padwire_sender::{Change, PadLink, PadState, Paths};
use padwire_time::{Clock, Instant, SystemClock};

const USAGE: &str = "usage: padwire-pad [--sys DIR] [--dev DIR] [--rumble LARGE SMALL] [--light R G B] [--seconds N]";

struct Args {
    paths: Paths,
    rumble: Option<(u8, u8)>,
    light: Option<[u8; 3]>,
    seconds: Option<u64>,
}

fn num(it: &mut impl Iterator<Item = String>) -> Result<u64, String> {
    it.next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| USAGE.to_owned())
}

fn parse() -> Result<Args, String> {
    let mut args = Args {
        paths: Paths::default(),
        rumble: None,
        light: None,
        seconds: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let byte = |v: u64| u8::try_from(v).map_err(|_| format!("{v} is above 255"));
        match arg.as_str() {
            "--sys" => args.paths.sys = it.next().ok_or(USAGE)?.into(),
            "--dev" => args.paths.dev_input = it.next().ok_or(USAGE)?.into(),
            "--rumble" => args.rumble = Some((byte(num(&mut it)?)?, byte(num(&mut it)?)?)),
            "--light" => {
                args.light = Some([
                    byte(num(&mut it)?)?,
                    byte(num(&mut it)?)?,
                    byte(num(&mut it)?)?,
                ])
            }
            "--seconds" => args.seconds = Some(num(&mut it)?),
            _ => return Err(USAGE.to_owned()),
        }
    }
    Ok(args)
}

fn line(s: &PadState) -> String {
    let mut out = format!(
        "buttons={:#05x} sticks={:?} l2={} r2={} hat={}",
        s.buttons, s.sticks, s.l2, s.r2, s.hat
    );
    if let (Some(g), Some(a)) = (s.gyro, s.accel) {
        out += &format!(" gyro={g:?} accel={a:?}");
    }
    if let Some(t) = s.touches {
        for (i, t) in t.iter().enumerate().filter(|(_, t)| t.down) {
            out += &format!(" touch{i}={}@{},{}", t.id, t.x, t.y);
        }
    }
    if let Some(b) = s.battery {
        out += &format!(" battery={}{}", b.level, if b.charging { "+" } else { "" });
    }
    out
}

pub fn main() -> ExitCode {
    let args = match parse() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let clock = SystemClock::default();
    let end = args.seconds.map(|s| Instant::ZERO + Duration::from_secs(s));
    let mut link = PadLink::new(args.paths, &clock);
    let mut last = None;
    while end.is_none_or(|e| clock.now() < e) {
        for change in link.service() {
            match change {
                Change::Connected(caps) => {
                    println!("connected caps={caps:?}");
                    if let Some((large, small)) = args.rumble {
                        let ttl = end.map_or(Duration::from_secs(3600), |e| {
                            e.saturating_duration_since(clock.now())
                        });
                        if let Err(e) =
                            link.feedback(large, small, args.light.unwrap_or([0, 0, 64]), ttl)
                        {
                            eprintln!("feedback failed: {e}");
                        }
                    } else if let Some(rgb) = args.light
                        && let Err(e) = link.feedback(0, 0, rgb, Duration::ZERO)
                    {
                        eprintln!("lightbar failed: {e}");
                    }
                }
                Change::Disconnected => println!("disconnected"),
                Change::Frame => {}
            }
        }
        let state = link.state();
        if last != Some(state) {
            println!("{}", line(&state));
            last = Some(state);
        }
        if let Err(e) = link.wait(Duration::from_millis(250)) {
            eprintln!("poll failed: {e}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

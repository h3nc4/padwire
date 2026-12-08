//! Plugs a virtual pad, plays scripted states and prints the feedback games send.
//! Usage: `play [x360|ds4|both] [seconds per pad]`, defaulting to both pads for 6 seconds each.
#![cfg_attr(not(any(windows, feature = "null")), allow(dead_code, unused_imports))]

use std::process::ExitCode;
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use padwire_time::{Clock, SystemClock};

use padwire_receiver::{
    Backend, Buttons, Feedback, FeedbackSink, Hat, Motion, PadKind, PadState, Stick, Touch,
};

const STEP: Duration = Duration::from_millis(500);
const TICK: Duration = Duration::from_millis(4);

fn script() -> Vec<(&'static str, PadState)> {
    let n = PadState::NEUTRAL;
    vec![
        (
            "cross and right trigger 200",
            PadState {
                buttons: Buttons::CROSS,
                r2: 200,
                ..n
            },
        ),
        (
            "left stick right, right stick up",
            PadState {
                left: Stick { x: 255, y: 128 },
                right: Stick { x: 128, y: 0 },
                ..n
            },
        ),
        (
            "hat right, triangle, L1",
            PadState {
                hat: Hat::RIGHT,
                buttons: Buttons::TRIANGLE | Buttons::L1,
                ..n
            },
        ),
        (
            "touch at the centre, tilted, half battery",
            PadState {
                touch: Some([
                    Touch {
                        id: 1,
                        down: true,
                        x: 960,
                        y: 471,
                    },
                    Touch::default(),
                ]),
                motion: Some(Motion {
                    gyro: [160, 0, 0],
                    accel: [0, 5792, 5792],
                }),
                battery: Some(5),
                ..n
            },
        ),
        ("neutral", n),
    ]
}

fn sink(start: Instant) -> FeedbackSink {
    Arc::new(move |fb: Feedback| {
        let ms = start.elapsed().as_millis();
        match fb.lightbar {
            Some([r, g, b]) => println!(
                "{ms:>6} ms feedback large={} small={} lightbar={r},{g},{b}",
                fb.large, fb.small
            ),
            None => println!("{ms:>6} ms feedback large={} small={}", fb.large, fb.small),
        }
    })
}

fn play(backend: &mut impl Backend, kind: PadKind, hold: Duration) -> Result<(), String> {
    let clock = SystemClock::new();
    let start = clock.now();
    backend
        .plug(kind)
        .map_err(|e| format!("plug {}: {e}", kind.name()))?;
    println!("plugged {}", kind.name());
    let steps = script();
    let mut current = usize::MAX;
    let mut submits = 0u64;
    while clock.now() - start < hold {
        let i = ((clock.now() - start).as_millis() / STEP.as_millis()) as usize % steps.len();
        if i != current {
            current = i;
            println!("state {}", steps[i].0);
        }
        backend
            .submit(&steps[i].1)
            .map_err(|e| format!("submit: {e}"))?;
        backend.tick().map_err(|e| format!("tick: {e}"))?;
        submits += 1;
        sleep(TICK);
    }
    backend
        .submit(&PadState::NEUTRAL)
        .map_err(|e| format!("submit: {e}"))?;
    backend.unplug();
    println!("unplugged {} after {submits} submits", kind.name());
    Ok(())
}

fn args() -> Result<(Vec<PadKind>, Duration), String> {
    let mut args = std::env::args().skip(1);
    let kinds = match args.next().as_deref() {
        None | Some("both") => vec![PadKind::X360, PadKind::Ds4],
        Some("x360") => vec![PadKind::X360],
        Some("ds4") => vec![PadKind::Ds4],
        Some(other) => return Err(format!("unknown pad {other}, expected x360, ds4 or both")),
    };
    let secs = match args.next() {
        None => 6,
        Some(s) => s.parse().map_err(|_| format!("bad seconds {s}"))?,
    };
    Ok((kinds, Duration::from_secs(secs)))
}

fn run(backend: &mut impl Backend, kinds: &[PadKind], hold: Duration) -> ExitCode {
    for &kind in kinds {
        if let Err(e) = play(backend, kind, hold) {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let (kinds, hold) = match args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let start = Instant::now();
    #[cfg(windows)]
    {
        match padwire_receiver::VigemBackend::new(SystemClock::new(), sink(start)) {
            Ok(mut b) => run(&mut b, &kinds, hold),
            Err(e) => {
                eprintln!("connect to ViGEmBus: {e}");
                ExitCode::FAILURE
            }
        }
    }
    #[cfg(all(not(windows), feature = "null"))]
    {
        let mut b = padwire_receiver::NullBackend::new(std::io::stdout(), sink(start));
        run(&mut b, &kinds, hold)
    }
    #[cfg(all(not(windows), not(feature = "null")))]
    {
        let _ = (kinds, hold, start);
        eprintln!("play needs Windows or the null feature");
        ExitCode::FAILURE
    }
}

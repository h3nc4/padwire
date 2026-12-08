//! `padwire-xprobe`: prints what XInput reports for a pad and sets its rumble, for padwire's tests on Windows.

use padwire_xprobe::cli;
use std::process::ExitCode;

fn main() -> ExitCode {
    let command = match cli::parse(std::env::args().skip(1)) {
        Ok(command) => command,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("padwire-xprobe: {e}");
            }
            eprintln!("{}", cli::USAGE);
            return ExitCode::from(2);
        }
    };
    run(command)
}

#[cfg(windows)]
fn run(command: cli::Command) -> ExitCode {
    padwire_xprobe::xinput::run(command)
}

#[cfg(not(windows))]
fn run(_: cli::Command) -> ExitCode {
    eprintln!("padwire-xprobe: XInput exists on Windows only");
    ExitCode::FAILURE
}

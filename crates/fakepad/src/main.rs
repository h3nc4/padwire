//! `padwire-fakepad`: plays a script on a uinput DS4 and prints each step and each force feedback event.

#[cfg(target_os = "linux")]
mod play;

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    play::main()
}

#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("padwire-fakepad: uinput exists on Linux only");
    std::process::ExitCode::FAILURE
}

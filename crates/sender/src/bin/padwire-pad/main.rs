//! Prints the DS4 state as the sender assembles it, and plays rumble or the lightbar on request, for manual tests.

#[cfg(target_os = "linux")]
mod app;

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    app::main()
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("padwire-pad reads evdev, which only Linux has");
}

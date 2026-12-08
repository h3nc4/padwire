//! Sends the DS4's state to the padwire receiver over UDP and plays the rumble and lightbar it returns.

#[cfg(target_os = "linux")]
mod app;

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    app::main()
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("padwire-sender reads evdev, which only Linux has");
}

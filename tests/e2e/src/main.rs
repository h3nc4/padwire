//! `padwire-e2e`: fakepad, the sender and the null receiver as real processes, directly and through the netem rig.

#[cfg(target_os = "linux")]
mod run;

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    run::main()
}

#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("padwire-e2e: uinput and netem exist on Linux only");
    std::process::ExitCode::FAILURE
}

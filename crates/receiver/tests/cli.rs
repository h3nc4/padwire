//! The padwire-receiver binary's informational flags.

use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_padwire-receiver");

#[test]
fn version_prints_the_crate_version() {
    let out = Command::new(BIN).arg("--version").output().unwrap();
    assert!(out.status.success());
    let want = format!("padwire-receiver {}\n", env!("CARGO_PKG_VERSION"));
    assert_eq!(String::from_utf8_lossy(&out.stdout), want);
}

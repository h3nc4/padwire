//! XInput reading and rumble for padwire's tests on Windows, with the parsing and formatting testable on any host.

pub mod cli;
#[cfg(windows)]
pub mod xinput;

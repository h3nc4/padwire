//! The padwire sender, which reads a DualShock 4, sends its state to the receiver and plays its rumble and lightbar.
//! It grabs the pad while a session is live, so the screen's own UI gets the pad back once the receiver is gone.

#![cfg(target_os = "linux")]

pub mod copies;
pub mod discover;
pub mod link;
pub mod map;
pub mod pad;
pub mod rtt;
pub mod run;
pub mod session;
pub mod state;
pub mod sys;

pub use discover::{Ds4, Paths};
pub use link::{Change, PadLink};
pub use pad::Pad;
pub use run::{Device, Log, Sender, Transport};
pub use session::{Event, Session};
pub use state::{Battery, Caps, PadState, Touch};

//! A DualShock 4 on Linux uinput for padwire's tests. It plays scripted states and records the rumble a client sends it.

#![cfg(target_os = "linux")]

pub mod client;
mod device;
mod feedback;
pub mod script;
mod state;
pub(crate) mod sys;

pub use device::{Fakepad, NAME, Options, PRODUCT, Paths, VENDOR};
pub use feedback::{Feedback, FfEvent, FfKind, Motors};
pub use state::{BUTTONS, HATS, State, Touch};
pub use sys::monotonic_us;

/// Event types and codes a test checks the nodes against.
pub mod codes {
    pub use crate::sys::{
        ABS_HAT0X, ABS_HAT0Y, ABS_MT_POSITION_X, ABS_RX, ABS_RY, ABS_RZ, ABS_X, ABS_Y, ABS_Z,
        BTN_EAST, BTN_LEFT, BTN_MODE, BTN_NORTH, BTN_SELECT, BTN_SOUTH, BTN_START, BTN_THUMBL,
        BTN_THUMBR, BTN_TL, BTN_TR, BTN_WEST, BUS_BLUETOOTH, EV_ABS, EV_FF, EV_KEY, EV_MSC,
        FF_RUMBLE, INPUT_PROP_ACCELEROMETER, INPUT_PROP_BUTTONPAD, MSC_TIMESTAMP,
    };
}

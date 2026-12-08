//! padwire's receiver side, with the pad state and the backends that turn it into ViGEmBus reports.

pub mod backend;
pub mod net;
#[cfg(feature = "null")]
pub mod null;
pub mod report;
pub mod state;
#[cfg(windows)]
mod vigem;
#[cfg(windows)]
mod vigem_backend;

pub use backend::{Backend, Error, FeedbackSink};
#[cfg(feature = "null")]
pub use null::NullBackend;
pub use state::{Buttons, Feedback, Hat, Motion, PadKind, PadState, Stick, Touch};
#[cfg(windows)]
pub use vigem_backend::VigemBackend;

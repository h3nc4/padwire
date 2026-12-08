//! padwire's wire format, version 2, as `docs/protocol.md` specifies it.

#![forbid(unsafe_code)]

mod auth;
mod error;
mod msg;
mod seq;

pub use auth::{KEY_LEN, NONCE_LEN, Psk, SessionKey, TAG_LEN};
pub use error::Error;
pub use msg::{
    Feedback, HEADER_LEN, Header, Hello, HelloAck, MAGIC, Message, MsgType, PORT, State, Switch,
    Touch, VERSION, battery, buttons, decode, hat, hello_flags, pad, peek, state_flags,
};
pub use seq::seq_newer;

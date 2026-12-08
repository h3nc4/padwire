use core::fmt;

/// Why a datagram or a key was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Shorter than a header, or not the length its type requires.
    Length,
    Magic,
    Version,
    /// The type byte matches none of the five messages.
    Type,
    /// The tag does not match the message under the key that should have signed or encrypted it.
    Tag,
    /// A state, switch or feedback arrived while no session key exists to check it.
    NoSession,
    /// A pre-shared key is not 64 hex characters.
    Hex,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Length => "wrong datagram length",
            Self::Magic => "wrong magic",
            Self::Version => "unsupported version",
            Self::Type => "unknown message type",
            Self::Tag => "bad tag",
            Self::NoSession => "no session key",
            Self::Hex => "key is not 64 hex characters",
        })
    }
}

impl std::error::Error for Error {}

use core::fmt;

use blake2::Blake2bMac;
use blake2::digest::consts::{U16, U32};
use blake2::digest::{KeyInit, Mac};
use subtle::ConstantTimeEq;

use crate::Error;

pub const KEY_LEN: usize = 32;
pub const TAG_LEN: usize = 16;
pub const NONCE_LEN: usize = 16;

const SESSION_LABEL: &[u8] = b"padwire2";
const UPLINK_LABEL: &[u8] = b"padwire2 uplink";
const DOWNLINK_LABEL: &[u8] = b"padwire2 downlink";

/// The 32-byte pre-shared key both ends hold. It signs the handshake.
#[derive(Clone)]
pub struct Psk([u8; KEY_LEN]);

impl Psk {
    pub const fn new(bytes: [u8; KEY_LEN]) -> Self {
        Self(bytes)
    }

    /// Parses the stored form, 64 hex characters, ignoring surrounding whitespace.
    pub fn from_hex(text: &str) -> Result<Self, Error> {
        let text = text.trim().as_bytes();
        if text.len() != KEY_LEN * 2 {
            return Err(Error::Hex);
        }
        let mut bytes = [0; KEY_LEN];
        for (byte, [hi, lo]) in bytes.iter_mut().zip(text.as_chunks::<2>().0) {
            *byte = (nibble(*hi)? << 4) | nibble(*lo)?;
        }
        Ok(Self(bytes))
    }

    pub const fn as_bytes(&self) -> &[u8; KEY_LEN] {
        &self.0
    }
}

impl fmt::Debug for Psk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Psk(..)")
    }
}

/// The per-session key, and the two keys derived from it that encrypt each direction's messages.
#[derive(Clone)]
pub struct SessionKey {
    root: [u8; KEY_LEN],
    uplink: [u8; KEY_LEN],
    downlink: [u8; KEY_LEN],
}

impl SessionKey {
    pub fn new(bytes: [u8; KEY_LEN]) -> Self {
        Self {
            root: bytes,
            uplink: direction_key(&bytes, UPLINK_LABEL),
            downlink: direction_key(&bytes, DOWNLINK_LABEL),
        }
    }

    /// Keyed BLAKE2b-256 under the pre-shared key over `padwire2`, the client nonce and the host nonce.
    pub fn derive(psk: &Psk, client_nonce: &[u8; NONCE_LEN], host_nonce: &[u8; NONCE_LEN]) -> Self {
        let mut mac = new_mac::<Blake2bMac<U32>>(psk.as_bytes());
        mac.update(SESSION_LABEL);
        mac.update(client_nonce);
        mac.update(host_nonce);
        Self::new(mac.finalize().into_bytes().into())
    }

    pub const fn as_bytes(&self) -> &[u8; KEY_LEN] {
        &self.root
    }

    /// The ChaCha20-Poly1305 key of messages from the sender to the receiver.
    pub const fn uplink(&self) -> &[u8; KEY_LEN] {
        &self.uplink
    }

    /// The ChaCha20-Poly1305 key of messages from the receiver to the sender.
    pub const fn downlink(&self) -> &[u8; KEY_LEN] {
        &self.downlink
    }
}

impl fmt::Debug for SessionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionKey(..)")
    }
}

fn new_mac<M: KeyInit>(key: &[u8; KEY_LEN]) -> M {
    M::new_from_slice(key).expect("BLAKE2b takes keys up to 64 bytes")
}

fn direction_key(session: &[u8; KEY_LEN], label: &[u8]) -> [u8; KEY_LEN] {
    let mut mac = new_mac::<Blake2bMac<U32>>(session);
    mac.update(label);
    mac.finalize().into_bytes().into()
}

/// Keyed BLAKE2b with a 16-byte output, which differs from a truncated longer hash.
pub(crate) fn tag(key: &[u8; KEY_LEN], data: &[u8]) -> [u8; TAG_LEN] {
    let mut mac = new_mac::<Blake2bMac<U16>>(key);
    mac.update(data);
    mac.finalize().into_bytes().into()
}

pub(crate) fn tag_ok(key: &[u8; KEY_LEN], data: &[u8], given: &[u8]) -> bool {
    tag(key, data).ct_eq(given).into()
}

fn nibble(c: u8) -> Result<u8, Error> {
    match c {
        b'0'..=b'9' => Ok(c - b'0'),
        b'a'..=b'f' => Ok(c - b'a' + 10),
        b'A'..=b'F' => Ok(c - b'A' + 10),
        _ => Err(Error::Hex),
    }
}

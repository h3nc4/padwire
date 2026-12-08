use chacha20poly1305::aead::AeadInOut;
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, Tag};

use crate::Error;
use crate::auth::{self, KEY_LEN, NONCE_LEN, Psk, SessionKey, TAG_LEN};

/// The bytes `P` `W`, which read as `0x5750` little-endian.
pub const MAGIC: [u8; 2] = *b"PW";
pub const VERSION: u8 = 2;
pub const PORT: u16 = 47400;
pub const HEADER_LEN: usize = 8;
/// The header and the sequence, which a session message sends in the clear as associated data.
const CLEAR_LEN: usize = HEADER_LEN + 4;

/// Values of the requested pad in a hello and a switch, and of the pad in use in a hello-ack and a feedback.
pub mod pad {
    pub const RECEIVER_CHOICE: u8 = 0;
    pub const XBOX360: u8 = 1;
    pub const DS4: u8 = 2;
}

/// The sender's capabilities, in the flags of a hello.
pub mod hello_flags {
    pub const MOTION: u16 = 1 << 0;
    pub const TOUCHPAD: u16 = 1 << 1;
    pub const RUMBLE: u16 = 1 << 2;
    pub const LIGHTBAR: u16 = 1 << 3;
    pub const ALL: u16 = MOTION | TOUCHPAD | RUMBLE | LIGHTBAR;
}

/// Which optional fields of a state are valid, in its flags.
pub mod state_flags {
    pub const MOTION: u16 = 1 << 0;
    pub const TOUCH: u16 = 1 << 1;
    pub const BATTERY: u16 = 1 << 2;
    pub const ALL: u16 = MOTION | TOUCH | BATTERY;
}

/// Bits of [`State::buttons`](crate::State::buttons).
pub mod buttons {
    pub const CROSS: u32 = 1 << 0;
    pub const CIRCLE: u32 = 1 << 1;
    pub const SQUARE: u32 = 1 << 2;
    pub const TRIANGLE: u32 = 1 << 3;
    pub const L1: u32 = 1 << 4;
    pub const R1: u32 = 1 << 5;
    pub const L3: u32 = 1 << 6;
    pub const R3: u32 = 1 << 7;
    pub const SHARE: u32 = 1 << 8;
    pub const OPTIONS: u32 = 1 << 9;
    pub const PS: u32 = 1 << 10;
    pub const TOUCHPAD: u32 = 1 << 11;
}

/// Values of [`State::hat`](crate::State::hat), clockwise from up.
pub mod hat {
    pub const UP: u8 = 0;
    pub const UP_RIGHT: u8 = 1;
    pub const RIGHT: u8 = 2;
    pub const DOWN_RIGHT: u8 = 3;
    pub const DOWN: u8 = 4;
    pub const DOWN_LEFT: u8 = 5;
    pub const LEFT: u8 = 6;
    pub const UP_LEFT: u8 = 7;
    pub const CENTRED: u8 = 8;
}

/// Parts of [`State::battery`](crate::State::battery).
pub mod battery {
    /// The level, 0 to 10.
    pub const LEVEL_MASK: u8 = 0x0f;
    pub const CHARGING: u8 = 1 << 4;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum MsgType {
    Hello = 0x01,
    HelloAck = 0x02,
    State = 0x11,
    Switch = 0x12,
    Feedback = 0x21,
}

impl MsgType {
    pub const fn from_u8(byte: u8) -> Option<Self> {
        match byte {
            0x01 => Some(Self::Hello),
            0x02 => Some(Self::HelloAck),
            0x11 => Some(Self::State),
            0x12 => Some(Self::Switch),
            0x21 => Some(Self::Feedback),
            _ => None,
        }
    }

    /// The datagram length of this type, tag included.
    pub const fn wire_len(self) -> usize {
        match self {
            Self::Hello | Self::Feedback => 44,
            Self::HelloAck => 60,
            Self::State => 68,
            Self::Switch => 32,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub kind: MsgType,
    pub session: u16,
    pub flags: u16,
}

/// Reads the header and checks magic, version, type and length, but not the tag.
pub fn peek(buf: &[u8]) -> Result<Header, Error> {
    if buf.len() < HEADER_LEN {
        return Err(Error::Length);
    }
    if buf[0..2] != MAGIC {
        return Err(Error::Magic);
    }
    if buf[2] != VERSION {
        return Err(Error::Version);
    }
    let kind = MsgType::from_u8(buf[3]).ok_or(Error::Type)?;
    if buf.len() != kind.wire_len() {
        return Err(Error::Length);
    }
    Ok(Header {
        kind,
        session: get_u16(buf, 4),
        flags: get_u16(buf, 6),
    })
}

/// A message checked under the right key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Message {
    Hello(Hello),
    HelloAck(HelloAck),
    State(State),
    Switch(Switch),
    Feedback(Feedback),
}

/// Decodes any message. Handshake tags are checked under `psk`, and state, switch and feedback are opened under `session`.
pub fn decode(buf: &[u8], psk: &Psk, session: Option<&SessionKey>) -> Result<Message, Error> {
    let header = peek(buf)?;
    match header.kind {
        MsgType::Hello => Hello::decode(buf, psk).map(Message::Hello),
        MsgType::HelloAck => HelloAck::decode(buf, psk).map(Message::HelloAck),
        MsgType::State => State::decode(buf, session.ok_or(Error::NoSession)?).map(Message::State),
        MsgType::Switch => {
            Switch::decode(buf, session.ok_or(Error::NoSession)?).map(Message::Switch)
        }
        MsgType::Feedback => {
            Feedback::decode(buf, session.ok_or(Error::NoSession)?).map(Message::Feedback)
        }
    }
}

/// Sender to receiver, asking for a session. Its session field is always 0 on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hello {
    /// [`hello_flags`] bits, others are sent as 0 and ignored on receipt.
    pub caps: u16,
    pub client_nonce: [u8; NONCE_LEN],
    /// A [`pad`] value.
    pub requested_pad: u8,
}

impl Hello {
    pub const LEN: usize = 44;

    pub fn encode(&self, psk: &Psk) -> [u8; Self::LEN] {
        let mut buf = [0; Self::LEN];
        put_header(&mut buf, MsgType::Hello, 0, self.caps & hello_flags::ALL);
        buf[8..24].copy_from_slice(&self.client_nonce);
        buf[24] = self.requested_pad;
        sign(&mut buf, psk.as_bytes());
        buf
    }

    pub fn decode(buf: &[u8], psk: &Psk) -> Result<Self, Error> {
        let header = check(buf, MsgType::Hello, psk.as_bytes())?;
        Ok(Self {
            caps: header.flags & hello_flags::ALL,
            client_nonce: get_array(buf, 8),
            requested_pad: buf[24],
        })
    }
}

/// Receiver to sender, opening a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HelloAck {
    pub session: u16,
    pub host_nonce: [u8; NONCE_LEN],
    pub client_nonce: [u8; NONCE_LEN],
    /// A [`pad`] value other than [`pad::RECEIVER_CHOICE`].
    pub pad: u8,
}

impl HelloAck {
    pub const LEN: usize = 60;

    pub fn encode(&self, psk: &Psk) -> [u8; Self::LEN] {
        let mut buf = [0; Self::LEN];
        put_header(&mut buf, MsgType::HelloAck, self.session, 0);
        buf[8..24].copy_from_slice(&self.host_nonce);
        buf[24..40].copy_from_slice(&self.client_nonce);
        buf[40] = self.pad;
        sign(&mut buf, psk.as_bytes());
        buf
    }

    pub fn decode(buf: &[u8], psk: &Psk) -> Result<Self, Error> {
        let header = check(buf, MsgType::HelloAck, psk.as_bytes())?;
        Ok(Self {
            session: header.session,
            host_nonce: get_array(buf, 8),
            client_nonce: get_array(buf, 24),
            pad: buf[40],
        })
    }

    /// The key both ends derive once this hello-ack is accepted.
    pub fn session_key(&self, psk: &Psk) -> SessionKey {
        SessionKey::derive(psk, &self.client_nonce, &self.host_nonce)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Touch {
    /// The touch id, with bit 7 set while the finger is down.
    pub id: u8,
    /// 12 bits, higher bits are dropped on encoding.
    pub x: u16,
    /// 12 bits, higher bits are dropped on encoding.
    pub y: u16,
}

impl Touch {
    pub const DOWN: u8 = 1 << 7;

    fn encode(self) -> [u8; 4] {
        let xy = u32::from(self.x & 0xfff) | u32::from(self.y & 0xfff) << 12;
        let [a, b, c, _] = xy.to_le_bytes();
        [self.id, a, b, c]
    }

    fn decode(bytes: [u8; 4]) -> Self {
        let xy = u32::from_le_bytes([bytes[1], bytes[2], bytes[3], 0]);
        Self {
            id: bytes[0],
            x: (xy & 0xfff) as u16,
            y: (xy >> 12) as u16,
        }
    }
}

/// Sender to receiver, the whole pad state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct State {
    pub session: u16,
    /// [`state_flags`] bits, others are sent as 0 and ignored on receipt.
    pub flags: u16,
    pub seq: u32,
    /// The sender's clock in microseconds, wrapping.
    pub time_us: u32,
    /// [`buttons`] bits.
    pub buttons: u32,
    /// Left x, left y, right x, right y. 128 is centre and y grows downward.
    pub sticks: [u8; 4],
    pub l2: u8,
    pub r2: u8,
    /// A [`hat`] value.
    pub hat: u8,
    /// The level in the low 4 bits and [`battery::CHARGING`].
    pub battery: u8,
    /// x, y, z in DS4 raw units.
    pub gyro: [i16; 3],
    /// x, y, z in DS4 raw units.
    pub accel: [i16; 3],
    pub touches: [Touch; 2],
    /// The sequence of the last feedback received.
    pub feedback_seq: u32,
}

impl State {
    pub const LEN: usize = 68;

    pub fn encode(&self, key: &SessionKey) -> [u8; Self::LEN] {
        let mut buf = [0; Self::LEN];
        put_header(
            &mut buf,
            MsgType::State,
            self.session,
            self.flags & state_flags::ALL,
        );
        put_u32(&mut buf, 8, self.seq);
        put_u32(&mut buf, 12, self.time_us);
        put_u32(&mut buf, 16, self.buttons);
        buf[20..24].copy_from_slice(&self.sticks);
        buf[24] = self.l2;
        buf[25] = self.r2;
        buf[26] = self.hat;
        buf[27] = self.battery;
        for (i, v) in self.gyro.iter().chain(&self.accel).enumerate() {
            put_i16(&mut buf, 28 + 2 * i, *v);
        }
        buf[40..44].copy_from_slice(&self.touches[0].encode());
        buf[44..48].copy_from_slice(&self.touches[1].encode());
        put_u32(&mut buf, 48, self.feedback_seq);
        encrypt(&mut buf, key.uplink());
        buf
    }

    pub fn decode(buf: &[u8], key: &SessionKey) -> Result<Self, Error> {
        let (header, plain) = decrypt::<{ Self::LEN }>(buf, MsgType::State, key.uplink())?;
        let buf = plain.as_slice();
        Ok(Self {
            session: header.session,
            flags: header.flags & state_flags::ALL,
            seq: get_u32(buf, 8),
            time_us: get_u32(buf, 12),
            buttons: get_u32(buf, 16),
            sticks: get_array(buf, 20),
            l2: buf[24],
            r2: buf[25],
            hat: buf[26],
            battery: buf[27],
            gyro: [get_i16(buf, 28), get_i16(buf, 30), get_i16(buf, 32)],
            accel: [get_i16(buf, 34), get_i16(buf, 36), get_i16(buf, 38)],
            touches: [
                Touch::decode(get_array(buf, 40)),
                Touch::decode(get_array(buf, 44)),
            ],
            feedback_seq: get_u32(buf, 48),
        })
    }
}

/// Sender to receiver, asking for the other virtual pad within the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Switch {
    pub session: u16,
    /// Starts at 1 per session, apart from the state sequence.
    pub seq: u32,
    /// A [`pad`] value other than [`pad::RECEIVER_CHOICE`].
    pub pad: u8,
}

impl Switch {
    pub const LEN: usize = 32;

    pub fn encode(&self, key: &SessionKey) -> [u8; Self::LEN] {
        let mut buf = [0; Self::LEN];
        put_header(&mut buf, MsgType::Switch, self.session, 0);
        put_u32(&mut buf, 8, self.seq);
        buf[12] = self.pad;
        encrypt(&mut buf, key.uplink());
        buf
    }

    pub fn decode(buf: &[u8], key: &SessionKey) -> Result<Self, Error> {
        let (header, plain) = decrypt::<{ Self::LEN }>(buf, MsgType::Switch, key.uplink())?;
        let buf = plain.as_slice();
        Ok(Self {
            session: header.session,
            seq: get_u32(buf, 8),
            pad: buf[12],
        })
    }
}

/// Receiver to sender, rumble, lightbar and the pad in use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Feedback {
    pub session: u16,
    pub seq: u32,
    /// The sender time from the newest state received.
    pub echo_time_us: u32,
    /// Microseconds between receiving that state and sending this.
    pub hold_us: u32,
    pub large_motor: u8,
    pub small_motor: u8,
    /// Red, green, blue.
    pub lightbar: [u8; 3],
    /// In units of 10 ms.
    pub ttl: u8,
    /// The [`pad`] value in use, which a switch changes.
    pub pad: u8,
}

impl Feedback {
    pub const LEN: usize = 44;

    pub fn encode(&self, key: &SessionKey) -> [u8; Self::LEN] {
        let mut buf = [0; Self::LEN];
        put_header(&mut buf, MsgType::Feedback, self.session, 0);
        put_u32(&mut buf, 8, self.seq);
        put_u32(&mut buf, 12, self.echo_time_us);
        put_u32(&mut buf, 16, self.hold_us);
        buf[20] = self.large_motor;
        buf[21] = self.small_motor;
        buf[22..25].copy_from_slice(&self.lightbar);
        buf[25] = self.ttl;
        buf[26] = self.pad;
        encrypt(&mut buf, key.downlink());
        buf
    }

    pub fn decode(buf: &[u8], key: &SessionKey) -> Result<Self, Error> {
        let (header, plain) = decrypt::<{ Self::LEN }>(buf, MsgType::Feedback, key.downlink())?;
        let buf = plain.as_slice();
        Ok(Self {
            session: header.session,
            seq: get_u32(buf, 8),
            echo_time_us: get_u32(buf, 12),
            hold_us: get_u32(buf, 16),
            large_motor: buf[20],
            small_motor: buf[21],
            lightbar: get_array(buf, 22),
            ttl: buf[25],
            pad: buf[26],
        })
    }
}

fn put_header(buf: &mut [u8], kind: MsgType, session: u16, flags: u16) {
    buf[0..2].copy_from_slice(&MAGIC);
    buf[2] = VERSION;
    buf[3] = kind as u8;
    put_u16(buf, 4, session);
    put_u16(buf, 6, flags);
}

fn sign(buf: &mut [u8], key: &[u8; 32]) {
    let (body, tag) = buf.split_at_mut(buf.len() - TAG_LEN);
    tag.copy_from_slice(&auth::tag(key, body));
}

/// Checks the header, the length for `kind` and the handshake tag, and only then hands the bytes on.
fn check(buf: &[u8], kind: MsgType, key: &[u8; 32]) -> Result<Header, Error> {
    let header = peek(buf)?;
    if header.kind != kind {
        return Err(Error::Type);
    }
    let (body, tag) = buf.split_at(buf.len() - TAG_LEN);
    if !auth::tag_ok(key, body, tag) {
        return Err(Error::Tag);
    }
    Ok(header)
}

fn nonce(kind: u8, seq: u32) -> [u8; 12] {
    let mut nonce = [0; 12];
    nonce[..4].copy_from_slice(&seq.to_le_bytes());
    nonce[4] = kind;
    nonce
}

fn encrypt(buf: &mut [u8], key: &[u8; KEY_LEN]) {
    let nonce = nonce(buf[3], get_u32(buf, 8));
    let (clear, rest) = buf.split_at_mut(CLEAR_LEN);
    let (body, tag) = rest.split_at_mut(rest.len() - TAG_LEN);
    let sealed = ChaCha20Poly1305::new(key.into())
        .encrypt_inout_detached(&nonce.into(), clear, body.into())
        .expect("ChaCha20-Poly1305 takes messages far longer than a datagram");
    tag.copy_from_slice(&sealed);
}

/// Checks the header, the length for `kind` and the tag, and only then returns the decrypted message.
fn decrypt<const N: usize>(
    buf: &[u8],
    kind: MsgType,
    key: &[u8; KEY_LEN],
) -> Result<(Header, [u8; N]), Error> {
    let header = peek(buf)?;
    if header.kind != kind {
        return Err(Error::Type);
    }
    let mut plain: [u8; N] = get_array(buf, 0);
    let nonce = nonce(plain[3], get_u32(&plain, 8));
    let (clear, rest) = plain.split_at_mut(CLEAR_LEN);
    let (body, tag) = rest.split_at_mut(rest.len() - TAG_LEN);
    let tag = Tag::try_from(&*tag).expect("the tag is 16 bytes");
    ChaCha20Poly1305::new(key.into())
        .decrypt_inout_detached(&nonce.into(), clear, body.into(), &tag)
        .map_err(|_| Error::Tag)?;
    Ok((header, plain))
}

fn get_array<const N: usize>(buf: &[u8], at: usize) -> [u8; N] {
    let mut out = [0; N];
    out.copy_from_slice(&buf[at..at + N]);
    out
}

fn get_u16(buf: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(get_array(buf, at))
}

fn get_i16(buf: &[u8], at: usize) -> i16 {
    i16::from_le_bytes(get_array(buf, at))
}

fn get_u32(buf: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(get_array(buf, at))
}

fn put_u16(buf: &mut [u8], at: usize, v: u16) {
    buf[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

fn put_i16(buf: &mut [u8], at: usize, v: i16) {
    buf[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

fn put_u32(buf: &mut [u8], at: usize, v: u32) {
    buf[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

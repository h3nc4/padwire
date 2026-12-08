//! Properties from docs/testing.md, run against the harness contract described there.

use blake2::Blake2bMac;
use blake2::digest::consts::U16;
use blake2::digest::{KeyInit, Mac};
use chacha20poly1305::ChaCha20Poly1305;
use chacha20poly1305::aead::AeadInOut;
use padwire_proto::{Error, Message, Psk, SessionKey, VERSION, seq_newer};
use proptest::prelude::*;

const KEY: [u8; 32] = [0x5a; 32];

// One key signs every handshake datagram and is the session key of every other, so it stands for both.
fn decode(bytes: &[u8], key: &[u8; 32]) -> Result<Message, Error> {
    padwire_proto::decode(bytes, &Psk::new(*key), Some(&SessionKey::new(*key)))
}

fn encode(message: &Message, key: &[u8; 32]) -> Vec<u8> {
    let (psk, session) = (Psk::new(*key), SessionKey::new(*key));
    match message {
        Message::Hello(m) => m.encode(&psk).to_vec(),
        Message::HelloAck(m) => m.encode(&psk).to_vec(),
        Message::State(m) => m.encode(&session).to_vec(),
        Message::Switch(m) => m.encode(&session).to_vec(),
        Message::Feedback(m) => m.encode(&session).to_vec(),
    }
}

fn seal(mut body: Vec<u8>) -> Vec<u8> {
    let mut mac = Blake2bMac::<U16>::new_from_slice(&KEY).expect("32-byte key");
    mac.update(&body);
    body.extend_from_slice(&mac.finalize().into_bytes());
    body
}

fn encrypt(mut body: Vec<u8>, pick: fn(&SessionKey) -> &[u8; 32]) -> Vec<u8> {
    let key = SessionKey::new(KEY);
    let mut nonce = [0; 12];
    nonce[..4].copy_from_slice(&body[8..12]);
    nonce[4] = body[3];
    let (clear, text) = body.split_at_mut(12);
    let tag = <ChaCha20Poly1305 as chacha20poly1305::KeyInit>::new(pick(&key).into())
        .encrypt_inout_detached(&nonce.into(), clear, text.into())
        .expect("a short message");
    body.extend_from_slice(&tag);
    body
}

fn header(kind: u8, session: u16, flags: u16) -> Vec<u8> {
    let mut out = vec![b'P', b'W', VERSION, kind];
    out.extend_from_slice(&session.to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    out
}

fn hello() -> impl Strategy<Value = Vec<u8>> {
    (0u16..16, any::<[u8; 16]>(), 0u8..=2).prop_map(|(flags, nonce, pad)| {
        let mut body = header(0x01, 0, flags);
        body.extend_from_slice(&nonce);
        body.extend_from_slice(&[pad, 0, 0, 0]);
        seal(body)
    })
}

fn hello_ack() -> impl Strategy<Value = Vec<u8>> {
    (any::<u16>(), any::<[u8; 32]>(), 1u8..=2).prop_map(|(session, nonces, pad)| {
        let mut body = header(0x02, session, 0);
        body.extend_from_slice(&nonces);
        body.extend_from_slice(&[pad, 0, 0, 0]);
        seal(body)
    })
}

prop_compose! {
    fn touch()(id in any::<u8>(), x in 0u32..4096, y in 0u32..4096) -> [u8; 4] {
        let packed = (x | (y << 12)).to_le_bytes();
        [id, packed[0], packed[1], packed[2]]
    }
}

prop_compose! {
    fn state()(
        session in any::<u16>(),
        flags in 0u16..8,
        counters in any::<[u32; 2]>(),
        buttons in 0u32..0x1000,
        axes in any::<[u8; 6]>(),
        hat in 0u8..=8,
        level in 0u8..=10,
        charging in any::<bool>(),
        motion in any::<[i16; 6]>(),
        touches in [touch(), touch()],
        feedback_sequence in any::<u32>(),
    ) -> Vec<u8> {
        let mut body = header(0x11, session, flags);
        body.extend_from_slice(&counters[0].to_le_bytes());
        body.extend_from_slice(&counters[1].to_le_bytes());
        body.extend_from_slice(&buttons.to_le_bytes());
        body.extend_from_slice(&axes);
        let battery = if flags & 0b100 == 0 { 0 } else { level | u8::from(charging) << 4 };
        body.extend_from_slice(&[hat, battery]);
        for v in motion {
            body.extend_from_slice(&(if flags & 0b1 == 0 { 0 } else { v }).to_le_bytes());
        }
        for t in touches {
            body.extend_from_slice(&(if flags & 0b10 == 0 { [0; 4] } else { t }));
        }
        body.extend_from_slice(&feedback_sequence.to_le_bytes());
        encrypt(body, SessionKey::uplink)
    }
}

prop_compose! {
    fn feedback()(session in any::<u16>(), counters in any::<[u32; 3]>(), outputs in any::<[u8; 6]>(), pad in 1u8..=2) -> Vec<u8> {
        let mut body = header(0x21, session, 0);
        for c in counters {
            body.extend_from_slice(&c.to_le_bytes());
        }
        body.extend_from_slice(&outputs);
        body.extend_from_slice(&[pad, 0]);
        encrypt(body, SessionKey::downlink)
    }
}

fn switch() -> impl Strategy<Value = Vec<u8>> {
    (any::<u16>(), any::<u32>(), 1u8..=2).prop_map(|(session, seq, pad)| {
        let mut body = header(0x12, session, 0);
        body.extend_from_slice(&seq.to_le_bytes());
        body.extend_from_slice(&[pad, 0, 0, 0]);
        encrypt(body, SessionKey::uplink)
    })
}

fn datagram() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![hello(), hello_ack(), state(), switch(), feedback()]
}

proptest! {
    #[test]
    fn decoding_an_encoded_message_returns_it(bytes in datagram()) {
        let message = decode(&bytes, &KEY).expect("valid datagram decodes");
        let again = encode(&message, &KEY);
        prop_assert_eq!(again.as_slice(), bytes.as_slice());
        prop_assert_eq!(decode(&again, &KEY).expect("re-encoded datagram decodes"), message);
    }

    #[test]
    fn decoder_rejects_any_bit_flip(bytes in datagram(), bit in any::<prop::sample::Index>()) {
        let mut bytes = bytes;
        let bit = bit.index(bytes.len() * 8);
        bytes[bit / 8] ^= 1 << (bit % 8);
        prop_assert!(decode(&bytes, &KEY).is_err());
    }

    #[test]
    fn decoder_rejects_wrong_lengths(bytes in datagram(), cut in 1usize..8, extra in 1usize..8) {
        prop_assert!(decode(&bytes[..bytes.len() - cut], &KEY).is_err());
        let mut longer = bytes.clone();
        longer.resize(bytes.len() + extra, 0);
        prop_assert!(decode(&longer, &KEY).is_err());
    }

    #[test]
    fn decoder_never_panics(bytes in prop::collection::vec(any::<u8>(), 0..128), key in any::<[u8; 32]>()) {
        let _ = decode(&bytes, &key);
    }

    #[test]
    fn decoder_rejects_a_forged_tag(bytes in datagram(), forged in any::<[u8; 16]>()) {
        let mut bytes = bytes;
        let tag_at = bytes.len() - 16;
        prop_assume!(bytes[tag_at..] != forged);
        bytes[tag_at..].copy_from_slice(&forged);
        prop_assert!(decode(&bytes, &KEY).is_err());
    }

    #[test]
    fn sequence_order_survives_wraparound(base in any::<u32>(), ahead in 1u32..0x8000_0000) {
        let later = base.wrapping_add(ahead);
        prop_assert!(seq_newer(later, base));
        prop_assert!(!seq_newer(base, later));
        prop_assert!(!seq_newer(base, base));
    }

    #[test]
    fn sequence_order_is_transitive_in_a_window(base in any::<u32>(), a in 0u32..0x4000_0000, b in 0u32..0x4000_0000) {
        prop_assume!(a != b);
        let (low, high) = (a.min(b), a.max(b));
        prop_assert!(seq_newer(base.wrapping_add(high), base.wrapping_add(low)));
    }

    #[test]
    fn half_the_ring_away_is_neither_newer_nor_older(base in any::<u32>()) {
        let opposite = base.wrapping_add(0x8000_0000);
        prop_assert!(!seq_newer(opposite, base));
        prop_assert!(!seq_newer(base, opposite));
    }
}

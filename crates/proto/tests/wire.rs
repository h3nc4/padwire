mod common;

use chacha20poly1305::aead::AeadInOut;
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, Tag};
use common::*;
use padwire_proto::{
    Error, Feedback, Hello, HelloAck, Message, MsgType, Psk, SessionKey, State, Switch, decode,
    peek,
};

// Plaintexts laid out by hand from protocol.md, tags from Python's hashlib.blake2b and ciphertexts from
// scripts/gen-vectors.py's own ChaCha20-Poly1305.
const SESSION_KEY: &str = "9b7434300549ffc1071628198748276a1d3b620b4d552c7c91c9342c0f4aed51";
const HELLO: &str = "5057 0201 0000 0500 a0a1a2a3a4a5a6a7a8a9aaabacadaeaf 02 000000
    bc68a4f266f8227f46f0f712256a96f1";
const HELLO_ACK: &str = "5057 0202 3412 0000 b0b1b2b3b4b5b6b7b8b9babbbcbdbebf
    a0a1a2a3a4a5a6a7a8a9aaabacadaeaf 01 000000 d3acea9f229fb768deb9544720368e04";
const STATE_PLAIN: &str = "5057 0211 3412 0700 04030201 efbeadde 01080000 0a141e28 ff7f 08 1a
    ffff 0200 d4fe e803 0080 ff7f 8523c1ab 02ff0f00 07000000";
const STATE: &str = "5057 0211 3412 0700 04030201
    6697ceddc45c03ce270abebdfd702df397177e8939be0e57d32f4903a9af079235d5ea2f92b5d7a3
    8506a6a948c7d4e0f99d37d4b6be1e15";
const FEEDBACK_PLAIN: &str = "5057 0221 3412 0000 01000000 efbeadde fa000000 c864 010203 0f 01 00";
const FEEDBACK: &str = "5057 0221 3412 0000 01000000 806767e2541005bada0e8c9f4245a88e
    6d658803c5d35730a7229357e29f931e";
const SWITCH_PLAIN: &str = "5057 0212 3412 0000 07000000 02 000000";
const SWITCH: &str = "5057 0212 3412 0000 07000000 b5f572fd 6220ef77a706ddf57bf89e750f04c43d";

#[test]
fn session_key_matches_hashlib() {
    assert_eq!(session_key().as_bytes().to_vec(), hex(SESSION_KEY));
    assert_eq!(
        hello_ack().session_key(&psk()).as_bytes(),
        session_key().as_bytes()
    );
}

#[test]
fn encodes_known_bytes() {
    let (psk, key) = (psk(), session_key());
    assert_eq!(hello().encode(&psk).to_vec(), hex(HELLO));
    assert_eq!(hello_ack().encode(&psk).to_vec(), hex(HELLO_ACK));
    assert_eq!(state().encode(&key).to_vec(), hex(STATE));
    assert_eq!(feedback().encode(&key).to_vec(), hex(FEEDBACK));
    assert_eq!(switch().encode(&key).to_vec(), hex(SWITCH));
}

#[test]
fn decodes_known_bytes() {
    let (psk, key) = (psk(), session_key());
    assert_eq!(Hello::decode(&hex(HELLO), &psk), Ok(hello()));
    assert_eq!(HelloAck::decode(&hex(HELLO_ACK), &psk), Ok(hello_ack()));
    assert_eq!(State::decode(&hex(STATE), &key), Ok(state()));
    assert_eq!(Feedback::decode(&hex(FEEDBACK), &key), Ok(feedback()));
    assert_eq!(Switch::decode(&hex(SWITCH), &key), Ok(switch()));
}

#[test]
fn round_trips_through_decode() {
    let (psk, key) = (psk(), session_key());
    let mut s = state();
    s.flags = 0;
    s.touches[1].id = 0;
    s.sticks = [128; 4];
    let cases = [
        Message::Hello(hello()),
        Message::HelloAck(hello_ack()),
        Message::State(state()),
        Message::State(s),
        Message::Feedback(feedback()),
        Message::Switch(switch()),
    ];
    for msg in cases {
        let bytes = match msg {
            Message::Hello(m) => m.encode(&psk).to_vec(),
            Message::HelloAck(m) => m.encode(&psk).to_vec(),
            Message::State(m) => m.encode(&key).to_vec(),
            Message::Feedback(m) => m.encode(&key).to_vec(),
            Message::Switch(m) => m.encode(&key).to_vec(),
        };
        assert_eq!(decode(&bytes, &psk, Some(&key)), Ok(msg));
    }
}

fn aead_nonce(wire: &[u8]) -> [u8; 12] {
    let mut nonce = [0; 12];
    nonce[..4].copy_from_slice(&wire[8..12]);
    nonce[4] = wire[3];
    nonce
}

/// Opens `wire` with the RustCrypto AEAD directly, under the nonce and associated data protocol.md gives.
fn open_by_hand(wire: &[u8], key: &[u8; 32]) -> Vec<u8> {
    let mut out = wire.to_vec();
    let (clear, rest) = out.split_at_mut(12);
    let (body, tag) = rest.split_at_mut(rest.len() - 16);
    let tag = Tag::try_from(&*tag).unwrap();
    ChaCha20Poly1305::new(key.into())
        .decrypt_inout_detached(&aead_nonce(wire).into(), clear, body.into(), &tag)
        .unwrap();
    out.truncate(wire.len() - 16);
    out
}

fn seal_by_hand(plain: &[u8], key: &[u8; 32]) -> Vec<u8> {
    let mut out = plain.to_vec();
    let (clear, body) = out.split_at_mut(12);
    let tag = ChaCha20Poly1305::new(key.into())
        .encrypt_inout_detached(&aead_nonce(plain).into(), clear, body.into())
        .unwrap();
    out.extend_from_slice(&tag);
    out
}

#[test]
fn session_messages_open_to_the_plaintext_laid_out_by_hand() {
    let key = session_key();
    assert_eq!(open_by_hand(&hex(STATE), key.uplink()), hex(STATE_PLAIN));
    assert_eq!(
        open_by_hand(&hex(FEEDBACK), key.downlink()),
        hex(FEEDBACK_PLAIN)
    );
    assert_eq!(seal_by_hand(&hex(STATE_PLAIN), key.uplink()), hex(STATE));
    assert_eq!(open_by_hand(&hex(SWITCH), key.uplink()), hex(SWITCH_PLAIN));
}

#[test]
fn a_state_under_the_downlink_key_is_refused() {
    let key = session_key();
    assert_ne!(key.uplink(), key.downlink());
    let reflected = seal_by_hand(&hex(STATE_PLAIN), key.downlink());
    assert_eq!(State::decode(&reflected, &key), Err(Error::Tag));
    let reflected = seal_by_hand(&hex(SWITCH_PLAIN), key.downlink());
    assert_eq!(Switch::decode(&reflected, &key), Err(Error::Tag));
}

#[test]
fn touch_drops_bits_above_twelve() {
    let key = session_key();
    let mut s = state();
    s.touches[0].x = 0xf123;
    s.touches[0].y = 0x1abc;
    let back = State::decode(&s.encode(&key), &key).unwrap();
    assert_eq!((back.touches[0].x, back.touches[0].y), (0x123, 0xabc));
}

#[test]
fn peek_reads_header() {
    let header = peek(&state().encode(&session_key())).unwrap();
    assert_eq!(header.kind, MsgType::State);
    assert_eq!((header.session, header.flags), (0x1234, 7));
}

#[test]
fn rejects_every_flipped_bit() {
    let (psk, key) = (psk(), session_key());
    for good in all_encoded() {
        for i in 0..good.len() {
            for bit in 0..8 {
                let mut bad = good.clone();
                bad[i] ^= 1 << bit;
                let expected = match i {
                    0 | 1 => Error::Magic,
                    2 => Error::Version,
                    // A flipped type bit may name another type, and hello and feedback share a length.
                    3 => match MsgType::from_u8(bad[3]) {
                        Some(t) if t.wire_len() == bad.len() => Error::Tag,
                        Some(_) => Error::Length,
                        None => Error::Type,
                    },
                    _ => Error::Tag,
                };
                assert_eq!(
                    decode(&bad, &psk, Some(&key)),
                    Err(expected),
                    "byte {i} bit {bit}"
                );
            }
        }
    }
}

#[test]
fn rejects_wrong_keys() {
    let other_psk = Psk::new([0x55; 32]);
    let other_key = SessionKey::new([0x55; 32]);
    let (psk, key) = (psk(), session_key());
    let encoded = all_encoded();
    for bytes in &encoded {
        assert_eq!(decode(bytes, &other_psk, Some(&other_key)), Err(Error::Tag));
    }
    // A state signed with the pre-shared key instead of the session key.
    let forged = state().encode(&SessionKey::new(*psk.as_bytes()));
    assert_eq!(decode(&forged, &psk, Some(&key)), Err(Error::Tag));
    assert_eq!(decode(&encoded[2], &psk, None), Err(Error::NoSession));
    assert_eq!(decode(&encoded[3], &psk, None), Err(Error::NoSession));
    assert_eq!(decode(&encoded[4], &psk, None), Err(Error::NoSession));
    let forged = switch().encode(&SessionKey::new(*psk.as_bytes()));
    assert_eq!(decode(&forged, &psk, Some(&key)), Err(Error::Tag));
}

#[test]
fn rejects_wrong_lengths() {
    let (psk, key) = (psk(), session_key());
    for good in all_encoded() {
        let mut long = good.clone();
        long.push(0);
        assert_eq!(decode(&long, &psk, Some(&key)), Err(Error::Length));
        for len in 0..good.len() {
            assert_eq!(decode(&good[..len], &psk, Some(&key)), Err(Error::Length));
        }
    }
}

#[test]
fn typed_decoder_rejects_other_type() {
    let psk = psk();
    let ack = hello_ack().encode(&psk);
    assert_eq!(Hello::decode(&ack, &psk), Err(Error::Type));
    let key = session_key();
    let switch = switch().encode(&key);
    assert_eq!(State::decode(&switch, &key), Err(Error::Type));
    assert_eq!(
        Switch::decode(&state().encode(&key), &key),
        Err(Error::Type)
    );
}

#[test]
fn parses_hex_key() {
    let text = "000102030405060708090a0b0c0d0e0f101112131415161718191A1B1C1D1E1F\n";
    assert_eq!(Psk::from_hex(text).unwrap().as_bytes(), psk().as_bytes());
    assert_eq!(Psk::from_hex(&text[..62]).unwrap_err(), Error::Hex);
    assert_eq!(
        Psk::from_hex(&text.replace('0', "g")).unwrap_err(),
        Error::Hex
    );
    assert_eq!(format!("{:?}", psk()), "Psk(..)");
}

#[test]
fn ignores_reserved_bytes_and_unused_flags() {
    use blake2::Blake2bMac;
    use blake2::digest::consts::U16;
    use blake2::digest::{KeyInit, Mac};

    let psk = psk();
    let mut bytes = hello().encode(&psk);
    bytes[6] |= 0xf0;
    bytes[25] = 0xff;
    let mut mac = Blake2bMac::<U16>::new_from_slice(psk.as_bytes()).unwrap();
    mac.update(&bytes[..28]);
    bytes[28..].copy_from_slice(&mac.finalize().into_bytes());
    assert_eq!(Hello::decode(&bytes, &psk), Ok(hello()));

    let mut wide = hello();
    wide.caps |= 0xfff0;
    assert_eq!(wide.encode(&psk), hello().encode(&psk));
}

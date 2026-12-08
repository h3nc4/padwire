#![no_main]

use libfuzzer_sys::fuzz_target;
use padwire_proto::{Message, Psk, SessionKey, decode};

// The pre-shared key and session key of tests/vectors, so the seeded corpus passes the tag and decrypts.
const KEYS: [[u8; 32]; 2] = [
    [
        0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
        0x0f, 0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d,
        0x1e, 0x1f,
    ],
    [
        0xa2, 0x9a, 0xe4, 0xab, 0x77, 0xf6, 0x12, 0xf6, 0x73, 0x2b, 0x10, 0x28, 0x48, 0x9b, 0xc9,
        0x82, 0xf6, 0x21, 0x32, 0x30, 0xf3, 0x6a, 0xf7, 0x50, 0x3d, 0x4a, 0x6d, 0x72, 0xae, 0xc5,
        0xcb, 0x75,
    ],
];

fuzz_target!(|data: &[u8]| {
    let (psk, session) = (Psk::new(KEYS[0]), SessionKey::new(KEYS[1]));
    if let Ok(message) = decode(data, &psk, Some(&session)) {
        let encoded = match message {
            Message::Hello(m) => m.encode(&psk).to_vec(),
            Message::HelloAck(m) => m.encode(&psk).to_vec(),
            Message::State(m) => m.encode(&session).to_vec(),
            Message::Switch(m) => m.encode(&session).to_vec(),
            Message::Feedback(m) => m.encode(&session).to_vec(),
        };
        // Reserved bytes are ignored on receipt, so compare decoded values rather than bytes.
        assert_eq!(decode(&encoded, &psk, Some(&session)), Ok(message));
    }
});

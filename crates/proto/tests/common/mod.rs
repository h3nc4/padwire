#![allow(dead_code)]

use padwire_proto::{Feedback, Hello, HelloAck, Psk, SessionKey, State, Switch, Touch};

pub fn hex(text: &str) -> Vec<u8> {
    let text: Vec<u8> = text.bytes().filter(u8::is_ascii_hexdigit).collect();
    assert!(text.len().is_multiple_of(2), "odd hex length");
    text.chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

pub fn psk() -> Psk {
    Psk::new(core::array::from_fn(|i| i as u8))
}

pub fn client_nonce() -> [u8; 16] {
    core::array::from_fn(|i| 0xa0 + i as u8)
}

pub fn host_nonce() -> [u8; 16] {
    core::array::from_fn(|i| 0xb0 + i as u8)
}

pub fn session_key() -> SessionKey {
    SessionKey::derive(&psk(), &client_nonce(), &host_nonce())
}

pub fn hello() -> Hello {
    Hello {
        caps: 0x0005,
        client_nonce: client_nonce(),
        requested_pad: 2,
    }
}

pub fn hello_ack() -> HelloAck {
    HelloAck {
        session: 0x1234,
        host_nonce: host_nonce(),
        client_nonce: client_nonce(),
        pad: 1,
    }
}

pub fn state() -> State {
    State {
        session: 0x1234,
        flags: 0x0007,
        seq: 0x0102_0304,
        time_us: 0xdead_beef,
        buttons: 0x0801,
        sticks: [10, 20, 30, 40],
        l2: 0xff,
        r2: 0x7f,
        hat: 8,
        battery: 0x1a,
        gyro: [-1, 2, -300],
        accel: [1000, -32768, 32767],
        touches: [
            Touch {
                id: 0x85,
                x: 0x123,
                y: 0xabc,
            },
            Touch {
                id: 0x02,
                x: 0xfff,
                y: 0,
            },
        ],
        feedback_seq: 7,
    }
}

pub fn feedback() -> Feedback {
    Feedback {
        session: 0x1234,
        seq: 1,
        echo_time_us: 0xdead_beef,
        hold_us: 250,
        large_motor: 200,
        small_motor: 100,
        lightbar: [1, 2, 3],
        ttl: 15,
        pad: 1,
    }
}

pub fn switch() -> Switch {
    Switch {
        session: 0x1234,
        seq: 7,
        pad: 2,
    }
}

pub fn all_encoded() -> Vec<Vec<u8>> {
    let (psk, key) = (psk(), session_key());
    vec![
        hello().encode(&psk).to_vec(),
        hello_ack().encode(&psk).to_vec(),
        state().encode(&key).to_vec(),
        feedback().encode(&key).to_vec(),
        switch().encode(&key).to_vec(),
    ]
}

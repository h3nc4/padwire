//! Checks every file in `tests/vectors/`, in the format docs/testing.md gives under "Vector files".

mod common;

use std::collections::HashMap;
use std::path::PathBuf;

use common::hex;
use padwire_proto::{
    Error, Feedback, Hello, HelloAck, Psk, SessionKey, State, Switch, Touch, decode, seq_newer,
};

struct Section {
    name: String,
    fields: HashMap<String, String>,
}

impl Section {
    fn get(&self, field: &str) -> &str {
        self.fields
            .get(field)
            .unwrap_or_else(|| panic!("[{}] lacks `{field}`", self.name))
    }

    fn int<T: TryFrom<i64>>(&self, field: &str) -> T {
        let value: i64 = self.get(field).parse().unwrap();
        T::try_from(value).unwrap_or_else(|_| panic!("[{}] `{field}` out of range", self.name))
    }

    fn bytes(&self, field: &str) -> Vec<u8> {
        hex(self.get(field))
    }

    fn array<const N: usize>(&self, field: &str) -> [u8; N] {
        self.bytes(field)
            .try_into()
            .unwrap_or_else(|_| panic!("[{}] `{field}` is not {N} bytes", self.name))
    }

    fn touch(&self, n: u8) -> Touch {
        Touch {
            id: self.int(&format!("touch{n}_id")),
            x: self.int(&format!("touch{n}_x")),
            y: self.int(&format!("touch{n}_y")),
        }
    }
}

fn sections(file: &str) -> Vec<Section> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/vectors")
        .join(file);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{file}: {e}"));
    let mut out: Vec<Section> = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            out.push(Section {
                name: name.to_owned(),
                fields: HashMap::new(),
            });
            continue;
        }
        let (k, v) = line
            .split_once('=')
            .unwrap_or_else(|| panic!("{file}: not `field = value`: {line}"));
        let section = out.last_mut().expect("field before the first section");
        section
            .fields
            .insert(k.trim().to_owned(), v.trim().to_owned());
    }
    assert!(!out.is_empty(), "{file} holds no sections");
    out
}

fn derived_session_key() -> SessionKey {
    let all = sections("session_key.txt");
    let [s] = all.as_slice() else {
        panic!("session_key.txt needs one section");
    };
    let psk = Psk::new(s.array("psk"));
    let key = SessionKey::derive(&psk, &s.array("client_nonce"), &s.array("host_nonce"));
    assert_eq!(key.as_bytes().to_vec(), s.bytes("session_key"));
    key
}

#[test]
fn session_key() {
    derived_session_key();
}

#[test]
fn direction_key() {
    let derived = derived_session_key();
    for s in sections("direction_key.txt") {
        let key = SessionKey::new(s.array("session_key"));
        assert_eq!(key.as_bytes(), derived.as_bytes(), "[{}]", s.name);
        let got = match s.get("direction") {
            "uplink" => key.uplink(),
            "downlink" => key.downlink(),
            other => panic!("[{}] unknown direction {other}", s.name),
        };
        assert_eq!(got.to_vec(), s.bytes("direction_key"), "[{}]", s.name);
    }
}

#[test]
fn hello() {
    for s in sections("hello.txt") {
        let psk = Psk::new(s.array("key"));
        assert_eq!(s.int::<u16>("session"), 0, "[{}]", s.name);
        let m = Hello {
            caps: s.int("flags"),
            client_nonce: s.array("client_nonce"),
            requested_pad: s.int("requested_pad"),
        };
        let wire = s.bytes("bytes");
        assert_eq!(m.encode(&psk).to_vec(), wire, "[{}]", s.name);
        assert_eq!(Hello::decode(&wire, &psk), Ok(m), "[{}]", s.name);
    }
}

#[test]
fn hello_ack() {
    for s in sections("hello_ack.txt") {
        let psk = Psk::new(s.array("key"));
        assert_eq!(s.int::<u16>("flags"), 0, "[{}] has flags", s.name);
        let m = HelloAck {
            session: s.int("session"),
            host_nonce: s.array("host_nonce"),
            client_nonce: s.array("client_nonce"),
            pad: s.int("pad"),
        };
        let wire = s.bytes("bytes");
        assert_eq!(m.encode(&psk).to_vec(), wire, "[{}]", s.name);
        assert_eq!(HelloAck::decode(&wire, &psk), Ok(m), "[{}]", s.name);
    }
}

#[test]
fn state() {
    let derived = derived_session_key();
    for s in sections("state.txt") {
        let key = SessionKey::new(s.array("key"));
        assert_eq!(key.as_bytes(), derived.as_bytes(), "[{}]", s.name);
        let m = State {
            session: s.int("session"),
            flags: s.int("flags"),
            seq: s.int("sequence"),
            time_us: s.int("sender_time"),
            buttons: s.int("buttons"),
            sticks: [
                s.int("left_x"),
                s.int("left_y"),
                s.int("right_x"),
                s.int("right_y"),
            ],
            l2: s.int("l2"),
            r2: s.int("r2"),
            hat: s.int("hat"),
            battery: s.int("battery"),
            gyro: [s.int("gyro_x"), s.int("gyro_y"), s.int("gyro_z")],
            accel: [s.int("accel_x"), s.int("accel_y"), s.int("accel_z")],
            touches: [s.touch(0), s.touch(1)],
            feedback_seq: s.int("feedback_sequence"),
        };
        let wire = s.bytes("bytes");
        assert_eq!(m.encode(&key).to_vec(), wire, "[{}]", s.name);
        assert_eq!(State::decode(&wire, &key), Ok(m), "[{}]", s.name);
    }
}

#[test]
fn switch() {
    let derived = derived_session_key();
    for s in sections("switch.txt") {
        let key = SessionKey::new(s.array("key"));
        assert_eq!(key.as_bytes(), derived.as_bytes(), "[{}]", s.name);
        assert_eq!(s.int::<u16>("flags"), 0, "[{}] has flags", s.name);
        let m = Switch {
            session: s.int("session"),
            seq: s.int("sequence"),
            pad: s.int("pad"),
        };
        let wire = s.bytes("bytes");
        assert_eq!(m.encode(&key).to_vec(), wire, "[{}]", s.name);
        assert_eq!(Switch::decode(&wire, &key), Ok(m), "[{}]", s.name);
    }
}

#[test]
fn feedback() {
    let derived = derived_session_key();
    for s in sections("feedback.txt") {
        let key = SessionKey::new(s.array("key"));
        assert_eq!(key.as_bytes(), derived.as_bytes(), "[{}]", s.name);
        assert_eq!(s.int::<u16>("flags"), 0, "[{}] has flags", s.name);
        let m = Feedback {
            session: s.int("session"),
            seq: s.int("sequence"),
            echo_time_us: s.int("sender_time"),
            hold_us: s.int("hold_time"),
            large_motor: s.int("large_motor"),
            small_motor: s.int("small_motor"),
            lightbar: [s.int("red"), s.int("green"), s.int("blue")],
            ttl: s.int("ttl"),
            pad: s.int("pad"),
        };
        let wire = s.bytes("bytes");
        assert_eq!(m.encode(&key).to_vec(), wire, "[{}]", s.name);
        assert_eq!(Feedback::decode(&wire, &key), Ok(m), "[{}]", s.name);
    }
}

#[test]
fn sequence() {
    for s in sections("sequence.txt") {
        let newer: bool = s.get("newer").parse().unwrap();
        assert_eq!(seq_newer(s.int("a"), s.int("b")), newer, "[{}]", s.name);
    }
}

#[test]
fn reject() {
    for s in sections("reject.txt") {
        let key = s.array("key");
        let expected = match s.get("reason") {
            "length" => Error::Length,
            "magic" => Error::Magic,
            "version" => Error::Version,
            "type" => Error::Type,
            "tag" => Error::Tag,
            other => panic!("[{}] unknown reason {other}", s.name),
        };
        let got = decode(
            &s.bytes("bytes"),
            &Psk::new(key),
            Some(&SessionKey::new(key)),
        );
        assert_eq!(got, Err(expected), "[{}]", s.name);
    }
}

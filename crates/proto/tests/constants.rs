//! Flag, button and battery bits against the tables in docs/protocol.md, and what keys and errors print.

use padwire_proto::{Error, Psk, SessionKey, Touch, battery, buttons, hello_flags, state_flags};

#[test]
fn bits_match_the_protocol_tables() {
    use hello_flags as h;
    assert_eq!(
        [h::MOTION, h::TOUCHPAD, h::RUMBLE, h::LIGHTBAR, h::ALL],
        [1, 2, 4, 8, 15]
    );
    use state_flags as s;
    assert_eq!([s::MOTION, s::TOUCH, s::BATTERY, s::ALL], [1, 2, 4, 7]);
    use buttons as b;
    let order = [
        b::CROSS,
        b::CIRCLE,
        b::SQUARE,
        b::TRIANGLE,
        b::L1,
        b::R1,
        b::L3,
        b::R3,
        b::SHARE,
        b::OPTIONS,
        b::PS,
        b::TOUCHPAD,
    ];
    for (bit, button) in order.into_iter().enumerate() {
        assert_eq!(button, 1 << bit, "button bit {bit}");
    }
    assert_eq!((battery::LEVEL_MASK, battery::CHARGING), (0x0f, 0x10));
    assert_eq!(Touch::DOWN, 0x80);
}

#[test]
fn keys_print_without_their_bytes() {
    assert_eq!(
        format!("{:?}", SessionKey::new([0xab; 32])),
        "SessionKey(..)"
    );
    assert_eq!(format!("{:?}", Psk::new([0xab; 32])), "Psk(..)");
}

#[test]
fn errors_say_what_failed() {
    assert_eq!(Error::Tag.to_string(), "bad tag");
    assert_eq!(Error::Hex.to_string(), "key is not 64 hex characters");
}

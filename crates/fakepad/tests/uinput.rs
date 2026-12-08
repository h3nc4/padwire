//! Runs against the kernel's uinput, so it needs `/dev/uinput`. Without it the test prints why and passes.
#![cfg(target_os = "linux")]

use padwire_fakepad::client::{Event, EventNode};
use padwire_fakepad::codes::*;
use padwire_fakepad::{Fakepad, FfKind, Motors, NAME, Options, PRODUCT, State, VENDOR};
use std::fs::OpenOptions;
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(2);

fn uinput_available() -> bool {
    match OpenOptions::new().write(true).open("/dev/uinput") {
        Ok(_) => true,
        Err(e) => {
            eprintln!("skipped: /dev/uinput: {e}");
            false
        }
    }
}

fn create() -> Fakepad {
    let mknod = std::env::var_os("PADWIRE_FAKEPAD_MKNOD").is_some();
    Fakepad::create(&Options {
        mknod,
        ..Options::default()
    })
    .expect("create fakepad")
}

#[test]
fn looks_like_a_ds4_and_records_rumble() {
    if !uinput_available() {
        return;
    }
    let mut pad = create();
    let paths = pad.paths();
    let node = EventNode::open(&paths.pad).expect("open pad node");
    assert_eq!(node.name().unwrap(), NAME);
    let id = node.id().unwrap();
    assert_eq!(
        (id.bustype, id.vendor, id.product),
        (BUS_BLUETOOTH, VENDOR, PRODUCT)
    );
    for key in [
        BTN_SOUTH, BTN_EAST, BTN_NORTH, BTN_WEST, BTN_TL, BTN_TR, BTN_SELECT, BTN_START, BTN_MODE,
        BTN_THUMBL, BTN_THUMBR,
    ] {
        assert!(node.has(Some(EV_KEY), key).unwrap(), "key {key:#x}");
    }
    for abs in [
        ABS_X, ABS_Y, ABS_Z, ABS_RX, ABS_RY, ABS_RZ, ABS_HAT0X, ABS_HAT0Y,
    ] {
        assert!(node.has(Some(EV_ABS), abs).unwrap(), "abs {abs:#x}");
    }
    assert!(node.has(Some(EV_FF), FF_RUMBLE).unwrap());

    let touchpad = EventNode::open(&paths.touchpad).expect("open touchpad node");
    assert_eq!(touchpad.name().unwrap(), format!("{NAME} Touchpad"));
    assert!(touchpad.has(None, INPUT_PROP_BUTTONPAD).unwrap());
    assert!(touchpad.has(Some(EV_KEY), BTN_LEFT).unwrap());
    let motion = EventNode::open(&paths.motion).expect("open motion node");
    assert_eq!(motion.name().unwrap(), format!("{NAME} Motion Sensors"));
    assert!(motion.has(None, INPUT_PROP_ACCELEROMETER).unwrap());
    assert!(motion.has(Some(EV_MSC), MSC_TIMESTAMP).unwrap());

    pad.apply(&State::NEUTRAL).unwrap();
    let pressed = State {
        buttons: 1,
        lx: 0,
        hat: 2,
        ..State::NEUTRAL
    };
    pad.apply(&pressed).unwrap();
    let frame = node.read_frame(WAIT).unwrap();
    let ev = |kind, code, value| Event { kind, code, value };
    assert_eq!(
        frame,
        vec![
            ev(EV_KEY, BTN_SOUTH, 1),
            ev(EV_ABS, ABS_X, 0),
            ev(EV_ABS, ABS_HAT0X, 1)
        ]
    );

    let feedback = pad.feedback();
    let effect = node.upload_rumble(0xc000, 0x4000, 500).unwrap();
    let upload = feedback.next(WAIT).expect("upload recorded");
    assert_eq!(
        upload.kind,
        FfKind::Upload {
            effect,
            strong: 0xc000,
            weak: 0x4000,
            length_ms: 500,
            delay_ms: 0
        }
    );
    node.play(effect, 1).unwrap();
    assert_eq!(
        feedback.next(WAIT).unwrap().kind,
        FfKind::Play { effect, count: 1 }
    );
    assert_eq!(
        feedback.motors(),
        Motors {
            strong: 0xc000,
            weak: 0x4000
        }
    );
    node.play(effect, 0).unwrap();
    assert_eq!(feedback.next(WAIT).unwrap().kind, FfKind::Stop { effect });
    assert_eq!(feedback.motors(), Motors::default());
    node.erase(effect).unwrap();
    // The kernel stops an effect again before erasing it.
    assert_eq!(feedback.next(WAIT).unwrap().kind, FfKind::Stop { effect });
    assert_eq!(feedback.next(WAIT).unwrap().kind, FfKind::Erase { effect });
}

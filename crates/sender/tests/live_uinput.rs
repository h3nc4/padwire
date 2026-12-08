//! Drives `PadLink` against a DS4-like pad and motion node made with uinput, with no touchpad node.
//! The phys starts with `padwire-`, which a udev rule tells libinput to ignore, so the host desktop never acts on them.
//! It needs `/dev/uinput` and `mknod`, so `scripts/test-sender-uinput.sh` runs it as root in a container.

#![cfg(target_os = "linux")]

use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use padwire_sender::map::code::*;
use padwire_sender::state::button;
use padwire_sender::sys::{self, EV_ABS, EV_FF, EV_KEY, EV_SYN, FF_RUMBLE, InputEvent, SYN_REPORT};
use padwire_sender::{Caps, Change, PadLink, PadState, Paths};
use padwire_time::FakeClock;

const PHYS: &str = "padwire-live-uinput";
const EV_UINPUT: u16 = 0x0101;
const UI_FF_UPLOAD: u16 = 1;
const UI_FF_ERASE: u16 = 2;
const FF_EFFECT_SIZE: usize = if cfg!(target_pointer_width = "64") {
    48
} else {
    44
};

const fn ioc(dir: u32, nr: u32, size: usize) -> u32 {
    (dir << 30) | ((size as u32) << 16) | ((b'U' as u32) << 8) | nr
}
const UI_DEV_CREATE: u32 = ioc(0, 1, 0);
const UI_DEV_DESTROY: u32 = ioc(0, 2, 0);
const UI_DEV_SETUP: u32 = ioc(1, 3, size_of::<UinputSetup>());
const UI_ABS_SETUP: u32 = ioc(1, 4, size_of::<UinputAbsSetup>());
const UI_SET_EVBIT: u32 = ioc(1, 100, 4);
const UI_SET_KEYBIT: u32 = ioc(1, 101, 4);
const UI_SET_ABSBIT: u32 = ioc(1, 103, 4);
const UI_SET_FFBIT: u32 = ioc(1, 107, 4);
const UI_SET_PHYS: u32 = ioc(1, 108, size_of::<*const u8>());
const UI_SET_PROPBIT: u32 = ioc(1, 110, 4);
const UI_GET_SYSNAME_64: u32 = ioc(2, 44, 64);
const UI_BEGIN_FF_UPLOAD: u32 = ioc(3, 200, size_of::<FfUpload>());
const UI_END_FF_UPLOAD: u32 = ioc(1, 201, size_of::<FfUpload>());
const UI_BEGIN_FF_ERASE: u32 = ioc(3, 202, size_of::<FfErase>());
const UI_END_FF_ERASE: u32 = ioc(1, 203, size_of::<FfErase>());

#[repr(C)]
struct UinputSetup {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
    name: [u8; 80],
    ff_effects_max: u32,
}

#[repr(C)]
struct UinputAbsSetup {
    code: u16,
    info: sys::AbsInfo,
}

/// `struct uinput_ff_upload`, whose two `ff_effect` members follow an 8-byte request id and return value.
#[repr(C, align(8))]
struct FfUpload([u8; 8 + 2 * FF_EFFECT_SIZE]);

#[repr(C)]
struct FfErase {
    request_id: u32,
    retval: i32,
    effect_id: u32,
}

fn ioctl<T>(f: &File, req: u32, arg: T) -> i32 {
    // SAFETY: each caller passes the argument type or pointer that its request number encodes.
    unsafe { libc::ioctl(f.as_raw_fd(), req as _, arg) }
}

fn check(ret: i32, what: &str) {
    assert!(ret >= 0, "{what}: {}", std::io::Error::last_os_error());
}

struct Spec {
    name: &'static str,
    props: &'static [i32],
    keys: &'static [u16],
    abs: &'static [(u16, i32, i32, i32)],
    centred: &'static [u16],
    ff: bool,
}

const PAD: Spec = Spec {
    name: "Wireless Controller",
    props: &[],
    keys: &[
        BTN_SOUTH, BTN_EAST, BTN_NORTH, BTN_WEST, BTN_TL, BTN_TR, BTN_TL2, BTN_TR2, BTN_SELECT,
        BTN_START, BTN_MODE, BTN_THUMBL, BTN_THUMBR,
    ],
    abs: &[
        (ABS_X, 0, 255, 0),
        (ABS_Y, 0, 255, 0),
        (ABS_Z, 0, 255, 0),
        (ABS_RX, 0, 255, 0),
        (ABS_RY, 0, 255, 0),
        (ABS_RZ, 0, 255, 0),
        (ABS_HAT0X, -1, 1, 0),
        (ABS_HAT0Y, -1, 1, 0),
    ],
    centred: &[ABS_X, ABS_Y, ABS_RX, ABS_RY],
    ff: true,
};

const MOTION: Spec = Spec {
    name: "Wireless Controller Motion Sensors",
    props: &[6],
    keys: &[],
    abs: &[
        (ABS_X, -32768, 32768, 8192),
        (ABS_Y, -32768, 32768, 8192),
        (ABS_Z, -32768, 32768, 8192),
        (ABS_RX, -2_097_152, 2_097_152, 1024),
        (ABS_RY, -2_097_152, 2_097_152, 1024),
        (ABS_RZ, -2_097_152, 2_097_152, 1024),
    ],
    centred: &[],
    ff: false,
};

/// A uinput device and the device file made for it under the test's own `/dev/input` stand-in.
struct Fake {
    file: File,
    node: PathBuf,
}

impl Fake {
    fn create(spec: &Spec, dev_dir: &Path) -> Fake {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open("/dev/uinput")
            .expect("open /dev/uinput");
        if !spec.keys.is_empty() {
            check(ioctl(&file, UI_SET_EVBIT, i32::from(EV_KEY)), "evbit key");
        }
        for &k in spec.keys {
            check(ioctl(&file, UI_SET_KEYBIT, i32::from(k)), "keybit");
        }
        check(ioctl(&file, UI_SET_EVBIT, i32::from(EV_ABS)), "evbit abs");
        for &(code, minimum, maximum, resolution) in spec.abs {
            check(ioctl(&file, UI_SET_ABSBIT, i32::from(code)), "absbit");
            let setup = UinputAbsSetup {
                code,
                info: sys::AbsInfo {
                    value: if spec.centred.contains(&code) {
                        (minimum + maximum + 1) / 2
                    } else {
                        0
                    },
                    minimum,
                    maximum,
                    resolution,
                    ..sys::AbsInfo::default()
                },
            };
            check(
                ioctl(&file, UI_ABS_SETUP, &setup as *const UinputAbsSetup),
                "abs setup",
            );
        }
        if spec.ff {
            check(ioctl(&file, UI_SET_EVBIT, i32::from(EV_FF)), "evbit ff");
            check(ioctl(&file, UI_SET_FFBIT, i32::from(FF_RUMBLE)), "ffbit");
        }
        for &p in spec.props {
            check(ioctl(&file, UI_SET_PROPBIT, p), "propbit");
        }
        let phys = CString::new(PHYS).unwrap();
        check(ioctl(&file, UI_SET_PHYS, phys.as_ptr()), "phys");
        let mut setup = UinputSetup {
            bustype: 0x05,
            vendor: 0x054c,
            product: 0x09cc,
            version: 0x8100,
            name: [0; 80],
            ff_effects_max: if spec.ff { 16 } else { 0 },
        };
        setup.name[..spec.name.len()].copy_from_slice(spec.name.as_bytes());
        check(
            ioctl(&file, UI_DEV_SETUP, &setup as *const UinputSetup),
            "dev setup",
        );
        check(ioctl(&file, UI_DEV_CREATE, 0), "dev create");

        let mut name = [0u8; 64];
        check(
            ioctl(&file, UI_GET_SYSNAME_64, name.as_mut_ptr()),
            "sysname",
        );
        let len = name.iter().position(|&b| b == 0).unwrap_or(name.len());
        let input = Path::new("/sys/devices/virtual/input")
            .join(std::str::from_utf8(&name[..len]).unwrap());
        let event = fs::read_dir(&input)
            .unwrap()
            .flatten()
            .find(|e| e.file_name().to_string_lossy().starts_with("event"))
            .expect("evdev node in sysfs");
        let dev = fs::read_to_string(event.path().join("dev")).unwrap();
        let (major, minor) = dev.trim().split_once(':').unwrap();
        let (major, minor): (u64, u64) = (major.parse().unwrap(), minor.parse().unwrap());
        let rdev = ((major & 0xffff_f000) << 32)
            | ((major & 0xfff) << 8)
            | ((minor & 0xffff_ff00) << 12)
            | (minor & 0xff);
        let node = dev_dir.join(event.file_name());
        let path = CString::new(node.to_str().unwrap()).unwrap();
        // SAFETY: the path is a valid C string and mknod reads nothing else from memory.
        check(
            unsafe { libc::mknod(path.as_ptr(), libc::S_IFCHR | 0o600, rdev as libc::dev_t) },
            "mknod",
        );
        Fake { file, node }
    }

    fn emit(&self, events: &[(u16, u16, i32)]) {
        for &(kind, code, value) in events {
            sys::write_event(self.file.as_fd(), InputEvent::new(kind, code, value)).unwrap();
        }
        sys::write_event(self.file.as_fd(), InputEvent::new(EV_SYN, SYN_REPORT, 0)).unwrap();
    }

    fn destroy(self) {
        check(ioctl(&self.file, UI_DEV_DESTROY, 0), "dev destroy");
        let _ = fs::remove_file(&self.node);
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Seen {
    Upload { strong: u16, weak: u16 },
    Play(i32),
    Erase,
}

/// Answers the pad's force feedback requests the way a driver would, reporting each one on a channel.
struct Feeder {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    seen: Receiver<Seen>,
}

impl Feeder {
    fn start(pad: &Fake) -> Feeder {
        let file = pad.file.try_clone().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, seen) = mpsc::channel();
        let flag = stop.clone();
        let thread = thread::spawn(move || serve(&file, &flag, &tx));
        Feeder {
            stop,
            thread: Some(thread),
            seen,
        }
    }

    fn next(&self) -> Seen {
        self.seen
            .recv_timeout(Duration::from_secs(5))
            .expect("feedback request")
    }

    fn finish(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().unwrap();
    }
}

fn serve(file: &File, stop: &AtomicBool, tx: &Sender<Seen>) {
    let mut events = Vec::new();
    while !stop.load(Ordering::Relaxed) {
        sys::poll(&[file.as_fd()], 20).unwrap();
        events.clear();
        if sys::read_events(file.as_fd(), &mut events).is_err() {
            return;
        }
        for ev in &events {
            match (ev.kind, ev.code) {
                (EV_UINPUT, UI_FF_UPLOAD) => {
                    let mut up = FfUpload([0; 8 + 2 * FF_EFFECT_SIZE]);
                    up.0[..4].copy_from_slice(&(ev.value as u32).to_le_bytes());
                    check(
                        ioctl(file, UI_BEGIN_FF_UPLOAD, up.0.as_mut_ptr()),
                        "begin upload",
                    );
                    let word = |at: usize| u16::from_le_bytes([up.0[8 + at], up.0[9 + at]]);
                    let _ = tx.send(Seen::Upload {
                        strong: word(16),
                        weak: word(18),
                    });
                    up.0[4..8].copy_from_slice(&0i32.to_le_bytes());
                    check(ioctl(file, UI_END_FF_UPLOAD, up.0.as_ptr()), "end upload");
                }
                (EV_UINPUT, UI_FF_ERASE) => {
                    let mut erase = FfErase {
                        request_id: ev.value as u32,
                        retval: 0,
                        effect_id: 0,
                    };
                    check(
                        ioctl(file, UI_BEGIN_FF_ERASE, &mut erase as *mut FfErase),
                        "begin erase",
                    );
                    erase.retval = 0;
                    check(
                        ioctl(file, UI_END_FF_ERASE, &erase as *const FfErase),
                        "end erase",
                    );
                    let _ = tx.send(Seen::Erase);
                }
                (EV_FF, _) => {
                    let _ = tx.send(Seen::Play(ev.value));
                }
                _ => {}
            }
        }
    }
}

fn frames(changes: &[Change]) -> usize {
    changes.iter().filter(|c| **c == Change::Frame).count()
}

#[test]
#[ignore = "needs /dev/uinput and mknod, run by scripts/test-sender-uinput.sh"]
fn live_uinput_ds4() {
    let dev_dir = std::env::temp_dir().join(format!("padwire-live-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dev_dir);
    fs::create_dir_all(&dev_dir).unwrap();
    let paths = Paths {
        sys: "/sys".into(),
        dev_input: dev_dir.clone(),
    };
    let clock = FakeClock::default();

    let pad = Fake::create(&PAD, &dev_dir);
    let motion = Fake::create(&MOTION, &dev_dir);
    let feeder = Feeder::start(&pad);
    pad.emit(&[(EV_KEY, BTN_EAST, 1)]);

    let mut link = PadLink::new(paths, &clock);
    let caps = Caps {
        motion: true,
        touchpad: false,
        rumble: true,
        lightbar: false,
    };
    assert_eq!(link.service(), [Change::Connected(caps)]);
    assert_eq!(
        link.state().buttons,
        button::CIRCLE,
        "a button held before opening is read back"
    );

    pad.emit(&[
        (EV_KEY, BTN_EAST, 0),
        (EV_KEY, BTN_SOUTH, 1),
        (EV_ABS, ABS_X, 0),
        (EV_ABS, ABS_HAT0X, 1),
    ]);
    motion.emit(&[(EV_ABS, ABS_Y, 8192), (EV_ABS, ABS_RX, 102_400)]);
    assert_eq!(frames(&link.service()), 1);
    let s = link.state();
    assert_eq!(s.buttons, button::CROSS);
    assert_eq!((s.sticks, s.hat), ([0, 128, 128, 128], 2));
    assert_eq!((s.accel, s.gyro), (Some([0, 8192, 0]), Some([1600, 0, 0])));
    assert!(s.touches.is_none());
    assert_eq!(s.flags(), 0b001);

    link.feedback(200, 100, [1, 2, 3], Duration::from_millis(150))
        .unwrap();
    assert_eq!(
        feeder.next(),
        Seen::Upload {
            strong: 200 * 257,
            weak: 100 * 257
        }
    );
    assert_eq!(feeder.next(), Seen::Play(1));
    link.feedback(255, 0, [1, 2, 3], Duration::from_millis(150))
        .unwrap();
    assert_eq!(
        feeder.next(),
        Seen::Upload {
            strong: 255 * 257,
            weak: 0
        }
    );
    clock.advance(Duration::from_millis(149));
    link.service();
    clock.advance(Duration::from_millis(1));
    link.service();
    assert_eq!(
        feeder.next(),
        Seen::Play(0),
        "rumble stops when its time to live runs out"
    );

    pad.destroy();
    motion.destroy();
    assert_eq!(link.service(), [Change::Disconnected]);
    assert_eq!(link.state(), PadState::NEUTRAL);
    feeder.finish();

    let pad = Fake::create(&PAD, &dev_dir);
    let feeder = Feeder::start(&pad);
    assert!(
        link.service().is_empty(),
        "no rescan before a second has passed"
    );
    clock.advance(Duration::from_secs(1));
    let caps = Caps {
        motion: false,
        ..caps
    };
    assert_eq!(link.service(), [Change::Connected(caps)]);
    pad.emit(&[(EV_KEY, BTN_SOUTH, 1), (EV_ABS, ABS_RZ, 255)]);
    assert_eq!(frames(&link.service()), 1);
    assert_eq!(
        (link.state().buttons, link.state().r2),
        (button::CROSS, 255)
    );
    assert_eq!(link.state().flags(), 0);

    link.feedback(10, 10, [0, 0, 0], Duration::from_secs(1))
        .unwrap();
    assert_eq!(
        feeder.next(),
        Seen::Upload {
            strong: 2570,
            weak: 2570
        }
    );
    assert_eq!(feeder.next(), Seen::Play(1));
    drop(link);
    assert_eq!(feeder.next(), Seen::Play(0));
    assert_eq!(feeder.next(), Seen::Erase);
    pad.destroy();
    feeder.finish();
    fs::remove_dir_all(&dev_dir).unwrap();
}

fn drain(f: &File) -> Vec<InputEvent> {
    let mut out = Vec::new();
    sys::read_events(f.as_fd(), &mut out).unwrap();
    out
}

#[test]
#[ignore = "needs /dev/uinput and mknod, run by scripts/test-sender-uinput.sh"]
fn live_uinput_grab_starves_other_readers() {
    let dev_dir = std::env::temp_dir().join(format!("padwire-grab-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dev_dir);
    fs::create_dir_all(&dev_dir).unwrap();
    let clock = FakeClock::default();
    let pad = Fake::create(&PAD, &dev_dir);
    let other = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&pad.node)
        .unwrap();
    let mut link = PadLink::new(
        Paths {
            sys: "/sys".into(),
            dev_input: dev_dir.clone(),
        },
        &clock,
    );
    assert!(matches!(link.service()[..], [Change::Connected(_)]));

    link.set_grab(true).unwrap();
    pad.emit(&[(EV_KEY, BTN_SOUTH, 1)]);
    assert_eq!(frames(&link.service()), 1);
    assert_eq!(link.state().buttons, button::CROSS);
    assert!(drain(&other).is_empty(), "a grab starves the other reader");

    link.set_grab(false).unwrap();
    pad.emit(&[(EV_KEY, BTN_SOUTH, 0)]);
    assert_eq!(frames(&link.service()), 1);
    let seen: Vec<(u16, u16, i32)> = drain(&other)
        .iter()
        .map(|e| (e.kind, e.code, e.value))
        .collect();
    assert_eq!(
        seen,
        [(EV_KEY, BTN_SOUTH, 0), (EV_SYN, SYN_REPORT, 0)],
        "a release hands events back"
    );

    link.set_grab(true).unwrap();
    drop(link);
    pad.emit(&[(EV_KEY, BTN_EAST, 1)]);
    assert_eq!(
        drain(&other).len(),
        2,
        "closing the grabbing fd releases the grab"
    );
    pad.destroy();
    fs::remove_dir_all(&dev_dir).unwrap();
}

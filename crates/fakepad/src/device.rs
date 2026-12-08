//! A DS4's pad, touchpad and motion nodes on uinput, as hid-playstation registers them, and the thread that answers force feedback.

use crate::feedback::{Feedback, FfEvent, FfKind};
use crate::state::{
    self, ACCEL_RANGE, ACCEL_RES_PER_G, GYRO_RANGE, GYRO_RES_PER_DEG_S, Node, State, TOUCH_MAX_X,
    TOUCH_MAX_Y,
};
use crate::sys::*;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const VENDOR: u16 = 0x054c;
pub const PRODUCT: u16 = 0x09cc;
pub const VERSION: u16 = 0x8100;
pub const NAME: &str = "Sony Interactive Entertainment Wireless Controller";
const FF_EFFECTS_MAX: u32 = 16;

#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Creates the `/dev/input/eventN` nodes when devtmpfs is absent, as in a container given only `/dev/uinput`.
    pub mknod: bool,
    pub phys: Option<String>,
}

/// The `/dev/input` paths of the three nodes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    pub pad: PathBuf,
    pub touchpad: PathBuf,
    pub motion: PathBuf,
}

struct Uinput {
    file: File,
    event: PathBuf,
}

impl Uinput {
    fn fd(&self) -> BorrowedFd<'_> {
        self.file.as_fd()
    }
}

impl Drop for Uinput {
    fn drop(&mut self) {
        let _ = ioctl_none(self.fd(), UI_DEV_DESTROY);
    }
}

/// A DS4 on uinput. Dropping it destroys the nodes.
pub struct Fakepad {
    pad: Arc<Uinput>,
    touchpad: Uinput,
    motion: Uinput,
    prev: Option<State>,
    start_us: u64,
    feedback: Feedback,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Fakepad {
    pub fn create(options: &Options) -> io::Result<Self> {
        let phys = options
            .phys
            .clone()
            .unwrap_or_else(|| format!("padwire-fakepad/{}", std::process::id()));
        let pad = Arc::new(create_node(&pad_spec(), &phys, options.mknod)?);
        let touchpad = create_node(&touchpad_spec(), &phys, options.mknod)?;
        let motion = create_node(&motion_spec(), &phys, options.mknod)?;
        let feedback = Feedback::default();
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (pad, feedback, stop) = (pad.clone(), feedback.clone(), stop.clone());
            std::thread::Builder::new()
                .name("fakepad-ff".into())
                .spawn(move || serve_ff(&pad, &feedback, &stop))?
        };
        Ok(Self {
            pad,
            touchpad,
            motion,
            prev: None,
            start_us: monotonic_us(),
            feedback,
            stop,
            thread: Some(thread),
        })
    }

    pub fn paths(&self) -> Paths {
        Paths {
            pad: self.pad.event.clone(),
            touchpad: self.touchpad.event.clone(),
            motion: self.motion.event.clone(),
        }
    }

    pub fn feedback(&self) -> Feedback {
        self.feedback.clone()
    }

    /// Moves the nodes to `state`, writing only what changed since the last call.
    pub fn apply(&mut self, state: &State) -> io::Result<()> {
        let timestamp = (monotonic_us() - self.start_us) as u32;
        let events = state::events(self.prev.as_ref(), state, timestamp);
        for (node, uinput) in [
            (Node::Pad, &*self.pad),
            (Node::Touchpad, &self.touchpad),
            (Node::Motion, &self.motion),
        ] {
            let batch: Vec<libc::input_event> = events
                .iter()
                .filter(|e| e.node == node)
                .map(|e| input_event(e.kind, e.code, e.value))
                .collect();
            if !batch.is_empty() {
                write_events(uinput.fd(), &batch)?;
            }
        }
        self.prev = Some(*state);
        Ok(())
    }
}

impl Drop for Fakepad {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Spec {
    name: String,
    keys: Vec<u16>,
    abs: Vec<(u16, AbsInfo)>,
    msc: Vec<u16>,
    ff: Vec<u16>,
    props: Vec<u16>,
}

fn abs(minimum: i32, maximum: i32, value: i32, resolution: i32) -> AbsInfo {
    AbsInfo {
        value,
        minimum,
        maximum,
        resolution,
        ..AbsInfo::default()
    }
}

fn pad_spec() -> Spec {
    let stick = abs(0, 255, 128, 0);
    let trigger = abs(0, 255, 0, 0);
    let hat = abs(-1, 1, 0, 0);
    Spec {
        name: NAME.into(),
        keys: vec![
            BTN_SOUTH, BTN_EAST, BTN_NORTH, BTN_WEST, BTN_TL, BTN_TR, BTN_TL2, BTN_TR2, BTN_SELECT,
            BTN_START, BTN_MODE, BTN_THUMBL, BTN_THUMBR,
        ],
        abs: vec![
            (ABS_X, stick),
            (ABS_Y, stick),
            (ABS_Z, trigger),
            (ABS_RX, stick),
            (ABS_RY, stick),
            (ABS_RZ, trigger),
            (ABS_HAT0X, hat),
            (ABS_HAT0Y, hat),
        ],
        msc: vec![],
        ff: vec![FF_RUMBLE],
        props: vec![],
    }
}

fn touchpad_spec() -> Spec {
    let x = abs(0, TOUCH_MAX_X.into(), 0, 44);
    let y = abs(0, TOUCH_MAX_Y.into(), 0, 44);
    Spec {
        name: format!("{NAME} Touchpad"),
        keys: vec![BTN_LEFT, BTN_TOUCH, BTN_TOOL_FINGER, BTN_TOOL_DOUBLETAP],
        abs: vec![
            (ABS_X, x),
            (ABS_Y, y),
            (ABS_MT_SLOT, abs(0, 1, 0, 0)),
            (ABS_MT_POSITION_X, x),
            (ABS_MT_POSITION_Y, y),
            (ABS_MT_TRACKING_ID, abs(-1, 0xffff, 0, 0)),
        ],
        msc: vec![],
        ff: vec![],
        props: vec![INPUT_PROP_POINTER, INPUT_PROP_BUTTONPAD],
    }
}

fn motion_spec() -> Spec {
    let accel = abs(-ACCEL_RANGE, ACCEL_RANGE, 0, ACCEL_RES_PER_G);
    let gyro = abs(-GYRO_RANGE, GYRO_RANGE, 0, GYRO_RES_PER_DEG_S);
    Spec {
        name: format!("{NAME} Motion Sensors"),
        keys: vec![],
        abs: vec![
            (ABS_X, accel),
            (ABS_Y, accel),
            (ABS_Z, accel),
            (ABS_RX, gyro),
            (ABS_RY, gyro),
            (ABS_RZ, gyro),
        ],
        msc: vec![MSC_TIMESTAMP],
        ff: vec![],
        props: vec![INPUT_PROP_ACCELEROMETER],
    }
}

fn create_node(spec: &Spec, phys: &str, mknod: bool) -> io::Result<Uinput> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open("/dev/uinput")?;
    let fd = file.as_fd();
    let bit = |request, code: u16| ioctl_int(fd, request, code.into());

    if !spec.keys.is_empty() {
        bit(UI_SET_EVBIT, EV_KEY)?;
    }
    for key in &spec.keys {
        bit(UI_SET_KEYBIT, *key)?;
    }
    bit(UI_SET_EVBIT, EV_ABS)?;
    for (code, info) in &spec.abs {
        bit(UI_SET_ABSBIT, *code)?;
        let mut setup = UinputAbsSetup {
            code: *code,
            absinfo: *info,
        };
        // SAFETY: UI_ABS_SETUP reads one uinput_abs_setup, which `setup` is.
        unsafe { ioctl_ptr(fd, UI_ABS_SETUP, &mut setup)? };
    }
    if !spec.msc.is_empty() {
        bit(UI_SET_EVBIT, EV_MSC)?;
    }
    for code in &spec.msc {
        bit(UI_SET_MSCBIT, *code)?;
    }
    if !spec.ff.is_empty() {
        bit(UI_SET_EVBIT, EV_FF)?;
    }
    for code in &spec.ff {
        bit(UI_SET_FFBIT, *code)?;
    }
    for prop in &spec.props {
        bit(UI_SET_PROPBIT, *prop)?;
    }
    let phys = CString::new(phys).map_err(|_| io::Error::other("phys contains a NUL"))?;
    // SAFETY: UI_SET_PHYS copies a string ending in NUL from the pointer, and `phys` lives across the call.
    unsafe { ioctl_ptr(fd, UI_SET_PHYS, phys.as_ptr().cast_mut())? };

    let mut setup = UinputSetup {
        id: InputId {
            bustype: BUS_BLUETOOTH,
            vendor: VENDOR,
            product: PRODUCT,
            version: VERSION,
        },
        name: [0; 80],
        ff_effects_max: if spec.ff.is_empty() {
            0
        } else {
            FF_EFFECTS_MAX
        },
    };
    setup.name[..spec.name.len()].copy_from_slice(spec.name.as_bytes());
    // SAFETY: UI_DEV_SETUP reads one uinput_setup, which `setup` is.
    unsafe { ioctl_ptr(fd, UI_DEV_SETUP, &mut setup)? };
    ioctl_none(fd, UI_DEV_CREATE)?;

    let mut sysname = [0u8; 64];
    // SAFETY: UI_GET_SYSNAME writes at most the length encoded in the request, which is the buffer's.
    unsafe { ioctl_ptr(fd, ui_get_sysname(sysname.len()), sysname.as_mut_ptr())? };
    let end = sysname
        .iter()
        .position(|b| *b == 0)
        .unwrap_or(sysname.len());
    let sysname = String::from_utf8_lossy(&sysname[..end]).into_owned();
    let event = event_node(&sysname, mknod)?;
    Ok(Uinput { file, event })
}

/// Finds the evdev child of `/sys/devices/virtual/input/<sysname>`, which appears once evdev binds.
fn event_node(sysname: &str, mknod: bool) -> io::Result<PathBuf> {
    let dir = Path::new("/sys/devices/virtual/input").join(sysname);
    let deadline = Instant::now() + Duration::from_secs(2);
    let name = loop {
        let found = fs::read_dir(&dir)?
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .find(|n| n.starts_with("event"));
        if let Some(name) = found {
            break name;
        }
        if Instant::now() > deadline {
            return Err(io::Error::other(format!(
                "{} has no event node",
                dir.display()
            )));
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let path = Path::new("/dev/input").join(&name);
    if mknod && !path.exists() {
        let dev = fs::read_to_string(dir.join(&name).join("dev"))?;
        let (major, minor) = dev
            .trim()
            .split_once(':')
            .and_then(|(a, b)| Some((a.parse::<u32>().ok()?, b.parse::<u32>().ok()?)))
            .ok_or_else(|| io::Error::other(format!("cannot parse device number `{dev}`")))?;
        fs::create_dir_all("/dev/input")?;
        let cpath = CString::new(path.as_os_str().as_encoded_bytes()).map_err(io::Error::other)?;
        // SAFETY: `cpath` ends in a NUL and lives across the call.
        let ret = unsafe {
            libc::mknod(
                cpath.as_ptr(),
                libc::S_IFCHR | 0o660,
                libc::makedev(major, minor),
            )
        };
        if ret < 0 {
            return Err(io::Error::last_os_error());
        }
    } else if mknod && !fs::metadata(&path)?.file_type().is_char_device() {
        return Err(io::Error::other(format!(
            "{} is not a character device",
            path.display()
        )));
    }
    Ok(path)
}

/// Answers uploads and erases, which block the client until answered, and records plays.
fn serve_ff(pad: &Uinput, feedback: &Feedback, stop: &AtomicBool) {
    let fd = pad.fd();
    let mut buf = [input_event(0, 0, 0); 32];
    while !stop.load(Ordering::Relaxed) {
        match poll_in(fd, 50) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(_) => return,
        }
        let n = match read_events(fd, &mut buf) {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
            Err(_) => return,
        };
        for event in &buf[..n] {
            let kind = match (event.type_, event.code) {
                (EV_UINPUT, UI_FF_UPLOAD) => upload(fd, event.value as u32),
                (EV_UINPUT, UI_FF_ERASE) => erase(fd, event.value as u32),
                (EV_FF, FF_GAIN) => Some(FfKind::Gain { value: event.value }),
                (EV_FF, code) if code <= FF_MAX => {
                    let effect = code as i16;
                    Some(match event.value {
                        0 => FfKind::Stop { effect },
                        count => FfKind::Play { effect, count },
                    })
                }
                _ => None,
            };
            if let Some(kind) = kind {
                feedback.record(FfEvent {
                    t_us: monotonic_us(),
                    kind,
                });
            }
        }
    }
}

fn upload(fd: BorrowedFd<'_>, request_id: u32) -> Option<FfKind> {
    let mut up = UinputFfUpload {
        request_id,
        retval: 0,
        effect: FfEffect::zeroed(),
        old: FfEffect::zeroed(),
    };
    // SAFETY: UI_BEGIN_FF_UPLOAD reads and writes one uinput_ff_upload, which `up` is.
    unsafe { ioctl_ptr(fd, UI_BEGIN_FF_UPLOAD, &mut up) }.ok()?;
    let effect = up.effect;
    let kind = (effect.kind == FF_RUMBLE).then(|| {
        // SAFETY: the kernel filled the union as a rumble effect, since the type says FF_RUMBLE.
        let rumble = unsafe { effect.u.rumble };
        FfKind::Upload {
            effect: effect.id,
            strong: rumble.strong_magnitude,
            weak: rumble.weak_magnitude,
            length_ms: effect.replay.length,
            delay_ms: effect.replay.delay,
        }
    });
    up.retval = if kind.is_some() { 0 } else { -libc::EINVAL };
    // SAFETY: UI_END_FF_UPLOAD reads one uinput_ff_upload, which `up` is.
    unsafe { ioctl_ptr(fd, UI_END_FF_UPLOAD, &mut up) }.ok()?;
    kind
}

fn erase(fd: BorrowedFd<'_>, request_id: u32) -> Option<FfKind> {
    let mut er = UinputFfErase {
        request_id,
        ..UinputFfErase::default()
    };
    // SAFETY: UI_BEGIN_FF_ERASE reads and writes one uinput_ff_erase, which `er` is.
    unsafe { ioctl_ptr(fd, UI_BEGIN_FF_ERASE, &mut er) }.ok()?;
    er.retval = 0;
    // SAFETY: UI_END_FF_ERASE reads one uinput_ff_erase, which `er` is.
    unsafe { ioctl_ptr(fd, UI_END_FF_ERASE, &mut er) }.ok()?;
    Some(FfKind::Erase {
        effect: er.effect_id as i16,
    })
}

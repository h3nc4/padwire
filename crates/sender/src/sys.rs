//! Raw evdev ABI: event and force feedback structs, ioctl numbers and the calls that use them.

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, BorrowedFd};
use std::time::Duration;

pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_ABS: u16 = 0x03;
pub const EV_MSC: u16 = 0x04;
pub const EV_FF: u16 = 0x15;
pub const EV_MAX: usize = 0x1f;

pub const SYN_REPORT: u16 = 0;
pub const SYN_DROPPED: u16 = 3;

pub const KEY_MAX: usize = 0x2ff;
pub const ABS_MAX: usize = 0x3f;
pub const FF_MAX: usize = 0x7f;
pub const FF_RUMBLE: u16 = 0x50;

/// The kernel's `struct input_event`, whose time fields are `long` even where libc's `time_t` is 64-bit.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputEvent {
    pub sec: libc::c_ulong,
    pub usec: libc::c_ulong,
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

impl InputEvent {
    pub fn new(kind: u16, code: u16, value: i32) -> Self {
        Self {
            kind,
            code,
            value,
            ..Self::default()
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AbsInfo {
    pub value: i32,
    pub minimum: i32,
    pub maximum: i32,
    pub fuzz: i32,
    pub flat: i32,
    pub resolution: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FfReplay {
    length: u16,
    delay: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FfTrigger {
    button: u16,
    interval: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FfRumble {
    strong: u16,
    weak: u16,
}

/// `struct ff_periodic_effect`, the largest union member, whose pointer sets the union's size and alignment.
#[repr(C)]
#[derive(Clone, Copy)]
struct FfPeriodic {
    waveform: u16,
    period: u16,
    magnitude: i16,
    offset: i16,
    phase: u16,
    envelope: [u16; 4],
    custom_len: u32,
    custom_data: *mut i16,
}

#[repr(C)]
#[derive(Clone, Copy)]
union FfUnion {
    rumble: FfRumble,
    periodic: FfPeriodic,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FfEffect {
    kind: u16,
    id: i16,
    direction: u16,
    trigger: FfTrigger,
    replay: FfReplay,
    u: FfUnion,
}

const _: () = assert!(size_of::<InputEvent>() == 2 * size_of::<libc::c_ulong>() + 8);
const _: () = assert!(
    size_of::<FfEffect>()
        == if cfg!(target_pointer_width = "64") {
            48
        } else {
            44
        }
);

const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;

const fn ioc(dir: u32, nr: u32, size: usize) -> u32 {
    (dir << 30) | ((size as u32) << 16) | ((b'E' as u32) << 8) | nr
}

const fn eviocgbit(ev: usize, len: usize) -> u32 {
    ioc(IOC_READ, 0x20 + ev as u32, len)
}

const fn eviocgabs(abs: u16) -> u32 {
    ioc(IOC_READ, 0x40 + abs as u32, size_of::<AbsInfo>())
}

const EVIOCGKEY_LEN: usize = KEY_MAX / 8 + 1;
const EVIOCGKEY: u32 = ioc(IOC_READ, 0x18, EVIOCGKEY_LEN);
const EVIOCSFF: u32 = ioc(IOC_WRITE, 0x80, size_of::<FfEffect>());
const EVIOCRMFF: u32 = ioc(IOC_WRITE, 0x81, size_of::<libc::c_int>());
const EVIOCGRAB: u32 = ioc(IOC_WRITE, 0x90, size_of::<libc::c_int>());

fn check(ret: libc::c_int) -> io::Result<libc::c_int> {
    if ret < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(ret)
    }
}

/// A bit set as the kernel returns it from `EVIOCGBIT` and `EVIOCGKEY`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bits(pub Vec<u8>);

impl Bits {
    pub fn has(&self, bit: usize) -> bool {
        self.0
            .get(bit / 8)
            .is_some_and(|b| b & (1 << (bit % 8)) != 0)
    }
}

/// Reads the event codes a node supports for `ev`, or the event types themselves for `ev == 0`.
pub fn event_bits(fd: BorrowedFd<'_>, ev: u16, max: usize) -> io::Result<Bits> {
    let mut buf = vec![0u8; max / 8 + 1];
    // SAFETY: the buffer is as long as the length encoded in the request.
    check(unsafe {
        libc::ioctl(
            fd.as_raw_fd(),
            eviocgbit(ev as usize, buf.len()) as _,
            buf.as_mut_ptr(),
        )
    })?;
    Ok(Bits(buf))
}

pub fn types(fd: BorrowedFd<'_>) -> io::Result<Bits> {
    event_bits(fd, 0, EV_MAX)
}

pub fn keys_down(fd: BorrowedFd<'_>) -> io::Result<Bits> {
    let mut buf = vec![0u8; EVIOCGKEY_LEN];
    // SAFETY: the buffer is as long as the length encoded in EVIOCGKEY.
    check(unsafe { libc::ioctl(fd.as_raw_fd(), EVIOCGKEY as _, buf.as_mut_ptr()) })?;
    Ok(Bits(buf))
}

pub fn abs_info(fd: BorrowedFd<'_>, abs: u16) -> io::Result<AbsInfo> {
    let mut info = AbsInfo::default();
    // SAFETY: EVIOCGABS writes one input_absinfo, which AbsInfo mirrors.
    check(unsafe {
        libc::ioctl(
            fd.as_raw_fd(),
            eviocgabs(abs) as _,
            &mut info as *mut AbsInfo,
        )
    })?;
    Ok(info)
}

/// Uploads a rumble effect, or updates it in place when `id` is an earlier upload's id, and returns its id.
pub fn upload_rumble(fd: BorrowedFd<'_>, id: i16, strong: u16, weak: u16) -> io::Result<i16> {
    let mut effect = FfEffect {
        kind: FF_RUMBLE,
        id,
        direction: 0,
        trigger: FfTrigger::default(),
        replay: FfReplay::default(),
        u: FfUnion {
            rumble: FfRumble { strong, weak },
        },
    };
    // SAFETY: EVIOCSFF reads and writes back one ff_effect, which FfEffect mirrors for this target.
    check(unsafe { libc::ioctl(fd.as_raw_fd(), EVIOCSFF as _, &mut effect as *mut FfEffect) })?;
    Ok(effect.id)
}

pub fn erase_effect(fd: BorrowedFd<'_>, id: i16) -> io::Result<()> {
    // SAFETY: EVIOCRMFF takes the effect id by value and dereferences nothing.
    check(unsafe { libc::ioctl(fd.as_raw_fd(), EVIOCRMFF as _, libc::c_int::from(id)) })?;
    Ok(())
}

/// Takes or releases the node's exclusive grab, which routes its events to this fd alone.
pub fn grab(fd: BorrowedFd<'_>, on: bool) -> io::Result<()> {
    // SAFETY: EVIOCGRAB takes an int by value and dereferences nothing.
    check(unsafe { libc::ioctl(fd.as_raw_fd(), EVIOCGRAB as _, libc::c_int::from(on)) })?;
    Ok(())
}

/// Reads as many whole events as are queued, returning an empty vector when none are.
pub fn read_events(fd: BorrowedFd<'_>, out: &mut Vec<InputEvent>) -> io::Result<()> {
    let mut buf = [InputEvent::default(); 64];
    loop {
        // SAFETY: the buffer holds 64 InputEvents and the kernel writes only whole events into it.
        let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), size_of_val(&buf)) };
        if n < 0 {
            let err = io::Error::last_os_error();
            return match err.kind() {
                io::ErrorKind::WouldBlock => Ok(()),
                io::ErrorKind::Interrupted => continue,
                _ => Err(err),
            };
        }
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let count = n as usize / size_of::<InputEvent>();
        out.extend_from_slice(&buf[..count]);
        if count < buf.len() {
            return Ok(());
        }
    }
}

pub fn write_event(fd: BorrowedFd<'_>, event: InputEvent) -> io::Result<()> {
    // SAFETY: the pointer covers exactly one InputEvent that lives across the call.
    let n = unsafe {
        libc::write(
            fd.as_raw_fd(),
            (&event as *const InputEvent).cast(),
            size_of::<InputEvent>(),
        )
    };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Waits until one of `fds` is readable or has failed, or until `timeout_ms` passes, and returns each fd's revents.
pub fn poll(fds: &[BorrowedFd<'_>], timeout_ms: i32) -> io::Result<Vec<i16>> {
    let mut pfds: Vec<libc::pollfd> = fds
        .iter()
        .map(|fd| libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    loop {
        // SAFETY: the pointer and length describe the pollfd vector, which stays alive across the call.
        let ret = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, timeout_ms) };
        if ret >= 0 {
            return Ok(pfds.iter().map(|p| p.revents).collect());
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

/// Like [`poll`] with microsecond precision, so a 4 ms send interval is not rounded to 5 ms.
pub fn poll_for(fds: &[BorrowedFd<'_>], timeout: Duration) -> io::Result<Vec<i16>> {
    let mut pfds: Vec<libc::pollfd> = fds
        .iter()
        .map(|fd| libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    let ts = libc::timespec {
        tv_sec: timeout.as_secs().min(i32::MAX as u64) as _,
        tv_nsec: timeout.subsec_nanos() as _,
    };
    // SAFETY: the pollfd vector and the timespec outlive the call, and a null signal mask is allowed.
    let ret = unsafe {
        libc::ppoll(
            pfds.as_mut_ptr(),
            pfds.len() as libc::nfds_t,
            &raw const ts,
            std::ptr::null(),
        )
    };
    if ret < 0 {
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
    Ok(pfds.iter().map(|p| p.revents).collect())
}

/// Forks and returns the child's pid in the parent. The child gets its own session with stdio on `/dev/null`.
pub fn detach() -> io::Result<Option<libc::pid_t>> {
    let null = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/null")?;
    io::stdout().flush()?;
    io::stderr().flush()?;
    // SAFETY: called before any thread starts, so the child inherits no lock that another thread holds.
    let pid = unsafe { libc::fork() };
    if pid != 0 {
        return check(pid).map(Some);
    }
    // SAFETY: setsid takes no arguments and only moves this process into a new session.
    check(unsafe { libc::setsid() })?;
    for fd in 0..3 {
        // SAFETY: both fds are open, and dup2 only replaces the target fd.
        check(unsafe { libc::dup2(null.as_raw_fd(), fd) })?;
    }
    Ok(None)
}

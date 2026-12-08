//! Linux input and uinput constants, structs and ioctl numbers, from `linux/input.h` and `linux/uinput.h`.

use std::io;
use std::mem::size_of;
use std::os::fd::{AsRawFd, BorrowedFd};

pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_ABS: u16 = 0x03;
pub const EV_MSC: u16 = 0x04;
pub const EV_FF: u16 = 0x15;
pub const EV_UINPUT: u16 = 0x0101;

pub const SYN_REPORT: u16 = 0;
pub const MSC_TIMESTAMP: u16 = 0x05;
pub const UI_FF_UPLOAD: u16 = 1;
pub const UI_FF_ERASE: u16 = 2;

pub const FF_RUMBLE: u16 = 0x50;
pub const FF_GAIN: u16 = 0x60;
pub const FF_MAX: u16 = 0x7f;

pub const BUS_BLUETOOTH: u16 = 0x05;

pub const INPUT_PROP_POINTER: u16 = 0x00;
pub const INPUT_PROP_BUTTONPAD: u16 = 0x02;
pub const INPUT_PROP_ACCELEROMETER: u16 = 0x06;

pub const ABS_X: u16 = 0x00;
pub const ABS_Y: u16 = 0x01;
pub const ABS_Z: u16 = 0x02;
pub const ABS_RX: u16 = 0x03;
pub const ABS_RY: u16 = 0x04;
pub const ABS_RZ: u16 = 0x05;
pub const ABS_HAT0X: u16 = 0x10;
pub const ABS_HAT0Y: u16 = 0x11;
pub const ABS_MT_SLOT: u16 = 0x2f;
pub const ABS_MT_POSITION_X: u16 = 0x35;
pub const ABS_MT_POSITION_Y: u16 = 0x36;
pub const ABS_MT_TRACKING_ID: u16 = 0x39;

pub const BTN_LEFT: u16 = 0x110;
pub const BTN_SOUTH: u16 = 0x130;
pub const BTN_EAST: u16 = 0x131;
pub const BTN_NORTH: u16 = 0x133;
pub const BTN_WEST: u16 = 0x134;
pub const BTN_TL: u16 = 0x136;
pub const BTN_TR: u16 = 0x137;
pub const BTN_TL2: u16 = 0x138;
pub const BTN_TR2: u16 = 0x139;
pub const BTN_SELECT: u16 = 0x13a;
pub const BTN_START: u16 = 0x13b;
pub const BTN_MODE: u16 = 0x13c;
pub const BTN_THUMBL: u16 = 0x13d;
pub const BTN_THUMBR: u16 = 0x13e;
pub const BTN_TOOL_FINGER: u16 = 0x145;
pub const BTN_TOUCH: u16 = 0x14a;
pub const BTN_TOOL_DOUBLETAP: u16 = 0x14d;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputId {
    pub bustype: u16,
    pub vendor: u16,
    pub product: u16,
    pub version: u16,
}

#[repr(C)]
pub struct UinputSetup {
    pub id: InputId,
    pub name: [u8; 80],
    pub ff_effects_max: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct AbsInfo {
    pub value: i32,
    pub minimum: i32,
    pub maximum: i32,
    pub fuzz: i32,
    pub flat: i32,
    pub resolution: i32,
}

#[repr(C)]
pub struct UinputAbsSetup {
    pub code: u16,
    pub absinfo: AbsInfo,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FfTrigger {
    pub button: u16,
    pub interval: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FfReplay {
    pub length: u16,
    pub delay: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FfRumble {
    pub strong_magnitude: u16,
    pub weak_magnitude: u16,
}

/// `ff_periodic_effect`, the largest union member, kept only for its size and its pointer's alignment.
#[repr(C)]
#[derive(Clone, Copy)]
struct FfPeriodic {
    _head: [u16; 9],
    _custom_len: u32,
    _custom_data: *mut i16,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union FfUnion {
    pub rumble: FfRumble,
    _periodic: FfPeriodic,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct FfEffect {
    pub kind: u16,
    pub id: i16,
    pub direction: u16,
    pub trigger: FfTrigger,
    pub replay: FfReplay,
    pub u: FfUnion,
}

impl FfEffect {
    pub fn rumble(id: i16, strong: u16, weak: u16, length_ms: u16) -> Self {
        let mut effect = Self::zeroed();
        effect.kind = FF_RUMBLE;
        effect.id = id;
        effect.replay.length = length_ms;
        effect.u.rumble = FfRumble {
            strong_magnitude: strong,
            weak_magnitude: weak,
        };
        effect
    }

    pub fn zeroed() -> Self {
        // SAFETY: every field is an integer or a raw pointer, for which all-zero bytes are valid.
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
pub struct UinputFfUpload {
    pub request_id: u32,
    pub retval: i32,
    pub effect: FfEffect,
    pub old: FfEffect,
}

#[repr(C)]
#[derive(Default)]
pub struct UinputFfErase {
    pub request_id: u32,
    pub retval: i32,
    pub effect_id: u32,
}

const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;

const fn ioc(dir: u32, ty: u8, nr: u8, size: usize) -> u32 {
    assert!(size < 1 << 14);
    (dir << 30) | ((size as u32) << 16) | ((ty as u32) << 8) | nr as u32
}

const fn io(ty: u8, nr: u8) -> u32 {
    ioc(0, ty, nr, 0)
}

const fn iow<T>(ty: u8, nr: u8) -> u32 {
    ioc(IOC_WRITE, ty, nr, size_of::<T>())
}

const fn iowr<T>(ty: u8, nr: u8) -> u32 {
    ioc(IOC_READ | IOC_WRITE, ty, nr, size_of::<T>())
}

pub const UI_DEV_CREATE: u32 = io(b'U', 1);
pub const UI_DEV_DESTROY: u32 = io(b'U', 2);
pub const UI_DEV_SETUP: u32 = iow::<UinputSetup>(b'U', 3);
pub const UI_ABS_SETUP: u32 = iow::<UinputAbsSetup>(b'U', 4);
pub const UI_SET_EVBIT: u32 = iow::<libc::c_int>(b'U', 100);
pub const UI_SET_KEYBIT: u32 = iow::<libc::c_int>(b'U', 101);
pub const UI_SET_ABSBIT: u32 = iow::<libc::c_int>(b'U', 103);
pub const UI_SET_MSCBIT: u32 = iow::<libc::c_int>(b'U', 104);
pub const UI_SET_FFBIT: u32 = iow::<libc::c_int>(b'U', 107);
pub const UI_SET_PHYS: u32 = iow::<*const libc::c_char>(b'U', 108);
pub const UI_SET_PROPBIT: u32 = iow::<libc::c_int>(b'U', 110);
pub const UI_BEGIN_FF_UPLOAD: u32 = iowr::<UinputFfUpload>(b'U', 200);
pub const UI_END_FF_UPLOAD: u32 = iow::<UinputFfUpload>(b'U', 201);
pub const UI_BEGIN_FF_ERASE: u32 = iowr::<UinputFfErase>(b'U', 202);
pub const UI_END_FF_ERASE: u32 = iow::<UinputFfErase>(b'U', 203);

pub const fn ui_get_sysname(len: usize) -> u32 {
    ioc(IOC_READ, b'U', 44, len)
}

pub const EVIOCGID: u32 = ioc(IOC_READ, b'E', 0x02, size_of::<InputId>());
pub const EVIOCSFF: u32 = iow::<FfEffect>(b'E', 0x80);
pub const EVIOCRMFF: u32 = iow::<libc::c_int>(b'E', 0x81);

pub const fn eviocgname(len: usize) -> u32 {
    ioc(IOC_READ, b'E', 0x06, len)
}

pub const fn eviocgbit(ev: u16, len: usize) -> u32 {
    ioc(IOC_READ, b'E', 0x20 + ev as u8, len)
}

pub const fn eviocgprop(len: usize) -> u32 {
    ioc(IOC_READ, b'E', 0x09, len)
}

/// Calls `ioctl` with a pointer argument and turns -1 into the errno.
/// Safety: `arg` must point to memory of the size and layout that `request` expects.
pub unsafe fn ioctl_ptr<T>(
    fd: BorrowedFd<'_>,
    request: u32,
    arg: *mut T,
) -> io::Result<libc::c_int> {
    // SAFETY: the caller guarantees `arg` matches `request`, and `fd` is open for the borrow.
    let ret = unsafe { libc::ioctl(fd.as_raw_fd(), request as _, arg) };
    if ret < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(ret)
    }
}

/// Calls `ioctl` with an integer argument, as the `UI_SET_*BIT` and `EVIOCRMFF` requests take.
pub fn ioctl_int(fd: BorrowedFd<'_>, request: u32, arg: libc::c_int) -> io::Result<()> {
    // SAFETY: these requests read their argument as a plain integer and never dereference it.
    let ret = unsafe { libc::ioctl(fd.as_raw_fd(), request as _, arg) };
    if ret < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub fn ioctl_none(fd: BorrowedFd<'_>, request: u32) -> io::Result<()> {
    // SAFETY: these requests take no argument.
    let ret = unsafe { libc::ioctl(fd.as_raw_fd(), request as _) };
    if ret < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub fn input_event(kind: u16, code: u16, value: i32) -> libc::input_event {
    libc::input_event {
        time: libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        },
        type_: kind,
        code,
        value,
    }
}

/// Writes whole events to an evdev or uinput descriptor.
pub fn write_events(fd: BorrowedFd<'_>, events: &[libc::input_event]) -> io::Result<()> {
    let len = std::mem::size_of_val(events);
    // SAFETY: the pointer and length cover the borrowed slice.
    let n = unsafe { libc::write(fd.as_raw_fd(), events.as_ptr().cast(), len) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    if n as usize != len {
        return Err(io::Error::new(
            io::ErrorKind::WriteZero,
            "short write of input events",
        ));
    }
    Ok(())
}

/// Reads whole events into `buf` and returns how many arrived. A non-blocking descriptor with none pending gives `WouldBlock`.
pub fn read_events(fd: BorrowedFd<'_>, buf: &mut [libc::input_event]) -> io::Result<usize> {
    let len = std::mem::size_of_val(buf);
    // SAFETY: the pointer and length cover the slice, and any byte pattern is a valid input_event.
    let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), len) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(n as usize / size_of::<libc::input_event>())
}

pub fn poll_in(fd: BorrowedFd<'_>, timeout_ms: i32) -> io::Result<bool> {
    let mut pfd = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd for the duration of the call.
    let ret = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
    match ret {
        r if r < 0 => {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                Ok(false)
            } else {
                Err(err)
            }
        }
        0 => Ok(false),
        _ => Ok(pfd.revents & libc::POLLIN != 0),
    }
}

/// Microseconds on `CLOCK_MONOTONIC`, comparable across processes on one host.
pub fn monotonic_us() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: one valid timespec for the duration of the call.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1_000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn layouts_match_x86_64_kernel() {
        assert_eq!(size_of::<UinputSetup>(), 92);
        assert_eq!(size_of::<UinputAbsSetup>(), 28);
        assert_eq!(size_of::<FfEffect>(), 48);
        assert_eq!(std::mem::offset_of!(FfEffect, u), 16);
        assert_eq!(size_of::<UinputFfUpload>(), 104);
        assert_eq!(size_of::<UinputFfErase>(), 12);
        assert_eq!(UI_DEV_SETUP, 0x405c_5503);
        assert_eq!(UI_ABS_SETUP, 0x401c_5504);
        assert_eq!(UI_BEGIN_FF_UPLOAD, 0xc068_55c8);
        assert_eq!(UI_END_FF_UPLOAD, 0x4068_55c9);
        assert_eq!(UI_BEGIN_FF_ERASE, 0xc00c_55ca);
        assert_eq!(UI_SET_PHYS, 0x4008_556c);
        assert_eq!(EVIOCSFF, 0x4030_4580);
    }

    #[cfg(target_pointer_width = "32")]
    #[test]
    fn layouts_match_32_bit_kernel() {
        assert_eq!(size_of::<FfEffect>(), 44);
        assert_eq!(size_of::<UinputFfUpload>(), 96);
        assert_eq!(EVIOCSFF, 0x402c_4580);
    }

    #[test]
    fn fixed_numbers() {
        assert_eq!(UI_DEV_CREATE, 0x5501);
        assert_eq!(UI_DEV_DESTROY, 0x5502);
        assert_eq!(UI_SET_EVBIT, 0x4004_5564);
        assert_eq!(EVIOCGID, 0x8008_4502);
        assert_eq!(eviocgname(256), 0x8100_4506);
    }
}

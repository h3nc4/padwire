//! The reading side of an evdev node, for a test that checks what a fakepad looks like and sends it rumble.

use crate::sys::*;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

pub use crate::sys::InputId;

pub struct EventNode {
    file: File,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event {
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

impl EventNode {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)?;
        Ok(Self { file })
    }

    pub fn name(&self) -> io::Result<String> {
        let mut buf = [0u8; 256];
        // SAFETY: EVIOCGNAME writes at most the length encoded in the request, which is the buffer's.
        unsafe { ioctl_ptr(self.file.as_fd(), eviocgname(buf.len()), buf.as_mut_ptr())? };
        let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
        Ok(String::from_utf8_lossy(&buf[..end]).into_owned())
    }

    pub fn id(&self) -> io::Result<InputId> {
        let mut id = InputId::default();
        // SAFETY: EVIOCGID writes one input_id, which `id` is.
        unsafe { ioctl_ptr(self.file.as_fd(), EVIOCGID, &mut id)? };
        Ok(id)
    }

    /// Whether `code` is set in the node's bitmap for event type `ev`, or its property bitmap when `ev` is `None`.
    pub fn has(&self, ev: Option<u16>, code: u16) -> io::Result<bool> {
        let mut bits = [0u8; 96];
        let request = match ev {
            Some(ev) => eviocgbit(ev, bits.len()),
            None => eviocgprop(bits.len()),
        };
        // SAFETY: EVIOCGBIT and EVIOCGPROP write at most the length encoded in the request, which is the buffer's.
        unsafe { ioctl_ptr(self.file.as_fd(), request, bits.as_mut_ptr())? };
        let byte = bits.get(usize::from(code / 8)).copied().unwrap_or(0);
        Ok(byte & (1 << (code % 8)) != 0)
    }

    /// Uploads a rumble effect with `EVIOCSFF` and returns the id the kernel gave it.
    pub fn upload_rumble(&self, strong: u16, weak: u16, length_ms: u16) -> io::Result<i16> {
        let mut effect = FfEffect::rumble(-1, strong, weak, length_ms);
        // SAFETY: EVIOCSFF reads and writes back one ff_effect, which `effect` is.
        unsafe { ioctl_ptr(self.file.as_fd(), EVIOCSFF, &mut effect)? };
        Ok(effect.id)
    }

    /// Writes an `EV_FF` event, which plays the effect `count` times or stops it at 0.
    pub fn play(&self, effect: i16, count: i32) -> io::Result<()> {
        write_events(
            self.file.as_fd(),
            &[input_event(EV_FF, effect as u16, count)],
        )
    }

    pub fn erase(&self, effect: i16) -> io::Result<()> {
        ioctl_int(self.file.as_fd(), EVIOCRMFF, effect.into())
    }

    /// Reads events until a `SYN_REPORT` closes a frame or `timeout` passes, and returns the frame without it.
    pub fn read_frame(&self, timeout: Duration) -> io::Result<Vec<Event>> {
        let deadline = Instant::now() + timeout;
        let mut frame = Vec::new();
        let mut buf = [input_event(0, 0, 0); 64];
        loop {
            match read_events(self.file.as_fd(), &mut buf) {
                Ok(n) => {
                    for e in &buf[..n] {
                        if e.type_ == EV_SYN && e.code == SYN_REPORT {
                            return Ok(frame);
                        }
                        frame.push(Event {
                            kind: e.type_,
                            code: e.code,
                            value: e.value,
                        });
                    }
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "no SYN_REPORT in time",
                ));
            }
            poll_in(self.file.as_fd(), left.as_millis().max(1) as i32)?;
        }
    }
}

//! An open DS4: its event nodes, its rumble effect and its lightbar.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

use crate::discover::{Ds4, Lightbar};
use crate::map::{self, Mapper, NodeKind, Outcome};
use crate::state::{Battery, Caps, PadState};
use crate::sys::{self, EV_FF, FF_MAX, FF_RUMBLE, InputEvent};

struct Open {
    kind: NodeKind,
    file: File,
    grabbed: bool,
}

#[derive(Default)]
struct Rumble {
    id: Option<i16>,
    playing: bool,
    last: (u8, u8),
}

pub struct Pad {
    nodes: Vec<Open>,
    mapper: Mapper,
    caps: Caps,
    rumble: Option<Rumble>,
    lightbar: Option<Lightbar>,
    battery_dir: Option<PathBuf>,
    battery: Option<Battery>,
    buf: Vec<InputEvent>,
}

fn open_node(path: &PathBuf, write: bool) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(write)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
}

/// Reads the keys held and the axis values of a node, the input `Mapper::resync` takes.
fn snapshot(file: &File, kind: NodeKind) -> io::Result<(sys::Bits, Vec<(u16, i32)>)> {
    let keys = sys::keys_down(file.as_fd())?;
    let abs = map::axes(kind)
        .iter()
        .filter_map(|&a| sys::abs_info(file.as_fd(), a).ok().map(|i| (a, i.value)))
        .collect();
    Ok((keys, abs))
}

impl Pad {
    /// Opens every node read-only, except the pad node, which it opens read-write for rumble where allowed.
    pub fn open(ds4: &Ds4) -> io::Result<Pad> {
        let mut present = [false; 3];
        let mut nodes = Vec::new();
        let mut rumble = None;
        for node in &ds4.nodes {
            let file = if node.kind == NodeKind::Pad {
                match open_node(&node.dev, true) {
                    Ok(f) => {
                        let ff = sys::types(f.as_fd()).is_ok_and(|t| t.has(usize::from(EV_FF)))
                            && sys::event_bits(f.as_fd(), EV_FF, FF_MAX)
                                .is_ok_and(|b| b.has(usize::from(FF_RUMBLE)));
                        rumble = ff.then(Rumble::default);
                        f
                    }
                    Err(_) => open_node(&node.dev, false)?,
                }
            } else {
                match open_node(&node.dev, false) {
                    Ok(f) => f,
                    Err(_) => continue,
                }
            };
            present[node.kind as usize] = true;
            nodes.push(Open {
                kind: node.kind,
                file,
                grabbed: false,
            });
        }
        let mut mapper = Mapper::new(present);
        for n in &nodes {
            for &a in map::axes(n.kind) {
                if let Ok(info) = sys::abs_info(n.file.as_fd(), a) {
                    mapper.set_range(n.kind, a, info);
                }
            }
            let (keys, abs) = snapshot(&n.file, n.kind)?;
            mapper.resync(n.kind, &keys, &abs);
        }
        let lightbar = ds4.lightbar().filter(Lightbar::writable);
        let caps = Caps {
            motion: present[NodeKind::Motion as usize],
            touchpad: present[NodeKind::Touch as usize],
            rumble: rumble.is_some(),
            lightbar: lightbar.is_some(),
        };
        let mut pad = Pad {
            nodes,
            mapper,
            caps,
            rumble,
            lightbar,
            battery_dir: ds4.battery(),
            battery: None,
            buf: Vec::with_capacity(64),
        };
        pad.refresh_battery();
        Ok(pad)
    }

    pub fn caps(&self) -> Caps {
        self.caps
    }

    pub fn fds(&self) -> Vec<BorrowedFd<'_>> {
        self.nodes.iter().map(|n| n.file.as_fd()).collect()
    }

    pub fn state(&self) -> PadState {
        PadState {
            battery: self.battery,
            ..*self.mapper.state()
        }
    }

    /// Drains every node without blocking and returns how many frames it committed, failing once a node is gone.
    pub fn read(&mut self) -> io::Result<u32> {
        let mut frames = 0;
        for i in 0..self.nodes.len() {
            self.buf.clear();
            let kind = self.nodes[i].kind;
            sys::read_events(self.nodes[i].file.as_fd(), &mut self.buf)?;
            for j in 0..self.buf.len() {
                match self.mapper.apply(kind, self.buf[j]) {
                    Outcome::Pending => {}
                    Outcome::Frame => frames += 1,
                    Outcome::Resync => {
                        let (keys, abs) = snapshot(&self.nodes[i].file, kind)?;
                        self.mapper.resync(kind, &keys, &abs);
                        frames += 1;
                    }
                }
            }
        }
        Ok(frames)
    }

    /// Grabs or releases every node, trying each one and returning the first error.
    pub fn set_grab(&mut self, on: bool) -> io::Result<()> {
        let mut result = Ok(());
        for n in self.nodes.iter_mut().filter(|n| n.grabbed != on) {
            match sys::grab(n.file.as_fd(), on) {
                Ok(()) => n.grabbed = on,
                Err(e) => result = result.and(Err(e)),
            }
        }
        result
    }

    /// Sets both motors, uploading the effect once and updating it in place after that.
    pub fn set_rumble(&mut self, large: u8, small: u8) -> io::Result<()> {
        let Some(r) = self.rumble.as_mut() else {
            return Ok(());
        };
        if r.last == (large, small) {
            return Ok(());
        }
        let fd = self.nodes[0].file.as_fd();
        if (large, small) == (0, 0) {
            if let (Some(id), true) = (r.id, r.playing) {
                sys::write_event(fd, InputEvent::new(EV_FF, id as u16, 0))?;
            }
            r.playing = false;
        } else {
            let id = sys::upload_rumble(
                fd,
                r.id.unwrap_or(-1),
                u16::from(large) * 257,
                u16::from(small) * 257,
            )?;
            r.id = Some(id);
            if !r.playing {
                sys::write_event(fd, InputEvent::new(EV_FF, id as u16, 1))?;
                r.playing = true;
            }
        }
        r.last = (large, small);
        Ok(())
    }

    pub fn set_lightbar(&mut self, rgb: [u8; 3]) -> io::Result<()> {
        self.lightbar.as_ref().map_or(Ok(()), |l| l.set(rgb))
    }

    /// Rereads the battery from sysfs, which the kernel updates about once a second.
    pub fn refresh_battery(&mut self) {
        self.battery = self.battery_dir.as_ref().and_then(|dir| {
            let capacity: u8 = fs::read_to_string(dir.join("capacity"))
                .ok()?
                .trim()
                .parse()
                .ok()?;
            let status = fs::read_to_string(dir.join("status")).unwrap_or_default();
            Some(Battery {
                level: capacity.min(100).div_ceil(10),
                charging: status.trim() == "Charging",
            })
        });
    }
}

impl Drop for Pad {
    /// Erasing the effect also stops it, since the kernel stops a playing effect before erasing it.
    fn drop(&mut self) {
        if let Some(id) = self.rumble.as_ref().and_then(|r| r.id) {
            let _ = sys::erase_effect(self.nodes[0].file.as_fd(), id);
        }
    }
}

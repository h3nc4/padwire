//! Turns the evdev events of a DS4's nodes into a `PadState`, one node frame at a time.

use crate::state::{PadState, Touch, button};
use crate::sys::{AbsInfo, Bits, EV_ABS, EV_KEY, EV_SYN, InputEvent, SYN_DROPPED, SYN_REPORT};

/// Input devices that hid-playstation and hid-sony create for one DS4.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NodeKind {
    Pad,
    Motion,
    Touch,
}

impl NodeKind {
    pub const ALL: [NodeKind; 3] = [NodeKind::Pad, NodeKind::Motion, NodeKind::Touch];

    fn index(self) -> usize {
        self as usize
    }
}

pub mod code {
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
    pub const BTN_TOUCH: u16 = 0x14a;
}

use code::*;

/// Axes each node reports, which `Pad::open` reads ranges for and a resync reads values of.
pub fn axes(kind: NodeKind) -> &'static [u16] {
    match kind {
        NodeKind::Pad => &[
            ABS_X, ABS_Y, ABS_Z, ABS_RX, ABS_RY, ABS_RZ, ABS_HAT0X, ABS_HAT0Y,
        ],
        NodeKind::Motion => &[ABS_X, ABS_Y, ABS_Z, ABS_RX, ABS_RY, ABS_RZ],
        NodeKind::Touch => &[ABS_MT_POSITION_X, ABS_MT_POSITION_Y],
    }
}

const PAD_KEYS: [(u16, u32); 11] = [
    (BTN_SOUTH, button::CROSS),
    (BTN_EAST, button::CIRCLE),
    (BTN_WEST, button::SQUARE),
    (BTN_NORTH, button::TRIANGLE),
    (BTN_TL, button::L1),
    (BTN_TR, button::R1),
    (BTN_THUMBL, button::L3),
    (BTN_THUMBR, button::R3),
    (BTN_SELECT, button::SHARE),
    (BTN_START, button::OPTIONS),
    (BTN_MODE, button::PS),
];

fn key_bit(kind: NodeKind, key: u16) -> Option<u32> {
    match kind {
        NodeKind::Pad => PAD_KEYS.iter().find(|(k, _)| *k == key).map(|(_, b)| *b),
        NodeKind::Touch if key == BTN_LEFT => Some(button::TOUCHPAD),
        _ => None,
    }
}

/// DS4 raw units from docs/protocol.md, per g and per thousand deg/s.
const ACCEL_RAW_PER_G: i64 = 8192;
const GYRO_RAW_PER_KDPS: i64 = 16000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The event is buffered until its node's next `SYN_REPORT`.
    Pending,
    /// A `SYN_REPORT` committed this node's fields.
    Frame,
    /// The kernel dropped events and the frame after has ended, so the caller has to call `resync`.
    Resync,
}

#[derive(Clone, Debug)]
pub struct Mapper {
    committed: PadState,
    pending: [PadState; 3],
    dropped: [bool; 3],
    ranges: [[Option<AbsInfo>; 64]; 3],
    hat: [i32; 2],
    slot: usize,
}

impl Mapper {
    /// `present` says which nodes exist, and an absent motion or touch node leaves its fields `None`.
    pub fn new(present: [bool; 3]) -> Self {
        let mut s = PadState::NEUTRAL;
        if present[NodeKind::Motion.index()] {
            s.gyro = Some([0; 3]);
            s.accel = Some([0; 3]);
        }
        if present[NodeKind::Touch.index()] {
            s.touches = Some([Touch::default(); 2]);
        }
        Self {
            committed: s,
            pending: [s; 3],
            dropped: [false; 3],
            ranges: [[None; 64]; 3],
            hat: [0; 2],
            slot: 0,
        }
    }

    pub fn set_range(&mut self, kind: NodeKind, abs: u16, info: AbsInfo) {
        if let Some(r) = self.ranges[kind.index()].get_mut(usize::from(abs)) {
            *r = Some(info);
        }
    }

    pub fn state(&self) -> &PadState {
        &self.committed
    }

    pub fn apply(&mut self, kind: NodeKind, ev: InputEvent) -> Outcome {
        let k = kind.index();
        if ev.kind == EV_SYN && ev.code == SYN_DROPPED {
            self.dropped[k] = true;
            return Outcome::Pending;
        }
        if self.dropped[k] {
            if ev.kind == EV_SYN && ev.code == SYN_REPORT {
                self.dropped[k] = false;
                return Outcome::Resync;
            }
            return Outcome::Pending;
        }
        match (ev.kind, ev.code) {
            (EV_SYN, SYN_REPORT) => {
                self.commit(kind);
                Outcome::Frame
            }
            (EV_KEY, key) => {
                if let Some(bit) = key_bit(kind, key) {
                    let p = &mut self.pending[k];
                    if ev.value != 0 {
                        p.buttons |= bit;
                    } else {
                        p.buttons &= !bit;
                    }
                }
                Outcome::Pending
            }
            (EV_ABS, abs) => {
                self.abs(kind, abs, ev.value);
                Outcome::Pending
            }
            _ => Outcome::Pending,
        }
    }

    /// Rebuilds a node's fields from the keys held down and the axis values read back after `SYN_DROPPED`.
    pub fn resync(&mut self, kind: NodeKind, keys: &Bits, abs: &[(u16, i32)]) {
        let k = kind.index();
        let owned = match kind {
            NodeKind::Pad => !button::TOUCHPAD,
            NodeKind::Touch => button::TOUCHPAD,
            NodeKind::Motion => 0,
        };
        self.pending[k].buttons &= !owned;
        let keys_of = |kind| -> Vec<u16> {
            match kind {
                NodeKind::Pad => PAD_KEYS.iter().map(|(k, _)| *k).collect(),
                NodeKind::Touch => vec![BTN_LEFT],
                NodeKind::Motion => vec![],
            }
        };
        for key in keys_of(kind) {
            if keys.has(usize::from(key)) {
                self.apply(kind, InputEvent::new(EV_KEY, key, 1));
            }
        }
        if let (NodeKind::Touch, Some(t)) = (kind, self.pending[k].touches.as_mut()) {
            t.iter_mut().for_each(|t| t.down = false);
        } else {
            for &(code, value) in abs {
                self.abs(kind, code, value);
            }
        }
        self.commit(kind);
    }

    fn scale(&self, kind: NodeKind, abs: u16, value: i32) -> u8 {
        let (min, max) = match self.ranges[kind.index()][usize::from(abs)] {
            Some(r) if r.maximum > r.minimum => (i64::from(r.minimum), i64::from(r.maximum)),
            _ => (0, 255),
        };
        let v = (i64::from(value) - min).clamp(0, max - min);
        ((v * 255 + (max - min) / 2) / (max - min)) as u8
    }

    fn sensor(&self, abs: u16, value: i32, raw_per_unit: i64, units: i64) -> i16 {
        let res = self.ranges[NodeKind::Motion.index()][usize::from(abs)]
            .map_or(0, |r| i64::from(r.resolution));
        let raw = if res > 0 {
            i64::from(value) * raw_per_unit / (res * units)
        } else {
            i64::from(value)
        };
        raw.clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16
    }

    fn abs(&mut self, kind: NodeKind, abs: u16, value: i32) {
        let k = kind.index();
        match kind {
            NodeKind::Pad => {
                let v = self.scale(kind, abs, value);
                let p = &mut self.pending[k];
                match abs {
                    ABS_X => p.sticks[0] = v,
                    ABS_Y => p.sticks[1] = v,
                    ABS_RX => p.sticks[2] = v,
                    ABS_RY => p.sticks[3] = v,
                    ABS_Z => p.l2 = v,
                    ABS_RZ => p.r2 = v,
                    ABS_HAT0X | ABS_HAT0Y => {
                        self.hat[usize::from(abs - ABS_HAT0X)] = value.signum();
                        p.hat = hat(self.hat[0], self.hat[1]);
                    }
                    _ => {}
                }
            }
            NodeKind::Motion => {
                let (axis, accel) = match abs {
                    ABS_X..=ABS_Z => (usize::from(abs - ABS_X), true),
                    ABS_RX..=ABS_RZ => (usize::from(abs - ABS_RX), false),
                    _ => return,
                };
                let raw = if accel {
                    self.sensor(abs, value, ACCEL_RAW_PER_G, 1)
                } else {
                    self.sensor(abs, value, GYRO_RAW_PER_KDPS, 1000)
                };
                let p = &mut self.pending[k];
                let field = if accel { &mut p.accel } else { &mut p.gyro };
                if let Some(f) = field.as_mut() {
                    f[axis] = raw;
                }
            }
            NodeKind::Touch => {
                if abs == ABS_MT_SLOT {
                    self.slot = usize::try_from(value).unwrap_or(usize::MAX);
                    return;
                }
                let slot = self.slot;
                let Some(t) = self.pending[k]
                    .touches
                    .as_mut()
                    .and_then(|t| t.get_mut(slot))
                else {
                    return;
                };
                let coord = value.clamp(0, 0xfff) as u16;
                match abs {
                    ABS_MT_TRACKING_ID if value < 0 => t.down = false,
                    ABS_MT_TRACKING_ID => {
                        t.id = (value & 0x7f) as u8;
                        t.down = true;
                    }
                    ABS_MT_POSITION_X => t.x = coord,
                    ABS_MT_POSITION_Y => t.y = coord,
                    _ => {}
                }
            }
        }
    }

    fn commit(&mut self, kind: NodeKind) {
        let p = self.pending[kind.index()];
        let c = &mut self.committed;
        match kind {
            NodeKind::Pad => {
                c.buttons = (c.buttons & button::TOUCHPAD) | (p.buttons & !button::TOUCHPAD);
                c.sticks = p.sticks;
                c.l2 = p.l2;
                c.r2 = p.r2;
                c.hat = p.hat;
            }
            NodeKind::Motion => {
                c.gyro = p.gyro;
                c.accel = p.accel;
            }
            NodeKind::Touch => {
                c.buttons = (c.buttons & !button::TOUCHPAD) | (p.buttons & button::TOUCHPAD);
                c.touches = p.touches;
            }
        }
    }
}

fn hat(x: i32, y: i32) -> u8 {
    match (x, y) {
        (0, -1) => 0,
        (1, -1) => 1,
        (1, 0) => 2,
        (1, 1) => 3,
        (0, 1) => 4,
        (-1, 1) => 5,
        (-1, 0) => 6,
        (-1, -1) => 7,
        _ => crate::state::HAT_CENTRED,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::EV_MSC;

    /// Parses a recording of `<node> <type> <code> <value>` lines, as `evtest` names them, with `#` comments.
    fn parse(text: &str) -> Vec<(NodeKind, InputEvent)> {
        let named = |s: &str| -> u16 {
            match s {
                "EV_SYN" => EV_SYN,
                "EV_KEY" => EV_KEY,
                "EV_ABS" => EV_ABS,
                "EV_MSC" => EV_MSC,
                "SYN_REPORT" => SYN_REPORT,
                "SYN_DROPPED" => SYN_DROPPED,
                "MSC_TIMESTAMP" => 5,
                "ABS_X" => ABS_X,
                "ABS_Y" => ABS_Y,
                "ABS_Z" => ABS_Z,
                "ABS_RX" => ABS_RX,
                "ABS_RY" => ABS_RY,
                "ABS_RZ" => ABS_RZ,
                "ABS_HAT0X" => ABS_HAT0X,
                "ABS_HAT0Y" => ABS_HAT0Y,
                "ABS_MT_SLOT" => ABS_MT_SLOT,
                "ABS_MT_TRACKING_ID" => ABS_MT_TRACKING_ID,
                "ABS_MT_POSITION_X" => ABS_MT_POSITION_X,
                "ABS_MT_POSITION_Y" => ABS_MT_POSITION_Y,
                "BTN_LEFT" => BTN_LEFT,
                "BTN_TOUCH" => BTN_TOUCH,
                "BTN_SOUTH" => BTN_SOUTH,
                "BTN_EAST" => BTN_EAST,
                "BTN_NORTH" => BTN_NORTH,
                "BTN_WEST" => BTN_WEST,
                "BTN_TL" => BTN_TL,
                "BTN_TR" => BTN_TR,
                "BTN_TL2" => BTN_TL2,
                "BTN_TR2" => BTN_TR2,
                "BTN_SELECT" => BTN_SELECT,
                "BTN_START" => BTN_START,
                "BTN_MODE" => BTN_MODE,
                "BTN_THUMBL" => BTN_THUMBL,
                "BTN_THUMBR" => BTN_THUMBR,
                other => panic!("unknown name {other}"),
            }
        };
        text.lines()
            .map(|l| l.split('#').next().unwrap().trim())
            .filter(|l| !l.is_empty())
            .map(|l| {
                let f: Vec<&str> = l.split_whitespace().collect();
                let node = match f[0] {
                    "pad" => NodeKind::Pad,
                    "motion" => NodeKind::Motion,
                    "touch" => NodeKind::Touch,
                    other => panic!("unknown node {other}"),
                };
                (
                    node,
                    InputEvent::new(named(f[1]), named(f[2]), f[3].parse().unwrap()),
                )
            })
            .collect()
    }

    fn ds4() -> Mapper {
        let mut m = Mapper::new([true; 3]);
        let info = |minimum, maximum, resolution| AbsInfo {
            minimum,
            maximum,
            resolution,
            ..AbsInfo::default()
        };
        for a in [ABS_X, ABS_Y, ABS_Z, ABS_RX, ABS_RY, ABS_RZ] {
            m.set_range(NodeKind::Pad, a, info(0, 255, 0));
        }
        m.set_range(NodeKind::Pad, ABS_HAT0X, info(-1, 1, 0));
        m.set_range(NodeKind::Pad, ABS_HAT0Y, info(-1, 1, 0));
        for a in [ABS_X, ABS_Y, ABS_Z] {
            m.set_range(NodeKind::Motion, a, info(-32768, 32768, 8192));
        }
        for a in [ABS_RX, ABS_RY, ABS_RZ] {
            m.set_range(NodeKind::Motion, a, info(-2_097_152, 2_097_152, 1024));
        }
        m.set_range(NodeKind::Touch, ABS_MT_POSITION_X, info(0, 1919, 0));
        m.set_range(NodeKind::Touch, ABS_MT_POSITION_Y, info(0, 941, 0));
        m
    }

    /// Plays a recording and returns the committed state after each frame.
    fn play(m: &mut Mapper, text: &str) -> Vec<PadState> {
        let mut frames = Vec::new();
        for (node, ev) in parse(text) {
            match m.apply(node, ev) {
                Outcome::Frame => frames.push(*m.state()),
                Outcome::Resync => panic!("unexpected resync"),
                Outcome::Pending => {}
            }
        }
        frames
    }

    #[test]
    fn buttons_and_triggers() {
        let mut m = ds4();
        let f = play(&mut m, include_str!("../tests/fixtures/buttons.events"));
        assert_eq!(f.len(), 5);
        assert_eq!(f[0].buttons, button::CROSS);
        assert_eq!(f[1].buttons, button::CROSS | button::TRIANGLE | button::L1);
        assert_eq!((f[1].l2, f[1].r2), (0, 0));
        assert_eq!((f[2].l2, f[2].r2), (255, 87));
        assert_eq!(
            f[3].buttons,
            button::SHARE | button::OPTIONS | button::PS | button::L3 | button::R3
        );
        assert_eq!(f[4], ds4().committed);
    }

    #[test]
    fn sticks_and_hat() {
        let mut m = ds4();
        let f = play(&mut m, include_str!("../tests/fixtures/sticks.events"));
        assert_eq!(f[0].sticks, [0, 128, 128, 255]);
        let hats: Vec<u8> = f[1..].iter().map(|s| s.hat).collect();
        assert_eq!(hats, [0, 1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn half_frame_stays_pending() {
        let mut m = ds4();
        assert_eq!(
            m.apply(NodeKind::Pad, InputEvent::new(EV_KEY, BTN_SOUTH, 1)),
            Outcome::Pending
        );
        assert_eq!(m.state().buttons, 0);
        assert_eq!(
            m.apply(NodeKind::Pad, InputEvent::new(EV_SYN, SYN_REPORT, 0)),
            Outcome::Frame
        );
        assert_eq!(m.state().buttons, button::CROSS);
    }

    #[test]
    fn touch_and_click() {
        let mut m = ds4();
        let f = play(&mut m, include_str!("../tests/fixtures/touch.events"));
        let t = |s: &PadState| s.touches.unwrap();
        assert_eq!(
            t(&f[0])[0],
            Touch {
                id: 5,
                down: true,
                x: 100,
                y: 200
            }
        );
        assert!(!t(&f[0])[1].down);
        assert_eq!(
            t(&f[1])[1],
            Touch {
                id: 6,
                down: true,
                x: 1919,
                y: 941
            }
        );
        assert_eq!(f[2].buttons, button::TOUCHPAD);
        assert!(!t(&f[3])[0].down);
        assert_eq!(t(&f[3])[1].x, 1800);
        assert_eq!(f[4].buttons, 0);
        assert!(!t(&f[4])[1].down);
    }

    #[test]
    fn touch_click_and_pad_buttons_commit_apart() {
        let mut m = ds4();
        play(
            &mut m,
            "pad EV_KEY BTN_SOUTH 1\ntouch EV_KEY BTN_LEFT 1\ntouch EV_SYN SYN_REPORT 0\n",
        );
        assert_eq!(m.state().buttons, button::TOUCHPAD);
        play(&mut m, "pad EV_SYN SYN_REPORT 0\n");
        assert_eq!(m.state().buttons, button::TOUCHPAD | button::CROSS);
    }

    #[test]
    fn motion_in_raw_units() {
        let mut m = ds4();
        let f = play(&mut m, include_str!("../tests/fixtures/motion.events"));
        assert_eq!(f[0].accel, Some([0, 8192, -4096]));
        assert_eq!(f[0].gyro, Some([0, 0, 0]));
        assert_eq!(f[1].gyro, Some([1600, -16000, 0]));
        assert_eq!(f[1].flags() & 1, 1);
    }

    #[test]
    fn dropped_events_wait_for_resync() {
        let mut m = ds4();
        let events = parse(include_str!("../tests/fixtures/dropped.events"));
        let mut outcomes = Vec::new();
        for (node, ev) in events {
            outcomes.push(m.apply(node, ev));
        }
        assert_eq!(*outcomes.last().unwrap(), Outcome::Resync);
        assert_eq!(m.state().buttons, button::CROSS);
        let mut keys = Bits(vec![0; crate::sys::KEY_MAX / 8 + 1]);
        keys.0[usize::from(BTN_EAST) / 8] |= 1 << (BTN_EAST % 8);
        m.resync(
            NodeKind::Pad,
            &keys,
            &[(ABS_X, 255), (ABS_HAT0X, -1), (ABS_HAT0Y, 0)],
        );
        assert_eq!(m.state().buttons, button::CIRCLE);
        assert_eq!(m.state().sticks[0], 255);
        assert_eq!(m.state().hat, 6);
    }

    #[test]
    fn absent_nodes_leave_fields_unset() {
        let m = Mapper::new([true, false, false]);
        assert_eq!(m.state().flags(), 0);
        assert_eq!(*m.state(), PadState::NEUTRAL);
    }

    #[test]
    fn other_ranges_scale_to_u8() {
        let mut m = Mapper::new([true, false, false]);
        let info = AbsInfo {
            minimum: -32768,
            maximum: 32767,
            ..AbsInfo::default()
        };
        m.set_range(NodeKind::Pad, ABS_X, info);
        play(&mut m, "pad EV_ABS ABS_X -32768\npad EV_SYN SYN_REPORT 0\n");
        assert_eq!(m.state().sticks[0], 0);
        play(&mut m, "pad EV_ABS ABS_X 0\npad EV_SYN SYN_REPORT 0\n");
        assert_eq!(m.state().sticks[0], 128);
        play(&mut m, "pad EV_ABS ABS_X 40000\npad EV_SYN SYN_REPORT 0\n");
        assert_eq!(m.state().sticks[0], 255);
    }
}

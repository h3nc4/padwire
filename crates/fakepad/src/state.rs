//! The pad state a script sets, in the field layout of protocol.md, and the evdev events it becomes.

use crate::sys::*;

/// Button names in protocol bit order, from bit 0.
pub const BUTTONS: [&str; 12] = [
    "cross", "circle", "square", "triangle", "l1", "r1", "l3", "r3", "share", "options", "ps",
    "touchpad",
];

/// The key code of each protocol button on the pad node, `None` for the click on the touchpad node.
const BUTTON_KEYS: [Option<u16>; 12] = [
    Some(BTN_SOUTH),
    Some(BTN_EAST),
    Some(BTN_WEST),
    Some(BTN_NORTH),
    Some(BTN_TL),
    Some(BTN_TR),
    Some(BTN_THUMBL),
    Some(BTN_THUMBR),
    Some(BTN_SELECT),
    Some(BTN_START),
    Some(BTN_MODE),
    None,
];

pub const TOUCHPAD_BUTTON: u32 = 1 << 11;
pub const TOUCH_MAX_X: u16 = 1919;
pub const TOUCH_MAX_Y: u16 = 941;

/// The motion node's resolution and range, as hid-sony and hid-playstation set them for a DS4.
pub const ACCEL_RES_PER_G: i32 = 8192;
pub const ACCEL_RANGE: i32 = 4 * ACCEL_RES_PER_G;
pub const GYRO_RES_PER_DEG_S: i32 = 1024;
pub const GYRO_RANGE: i32 = 2048 * GYRO_RES_PER_DEG_S;

/// DS4 raw units from docs/protocol.md, which is what a script gives.
const ACCEL_RAW_PER_G: i32 = 8192;
const GYRO_RAW_PER_DEG_S: i32 = 16;

/// Hat values in protocol order, from 0 up clockwise to 7 up-left, then 8 centred.
pub const HATS: [(&str, i32, i32); 9] = [
    ("up", 0, -1),
    ("up-right", 1, -1),
    ("right", 1, 0),
    ("down-right", 1, 1),
    ("down", 0, 1),
    ("down-left", -1, 1),
    ("left", -1, 0),
    ("up-left", -1, -1),
    ("centre", 0, 0),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Touch {
    pub id: u8,
    pub x: u16,
    pub y: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    pub buttons: u32,
    pub lx: u8,
    pub ly: u8,
    pub rx: u8,
    pub ry: u8,
    pub l2: u8,
    pub r2: u8,
    pub hat: u8,
    pub gyro: [i16; 3],
    pub accel: [i16; 3],
    pub touches: [Option<Touch>; 2],
}

impl Default for State {
    fn default() -> Self {
        Self::NEUTRAL
    }
}

impl State {
    pub const NEUTRAL: Self = Self {
        buttons: 0,
        lx: 128,
        ly: 128,
        rx: 128,
        ry: 128,
        l2: 0,
        r2: 0,
        hat: 8,
        gyro: [0; 3],
        accel: [0; 3],
        touches: [None; 2],
    };
}

/// One evdev event, addressed to the node it belongs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeEvent {
    pub node: Node,
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Node {
    Pad,
    Touchpad,
    Motion,
}

type Field = fn(&State) -> i32;

fn ev(node: Node, kind: u16, code: u16, value: i32) -> NodeEvent {
    NodeEvent {
        node,
        kind,
        code,
        value,
    }
}

/// The events that move the nodes from `prev` to `next`, every field when `prev` is `None`.
/// Each node that gets an event also gets its `SYN_REPORT`, and the motion node a timestamp first.
pub fn events(prev: Option<&State>, next: &State, timestamp_us: u32) -> Vec<NodeEvent> {
    let mut out = Vec::new();
    let changed = |f: Field| prev.is_none_or(|p| f(p) != f(next));

    for (bit, key) in BUTTON_KEYS.iter().enumerate() {
        if let Some(code) = key {
            let mask = 1 << bit;
            if prev.is_none_or(|p| p.buttons & mask != next.buttons & mask) {
                out.push(ev(
                    Node::Pad,
                    EV_KEY,
                    *code,
                    i32::from(next.buttons & mask != 0),
                ));
            }
        }
    }
    let axes: [(u16, Field); 6] = [
        (ABS_X, |s| s.lx.into()),
        (ABS_Y, |s| s.ly.into()),
        (ABS_RX, |s| s.rx.into()),
        (ABS_RY, |s| s.ry.into()),
        (ABS_Z, |s| s.l2.into()),
        (ABS_RZ, |s| s.r2.into()),
    ];
    for (code, f) in axes {
        if changed(f) {
            out.push(ev(Node::Pad, EV_ABS, code, f(next)));
        }
    }
    if changed(|s| s.l2.into()) {
        out.push(ev(Node::Pad, EV_KEY, BTN_TL2, i32::from(next.l2 > 0)));
    }
    if changed(|s| s.r2.into()) {
        out.push(ev(Node::Pad, EV_KEY, BTN_TR2, i32::from(next.r2 > 0)));
    }
    let hat = HATS[usize::from(next.hat.min(8))];
    let prev_hat = prev.map(|p| HATS[usize::from(p.hat.min(8))]);
    if prev_hat.is_none_or(|h| h.1 != hat.1) {
        out.push(ev(Node::Pad, EV_ABS, ABS_HAT0X, hat.1));
    }
    if prev_hat.is_none_or(|h| h.2 != hat.2) {
        out.push(ev(Node::Pad, EV_ABS, ABS_HAT0Y, hat.2));
    }

    touch_events(prev, next, &mut out);
    motion_events(prev, next, timestamp_us, &mut out);

    for node in [Node::Pad, Node::Touchpad, Node::Motion] {
        if out.iter().any(|e| e.node == node) {
            out.push(ev(node, EV_SYN, SYN_REPORT, 0));
        }
    }
    out
}

fn touch_events(prev: Option<&State>, next: &State, out: &mut Vec<NodeEvent>) {
    let t = Node::Touchpad;
    let click = next.buttons & TOUCHPAD_BUTTON != 0;
    if prev.is_none_or(|p| (p.buttons & TOUCHPAD_BUTTON != 0) != click) {
        out.push(ev(t, EV_KEY, BTN_LEFT, i32::from(click)));
    }
    if prev.is_some_and(|p| p.touches == next.touches) {
        return;
    }
    for (slot, touch) in next.touches.iter().enumerate() {
        if prev.is_some_and(|p| p.touches[slot] == *touch) {
            continue;
        }
        out.push(ev(t, EV_ABS, ABS_MT_SLOT, slot as i32));
        match touch {
            Some(touch) => {
                out.push(ev(t, EV_ABS, ABS_MT_TRACKING_ID, touch.id.into()));
                out.push(ev(t, EV_ABS, ABS_MT_POSITION_X, touch.x.into()));
                out.push(ev(t, EV_ABS, ABS_MT_POSITION_Y, touch.y.into()));
            }
            None => out.push(ev(t, EV_ABS, ABS_MT_TRACKING_ID, -1)),
        }
    }
    let down = next.touches.iter().flatten().count();
    out.push(ev(t, EV_KEY, BTN_TOUCH, i32::from(down > 0)));
    out.push(ev(t, EV_KEY, BTN_TOOL_FINGER, i32::from(down == 1)));
    out.push(ev(t, EV_KEY, BTN_TOOL_DOUBLETAP, i32::from(down == 2)));
    if let Some(first) = next.touches.iter().flatten().next() {
        out.push(ev(t, EV_ABS, ABS_X, first.x.into()));
        out.push(ev(t, EV_ABS, ABS_Y, first.y.into()));
    }
}

fn motion_events(prev: Option<&State>, next: &State, timestamp_us: u32, out: &mut Vec<NodeEvent>) {
    let m = Node::Motion;
    if prev.is_some_and(|p| p.gyro == next.gyro && p.accel == next.accel) {
        return;
    }
    out.push(ev(m, EV_MSC, MSC_TIMESTAMP, timestamp_us as i32));
    for (i, code) in [ABS_X, ABS_Y, ABS_Z].into_iter().enumerate() {
        if prev.is_none_or(|p| p.accel[i] != next.accel[i]) {
            let v = i32::from(next.accel[i]) * ACCEL_RES_PER_G / ACCEL_RAW_PER_G;
            out.push(ev(m, EV_ABS, code, v));
        }
    }
    for (i, code) in [ABS_RX, ABS_RY, ABS_RZ].into_iter().enumerate() {
        if prev.is_none_or(|p| p.gyro[i] != next.gyro[i]) {
            let v = i32::from(next.gyro[i]) * GYRO_RES_PER_DEG_S / GYRO_RAW_PER_DEG_S;
            out.push(ev(m, EV_ABS, code, v));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codes(events: &[NodeEvent], node: Node) -> Vec<(u16, u16, i32)> {
        events
            .iter()
            .filter(|e| e.node == node)
            .map(|e| (e.kind, e.code, e.value))
            .collect()
    }

    #[test]
    fn unchanged_state_writes_nothing() {
        let s = State::NEUTRAL;
        assert!(events(Some(&s), &s, 0).is_empty());
    }

    #[test]
    fn first_state_sets_every_pad_field() {
        let pad = codes(&events(None, &State::NEUTRAL, 0), Node::Pad);
        assert!(pad.contains(&(EV_ABS, ABS_X, 128)));
        assert!(pad.contains(&(EV_ABS, ABS_HAT0X, 0)));
        assert!(pad.contains(&(EV_KEY, BTN_SOUTH, 0)));
        assert_eq!(pad.last(), Some(&(EV_SYN, SYN_REPORT, 0)));
    }

    #[test]
    fn button_and_hat_change() {
        let prev = State::NEUTRAL;
        let next = State {
            buttons: 1 | 1 << 10,
            hat: 3,
            ..prev
        };
        let pad = codes(&events(Some(&prev), &next, 0), Node::Pad);
        assert_eq!(
            pad,
            vec![
                (EV_KEY, BTN_SOUTH, 1),
                (EV_KEY, BTN_MODE, 1),
                (EV_ABS, ABS_HAT0X, 1),
                (EV_ABS, ABS_HAT0Y, 1),
                (EV_SYN, SYN_REPORT, 0),
            ]
        );
    }

    #[test]
    fn touch_down_and_up() {
        let prev = State::NEUTRAL;
        let down = State {
            touches: [
                Some(Touch {
                    id: 5,
                    x: 100,
                    y: 200,
                }),
                None,
            ],
            buttons: TOUCHPAD_BUTTON,
            ..prev
        };
        let t = codes(&events(Some(&prev), &down, 0), Node::Touchpad);
        assert_eq!(t[0], (EV_KEY, BTN_LEFT, 1));
        assert!(t.contains(&(EV_ABS, ABS_MT_TRACKING_ID, 5)));
        assert!(t.contains(&(EV_KEY, BTN_TOOL_FINGER, 1)));
        assert!(codes(&events(Some(&prev), &down, 0), Node::Pad).is_empty());
        let up = codes(&events(Some(&down), &prev, 0), Node::Touchpad);
        assert!(up.contains(&(EV_ABS, ABS_MT_TRACKING_ID, -1)));
        assert!(up.contains(&(EV_KEY, BTN_TOUCH, 0)));
    }

    #[test]
    fn motion_carries_timestamp() {
        let prev = State::NEUTRAL;
        let next = State {
            gyro: [1, 2, 3],
            ..prev
        };
        let m = codes(&events(Some(&prev), &next, 77), Node::Motion);
        assert_eq!(m[0], (EV_MSC, MSC_TIMESTAMP, 77));
        assert_eq!(m.len(), 5);
    }

    #[test]
    fn motion_scales_raw_units_to_the_node() {
        let prev = State::NEUTRAL;
        let next = State {
            gyro: [16, -32768, 32767],
            accel: [8192, -32768, 32767],
            ..prev
        };
        let m = codes(&events(Some(&prev), &next, 0), Node::Motion);
        assert_eq!(
            m[1..7],
            [
                (EV_ABS, ABS_X, 8192),
                (EV_ABS, ABS_Y, -32768),
                (EV_ABS, ABS_Z, 32767),
                (EV_ABS, ABS_RX, 1024),
                (EV_ABS, ABS_RY, -GYRO_RANGE),
                (EV_ABS, ABS_RZ, 32767 * 64),
            ]
        );
    }
}

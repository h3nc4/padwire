//! The reports ViGEmBus takes and returns, built from a `PadState` without touching the driver.

use std::time::Duration;

use padwire_time::Instant;

use crate::state::{Buttons, Feedback, Motion, PadState, Touch};

/// `XUSB_REPORT`, the XInput gamepad state.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct XusbReport {
    pub buttons: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub thumb_lx: i16,
    pub thumb_ly: i16,
    pub thumb_rx: i16,
    pub thumb_ry: i16,
}

const _: () = assert!(size_of::<XusbReport>() == 12);

impl XusbReport {
    /// One unit of left stick, which no axis maps to, so it differs from every report and from ViGEmBus's zeroed cache.
    pub const PRIME: Self = Self {
        buttons: 0,
        left_trigger: 0,
        right_trigger: 0,
        thumb_lx: 1,
        thumb_ly: 0,
        thumb_rx: 0,
        thumb_ry: 0,
    };
}

/// How many times `prime_x360` submits before it gives up on reading the report back.
pub const PRIME_ATTEMPTS: u32 = 20;

/// What each of XInput's four slots reads, `None` where no pad is connected.
pub type XinputSlots = [Option<XusbReport>; 4];

/// The one slot that reads `report`, or none when no slot or several do.
pub fn only_slot(slots: &XinputSlots, report: &XusbReport) -> Option<u32> {
    let mut matching = (0..4).filter(|&i| slots[i as usize] == Some(*report));
    match (matching.next(), matching.next()) {
        (Some(slot), None) => Some(slot),
        _ => None,
    }
}

/// Brings a fresh Xbox 360 pad to `report` and returns its XInput slot, the one that read `PRIME`, since an idle pad reads neutral too.
/// ViGEmBus drops a report equal to its zeroed cache while XInput still holds the bus's init packet, so `PRIME` goes first.
pub fn prime_x360<E>(
    report: XusbReport,
    mut submit: impl FnMut(XusbReport) -> Result<(), E>,
    mut read: impl FnMut() -> Option<XinputSlots>,
) -> Result<Option<u32>, E> {
    let mut slot = None;
    for _ in 0..PRIME_ATTEMPTS {
        for r in [XusbReport::PRIME, report] {
            submit(r)?;
            let Some(slots) = read() else {
                return Ok(None);
            };
            slot = slot.or_else(|| only_slot(&slots, &XusbReport::PRIME));
            if let Some(s) = slot
                && slots[s as usize] == Some(report)
            {
                return Ok(Some(s));
            }
        }
    }
    Ok(None)
}

pub mod xusb {
    pub const DPAD_UP: u16 = 0x0001;
    pub const DPAD_DOWN: u16 = 0x0002;
    pub const DPAD_LEFT: u16 = 0x0004;
    pub const DPAD_RIGHT: u16 = 0x0008;
    pub const START: u16 = 0x0010;
    pub const BACK: u16 = 0x0020;
    pub const LEFT_THUMB: u16 = 0x0040;
    pub const RIGHT_THUMB: u16 = 0x0080;
    pub const LEFT_SHOULDER: u16 = 0x0100;
    pub const RIGHT_SHOULDER: u16 = 0x0200;
    pub const GUIDE: u16 = 0x0400;
    pub const A: u16 = 0x1000;
    pub const B: u16 = 0x2000;
    pub const X: u16 = 0x4000;
    pub const Y: u16 = 0x8000;
}

/// Scales a centre-128 axis to XInput's full signed range, keeping 128 at exactly 0.
const fn axis(v: u8) -> i16 {
    let d = v as i32 - 128;
    if d < 0 {
        (d * 256) as i16
    } else {
        (d * 32767 / 127) as i16
    }
}

/// XInput's y grows upward, the state's grows downward.
const fn axis_up(v: u8) -> i16 {
    let a = axis(v);
    if a == i16::MIN { i16::MAX } else { -a }
}

impl From<&PadState> for XusbReport {
    fn from(s: &PadState) -> Self {
        let map = [
            (Buttons::CROSS, xusb::A),
            (Buttons::CIRCLE, xusb::B),
            (Buttons::SQUARE, xusb::X),
            (Buttons::TRIANGLE, xusb::Y),
            (Buttons::L1, xusb::LEFT_SHOULDER),
            (Buttons::R1, xusb::RIGHT_SHOULDER),
            (Buttons::L3, xusb::LEFT_THUMB),
            (Buttons::R3, xusb::RIGHT_THUMB),
            (Buttons::SHARE, xusb::BACK),
            (Buttons::TOUCHPAD, xusb::BACK),
            (Buttons::OPTIONS, xusb::START),
            (Buttons::PS, xusb::GUIDE),
        ];
        let mut buttons = map
            .iter()
            .filter(|(b, _)| s.buttons.contains(*b))
            .fold(0, |acc, (_, x)| acc | x);
        let [up, right, down, left] = s.hat.directions();
        for (on, bit) in [
            (up, xusb::DPAD_UP),
            (right, xusb::DPAD_RIGHT),
            (down, xusb::DPAD_DOWN),
            (left, xusb::DPAD_LEFT),
        ] {
            if on {
                buttons |= bit;
            }
        }
        Self {
            buttons,
            left_trigger: s.l2,
            right_trigger: s.r2,
            thumb_lx: axis(s.left.x),
            thumb_ly: axis_up(s.left.y),
            thumb_rx: axis(s.right.x),
            thumb_ry: axis_up(s.right.y),
        }
    }
}

/// `DS4_REPORT_EX`, a packed 63-byte union, so a byte buffer has its layout and ABI.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ds4ReportEx(pub [u8; 63]);

const _: () = assert!(size_of::<Ds4ReportEx>() == 63);

/// Byte offsets in `DS4_REPORT_EX`.
mod ds4 {
    pub const BUTTONS: usize = 4;
    pub const SPECIAL: usize = 6;
    pub const TRIGGER_L: usize = 7;
    pub const TRIGGER_R: usize = 8;
    pub const TIMESTAMP: usize = 9;
    pub const BATTERY: usize = 11;
    pub const GYRO: usize = 12;
    pub const ACCEL: usize = 18;
    pub const BATTERY_SPECIAL: usize = 29;
    pub const TOUCH_PACKETS: usize = 32;
    pub const TOUCH: usize = 33;
}

/// A cabled pad at full charge, sent while the sender has no battery byte.
const BATTERY_FULL_CABLED: u8 = 0x1a;

fn ds4_buttons(s: &PadState) -> u16 {
    let map = [
        (Buttons::SQUARE, 1 << 4),
        (Buttons::CROSS, 1 << 5),
        (Buttons::CIRCLE, 1 << 6),
        (Buttons::TRIANGLE, 1 << 7),
        (Buttons::L1, 1 << 8),
        (Buttons::R1, 1 << 9),
        (Buttons::SHARE, 1 << 12),
        (Buttons::OPTIONS, 1 << 13),
        (Buttons::L3, 1 << 14),
        (Buttons::R3, 1 << 15),
    ];
    let mut w = map
        .iter()
        .filter(|(b, _)| s.buttons.contains(*b))
        .fold(0u16, |acc, (_, bit)| acc | bit);
    if s.l2 > 0 {
        w |= 1 << 10;
    }
    if s.r2 > 0 {
        w |= 1 << 11;
    }
    w | u16::from(s.hat.0.min(8))
}

fn put_i16(buf: &mut [u8], at: usize, v: i16) {
    buf[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

/// Writes one finger as `bIsUpTrackingNum` and three bytes of 12-bit x and y, with x in the low bits.
fn put_touch(buf: &mut [u8], at: usize, t: &Touch) {
    let x = t.x.min(0xfff);
    let y = t.y.min(0xfff);
    buf[at] = (t.id & 0x7f) | if t.down { 0 } else { 0x80 };
    buf[at + 1] = x as u8;
    buf[at + 2] = ((x >> 8) as u8) | ((y as u8 & 0x0f) << 4);
    buf[at + 3] = (y >> 4) as u8;
}

impl Ds4ReportEx {
    /// Builds the report for a state, a DS4 timestamp in 16/3 us ticks and a touch packet counter.
    pub fn new(s: &PadState, timestamp: u16, touch_counter: u8) -> Self {
        let mut b = [0u8; 63];
        b[0] = s.left.x;
        b[1] = s.left.y;
        b[2] = s.right.x;
        b[3] = s.right.y;
        b[ds4::BUTTONS..ds4::BUTTONS + 2].copy_from_slice(&ds4_buttons(s).to_le_bytes());
        b[ds4::SPECIAL] = u8::from(s.buttons.contains(Buttons::PS))
            | u8::from(s.buttons.contains(Buttons::TOUCHPAD)) << 1;
        b[ds4::TRIGGER_L] = s.l2;
        b[ds4::TRIGGER_R] = s.r2;
        b[ds4::TIMESTAMP..ds4::TIMESTAMP + 2].copy_from_slice(&timestamp.to_le_bytes());
        b[ds4::BATTERY] = 0xff;
        let motion = vigem_raw(&s.motion.unwrap_or(Motion::REST));
        for i in 0..3 {
            put_i16(&mut b, ds4::GYRO + 2 * i, motion.gyro[i]);
            put_i16(&mut b, ds4::ACCEL + 2 * i, motion.accel[i]);
        }
        b[ds4::BATTERY_SPECIAL] = s.battery.unwrap_or(BATTERY_FULL_CABLED);
        b[ds4::TOUCH_PACKETS] = 1;
        b[ds4::TOUCH] = touch_counter;
        let touches = s.touch.unwrap_or_default();
        put_touch(&mut b, ds4::TOUCH + 1, &touches[0]);
        put_touch(&mut b, ds4::TOUCH + 5, &touches[1]);
        Self(b)
    }
}

/// ViGEmBus's answer to DS4 feature report 0x02, the calibration games apply, from its `sys/Ds4Pdo.cpp`.
const VIGEM_CALIBRATION: [u8; 37] = [
    0x02, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x87, 0x22, 0x7B, 0xDD, 0xB2, 0x22, 0x47, 0xDD, 0xBD,
    0x22, 0x43, 0xDD, 0x1C, 0x02, 0x1C, 0x02, 0x7F, 0x1E, 0x2E, 0xDF, 0x60, 0x1F, 0x4C, 0xE0, 0x3A,
    0x1D, 0xC6, 0xDE, 0x08, 0x00,
];

/// Maps a calibrated value back to raw as `v * num / den + bias`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Inverse {
    num: i64,
    den: i64,
    bias: i64,
}

impl Inverse {
    fn apply(self, v: i16) -> i16 {
        let a = i64::from(v) * self.num;
        let half = self.den / 2;
        let q = if a >= 0 {
            (a + half) / self.den
        } else {
            (a - half) / self.den
        };
        (q + self.bias).clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16
    }
}

const fn le(i: usize) -> i64 {
    i16::from_le_bytes([VIGEM_CALIBRATION[i], VIGEM_CALIBRATION[i + 1]]) as i64
}

/// Gyro calibration in the USB layout, where Linux hid-sony scales `(raw - bias)` by `(speed+ + speed-) / (|plus - bias| + |minus - bias|)`.
const fn gyro_inverse(bias_at: usize, plus_at: usize) -> Inverse {
    let bias = le(bias_at);
    let span = (le(plus_at) - bias).abs() + (le(plus_at + 2) - bias).abs();
    Inverse {
        num: span,
        den: (le(19) + le(21)) * 16,
        bias,
    }
}

/// Accelerometer calibration, where hid-sony centres on the middle of the plus and minus readings and scales that span to 2 g.
const fn accel_inverse(plus_at: usize) -> Inverse {
    let span = le(plus_at) - le(plus_at + 2);
    Inverse {
        num: span,
        den: 2 * 8192,
        bias: le(plus_at) - span / 2,
    }
}

const GYRO: [Inverse; 3] = [gyro_inverse(1, 7), gyro_inverse(3, 11), gyro_inverse(5, 15)];
const ACCEL: [Inverse; 3] = [accel_inverse(23), accel_inverse(27), accel_inverse(31)];

/// The raw values that read back as `m` once a game applies ViGEmBus's calibration.
fn vigem_raw(m: &Motion) -> Motion {
    Motion {
        gyro: [0, 1, 2].map(|i| GYRO[i].apply(m.gyro[i])),
        accel: [0, 1, 2].map(|i| ACCEL[i].apply(m.accel[i])),
    }
}

/// Keeps the DS4 timestamp moving, which some games need before they accept input.
#[derive(Clone, Debug)]
pub struct Ds4Reporter {
    started: Instant,
    sent: Instant,
    state: PadState,
    touch_counter: u8,
}

impl Ds4Reporter {
    /// The 16-bit timestamp wraps after 349 ms, so the report is sent at least this often.
    pub const REPEAT: Duration = Duration::from_millis(100);

    pub fn new(now: Instant) -> Self {
        Self {
            started: now,
            sent: now,
            state: PadState::NEUTRAL,
            touch_counter: 0,
        }
    }

    pub fn report(&mut self, state: &PadState, now: Instant) -> Ds4ReportEx {
        if state.touch != self.state.touch {
            self.touch_counter = self.touch_counter.wrapping_add(1);
        }
        self.state = *state;
        self.sent = now;
        let ticks = now.saturating_duration_since(self.started).as_micros() * 3 / 16;
        Ds4ReportEx::new(&self.state, ticks as u16, self.touch_counter)
    }

    /// The last state again with a fresh timestamp, once `REPEAT` has passed since the last report.
    pub fn repeat(&mut self, now: Instant) -> Option<Ds4ReportEx> {
        (now >= self.deadline()).then(|| {
            let state = self.state;
            self.report(&state, now)
        })
    }

    pub fn deadline(&self) -> Instant {
        self.sent + Self::REPEAT
    }
}

/// Reads rumble and the lightbar from a DS4 USB output report, keeping `last` for what its flags leave out.
pub fn ds4_output(buf: &[u8], last: Feedback) -> Option<Feedback> {
    const REPORT_ID: u8 = 0x05;
    const FLAG_RUMBLE: u8 = 0x01;
    const FLAG_LIGHTBAR: u8 = 0x02;
    if buf.len() < 9 || buf[0] != REPORT_ID {
        return None;
    }
    let mut fb = last;
    if buf[1] & FLAG_RUMBLE != 0 {
        fb.small = buf[4];
        fb.large = buf[5];
    }
    if buf[1] & FLAG_LIGHTBAR != 0 {
        fb.lightbar = Some([buf[6], buf[7], buf[8]]);
    }
    Some(fb)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Hat, Stick};

    #[test]
    fn neutral_x360_is_all_zero() {
        assert_eq!(XusbReport::from(&PadState::NEUTRAL), XusbReport::default());
    }

    #[test]
    fn x360_centre_is_exactly_zero_and_prime_is_unreachable() {
        assert_eq!((axis(127), axis(128), axis(129)), (-256, 0, 258));
        assert_eq!(axis_up(128), 0);
        for v in 0..=u8::MAX {
            assert_ne!(axis(v), XusbReport::PRIME.thumb_lx, "axis {v}");
        }
    }

    /// ViGEmBus's Xbox 360 target as `sys/XusbPdo.cpp` has it, with XInput reading what the last completed request carried.
    struct FakeXusb {
        cache: XusbReport,
        xinput: XusbReport,
        pending: u32,
        submits: Vec<XusbReport>,
    }

    impl FakeXusb {
        fn new(pending: u32) -> Self {
            Self {
                cache: XusbReport::default(),
                // The init blob's stage 4 packet, which XInput reads until a report completes a request.
                xinput: XusbReport {
                    thumb_lx: -3356,
                    thumb_ly: -1869,
                    thumb_rx: -3255,
                    thumb_ry: -848,
                    ..XusbReport::default()
                },
                pending,
                submits: Vec::new(),
            }
        }

        fn submit(&mut self, r: XusbReport) -> Result<(), ()> {
            self.submits.push(r);
            if r != self.cache && self.pending > 0 {
                self.pending -= 1;
                self.cache = r;
                self.xinput = r;
            }
            Ok(())
        }
    }

    #[test]
    fn a_neutral_first_submit_never_reaches_a_fresh_pad() {
        let mut bus = FakeXusb::new(4);
        bus.submit(XusbReport::from(&PadState::NEUTRAL)).unwrap();
        assert_eq!(bus.xinput.thumb_lx, -3356);
    }

    /// An idle pad in slot 0 reads neutral, as the permanent receiver's does, and the fresh one is in slot 1.
    fn beside_idle(own: XusbReport) -> Option<XinputSlots> {
        Some([Some(XusbReport::default()), Some(own), None, None])
    }

    #[test]
    fn prime_brings_a_fresh_pad_to_exact_centre() {
        let neutral = XusbReport::from(&PadState::NEUTRAL);
        let mut bus = FakeXusb::new(4);
        let bus = std::cell::RefCell::new(&mut bus);
        let done = prime_x360(
            neutral,
            |r| bus.borrow_mut().submit(r),
            || beside_idle(bus.borrow().xinput),
        );
        assert_eq!(done, Ok(Some(1)));
        let bus = bus.into_inner();
        assert_eq!(bus.xinput, XusbReport::default());
        assert_eq!(bus.submits, [XusbReport::PRIME, neutral]);
    }

    #[test]
    fn prime_repeats_until_the_report_reads_back() {
        let neutral = XusbReport::from(&PadState::NEUTRAL);
        let mut bus = FakeXusb::new(0);
        let bus = std::cell::RefCell::new(&mut bus);
        let mut reads = 0;
        let done = prime_x360(
            neutral,
            |r| bus.borrow_mut().submit(r),
            || {
                reads += 1;
                // The bus starts with zero requests and gains one per read, so at most one submit lands between reads.
                let mut b = bus.borrow_mut();
                b.pending = 1;
                beside_idle(b.xinput)
            },
        );
        assert_eq!(done, Ok(Some(1)));
        assert_eq!(bus.into_inner().xinput, XusbReport::default());
        assert_eq!(reads, 4);
    }

    #[test]
    fn prime_never_confirms_on_an_idle_pad() {
        let neutral = XusbReport::from(&PadState::NEUTRAL);
        let mut bus = FakeXusb::new(0);
        let bus = std::cell::RefCell::new(&mut bus);
        let done = prime_x360(
            neutral,
            |r| bus.borrow_mut().submit(r),
            || beside_idle(bus.borrow().xinput),
        );
        assert_eq!(done, Ok(None));
        assert_eq!(bus.into_inner().submits.len(), 2 * PRIME_ATTEMPTS as usize);
    }

    #[test]
    fn prime_gives_up_without_a_reader_or_a_bus() {
        let neutral = XusbReport::from(&PadState::NEUTRAL);
        let mut n = 0;
        assert_eq!(prime_x360(neutral, |_| Ok::<_, ()>(()), || None), Ok(None));
        assert_eq!(
            prime_x360(
                neutral,
                |_| {
                    n += 1;
                    Ok::<_, ()>(())
                },
                || beside_idle(XusbReport::PRIME)
            ),
            Ok(None)
        );
        assert_eq!(n, 2 * PRIME_ATTEMPTS);
        assert_eq!(prime_x360(neutral, |_| Err(7), || None), Err(7));
    }

    #[test]
    fn only_slot_needs_exactly_one_match() {
        let idle = Some(XusbReport::default());
        let prime = Some(XusbReport::PRIME);
        let neutral = XusbReport::default();
        assert_eq!(
            only_slot(&[idle, prime, None, None], &XusbReport::PRIME),
            Some(1)
        );
        assert_eq!(only_slot(&[idle, idle, None, None], &neutral), None);
        assert_eq!(only_slot(&[None; 4], &neutral), None);
    }

    #[test]
    fn x360_axes_reach_both_ends_and_flip_y() {
        let s = PadState {
            left: Stick { x: 0, y: 0 },
            right: Stick { x: 255, y: 255 },
            ..PadState::NEUTRAL
        };
        let r = XusbReport::from(&s);
        assert_eq!((r.thumb_lx, r.thumb_ly), (i16::MIN, i16::MAX));
        assert_eq!((r.thumb_rx, r.thumb_ry), (i16::MAX, -i16::MAX));
    }

    #[test]
    fn x360_buttons_and_hat() {
        let s = PadState {
            buttons: Buttons::CROSS | Buttons::TRIANGLE | Buttons::PS | Buttons::OPTIONS,
            hat: Hat(1),
            l2: 7,
            r2: 200,
            ..PadState::NEUTRAL
        };
        let r = XusbReport::from(&s);
        assert_eq!(
            r.buttons,
            xusb::A | xusb::Y | xusb::GUIDE | xusb::START | xusb::DPAD_UP | xusb::DPAD_RIGHT
        );
        assert_eq!((r.left_trigger, r.right_trigger), (7, 200));
    }

    #[test]
    fn neutral_ds4_report() {
        let r = Ds4ReportEx::new(&PadState::NEUTRAL, 0x1234, 0).0;
        assert_eq!(r[0..4], [0x80; 4]);
        assert_eq!(u16::from_le_bytes([r[4], r[5]]), 0x8);
        assert_eq!(r[9..11], [0x34, 0x12]);
        assert_eq!(r[ds4::BATTERY_SPECIAL], BATTERY_FULL_CABLED);
        assert_eq!(r[ds4::TOUCH + 1] & 0x80, 0x80);
        assert_eq!(r[ds4::TOUCH + 5] & 0x80, 0x80);
    }

    #[test]
    fn ds4_buttons_triggers_and_touch() {
        let s = PadState {
            buttons: Buttons::CROSS | Buttons::R3 | Buttons::PS | Buttons::TOUCHPAD,
            hat: Hat::LEFT,
            l2: 1,
            touch: Some([
                Touch {
                    id: 5,
                    down: true,
                    x: 0x123,
                    y: 0x3ab,
                },
                Touch::default(),
            ]),
            battery: Some(0x07),
            ..PadState::NEUTRAL
        };
        let r = Ds4ReportEx::new(&s, 0, 9).0;
        assert_eq!(
            u16::from_le_bytes([r[4], r[5]]),
            (1 << 5) | (1 << 15) | (1 << 10) | 6
        );
        assert_eq!(r[ds4::SPECIAL], 0b11);
        assert_eq!(r[ds4::BATTERY_SPECIAL], 0x07);
        assert_eq!(r[ds4::TOUCH], 9);
        assert_eq!(r[ds4::TOUCH + 1..ds4::TOUCH + 5], [0x05, 0x23, 0xb1, 0x3a]);
    }

    /// hid-sony's forward calibration, written out separately from the inverse.
    fn hid_sony_gyro(raw: i16, axis: usize) -> f64 {
        let (bias, plus, minus) = [(1, 7, 9), (3, 11, 13), (5, 15, 17)][axis];
        let speed = le(19) + le(21);
        let span = (le(plus) - le(bias)).abs() + (le(minus) - le(bias)).abs();
        (i64::from(raw) - le(bias)) as f64 * (speed * 1024) as f64 / span as f64 / 64.0
    }

    fn hid_sony_accel(raw: i16, axis: usize) -> f64 {
        let plus = 23 + 4 * axis;
        let range = le(plus) - le(plus + 2);
        let bias = le(plus) - range / 2;
        (i64::from(raw) - bias) as f64 * (2 * 8192) as f64 / range as f64
    }

    #[test]
    fn calibration_inverse_reads_back_through_hid_sony() {
        for v in [-20000i16, -4096, -1, 0, 1, 16, 8192, 20000] {
            for axis in 0..3 {
                let m = Motion {
                    gyro: [v; 3],
                    accel: [v; 3],
                };
                let raw = vigem_raw(&m);
                let g = hid_sony_gyro(raw.gyro[axis], axis);
                let a = hid_sony_accel(raw.accel[axis], axis);
                assert!((g - f64::from(v)).abs() <= 1.0, "gyro {axis} {v} read {g}");
                assert!((a - f64::from(v)).abs() <= 1.1, "accel {axis} {v} read {a}");
            }
        }
    }

    #[test]
    fn calibration_matches_sunshine_scales() {
        // Sunshine divides by these per-axis scales after converting, which is the same inverse.
        let gyro = [0.977596, 0.972370, 0.971550];
        let accel = [1.010796, 1.014614, 1.024768];
        for i in 0..3 {
            let g = GYRO[i].den as f64 / GYRO[i].num as f64;
            let a = ACCEL[i].den as f64 / ACCEL[i].num as f64;
            assert!((g - gyro[i]).abs() < 1e-5, "gyro {i} {g}");
            assert!((a - accel[i]).abs() < 1e-5, "accel {i} {a}");
        }
        assert_eq!(ACCEL.map(|c| c.bias), [-297, -42, -512]);
    }

    #[test]
    fn ds4_report_repeats_every_100_ms_with_a_moving_timestamp() {
        use padwire_time::{Clock, FakeClock};
        let clock = FakeClock::new();
        let mut r = Ds4Reporter::new(clock.now());
        let pressed = PadState {
            buttons: Buttons::CROSS,
            ..PadState::NEUTRAL
        };
        clock.advance(Duration::from_millis(4));
        let first = r.report(&pressed, clock.now()).0;
        assert_eq!(first[9..11], 750u16.to_le_bytes());
        clock.advance(Duration::from_millis(99));
        assert_eq!(r.repeat(clock.now()), None);
        clock.advance(Duration::from_millis(1));
        let again = r.repeat(clock.now()).unwrap().0;
        assert_eq!(again[9..11], (750u16 + 18750).to_le_bytes());
        assert_eq!(again[..9], first[..9]);
        assert_eq!(r.deadline(), clock.now() + Ds4Reporter::REPEAT);
        clock.advance(Duration::from_millis(400));
        let wrapped = r.repeat(clock.now()).unwrap().0;
        let ticks = (504_000u32 * 3 / 16) as u16;
        assert_eq!(wrapped[9..11], ticks.to_le_bytes());
    }

    #[test]
    fn touch_counter_moves_only_when_touch_changes() {
        let now = Instant::ZERO;
        let mut r = Ds4Reporter::new(now);
        let touched = PadState {
            touch: Some(
                [Touch {
                    id: 1,
                    down: true,
                    x: 10,
                    y: 10,
                }; 2],
            ),
            ..PadState::NEUTRAL
        };
        assert_eq!(r.report(&touched, now).0[ds4::TOUCH], 1);
        assert_eq!(r.report(&touched, now).0[ds4::TOUCH], 1);
        assert_eq!(r.report(&PadState::NEUTRAL, now).0[ds4::TOUCH], 2);
    }

    #[test]
    fn output_report_keeps_what_flags_leave_out() {
        let mut buf = [0u8; 64];
        buf[0] = 0x05;
        buf[1] = 0x01;
        buf[4] = 10;
        buf[5] = 200;
        buf[6..9].copy_from_slice(&[1, 2, 3]);
        let last = Feedback {
            large: 0,
            small: 0,
            lightbar: Some([9, 9, 9]),
        };
        let fb = ds4_output(&buf, last).unwrap();
        assert_eq!(
            fb,
            Feedback {
                large: 200,
                small: 10,
                lightbar: Some([9, 9, 9])
            }
        );
        buf[1] = 0x02;
        buf[4] = 0;
        assert_eq!(ds4_output(&buf, fb).unwrap().lightbar, Some([1, 2, 3]));
        assert_eq!(ds4_output(&buf, fb).unwrap().small, 10);
        buf[0] = 0x11;
        assert_eq!(ds4_output(&buf, fb), None);
    }
}

//! The pad state, laid out field for field like the state message in docs/protocol.md.

/// Button bits in the order of the protocol's buttons field.
pub mod button {
    pub const CROSS: u32 = 1 << 0;
    pub const CIRCLE: u32 = 1 << 1;
    pub const SQUARE: u32 = 1 << 2;
    pub const TRIANGLE: u32 = 1 << 3;
    pub const L1: u32 = 1 << 4;
    pub const R1: u32 = 1 << 5;
    pub const L3: u32 = 1 << 6;
    pub const R3: u32 = 1 << 7;
    pub const SHARE: u32 = 1 << 8;
    pub const OPTIONS: u32 = 1 << 9;
    pub const PS: u32 = 1 << 10;
    pub const TOUCHPAD: u32 = 1 << 11;
}

pub const HAT_CENTRED: u8 = 8;
pub const STICK_CENTRE: u8 = 128;

/// One touch, which `to_bytes` encodes as the protocol's 4-byte touch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Touch {
    /// The kernel's tracking id, low 7 bits.
    pub id: u8,
    pub down: bool,
    /// 12 bits each.
    pub x: u16,
    pub y: u16,
}

impl Touch {
    pub fn to_bytes(self) -> [u8; 4] {
        let id = (self.id & 0x7f) | if self.down { 0x80 } else { 0 };
        let xy = u32::from(self.x & 0xfff) | (u32::from(self.y & 0xfff) << 12);
        let b = xy.to_le_bytes();
        [id, b[0], b[1], b[2]]
    }
}

/// Battery level from 0 to 10 and whether it is charging.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Battery {
    pub level: u8,
    pub charging: bool,
}

impl Battery {
    pub fn to_byte(self) -> u8 {
        self.level.min(10) | if self.charging { 0x10 } else { 0 }
    }
}

/// Every field of the state message apart from the header, sequence, time and feedback sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PadState {
    pub buttons: u32,
    /// Left x, left y, right x, right y, with y growing downward.
    pub sticks: [u8; 4],
    pub l2: u8,
    pub r2: u8,
    /// 0 up, then clockwise to 7 up-left, 8 centred.
    pub hat: u8,
    pub battery: Option<Battery>,
    /// `None` while the kernel doesn't expose a motion node, which clears the motion flag.
    pub gyro: Option<[i16; 3]>,
    pub accel: Option<[i16; 3]>,
    pub touches: Option<[Touch; 2]>,
}

impl Default for PadState {
    fn default() -> Self {
        Self::NEUTRAL
    }
}

impl PadState {
    pub const NEUTRAL: Self = Self {
        buttons: 0,
        sticks: [STICK_CENTRE; 4],
        l2: 0,
        r2: 0,
        hat: HAT_CENTRED,
        battery: None,
        gyro: None,
        accel: None,
        touches: None,
    };

    /// Flags of the state message, which say which optional fields are valid.
    pub fn flags(&self) -> u16 {
        let motion = self.gyro.is_some() && self.accel.is_some();
        u16::from(motion)
            | (u16::from(self.touches.is_some()) << 1)
            | (u16::from(self.battery.is_some()) << 2)
    }

    /// True while a button, trigger, stick or the hat is off rest, which picks the 250 Hz send rate.
    pub fn is_active(&self, stick_deadzone: u8) -> bool {
        let off = |v: u8| v.abs_diff(STICK_CENTRE) > stick_deadzone;
        self.buttons != 0
            || self.l2 != 0
            || self.r2 != 0
            || self.hat != HAT_CENTRED
            || self.sticks.iter().any(|&v| off(v))
    }
}

/// What the pad can do, as the hello message's capability flags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Caps {
    pub motion: bool,
    pub touchpad: bool,
    pub rumble: bool,
    pub lightbar: bool,
}

impl Caps {
    pub fn flags(&self) -> u16 {
        u16::from(self.motion)
            | (u16::from(self.touchpad) << 1)
            | (u16::from(self.rumble) << 2)
            | (u16::from(self.lightbar) << 3)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touch_packs_x_low() {
        let t = Touch {
            id: 0x85,
            down: true,
            x: 0xabc,
            y: 0x123,
        };
        assert_eq!(t.to_bytes(), [0x85, 0xbc, 0x3a, 0x12]);
        assert_eq!(Touch { down: false, ..t }.to_bytes()[0], 0x05);
    }

    #[test]
    fn flags_follow_present_fields() {
        let mut s = PadState::NEUTRAL;
        assert_eq!(s.flags(), 0);
        s.gyro = Some([0; 3]);
        assert_eq!(s.flags(), 0);
        s.accel = Some([0; 3]);
        s.battery = Some(Battery {
            level: 12,
            charging: true,
        });
        assert_eq!(s.flags(), 0b101);
        assert_eq!(s.battery.unwrap().to_byte(), 0x1a);
    }

    #[test]
    fn neutral_is_at_rest() {
        assert!(!PadState::NEUTRAL.is_active(0));
        let s = PadState {
            sticks: [130, 128, 128, 128],
            ..PadState::NEUTRAL
        };
        assert!(!s.is_active(4));
        assert!(s.is_active(1));
    }
}

//! The pad state a backend submits and the feedback it returns, shaped after the state and feedback messages in docs/protocol.md.

/// Button bits, numbered as in the state message.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Buttons(pub u32);

impl Buttons {
    pub const CROSS: Self = Self(1 << 0);
    pub const CIRCLE: Self = Self(1 << 1);
    pub const SQUARE: Self = Self(1 << 2);
    pub const TRIANGLE: Self = Self(1 << 3);
    pub const L1: Self = Self(1 << 4);
    pub const R1: Self = Self(1 << 5);
    pub const L3: Self = Self(1 << 6);
    pub const R3: Self = Self(1 << 7);
    pub const SHARE: Self = Self(1 << 8);
    pub const OPTIONS: Self = Self(1 << 9);
    pub const PS: Self = Self(1 << 10);
    pub const TOUCHPAD: Self = Self(1 << 11);

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl core::ops::BitOr for Buttons {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

/// A stick, 128 is centre on both axes and y grows downward.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Stick {
    pub x: u8,
    pub y: u8,
}

impl Stick {
    pub const CENTRE: Self = Self { x: 128, y: 128 };
}

impl Default for Stick {
    fn default() -> Self {
        Self::CENTRE
    }
}

/// The hat as the state message encodes it, counting clockwise from 0 up to 7 up-left, with 8 for centred.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Hat(pub u8);

impl Hat {
    pub const UP: Self = Self(0);
    pub const RIGHT: Self = Self(2);
    pub const DOWN: Self = Self(4);
    pub const LEFT: Self = Self(6);
    pub const CENTRED: Self = Self(8);

    /// Up, right, down and left as booleans, with any value above 7 read as centred.
    pub const fn directions(self) -> [bool; 4] {
        match self.0 {
            0 => [true, false, false, false],
            1 => [true, true, false, false],
            2 => [false, true, false, false],
            3 => [false, true, true, false],
            4 => [false, false, true, false],
            5 => [false, false, true, true],
            6 => [false, false, false, true],
            7 => [true, false, false, true],
            _ => [false; 4],
        }
    }
}

impl Default for Hat {
    fn default() -> Self {
        Self::CENTRED
    }
}

/// Motion in the units of an ideally calibrated DS4: 16 per degree per second and 8192 per g.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Motion {
    pub gyro: [i16; 3],
    pub accel: [i16; 3],
}

impl Motion {
    /// At rest and lying flat, which DS4 games expect when the sender has no motion.
    pub const REST: Self = Self {
        gyro: [0, 0, 0],
        accel: [0, 8192, 0],
    };
}

/// One touch slot, with x and y on the DS4 touchpad's 1920 by 943 grid.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Touch {
    /// Tracking id, 7 bits.
    pub id: u8,
    pub down: bool,
    pub x: u16,
    pub y: u16,
}

/// The whole pad as one state message holds it. `None` marks a field whose flag says it is not valid.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PadState {
    pub buttons: Buttons,
    pub left: Stick,
    pub right: Stick,
    pub l2: u8,
    pub r2: u8,
    pub hat: Hat,
    /// Level 0 to 10 in the low 4 bits, and bit 4 set while charging.
    pub battery: Option<u8>,
    pub motion: Option<Motion>,
    pub touch: Option<[Touch; 2]>,
}

impl PadState {
    pub const NEUTRAL: Self = Self {
        buttons: Buttons(0),
        left: Stick::CENTRE,
        right: Stick::CENTRE,
        l2: 0,
        r2: 0,
        hat: Hat::CENTRED,
        battery: None,
        motion: None,
        touch: None,
    };
}

/// The virtual pad type, numbered as in the hello-ack's pad field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PadKind {
    X360 = 1,
    Ds4 = 2,
}

impl PadKind {
    pub const fn from_wire(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::X360),
            2 => Some(Self::Ds4),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::X360 => "x360",
            Self::Ds4 => "ds4",
        }
    }
}

/// What a game asked the pad for. An Xbox 360 pad has no lightbar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Feedback {
    pub large: u8,
    pub small: u8,
    pub lightbar: Option<[u8; 3]>,
}

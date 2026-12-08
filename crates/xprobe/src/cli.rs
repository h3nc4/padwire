//! Argument parsing and the output line format.

pub const USAGE: &str = "usage: padwire-xprobe watch [--pad N] [--poll-ms MS] [--for-ms MS]
       padwire-xprobe rumble LEFT RIGHT [--pad N] [--for-ms MS]
       padwire-xprobe scan";

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Watch {
        pad: u32,
        poll_ms: u64,
        for_ms: Option<u64>,
    },
    Rumble {
        pad: u32,
        left: u16,
        right: u16,
        for_ms: Option<u64>,
    },
    Scan,
}

/// The fields of `XINPUT_GAMEPAD` with the packet number, independent of `windows-sys`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pad {
    pub packet: u32,
    pub buttons: u16,
    pub lt: u8,
    pub rt: u8,
    pub lx: i16,
    pub ly: i16,
    pub rx: i16,
    pub ry: i16,
}

/// `XINPUT_GAMEPAD_*` bits and their names in output.
const BUTTONS: [(u16, &str); 14] = [
    (0x0001, "up"),
    (0x0002, "down"),
    (0x0004, "left"),
    (0x0008, "right"),
    (0x0010, "start"),
    (0x0020, "back"),
    (0x0040, "ls"),
    (0x0080, "rs"),
    (0x0100, "lb"),
    (0x0200, "rb"),
    (0x1000, "a"),
    (0x2000, "b"),
    (0x4000, "x"),
    (0x8000, "y"),
];

pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Command, String> {
    let mut args = args.into_iter();
    let verb = args.next().ok_or_else(String::new)?;
    let mut positional = Vec::new();
    let (mut pad, mut poll_ms, mut for_ms) = (0u32, 1u64, None);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("{name} needs a value"));
        match arg.as_str() {
            "--pad" => pad = number("--pad", &value("--pad")?)?,
            "--poll-ms" => poll_ms = number("--poll-ms", &value("--poll-ms")?)?,
            "--for-ms" => for_ms = Some(number("--for-ms", &value("--for-ms")?)?),
            "-h" | "--help" => return Err(String::new()),
            s if s.starts_with("--") => return Err(format!("unknown option `{s}`")),
            _ => positional.push(arg),
        }
    }
    if pad > 3 {
        return Err("--pad is 0 to 3".into());
    }
    match (verb.as_str(), positional.as_slice()) {
        ("watch", []) => Ok(Command::Watch {
            pad,
            poll_ms,
            for_ms,
        }),
        ("rumble", [left, right]) => Ok(Command::Rumble {
            pad,
            left: number("LEFT", left)?,
            right: number("RIGHT", right)?,
            for_ms,
        }),
        ("scan", []) => Ok(Command::Scan),
        ("watch" | "rumble" | "scan", _) => Err(format!("wrong arguments for {verb}")),
        ("-h" | "--help", _) => Err(String::new()),
        _ => Err(format!("unknown command `{verb}`")),
    }
}

fn number<T: std::str::FromStr>(name: &str, value: &str) -> Result<T, String> {
    value
        .parse()
        .map_err(|_| format!("{name} `{value}` is not a number in range"))
}

/// One line per changed packet: `t_us=... pad=N packet=... buttons=0x.... held=a+lb lt=.. rt=.. lx=.. ly=.. rx=.. ry=..`.
pub fn state_line(t_us: u64, index: u32, pad: &Pad) -> String {
    let held: Vec<&str> = BUTTONS
        .iter()
        .filter(|(bit, _)| pad.buttons & bit != 0)
        .map(|(_, name)| *name)
        .collect();
    let held = if held.is_empty() {
        "-".into()
    } else {
        held.join("+")
    };
    format!(
        "t_us={t_us} pad={index} packet={} buttons={:#06x} held={held} lt={} rt={} lx={} ly={} rx={} ry={}",
        pad.packet, pad.buttons, pad.lt, pad.rt, pad.lx, pad.ly, pad.rx, pad.ry
    )
}

pub fn absent_line(t_us: u64, index: u32, error: u32) -> String {
    format!("t_us={t_us} pad={index} absent error={error}")
}

pub fn rumble_line(t_us: u64, index: u32, left: u16, right: u16, error: u32) -> String {
    format!("t_us={t_us} pad={index} rumble left={left} right={right} error={error}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Result<Command, String> {
        parse(s.split_whitespace().map(String::from))
    }

    #[test]
    fn parses_commands() {
        assert_eq!(
            args("watch"),
            Ok(Command::Watch {
                pad: 0,
                poll_ms: 1,
                for_ms: None
            })
        );
        assert_eq!(
            args("watch --pad 2 --poll-ms 4 --for-ms 1000"),
            Ok(Command::Watch {
                pad: 2,
                poll_ms: 4,
                for_ms: Some(1000)
            })
        );
        assert_eq!(
            args("rumble 65535 0 --for-ms 200"),
            Ok(Command::Rumble {
                pad: 0,
                left: 65535,
                right: 0,
                for_ms: Some(200)
            })
        );
        assert_eq!(args("scan"), Ok(Command::Scan));
    }

    #[test]
    fn rejects_bad_arguments() {
        for bad in [
            "",
            "watch x",
            "rumble 1",
            "rumble 65536 0",
            "watch --pad 4",
            "watch --bogus",
            "fly",
            "watch --pad",
        ] {
            assert!(args(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn formats_lines() {
        let pad = Pad {
            packet: 7,
            buttons: 0x1000 | 0x0100 | 0x0001,
            lt: 0,
            rt: 255,
            lx: -32768,
            ly: 0,
            rx: 32767,
            ry: -1,
        };
        assert_eq!(
            state_line(12, 0, &pad),
            "t_us=12 pad=0 packet=7 buttons=0x1101 held=up+lb+a lt=0 rt=255 lx=-32768 ly=0 rx=32767 ry=-1"
        );
        assert!(state_line(0, 1, &Pad::default()).contains("held=- "));
        assert_eq!(absent_line(5, 3, 1167), "t_us=5 pad=3 absent error=1167");
        assert_eq!(
            rumble_line(5, 0, 1, 2, 0),
            "t_us=5 pad=0 rumble left=1 right=2 error=0"
        );
    }
}

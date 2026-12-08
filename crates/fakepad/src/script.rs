//! The script format that docs/testing.md describes: one step per line, `<wait-ms> <id> [field=value]...`.

use crate::state::{BUTTONS, HATS, State, TOUCH_MAX_X, TOUCH_MAX_Y, Touch};
use std::collections::HashSet;
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub line: usize,
    pub wait_ms: u64,
    pub id: String,
    pub state: State,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ParseError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for ParseError {}

/// Parses a whole script. Each step starts from the state of the step before it.
pub fn parse(text: &str) -> Result<Vec<Step>, ParseError> {
    let mut steps = Vec::new();
    let mut ids = HashSet::new();
    let mut state = State::NEUTRAL;
    for (index, raw) in text.lines().enumerate() {
        let line = index + 1;
        let err = |message: String| ParseError { line, message };
        let body = raw.split('#').next().unwrap_or_default();
        let mut words = body.split_whitespace();
        let Some(wait) = words.next() else { continue };
        let wait_ms = wait.parse().map_err(|_| {
            err(format!(
                "wait `{wait}` is not a whole number of milliseconds"
            ))
        })?;
        let id = words.next().ok_or_else(|| err("missing step id".into()))?;
        if id.contains('=') {
            return Err(err(format!("step id `{id}` contains `=`")));
        }
        if !ids.insert(id.to_owned()) {
            return Err(err(format!("step id `{id}` is used twice")));
        }
        for word in words {
            apply(&mut state, word).map_err(err)?;
        }
        steps.push(Step {
            line,
            wait_ms,
            id: id.to_owned(),
            state,
        });
    }
    Ok(steps)
}

fn apply(state: &mut State, word: &str) -> Result<(), String> {
    if word == "neutral" {
        *state = State::NEUTRAL;
        return Ok(());
    }
    let (key, value) = word
        .split_once('=')
        .ok_or_else(|| format!("`{word}` is neither `neutral` nor field=value"))?;
    match key {
        "buttons" => state.buttons = buttons(value)?,
        "press" => state.buttons |= buttons(value)?,
        "release" => state.buttons &= !buttons(value)?,
        "lx" => state.lx = number(key, value)?,
        "ly" => state.ly = number(key, value)?,
        "rx" => state.rx = number(key, value)?,
        "ry" => state.ry = number(key, value)?,
        "l2" => state.l2 = number(key, value)?,
        "r2" => state.r2 = number(key, value)?,
        "hat" => state.hat = hat(value)?,
        "gyro" => state.gyro = triple(key, value)?,
        "accel" => state.accel = triple(key, value)?,
        "touch0" => state.touches[0] = touch(value)?,
        "touch1" => state.touches[1] = touch(value)?,
        _ => return Err(format!("unknown field `{key}`")),
    }
    Ok(())
}

fn buttons(value: &str) -> Result<u32, String> {
    if value == "none" {
        return Ok(0);
    }
    value.split('+').try_fold(0, |acc, name| {
        BUTTONS
            .iter()
            .position(|b| *b == name)
            .map(|bit| acc | 1 << bit)
            .ok_or_else(|| format!("unknown button `{name}`"))
    })
}

fn number<T: std::str::FromStr>(key: &str, value: &str) -> Result<T, String> {
    value
        .parse()
        .map_err(|_| format!("`{value}` is out of range for {key}"))
}

fn hat(value: &str) -> Result<u8, String> {
    if let Some(index) = HATS.iter().position(|h| h.0 == value) {
        return Ok(index as u8);
    }
    match value.parse::<u8>() {
        Ok(n) if n <= 8 => Ok(n),
        _ => Err(format!("hat `{value}` is not 0 to 8 or a direction")),
    }
}

fn triple(key: &str, value: &str) -> Result<[i16; 3], String> {
    let parts: Vec<&str> = value.split(',').collect();
    let [x, y, z] = parts[..] else {
        return Err(format!("{key} needs three comma-separated values"));
    };
    Ok([number(key, x)?, number(key, y)?, number(key, z)?])
}

fn touch(value: &str) -> Result<Option<Touch>, String> {
    if value == "up" {
        return Ok(None);
    }
    let parts: Vec<&str> = value.split(',').collect();
    let [id, x, y] = parts[..] else {
        return Err("a touch is `up` or id,x,y".into());
    };
    let touch = Touch {
        id: number("touch id", id)?,
        x: number("touch x", x)?,
        y: number("touch y", y)?,
    };
    if touch.id > 127 || touch.x > TOUCH_MAX_X || touch.y > TOUCH_MAX_Y {
        return Err(format!(
            "touch `{value}` is outside id 0-127, x 0-{TOUCH_MAX_X}, y 0-{TOUCH_MAX_Y}"
        ));
    }
    Ok(Some(touch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_carry_state_forward() {
        let steps = parse(
            "# a comment\n\
             0 start\n\
             \n\
             16 a buttons=cross+r1 lx=0 # trailing\n\
             8 b release=cross hat=down-left r2=255\n\
             4 c neutral press=ps\n",
        )
        .unwrap();
        assert_eq!(steps.len(), 4);
        assert_eq!(steps[0].state, State::NEUTRAL);
        assert_eq!(steps[1].line, 4);
        assert_eq!(steps[1].wait_ms, 16);
        assert_eq!(steps[1].state.buttons, 1 | (1 << 5));
        assert_eq!(steps[1].state.lx, 0);
        assert_eq!(steps[2].state.buttons, 1 << 5);
        assert_eq!(steps[2].state.lx, 0);
        assert_eq!(steps[2].state.hat, 5);
        assert_eq!(steps[2].state.r2, 255);
        assert_eq!(
            steps[3].state,
            State {
                buttons: 1 << 10,
                ..State::NEUTRAL
            }
        );
    }

    #[test]
    fn motion_and_touch() {
        let steps =
            parse("0 m gyro=1,-2,3 accel=-32768,0,32767 touch0=3,1919,941 touch1=up").unwrap();
        let s = steps[0].state;
        assert_eq!(s.gyro, [1, -2, 3]);
        assert_eq!(s.accel, [-32768, 0, 32767]);
        assert_eq!(
            s.touches[0],
            Some(Touch {
                id: 3,
                x: 1919,
                y: 941
            })
        );
        assert_eq!(s.touches[1], None);
    }

    #[test]
    fn errors_name_the_line() {
        let cases = [
            ("x a", "not a whole number"),
            ("0", "missing step id"),
            ("0 a\n0 a", "used twice"),
            ("0 a lx=256", "out of range"),
            ("0 a buttons=start", "unknown button"),
            ("0 a hat=9", "not 0 to 8"),
            ("0 a touch0=1,1920,0", "outside"),
            ("0 a gyro=1,2", "three"),
            ("0 a bogus=1", "unknown field"),
            ("0 a lx", "neither"),
        ];
        for (text, needle) in cases {
            let e = parse(text).unwrap_err();
            assert!(e.message.contains(needle), "{text}: {e}");
            assert_eq!(e.line, text.lines().count());
        }
    }

    #[test]
    fn example_script_parses() {
        let steps = parse(include_str!("../scripts/smoke.pad")).unwrap();
        assert!(steps.len() > 3);
    }
}

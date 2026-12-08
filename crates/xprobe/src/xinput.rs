//! The XInput calls, through `windows-sys`.

use crate::cli::{self, Command, Pad};
use std::process::ExitCode;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::UI::Input::XboxController::{
    XINPUT_STATE, XINPUT_VIBRATION, XInputGetState, XInputSetState,
};

fn get(index: u32) -> Result<Pad, u32> {
    // SAFETY: XINPUT_STATE is plain integers, for which all-zero bytes are valid.
    let mut state: XINPUT_STATE = unsafe { std::mem::zeroed() };
    // SAFETY: `state` is a valid XINPUT_STATE for XInput to fill.
    let error = unsafe { XInputGetState(index, &mut state) };
    if error != ERROR_SUCCESS {
        return Err(error);
    }
    let g = state.Gamepad;
    Ok(Pad {
        packet: state.dwPacketNumber,
        buttons: g.wButtons,
        lt: g.bLeftTrigger,
        rt: g.bRightTrigger,
        lx: g.sThumbLX,
        ly: g.sThumbLY,
        rx: g.sThumbRX,
        ry: g.sThumbRY,
    })
}

fn set(index: u32, left: u16, right: u16) -> u32 {
    let vibration = XINPUT_VIBRATION {
        wLeftMotorSpeed: left,
        wRightMotorSpeed: right,
    };
    // SAFETY: `vibration` is a valid XINPUT_VIBRATION that XInput only reads.
    unsafe { XInputSetState(index, &vibration) }
}

pub fn run(command: Command) -> ExitCode {
    let start = Instant::now();
    let t_us = || start.elapsed().as_micros() as u64;
    match command {
        Command::Watch {
            pad,
            poll_ms,
            for_ms,
        } => {
            let deadline = for_ms.map(|ms| start + Duration::from_millis(ms));
            let mut last: Option<Result<Pad, u32>> = None;
            while deadline.is_none_or(|d| Instant::now() < d) {
                let now = get(pad);
                let changed = match (&last, &now) {
                    (Some(Ok(a)), Ok(b)) => a.packet != b.packet,
                    (Some(Err(a)), Err(b)) => a != b,
                    _ => true,
                };
                if changed {
                    match &now {
                        Ok(state) => println!("{}", cli::state_line(t_us(), pad, state)),
                        Err(error) => println!("{}", cli::absent_line(t_us(), pad, *error)),
                    }
                    last = Some(now);
                }
                std::thread::sleep(Duration::from_millis(poll_ms));
            }
            ExitCode::SUCCESS
        }
        Command::Rumble {
            pad,
            left,
            right,
            for_ms,
        } => {
            let error = set(pad, left, right);
            println!("{}", cli::rumble_line(t_us(), pad, left, right, error));
            if error != ERROR_SUCCESS {
                return ExitCode::FAILURE;
            }
            if let Some(ms) = for_ms {
                std::thread::sleep(Duration::from_millis(ms));
                let error = set(pad, 0, 0);
                println!("{}", cli::rumble_line(t_us(), pad, 0, 0, error));
                if error != ERROR_SUCCESS {
                    return ExitCode::FAILURE;
                }
            }
            ExitCode::SUCCESS
        }
        Command::Scan => {
            let mut any = false;
            for index in 0..4 {
                match get(index) {
                    Ok(state) => {
                        any = true;
                        println!("{}", cli::state_line(t_us(), index, &state));
                    }
                    Err(error) => println!("{}", cli::absent_line(t_us(), index, error)),
                }
            }
            if any {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
    }
}

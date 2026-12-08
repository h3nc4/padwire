//! A backend that writes each event as a JSON line instead of driving a pad, for Linux and the tests.

use std::io::Write;

use padwire_time::Instant;

use crate::backend::{Backend, Error, FeedbackHub, FeedbackSink};
use crate::state::{Feedback, PadKind, PadState, Touch};

pub struct NullBackend<W: Write> {
    out: W,
    plugged: Option<PadKind>,
    pads: usize,
    hub: FeedbackHub,
}

impl<W: Write> NullBackend<W> {
    pub fn new(out: W, sink: FeedbackSink) -> Self {
        Self {
            out,
            plugged: None,
            pads: 0,
            hub: FeedbackHub::new(sink),
        }
    }

    /// Acts as a game setting rumble or the lightbar on the plugged pad.
    pub fn inject_feedback(&self, fb: Feedback) {
        if self.plugged.is_some() {
            self.hub.offer(self.pads, fb);
        }
    }

    pub fn into_inner(self) -> W {
        self.out
    }

    fn line(&mut self, text: &str) -> Result<(), Error> {
        writeln!(self.out, "{text}")
            .and_then(|()| self.out.flush())
            .map_err(|e| Error::Io(e.kind()))
    }
}

fn opt<T>(v: Option<T>, f: impl FnOnce(T) -> String) -> String {
    v.map_or_else(|| "null".to_owned(), f)
}

fn touch(t: &Touch) -> String {
    format!(
        "{{\"id\":{},\"down\":{},\"x\":{},\"y\":{}}}",
        t.id, t.down, t.x, t.y
    )
}

/// One state as a JSON object, keyed after the state message's fields.
pub fn state_json(kind: PadKind, s: &PadState) -> String {
    format!(
        concat!(
            "{{\"event\":\"state\",\"pad\":\"{}\",\"buttons\":{},",
            "\"lx\":{},\"ly\":{},\"rx\":{},\"ry\":{},\"l2\":{},\"r2\":{},\"hat\":{},",
            "\"battery\":{},\"gyro\":{},\"accel\":{},\"touch\":{}}}"
        ),
        kind.name(),
        s.buttons.0,
        s.left.x,
        s.left.y,
        s.right.x,
        s.right.y,
        s.l2,
        s.r2,
        s.hat.0,
        opt(s.battery, |b| b.to_string()),
        opt(s.motion, |m| format!("{:?}", m.gyro)),
        opt(s.motion, |m| format!("{:?}", m.accel)),
        opt(s.touch, |t| format!("[{},{}]", touch(&t[0]), touch(&t[1]))),
    )
}

impl<W: Write> Backend for NullBackend<W> {
    fn plug(&mut self, kind: PadKind) -> Result<(), Error> {
        self.unplug();
        self.pads += 1;
        self.plugged = Some(kind);
        self.hub.start(self.pads);
        self.line(&format!(
            "{{\"event\":\"plug\",\"pad\":\"{}\"}}",
            kind.name()
        ))
    }

    fn unplug(&mut self) {
        if let Some(kind) = self.plugged.take() {
            self.hub.stop();
            // A lost unplug line shows up as a missing event in the log, which is what a test reads.
            let _ = self.line(&format!(
                "{{\"event\":\"unplug\",\"pad\":\"{}\"}}",
                kind.name()
            ));
        }
    }

    fn plugged(&self) -> Option<PadKind> {
        self.plugged
    }

    fn submit(&mut self, state: &PadState) -> Result<(), Error> {
        let kind = self.plugged.ok_or(Error::NotPlugged)?;
        self.line(&state_json(kind, state))
    }

    fn tick(&mut self) -> Result<(), Error> {
        Ok(())
    }

    fn deadline(&self) -> Option<Instant> {
        None
    }

    fn probe_rumble(&mut self, on: bool) -> Result<(), Error> {
        let level = if on { u8::MAX } else { 0 };
        self.inject_feedback(Feedback {
            large: level,
            small: level,
            lightbar: None,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Buttons, Motion};
    use std::sync::{Arc, Mutex};

    #[test]
    fn logs_plug_state_and_unplug() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = Arc::clone(&seen);
        let mut b = NullBackend::new(Vec::new(), Arc::new(move |fb| s.lock().unwrap().push(fb)));
        assert_eq!(b.submit(&PadState::NEUTRAL), Err(Error::NotPlugged));
        b.plug(PadKind::Ds4).unwrap();
        let state = PadState {
            buttons: Buttons::CROSS,
            motion: Some(Motion::REST),
            ..PadState::NEUTRAL
        };
        b.submit(&state).unwrap();
        let rumble = Feedback {
            large: 3,
            small: 4,
            lightbar: None,
        };
        b.inject_feedback(rumble);
        b.inject_feedback(rumble);
        b.unplug();
        b.inject_feedback(Feedback::default());
        assert_eq!(*seen.lock().unwrap(), [rumble]);
        let log = String::from_utf8(b.into_inner()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], r#"{"event":"plug","pad":"ds4"}"#);
        assert_eq!(
            lines[1],
            concat!(
                r#"{"event":"state","pad":"ds4","buttons":1,"lx":128,"ly":128,"rx":128,"ry":128,"#,
                r#""l2":0,"r2":0,"hat":8,"battery":null,"gyro":[0, 0, 0],"accel":[0, 8192, 0],"touch":null}"#
            )
        );
        assert_eq!(lines[2], r#"{"event":"unplug","pad":"ds4"}"#);
    }
}

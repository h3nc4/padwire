use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use padwire_time::{Clock, Instant};

use crate::backend::{Backend, Error, FeedbackHub, FeedbackSink};
use crate::report::{self, Ds4Reporter, XusbReport, ds4_output};
use crate::state::{Feedback, PadKind, PadState};
use crate::vigem::{Client, Target};

/// How long one wait for a DS4 output report lasts, which bounds how long an unplug waits.
const OUTPUT_WAIT: Duration = Duration::from_millis(100);

/// The pause between polls while a fresh Xbox 360 pad starts, and how many polls its start gets.
const PRIME_WAIT: Duration = Duration::from_millis(5);
const SLOT_POLLS: u32 = 200;

struct Ds4Feedback {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

struct Pad {
    target: Arc<Target>,
    ds4: Option<(Ds4Reporter, Ds4Feedback)>,
    /// The Xbox 360 report last sent, and the XInput slot the probe found reading it.
    sent: XusbReport,
    probe_slot: Option<u32>,
}

pub struct VigemBackend<C: Clock> {
    clock: C,
    client: Arc<Client>,
    hub: &'static FeedbackHub,
    pad: Option<Pad>,
}

impl<C: Clock> VigemBackend<C> {
    /// Connects to ViGEmBus. The sink gets each change in rumble or lightbar.
    pub fn new(clock: C, sink: FeedbackSink) -> Result<Self, Error> {
        Ok(Self {
            clock,
            client: Client::connect()?,
            // ViGEmClient's notification threads run detached and may call in after an unplug.
            hub: Box::leak(Box::new(FeedbackHub::new(sink))),
            pad: None,
        })
    }
}

impl<C: Clock> VigemBackend<C> {
    /// Puts a fresh Xbox 360 pad at neutral, read back through XInput once Windows has started it.
    fn prime_x360(&mut self) -> Result<(), Error> {
        let pad = self.pad.as_ref().ok_or(Error::NotPlugged)?;
        let target = &pad.target;
        let started = (0..SLOT_POLLS).any(|_| {
            let started = target.started();
            if !started {
                thread::sleep(PRIME_WAIT);
            }
            started
        });
        // An unconfirmed prime still leaves the pad usable, and the next other report reaches it.
        report::prime_x360(
            XusbReport::from(&PadState::NEUTRAL),
            |r| target.update_x360(r),
            || {
                thread::sleep(PRIME_WAIT);
                started.then(Target::xinput_slots)
            },
        )
        .map(|_| ())
    }
}

fn ds4_feedback(target: &Arc<Target>, hub: &'static FeedbackHub) -> Ds4Feedback {
    let stop = Arc::new(AtomicBool::new(false));
    let thread = {
        let stop = Arc::clone(&stop);
        let target = Arc::clone(target);
        thread::spawn(move || {
            let mut last = Feedback::default();
            let ms = OUTPUT_WAIT.as_millis() as u32;
            while !stop.load(Ordering::SeqCst) {
                match target.await_ds4_output(ms) {
                    Ok(Some(buf)) => {
                        if let Some(fb) = ds4_output(&buf, last) {
                            last = fb;
                            hub.offer(target.id(), fb);
                        }
                    }
                    Ok(None) => {}
                    Err(_) => thread::sleep(OUTPUT_WAIT),
                }
            }
        })
    };
    Ds4Feedback { stop, thread }
}

impl<C: Clock> Backend for VigemBackend<C> {
    fn plug(&mut self, kind: PadKind) -> Result<(), Error> {
        self.unplug();
        let mut target = Target::plug(&self.client, kind)?;
        self.hub.start(target.id());
        if kind == PadKind::X360 {
            target.notify_x360(self.hub)?;
        }
        let target = Arc::new(target);
        let ds4 = (kind == PadKind::Ds4).then(|| {
            (
                Ds4Reporter::new(self.clock.now()),
                ds4_feedback(&target, self.hub),
            )
        });
        self.pad = Some(Pad {
            target,
            ds4,
            sent: XusbReport::default(),
            probe_slot: None,
        });
        match kind {
            PadKind::X360 => self.prime_x360(),
            PadKind::Ds4 => self.submit(&PadState::NEUTRAL),
        }
    }

    fn unplug(&mut self) {
        let Some(pad) = self.pad.take() else { return };
        self.hub.stop();
        if let Some((_, feedback)) = pad.ds4 {
            feedback.stop.store(true, Ordering::SeqCst);
            // A panicked feedback thread leaves nothing to clean up, the target drops below either way.
            let _ = feedback.thread.join();
        }
        drop(pad.target);
    }

    fn plugged(&self) -> Option<PadKind> {
        self.pad.as_ref().map(|p| p.target.kind())
    }

    fn submit(&mut self, state: &PadState) -> Result<(), Error> {
        let pad = self.pad.as_mut().ok_or(Error::NotPlugged)?;
        match &mut pad.ds4 {
            Some((reporter, _)) => pad
                .target
                .update_ds4(reporter.report(state, self.clock.now())),
            None => {
                let report = XusbReport::from(state);
                pad.target.update_x360(report)?;
                pad.sent = report;
                Ok(())
            }
        }
    }

    fn tick(&mut self) -> Result<(), Error> {
        let now = self.clock.now();
        match self.pad.as_mut() {
            Some(Pad {
                target,
                ds4: Some((reporter, _)),
                ..
            }) => reporter
                .repeat(now)
                .map_or(Ok(()), |r| target.update_ds4(r)),
            _ => Ok(()),
        }
    }

    fn deadline(&self) -> Option<Instant> {
        let (reporter, _) = self.pad.as_ref()?.ds4.as_ref()?;
        Some(reporter.deadline())
    }

    fn probe_rumble(&mut self, on: bool) -> Result<(), Error> {
        let pad = self.pad.as_mut().ok_or(Error::NotPlugged)?;
        let level = if on { u8::MAX } else { 0 };
        if pad.ds4.is_some() {
            // A DS4 target has no XInput slot, so its probe enters at the hub instead of through Windows.
            self.hub.offer(
                pad.target.id(),
                Feedback {
                    large: level,
                    small: level,
                    lightbar: None,
                },
            );
            return Ok(());
        }
        // Another pad may share XInput, so the slot comes from the state this pad reads and is kept for the release.
        let slot = match pad.probe_slot {
            Some(slot) => slot,
            None if on => Target::xinput_slot(&pad.sent)?,
            None => return Ok(()),
        };
        pad.probe_slot = on.then_some(slot);
        let motor = if on { u16::MAX } else { 0 };
        Target::xinput_rumble(slot, motor, motor)
    }
}

impl<C: Clock> Drop for VigemBackend<C> {
    fn drop(&mut self) {
        self.unplug();
    }
}

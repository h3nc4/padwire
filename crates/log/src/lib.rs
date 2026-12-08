//! The `t_us=` log of the receiver and the sender, written by a thread of its own.
//! A busy disk or an unread pipe then stalls that thread, and the loop that logs keeps running.

#![forbid(unsafe_code)]

use std::fmt::{self, Write as _};
use std::io::{self, Write};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::thread;
use std::time::Duration;

use padwire_time::Instant;

mod rotate;
pub use rotate::Rotating;

/// Lines the queue holds while the writer waits on its output.
pub const QUEUE: usize = 1024;
/// How long dropping a [`Log`] waits for the writer to finish the queued lines.
pub const FLUSH_WAIT: Duration = Duration::from_secs(1);

struct Entry {
    t_us: u64,
    /// Lines dropped since the last one queued, reported before this one.
    dropped: u64,
    text: Option<String>,
}

/// Writes each line as `t_us=<microseconds> <text>`, in the order queued.
/// After a full queue, the next line that fits follows a `log-dropped lines=<n>` line with its time.
pub struct Log {
    queue: Option<SyncSender<Entry>>,
    dropped: u64,
    last: u64,
    done: Receiver<()>,
}

impl Log {
    /// Starts the thread that writes to `out` and flushes after each line.
    pub fn new(out: impl Write + Send + 'static) -> io::Result<Self> {
        Self::with_queue(out, QUEUE)
    }

    /// The same as [`Log::new`] with a queue of `len` lines.
    pub fn with_queue(out: impl Write + Send + 'static, len: usize) -> io::Result<Self> {
        let (queue, lines) = mpsc::sync_channel(len);
        let (finished, done) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("padwire-log".to_owned())
            .spawn(move || {
                write_lines(out, &lines);
                let _ = finished.send(());
            })?;
        Ok(Self {
            queue: Some(queue),
            dropped: 0,
            last: 0,
            done,
        })
    }

    /// Queues one line without waiting for the writer, or counts it as dropped when the queue is full.
    pub fn line(&mut self, at: Instant, args: fmt::Arguments<'_>) {
        self.last = at.as_micros();
        self.push(Some(args.to_string()));
    }

    /// Lines dropped since the last one queued.
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    fn push(&mut self, text: Option<String>) {
        let Some(queue) = &self.queue else { return };
        let entry = Entry {
            t_us: self.last,
            dropped: self.dropped,
            text,
        };
        match queue.try_send(entry) {
            Ok(()) => self.dropped = 0,
            Err(TrySendError::Full(_)) => self.dropped += 1,
            Err(TrySendError::Disconnected(_)) => {}
        }
    }
}

impl Drop for Log {
    /// Reports the lines dropped last, then waits up to [`FLUSH_WAIT`] for the writer to finish.
    fn drop(&mut self) {
        if self.dropped > 0 {
            self.push(None);
        }
        self.queue = None;
        let _ = self.done.recv_timeout(FLUSH_WAIT);
    }
}

fn write_lines(mut out: impl Write, lines: &Receiver<Entry>) {
    let mut text = String::new();
    for entry in lines {
        text.clear();
        if entry.dropped > 0 {
            let _ = writeln!(
                text,
                "t_us={} log-dropped lines={}",
                entry.t_us, entry.dropped
            );
        }
        if let Some(line) = &entry.text {
            let _ = writeln!(text, "t_us={} {line}", entry.t_us);
        }
        // Each line goes out in one write, since unbuffered stderr splits a line written in parts.
        let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use std::time::Instant as Now;

    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);

    impl Write for Shared {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Shared {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    /// Takes its first write, says so on `entered`, then blocks until `open` gets a message or closes.
    struct Gate {
        entered: Option<mpsc::Sender<()>>,
        open: Receiver<()>,
        out: Shared,
    }

    impl Write for Gate {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if let Some(entered) = self.entered.take() {
                let _ = entered.send(());
                let _ = self.open.recv();
            }
            self.out.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn gate() -> (Gate, Receiver<()>, mpsc::Sender<()>, Shared) {
        let (entered, blocked) = mpsc::channel();
        let (open, gate_open) = mpsc::channel();
        let out = Shared::default();
        let gate = Gate {
            entered: Some(entered),
            open: gate_open,
            out: out.clone(),
        };
        (gate, blocked, open, out)
    }

    fn at(us: u64) -> Instant {
        Instant::from_micros(us)
    }

    fn wait_for(out: &Shared, lines: usize) {
        let deadline = Now::now() + Duration::from_secs(5);
        while out.text().lines().count() < lines {
            assert!(Now::now() < deadline, "{}", out.text());
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn lines_keep_their_order_and_reach_the_output_by_drop() {
        let out = Shared::default();
        let mut log = Log::new(out.clone()).unwrap();
        log.line(at(5), format_args!("listen addr={}", "0.0.0.0:47400"));
        log.line(at(9), format_args!("plug pad=x360"));
        drop(log);
        assert_eq!(
            out.text(),
            "t_us=5 listen addr=0.0.0.0:47400\nt_us=9 plug pad=x360\n"
        );
    }

    #[test]
    fn a_blocked_output_never_holds_the_caller_and_the_next_line_reports_the_drops() {
        let (gate, blocked, open, out) = gate();
        let mut log = Log::with_queue(gate, 4).unwrap();
        log.line(at(1), format_args!("first"));
        blocked.recv().unwrap();
        let start = Now::now();
        for i in 0..10_000 {
            log.line(at(2), format_args!("queued {i}"));
        }
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "{:?}",
            start.elapsed()
        );
        assert_eq!(log.dropped(), 10_000 - 4);

        open.send(()).unwrap();
        wait_for(&out, 5);
        log.line(at(3), format_args!("after"));
        assert_eq!(log.dropped(), 0);
        drop(log);
        assert_eq!(
            out.text(),
            concat!(
                "t_us=1 first\n",
                "t_us=2 queued 0\nt_us=2 queued 1\nt_us=2 queued 2\nt_us=2 queued 3\n",
                "t_us=3 log-dropped lines=9996\nt_us=3 after\n",
            )
        );
    }

    #[test]
    fn drop_reports_the_last_drops() {
        let (gate, blocked, open, out) = gate();
        let mut log = Log::with_queue(gate, 1).unwrap();
        log.line(at(1), format_args!("first"));
        blocked.recv().unwrap();
        log.line(at(2), format_args!("queued"));
        log.line(at(3), format_args!("lost"));
        open.send(()).unwrap();
        wait_for(&out, 2);
        drop(log);
        assert_eq!(
            out.text(),
            "t_us=1 first\nt_us=2 queued\nt_us=3 log-dropped lines=1\n"
        );
    }

    #[test]
    fn drop_gives_up_on_an_output_that_never_returns() {
        let (gate, blocked, _open, _out) = gate();
        let mut log = Log::new(gate).unwrap();
        log.line(at(1), format_args!("stuck"));
        blocked.recv().unwrap();
        let start = Now::now();
        drop(log);
        let took = start.elapsed();
        assert!(took >= FLUSH_WAIT && took < 5 * FLUSH_WAIT, "{took:?}");
    }
}

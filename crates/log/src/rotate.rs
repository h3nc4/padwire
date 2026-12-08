use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// A log file that keeps itself and one older copy, `<path>.1`, at no more than `cap` bytes each.
/// [`Log`](crate::Log) writes to it from its own thread, and the loop that logs never waits on a rotation.
pub struct Rotating {
    path: PathBuf,
    old: PathBuf,
    cap: u64,
    file: File,
    len: u64,
}

impl Rotating {
    /// Opens `path` for appending, and its present size counts toward `cap`.
    pub fn open(path: impl Into<PathBuf>, cap: u64) -> io::Result<Self> {
        let path = path.into();
        let mut old = OsString::from(path.as_os_str());
        old.push(".1");
        let file = append(&path)?;
        let len = file.metadata()?.len();
        Ok(Self {
            path,
            old: old.into(),
            cap,
            file,
            len,
        })
    }

    /// Moves the file to `<path>.1`, replacing the older copy, and starts an empty one.
    fn rotate(&mut self) -> io::Result<()> {
        fs::rename(&self.path, &self.old)?;
        self.file = append(&self.path)?;
        self.len = 0;
        Ok(())
    }
}

fn append(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

impl Write for Rotating {
    /// A write that would take a file past the cap starts the next one. A line longer than the cap then fills a file alone.
    /// When the rotation fails, the write fails too, and the file stops growing.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let size = u64::try_from(buf.len()).unwrap_or(u64::MAX);
        if self.len > 0 && self.len.saturating_add(size) > self.cap {
            self.rotate()?;
        }
        let n = self.file.write(buf)?;
        self.len += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("padwire-rotate-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap_or_default()
    }

    #[test]
    fn lines_within_the_cap_stay_in_one_file() {
        let dir = scratch("within");
        let log = dir.join("log");
        let mut out = Rotating::open(&log, 10).unwrap();
        out.write_all(b"abcd\n").unwrap();
        out.write_all(b"efgh\n").unwrap();
        assert_eq!(read(&log), "abcd\nefgh\n");
        assert!(!dir.join("log.1").exists());
    }

    #[test]
    fn the_line_past_the_cap_starts_a_new_file_and_only_one_old_copy_stays() {
        let dir = scratch("past");
        let log = dir.join("log");
        let mut out = Rotating::open(&log, 10).unwrap();
        for line in ["one 1\n", "two 2\n", "three\n", "four\n"] {
            out.write_all(line.as_bytes()).unwrap();
        }
        assert_eq!(read(&dir.join("log.1")), "three\n");
        assert_eq!(read(&log), "four\n");
        let names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 2, "{names:?}");
    }

    #[test]
    fn a_reopened_file_counts_what_it_holds() {
        let dir = scratch("reopen");
        let log = dir.join("log");
        fs::write(&log, "earlier\n").unwrap();
        let mut out = Rotating::open(&log, 10).unwrap();
        out.write_all(b"later\n").unwrap();
        assert_eq!(read(&dir.join("log.1")), "earlier\n");
        assert_eq!(read(&log), "later\n");
    }

    #[test]
    fn a_line_longer_than_the_cap_fills_a_file_alone() {
        let dir = scratch("long");
        let log = dir.join("log");
        let mut out = Rotating::open(&log, 4).unwrap();
        out.write_all(b"ab\n").unwrap();
        out.write_all(b"longer than four\n").unwrap();
        out.write_all(b"c\n").unwrap();
        assert_eq!(read(&dir.join("log.1")), "longer than four\n");
        assert_eq!(read(&log), "c\n");
    }

    #[test]
    fn a_failed_rotation_fails_the_write_and_the_file_stops_growing() {
        let dir = scratch("failed");
        let log = dir.join("log");
        let mut out = Rotating::open(&log, 6).unwrap();
        out.write_all(b"first\n").unwrap();
        fs::create_dir_all(dir.join("log.1").join("busy")).unwrap();
        assert!(out.write_all(b"second\n").is_err());
        assert_eq!(read(&log), "first\n");
    }

    #[test]
    fn the_log_thread_rotates_its_lines() {
        let dir = scratch("thread");
        let log = dir.join("log");
        let mut out = crate::Log::new(Rotating::open(&log, 28).unwrap()).unwrap();
        for i in 0..3 {
            out.line(
                padwire_time::Instant::from_micros(i),
                format_args!("line {i}"),
            );
        }
        drop(out);
        assert_eq!(read(&dir.join("log.1")), "t_us=0 line 0\nt_us=1 line 1\n");
        assert_eq!(read(&log), "t_us=2 line 2\n");
    }
}

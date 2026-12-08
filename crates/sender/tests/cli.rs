//! The padwire-sender binary's arguments, and how a plain run, a webOS launch and the service each start and stop.

#![cfg(target_os = "linux")]

use std::fs;
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use padwire_proto::{Hello, Psk};

const BIN: &str = env!("CARGO_BIN_EXE_padwire-sender");
/// The first argument webOS passes on a plain launch, as the M0 probe logged it.
const LAUNCH: &str = r#"{"@system_native_app":true,"displayAffinity":0,"nid":"com.h3nc4.padwire"}"#;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("padwire-cli-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn bad_arguments_exit_2() {
    for args in [&["--bogus"][..], &["--pad", "gamecube"], &["--psk"]] {
        let out = Command::new(BIN).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(String::from_utf8_lossy(&out.stderr).starts_with("usage: padwire-sender"));
    }
}

#[test]
fn unreadable_or_malformed_psk_exits_1() {
    let dir = scratch("psk");
    let bad = dir.join("psk");
    fs::write(&bad, "not hex\n").unwrap();
    let log = dir.join("log");
    for psk in [dir.join("missing"), bad] {
        let out = Command::new(BIN)
            .args([LAUNCH, "--receiver", "127.0.0.1", "--psk"])
            .arg(&psk)
            .arg("--log")
            .arg(&log)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(&*psk.to_string_lossy()), "{err}");
        let logged = fs::read_to_string(&log).unwrap();
        assert!(logged.contains(&*psk.to_string_lossy()), "{logged}");
    }
}

fn psk_file(dir: &Path, key: [u8; 32]) -> PathBuf {
    let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
    let path = dir.join("psk");
    fs::write(&path, format!("{hex}\n")).unwrap();
    path
}

#[test]
fn plain_run_stays_in_the_foreground() {
    let dir = scratch("foreground");
    let key = [0x3c; 32];
    let psk = psk_file(&dir, key);
    let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
    rx.set_read_timeout(Some(Duration::from_secs(5))).unwrap();

    let mut child = Command::new(BIN)
        .args([
            "--sys",
            "/nonexistent",
            "--dev",
            "/nonexistent",
            "--receiver",
        ])
        .arg(rx.local_addr().unwrap().to_string())
        .arg("--psk")
        .arg(&psk)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut buf = [0; 128];
    let hello = rx
        .recv(&mut buf)
        .map(|n| Hello::decode(&buf[..n], &Psk::new(key)).is_ok());
    let running = child.try_wait().unwrap().is_none();
    let _ = child.kill();
    let out = child.wait_with_output().unwrap();

    assert_eq!(hello.ok(), Some(true), "a hello from the launched process");
    assert!(running, "the launched process still runs");
    assert!(out.stdout.is_empty(), "no pid line without a detach");
}

#[test]
fn no_grab_is_logged_at_start() {
    let dir = scratch("nograb");
    let key = [0x4b; 32];
    let psk = psk_file(&dir, key);
    let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
    rx.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let log = dir.join("log");
    let mut child = Command::new(BIN)
        .args([
            "--no-grab",
            "--sys",
            "/nonexistent",
            "--dev",
            "/nonexistent",
        ])
        .arg("--receiver")
        .arg(rx.local_addr().unwrap().to_string())
        .arg("--psk")
        .arg(&psk)
        .arg("--log")
        .arg(&log)
        .spawn()
        .unwrap();
    let mut buf = [0; 128];
    let hello = rx.recv(&mut buf);
    // The log's writer thread can still hold the start line when the hello arrives, and a kill drops it.
    let mut logged = String::new();
    for _ in 0..500 {
        logged = fs::read_to_string(&log).unwrap_or_default();
        if logged.contains(" grab=0\n") {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = child.kill();
    let _ = child.wait();
    assert!(hello.is_ok(), "a hello from the sender");
    assert!(logged.contains(" grab=0\n"), "{logged}");
}

/// Launches the sender the way webOS does and returns the detached child's pid.
fn launch(dir: &Path, params: &str, rx: &UdpSocket, psk: &Path) -> u32 {
    let out = Command::new(BIN)
        .args([params, "--sys", "/nonexistent", "--dev", "/nonexistent"])
        .arg("--receiver")
        .arg(rx.local_addr().unwrap().to_string())
        .arg("--psk")
        .arg(psk)
        .arg("--log")
        .arg(dir.join("log"))
        .arg("--stop-file")
        .arg(dir.join("stop"))
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    stdout
        .trim()
        .strip_prefix("pid=")
        .and_then(|p| p.parse().ok())
        .unwrap_or_else(|| panic!("no pid in {stdout:?}"))
}

#[test]
fn service_stays_in_front_and_ends_on_its_stop_file() {
    let dir = scratch("service");
    let key = [0x11; 32];
    let psk = psk_file(&dir, key);
    let service = dir.join("padwire-service");
    // A link rather than a copy, which a fork in a parallel test could leave busy for exec.
    std::os::unix::fs::symlink(BIN, &service).unwrap();
    let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
    rx.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let stop = dir.join("stop");

    let mut child = Command::new(&service)
        .args([
            LAUNCH,
            "--sys",
            "/nonexistent",
            "--dev",
            "/nonexistent",
            "--receiver",
        ])
        .arg(rx.local_addr().unwrap().to_string())
        .arg("--psk")
        .arg(&psk)
        .arg("--log")
        .arg(dir.join("log"))
        .arg("--stop-file")
        .arg(&stop)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut buf = [0; 128];
    let hello = rx
        .recv(&mut buf)
        .map(|n| Hello::decode(&buf[..n], &Psk::new(key)).is_ok());
    let running = child.try_wait().unwrap().is_none();
    fs::write(&stop, "").unwrap();
    let mut status = None;
    for _ in 0..500 {
        status = child.try_wait().unwrap();
        if status.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if status.is_none() {
        let _ = child.kill();
    }
    let out = child.wait_with_output().unwrap();

    assert_eq!(hello.ok(), Some(true), "a hello from the service");
    assert!(running, "the service does not detach");
    assert!(out.stdout.is_empty(), "no pid line from the service");
    assert!(status.is_some_and(|s| s.success()), "the stop file ends it");
    let log = fs::read_to_string(dir.join("log")).unwrap();
    assert!(log.contains("stop file seen"), "{log}");
}

#[test]
fn unopenable_log_is_fatal() {
    let dir = scratch("nolog");
    let psk = psk_file(&dir, [0x22; 32]);
    let out = Command::new(BIN)
        .args([LAUNCH, "--receiver", "127.0.0.1", "--psk"])
        .arg(&psk)
        .arg("--log")
        .arg(dir.join("missing").join("log"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty(), "no detach without a log");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("cannot open the log"), "{err}");
}

#[test]
fn detach_leaves_a_child_in_its_own_session() {
    let dir = scratch("detach");
    let key = [0x5a; 32];
    let psk = psk_file(&dir, key);
    let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
    rx.set_read_timeout(Some(Duration::from_secs(5))).unwrap();

    let pid = launch(&dir, LAUNCH, &rx, &psk);

    let mut buf = [0; 128];
    let n = rx.recv(&mut buf).expect("a hello from the detached child");
    let alive = Hello::decode(&buf[..n], &Psk::new(key));

    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    let fields: Vec<&str> = stat
        .rsplit_once(')')
        .map_or(vec![], |(_, rest)| rest.split_whitespace().collect());
    let stdin = fs::read_link(format!("/proc/{pid}/fd/0"));
    let _ = Command::new("kill").arg(pid.to_string()).status();

    assert!(alive.is_ok());
    assert_eq!(
        fields.get(3),
        Some(&&*pid.to_string()),
        "session id is the child's pid"
    );
    assert_eq!(stdin.unwrap(), PathBuf::from("/dev/null"));
    let log = fs::read_to_string(dir.join("log")).unwrap();
    assert!(log.contains(&format!(" pid={pid} grab=1\n")), "{log}");
    assert!(log.contains(" handshake reason=start "), "{log}");
}

#[test]
fn version_prints_the_crate_version() {
    let out = Command::new(BIN).arg("--version").output().unwrap();
    assert!(out.status.success());
    let want = format!("padwire-sender {}\n", env!("CARGO_PKG_VERSION"));
    assert_eq!(String::from_utf8_lossy(&out.stdout), want);
}

#[test]
fn no_receiver_is_logged_and_fatal() {
    let dir = scratch("noreceiver");
    let psk = psk_file(&dir, [0x33; 32]);
    let log = dir.join("log");
    let out = Command::new(BIN)
        .args([LAUNCH, "--psk"])
        .arg(&psk)
        .arg("--log")
        .arg(&log)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty(), "no detach without a receiver");
    let file = dir.join("receiver").display().to_string();
    let logged = fs::read_to_string(&log).unwrap();
    assert!(logged.contains("no receiver address"), "{logged}");
    assert!(logged.contains(&file), "{logged}");
}

#[test]
fn receiver_file_beside_the_key_is_used() {
    let dir = scratch("receiverfile");
    let key = [0x44; 32];
    let psk = psk_file(&dir, key);
    let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
    rx.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    fs::write(
        dir.join("receiver"),
        format!("{}\n", rx.local_addr().unwrap()),
    )
    .unwrap();
    let mut child = Command::new(BIN)
        .args(["--sys", "/nonexistent", "--dev", "/nonexistent", "--psk"])
        .arg(&psk)
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut buf = [0; 128];
    let hello = rx
        .recv(&mut buf)
        .map(|n| Hello::decode(&buf[..n], &Psk::new(key)).is_ok());
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(hello.ok(), Some(true), "a hello at the file's address");
}

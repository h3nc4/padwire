//! An app outside Developer Mode, as a second uid that shares the sticky `/tmp` and cannot enter a stand-in for `/media/developer`.
//! It needs root to run each process as its own uid, which `scripts/check.sh` has in its container.

#![cfg(target_os = "linux")]

use std::fs;
use std::net::UdpSocket;
use std::os::unix::fs::{MetadataExt, PermissionsExt, chown, symlink};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_padwire-sender");
/// The uids and primary gids measured on the screen.
const SERVICE: (u32, u32) = (6707, 5000);
const SHELL: (u32, u32) = (6227, 5000);
/// Netflix's uid, given a group of its own so the stand-in directory keeps it out.
const STORE_APP: (u32, u32) = (5166, 5166);
/// Where the sender kept its stop file and its log before they moved beside the key.
const OLD_STOP: &str = "/tmp/padwire-sender.stop";
const OLD_LOG: &str = "/tmp/padwire-sender-6707.log";

fn sh((uid, gid): (u32, u32), script: &str) -> ExitStatus {
    Command::new("sh")
        .args(["-c", script])
        .uid(uid)
        .gid(gid)
        .status()
        .unwrap()
}

fn mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

struct Rig {
    base: PathBuf,
    data: PathBuf,
    child: Option<Child>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = fs::remove_dir_all(&self.base);
        let _ = fs::remove_file(OLD_STOP);
        let _ = fs::remove_file(OLD_LOG);
    }
}

/// Lays out a fresh install inside a directory only gid 5000 may enter, with the app directory root-owned and 0755 as the
/// screen's installer leaves it, and the key and address written by the shell into the 0770 folder the installers create.
fn rig(rx: &UdpSocket) -> Rig {
    let base = std::env::temp_dir().join(format!("padwire-outside-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let developer = base.join("developer");
    let app = developer.join("applications").join("com.h3nc4.padwire");
    let lib = developer.join("var").join("lib");
    fs::create_dir_all(&app).unwrap();
    fs::create_dir_all(&lib).unwrap();
    mode(&base, 0o755);
    chown(&developer, Some(0), Some(SHELL.1)).unwrap();
    mode(&developer, 0o750);
    for dir in [
        &developer.join("applications"),
        &developer.join("var"),
        &lib,
    ] {
        mode(dir, 0o777);
    }
    mode(&app, 0o755);
    let data = lib.join("com.h3nc4.padwire");
    let (data_s, addr) = (data.display(), rx.local_addr().unwrap());
    let psk = "5e".repeat(32);
    let app_s = app.display();
    assert!(
        !sh(SHELL, &format!("echo {psk} >{app_s}/psk")).success(),
        "the shell cannot write the app directory"
    );
    let write = format!(
        "umask 077 && mkdir -p {data_s} && chmod 770 {data_s} && echo {psk} >{data_s}/psk && chmod 640 {data_s}/psk && umask 022 && echo {addr} >{data_s}/receiver"
    );
    assert!(sh(SHELL, &write).success(), "{write}");
    symlink(BIN, base.join("padwire-service")).unwrap();
    Rig {
        base,
        data,
        child: None,
    }
}

#[test]
#[ignore = "needs root, run by scripts/check.sh"]
fn an_app_outside_developer_mode_can_neither_stop_the_service_nor_block_its_start() {
    let root = fs::metadata("/proc/self").map(|m| m.uid());
    assert_eq!(root.ok(), Some(0), "run as root to switch uids");
    let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
    rx.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut rig = rig(&rx);
    let data = rig.data.display().to_string();

    // A log another uid created first refused the service's open in /tmp.
    assert!(sh(STORE_APP, &format!(": >{OLD_LOG}")).success());
    let child = Command::new(rig.base.join("padwire-service"))
        .args(["--sys", "/nonexistent", "--dev", "/nonexistent", "--psk"])
        .arg(rig.data.join("psk"))
        .uid(SERVICE.0)
        .gid(SERVICE.1)
        .spawn()
        .unwrap();
    rig.child = Some(child);
    let mut buf = [0; 128];
    assert!(
        rx.recv(&mut buf).is_ok(),
        "the service starts and sends a hello"
    );

    assert!(sh(STORE_APP, &format!("touch {OLD_STOP}")).success());
    for script in [format!("touch {data}/stop"), format!("ls {data}")] {
        assert!(!sh(STORE_APP, &script).success(), "{script}");
    }
    std::thread::sleep(Duration::from_secs(1));
    let child = rig.child.as_mut().unwrap();
    assert!(
        child.try_wait().unwrap().is_none(),
        "the service still runs"
    );

    assert!(sh(SHELL, &format!("touch {data}/stop")).success());
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(
        status.is_some_and(|s| s.success()),
        "the shell's stop file ends it"
    );
    let log = fs::read_to_string(rig.data.join(format!("sender-{}.log", SERVICE.0))).unwrap();
    assert!(log.contains("stop file seen"), "{log}");
}

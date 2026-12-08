# Architecture

padwire has three parts. The sender on the screen reads a DualShock 4 (DS4), the receiver on the Windows PC plugs a virtual pad that games read, and both link `padwire-proto`, which encodes and authenticates the messages they exchange over UDP.

```
DS4 ──BT──▶ evdev    ──▶ sender ──UDP──▶ receiver ──▶ ViGEmBus pad    ──▶ game
    ◀──BT── EVIOCSFF ◀── sender ◀──UDP── receiver ◀── ViGEmBus output
```

padwire has been tested with an LG 34SR60QC on webOS TV Lite 8.3, over its wired link and over Wi-Fi, and a Windows 11 PC with ViGEmBus installed from winget.

## Sender

The sender is one statically linked Rust binary for `armv7-unknown-linux-musleabi`, sideloaded in an `.ipk` through Developer Mode. The screen's userland is 32-bit armv7 with the softfp float ABI and an old glibc, and a static musl binary depends on neither.

The sender reads `/dev/input/event*` directly, without SDL. It finds the DS4's three nodes, for the pad, the motion sensors and the touchpad, through `/sys/dev/char`, since `/sys/class` is not always visible in the Developer Mode jail. The jail mounts `/dev/input` read-only, and the nodes are mode 0660 for the `compositor` group, which a native app or native service holds, so reading them does not need root. Nodes stay in `/dev/input` after the pad disconnects and keep their names when it returns. The sender rescans sysfs once a second while the pad is absent.

### Starting

The `.ipk` holds the native app `com.h3nc4.padwire` and the native service `com.h3nc4.padwire.service`, both the same binary, and the JS service `com.h3nc4.padwire.boot`. The sender runs as the native service. A `luna-send-pub` call to the service's `start` method makes ls-hubd start it while the screen stays on HDMI, and ls-hubd keeps one copy running although the sender never registers on the bus. A JS service cannot run the sender, because it lacks the `compositor` group and cannot see the event nodes.

The JS service is the boot hook. Its `register` method creates a persistent activity, which the activity manager restores at every boot and fires whenever the screen's wired or Wi-Fi link reports connected. The activity calls the hook's own `start` method, which calls the native service's `start`, creates the activity again if a boot lost it, and exits. The hook exists because the activity manager refuses that activity from `luna-send-pub`, and refuses a `com.webos.bootManager` trigger from any Developer Mode service. `scripts/install-tv.sh install` registers the activity.

The app is a manual fallback. LG's app manager kills a launched app when the screen switches to HDMI. On launch, the app starts a copy of itself in a new session with its standard streams on `/dev/null`, and the launched process exits. That copy keeps reading with HDMI in front, since reading evdev does not depend on focus.

### Grab

While the receiver keeps a session, the sender grabs the pad, motion and touchpad nodes with `EVIOCGRAB`, so that webOS stops acting on the pad. Without the grab, webOS changes the volume when the right stick moves, and with the grab held during a session, moving the right stick leaves the volume as it is. The kernel routes a grabbed node's events to the sender alone, and webOS's evdev readers and the joystick node `js5` get none of them. Rumble still works through the grabbing fd.

The sender keeps the grab while it has heard the receiver within the last 3 s, the silence limit in [docs/protocol.md](protocol.md). With the PC off, the screen's menus get the pad back within 3 s. A handshake for new capabilities keeps the grab until that limit runs out. When a pad reconnects during a session, the sender grabs it again as it opens it, and the kernel drops the grab when the sender closes the nodes. `--no-grab` turns the grab off, for debugging.

### Feedback

The sender plays rumble with `EVIOCSFF` and `EV_FF` writes, and stops it itself when the feedback's time to live (TTL) runs out. It writes the lightbar and reads the battery through the pad's LED and `power_supply` nodes in sysfs. The screen has neither, so on the screen the sender cannot set the lightbar or report the battery.

### Command line

```
padwire-sender [--receiver HOST[:PORT]] [--psk PATH] [--pad auto|x360|ds4] [--log PATH] [--detach] [--stop-file PATH] [--no-grab] [--sys DIR] [--dev DIR] [--version]
```

The sender reads the receiver's address as `HOST[:PORT]`, with port 47400 by default. An IPv6 address followed by a port goes in brackets, as in `[fe80::1]:47400`. `--receiver` gives the address, and without it the sender reads it from the file `receiver` beside the key file, which `scripts/install-tv.sh receiver` writes, because the service starts without arguments. With neither, or with an address that does not parse, the sender exits at start and logs why. The key file contains the pre-shared key (PSK) as 64 hex characters. It defaults to `/media/developer/apps/var/lib/com.h3nc4.padwire/psk`. The screen's installer creates the app's own directory as root with mode 0755, and the Developer Mode shell cannot write there until the next boot sets everything under `/media/developer` to 0777. The installers create this folder as the shell instead, with mode 0770 for the group that the shell and the service share. The next boot sets this folder to 0777 as well, as [SECURITY.md](../SECURITY.md) describes. A reinstall keeps the key because the package does not own the folder, which both uninstall commands delete.

A plain run stays in the foreground and logs to stderr. `--detach` detaches the sender as the app does, and so does any JSON object as an argument, which is how webOS passes a native app its launch parameters. Started under the name `padwire-service`, which the service's copy of the binary has, the sender stays in the foreground and ignores a JSON object.

Detached or as the service, the sender logs to `sender-<uid>.log` beside the key file, because the app and the service run as different uids and neither can append to a file the other created. At 256 KiB the log moves to `sender-<uid>.log.1`, replacing the older copy, so the two stay under 512 KiB of the screen's flash. The sender stops once the file `stop` beside the key appears or its mtime changes, because the Developer Mode shell runs as another uid and cannot signal it. A log the sender cannot open is fatal, and a setup failure goes to the log as well as to stderr. Both files are in that folder rather than in `/tmp`, which every app on the screen shares. In `/tmp` an app outside Developer Mode, such as Netflix, could touch the stop file and end the sender. It could also create the log first and keep the sender from starting. The boot hook logs to `boot-<uid>.log` in its own folder, `/media/developer/apps/usr/palm/services/com.h3nc4.padwire.boot`, and rotates it at 64 KiB. The jail that ls-hubd starts a JS service in mounts that folder and no other part of `/media/developer`, and the sender's folder is absent from it. The screen's installer leaves the hook's folder root-owned with mode 0755 until the next boot. The hook's log begins with the `start` of the first boot after an install. The `register` of the install goes unlogged, and `scripts/install-tv.sh` prints its reply instead. An uninstall deletes the log with the folder.

### Log

The log has one line per event, each starting with `t_us=` and the microseconds since the sender started. Its lines include:

- `start`, with `grab=1`, or `grab=0` under `--no-grab`
- `handshake reason=start|silence|caps|rekey`, with the pad's capabilities, where `rekey` follows the last state sequence of a session
- `session id=<n> pad=x360|ds4`
- `switch pad=x360|ds4` when the chord was held long enough to request the other pad, `switched pad=x360|ds4` when a feedback gives a new pad, and `switch failed pad=x360|ds4` when no feedback gave it within 3 s
- `grab on` and `grab off`, and `grab failed error=<e>` when a node refuses the grab
- `pad connected` and `pad disconnected`
- `send failed` once, until `send resumed`
- every 10 s, a summary of the round trip as `rtt n=<samples> p50_us=<us> p99_us=<us> max_us=<us>`, or `rtt n=0` when no feedback arrived, followed by the feedback copies as `fb=<applied> rep=<repeats> gap_p50_us=<us> gap_max_us=<us> lone=<n> stale=<n>`
- `slow seq=<n> rtt_us=<us> rep=<repeats> gap_us=<us>` for a feedback whose round trip or latest repeat came 100 ms or more after it, once its 5 s window closes
- `log-dropped lines=<n>`, before the first line written after the log's queue was full

A thread of its own writes the log, and the loop only queues each line, so a write that waits on a busy disk delays no state and no rumble. The queue holds 1024 lines. A line that finds it full is dropped, and the next line that fits follows `log-dropped lines=<n>` with its time. On exit the sender waits up to 1 s for that thread to write what is queued.

The receiver sends each feedback twice, as [docs/protocol.md](protocol.md#sequence-and-timing-rules) says, and both copies are identical. The sender applies the first copy to arrive and counts each later one as a repeat, timed from the copy it applied, for 5 s. `gap_p50_us` and `gap_max_us` are those times, and the summary leaves them out when no repeat arrived. `lone` counts the feedbacks whose 5 s passed without a repeat, and `stale` the copies that came after their 5 s or of a sequence the sender never applied. In a `slow` line, `rtt_us=-` means the copy applied gave no sample, and `gap_us=-` means no repeat arrived.

## Receiver

The receiver is a console program in Rust, built for `x86_64-pc-windows-gnu` with MinGW. `scripts/windows/install.ps1` writes `run.ps1` beside the receiver and registers a scheduled task that starts it at boot as SYSTEM, and `run.ps1` starts the receiver again whenever it exits. The receiver logs to stderr, which `run.ps1` appends to `C:\ProgramData\padwire\receiver.log`, through the same queue and thread as the sender's log. A busy disk delays none of its states or rumble either. A SYSTEM task in Session 0 can plug both pad types, as a spike run before the receiver was written showed.

The receiver plugs a ViGEmBus target through nefarius' ViGEmClient (MIT), whose C++ source is vendored in `crates/receiver/vigem/` and compiled by `build.rs` with the `cc` crate. Hand-written FFI bindings cover the calls padwire uses, such as `vigem_target_ds4_update_ex` and `vigem_target_ds4_await_output_report_timeout`. padwire does not use the `vigem-client` crate, because that crate cannot send the DS4's extended report, the one with motion and touch.

The default target is an Xbox 360 pad, since every PC game reads XInput. For games that read motion, the touchpad or the lightbar, the receiver can plug a DS4 target instead. The sender's `--pad` picks the target, and under `--pad auto` the receiver's own `--pad` picks it, `x360` by default. Holding Share and PS on the pad for 2 s switches a running session to the other target, as [docs/protocol.md](protocol.md#switch-0x12-sender-to-receiver-32-bytes) describes. No API that an XInput game reads has a gyro field, so for such a game Steam Input reads the DS4 target and maps its motion and touchpad to input the game accepts.

The receiver reimplements these DS4 details from Sunshine's `src/platform/windows/input.cpp`:

- The `DS4_REPORT_EX` timestamp has to advance. The receiver sends the report again every 100 ms without a new state.
- Motion arrives in DS4 raw units. The receiver inverts ViGEmBus's calibration before it submits motion.
- The receiver deduplicates feedback before it sends it back.

The `null` Cargo feature swaps ViGEmBus for a backend that prints each decoded state, so the receiver also builds and runs on Linux for tests.

## Protocol

[docs/protocol.md](protocol.md) specifies the wire format. These are the reasons for its main choices:

- **Own protocol, not GameStream.** Sunshine accepts input only inside a launched session, which also starts video and audio capture and stops when the client's pings stop. Reusing it would mean pairing, TLS, RTSP and a hardware-encoded stream nobody watches.
- **Full state in every message, on plain UDP.** Moonlight sends pad packets on reliable, ordered ENet channels, where every later packet waits behind a lost one until it is retransmitted. On Wi-Fi with 200 ms spikes, that freezes a stick. Each padwire state contains the whole pad, and the next state replaces a lost one.
- **Fixed rate plus events.** The sender sends a state for each evdev `SYN_REPORT`, at most one per millisecond. It also sends one at least every 4 ms (250 Hz) while any button, trigger, stick or the hat is active, and every 20 ms (50 Hz) otherwise, which keeps the Wi-Fi radio awake.
- **Fail safe.** The receiver sets the pad to neutral after 500 ms without applying a state, and unplugs the virtual pad after 30 s. Each feedback has a TTL.
- **Authenticated.** A virtual pad can open the Xbox Game Bar and Steam Big Picture, so an open input port amounts to remote control of the PC. A PSK, a two-message handshake and a tag on every message stop injection and replay. A firewall rule that admits only the screen's address adds defence in depth. The key keeps out the network, but not the screen's other apps: webOS sets the key file to mode 0777 at each boot, so every Developer Mode app on the screen can read it.
- **Encrypted.** Text typed with the pad on an on-screen keyboard, such as a Steam password or a PIN in Big Picture, could be read back from the presses in plain states. ChaCha20-Poly1305 under a key for each direction of each session hides every state and feedback, and its tag replaces the BLAKE2b tag those messages had. The handshake stays signed and in the clear, since it contains nothing about input. A sniffer still sees when datagrams go and how large they are, which [SECURITY.md](../SECURITY.md#accepted-limits) accepts.

## Licence

padwire is GPL-3.0-or-later. Moonlight, moonlight-tv and Sunshine are GPL-3.0, and padwire copies none of their code, only facts about the DS4 and the wire behaviour. ViGEmClient and the Rust crates padwire depends on are MIT or Apache-2.0, which GPL-3.0 accepts.

## Risks

| risk | effect | answer |
| --- | --- | --- |
| The screen kills the launched app on HDMI | a launched sender stops when HDMI is shown | the sender runs as the native service, and the app detaches on launch |
| Developer Mode lapses | at the next boot webOS uninstalls the sideloaded apps and deletes the key | renew the 999-hour session with Extend before it runs out |
| The screen has no lightbar or battery path | a DS4 target cannot set the lightbar or report the battery | the default Xbox 360 target has no lightbar or battery to report |
| ViGEmBus is archived upstream | a future Windows policy or anti-cheat may block it | a second backend, with VIIPER as the candidate |
| A button or stick is held when the grab starts | webOS may keep it held until the release | the grab starts with the session, normally with the pad at rest |
| Wi-Fi tail latency and power save | stutter, and late rumble | the screen's wired link, or the fixed send rate on Wi-Fi |
| The screen's eth0 holds some received datagrams until another arrives | feedback up to one keepalive late, and round trips near 1 s in the sender's log | the receiver sends each feedback a second time 2 ms later |

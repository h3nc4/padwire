# Testing

`scripts/check.sh` is the gate, and every pull request must pass it locally before it merges. It runs on any Linux machine with Docker and `/dev/uinput`. A change to the receiver also needs a run against the real ViGEmBus on Windows, which the gate cannot do. The maintainer runs one for each receiver change, as [On Windows](#on-windows) describes.

## Gate

`scripts/check.sh` streams the files git tracks, plus the untracked ones that `.gitignore` leaves in, into a pinned `rust` container on the host that `DOCKER_HOST` names, and stops at the first failure. `DOCKER_HOST=ssh://build-host scripts/check.sh` runs it on another machine, here named `build-host`. `CARGO_BUILD_JOBS`, 8 by default, caps cargo's jobs, the test threads and the container's CPUs. Named volumes keep the registry, the toolchain, `cargo-fuzz`, `cargo-llvm-cov` and the build output between runs: `padwire-registry`, `padwire-rustup`, `padwire-tools`, `padwire-target` and `padwire-fuzz-target`. `PADWIRE_VOLUME_PREFIX` replaces their `padwire` prefix. Cargo resolves `Cargo.lock` and `fuzz/Cargo.lock` inside the container, and the script copies both back into the tree for you to commit.

The gate first runs `scripts/check-private.sh`, which [Private details](#private-details) describes, then `shellcheck -o all` on every shell script under `scripts/` and `tests/install/`, in a pinned `koalaman/shellcheck-alpine` container on the same host. Without `--quick` it then runs the installers against a stand-in screen, as [Installers](#installers) describes. Then it runs these steps in this order:

1. `scripts/gen-vectors.py --check`, which fails when `tests/vectors/` differs from what the script writes
2. `cargo fmt --all --check`, and `rustfmt --check` on the fuzz targets
3. `cargo clippy --workspace --all-targets -- -D warnings`, for the host with the receiver's `null` feature, for `armv7-unknown-linux-musleabi` and for `x86_64-pc-windows-gnu`
4. `cargo test --workspace` with the `null` feature, then the sender's ignored `outside_devmode` test, which needs the container's root
5. `cargo deny check`, which `scripts/ci.sh deny` runs against `deny.toml`
6. line coverage of `padwire-proto`, which fails below 90%
7. the adversarial suite
8. each fuzz target for 60 seconds, or for `PADWIRE_FUZZ_SECONDS`
9. the release builds of the sender for the screen and of the receiver for Windows
10. the release sender in a 32-bit ARM guest under `qemu-system-arm`, in a second container on the same host
11. the end-to-end and impairment suites, on the local Docker

`scripts/check.sh --quick` runs steps 1 to 4 alone, for the edit loop.

Step 11 needs `/dev/uinput`, and uinput devices appear on the kernel that Docker runs on. A shared build host should not get them, so check.sh copies the four binaries the suites use out of the container and runs `scripts/e2e.sh` with `DOCKER_HOST` unset. With `DOCKER_HOST=ssh://build-host`, steps 1 to 10 run on `build-host` and the devices appear on the machine that runs check.sh.

## Unit and property tests

`tests/vectors/` holds golden vectors, each beside the inputs that produced it. `scripts/gen-vectors.py` writes them from protocol.md with Python's standard library alone, so the Rust code is checked against a second encoder of the spec rather than against itself. The script brings its own ChaCha20-Poly1305 and checks it against the example in RFC 8439 before it writes or checks a vector. A vector changes only when the spec changes.

`crates/proto/tests/properties.rs` checks these properties with `proptest`:

- Decoding a valid datagram and encoding it again gives the same bytes.
- The decoder rejects a valid datagram with any bit flipped, with bytes cut or added, or with a forged tag.
- The decoder never panics on random bytes under any key.
- Sequence comparison keeps its order across wraparound, and a sequence half the ring away is neither newer nor older.
- Within a quarter of the ring, a later sequence is always newer than an earlier one (`sequence_order_is_transitive_in_a_window`).

The generated datagrams set reserved bytes, and each field whose flag is clear, to 0. The properties call the crate through their own `decode` and `encode` helpers, the harness contract, and a change to the crate's API changes only those two helpers.

`cargo-fuzz` fuzzes the decoder in `fuzz/fuzz_targets/decode.rs`, the receiver's handshake state machine in `fuzz/fuzz_targets/handshake.rs` with signed hellos, encrypted states and switches, raw bytes and clock steps, and the sender's session in `fuzz/fuzz_targets/sender.rs`. In the handshake target a state or switch may go first with one bit flipped, and the receiver must leave the pad as it was. The sender target feeds signed hello-acks, encrypted feedback, replays, raw bytes, clock steps, capability changes and the switch chord. It checks every event against the datagram behind it, which catches a connection without a hello-ack to the current hello, applied feedback without the session's tag, a switch without a 2 s hold of the chord, or a hello-ack that moves a session which has applied a feedback. After each tick it also checks that the sender drops a session once it has been silent for `SILENCE`. A crash that fuzzing finds must become a regression test before its fix merges. The targets run with `--sanitizer none` on the pinned stable toolchain, because the address sanitizer needs nightly and `padwire-proto` forbids `unsafe`. `gen-vectors.py --corpus DIR` writes the valid vectors as seeds, and `fuzz/seeds/sender` holds sender step sequences that connect, go silent, take a late hello-ack, refuse a bad tag, change capabilities and switch the pad.

### Vector files

Each file starts with one `#` comment line, followed by sections. A section starts with a `[name]` line and holds `field = value` lines. Byte strings are lowercase hex and may be empty. Integers are decimal and may be negative, while booleans read `true` or `false`. `key` is the 32-byte key that a message is signed or encrypted with. A hello or hello-ack is signed with the pre-shared key (PSK). The other messages use the session key from `session_key.txt`, whose uplink key encrypts a state or switch and whose downlink key encrypts a feedback, as `direction_key.txt` gives them.

The last line of each section is the result: `bytes`, the whole datagram, in every file except `session_key.txt`, where it is `session_key`, `direction_key.txt`, where it is `direction_key`, and `sequence.txt`, where `newer` says whether `a` is newer than `b`. Each datagram in `reject.txt` is one the decoder must refuse, and its `reason` is `length`, `magic`, `version`, `type` or `tag`. `gen-vectors.py` names the fields of each file.

## Time

The sender and the receiver read time through the `Clock` trait from `padwire-time`, so every timing rule is a deterministic test on a fake clock, and no test sleeps to wait for a timer. `Instant` counts whole microseconds since the clock started, and `wire_micros()` gives its low 32 bits, the sender time of a state. Code takes any `C: Clock`, and production passes `SystemClock`, the monotonic clock. A test passes a `FakeClock` to the code and keeps a clone, since clones share one time, then calls `advance(Duration)` or `set(Instant)` on the clone.

The fake clock tests cover these rules:

- the 4 ms and 20 ms send intervals
- the neutral pad after 500 ms without an applied state, and the unplug after 30 s
- the hello retry every second, and a new handshake after 3 s without a hello-ack or feedback
- the 1 ms gap that merges evdev frames into one state
- feedback repeated every 50 ms while a motor is on, and rumble stopping when its time to live (TTL) runs out
- each feedback sent again 2 ms after the first, unless a newer feedback replaced it in those 2 ms
- PS and Share held 2 s before the sender sends a switch, which it repeats every 100 ms for up to 3 s
- the sender's grab on the pad, taken with a session, kept through a handshake for new capabilities until 3 s after the receiver was last heard, and released at once on silence

## fakepad

`padwire-fakepad` creates a DualShock 4 (DS4) through `/dev/uinput`, the way hid-playstation registers one over Bluetooth, as vendor `054c` and product `09cc`. Its pad node is named `Sony Interactive Entertainment Wireless Controller`, beside ` Touchpad` and ` Motion Sensors` nodes. The pad node has the DS4's buttons, sticks, triggers and hat, and `FF_RUMBLE`, so the sender's `EVIOCSFF` path runs against it. The touchpad node reports the click and two touches, and the motion node reports the gyro, the accelerometer and `MSC_TIMESTAMP`.

fakepad plays a script, with one step per line in the form `<wait-ms> <id> [field=value]...`. The wait counts from the previous step, each id must be unique, and `#` starts a comment. A field that a line leaves out keeps its value from the step before. [crates/fakepad/scripts/smoke.pad](../crates/fakepad/scripts/smoke.pad) is an example.

| field | value |
| --- | --- |
| `neutral` | a bare word that resets every field, before the fields after it on the line |
| `buttons`, `press`, `release` | button names joined by `+`, or `none`: cross, circle, square, triangle, l1, r1, l3, r3, share, options, ps, touchpad |
| `lx`, `ly`, `rx`, `ry`, `l2`, `r2` | 0 to 255, with sticks at rest on 128 |
| `hat` | 0 to 8 as in protocol.md, or up, up-right, right, down-right, down, down-left, left, up-left, centre |
| `gyro`, `accel` | three i16 values joined by commas, in DS4 raw units of 16 per degree a second and 8192 per g |
| `touch0`, `touch1` | `id,x,y` with id 0 to 127, x 0 to 1919 and y 0 to 941, or `up` |

The receiver gets the motion values that the script gives. fakepad writes them to the motion node in the kernel's units, 1024 per degree a second and 8192 per g, as hid-sony and hid-playstation do for a real DS4, and the sender converts back with the resolution it reads from the node.

`padwire-fakepad [--wait] [--hold MS] [--mknod] SCRIPT` prints one line per event to stdout. Each time is in microseconds of `CLOCK_MONOTONIC`, so a test can compare it with the sender's clock on the same host:

    ready pad=/dev/input/event4 touchpad=/dev/input/event5 motion=/dev/input/event6
    state t=2571156539423 id=cross
    ff-upload t=... effect=0 strong=49152 weak=16384 length=500 delay=0
    ff-play t=... effect=0 count=1
    ff-stop t=... effect=0
    ff-erase t=... effect=0
    done t=...

A `state` line's time is read just before that step's events are written. The options are:

- `--wait` reads one line from stdin before the first step, which gives the test time to start the sender.
- `--hold MS` keeps the device for that long after the last step, to collect rumble.
- `--mknod` creates the `/dev/input` nodes itself, for a container that has no devtmpfs, started with `--device /dev/uinput --device-cgroup-rule 'c 13:* rw'`.

A Rust test can use the library instead, with `Fakepad::create`, `apply` for each `State`, and `feedback()` for the force feedback events and the motors playing now. The crate's `tests/uinput.rs` checks the nodes and a rumble round trip, and passes with a note when `/dev/uinput` is missing.

The nodes appear on the host's kernel even from a container, and a desktop's X server would take the touchpad node as a pointer. A udev rule on that machine makes libinput ignore every event node whose phys starts with `padwire-`.

```udev
ACTION=="add|change", SUBSYSTEM=="input", KERNEL=="event*", ATTRS{phys}=="padwire-*", ENV{LIBINPUT_IGNORE_DEVICE}="1"
```

fakepad's phys is `padwire-fakepad/<pid>`. A new test device must keep that prefix, or a scripted touch moves and clicks the host's desktop.

## xprobe

`padwire-xprobe` runs on Windows and reads XInput, whatever pad backs it:

- `padwire-xprobe watch [--pad N] [--poll-ms MS] [--for-ms MS]` polls `XInputGetState`, every millisecond by default, until it is killed or `--for-ms` runs out. It prints a line whenever the packet number or the connection changes.
- `padwire-xprobe rumble LEFT RIGHT [--pad N] [--for-ms MS]` sets both motors, each from 0 to 65535, with `XInputSetState`, and sets them back to 0 after `--for-ms` when it is given. It exits 1 when XInput returns an error.
- `padwire-xprobe scan` prints one line for each of the four slots, and exits 1 when none is connected.

Each line starts with the microseconds since the tool started. Sticks are XInput's signed values, and `held` names the pressed buttons:

    t_us=1252043 pad=0 packet=2 buttons=0x1000 held=a lt=0 rt=200 lx=0 ly=0 rx=0 ry=0
    t_us=3261915 pad=0 absent error=1167
    t_us=341 pad=0 rumble left=65535 right=32768 error=0

## End to end on Linux

The end-to-end suite runs the real fakepad, sender and receiver, and compares the states that the receiver applies with the script that fakepad plays. `tests/e2e` is the `padwire-e2e` crate. Its library writes the scripts, parses the logs and gives the verdicts, and step 4 of the gate runs its unit tests on any host. Its binary starts the processes.

`scripts/e2e.sh BIN_DIR [run...]` runs the binary in a privileged `padwire-netem` container with `/dev/uinput`, and a tmpfs on its `/tmp`, where each run keeps its FIFO and logs. On a disk that other work keeps busy, a write to a file there waits for the journal, and holds the receiver or the sender for seconds. A run is `direct`, a preset from [Impaired network](#impaired-network), or `latency`, and all seven run by default.

Each run starts `padwire-fakepad --wait --mknod`, copies its three nodes into a directory of its own and passes that directory to the sender's `--dev`, so the sender cannot see any other DS4 on the host. The receiver runs with the `null` feature and `--latency-probe`, and writes each state that it would submit as a JSON line into a FIFO that the suite reads. The suite grows the FIFO to 1 MiB, so a suite thread that the host stalls for seconds never blocks the receiver on a full pipe. The suite stamps each line with `CLOCK_MONOTONIC`, the clock of fakepad's lines. `direct` runs both ends on the container's loopback. The script starts once the receiver logs its plug.

The script has 750 states 8 ms apart, then the touchpad held for 3 s, then Share and PS held together for 2.5 s, then a final state. The left stick encodes each state's code as `lx + 256 * ly`, and the right stick stays at 0, so no scripted state reads as neutral. The suite drives three events and then checks the whole log:

| check | passes when |
| --- | --- |
| order | no applied state has a lower code than one applied before it, and every applied code belongs to a scripted step |
| completeness | every scripted state is applied, or missing for a reason outside the receiver, checked in `direct` and `lan` alone |
| rumble | the touchpad press plays rumble on fakepad through the latency probe |
| time to live | 300 ms after the rumble starts, the suite freezes the receiver with `SIGSTOP`, and fakepad's `ff-stop` follows within the 150 ms TTL plus the preset's delay and jitter plus 25 ms. `SIGCONT` then resumes the receiver |
| release | no rumble plays once the touchpad is released |
| switch | one DS4 plugs 2 s to 2.3 s after the chord goes down, plus the preset's delay and jitter plus 25 ms, and no applied state has PS beside Share |
| neutral | 200 ms after the receiver applies the final state, the suite stops the sender with `SIGTERM`. The neutral pad follows within 500 ms plus the preset's delay and jitter plus 25 ms, and 495 to 525 ms after the last state the receiver applied |

A state can go missing without the receiver at fault. The sender sends the pad as it reads it, so when other work on the host takes the CPU from the sender for the whole 8 ms that a state lasts, the sender reads that state and the next one together, and [docs/protocol.md](protocol.md) sends them as one. The kernel also drops a datagram that finds the receiver's socket full, and in `lan` the jitter can reorder two states the sender sent within 0.1 ms of each other, after which the receiver drops the older one as stale. Fakepad stamps each step before it writes it, so a wait of its own between the two shortens the time the step spends on the pad. Every half millisecond, the suite reads the drop count of the receiver's socket from `/proc/<pid>/net/udp`, in the receiver's own network namespace, and the run-queue wait of the sender's and fakepad's main threads from the second field of their `schedstat`. A missing state passes when, between fakepad stamping it and the receiver applying a later state, the drop count rose, or the two run-queue waits together grew by at least the time between that stamp and the next one, less the 1 ms a frame may wait. Further missing states pass up to the number of stale states in the receiver's drop reports. Any other missing state fails the run. On one Linux host beside 14 busy loops, every missing state of 10 runs fell in the second case, with the sender waiting 9 to 11 ms for a CPU across a state of 6 to 8 ms, and no drops. In a full gate on a second host, one state lasted 1.6 ms between its stamp and the next while the sender waited for nothing.

The 25 ms covers real processes on a shared host: scheduling, the pipe to the suite, and the shell that sends each signal. The suite waits for lines in the log, and its only fixed delays are the 300 ms and 200 ms that place each event.

## Impaired network

The end-to-end suite runs again through `tc netem` between two network namespaces, one for each end, with these presets:

| preset | delay | jitter | loss | reorder |
| --- | --- | --- | --- | --- |
| lan | 0.2 ms | 0.1 ms | 0 | 0 |
| wifi | 3 ms | 2 ms | 1% | 0 |
| wifi-bad | 5 ms | 20 ms | 5% | 2% |
| spikes | 3 ms, with a 200 ms stall every 2 s | | 1% | 0 |
| outage | a 2 s blackhole, then lan again | | | |

Each value applies once in each direction. spikes matches the stalls of up to about 200 ms that pings to the screen showed.

### Rig

`scripts/netem.sh` builds the rig inside a privileged throwaway container, and never in a host's own namespaces. Its image is `scripts/netem/Dockerfile`. The preset's netem qdisc sits on the egress of both ends. Both veth ends have GRO on and TSO off, so veth delivers through NAPI in the order the qdisc releases. Without it, each packet waits on the backlog of the CPU that sent it, and a burst after a stall could arrive behind a later packet.

spikes and outage change over time, on a schedule counted from when the commands start. spikes blocks the queue in both directions for 200 ms every 2 s, then releases the waiting packets at once, which is what a Wi-Fi stall looks like from the receiver. `scripts/netem/plug.py` keeps that schedule and forks a process for each direction, and both send their netlink request at the same deadline. A release dequeues the held burst inside its own request, so two `tc` calls opened one direction 1.5 to 3.3 ms before the other, while the forked pair opens both within 15 µs, as a real outage does. outage switches netem to 100% loss 3 s in, and back to lan 2 s later. Each change prints a `netem:` line on stderr, such as `netem: stall start`.

### Interface

The rig takes a preset and two commands, and runs each command with `sh -c` in its own namespace:

    scripts/netem-docker.sh [docker run options] -- <preset> <sender-cmd> <receiver-cmd>

`netem-docker.sh` builds the image, streams `scripts/` into the container at the repository's own path and runs `scripts/netem.sh` there, so it runs the same on a remote `DOCKER_HOST` such as `ssh://build-host`. Options before `--` go to `docker run`, such as `--device /dev/uinput` for fakepad, or a volume for the receiver's log. A volume's source is a path on the docker host, so binaries for a remote run must already be there. A privileged container that has iproute2 can call `scripts/netem.sh <preset> <sender-cmd> <receiver-cmd>` directly.

Both commands see `NETEM_PRESET`, `NETEM_SENDER_ADDR` and `NETEM_RECEIVER_ADDR`. The receiver starts first and the sender right after it, without a wait, and the sender's hello retry covers the gap. The run ends when the sender exits. The rig then sends TERM, and later KILL, to every process left in either namespace, and deletes both namespaces. It does the same on INT, TERM or HUP.

The exit status is the sender's, or 1 when the receiver exits non-zero on its own. A receiver that fails while the sender still runs ends the run at once. The rig ignores the receiver's status after its own TERM.

### Self-test

`scripts/netem-selftest.sh [preset...]` checks each preset with plain UDP, before any padwire code runs through it. `scripts/netem/udpprobe.py` sends a 68-byte datagram from each end to the other at 250 Hz and logs every arrival. Both namespaces share `CLOCK_MONOTONIC`, so each delay is measured one way. The probe checks the mean, deviation, p1 and p99 of the delay, the loss, the reorder, the stall schedule of spikes and the gap of outage, each against netem's model with a tolerance that `udpprobe.py` sets.

The probe checks only that reorder is at least the table's. In netem's model, each delay is drawn uniformly from the delay plus or minus the jitter, and a packet whose draw is below zero leaves at once, as does each reordered packet. The 20 ms jitter of wifi-bad reorders about 42% of packets at 250 Hz, far more than its 2%.

### Suite through the rig

The suite runs the rig itself, once for each preset, from inside its container. The sender's shell waits for a file that the suite writes at the end. The run then goes on after the suite stops the sender, while it measures the neutral pad. spikes and outage add these checks:

- spikes has no neutral pad during its 200 ms stalls. The suite freezes the receiver 300 ms after a `stall end` line, which keeps the next stall out of the TTL that it measures.
- outage has exactly one neutral pad while the sender runs, inside the blackhole, at most 525 ms after the blackhole starts and 495 to 525 ms after the last state. The first state after `blackhole end` arrives within 3 s, from the same processes.

## Adversarial

`tests/adversarial` runs the release `padwire-receiver` with the null backend and the release `padwire-sender` with no pad, as child processes on loopback. They talk through a proxy that forwards and records each datagram. A test can derive the session key from the PSK and the captured handshake, and send any datagram again from either end's address. The harness's `Lines` records each line of each end's output with the time it arrived. `scripts/check.sh` builds both binaries and runs the suite with `--ignored --test-threads 1`, because the tests need those binaries and the flood needs the host to itself.

- **Replay.** Within a session, the proxy drops the live sender's datagrams while every captured state, the hello, the hello-ack and each feedback go back to the receiver, and no state is applied. The drop report counts the states as stale and the hello-ack and feedback under direction, and the hello gets one reack. The hello-ack and old feedback sent back to the sender leave its session and its echoed feedback sequence unchanged. Across sessions, after the sender restarts, the receiver counts the old hello as a replay and its states as another session's.
- **Switch.** The test encrypts a switch to the DS4 under the uplink key of the captured handshake. The receiver replugs, and the sender reads the DS4 from the next feedback. A feedback under another key with the DS4 as its pad leaves the sender's pad alone. Then the proxy sends a switch with a flipped tag bit, one under the PSK, one under a random key, the applied switch twice more, an older sequence, a pad of 3 and one for another session id. The drop report counts 3 forged, 3 stale, 1 malformed and 1 session, and no second replug follows. Old feedback with the Xbox 360 pad as its pad leaves the sender on the DS4. After the sender restarts, the old session's switch counts under session.
- **Wrong key.** A second sender with another PSK sends at least 3 hellos in 2.5 s through its own proxy, which never sees a reply. The receiver counts them as forged, and keeps its one session and pad.
- **Forgery and bit flips.** While the proxy drops the live sender's datagrams, states go to the receiver with one bit flipped in the ciphertext, the tag or the sequence. Two more claim a sequence 1000 ahead with cross pressed, one sealed under a wrong key and one with a zeroed tag. Feedback with a flipped bit, or sealed under a wrong key with a sequence 1000 ahead, goes to the sender. The receiver applies none of those states and counts each one as forged, and the sender's later states echo only feedback the receiver really sent.
- **Flood.** Forged datagrams go out at 100 000 a second for 10 s, half from `127.0.0.1`, the allowed address, and half from `127.0.0.2`. 30% are hellos, 20% live-session states and 10% live-session switches, all with bad tags, which each cost the receiver a tag check. 10% each are states for other sessions, hello-acks, feedback sent to the receiver, and headers on random sizes under 200 bytes. The receiver must apply, in order, every state that reached its socket. The kernel drops a datagram that finds the socket's buffer full, as it does when other work on the host takes the CPU from the receiver. The proxy reads the socket's drop count from `/proc/net/udp` around each datagram it passes on, and a state sent while that count rose, with no state line before the next state, counts as lost there rather than against the receiver. The p99 latency of the applied states from the proxy to the receiver's log may rise by at most 1 ms, and the slowest may take at most 5 ms longer than the slowest before the flood. Each latency leaves out the time the receiver's main thread and the harness thread reading its log spent runnable without a CPU, summed from the second field of their `schedstat` as the proxy sent the state and as its line arrived. It also leaves out the time the test's cgroup waited for memory, read from the `some` total of `/sys/fs/cgroup/memory.pressure`, which counts as zero on a host without cgroup v2. Both belong to the host's other work. The flood keeps the receiver runnable, and a runnable receiver on a loaded host waits out other tasks' time slices. On a host that swaps, the receiver or the reader can wait tens of milliseconds for a page. On a build host with its memory full, one state in 25 runs took 16 ms, and the cgroup had waited 14 ms of that for memory. A delay the receiver spends working or sleeping still counts. The proxy also reads the socket's receive queue from `/proc/net/udp` as it sends each state. A state sent behind datagrams already queued waits until the receiver has read them, and on a loaded host that queue grows while other work holds the receiver off the CPU. Such states answer only to the bound on the slowest state, and at least a quarter of the states in the flood must find the socket empty, so a receiver too slow to keep its own socket empty still fails. A receiver that waited for a CPU longer than it ran over the flood, summed as above, cannot keep its socket empty, so that rule does not judge it. The receiver's CPU time over the flood, read from `/proc/<pid>/task/*/schedstat`, must stay under one core.
- **Cost of a forged datagram.** Forged datagrams in the flood's mix go out at 50 000 a second for 4 s, all from the allowed address, each to the receiver and to a bare receive loop on a socket of the harness's own. The receiver's CPU time over the flood comes from the first field of `/proc/<pid>/task/*/schedstat`, less its idle rate over the 3 s before, divided by the datagrams its drop reports count. The loop reads the clock once per datagram, as the receiver does, because on a host without a TSC each read is a system call. The loop's thread time is divided by the datagrams it read. The receiver may spend at most 1.75 times what the loop spends on each one. Load on the host slows both alike, since they read the same datagrams at the same moment. One bound on the ratio then fits a loaded host and an idle one, which a bound in time cannot do. On one Linux host the receiver took 3.6 to 4.7 µs per datagram idle and 6.5 to 7.9 µs beside 12 busy loops, while the ratio stayed between 1.09 and 1.29 in 27 runs. Sixteen extra tag checks on each forged hello raised the ratio by about 0.4 and failed 6 of 6 runs, idle and loaded. With eight extra checks the ratio rose by 0.2 to 0.3, which failed the 3 loaded runs and passed the 3 idle ones. Opening live-session states with ChaCha20-Poly1305 in place of checking a BLAKE2b tag raised the ratio on a second host from 1.09 to 1.17 to 1.20 to 1.29, in 5 alternating runs of each, and to 1.40 once while other suites loaded the host. On a 24-CPU host beside three looped `scripts/check.sh --quick` containers, the ratio stayed between 1.24 and 1.46 in 10 runs, too close to a bound of 1.5. Sixteen extra tag checks on each forged hello raised it to 1.91 to 2.03 and failed 5 of 5 runs there. The bound is 1.75, which leaves room above the first and below the second. Counting instructions would be steadier still, but `perf_event_open` fails with EPERM inside the gate's container.
- **Restart.** The test kills the receiver and starts it again on its port. The sender's next hello comes 3 s after the last feedback it heard, and states resume one round trip later, within 3.1 s of the restart.
- **Old hello after a restart.** A restarted receiver has forgotten the nonces of earlier sessions, so a hello captured before the restart opens a session again. protocol.md keeps that session waiting for a state, which needs the PSK to seal. The gaps between the live session's states must stay under 200 ms, and the pad stays off neutral throughout.
- **Old hello inside the handshake window.** The proxy sends an old hello to the receiver right behind a real one, before the real session's first state. This runs once after a receiver restart, before any session is open, and once with a live session when the sender restarts. Over the next 3.5 s the gaps between applied states must stay under 200 ms. The old hello gets its own waiting session, and no handshake after 3 s of silence follows.
- **Second hello-ack for a heard hello.** After a receiver restart, the live session's old hello goes to the receiver again, which answers it with a new session. For 8 s the proxy then sends the sender that hello-ack and the old one, both every 500 ms. The sender has heard a feedback of its session, so it drops both and shakes hands again after 3 s of silence. At least 50 states are applied in the last 3 s.

## Real binary under qemu

The release `armv7-unknown-linux-musleabi` sender, the exact binary that goes on the screen, runs in a 32-bit ARM guest under `qemu-system-arm` and plays rumble on a fakepad DS4. The guest's 32-bit kernel checks every struct and ioctl number that the sender passes the way the screen's kernel checks them, such as the `input_event` time fields, the size of `ff_effect` and the `EVIOCSFF` number built from it. User-mode `qemu-arm` cannot run this test, because it forwards no evdev ioctl and would hand the 32-bit binary the host's 24-byte `input_event` in place of the 16 bytes it expects.

`scripts/qemu/Dockerfile` builds the image from Debian trixie-slim pinned by digest. It holds `qemu-system-arm`, Debian's armhf `armmp` kernel with its `evdev` and `uinput` modules, and a static busybox, each at a pinned package version. The kernel pin is the version of the `linux-image-armmp` metapackage, and the build takes the kernel package's name from the metapackage's dependency, since Debian renames that package when the kernel's ABI changes. A point release or a security upload that drops one of those versions fails the build until Renovate moves the pins. `scripts/qemu/boot.sh` packs the sender, the test and `scripts/qemu/init` into an initramfs, and boots the `virt` machine on a Cortex-A15 with no network. The init loads both modules, runs the test and powers off, and `boot.sh` exits 1 unless the console shows the test passing.

The test is `release_sender_on_arm` in `crates/sender/tests/qemu.rs`, built for `armv7-unknown-linux-musleabi` and ignored outside the guest. It creates a fakepad through the library, and a minimal receiver on `padwire-proto` answers each hello with a hello-ack. With the binary that `PADWIRE_SENDER` names running with `--sys /sys --dev /dev/input`, it plays [crates/sender/tests/fixtures/qemu.pad](../crates/sender/tests/fixtures/qemu.pad) and checks these:

- Each state the receiver decodes has the motion flag set, and equals the step being played or the one after it, and every step arrives in order. Each step changes the pad node or the motion node alone, so no state mixes two steps.
- Feedback with motors 200 and 100 and a 150 ms TTL uploads and plays one rumble effect with magnitudes 51400 and 25700. The sender stops it 150 to 400 ms after the receiver sent the feedback.
- Feedback with motors 255 and 0 updates that effect in place and plays it again. Killing the sender with `SIGKILL` while it plays makes the kernel erase the effect as the node closes, and leaves fakepad with nothing playing.

A sender whose `input_event` has 64-bit time fields fails the first check, and one that builds `EVIOCSFF` with the 48-byte x86_64 size fails the rumble check.

In the gate, the check container builds the test beside the release sender and copies both into `target/qemu/` in the target volume. The gate then builds the image on the same `DOCKER_HOST`, and boots the guest in a second container with that volume mounted read-only. The uinput devices are created in the guest's kernel. The step creates nothing on the Docker host's kernel, so it runs on a remote `DOCKER_HOST` with steps 1 to 9. Only step 11 needs the local Docker.

## Installers

`tests/install/run.sh` runs both installers against a stand-in for a screen in Developer Mode, on the Docker host that `DOCKER_HOST` names. The stand-in is an Alpine container with a Key Server on port 9991, which serves a PEM key under AES-128-CBC, an sshd on port 9922 that offers `ssh-rsa` alone as `prisoner`, and a fake `luna-send-pub` in `tests/install/luna-send-pub`. The fake answers install, remove, the boot hook and the service the way the screen does, logs every call, and installs a service that records the key and address it starts with. It installs as root through `doas`, so the app's folder is root-owned with mode 0755 as after a first install on the screen, and it runs the service as uid 6707 in the group 5000 that it shares with `prisoner`, as the screen does. That service also logs its pid and the sha256 of the package it came from at each start and stop, and the fake's installer leaves it running, as the screen's does. Some app ids make it refuse an install or end before the final state, and a file without the ar header of an `.ipk` fails to extract. A `--root boot` call plays a boot: it opens the boot hook's folder to every uid and writes the line the hook logs there.

The stand-in and its clients share an internal network on `198.51.100.0/24`, so nothing leaves the Docker host. Before the clients start, `tests/install/run.sh` runs `scripts/ci.sh release` on a copy of the scripts with version 9.8.7, a fake receiver and a fake `.ipk`, and the stand-in serves the result over HTTP as a release, beside a second one whose `.ipk` does not match its `SHA256SUMS`. The clients run the scripts that step stamped, and a copy from the tree for the case of a script without a version.

`tests/install/test-install-tv.sh` runs `install-tv.sh` under dash in Debian and under busybox ash in Alpine. Both clients run a current OpenSSH. The rig leaves out OpenSSH older than 8.4, which ignores `SSH_ASKPASS_REQUIRE` and calls the passphrase helper only with `DISPLAY` set, because only distributions past their end of support, such as Ubuntu 20.04, still package it. It covers setup with the passphrase on stdin and under a tty, a host key that changed, each install failure, the checks against `SHA256SUMS` and its signature, the download of a release and each way it can fail, every command, `all` with and without an `.ipk`, `uninstall`, and a watcher that fails when the passphrase shows in any process's arguments. An install over a running sender has to show the old pid stopping and a new pid starting from the new package, and a sender that ignores its stop file has to fail the install. The release key's signature is faked with a gpg shim, since its private half is not in the tree, while a throwaway key checks that a good signature by any other key is refused.

`tests/install/test-install.ps1` runs the screen half of `install.ps1` in the pinned `mcr.microsoft.com/powershell` image, with watchers for the passphrase and the key on both ends. It also covers the download of the release with and without gpg, the files beside the script, the parameter sets of `-Uninstall`, the embedded `run.ps1`, and `-Uninstall` itself with stand-ins for the Windows cmdlets it calls. The receiver half needs Windows, its firewall and its task scheduler. The maintainer runs that half on a Windows machine, with scripts that live outside this repository.

## On Windows

The gate builds the receiver for Windows but cannot run it against ViGEmBus. Before a receiver change merges, the maintainer runs the release receiver on a Windows 11 machine with ViGEmBus, beside a Linux host that plays a fakepad through the real sender. That run checks, for an Xbox 360 pad and a DS4, that a fresh pad reads centred, that every scripted state arrives in order, that rumble set on Windows plays on fakepad, that the sender logs feedback round trips, and that the Share and PS chord switches one pad to the other and back. The scripts for that run depend on the maintainer's own machines and live outside this repository, and a contributor's receiver change gets the run from the maintainer. Through XInput, a fresh Xbox 360 pad on ViGEmBus reads its sticks off centre until its first report other than neutral. The receiver primes each new pad against that, and the first of those checks covers it.

## Private details

`scripts/check-private.sh` fails when a file in the tree contains an RFC 1918 address, such as one under `192.168.`, or a host name under `.lan`. It reads the files git tracks, plus the untracked ones that `.gitignore` leaves in. A new file counts before it is added. With `PADWIRE_DENYLIST` set to a file, it also fails on any line that matches one of the file's patterns, which are extended regular expressions, one per line, with `#` comments. The maintainer keeps that file outside this repository, since it holds the addresses and host names it looks for. Without it, as in CI, only the generic scan runs. Write examples with the addresses that RFC 5737 reserves for documentation, such as `192.0.2.20` and `198.51.100.2`, and with host names under `.example`.

## Latency

padwire measures latency in two ways here, and a third on Windows.

- **Round trip from the protocol.** The sender logs the p50, p99 and maximum round trip every 10 s, from the time echoed in feedback, as an `rtt` line.
- **Closed loop, without clock sync.** With `--latency-probe`, the receiver starts rumble on the virtual pad's output path whenever the touchpad button goes down, and stops it when the button comes up. On an Xbox 360 pad that path is `XInputSetState`. A DS4 target has no XInput slot, and its probe enters at the receiver's feedback hub instead. The sender times its own `EV_KEY` to the rumble arriving, which covers both directions. The suite's `latency` run does this on the loopback with the null backend: fakepad presses 1 000 times, 25 ms down and 25 ms up. Each press sets its own code on the left stick, so every state the receiver applies identifies the press it came from. The suite takes the presses that the receiver applied as the touchpad going down, and gives each rumble that starts on fakepad to the latest earlier press still waiting for one. It times each pair on fakepad's clock, from the press's `state` line to the `ff-play`, and a rumble that arrives after its release counts with its latency. The run fails when one of those presses doesn't get rumble. When the host keeps fakepad or the sender off the CPU for longer than a press, the sender reads the press and its release together. [docs/protocol.md](protocol.md) sends frames that wait as one state, and that press only shows up inside its neighbour's state at the receiver. The run counts such a merged press and passes it, provided the way there lost nothing. The suite reads the receiver socket's drop count from `/proc/net/udp` before the receiver stops, and a merged press fails the run when that count or the receiver's drop report is above zero.
- **Closed loop on Windows.** The maintainer runs the same presses against the release receiver with `--latency-probe` on ViGEmBus, with fakepad and the sender on a Linux host on the same LAN, outside this repository. It reports the same distribution on fakepad's clock, the presses without rumble, and the presses whose rumble stopped before the release.

On an Xbox 360 pad, the probe takes the XInput slot whose `XInputGetState` reads the report the receiver last sent, and keeps it until the release. It logs `probe-failed` when no slot or more than one matches. While the touchpad stays down, the probe sets its rumble again every 100 ms (`PROBE_REPEAT`), which would limit a reset of the motors by ViGEmBus to 100 ms, and it logs `probe rumble=` only when the button changes. `crates/receiver/tests/net.rs` checks the repeat on the fake clock.

## Coverage and mutation

Step 6 of the gate runs `cargo llvm-cov` on `padwire-proto`. Before a release, `scripts/mutants.sh` runs `cargo mutants` on `padwire-proto` in the gate's container, and each surviving mutant must get a test, or a reason in the pull request. Both tools are pinned in their scripts.

These surviving mutants behave like the original:

- `1 << 0` becomes `1 >> 0`.
- `|` becomes `^` between disjoint bits, in each `ALL` flag set, `Psk::from_hex` and `Touch::encode`.
- `<` becomes `<=` on the header length in `peek`, which rejects an 8-byte datagram either way.

## CI

`.github/workflows/ci.yml` defines the `host`, `webos` and `windows` jobs, and each runs `scripts/ci.sh <job>`. The `host` job runs `scripts/check-private.sh` first, without a denylist. `scripts/ci-local.sh host|webos|windows` runs the same script in an ubuntu-24.04 container on the host that `DOCKER_HOST` names, and copies the `.ipk` or the `.exe` files to `build/ci-local/<job>/`. The Windows job fails when `scripts/check-dll-imports.sh` finds a MinGW runtime DLL import, or when a second build of the receiver in a clean target directory gives different bytes. The receiver is reproducible because `.cargo/config.toml` strips its symbols and links it without a PE timestamp, so a deployment can pin the exe by sha256. Panic messages hold the source path of every crate from the registry, which lives under cargo's home, `~/.cargo` on the hosted runner and `/usr/local/cargo` in the container. `scripts/ci.sh` maps that folder to `/cargo` in the sender and the receiver, and fails when the builder's cargo home still shows in either binary, so the release and a `scripts/ci-local.sh` build of one commit give the same bytes. The webOS job fails when a second packaging of the sender gives a different `.ipk`. `ares-package` stamps the build time and the umask on the package, so `scripts/package-ipk.sh` rebuilds it with the commit time on every member, sorted entries, root owners and a gzip without a timestamp. Every clean run of one commit gives the same `.ipk`, so a deployment can pin it by sha256 too.

A `v*.*.*` tag on main runs `.github/workflows/release.yaml`, which fails unless the tag matches the version in `Cargo.toml`, `appinfo.json` and the boot hook's `package.json`. It runs the `webos` and `windows` jobs, and `scripts/ci.sh release` writes the version from `Cargo.toml` over the one `@VERSION@` placeholder in `scripts/windows/install.ps1` and `scripts/install-tv.sh`, and fails when a script has more or fewer than one. It then writes a `SHA256SUMS` of the two stamped scripts, the `.exe` and the `.ipk`. The GitHub release contains those four files, `SHA256SUMS` and its detached `SHA256SUMS.asc`, and no archive.

With `PADWIRE_SIGN_PASSPHRASE_FILE` set, `scripts/ci.sh release` signs `SHA256SUMS` with the key in the `GNUPGHOME` that the caller set up. The release job imports the key from the `GPG_PRIVATE_KEY` and `GPG_PASSPHRASE` secrets into a fresh `GNUPGHOME` under the runner's temporary folder, and deletes it when the step ends. A signature records when it was made, so a rebuild of one commit matches the last one in every file except `SHA256SUMS.asc`. Without the variable, as in a local run, nothing is signed.

`.github/workflows/security.yaml` runs CodeQL over the Rust code and the workflows on each pull request, and `scripts/ci.sh deny` on main, on `deps` and every night. `deny.toml` allows crates from crates.io alone, under GPL-3.0-or-later, MIT, Apache-2.0, BSD-3-Clause or LGPL-2.1-or-later, the licenses that the workspace and the crates it links use today, all compatible with GPL-3.0-or-later. A crate under any other license, or from a git repository or another registry, fails the job, and so does an advisory in a dependency of the sender or the receiver. A second version of one crate only warns. `deny.toml` leaves the dev-dependencies out, and a second run with an empty config reports their advisories as a warning on the job summary.

Renovate opens its updates against a `deps` branch, and `.github/workflows/deps.yaml` squashes that branch into main once a week. Custom managers in `renovate.json` find the pins inside the scripts, such as the images pinned by digest, the MinGW packages in `scripts/ci.sh` and the Debian packages in `scripts/qemu/Dockerfile`. Renovate's `deb` datasource reads only a suite's `Packages.gz`, which trixie-security and trixie-updates do not publish. The qemu image's pins use two custom datasources instead, which read Debian's madison on qa.debian.org. Madison lists each binary package's version in trixie, trixie-security and trixie-updates for one architecture, and this command prints what Renovate sees for the kernel:

    curl -fsS 'https://qa.debian.org/madison.php?package=linux-image-armmp&a=armhf&s=trixie,trixie-security,trixie-updates&text=on'

The image's `debian.sources` lists the same three suites, so `apt-get` finds whichever version Renovate picks. `RUSTUP_VERSION` is a manual bump, as [docs/development.md](development.md#manual-bumps) describes.

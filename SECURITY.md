# Security

padwire turns datagrams from the LAN into a virtual pad on a Windows PC, and a pad can open the Xbox Game Bar and Steam Big Picture. An attacker without the key who can still press buttons on that pad has remote control of the PC.

## Reporting a vulnerability

Report it privately through GitHub's private vulnerability reporting, on the [new advisory page](https://github.com/h3nc4/padwire/security/advisories/new) of this repository. Do not open a public issue or pull request for it. A report helps most with the version or commit, the steps or packets that show the flaw, and what an attacker gains.

Only the latest release gets fixes.

## Scope

- **The protocol** in [docs/protocol.md](docs/protocol.md), such as a forged or replayed message that the receiver applies, a way to learn the key from the traffic, or a way to read the pad's input or the feedback from it.
- **The receiver**, `padwire-receiver.exe`: a datagram that crashes or hangs it, or that changes the virtual pad without a valid session.
- **The sender** on the screen, with its native service and boot hook: a datagram that crashes it or makes it read or write outside its own files.

ViGEmBus, webOS and Developer Mode are outside the scope. Report a flaw in ViGEmBus or webOS to its own project.

## Accepted limits

These are known and recorded, so a report of one of them alone is not a vulnerability:

- **Any Developer Mode app on the screen can read the key and replace the sender.** The installers write the key file with mode 0640 into a folder of mode 0770, but every Developer Mode app runs in the group that owns them, and webOS sets everything under `/media/developer` to mode 0777 at every boot, the key file, the receiver address, the sender's binary and its boot hook among it. No location on the screen is private from another Developer Mode app. Apps outside Developer Mode, such as Netflix and YouTube, run without `/media/developer` mounted, so they reach none of it. Install only trusted apps in Developer Mode, and make a new key for both ends after an untrusted one has run.
- **Any Developer Mode app on the screen can cancel the boot activity.** The bus lets only the Developer Mode shell's `luna-send-pub`, padwire's own app and system services call the boot hook's `register`, `unregister` and `start`, and refuses store apps such as Netflix and YouTube. Another Developer Mode app can still reach them through `luna-send-pub` or by rewriting the 0777 boot hook. The sender then stays off from the next boot until `scripts/install-tv.sh boot` runs again.
- **A captured hello opens a session again after a receiver restart.** The receiver forgets the nonces of earlier sessions when it restarts, and remembers only the last 32. The replayed session never gets a state, since sealing one takes the key, but a steady stream of old hellos can delay a real handshake. See [docs/protocol.md](docs/protocol.md#handshake) and the restart cases in [docs/testing.md](docs/testing.md#adversarial).
- **A sniffer on the LAN still sees the timing, sizes and addresses of the traffic.** States, switches and feedback are encrypted, so buttons, sticks, motion, touches, rumble, the lightbar and the requested pad of a switch are hidden. The time, size, addresses and ports of every datagram are visible, and so are the handshake, the session id, the sequences, the state flags and the type byte that marks a switch. The sender sends a state on each change of input, and every 4 ms while the pad is off rest against every 20 ms at rest. A sniffer can tell from that timing when the pad is in use and roughly when each press or release happened, though not which button or direction it was. On an on-screen keyboard that gives the rhythm and length of what is typed, but not the text. Sending states at a fixed rate whatever the input would hide the timing. padwire declines that, since it costs the 1 ms frame path that keeps latency low and sends constant traffic while the pad rests. The feedback's rate shows when rumble plays. See [docs/protocol.md](docs/protocol.md#fields-in-the-clear).
- **An attacker on the LAN can drop or delay packets.** padwire cannot keep input flowing against one, and the pad goes neutral when states stop.

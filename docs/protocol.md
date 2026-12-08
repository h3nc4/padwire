# Wire protocol, version 2

Every message is one UDP datagram that ends in a 16-byte tag, and state, switch and feedback are encrypted. Integers are little-endian, and offsets are in bytes. The receiver listens on UDP **47400**, and the sender sends from an ephemeral port. The receiver sends a hello-ack to the address and port its hello came from, and sends feedback to the address and port of the last state it applied.

## Header

Each of the five messages starts with these 8 bytes.

| offset | size | field | value |
| --- | --- | --- | --- |
| 0 | 2 | magic | `0x5750`, the bytes `P` `W` |
| 2 | 1 | version | `2` |
| 3 | 1 | type | `0x01` hello, `0x02` hello-ack, `0x11` state, `0x12` switch, `0x21` feedback |
| 4 | 2 | session | `0` in a hello, the receiver's session id afterwards |
| 6 | 2 | flags | per type |

Both ends drop a datagram whose magic, version, type, length or tag is wrong, without replying, and so a version 1 datagram. Each end also drops the types it only sends, after the header and length and before any tag check. The receiver drops a hello-ack or feedback, and the sender drops anything but those two. Neither changes any state, and the receiver counts them under `direction` in its drop report. Reserved bytes and unused flag bits are sent as 0 and ignored on receipt.

## Keys, tags and encryption

Both ends hold a 32-byte pre-shared key (PSK), stored as 64 hex characters.

- **Handshake tags** are keyed BLAKE2b with the PSK and an output length of 16 bytes, over the message bytes from offset 0 up to the tag.
- **Session key** is keyed BLAKE2b with the PSK and an output length of 32 bytes, over the ASCII bytes `padwire2`, then the client nonce, then the host nonce.
- **Direction keys** are keyed BLAKE2b with the session key and an output length of 32 bytes, over the ASCII bytes `padwire2 uplink` for the uplink, from the sender to the receiver, and `padwire2 downlink` for the downlink, from the receiver to the sender.
- **State, switch and feedback** are sealed with ChaCha20-Poly1305 as RFC 8439 defines it, under the key of their direction: the uplink key for a state or a switch and the downlink key for a feedback. The first 12 bytes, the header and the sequence, travel in the clear as the associated data. The bytes from offset 12 up to the last 16 are the ciphertext, and the last 16 are the Poly1305 tag.
- **Nonce** of a state, switch or feedback is 12 bytes. Its sequence comes first as 4 little-endian bytes, followed by its type byte and 7 zero bytes.

The output length is BLAKE2b's own parameter, so a 16-byte tag is not the first 16 bytes of a longer hash, and a direction key differs from the session key it comes from. `Blake2bMac<U16>` and `Blake2bMac<U32>` from the RustCrypto `blake2` crate compute the tags and keys, and `ChaCha20Poly1305` from the RustCrypto `chacha20poly1305` crate seals and opens. Tags are compared in constant time, and the receiver decrypts nothing whose tag fails. The tag gives integrity, the encryption gives confidentiality, and with the sequence rules below, the sequence gives replay protection.

### Nonces never repeat

A nonce must never repeat under one key, since two messages sealed with the same key and nonce give away the XOR of their plaintexts and let an attacker forge tags. Each session has its own session key, and each direction its own key within it, so a nonce has to be unique only among the messages one end sends in one session. Within those, the type byte keeps each message type apart, and each type's sequence starts at 1 and counts up. A sequence never wraps within a session:

- The sender starts a new handshake after the state with sequence `2^32 - 1`. At the cap of 1000 states a second, that takes 49 days in one session.
- The sender also starts one after the switch with sequence `2^32 - 1`, which at one switch every 2 s takes 272 years.
- The receiver stops sending feedback after the one with sequence `2^32 - 1`, and the sender's 3 s silence rule then starts a new handshake.

The receiver's second copy of each feedback repeats its bytes, nonce and plaintext alike, which tells a sniffer nothing the first copy did not.

### Why ChaCha20-Poly1305

- **Fast and constant time in software.** The sender runs on the screen's 32-bit ARM, built for `armv7-unknown-linux-musleabi`, which has no AES instructions. AES in software there is slow, or leaks its key through the timing of table lookups. ChaCha20 is built from 32-bit additions, rotations and XOR alone, which take the same time whatever the key.
- **A 12-byte nonce is enough.** XChaCha20-Poly1305's 24-byte nonce makes random nonces safe. padwire's nonces are counters under a key that lives for one session and one direction, so they never need to be random, and the extended nonce would add an HChaCha20 call to every message for nothing.
- **Same length on the wire.** The Poly1305 tag takes the 16 bytes of the BLAKE2b tag it replaces, so no message changed size.
- **A maintained, reviewed crate.** RustCrypto, the project behind the `blake2` crate, maintains `chacha20poly1305`, and `padwire-proto` keeps `#![forbid(unsafe_code)]` with it. An NCC Group review in 2020 covered an earlier version of the crate, and the crate's README says the review found nothing of note. `Cargo.lock` pins 0.11.0 with its checksum, and Renovate proposes each update.

### Fields in the clear

The hello and the hello-ack are signed with their BLAKE2b tag under the PSK and are not encrypted. They contain the two nonces and the pad types, and the hello also contains the sender's capabilities. The nonces are public by design, since the session key needs them unique and unpredictable but not secret. A sniffer can read which virtual pad the session uses and what the screen's pad supports, and none of it reveals any input. Before the session key exists, the PSK is the only key there is, and encrypting the handshake under it would hide nothing but those few bytes.

The header and sequence of a state, switch or feedback are in the clear too, since the receiver needs the session id to pick the key and the sequence to build the nonce. The state flags are part of the header, and say which optional fields the pad reports, as the hello's capabilities do.

## Handshake

The sender sends a hello every second until a hello-ack for it arrives. Each handshake has a new client nonce, and its retries repeat it. The sender starts a new handshake when the pad's capabilities change, after its last state sequence as [Nonces never repeat](#nonces-never-repeat) says, and when it has heard no hello-ack or feedback for 3 s, which reconnects it after a receiver restart. A hello-ack for the live session's client nonce with another session id or host nonce moves the sender to that session, since the receiver that answered a retry may have restarted. Once a feedback of the live session has arrived, the sender drops such a hello-ack, because only a replayed hello makes a restarted receiver answer that client nonce again.

A valid hello with a new client nonce gets a hello-ack at once, for a new session. Its id is random, and differs from 0, from the last id the receiver gave out and from the ids of the current and waiting sessions. The new session replaces the current one at once when there is none, or when the current one has not applied a state and its hello came 1 s or more ago. Otherwise it waits in one of 4 slots, and replaces the current one when its first authenticated state arrives, while the current one keeps working. A new hello takes an empty slot, or else the slot whose hello came first among those 1 s old or older. When every slot is younger, the receiver drops the hello unanswered and does not remember its nonce, so the sender's retry a second later counts as new.

A hello with the client nonce of the current or a waiting session gets the same hello-ack again, at most every 500 ms, and does not change that session's age. A hello with the client nonce of one of the last 32 sessions is a replay, and the receiver drops it.

The receiver forgets those nonces when it restarts, and keeps only 32, so a captured hello can open a session again. That session never gets a state, because sealing one takes its session key, which only the PSK gives. It waits in a slot until a later hello takes it, and the live sender keeps the pad meanwhile. A real hello's first state follows it by one round trip, far less than 1 s, so old hellos sent after it, however many arrive, take the free slots or are dropped, and cost no input. Old hellos sent just before a real one can fill all 4 slots and delay it by one retry. Holding the handshake off for longer takes 4 old hellos every second, for as long as it lasts, each one the receiver has not seen in its last 32 sessions. padwire accepts that flood, since an attacker who can send it on the LAN can usually also drop the sender's packets.

**hello, `0x01`, sender to receiver, 44 bytes.**

| offset | size | field |
| --- | --- | --- |
| 8 | 16 | client nonce, random |
| 24 | 1 | requested pad: 0 receiver's choice, 1 Xbox 360, 2 DS4 |
| 25 | 3 | reserved |
| 28 | 16 | BLAKE2b tag under the PSK |

The hello flags are the sender's capabilities:

| flag bit | capability |
| --- | --- |
| 0 | motion |
| 1 | touchpad |
| 2 | rumble |
| 3 | lightbar |

**hello-ack, `0x02`, receiver to sender, 60 bytes.** The session field holds the new session id.

| offset | size | field |
| --- | --- | --- |
| 8 | 16 | host nonce, random |
| 24 | 16 | client nonce, echoed |
| 40 | 1 | pad in use: 1 Xbox 360, 2 DS4 |
| 41 | 3 | reserved |
| 44 | 16 | BLAKE2b tag under the PSK |

## State, `0x11`, sender to receiver, 68 bytes

Bytes 12 to 51 are encrypted under the uplink key, and the Poly1305 tag follows them.

| offset | size | field |
| --- | --- | --- |
| 8 | 4 | sequence, starts at 1 per session |
| 12 | 4 | sender time in microseconds, wrapping |
| 16 | 4 | buttons, see below |
| 20 | 4 | left x, left y, right x, right y: u8 each, 128 is centre, y grows downward |
| 24 | 2 | L2, R2: u8 each |
| 26 | 1 | hat: 0 up, then clockwise to 7 up-left, 8 centred |
| 27 | 1 | battery: low 4 bits level 0 to 10, bit 4 charging |
| 28 | 6 | gyro x, y, z: i16 each, DS4 raw units |
| 34 | 6 | accel x, y, z: i16 each, DS4 raw units |
| 40 | 8 | two touches of 4 bytes, each a u8 id with bit 7 set while down followed by the 24-bit little-endian value `x \| y << 12` |
| 48 | 4 | last feedback sequence received |
| 52 | 16 | Poly1305 tag |

The state flags say which fields are valid:

| flag bit | set when |
| --- | --- |
| 0 | motion is valid |
| 1 | touch is valid |
| 2 | the battery byte is valid |

Gyro and accel are in the units of an ideally calibrated DS4, 16 per degree per second and 8192 per g.

Button bits, from bit 0: cross, circle, square, triangle, L1, R1, L3, R3, share, options, PS, touchpad click. Bits 12 to 31 are reserved and sent as 0.

## Switch, `0x12`, sender to receiver, 32 bytes

With a switch, the sender has the receiver replace the session's virtual pad with the other type, without a new handshake. Bytes 12 to 15 are encrypted under the uplink key, and the Poly1305 tag follows them.

| offset | size | field |
| --- | --- | --- |
| 8 | 4 | sequence, starts at 1 per session and counts apart from the states |
| 12 | 1 | requested pad: 1 Xbox 360, 2 DS4 |
| 13 | 3 | reserved |
| 16 | 16 | Poly1305 tag |

The sender sends a switch once PS and Share have both been held for 2 s, and asks for the pad type not in use. Both buttons must be released before the chord can send another. The sender clears the PS bit of each state in which Share is down. The chord then never presses the virtual pad's PS or Guide button, which opens Steam or the Xbox Game Bar. Share still reaches the game.

The receiver applies a switch only for the current session, and only when its sequence is newer than that of the last switch it applied in the session, by the rule for states below. A switch for a waiting session does not end its wait. A switch whose pad is neither 1 nor 2 is dropped and counted as malformed. A switch to the type already plugged leaves the pad as it is. Otherwise the receiver unplugs the virtual pad, plugs the requested type at once and stops the rumble. Each applied switch gets a feedback at once, whose pad field contains the pad now in use.

The sender repeats the switch, sequence and all, every 100 ms until a feedback contains the requested pad, and gives up after 3 s. A switch that arrives after the receiver applied it is dropped as stale, and the next keepalive contains the pad. The sender's later hellos request the pad that the last switch gave, so a new handshake after silence keeps it.

## Feedback, `0x21`, receiver to sender, 44 bytes

Bytes 12 to 27 are encrypted under the downlink key, and the Poly1305 tag follows them.

| offset | size | field |
| --- | --- | --- |
| 8 | 4 | sequence, starts at 1 per session |
| 12 | 4 | sender time from the newest state applied, echoed |
| 16 | 4 | hold time: microseconds between receiving that state and sending this feedback |
| 20 | 2 | large motor, small motor: u8 each |
| 22 | 3 | lightbar red, green, blue |
| 25 | 1 | time to live, in units of 10 ms |
| 26 | 1 | pad in use: 1 Xbox 360, 2 DS4 |
| 27 | 1 | reserved |
| 28 | 16 | Poly1305 tag |

## Sequence and timing rules

- **States.** The receiver applies a state only when its sequence is newer than the last one applied, and drops the others. A sequence `a` is newer than `b` when `(a - b) mod 2^32` lies between 1 and `2^31 - 1`. Each state contains the whole pad, and the next state replaces a lost one. A press and release inside the 1 ms frame gap go out as one state, and a lost state loses a tap shorter than the send interval.
- **Send rate.** The sender sends a state on every evdev `SYN_REPORT`, and at least every 4 ms (250 Hz) while a button, the hat, a trigger or a stick is off rest, or every 20 ms (50 Hz) when all are at rest. A stick within 8 of centre counts as at rest. A frame less than 1 ms after the last state waits for that 1 ms, and the frames that wait go out together as one state, which caps the rate at 1000 Hz.
- **Silence.** After 500 ms without applying a state, the receiver submits a neutral pad, and after 30 s it unplugs the virtual pad. The next state plugs it in again.
- **Feedback.** The receiver sends feedback when rumble or the lightbar changes, then repeats it every 50 ms while a motor is on. It sends a keepalive every second while both motors are off. The keepalive keeps the sender's 3 s silence rule from starting a new handshake. The time to live is always 15 (150 ms), and the sender stops the motors when it runs out. The first feedback of a session follows the hello-ack at once, or the state that ends the session's wait. The lightbar field holds the DS4's dim blue, `0 0 64`, until a game sets a colour, and always for an Xbox 360 pad.
- **Duplicate feedback.** The receiver sends each feedback a second time, byte for byte, 2 ms after the first, because the screen's wired link holds some datagrams until a later one arrives. The sender applies a feedback only when its sequence is newer than the last one applied, so it drops whichever copy arrives second.
- **Pad in use.** The pad field of a feedback contains the pad in use, the one in the hello-ack until a switch changes it. The sender takes the pad from each feedback it applies.
- **Round trip.** The sender's round-trip sample is its time now minus the echoed sender time, minus the hold time. Until a state arrives in a session, the echo and the hold time are both 0, and the sender takes no sample from a feedback that echoes a time older than its first state of the session.

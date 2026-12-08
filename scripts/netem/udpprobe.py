"""UDP probe for the netem rig's self-test. Both ends send 68-byte datagrams to each other at 250 Hz
and log each arrival, and the shared CLOCK_MONOTONIC makes every delay one way."""

import json
import math
import os
import selectors
import signal
import socket
import struct
import sys
import time

PORT = 47400
RATE = 250
LINGER = 0.6
DATAGRAM = struct.Struct("<IQ56x")


def run(role, out, seconds):
    me, peer = "NETEM_SENDER_ADDR", "NETEM_RECEIVER_ADDR"
    if role == "rx":
        me, peer = peer, me
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.bind((os.environ[me], PORT))
    sock.setblocking(False)
    peer_addr = (os.environ[peer], PORT)
    arrivals = []
    sent = 0

    def save(*_):
        with open(os.path.join(out, role + ".json"), "w", encoding="ascii") as f:
            json.dump({"sent": sent, "arrivals": arrivals}, f)
        sys.exit(0)

    signal.signal(signal.SIGTERM, save)
    # Start together, so neither stream begins while the other end has no socket.
    open(os.path.join(out, role + ".ready"), "w", encoding="ascii").close()
    other = os.path.join(out, ("rx" if role == "tx" else "tx") + ".ready")
    deadline = time.monotonic() + 10
    while not os.path.exists(other):
        if time.monotonic() > deadline:
            sys.exit("udpprobe: peer never became ready")
        time.sleep(0.005)

    sel = selectors.DefaultSelector()
    sel.register(sock, selectors.EVENT_READ)
    period = 1_000_000_000 // RATE
    start = time.monotonic_ns()
    stop_sending = start + int(seconds * 1e9)
    stop = stop_sending + int(LINGER * 1e9)
    next_send = start
    while True:
        now = time.monotonic_ns()
        if now >= stop:
            break
        if now >= next_send and now < stop_sending:
            sent += 1
            sock.sendto(DATAGRAM.pack(sent, now), peer_addr)
            next_send += period
            continue
        wake = next_send if now < stop_sending else stop
        for _ in sel.select(max(0, wake - now) / 1e9):
            while True:
                try:
                    data = sock.recv(2048)
                except BlockingIOError:
                    break
                seq, sent_at = DATAGRAM.unpack(data)
                arrivals.append((seq, sent_at, time.monotonic_ns()))
    save()


def model(delay, jitter, reorder):
    """Mean and deviation of netem's uniform delay, clipped at zero, mixed with reordered zeros."""
    lo, hi = delay - jitter, delay + jitter
    if jitter == 0:
        m1, m2 = delay, delay * delay
    elif lo >= 0:
        m1, m2 = delay, delay * delay + jitter * jitter / 3
    else:
        m1, m2 = hi * hi / (2 * (hi - lo)), hi ** 3 / (3 * (hi - lo))
    keep = 1 - reorder / 100
    m1, m2 = keep * m1, keep * m2
    return m1, math.sqrt(max(0.0, m2 - m1 * m1))


def pct(values, q):
    values = sorted(values)
    return values[min(len(values) - 1, int(q * len(values)))]


def direction(label, sent, arrivals, p):
    fails = []
    delay, jitter, loss, reorder = p["delay"], p["jitter"], p["loss"], p["reorder"]
    n = len(arrivals)
    if n == 0:
        return [f"{label}: nothing arrived"], {}
    by_send = sorted(arrivals, key=lambda a: a[1])
    delays = [(a[2] - a[1]) / 1e6 for a in by_send]
    top = delay + jitter

    # A stall holds packets far beyond the preset's own spread, so those are counted apart.
    normal = [d for d in delays if d <= top + 2] if p["stall_len"] else delays
    mean = sum(normal) / len(normal)
    sd = math.sqrt(sum((d - mean) ** 2 for d in normal) / len(normal))
    want_mean, want_sd = model(delay, jitter, reorder)

    lost = 100 * (sent - n) / sent
    highest, late = 0, 0
    for seq, _, _ in sorted(arrivals, key=lambda a: a[2]):
        if seq < highest:
            late += 1
        highest = max(highest, seq)
    reordered = 100 * late / n

    row = {
        "sent": sent, "recv": n, "loss": lost, "mean": mean, "sd": sd,
        "p1": pct(normal, 0.01), "p99": pct(normal, 0.99), "reorder": reordered,
    }

    if abs(mean - want_mean) > 0.25 + 0.1 * want_mean:
        fails.append(f"mean delay {mean:.3f} ms, want {want_mean:.3f}")
    if want_sd >= 0.5:
        if abs(sd - want_sd) > 0.25 * want_sd:
            fails.append(f"delay deviation {sd:.3f} ms, want {want_sd:.3f}")
    elif sd > want_sd + 0.25:
        fails.append(f"delay deviation {sd:.3f} ms, want under {want_sd + 0.25:.3f}")
    if row["p99"] > top + 1:
        fails.append(f"p99 delay {row['p99']:.3f} ms, want under {top + 1:.3f}")
    if row["p1"] < max(0.0, delay - jitter) * 0.95 - 0.05:
        fails.append(f"p1 delay {row['p1']:.3f} ms, want over {max(0.0, delay - jitter):.3f}")

    if p["blackhole_len"]:
        times = sorted(a[2] for a in arrivals)
        gaps = [(b - a) / 1e9 for a, b in zip(times, times[1:])]
        long_gaps = [g for g in gaps if g > 0.5]
        row["gap"] = max(gaps)
        want_lost = p["blackhole_len"] * RATE
        row["lost"] = sent - n
        if len(long_gaps) != 1:
            fails.append(f"{len(long_gaps)} gaps over 0.5 s, want 1")
        if not p["blackhole_len"] - 0.1 <= row["gap"] <= p["blackhole_len"] + 0.25:
            fails.append(f"blackhole {row['gap']:.3f} s, want {p['blackhole_len']}")
        if abs((sent - n) - want_lost) > 0.1 * want_lost:
            fails.append(f"{sent - n} lost, want about {want_lost:.0f}")
    else:
        se = math.sqrt(loss / 100 * (1 - loss / 100) / sent) * 100
        if abs(lost - loss) > 4 * se + 0.2:
            fails.append(f"loss {lost:.2f}%, want {loss}%")

    if reorder:
        se = math.sqrt(reorder / 100 * (1 - reorder / 100) / n) * 100
        if reordered < reorder - 4 * se:
            fails.append(f"reorder {reordered:.2f}%, want at least {reorder}%")
    elif reordered > 1:
        # wifi's 4 ms spread equals the 4 ms send interval. A late send then lets a few packets swap.
        fails.append(f"reorder {reordered:.2f}%, want under 1%")

    if p["stall_len"]:
        stalls = []
        for d, a in zip(delays, by_send):
            if d > 100:
                if stalls and (a[1] - stalls[-1][0]) / 1e9 < 0.5 * p["stall_every"]:
                    stalls[-1][1] = max(stalls[-1][1], d)
                else:
                    stalls.append([a[1], d])
        starts = [s[0] / 1e9 for s in stalls]
        periods = [b - a for a, b in zip(starts, starts[1:])]
        row["stalls"] = len(stalls)
        row["period"] = sum(periods) / len(periods) if periods else 0
        row["stall"] = max((s[1] for s in stalls), default=0)
        want = p["seconds"] / p["stall_every"]
        want_ms = p["stall_len"] * 1000
        if abs(len(stalls) - want) > 1:
            fails.append(f"{len(stalls)} stalls, want about {want:.0f}")
        if abs(row["period"] - p["stall_every"]) > 0.1:
            fails.append(f"stall period {row['period']:.3f} s, want {p['stall_every']}")
        if not 0.8 * want_ms <= row["stall"] <= 1.3 * want_ms + delay:
            fails.append(f"longest stall {row['stall']:.1f} ms, want about {want_ms:.0f}")

    return [f"{label}: {f}" for f in fails], row


def report(out, preset, seconds, *numbers):
    keys = ("delay", "jitter", "loss", "reorder", "stall_every", "stall_len", "blackhole_len")
    p = dict(zip(keys, map(float, numbers)), seconds=float(seconds))
    logs = {}
    for role in ("tx", "rx"):
        with open(os.path.join(out, role + ".json"), encoding="ascii") as f:
            logs[role] = json.load(f)
    fails = []
    for label, src, dst in (("tx->rx", "tx", "rx"), ("rx->tx", "rx", "tx")):
        f, row = direction(label, logs[src]["sent"], logs[dst]["arrivals"], p)
        fails += f
        extra = ""
        if "stalls" in row:
            extra = f" stalls {row['stalls']} every {row['period']:.3f} s, longest {row['stall']:.1f} ms"
        if "gap" in row:
            extra = f" blackhole {row['gap']:.3f} s, {row['lost']} lost"
        if row:
            print(
                f"{preset} {label}: sent {row['sent']} recv {row['recv']} loss {row['loss']:.2f}%"
                f" delay mean {row['mean']:.3f} sd {row['sd']:.3f} p1 {row['p1']:.3f}"
                f" p99 {row['p99']:.3f} ms reorder {row['reorder']:.2f}%{extra}"
            )
    for f in fails:
        print(f"{preset} fail {f}")
    return 1 if fails else 0


def main():
    args = sys.argv[1:]
    if len(args) == 4 and args[0] == "run" and args[1] in ("tx", "rx"):
        run(args[1], args[2], float(args[3]))
        return 0
    if len(args) == 11 and args[0] == "report":
        return report(*args[1:])
    sys.exit("usage: udpprobe.py run tx|rx <dir> <seconds>\n"
             "       udpprobe.py report <dir> <preset> <seconds> <delay> <jitter> <loss>"
             " <reorder> <stall-every> <stall-len> <blackhole-len>")


if __name__ == "__main__":
    sys.exit(main())

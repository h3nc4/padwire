"""Blocks and releases the plug qdisc 10: under netem 1:1 on several devices, each in its own network namespace.
A release dequeues its burst inside the request, so one forked process per device sends at a shared deadline."""

import os
import socket
import struct
import sys
import time

RTM_NEWQDISC = 36
NLM_F_REQUEST = 1
NLM_F_ACK = 4
NLMSG_ERROR = 2
TCA_KIND = 1
TCA_OPTIONS = 2
ACTIONS = {"block": 0, "release_indefinite": 2}
HANDLE = 0x10 << 16
PARENT = 1 << 16 | 1
LEAD_NS = 2_000_000


def attr(kind, data):
    size = 4 + len(data)
    return struct.pack("=HH", size, kind) + data + b"\0" * (-size % 4)


def request(ifindex, action):
    body = struct.pack("=BxxxiIII", socket.AF_UNSPEC, ifindex, HANDLE, PARENT, 0)
    body += attr(TCA_KIND, b"plug\0") + attr(TCA_OPTIONS, struct.pack("=iI", action, 0))
    return struct.pack("=IHHII", 16 + len(body), RTM_NEWQDISC, NLM_F_REQUEST | NLM_F_ACK, 0, 0) + body


def worker(target, sock, ifindex, cmd, res):
    msgs = {a: request(ifindex, a) for a in ACTIONS.values()}
    with os.fdopen(cmd, "r") as commands, os.fdopen(res, "w") as results:
        for line in commands:
            action, deadline = map(int, line.split())
            while time.monotonic_ns() < deadline:
                pass
            sock.send(msgs[action])
            reply = sock.recv(65536)
            kind, = struct.unpack_from("=H", reply, 4)
            err, = struct.unpack_from("=i", reply, 16)
            ok = kind == NLMSG_ERROR and err == 0
            why = os.strerror(-err) if kind == NLMSG_ERROR else "no ack"
            results.write("ok\n" if ok else f"plug.py: {target}: {why}\n")
            results.flush()
    os._exit(0)


def spawn(targets):
    own = os.open("/proc/self/ns/net", os.O_RDONLY)
    links = []
    for target in targets:
        ns, dev = target.split(":", 1)
        fd = os.open(f"/run/netns/{ns}", os.O_RDONLY)
        os.setns(fd, os.CLONE_NEWNET)
        os.close(fd)
        links.append((target, socket.socket(socket.AF_NETLINK, socket.SOCK_RAW, socket.NETLINK_ROUTE),
                      socket.if_nametoindex(dev)))
    os.setns(own, os.CLONE_NEWNET)
    workers = []
    for target, sock, ifindex in links:
        cmd_r, cmd_w = os.pipe()
        res_r, res_w = os.pipe()
        if os.fork() == 0:
            os.close(cmd_w)
            os.close(res_r)
            worker(target, sock, ifindex, cmd_r, res_w)
        os.close(cmd_r)
        os.close(res_w)
        sock.close()
        workers.append((os.fdopen(cmd_w, "w"), os.fdopen(res_r, "r")))
    return workers


def change(workers, action, deadline):
    for commands, _ in workers:
        commands.write(f"{ACTIONS[action]} {deadline}\n")
        commands.flush()
    failed = [line for _, results in workers if (line := results.readline()) != "ok\n"]
    if failed:
        sys.exit("".join(failed).rstrip() or "plug.py: a worker exited")


def sleep_until(deadline):
    left = deadline - LEAD_NS - time.monotonic_ns()
    if left > 0:
        time.sleep(left / 1e9)


def stall(workers, every, length):
    start = time.monotonic_ns()
    period, held = int(every * 1e9), int(length * 1e9)
    k = 1
    while True:
        at = start + k * period - held
        sleep_until(at)
        change(workers, "block", at)
        print("netem: stall start", file=sys.stderr, flush=True)
        sleep_until(at + held)
        change(workers, "release_indefinite", at + held)
        print("netem: stall end", file=sys.stderr, flush=True)
        k += 1


def main():
    args = sys.argv[1:]
    if len(args) >= 4 and args[0] == "stall":
        every, length, targets = float(args[1]), float(args[2]), args[3:]
    elif len(args) >= 2 and args[0] in ACTIONS:
        targets = args[1:]
    else:
        targets = []
    if not targets or any(":" not in t for t in targets):
        sys.exit("usage: plug.py block|release_indefinite <netns>:<dev>...\n"
                 "       plug.py stall <every-s> <length-s> <netns>:<dev>...")
    workers = spawn(targets)
    if args[0] == "stall":
        stall(workers, every, length)
    change(workers, args[0], time.monotonic_ns() + LEAD_NS)
    return 0


if __name__ == "__main__":
    sys.exit(main())

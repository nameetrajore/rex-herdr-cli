#!/usr/bin/env python3
"""Measure `rex-herdr-cli attach` against a Rex server: keystroke echo latency
and throughput for heavy output (issue 013).

    tools/attach-bench.py [server]     # server as for -S; none = local

Creates a throwaway Rex session rh-bench-<n> running bash on that server,
runs attach on a pseudo-terminal (no Herdr), and kills the session at the
end. Prints the network round trip (TCP connect to the server), echo
latency (a key written to attach until attach prints its echo), and the
time, rate and attach's CPU time for `head -c 50000000 /dev/urandom |
base64` (68 MB of output), next to the same command with its output thrown
away on the server. BIN=<path> picks the rex-herdr-cli binary (default
target/debug).
"""
import fcntl
import json
import os
import pty
import struct
import random
import select
import socket
import statistics
import subprocess
import sys
import termios
import time

server = sys.argv[1] if len(sys.argv) > 1 else ""
repo = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
binary = os.environ.get("BIN", os.path.join(repo, "target/debug/rex-herdr-cli"))
sflag = ["-S", server] if server else []
label = f"rh-bench-{random.randint(1000, 9999)}"


def rex(*args):
    return subprocess.run(["rex", *sflag, *args], check=True, capture_output=True, text=True).stdout


def rtt_ms():
    if not server:
        return None
    host, _, port = server.partition(":")
    samples = []
    for _ in range(5):
        t = time.perf_counter()
        socket.create_connection((host, int(port or 443)), timeout=5).close()
        samples.append((time.perf_counter() - t) * 1000)
    return statistics.median(samples)


sid = json.loads(rex("new", label, "--window", "one", "--shell", "none", "--json", "--",
                     "bash", "--norc", "--noprofile", "-i"))["session_id"]
bid = json.loads(rex("api", "call", "session.list_blocks", json.dumps({"session_id": sid})))["blocks"][0]["block_id"]
env = {k: v for k, v in os.environ.items() if not k.startswith("HERDR_")}
pid, fd = pty.fork()
if pid == 0:
    os.execve(binary, [binary, *sflag, "attach", sid, bid], env)
# A pane-sized terminal (a new pty is 0x0).
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 48, 160, 0, 0))

buf = bytearray()


def read_until(marker, timeout):
    """Read attach's output until `marker` appears; returns bytes read."""
    end = time.monotonic() + timeout
    n = 0
    while marker not in buf:
        left = end - time.monotonic()
        if left <= 0:
            raise TimeoutError(f"{marker!r} not in {bytes(buf[-300:])!r}")
        r, _, _ = select.select([fd], [], [], left)
        if r:
            chunk = os.read(fd, 1 << 16)
            n += len(chunk)
            buf.extend(chunk)
            # Keep only a tail to search: markers are short.
            if len(buf) > 1 << 16:
                del buf[: len(buf) - 4096]
    return n


def cpu_s(pid):
    """CPU time a process used so far, user and system."""
    with open(f"/proc/{pid}/stat") as f:
        fields = f.read().rsplit(")", 1)[1].split()
    return (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")


def run(cmd, marker, timeout=600):
    buf.clear()
    t = time.perf_counter()
    os.write(fd, cmd.encode() + b"\r")
    n = read_until(marker.encode(), timeout)
    return time.perf_counter() - t, n


try:
    time.sleep(2)  # attach's colour query times out (no terminal answers it)
    run("PS1='$ '; echo READY-$((1+1))", "READY-2", 30)
    lat = []
    for i in range(30):
        buf.clear()
        ch = b"abcdefghijklmnopqrstuvwxyz"[i % 26 : i % 26 + 1]
        t = time.perf_counter()
        os.write(fd, ch)
        read_until(ch, 10)
        lat.append((time.perf_counter() - t) * 1000)
        time.sleep(0.05)
    os.write(fd, b"\x15")  # ^U: clear the line
    time.sleep(0.5)
    gen = "head -c 50000000 /dev/urandom | base64"
    quiet, _ = run(f"{gen} > /dev/null; echo QUIET-$((2+2))", "QUIET-4")
    cpu0 = cpu_s(pid)
    heavy, nbytes = run(f"{gen}; echo HEAVY-$((3+3))", "HEAVY-6")
    cpu = cpu_s(pid) - cpu0
    rtt = rtt_ms()
    print(json.dumps({
        "server": server or "local",
        "rtt_ms": None if rtt is None else round(rtt, 1),
        "echo_ms_median": round(statistics.median(lat), 1),
        "echo_ms_p90": round(sorted(lat)[int(len(lat) * 0.9)], 1),
        "heavy_s": round(heavy, 2),
        "heavy_mb_per_s": round(nbytes / heavy / 1e6, 1),
        "output_mb": round(nbytes / 1e6, 1),
        "attach_cpu_s": round(cpu, 2),
        "producer_only_s": round(quiet, 2),
    }))
finally:
    os.kill(pid, 15)
    os.waitpid(pid, 0)
    subprocess.run(["rex", *sflag, "session", "kill", sid], capture_output=True)

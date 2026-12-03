#!/usr/bin/env python3
"""Ask the terminal this runs in what it supports, and print the answers.

Used for issue 003 (Herdr passthrough) and later to compare a plain pane with
a `rex-herdr-cli attach` pane. Every query has a timeout; "no reply" means the
terminal ignored it.
"""
import os, select, sys, termios, tty

ESC = "\x1b"
QUERIES = [
    ("DA1 (device attributes)",        ESC + "[c"),
    ("XTVERSION (terminal name)",      ESC + "[>0q"),
    ("Kitty keyboard flags",           ESC + "[?u"),
    ("Background colour (OSC 11)",     ESC + "]11;?\x07"),
    ("Truecolor (DECRQSS after 38;2)", ESC + "[38;2;1;2;3m" + ESC + "P$qm" + ESC + "\\" + ESC + "[0m"),
]
MODES = {  # DECRQM: 1 set, 2 reset, 0 unknown to the terminal
    1004: "focus events", 2004: "bracketed paste", 1000: "mouse clicks",
    1002: "mouse drag", 1003: "mouse any-motion", 1006: "SGR mouse",
    1049: "alt screen", 2026: "synchronized output", 2048: "in-band resize",
}

def ask(fd, q, wait=0.4):
    os.write(fd, q.encode())
    out, deadline = b"", wait
    while True:
        r, _, _ = select.select([fd], [], [], deadline)
        if not r:
            return out
        out += os.read(fd, 4096)
        deadline = 0.05  # gather the rest of a multi-part reply

def show(b):
    return b.decode(errors="replace").replace(ESC, "ESC").replace("\x07", "BEL") or "no reply"

def main():
    fd = sys.stdin.fileno()
    old = termios.tcgetattr(fd)
    tty.setraw(fd)
    try:
        res = [(name, show(ask(fd, q))) for name, q in QUERIES]
        modes = []
        for n, name in MODES.items():
            r = show(ask(fd, f"{ESC}[?{n}$p", 0.25))
            state = {"1": "supported (on)", "2": "supported (off)", "3": "permanently on",
                     "4": "permanently off", "0": "NOT RECOGNISED"}
            code = r.split(";")[-1][:1] if "$y" in r else None
            modes.append((n, name, state.get(code, r)))
        # Kitty keyboard: push flags 1, read back, pop.
        kitty = show(ask(fd, ESC + "[>1u" + ESC + "[?u")); ask(fd, ESC + "[<u", 0.05)
    finally:
        termios.tcsetattr(fd, termios.TCSADRAIN, old)
    print("TERM=%s TERM_PROGRAM=%s" % (os.environ.get("TERM"), os.environ.get("TERM_PROGRAM")))
    for name, r in res:
        print(f"{name:32} {r}")
    print(f"{'Kitty keyboard after push 1':32} {kitty}")
    for n, name, s in modes:
        print(f"mode ?{n:<5} {name:22} {s}")
    print("PROBE-DONE")

if __name__ == "__main__":
    main()

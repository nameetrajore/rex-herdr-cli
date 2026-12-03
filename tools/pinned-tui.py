#!/usr/bin/env python3
"""A small program drawn like pi: history at the top, a box of full-width
lines and a status line pinned to the bottom rows, every row placed
absolutely (CUP). Only rows that changed are redrawn, also after a resize,
so damage in a pane isn't repaired by the program. Each key typed adds a
history line; Ctrl-C quits. Used by tools/own-check.sh."""
import os
import shutil
import signal
import sys
import tty


class Resized(Exception):
    pass


def on_winch(*_):
    raise Resized


history = [f"history {i}" for i in range(80)]
shown = {}  # row -> text on the screen


def draw():
    global shown
    cols, rows = shutil.get_terminal_size()
    box = ["─" * cols, "> type here", "─" * cols, "~/Work pinned", ("tokens " * cols)[:cols]]
    lines = history[-max(rows - len(box), 0):] + box
    want = {i + 1: s for i, s in enumerate(lines[-rows:])}
    out = ["\x1b[?2026h"]
    for row, text in want.items():
        if shown.get(row) != text:
            out.append(f"\x1b[{row};1H\x1b[2K{text}")
    out.append(f"\x1b[{rows - 3};3H\x1b[?2026l")
    os.write(1, "".join(out).encode())
    shown = want


tty.setraw(0)
signal.signal(signal.SIGWINCH, on_winch)
os.write(1, b"\x1b[2J")
while True:
    try:
        draw()
        key = os.read(0, 64)
    except Resized:
        continue
    if key == b"\x03":
        break
    history.append(f"typed {key!r}")

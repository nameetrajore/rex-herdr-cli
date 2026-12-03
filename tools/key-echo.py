#!/usr/bin/env python3
"""Turn on Kitty keyboard (flags 1), focus events and bracketed paste, then
print every input sequence received as escaped text until 'q' arrives or
the timeout (seconds, default 20) runs out. For checking which bytes a pane
delivers for keys, paste and focus.

  key-echo.py [timeout] [--osc11]
"""
import os, select, sys, termios, tty

ESC = "\x1b"
fd = sys.stdin.fileno()
timeout = float(next((a for a in sys.argv[1:] if not a.startswith("-")), 20))
old = termios.tcgetattr(fd)
tty.setraw(fd)
os.write(fd, (ESC + "[>1u" + ESC + "[?1004h" + ESC + "[?2004h").encode())
if "--osc11" in sys.argv:
    os.write(fd, (ESC + "]11;?\x07").encode())
os.write(fd, b"KEY-ECHO-READY\r\n")
try:
    while True:
        r, _, _ = select.select([fd], [], [], timeout)
        if not r:
            break
        b = os.read(fd, 4096)
        os.write(fd, ("IN " + repr(b.decode(errors="replace")) + "\r\n").encode())
        if b in (b"q", ESC.encode() + b"[113u"):
            break
finally:
    os.write(fd, (ESC + "[<u" + ESC + "[?1004l" + ESC + "[?2004l").encode())
    termios.tcsetattr(fd, termios.TCSADRAIN, old)
    print("KEY-ECHO-DONE")

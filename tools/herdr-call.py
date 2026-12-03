#!/usr/bin/env python3
"""Call one Herdr socket API method and print its result as JSON.

    tools/herdr-call.py <session> <method> [params-json]

Exits 1 and prints the error to stderr if Herdr returns one. Used by the
checks to act as a person would in Herdr: Herdr's events carry no origin, so
an API call is indistinguishable from a key press or click.
"""
import json
import os
import socket
import sys

session, method = sys.argv[1], sys.argv[2]
params = json.loads(sys.argv[3]) if len(sys.argv) > 3 else {}
base = os.path.expanduser("~/.config/herdr")
path = os.path.join(base, "herdr.sock") if session == "default" else os.path.join(base, "sessions", session, "herdr.sock")
s = socket.socket(socket.AF_UNIX)
s.connect(path)
s.sendall((json.dumps({"id": "check", "method": method, "params": params}) + "\n").encode())
data = b""
while not data.endswith(b"\n"):
    chunk = s.recv(65536)
    if not chunk:
        break
    data += chunk
reply = json.loads(data)
if "error" in reply:
    print(json.dumps(reply["error"]), file=sys.stderr)
    sys.exit(1)
print(json.dumps(reply["result"]))

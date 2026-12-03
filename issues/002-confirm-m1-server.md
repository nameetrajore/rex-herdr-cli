# Confirm which Rex server M1 targets

status: done
milestone: setup

The spec says M1 runs against a named target, but `/run/user/$UID/rex/servers/` holds one hash-named entry and §4 names the laptop by its tailnet node. Find out what that name is (server, session or node) and whether `server.sock` is enough. Fix the spec if needed.

**Finding (2026-12-02):** the name is a **session** on the laptop's server, not a server. The server is `unix:///run/user/$UID/rex/server.sock` (Rex 0.1.0-preview.26, API revision 29, also reachable as a Tailscale node). The session has two windows, each with one terminal block (pi, and a shell). Spec §9 M1 wording fixed.

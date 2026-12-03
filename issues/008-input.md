# Forward input

status: done
milestone: M1
depends: 006

Start with raw stdin → `com.superlogical.terminal.write`. Move keys, mouse and focus to structured `block.event` only where raw text fails. Note which ones needed it.

**Outcome (2026-12-02):** raw stdin → `com.superlogical.terminal.write`, one call at a time, coalescing queued bytes; UTF-8 split across reads is carried over (unit test). Through Herdr → attach → Rex → `key-echo.py`: Ctrl+Shift+A `ESC[97;6u`, Alt+Enter `ESC[13;3u`, Shift+Tab `ESC[9;2u`, `héllo ✓` all arrive unchanged, because the program's Kitty mode passes through to Herdr and Herdr encodes keys accordingly. No structured `block.event` needed so far. Known gap: legacy (non-SGR) mouse encoding sends non-UTF-8 bytes, which become U+FFFD; nvim and agents use SGR. Real mouse clicks still to try by hand.

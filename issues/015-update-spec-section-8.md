# Update spec §8 with Plan A findings

status: done
milestone: M1

Add to `docs/SPEC.md` §8:
- `terminal.format` `vt` accepts `extra_modes`, `extra_kitty_keyboard`, `extra_keyboard`, `extra_cursor`, … so the repaint can restore terminal modes, not just text.
- The repaint (control connection) and stream (data connection) can race; buffer output until the reply arrives.

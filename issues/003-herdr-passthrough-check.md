# Check Herdr's terminal passthrough

status: done
milestone: M1

Spec §8 / open question 5. Without Rex, run nvim and pi directly in a Herdr pane and check:
- true colour
- Kitty keyboard protocol (e.g. Ctrl+Shift combinations)
- mouse modes
- bracketed paste
- OSC 52 copy
- focus events

Also find out which keys the desktop's Super+C / Super+V send to the terminal (open question 7). Anything that fails here fails through rex-herdr-cli too.

Run every check twice: in a plain `default` pane, and in a pane in the `rex-local` machine view (018), which adds an SSH pipe and Herdr's remote bridge in between.

## Automated results (2026-12-02)

Tools: `tools/term-probe.py` (terminal queries), `tools/key-echo.py` (prints received input). Run in a background tab in `default` and in `rex-local`.

| Check | `default` pane | `rex-local` pane (machine not selected) |
| --- | --- | --- |
| Emulator (`XTVERSION`) | **libghostty** | libghostty |
| True colour (DECRQSS) | yes | yes |
| Kitty keyboard (query, push) | yes (`ESC[?1u`) | yes |
| Keys via `send-keys` with Kitty flags 1 | `ctrl+shift+a` → `ESC[97;6u`, `alt+enter` → `ESC[13;3u` | same |
| Modes 1004, 2004, 1000/1002/1003/1006, 1049, 2026, 2048 | all recognised | all recognised |
| Background colour (OSC 11) | replies | **no reply** |
| OSC 52 copy → system clipboard | works | **doesn't** |
| `wl-copy` from a pane | works | **fails: no `WAYLAND_DISPLAY`, `XDG_RUNTIME_DIR`, D-Bus** |

Notes:
- Herdr's docs: only the *selected* machine streams screens; others don't. The OSC 11 and OSC 52 gaps may be that, not a bridge limitation. Retest with `rex-local` selected.
- Spec §3.1 has `attach` call `wl-copy` directly, so it doesn't need OSC 52 passthrough, but it does need the desktop environment. The session inherited sshd's bare environment because `machine add` started it over SSH. Likely fix: start the `rex-local` Herdr server from the desktop session (e.g. a systemd user unit importing the graphical environment) so the machine connection reuses it. To decide with 014/018.
- Herdr being libghostty doesn't let us skip Plan A: the snapshot still has to arrive as bytes on a pane's stdin, which Herdr parses as VT.

## Still needs a person at the keyboard

With `rex-local` selected in the sidebar, and again in a `default` pane, run `python3 tools/key-echo.py 60` and do:
1. Real keys: Ctrl+Shift+A, Alt+Enter, Ctrl+Enter, Shift+Tab, Super-less F-keys.
2. Super+V with text on the clipboard: expect `ESC[200~ … ESC[201~`.
3. Drag a file in: expect a pasted path.
4. Click into another pane and back: expect `ESC[O` / `ESC[I`.
5. Mouse: run nvim with `:set mouse=a`, click and scroll.
6. Super+C after selecting text in nvim (the desktop's copy key): which keys/bytes arrive, if any (open question 7).
Then rerun `term-probe.py` with the machine selected for OSC 11 and OSC 52.

## Manual results (2026-12-02, the owner at the keyboard)

| Real input | `default` | `rex-local` (selected) |
| --- | --- | --- |
| Ctrl+Shift+A | `ESC[97;6u` ✓ | `ESC[97;6u` ✓ |
| Ctrl+Enter | `ESC[13;5u` ✓ | `ESC[13;5u` ✓ |
| Shift+Tab | not tried | `ESC[9;2u` ✓ |
| Super+V | `ESC[200~ … ESC[201~` ✓ | `ESC[200~ … ESC[201~` ✓ |
| Focus out / in | `ESC[O` ✓ | `ESC[O` / `ESC[I` ✓ |

- After the machine had been viewed, OSC 11 in `rex-local` replies like `default` (`rgb:0c0c/0b0b/0c0c`). The earlier gap was the "only the selected machine streams" rule, not a bridge limit.
- `herdr pane run` sends its text as a bracketed paste, so it lands in whatever program has the terminal, not necessarily a shell.

Still untested: Alt+Enter (real key), dragging a file in, mouse in nvim, Super+C from nvim, OSC 52 copy with the machine selected. The `wl-copy` environment problem in `rex-local` stays open.

### File drag (rex-local, selected)

Dragged `/tmp/rex-herdr-cli-drag/test image.png` from Folio. Received a bracketed paste of `/tmp/herdr-clipboard-images-1000/client-6-clipboard-<id>-0.png`: Herdr copied the image (identical sha256, mode 0600) and pasted the copy's path, not the original. The original filename is lost. For a local Rex server the path works as-is; for a remote one, `attach` uploads it as the spec says (013), under the generic name. Untested: dragging a non-image file, and dragging into a `default` pane (may paste the original path).

### nvim (rex-local, selected, the owner's config, `mouse=a`)

- Click, wheel scroll and drag-select reach nvim: the visual selection spanned lines 12–42, and the view scrolled.
- Super+V in insert mode pasted the clipboard as one line, so bracketed paste reaches nvim.
- Super+C with an nvim visual selection did **not** copy: the clipboard was unchanged. Expected in any terminal with `mouse=a`: the selection belongs to nvim, so the terminal has nothing to copy. Copy from nvim with `"+y` instead; inside Rex that goes through OSC 52 → `clipboard_written` → `attach` → `wl-copy` (009).
- In a `rex-local` pane nvim finds no clipboard tool (no Wayland environment). Irrelevant for real use, where nvim runs inside Rex, but the same missing environment breaks `attach`'s `wl-copy`.

**Outcome:** Herdr, including the `rex-local` machine view, passes through what nvim and agents need: true colour, Kitty keyboard, mouse, bracketed paste, focus events, colour queries. Plan A stands. Left for M1: Alt+Enter as a real key, dragging non-image files, OSC 52 with the machine selected. Follow-up: the `rex-local` session's missing desktop environment (wl-copy) is tracked in 009.

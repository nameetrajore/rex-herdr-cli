# Decide: does Herdr follow Rex's shared focus?

status: done
milestone: decision

Rex stores one `active_window_id` and one `focused_block_id` per session, shared by every client. If Herdr follows them, switching tabs on the Mac switches tabs on the laptop, and the reverse.

Recommendation: Herdr keeps its own tab and pane focus and never calls `session.focus_window` / `session.focus_block`. Decide before M2 (011). Spec open question 9; scenario "Active window and focus" in `docs/rex-vs-herdr.html`.

**Decision (2026-12-02, owner):** Herdr keeps its own tab and pane focus and never sends focus changes to Rex, and never follows Rex's active window.

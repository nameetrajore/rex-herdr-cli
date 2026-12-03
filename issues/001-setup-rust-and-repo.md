# Set up Rust and the repo

status: done
milestone: setup

- Install Rust with rustup (not on the laptop yet).
- `cargo init`; `.gitignore` with `target/` and `.pi/`.
- First commit with `docs/` and `issues/`.
- Crates: tokio, tokio-tungstenite, serde_json, crossterm, anyhow, clap.

**Outcome (2026-12-02):** Rust 1.100.1 via the official rustup script (`--no-modify-path`, profile minimal + clippy, rustfmt; `sudo` needs a password, so not pacman). Not on `PATH` yet: add `~/.cargo/bin` (fish: `fish_add_path ~/.cargo/bin`). Crates: tokio, tokio-tungstenite, futures-util, serde, serde_json, anyhow, clap, crossterm. `cargo build` passes. First commit made.

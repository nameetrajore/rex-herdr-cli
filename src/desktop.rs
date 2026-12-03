//! Running desktop helpers (`wl-copy`, `notify-send`) from a pane that may
//! not have the desktop environment, such as panes in the `rex-local` Herdr
//! session, which Herdr started over SSH (issue 003).

use std::io::Write;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::PathBuf;
use std::process::{Command, Stdio};

fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let uid = std::fs::metadata("/proc/self")
                .map(|m| m.uid())
                .unwrap_or(0);
            PathBuf::from(format!("/run/user/{uid}"))
        })
}

/// The first `wayland-*` socket in the runtime dir.
fn wayland_display(dir: &std::path::Path) -> Option<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_socket()).unwrap_or(false))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with("wayland-"))
        .collect();
    names.sort();
    names.into_iter().next()
}

/// `prog` with any missing desktop variables filled in.
pub fn command(prog: &str) -> Command {
    let mut cmd = Command::new(prog);
    let dir = runtime_dir();
    if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
        cmd.env("XDG_RUNTIME_DIR", &dir);
    }
    if std::env::var_os("WAYLAND_DISPLAY").is_none()
        && let Some(display) = wayland_display(&dir)
    {
        cmd.env("WAYLAND_DISPLAY", display);
    }
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() && dir.join("bus").exists() {
        cmd.env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}", dir.join("bus").display()),
        );
    }
    cmd
}

/// Whether this machine has a Wayland desktop to copy to. Without one (for
/// example `attach` on a server shown in Herdr over SSH), the caller sends
/// OSC 52 to its pane instead, and Herdr passes it to the viewing client.
pub fn has_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some() || wayland_display(&runtime_dir()).is_some()
}

/// Put `text` on the system clipboard.
pub fn copy(text: &str) -> std::io::Result<()> {
    let mut child = command("wl-copy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    child
        .stdin
        .take()
        .expect("piped")
        .write_all(text.as_bytes())?;
    // wl-copy forks to serve the clipboard; the parent exits once it has read stdin.
    let status = child.wait()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "wl-copy exited with {status}"
        )))
    }
}

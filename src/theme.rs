//! Giving the Rex terminal the Herdr pane's colours (SPEC open question 17).
//!
//! Rex's terminal answers colour queries (OSC 10/11/12/4) itself, but has
//! nothing to answer with until a client sets a theme. `attach` asks the pane
//! it runs in for its colours and sends them with `terminal.set_theme`, so
//! programs that pick light or dark from the background get Herdr's answer.

use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc::UnboundedReceiver;

const PALETTE: u8 = 16;
/// How long after `query` gives up replies may still arrive. A busy Herdr
/// (say `sync` starting many panes) can answer after the 1 s wait.
const LATE_REPLIES: Duration = Duration::from_secs(10);

/// Ask the outer terminal for its colours. Returns `set_theme` arguments (or
/// None if it doesn't answer), any stdin bytes that weren't replies, such
/// as keys typed meanwhile, which the caller must still forward, and a
/// filter for replies that come too late.
pub async fn query(
    out: &mut tokio::io::Stdout,
    stdin: &mut UnboundedReceiver<Vec<u8>>,
) -> std::io::Result<(Option<Value>, Vec<u8>, LateReplies)> {
    let mut q = String::from("\x1b]10;?\x1b\\\x1b]11;?\x1b\\\x1b]12;?\x1b\\");
    for i in 0..PALETTE {
        q.push_str(&format!("\x1b]4;{i};?\x1b\\"));
    }
    q.push_str("\x1b[c"); // DA1: answered after everything before it
    out.write_all(q.as_bytes()).await?;
    out.flush().await?;

    let mut buf = Vec::new();
    let deadline = tokio::time::sleep(Duration::from_secs(1));
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            _ = &mut deadline => break,
            bytes = stdin.recv() => match bytes {
                Some(b) => {
                    buf.extend_from_slice(&b);
                    if parse(&buf).da1 { break; }
                }
                None => break,
            }
        }
    }
    let p = parse(&buf);
    let late = LateReplies {
        until: (!p.da1).then(|| Instant::now() + LATE_REPLIES),
    };
    Ok((p.theme(), p.rest, late))
}

/// Removes replies to `query` that arrive after it stopped waiting, so they
/// aren't typed into the shell (or taken as typing). Stops once the DA1
/// reply, the last one, has passed, or after `LATE_REPLIES`.
pub struct LateReplies {
    until: Option<Instant>,
}

impl LateReplies {
    pub fn strip(&mut self, input: &mut Vec<u8>) {
        let Some(until) = self.until else { return };
        if Instant::now() > until {
            self.until = None;
            return;
        }
        let p = parse(input);
        if p.da1 {
            self.until = None;
        }
        *input = p.rest;
    }
}

#[derive(Default, Debug)]
struct Parsed {
    fg: Option<String>,
    bg: Option<String>,
    cursor: Option<String>,
    palette: Vec<(u8, String)>,
    da1: bool,
    /// Bytes that weren't replies.
    rest: Vec<u8>,
}

impl Parsed {
    fn theme(&self) -> Option<Value> {
        let bg = self.bg.as_ref()?;
        let mut t = json!({"background": bg, "scheme": if luminance(bg) < 128.0 { "dark" } else { "light" }});
        if let Some(fg) = &self.fg {
            t["foreground"] = json!(fg);
        }
        if let Some(c) = &self.cursor {
            t["cursor"] = json!(c);
        }
        if !self.palette.is_empty() {
            t["palette"] = json!(
                self.palette
                    .iter()
                    .map(|(i, c)| format!("{i}={c}"))
                    .collect::<Vec<_>>()
            );
        }
        Some(t)
    }
}

fn parse(buf: &[u8]) -> Parsed {
    let mut p = Parsed::default();
    let mut i = 0;
    while i < buf.len() {
        if buf[i..].starts_with(b"\x1b]") {
            let body_start = i + 2;
            let end = buf[body_start..]
                .iter()
                .position(|&b| b == 0x07 || b == 0x1b);
            if let Some(end) = end {
                let end = body_start + end;
                let term_len = if buf[end] == 0x07 { 1 } else { 2 };
                if let Ok(body) = std::str::from_utf8(&buf[body_start..end])
                    && is_colour_reply(body)
                {
                    p.colour(body);
                    i = (end + term_len).min(buf.len());
                    continue;
                }
            }
        } else if buf[i..].starts_with(b"\x1b[?")
            && let Some(len) = buf[i + 3..].iter().position(|&b| b == b'c')
            && buf[i + 3..i + 3 + len]
                .iter()
                .all(|b| b.is_ascii_digit() || *b == b';')
        {
            p.da1 = true;
            i += 3 + len + 1;
            continue;
        }
        p.rest.push(buf[i]);
        i += 1;
    }
    p
}

impl Parsed {
    fn colour(&mut self, body: &str) {
        let mut parts = body.split(';');
        let Some(cmd) = parts.next() else { return };
        match cmd {
            "10" | "11" | "12" => {
                let Some(c) = parts.next().and_then(hex) else {
                    return;
                };
                *match cmd {
                    "10" => &mut self.fg,
                    "11" => &mut self.bg,
                    _ => &mut self.cursor,
                } = Some(c);
            }
            "4" => {
                if let (Some(Ok(idx)), Some(Some(c))) =
                    (parts.next().map(str::parse::<u8>), parts.next().map(hex))
                {
                    self.palette.push((idx, c));
                }
            }
            _ => {}
        }
    }
}

/// A reply to OSC 10/11/12 or 4: `10;rgb:…` or `4;<index>;rgb:…`. Anything
/// else is left as typed input.
fn is_colour_reply(body: &str) -> bool {
    let mut parts = body.split(';');
    match parts.next() {
        Some("10" | "11" | "12") => {}
        Some("4") if parts.next().is_some_and(|i| i.parse::<u8>().is_ok()) => {}
        _ => return false,
    }
    parts.next().is_some_and(|c| c.starts_with("rgb:"))
}

/// `rgb:RRRR/GGGG/BBBB` (1–4 hex digits per channel) → `#rrggbb`.
fn hex(spec: &str) -> Option<String> {
    let channels: Vec<u8> = spec
        .strip_prefix("rgb:")?
        .split('/')
        .map(|c| {
            let v = u32::from_str_radix(c, 16).ok()?;
            let max = (1u32 << (4 * c.len() as u32)) - 1;
            (c.len() <= 4 && !c.is_empty()).then(|| ((v * 255 + max / 2) / max) as u8)
        })
        .collect::<Option<_>>()?;
    let [r, g, b] = channels[..] else { return None };
    Some(format!("#{r:02x}{g:02x}{b:02x}"))
}

fn luminance(hex: &str) -> f64 {
    let c = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).unwrap_or(0) as f64;
    0.2126 * c(1) + 0.7152 * c(3) + 0.0722 * c(5)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_replies_and_keeps_other_bytes() {
        let buf = b"x\x1b]11;rgb:0c0c/0b0b/0c0c\x1b\\\x1b]10;rgb:ff/ff/ff\x07\x1b]4;1;rgb:e2e2/6a6a/6a6a\x1b\\y\x1b[?62;22c";
        let p = parse(buf);
        assert!(p.da1);
        assert_eq!(p.rest, b"xy");
        let t = p.theme().unwrap();
        assert_eq!(t["background"], "#0c0b0c");
        assert_eq!(t["foreground"], "#ffffff");
        assert_eq!(t["scheme"], "dark");
        assert_eq!(t["palette"], json!(["1=#e26a6a"]));
    }

    #[test]
    fn late_replies_are_not_input() {
        let mut late = LateReplies {
            until: Some(Instant::now() + LATE_REPLIES),
        };
        let mut input = b"\x1b]4;3;rgb:aa/bb/cc\x1b\\a".to_vec();
        late.strip(&mut input);
        assert_eq!(input, b"a");
        let mut input = b"\x1b]11;rgb:00/00/00\x07\x1b[?62;22cb".to_vec();
        late.strip(&mut input);
        assert_eq!(input, b"b");
        // DA1 was the last reply: nothing is removed after it.
        let mut input = b"\x1b]11;rgb:00/00/00\x07".to_vec();
        late.strip(&mut input);
        assert_eq!(input, b"\x1b]11;rgb:00/00/00\x07");
        // Past the cut-off, nothing is removed either.
        let mut late = LateReplies {
            until: Some(Instant::now() - Duration::from_millis(1)),
        };
        let mut input = b"\x1b[?62c".to_vec();
        late.strip(&mut input);
        assert_eq!(input, b"\x1b[?62c");
    }

    #[test]
    fn other_osc_input_is_kept() {
        // Alt+] then text then Escape isn't a colour reply.
        assert_eq!(parse(b"\x1b]abc\x1bx").rest, b"\x1b]abc\x1bx");
        assert_eq!(parse(b"\x1b]11;?\x07").rest, b"\x1b]11;?\x07");
    }

    #[test]
    fn no_background_no_theme() {
        assert!(parse(b"\x1b[?62;22c").theme().is_none());
        assert_eq!(hex("rgb:f/f/f").as_deref(), Some("#ffffff"));
        assert_eq!(hex("nope"), None);
    }
}

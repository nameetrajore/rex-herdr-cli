//! Splitting a `rex.data.terminal.v1` stream into the Ghostty snapshot,
//! program output and Rex's own messages.
//!
//! Rex messages are APC sequences `ESC _ rex1;<nonce>;<json> ESC \`. One with a
//! different nonce was printed by a program and is passed through as output.
//! Everything before the first `resize` message is the binary snapshot
//! (docs/SPEC.md §8, Plan A). Input can be split anywhere between calls.

use serde_json::Value;

const PREFIX: &[u8] = b"\x1b_rex1;";
const TERMINATOR: &[u8] = b"\x1b\\";
/// A Rex message longer than this is treated as program output. Theme
/// messages with a full palette are a few KiB.
const MAX_MESSAGE: usize = 1 << 20;

#[derive(Debug, PartialEq)]
pub enum Item {
    /// Bytes of the Ghostty snapshot (before the first `resize`).
    Snapshot(Vec<u8>),
    /// Program output to pass through.
    Output(Vec<u8>),
    /// A Rex message for us, already parsed.
    Rex(Value),
}

pub struct Splitter {
    nonce: String,
    pending: Vec<u8>,
    in_snapshot: bool,
}

impl Splitter {
    pub fn new(nonce: u64) -> Self {
        Self {
            nonce: nonce.to_string(),
            pending: Vec::new(),
            in_snapshot: true,
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Item> {
        self.pending.extend_from_slice(bytes);
        let mut items = Vec::new();
        let mut plain_start = 0;
        let mut i = 0;
        let buf = std::mem::take(&mut self.pending);

        while let Some(off) = buf[i..].iter().position(|&b| b == 0x1b) {
            let esc = i + off;
            let rest = &buf[esc..];
            if rest.len() < PREFIX.len() {
                if PREFIX.starts_with(rest) {
                    // Could be the start of a Rex message: wait for more.
                    self.emit(&mut items, &buf[plain_start..esc]);
                    self.pending = rest.to_vec();
                    return items;
                }
                i = esc + 1;
                continue;
            }
            if !rest.starts_with(PREFIX) {
                i = esc + 1;
                continue;
            }
            let body = &rest[PREFIX.len()..];
            let Some(end) = find(body, TERMINATOR) else {
                if rest.len() > MAX_MESSAGE {
                    i = esc + 1; // not a real message; let it through
                    continue;
                }
                self.emit(&mut items, &buf[plain_start..esc]);
                self.pending = rest.to_vec();
                return items;
            };
            let seq_len = PREFIX.len() + end + TERMINATOR.len();
            // None: a look-alike printed by a program, left in the output.
            if let Some(msg) = self.parse(&body[..end]) {
                self.emit(&mut items, &buf[plain_start..esc]);
                if msg["type"] == "resize" {
                    self.in_snapshot = false;
                }
                items.push(Item::Rex(msg));
                plain_start = esc + seq_len;
            }
            i = esc + seq_len;
        }
        self.emit(&mut items, &buf[plain_start..]);
        items
    }

    fn parse(&self, body: &[u8]) -> Option<Value> {
        let s = std::str::from_utf8(body).ok()?;
        let (nonce, json) = s.split_once(';')?;
        if nonce != self.nonce {
            return None;
        }
        serde_json::from_str(json).ok()
    }

    fn emit(&self, items: &mut Vec<Item>, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let bytes = bytes.to_vec();
        let item = if self.in_snapshot {
            Item::Snapshot(bytes)
        } else {
            Item::Output(bytes)
        };
        // Merge with the previous item of the same kind to keep output tidy.
        match (items.last_mut(), item) {
            (Some(Item::Output(prev)), Item::Output(b))
            | (Some(Item::Snapshot(prev)), Item::Snapshot(b)) => prev.extend_from_slice(&b),
            (_, item) => items.push(item),
        }
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn msg(nonce: u64, v: Value) -> Vec<u8> {
        format!("\x1b_rex1;{nonce};{v}\x1b\\").into_bytes()
    }

    fn stream() -> Vec<u8> {
        let mut s = b"GHOSTSNP\x00\x1b\x9f binary".to_vec();
        s.extend(msg(7, json!({"type": "resize", "cols": 80, "rows": 24})));
        s.extend(b"\x1b[31mhello\x1b[0m");
        s.extend(msg(9, json!({"type": "resize"}))); // wrong nonce: program output
        s.extend(msg(7, json!({"type": "child_exited", "exit_code": 0})));
        s
    }

    fn collect(chunks: &[&[u8]]) -> Vec<Item> {
        let mut sp = Splitter::new(7);
        let mut out: Vec<Item> = Vec::new();
        for c in chunks {
            for item in sp.feed(c) {
                match (out.last_mut(), item) {
                    (Some(Item::Output(p)), Item::Output(b))
                    | (Some(Item::Snapshot(p)), Item::Snapshot(b)) => p.extend(b),
                    (_, item) => out.push(item),
                }
            }
        }
        out
    }

    #[test]
    fn whole_stream() {
        let items = collect(&[&stream()]);
        assert_eq!(items.len(), 4, "{items:?}");
        assert_eq!(
            items[0],
            Item::Snapshot(b"GHOSTSNP\x00\x1b\x9f binary".to_vec())
        );
        assert!(matches!(&items[1], Item::Rex(v) if v["type"] == "resize" && v["cols"] == 80));
        let mut out = b"\x1b[31mhello\x1b[0m".to_vec();
        out.extend(msg(9, json!({"type": "resize"})));
        assert_eq!(items[2], Item::Output(out));
        assert!(matches!(&items[3], Item::Rex(v) if v["type"] == "child_exited"));
    }

    #[test]
    fn split_at_every_byte() {
        let s = stream();
        let whole = collect(&[&s]);
        for cut in 1..s.len() {
            assert_eq!(collect(&[&s[..cut], &s[cut..]]), whole, "cut at {cut}");
        }
        let bytes: Vec<&[u8]> = s.chunks(1).collect();
        assert_eq!(collect(&bytes), whole);
    }
}

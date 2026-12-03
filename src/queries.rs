//! Removing terminal queries from program output before it reaches Herdr.
//!
//! Rex's own terminal already answers queries such as DA1, DECRQM and
//! XTVERSION (checked with tools/term-probe.py). If Herdr's emulator saw them
//! too, its replies would arrive on our stdin and be typed into the program
//! as garbage, e.g. `^[[?62;22c` in the shell after nvim exits. Dropping them
//! also keeps programs from reading the laptop clipboard (`OSC 52 ; ?`),
//! which Rex deliberately doesn't allow.

const ESC: u8 = 0x1b;
/// An unfinished sequence longer than this is passed through unchanged.
const MAX_SEQ: usize = 4096;

#[derive(Default)]
pub struct QueryFilter {
    pending: Vec<u8>,
}

enum Scan {
    /// A complete sequence of this length; `true` if it is a query.
    Done(usize, bool),
    /// Need more bytes.
    Partial,
}

impl QueryFilter {
    /// Output with queries removed. An unfinished escape sequence at the end
    /// is held back until the next call.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.pending.extend_from_slice(bytes);
        let buf = std::mem::take(&mut self.pending);
        let mut out = Vec::with_capacity(buf.len());
        let mut i = 0;
        while i < buf.len() {
            let Some(off) = buf[i..].iter().position(|&b| b == ESC) else {
                out.extend_from_slice(&buf[i..]);
                break;
            };
            out.extend_from_slice(&buf[i..i + off]);
            let at = i + off;
            match scan(&buf[at..]) {
                Scan::Done(len, query) => {
                    if !query {
                        out.extend_from_slice(&buf[at..at + len]);
                    }
                    i = at + len;
                }
                Scan::Partial if buf.len() - at <= MAX_SEQ => {
                    self.pending = buf[at..].to_vec();
                    break;
                }
                Scan::Partial => {
                    out.push(ESC);
                    i = at + 1;
                }
            }
        }
        out
    }
}

/// `s` starts with ESC.
fn scan(s: &[u8]) -> Scan {
    let Some(&kind) = s.get(1) else {
        return Scan::Partial;
    };
    match kind {
        b'[' => scan_csi(s),
        b']' => scan_string(s, true),
        b'P' => scan_string(s, false),
        _ => Scan::Done(1, false), // other escapes: pass ESC, scan on
    }
}

fn scan_csi(s: &[u8]) -> Scan {
    // Parameter and intermediate bytes 0x20..=0x3F, then a final byte.
    let Some(end) = s[2..].iter().position(|b| !(0x20..=0x3f).contains(b)) else {
        return Scan::Partial;
    };
    let end = 2 + end;
    let fin = s[end];
    if !(0x40..=0x7e).contains(&fin) {
        return Scan::Done(end, false); // malformed: leave it alone
    }
    let params = &s[2..end];
    Scan::Done(end + 1, is_csi_query(params, fin))
}

fn is_csi_query(p: &[u8], fin: u8) -> bool {
    let digits = |x: &[u8]| x.iter().all(|b| b.is_ascii_digit() || *b == b';');
    match fin {
        // DA1 (CSI c, CSI 0 c), DA2 (CSI > c), DA3 (CSI = c)
        b'c' => matches!(p, b"" | b"0" | b">" | b">0" | b"=" | b"=0"),
        // DSR status / cursor position, DEC variants, color scheme (?996)
        b'n' => matches!(p, b"5" | b"6" | b"?6" | b"?15" | b"?25" | b"?26" | b"?996"),
        // DECRQM: CSI Ps $ p and CSI ? Ps $ p
        b'p' => {
            p.ends_with(b"$")
                && digits(
                    p.strip_prefix(b"?")
                        .unwrap_or(p)
                        .strip_suffix(b"$")
                        .unwrap_or(b"x"),
                )
        }
        // XTVERSION
        b'q' => matches!(p, b">" | b">0"),
        // Kitty keyboard query (CSI ? u); CSI > flags u and CSI < u set modes
        b'u' => p == b"?",
        // XTWINOPS size reports
        b't' => matches!(p, b"11" | b"13" | b"14" | b"16" | b"18" | b"19" | b"14;2"),
        _ => false,
    }
}

/// OSC (ends with BEL or ESC \) or DCS (ends with ESC \).
fn scan_string(s: &[u8], osc: bool) -> Scan {
    let body_start = 2;
    let mut j = body_start;
    while j < s.len() {
        if osc && s[j] == 0x07 {
            return Scan::Done(j + 1, is_string_query(&s[body_start..j], osc));
        }
        if s[j] == ESC {
            match s.get(j + 1) {
                None => return Scan::Partial,
                Some(b'\\') => return Scan::Done(j + 2, is_string_query(&s[body_start..j], osc)),
                Some(_) => return Scan::Done(j, false), // cut short by another escape
            }
        }
        j += 1;
    }
    Scan::Partial
}

fn is_string_query(body: &[u8], osc: bool) -> bool {
    if !osc {
        // DECRQSS (DCS $ q …) and XTGETTCAP (DCS + q …)
        return body.starts_with(b"$q") || body.starts_with(b"+q");
    }
    // Colour queries (OSC 4;n;? 10;? 11;? 12;? 17;? 19;?) and clipboard read (OSC 52;c;?)
    let Ok(text) = std::str::from_utf8(body) else {
        return false;
    };
    let Some(rest) = text.strip_suffix(";?") else {
        return false;
    };
    let cmd = rest.split(';').next().unwrap_or_default();
    matches!(cmd, "4" | "10" | "11" | "12" | "17" | "19" | "52")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(chunks: &[&[u8]]) -> Vec<u8> {
        let mut f = QueryFilter::default();
        chunks.iter().flat_map(|c| f.feed(c)).collect()
    }

    const KEEP: &[&[u8]] = &[
        b"a",
        b"\x1b[31m",
        b"red",
        b"\x1b[0m",
        b"\x1b[?1049h",
        b"\x1b[>1u",
        b"\x1b[<u",
        b"\x1b]2;title\x07",
        b"\x1b]8;;http://x\x1b\\",
        b"l",
        b"\x1b[2;5H",
        b"\x1b(B",
        b"\x1bPq#0\x1b\\",
    ];
    const QUERIES: &[&[u8]] = &[
        b"\x1b[c",
        b"\x1b[>c",
        b"\x1b[0c",
        b"\x1b[6n",
        b"\x1b[?2004$p",
        b"\x1b[>0q",
        b"\x1b[?u",
        b"\x1b]11;?\x07",
        b"\x1b]4;1;?\x1b\\",
        b"\x1b]52;c;?\x07",
        b"\x1bP$qm\x1b\\",
        b"\x1bP+q544e\x1b\\",
        b"\x1b[18t",
    ];

    fn mixed() -> (Vec<u8>, Vec<u8>) {
        let (mut all, mut kept) = (Vec::new(), Vec::new());
        for (k, q) in KEEP.iter().zip(QUERIES) {
            all.extend_from_slice(k);
            all.extend_from_slice(q);
            kept.extend_from_slice(k);
        }
        (all, kept)
    }

    #[test]
    fn keeps_output_drops_queries() {
        let (all, kept) = mixed();
        assert_eq!(run(&[&all]), kept);
        assert_eq!(run(QUERIES), b"");
    }

    #[test]
    fn split_at_every_byte() {
        let (s, kept) = mixed();
        let whole = run(&[&s]);
        assert_eq!(whole, kept);
        for cut in 1..s.len() {
            assert_eq!(run(&[&s[..cut], &s[cut..]]), whole, "cut at {cut}");
        }
    }

    #[test]
    fn kitty_key_events_are_not_queries() {
        // Output never carries key events, but CSI … u with params must pass.
        assert_eq!(run(&[b"\x1b[97;6u"]), b"\x1b[97;6u");
        assert_eq!(run(&[b"\x1b[=5u"]), b"\x1b[=5u");
    }
}

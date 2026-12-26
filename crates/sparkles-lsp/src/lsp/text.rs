//! Positions as the Language Server Protocol counts them, and the smallest edit between
//! two texts.
//!
//! A position is a 0-based line and a 0-based character within the line. Lines end at
//! `\n`, `\r\n` or a lone `\r`; characters count UTF-16 code units (the protocol's
//! default) or bytes (`utf-8`, when the client offers it). Positions past the end of a
//! line mean its end, and lines past the end of the text mean the end of the text.

/// How characters within a line are counted (the negotiated `positionEncoding`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Utf16,
}

impl Encoding {
    /// `utf-8` or `utf-16`
    pub fn name(self) -> &'static str {
        match self {
            Encoding::Utf8 => "utf-8",
            Encoding::Utf16 => "utf-16",
        }
    }

    fn width(self, c: char) -> usize {
        match self {
            Encoding::Utf8 => c.len_utf8(),
            Encoding::Utf16 => c.len_utf16(),
        }
    }
}

/// The byte offset of `line`/`character` in `text`. A character inside a UTF-8 or
/// UTF-16 sequence means the start of that scalar value.
pub fn offset(text: &str, line: u32, character: u32, enc: Encoding) -> usize {
    let b = text.as_bytes();
    let mut start = 0;
    for _ in 0..line {
        match b[start..].iter().position(|&c| c == b'\n' || c == b'\r') {
            Some(i) => {
                start += i + 1;
                if b[start - 1] == b'\r' && b.get(start) == Some(&b'\n') {
                    start += 1;
                }
            }
            None => return text.len(),
        }
    }
    let rest = &text[start..];
    let end = rest.find(['\n', '\r']).unwrap_or(rest.len());
    let mut units = 0;
    for (i, c) in rest[..end].char_indices() {
        let next = units + enc.width(c);
        if next > character as usize {
            return start + i;
        }
        units = next;
    }
    start + end
}

/// The position of byte `offset` in `text` (inside a scalar value: its start; between the
/// `\r` and `\n` of a line break: the end of the line).
pub fn position(text: &str, offset: usize, enc: Encoding) -> (u32, u32) {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let b = text.as_bytes();
    let (mut line, mut start, mut i) = (0u32, 0, 0);
    while i < offset {
        match b[i] {
            b'\n' => {
                line += 1;
                start = i + 1;
            }
            b'\r' if b.get(i + 1) == Some(&b'\n') => {
                if i + 1 == offset {
                    // the middle of `\r\n`
                    offset = i;
                    break;
                }
                line += 1;
                start = i + 2;
                i += 1;
            }
            b'\r' => {
                line += 1;
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let character: usize = text[start..offset].chars().map(|c| enc.width(c)).sum();
    (line, character as u32)
}

/// How many bytes a scan reads between two looks at the clock.
const CHUNK: usize = 1 << 16;

/// The [`position`] of each of `offsets`, found in one pass over `text`, so that many
/// offsets cost one scan rather than one each. `None` once `late` says so, which is asked
/// at the start and after every [`CHUNK`] bytes.
pub fn positions(
    text: &str,
    offsets: &[usize],
    enc: Encoding,
    late: &dyn Fn() -> bool,
) -> Option<std::collections::HashMap<usize, (u32, u32)>> {
    if late() {
        return None;
    }
    let mut since = 0usize;
    let mut sorted = offsets.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let b = text.as_bytes();
    let (mut i, mut line, mut units) = (0usize, 0u32, 0usize);
    let mut out = std::collections::HashMap::with_capacity(sorted.len());
    for o in sorted {
        let mut target = o.min(text.len());
        while !text.is_char_boundary(target) {
            target -= 1;
        }
        // between the `\r` and `\n` of a line break: the end of the line
        let stop = if target > 0 && b[target - 1] == b'\r' && b.get(target) == Some(&b'\n') {
            target - 1
        } else {
            target
        };
        while i < stop {
            let c = text[i..].chars().next().expect("a character");
            match c {
                '\n' => (line, units) = (line + 1, 0),
                '\r' if b.get(i + 1) == Some(&b'\n') => {
                    (line, units) = (line + 1, 0);
                    i += 1;
                }
                '\r' => (line, units) = (line + 1, 0),
                c => units += enc.width(c),
            }
            i += c.len_utf8();
            since += c.len_utf8();
            if since >= CHUNK {
                since = 0;
                if late() {
                    return None;
                }
            }
        }
        out.insert(o, (line, units as u32));
    }
    Some(out)
}

/// One replacement: bytes `start..end` of the old text become `insert`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub start: usize,
    pub end: usize,
    pub insert: String,
}

/// The smallest single edit from `old` to `new`: their common prefix and suffix trimmed,
/// never inside a scalar value (so never between the halves of a UTF-16 surrogate pair)
/// nor between the `\r` and `\n` of a line break of `old`, which no position can name.
/// `None` when they are equal.
pub fn minimal_edit(old: &str, new: &str) -> Option<Edit> {
    minimal_edit_by(old, new, &|| false).flatten()
}

/// [`minimal_edit`], or `None` once `late` says so, which is asked after every [`CHUNK`]
/// bytes.
pub fn minimal_edit_by(old: &str, new: &str, late: &dyn Fn() -> bool) -> Option<Option<Edit>> {
    let (o, n) = (old.as_bytes(), new.as_bytes());
    let max = o.len().min(n.len());
    let mut p = equal_run(o.iter().zip(n), late)?;
    if p == o.len() && p == n.len() {
        return Some(None);
    }
    while !(old.is_char_boundary(p) && new.is_char_boundary(p)) {
        p -= 1;
    }
    if p > 0 && o[p - 1] == b'\r' && o.get(p) == Some(&b'\n') {
        p -= 1;
    }
    let mut s = equal_run(o.iter().rev().zip(n.iter().rev()).take(max - p), late)?;
    while !(old.is_char_boundary(o.len() - s) && new.is_char_boundary(n.len() - s)) {
        s -= 1;
    }
    let end = o.len() - s;
    if end > 0 && o[end - 1] == b'\r' && o.get(end) == Some(&b'\n') {
        s -= 1;
    }
    Some(Some(Edit {
        start: p,
        end: o.len() - s,
        insert: new[p..n.len() - s].to_string(),
    }))
}

/// How many pairs of equal bytes `pairs` starts with, or `None` once `late` says so.
fn equal_run<'b>(
    pairs: impl Iterator<Item = (&'b u8, &'b u8)>,
    late: &dyn Fn() -> bool,
) -> Option<usize> {
    let mut n = 0;
    for (a, b) in pairs {
        if a != b {
            break;
        }
        n += 1;
        if n % CHUNK == 0 && late() {
            return None;
        }
    }
    Some(n)
}

#[cfg(test)]
mod tests {
    #[test]
    fn positions_keep_to_the_deadline() {
        let text = "a".repeat(1 << 20);
        assert_eq!(
            super::positions(&text, &[text.len()], Encoding::Utf16, &|| true),
            None
        );
    }

    /// Both scans of the edit, from the start and from the end, stop part way, and so does
    /// the scan of equal texts.
    #[test]
    fn a_minimal_edit_keeps_to_the_deadline() {
        let same = "a".repeat(4 * CHUNK);
        let (old, new) = (format!("{same}x{same}"), format!("{same}y{same}"));
        let changed = Edit {
            start: same.len(),
            end: same.len() + 1,
            insert: "y".into(),
        };
        for (old, new, edit, checks) in [(&old, &new, Some(changed), 8), (&same, &same, None, 4)] {
            let run = |late_at: usize| {
                let asked = std::cell::Cell::new(0);
                let edit = minimal_edit_by(old, new, &|| {
                    asked.set(asked.get() + 1);
                    asked.get() == late_at
                });
                (edit, asked.get())
            };
            assert_eq!(run(0), (Some(edit), checks));
            for late_at in 1..=checks {
                assert_eq!(run(late_at), (None, late_at));
            }
        }
    }

    #[test]
    fn positions_match_position() {
        let text = "a\r\nbé\u{1F600}c\rd\n\ne\u{1F600}";
        let offsets: Vec<usize> = (0..=text.len() + 2).rev().collect();
        for enc in [Encoding::Utf8, Encoding::Utf16] {
            let all = super::positions(text, &offsets, enc, &|| false).unwrap();
            for &o in &offsets {
                assert_eq!(all[&o], super::position(text, o, enc), "{o} {enc:?}");
            }
        }
    }

    use super::*;
    use Encoding::{Utf8, Utf16};

    /// Apply `e` to `old`.
    fn apply(old: &str, e: &Edit) -> String {
        format!("{}{}{}", &old[..e.start], e.insert, &old[e.end..])
    }

    #[test]
    fn positions_round_trip_through_every_line_break() {
        // 𝄞 is two UTF-16 units and four bytes; é is one unit and two bytes
        let text = "a𝄞b\r\né\rc\n\n𝄞";
        for (byte, utf16, utf8) in [
            (0, (0, 0), (0, 0)),
            (1, (0, 1), (0, 1)),
            (5, (0, 3), (0, 5)),
            (6, (0, 4), (0, 6)),
            (8, (1, 0), (1, 0)),
            (10, (1, 1), (1, 2)),
            (11, (2, 0), (2, 0)),
            (12, (2, 1), (2, 1)),
            (13, (3, 0), (3, 0)),
            (14, (4, 0), (4, 0)),
            (18, (4, 2), (4, 4)),
        ] {
            assert_eq!(position(text, byte, Utf16), utf16, "byte {byte}");
            assert_eq!(position(text, byte, Utf8), utf8, "byte {byte}");
            assert_eq!(offset(text, utf16.0, utf16.1, Utf16), byte, "{utf16:?}");
            assert_eq!(offset(text, utf8.0, utf8.1, Utf8), byte, "{utf8:?}");
        }
    }

    #[test]
    fn positions_out_of_range_or_inside_a_character() {
        let text = "a𝄞b\r\nc";
        // past the end of a line: its end (before the `\r\n`)
        assert_eq!(offset(text, 0, 99, Utf16), 6);
        // past the last line: the end of the text
        assert_eq!(offset(text, 7, 0, Utf16), text.len());
        // the middle of a surrogate pair, or of a UTF-8 sequence: the character's start
        assert_eq!(offset(text, 0, 2, Utf16), 1);
        assert_eq!(offset(text, 0, 3, Utf8), 1);
        // between `\r` and `\n`: the end of the line; inside a character: its start
        assert_eq!(position(text, 7, Utf16), (0, 4));
        assert_eq!(position(text, 3, Utf16), (0, 1));
        assert_eq!(position(text, 99, Utf16), (1, 1));
        // a text ending in a line break has an empty last line
        assert_eq!(position("x\r\n", 3, Utf16), (1, 0));
        assert_eq!(offset("x\r\n", 1, 0, Utf16), 3);
    }

    #[test]
    fn minimal_edits() {
        assert_eq!(minimal_edit("same", "same"), None);
        let e = minimal_edit("select * {?s ?p ?o}", "SELECT * { ?s ?p ?o }").unwrap();
        assert_eq!((e.start, e.end), (0, 18));
        let e = minimal_edit("SELECT  *\n", "SELECT *\n").unwrap();
        assert_eq!((e.start, e.end, e.insert.as_str()), (7, 8, ""));
        for (old, new) in [
            ("", "x\n"),
            ("x\n", ""),
            ("a\r\nb\r\n", "a\nb\n"),
            ("a\nb", "a\r\nb"),
            ("x\r\n", "x\r\r\n"),
            // two scalar values sharing their leading bytes
            ("é", "è"),
            ("𝄞", "𝄢"),
            ("a𝄞𝄞b", "a𝄞b"),
            ("a\r", "a\r\n"),
        ] {
            let e = minimal_edit(old, new).unwrap();
            assert_eq!(apply(old, &e), new, "{old:?} → {new:?}");
            assert!(old.is_char_boundary(e.start) && old.is_char_boundary(e.end));
            // never between `\r` and `\n`
            for at in [e.start, e.end] {
                assert!(
                    !(at > 0 && old.as_bytes()[at - 1] == b'\r' && old[at..].starts_with('\n'))
                );
            }
        }
        // the edit ends after a whole `\r\n`
        let e = minimal_edit("a\r\nb\r\n", "a\nb\n").unwrap();
        assert_eq!((e.start, e.end, e.insert.as_str()), (1, 6, "\nb\n"));
        // 𝄞 and 𝄢 share three of their four bytes: the edit replaces the whole character
        let e = minimal_edit("x𝄞y", "x𝄢y").unwrap();
        assert_eq!((e.start, e.end, e.insert.as_str()), (1, 5, "𝄢"));
    }
}

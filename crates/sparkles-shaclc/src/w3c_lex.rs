//! Shared W3C RDF/SPARQL/Turtle/ShExC/SHACLC lexical character predicates and small
//! byte-length scanning helpers.
//!
//! Callers retain their own token types, BOM and partial-input handling, error reporting
//! and byte spans, quote/escape policy, and reader-vs-writer validation rules.

/// W3C `PN_CHARS_BASE` character production.
#[inline]
pub fn is_pn_chars_base(c: char) -> bool {
    matches!(c,
        'A'..='Z' | 'a'..='z'
        | '\u{00C0}'..='\u{00D6}' | '\u{00D8}'..='\u{00F6}' | '\u{00F8}'..='\u{02FF}'
        | '\u{0370}'..='\u{037D}' | '\u{037F}'..='\u{1FFF}' | '\u{200C}'..='\u{200D}'
        | '\u{2070}'..='\u{218F}' | '\u{2C00}'..='\u{2FEF}' | '\u{3001}'..='\u{D7FF}'
        | '\u{F900}'..='\u{FDCF}' | '\u{FDF0}'..='\u{FFFD}' | '\u{10000}'..='\u{EFFFF}')
}

/// W3C `PN_CHARS_U`: `PN_CHARS_BASE` or `_`.
#[inline]
pub fn is_pn_chars_u(c: char) -> bool {
    c == '_' || is_pn_chars_base(c)
}

/// W3C `PN_CHARS` character production.
#[inline]
pub fn is_pn_chars(c: char) -> bool {
    is_pn_chars_u(c)
        || c == '-'
        || c.is_ascii_digit()
        || c == '\u{00B7}'
        || ('\u{0300}'..='\u{036F}').contains(&c)
        || ('\u{203F}'..='\u{2040}').contains(&c)
}

/// Unescaped starting character of W3C `PN_LOCAL`: `PN_CHARS_U | ':' | [0-9]`.
#[inline]
pub fn is_pn_local_start(c: char) -> bool {
    is_pn_chars_u(c) || c == ':' || c.is_ascii_digit()
}

/// Unescaped non-dot character of W3C `PN_LOCAL`: `PN_CHARS | ':'`.
#[inline]
pub fn is_pn_local_char(c: char) -> bool {
    is_pn_chars(c) || c == ':'
}

/// Byte allowed after `\` in W3C `PN_LOCAL_ESC`.
#[inline]
pub fn is_pn_local_esc_byte(b: u8) -> bool {
    b"_~.-!$&'()*+,;=/?#@%".contains(&b)
}

/// Character allowed after `\` in W3C `PN_LOCAL_ESC`.
#[inline]
pub fn is_pn_local_esc_char(c: char) -> bool {
    c.is_ascii() && is_pn_local_esc_byte(c as u8)
}

/// W3C `HEX` byte (`[0-9A-Fa-f]`).
#[inline]
pub fn is_hex_byte(b: u8) -> bool {
    b.is_ascii_hexdigit()
}

/// W3C `HEX` character (`[0-9A-Fa-f]`).
#[inline]
pub fn is_hex_char(c: char) -> bool {
    c.is_ascii_hexdigit()
}

/// Byte forbidden unescaped inside W3C `IRIREF`: `0x00..=0x20` or `<>"{}|^`\`.
#[inline]
pub fn is_iriref_disallowed_byte(b: u8) -> bool {
    matches!(
        b,
        0..=0x20 | b'<' | b'>' | b'"' | b'{' | b'}' | b'|' | b'^' | b'`' | b'\\'
    )
}

/// Character forbidden unescaped inside W3C `IRIREF`: `U+0000..=U+0020` or `<>"{}|^`\`.
#[inline]
pub fn is_iriref_disallowed_char(c: char) -> bool {
    c <= ' ' || matches!(c, '<' | '>' | '"' | '{' | '}' | '|' | '^' | '`' | '\\')
}

/// Scan `\uXXXX` or `\UXXXXXXXX` at the start of `b`, returning its byte length (`6` or `10`).
pub fn scan_uchar(b: &[u8]) -> Option<usize> {
    if b.first() != Some(&b'\\') {
        return None;
    }
    let n = match b.get(1)? {
        b'u' => 4,
        b'U' => 8,
        _ => return None,
    };
    let hex = b.get(2..2 + n)?;
    hex.iter().all(|&c| is_hex_byte(c)).then_some(n + 2)
}

/// Scan `<...>` per W3C `IRIREF` (no `<>"{}|^`\` or `0x00..=0x20`, with `\u`/`\U` escapes),
/// returning its byte length.
pub fn scan_iriref(rest: &str) -> Option<usize> {
    let b = rest.as_bytes();
    if b.first() != Some(&b'<') {
        return None;
    }
    let mut i = 1;
    loop {
        match *b.get(i)? {
            b'>' => return Some(i + 1),
            b'\\' => i += scan_uchar(&b[i..])?,
            c if is_iriref_disallowed_byte(c) => return None,
            _ => i += 1,
        }
    }
}

/// The longest prefix of `rest` whose characters (after index 0) satisfy `ok`, not ending in `.`.
pub fn scan_dotted(rest: &str, ok: impl Fn(char) -> bool) -> usize {
    let mut end = 0;
    for (i, c) in rest.char_indices() {
        if i > 0 && !ok(c) {
            break;
        }
        if c != '.' {
            end = i + c.len_utf8();
        }
    }
    end
}

/// Scan `PN_PREFIX` (`PN_CHARS_BASE ((PN_CHARS | '.')* PN_CHARS)?`) at the start of `rest`,
/// returning its byte length (`0` if `rest` does not start with `PN_CHARS_BASE`).
pub fn scan_pn_prefix(rest: &str) -> usize {
    if !rest.chars().next().is_some_and(is_pn_chars_base) {
        return 0;
    }
    scan_dotted(rest, |c| is_pn_chars(c) || c == '.')
}

/// Whether `s` is a whole `PN_PREFIX` (a non-empty prefix label).
pub fn is_pn_prefix(s: &str) -> bool {
    !s.is_empty() && scan_pn_prefix(s) == s.len()
}

/// Scan the label after `_:`: `(PN_CHARS_U | [0-9]) ((PN_CHARS | '.')* PN_CHARS)?`,
/// returning its byte length.
pub fn scan_blank_node_label(rest: &str) -> usize {
    match rest.chars().next() {
        Some(c) if is_pn_chars_u(c) || c.is_ascii_digit() => {}
        _ => return 0,
    }
    scan_dotted(rest, |c| is_pn_chars(c) || c == '.')
}

/// Scan `PN_LOCAL`: `(PN_CHARS_U | ':' | [0-9] | PLX) ((PN_CHARS | '.' | ':' | PLX)*
/// (PN_CHARS | ':' | PLX))?`, where `PLX` is `%HH` or a `\` escape.
pub fn scan_pn_local(rest: &str) -> usize {
    let b = rest.as_bytes();
    let plx = |i: usize| -> usize {
        match b.get(i) {
            Some(b'%')
                if b.get(i + 1..i + 3)
                    .is_some_and(|h| h.iter().all(|&c| is_hex_byte(c))) =>
            {
                3
            }
            Some(b'\\') if b.get(i + 1).is_some_and(|&c| is_pn_local_esc_byte(c)) => 2,
            _ => 0,
        }
    };
    let mut i = 0;
    let mut end = 0;
    while i < rest.len() {
        let n = plx(i);
        if n > 0 {
            i += n;
            end = i;
            continue;
        }
        let c = rest[i..].chars().next().expect("on a char boundary");
        let ok = if i == 0 {
            is_pn_local_start(c)
        } else {
            is_pn_local_char(c) || c == '.'
        };
        if !ok {
            break;
        }
        i += c.len_utf8();
        if c != '.' {
            end = i;
        }
    }
    end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pn_char_predicates_match_w3c_ranges() {
        assert!(is_pn_chars_base('A'));
        assert!(is_pn_chars_base('z'));
        assert!(is_pn_chars_base('\u{00C0}'));
        assert!(is_pn_chars_base('\u{10000}'));
        assert!(!is_pn_chars_base('_'));
        assert!(!is_pn_chars_base('0'));
        assert!(!is_pn_chars_base('\u{00D7}'));
        assert!(!is_pn_chars_base('\u{00F7}'));

        assert!(is_pn_chars_u('_'));
        assert!(is_pn_chars_u('a'));
        assert!(!is_pn_chars_u('-'));
        assert!(!is_pn_chars_u('0'));

        assert!(is_pn_chars('-'));
        assert!(is_pn_chars('9'));
        assert!(is_pn_chars('\u{00B7}'));
        assert!(is_pn_chars('\u{0300}'));
        assert!(is_pn_chars('\u{203F}'));
        assert!(!is_pn_chars('.'));
        assert!(!is_pn_chars(':'));
    }

    #[test]
    fn scanning_helpers_handle_dots_escapes_and_irirefs() {
        assert_eq!(scan_uchar(br"\u00e9"), Some(6));
        assert_eq!(scan_uchar(br"\U0001F600"), Some(10));
        assert_eq!(scan_uchar(br"\u00e"), None);
        assert_eq!(scan_uchar(br"u00e9"), None);

        assert_eq!(scan_iriref("<http://ex.org/a> rest"), Some(17));
        assert_eq!(scan_iriref("<http://ex.org/\\u00e9>"), Some(22));
        assert_eq!(scan_iriref("<http://ex.org/a b>"), None);
        assert_eq!(scan_iriref("http://ex.org/"), None);

        assert_eq!(scan_pn_prefix("ex.a.b.:"), 6);
        assert_eq!(scan_pn_prefix("1ex"), 0);
        assert!(is_pn_prefix("ex.a"));
        assert!(!is_pn_prefix("ex."));
        assert!(!is_pn_prefix(""));

        assert_eq!(scan_blank_node_label("b1.2. "), 4);
        assert_eq!(scan_blank_node_label("_a"), 2);
        assert_eq!(scan_blank_node_label("-a"), 0);

        assert_eq!(scan_pn_local("a.b."), 3);
        assert_eq!(scan_pn_local("a\\.b."), 4);
        assert_eq!(scan_pn_local("%20:a.b."), 7);
        assert_eq!(scan_pn_local(".a"), 0);
    }
}

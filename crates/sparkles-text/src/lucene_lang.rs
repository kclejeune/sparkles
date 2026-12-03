//! Language-specific normalizers, character filters, and stemmers ported from Lucene
//! 9.11.1 (`org.apache.lucene.analysis.*`, Apache-2.0, Copyright The Apache Software
//! Foundation): Arabic, Bulgarian, Catalan (elision), Czech, Galician (RSLP), Greek,
//! Hindi/Indic, Indonesian, Irish (elision + lowercase), Latvian, Persian, and Turkish
//! (apostrophe + lowercase).

use crate::galician_rslp::{self, RslpStep};
use tantivy::tokenizer::{TokenStream, Tokenizer};

// ------------------------------------------------------------------ PersianCharFilter

/// `StandardTokenizer` preceded by Lucene's `PersianCharFilter`, which replaces every
/// U+200C (ZERO WIDTH NON-JOINER) with an ASCII space while preserving original UTF-8
/// byte offsets.
#[derive(Clone, Default)]
pub struct PersianStandardTokenizer;

impl Tokenizer for PersianStandardTokenizer {
    type TokenStream<'a> = crate::cjk::CjkTokenStream;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> crate::cjk::CjkTokenStream {
        if !text.contains('\u{200C}') {
            let mut inner = crate::standard::StandardTokenizer;
            let mut st = inner.token_stream(text);
            let mut out = Vec::new();
            while st.advance() {
                out.push(st.token().clone());
            }
            return crate::cjk::CjkTokenStream::of(out);
        }
        let mut replaced = String::with_capacity(text.len());
        // Byte offset in `text` for each byte position in `replaced` (including end).
        let mut byte_map = Vec::with_capacity(text.len() + 1);
        for (at, c) in text.char_indices() {
            if c == '\u{200C}' {
                replaced.push(' ');
                byte_map.push(at);
            } else {
                let start = replaced.len();
                replaced.push(c);
                for k in 0..(replaced.len() - start) {
                    byte_map.push(at + k);
                }
            }
        }
        byte_map.push(text.len());

        let mut inner = crate::standard::StandardTokenizer;
        let mut st = inner.token_stream(&replaced);
        let mut out = Vec::new();
        while st.advance() {
            let mut tok = st.token().clone();
            tok.offset_from = byte_map[tok.offset_from];
            tok.offset_to = byte_map[tok.offset_to];
            out.push(tok);
        }
        crate::cjk::CjkTokenStream::of(out)
    }
}

// ------------------------------------------------------------------ DecimalDigitFilter

/// All 64 non-ASCII Unicode `Decimal_Number` (Nd) 10-digit block starts in Java 17.
const DECIMAL_DIGIT_BASES: [u32; 64] = [
    0x0660, 0x06F0, 0x07C0, 0x0966, 0x09E6, 0x0A66, 0x0AE6, 0x0B66, 0x0BE6, 0x0C66, 0x0CE6, 0x0D66,
    0x0DE6, 0x0E50, 0x0ED0, 0x0F20, 0x1040, 0x1090, 0x17E0, 0x1810, 0x1946, 0x19D0, 0x1A80, 0x1A90,
    0x1B50, 0x1BB0, 0x1C40, 0x1C50, 0xA620, 0xA8D0, 0xA900, 0xA9D0, 0xA9F0, 0xAA50, 0xABF0, 0xFF10,
    0x104A0, 0x10D30, 0x11066, 0x110F0, 0x11136, 0x111D0, 0x112F0, 0x11450, 0x114D0, 0x11650,
    0x116C0, 0x11730, 0x118E0, 0x11950, 0x11C50, 0x11D50, 0x11DA0, 0x16A60, 0x16B50, 0x1D7CE,
    0x1D7D8, 0x1D7E2, 0x1D7EC, 0x1D7F6, 0x1E140, 0x1E2F0, 0x1E950, 0x1FBF0,
];

fn fold_decimal_digit(c: char) -> char {
    let u = c as u32;
    if u <= 0x7F {
        return c;
    }
    let idx = DECIMAL_DIGIT_BASES.partition_point(|&b| b <= u);
    if idx > 0 {
        let base = DECIMAL_DIGIT_BASES[idx - 1];
        if u < base + 10 {
            return char::from(b'0' + (u - base) as u8);
        }
    }
    c
}

/// Folds all non-ASCII Unicode decimal digits (`General_Category=Decimal_Number`) to
/// ASCII `'0'..='9'`, matching Lucene's `DecimalDigitFilter`.
pub fn decimal_digits(word: &str) -> Option<String> {
    if !word.chars().any(|c| fold_decimal_digit(c) != c) {
        return None;
    }
    Some(word.chars().map(fold_decimal_digit).collect())
}

// ------------------------------------------------------------------ Arabic & Persian

pub fn arabic_normalize_str(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    for c in word.chars() {
        match c {
            '\u{0622}' | '\u{0623}' | '\u{0625}' => out.push('\u{0627}'),
            '\u{0649}' => out.push('\u{064A}'),
            '\u{0629}' => out.push('\u{0647}'),
            '\u{0640}' | '\u{064B}' | '\u{064C}' | '\u{064D}' | '\u{064E}' | '\u{064F}'
            | '\u{0650}' | '\u{0651}' | '\u{0652}' => {}
            _ => out.push(c),
        }
    }
    out
}

pub fn arabic_normalize(word: &str) -> Option<String> {
    Some(arabic_normalize_str(word))
}

pub fn arabic_stem(word: &str) -> Option<String> {
    const PREFIXES: [&[u16]; 7] = [
        &[0x0627, 0x0644],
        &[0x0648, 0x0627, 0x0644],
        &[0x0628, 0x0627, 0x0644],
        &[0x0643, 0x0627, 0x0644],
        &[0x0641, 0x0627, 0x0644],
        &[0x0644, 0x0644],
        &[0x0648],
    ];
    const SUFFIXES: [&[u16]; 10] = [
        &[0x0647, 0x0627],
        &[0x0627, 0x0646],
        &[0x0627, 0x062A],
        &[0x0648, 0x0646],
        &[0x064A, 0x0646],
        &[0x064A, 0x0647],
        &[0x064A, 0x0629],
        &[0x0647],
        &[0x0629],
        &[0x064A],
    ];
    let mut s: Vec<u16> = word.encode_utf16().collect();
    // stemPrefix (at most one prefix)
    for p in PREFIXES {
        let min_len = if p.len() == 1 { 4 } else { p.len() + 2 };
        if s.len() >= min_len && s.starts_with(p) {
            s.drain(..p.len());
            break;
        }
    }
    // stemSuffix (checks each suffix in order, allowing chained removals just as Lucene does)
    for suf in SUFFIXES {
        if s.len() >= suf.len() + 2 && s.ends_with(suf) {
            s.truncate(s.len() - suf.len());
        }
    }
    Some(String::from_utf16_lossy(&s))
}

pub fn persian_normalize_str(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    for c in word.chars() {
        match c {
            '\u{06CC}' | '\u{06D2}' => out.push('\u{064A}'),
            '\u{06A9}' => out.push('\u{0643}'),
            '\u{06C0}' | '\u{06C1}' => out.push('\u{0647}'),
            '\u{0654}' => {}
            _ => out.push(c),
        }
    }
    out
}

pub fn persian_normalize(word: &str) -> Option<String> {
    Some(persian_normalize_str(word))
}

// ------------------------------------------------------------------ Greek

fn greek_lower_char(c: char) -> char {
    match c {
        '\u{03C2}' => '\u{03C3}',
        '\u{0386}' | '\u{03AC}' => '\u{03B1}',
        '\u{0388}' | '\u{03AD}' => '\u{03B5}',
        '\u{0389}' | '\u{03AE}' => '\u{03B7}',
        '\u{038A}' | '\u{03AA}' | '\u{03AF}' | '\u{03CA}' | '\u{0390}' => '\u{03B9}',
        '\u{038E}' | '\u{03AB}' | '\u{03CD}' | '\u{03CB}' | '\u{03B0}' => '\u{03C5}',
        '\u{038C}' | '\u{03CC}' => '\u{03BF}',
        '\u{038F}' | '\u{03CE}' => '\u{03C9}',
        '\u{03A2}' => '\u{03C2}',
        '\u{0130}' => 'i',
        _ => c.to_lowercase().next().unwrap_or(c),
    }
}

pub fn greek_lowercase(word: &str) -> Option<String> {
    Some(word.chars().map(greek_lower_char).collect())
}

const fn u(c: char) -> u16 {
    c as u16
}

fn ends_with(s: &[u16], len: usize, suf: &str) -> bool {
    let n = suf.encode_utf16().count();
    if n > len {
        return false;
    }
    s[len - n..len].iter().copied().eq(suf.encode_utf16())
}

fn eq_chars(s: &[u16], len: usize, target: &str) -> bool {
    s[..len].iter().copied().eq(target.encode_utf16())
}

fn in_set(s: &[u16], len: usize, set: &[&str]) -> bool {
    set.iter().any(|&w| eq_chars(s, len, w))
}

fn greek_ends_vowel(s: &[u16], len: usize) -> bool {
    len > 0
        && matches!(
            s[len - 1],
            0x03B1 | 0x03B5 | 0x03B7 | 0x03B9 | 0x03BF | 0x03C5 | 0x03C9
        )
}

fn greek_ends_vowel_no_y(s: &[u16], len: usize) -> bool {
    len > 0
        && matches!(
            s[len - 1],
            0x03B1 | 0x03B5 | 0x03B7 | 0x03B9 | 0x03BF | 0x03C9
        )
}

pub fn greek_stem(word: &str) -> Option<String> {
    let mut s: Vec<u16> = word.encode_utf16().collect();
    let orig_len = s.len();
    if orig_len < 4 {
        return None;
    }
    let mut len = orig_len;
    len = greek_rule0(&s, len);
    len = greek_rule1(&s, len);
    len = greek_rule2(&s, len);
    len = greek_rule3(&s, len);
    len = greek_rule4(&s, len);
    len = greek_rule5(&s, len);
    len = greek_rule6(&s, len);
    len = greek_rule7(&s, len);
    len = greek_rule8(&mut s, len);
    len = greek_rule9(&s, len);
    len = greek_rule10(&mut s, len);
    len = greek_rule11(&mut s, len);
    len = greek_rule12(&s, len);
    len = greek_rule13(&s, len);
    len = greek_rule14(&s, len);
    len = greek_rule15(&s, len);
    len = greek_rule16(&s, len);
    len = greek_rule17(&s, len);
    len = greek_rule18(&mut s, len);
    len = greek_rule19(&mut s, len);
    len = greek_rule20(&s, len);
    if len == orig_len {
        len = greek_rule21(&s, len);
    }
    len = greek_rule22(&s, len);
    s.truncate(len);
    Some(String::from_utf16_lossy(&s))
}

fn greek_rule0(s: &[u16], len: usize) -> usize {
    if len > 9 && (ends_with(s, len, "καθεστωτοσ") || ends_with(s, len, "καθεστωτων"))
    {
        return len - 4;
    }
    if len > 8 && (ends_with(s, len, "γεγονοτοσ") || ends_with(s, len, "γεγονοτων"))
    {
        return len - 4;
    }
    if len > 8 && ends_with(s, len, "καθεστωτα") {
        return len - 3;
    }
    if len > 7 && (ends_with(s, len, "τατογιου") || ends_with(s, len, "τατογιων")) {
        return len - 4;
    }
    if len > 7 && ends_with(s, len, "γεγονοτα") {
        return len - 3;
    }
    if len > 7 && ends_with(s, len, "καθεστωσ") {
        return len - 2;
    }
    if (len > 6 && ends_with(s, len, "σκαγιου"))
        || ends_with(s, len, "σκαγιων")
        || ends_with(s, len, "ολογιου")
        || ends_with(s, len, "ολογιων")
        || ends_with(s, len, "κρεατοσ")
        || ends_with(s, len, "κρεατων")
        || ends_with(s, len, "περατοσ")
        || ends_with(s, len, "περατων")
        || ends_with(s, len, "τερατοσ")
        || ends_with(s, len, "τερατων")
    {
        return len - 4;
    }
    if len > 6 && ends_with(s, len, "τατογια") {
        return len - 3;
    }
    if len > 6 && ends_with(s, len, "γεγονοσ") {
        return len - 2;
    }
    if len > 5
        && (ends_with(s, len, "φαγιου")
            || ends_with(s, len, "φαγιων")
            || ends_with(s, len, "σογιου")
            || ends_with(s, len, "σογιων"))
    {
        return len - 4;
    }
    if len > 5
        && (ends_with(s, len, "σκαγια")
            || ends_with(s, len, "ολογια")
            || ends_with(s, len, "κρεατα")
            || ends_with(s, len, "περατα")
            || ends_with(s, len, "τερατα"))
    {
        return len - 3;
    }
    if len > 4
        && (ends_with(s, len, "φαγια")
            || ends_with(s, len, "σογια")
            || ends_with(s, len, "φωτοσ")
            || ends_with(s, len, "φωτων"))
    {
        return len - 3;
    }
    if len > 4
        && (ends_with(s, len, "κρεασ") || ends_with(s, len, "περασ") || ends_with(s, len, "τερασ"))
    {
        return len - 2;
    }
    if len > 3 && ends_with(s, len, "φωτα") {
        return len - 2;
    }
    if len > 2 && ends_with(s, len, "φωσ") {
        return len - 1;
    }
    len
}

fn greek_rule1(s: &[u16], mut len: usize) -> usize {
    if len > 4 && (ends_with(s, len, "αδεσ") || ends_with(s, len, "αδων")) {
        len -= 4;
        if !(ends_with(s, len, "οκ")
            || ends_with(s, len, "μαμ")
            || ends_with(s, len, "μαν")
            || ends_with(s, len, "μπαμπ")
            || ends_with(s, len, "πατερ")
            || ends_with(s, len, "γιαγι")
            || ends_with(s, len, "νταντ")
            || ends_with(s, len, "κυρ")
            || ends_with(s, len, "θει")
            || ends_with(s, len, "πεθερ"))
        {
            len += 2;
        }
    }
    len
}

fn greek_rule2(s: &[u16], mut len: usize) -> usize {
    if len > 4 && (ends_with(s, len, "εδεσ") || ends_with(s, len, "εδων")) {
        len -= 4;
        if ends_with(s, len, "οπ")
            || ends_with(s, len, "ιπ")
            || ends_with(s, len, "εμπ")
            || ends_with(s, len, "υπ")
            || ends_with(s, len, "γηπ")
            || ends_with(s, len, "δαπ")
            || ends_with(s, len, "κρασπ")
            || ends_with(s, len, "μιλ")
        {
            len += 2;
        }
    }
    len
}

fn greek_rule3(s: &[u16], mut len: usize) -> usize {
    if len > 5 && (ends_with(s, len, "ουδεσ") || ends_with(s, len, "ουδων")) {
        len -= 5;
        if ends_with(s, len, "αρκ")
            || ends_with(s, len, "καλιακ")
            || ends_with(s, len, "πεταλ")
            || ends_with(s, len, "λιχ")
            || ends_with(s, len, "πλεξ")
            || ends_with(s, len, "σκ")
            || ends_with(s, len, "σ")
            || ends_with(s, len, "φλ")
            || ends_with(s, len, "φρ")
            || ends_with(s, len, "βελ")
            || ends_with(s, len, "λουλ")
            || ends_with(s, len, "χν")
            || ends_with(s, len, "σπ")
            || ends_with(s, len, "τραγ")
            || ends_with(s, len, "φε")
        {
            len += 3;
        }
    }
    len
}

fn greek_rule4(s: &[u16], mut len: usize) -> usize {
    const EXC4: &[&str] = &["θ", "δ", "ελ", "γαλ", "ν", "π", "ιδ", "παρ"];
    if len > 3 && (ends_with(s, len, "εωσ") || ends_with(s, len, "εων")) {
        len -= 3;
        if in_set(s, len, EXC4) {
            len += 1;
        }
    }
    len
}

fn greek_rule5(s: &[u16], mut len: usize) -> usize {
    if len > 2 && ends_with(s, len, "ια") {
        len -= 2;
        if greek_ends_vowel(s, len) {
            len += 1;
        }
    } else if len > 3 && (ends_with(s, len, "ιου") || ends_with(s, len, "ιων")) {
        len -= 3;
        if greek_ends_vowel(s, len) {
            len += 1;
        }
    }
    len
}

fn greek_rule6(s: &[u16], mut len: usize) -> usize {
    const EXC6: &[&str] = &[
        "αλ",
        "αδ",
        "ενδ",
        "αμαν",
        "αμμοχαλ",
        "ηθ",
        "ανηθ",
        "αντιδ",
        "φυσ",
        "βρωμ",
        "γερ",
        "εξωδ",
        "καλπ",
        "καλλιν",
        "καταδ",
        "μουλ",
        "μπαν",
        "μπαγιατ",
        "μπολ",
        "μποσ",
        "νιτ",
        "ξικ",
        "συνομηλ",
        "πετσ",
        "πιτσ",
        "πικαντ",
        "πλιατσ",
        "ποστελν",
        "πρωτοδ",
        "σερτ",
        "συναδ",
        "τσαμ",
        "υποδ",
        "φιλον",
        "φυλοδ",
        "χασ",
    ];
    let mut removed = false;
    if len > 3 && (ends_with(s, len, "ικα") || ends_with(s, len, "ικο")) {
        len -= 3;
        removed = true;
    } else if len > 4 && (ends_with(s, len, "ικου") || ends_with(s, len, "ικων")) {
        len -= 4;
        removed = true;
    }
    if removed && (greek_ends_vowel(s, len) || in_set(s, len, EXC6)) {
        len += 2;
    }
    len
}

fn greek_rule7(s: &[u16], mut len: usize) -> usize {
    const EXC7: &[&str] = &[
        "αναπ",
        "αποθ",
        "αποκ",
        "αποστ",
        "βουβ",
        "ξεθ",
        "ουλ",
        "πεθ",
        "πικρ",
        "ποτ",
        "σιχ",
        "χ",
    ];
    if len == 5 && ends_with(s, len, "αγαμε") {
        return len - 1;
    }
    if len > 7 && ends_with(s, len, "ηθηκαμε") {
        len -= 7;
    } else if len > 6 && ends_with(s, len, "ουσαμε") {
        len -= 6;
    } else if len > 5
        && (ends_with(s, len, "αγαμε") || ends_with(s, len, "ησαμε") || ends_with(s, len, "ηκαμε"))
    {
        len -= 5;
    }
    if len > 3 && ends_with(s, len, "αμε") {
        len -= 3;
        if in_set(s, len, EXC7) {
            len += 2;
        }
    }
    len
}

fn greek_rule8(s: &mut [u16], mut len: usize) -> usize {
    const EXC8A: &[&str] = &["τρ", "τσ"];
    const EXC8B: &[&str] = &[
        "βετερ",
        "βουλκ",
        "βραχμ",
        "γ",
        "δραδουμ",
        "θ",
        "καλπουζ",
        "καστελ",
        "κορμορ",
        "λαοπλ",
        "μωαμεθ",
        "μ",
        "μουσουλμ",
        "ν",
        "ουλ",
        "π",
        "πελεκ",
        "πλ",
        "πολισ",
        "πορτολ",
        "σαρακατσ",
        "σουλτ",
        "τσαρλατ",
        "ορφ",
        "τσιγγ",
        "τσοπ",
        "φωτοστεφ",
        "χ",
        "ψυχοπλ",
        "αγ",
        "γαλ",
        "γερ",
        "δεκ",
        "διπλ",
        "αμερικαν",
        "ουρ",
        "πιθ",
        "πουριτ",
        "σ",
        "ζωντ",
        "ικ",
        "καστ",
        "κοπ",
        "λιχ",
        "λουθηρ",
        "μαιντ",
        "μελ",
        "σιγ",
        "σπ",
        "στεγ",
        "τραγ",
        "τσαγ",
        "φ",
        "ερ",
        "αδαπ",
        "αθιγγ",
        "αμηχ",
        "ανικ",
        "ανοργ",
        "απηγ",
        "απιθ",
        "ατσιγγ",
        "βασ",
        "βασκ",
        "βαθυγαλ",
        "βιομηχ",
        "βραχυκ",
        "διατ",
        "διαφ",
        "ενοργ",
        "θυσ",
        "καπνοβιομηχ",
        "καταγαλ",
        "κλιβ",
        "κοιλαρφ",
        "λιβ",
        "μεγλοβιομηχ",
        "μικροβιομηχ",
        "νταβ",
        "ξηροκλιβ",
        "ολιγοδαμ",
        "ολογαλ",
        "πενταρφ",
        "περηφ",
        "περιτρ",
        "πλατ",
        "πολυδαπ",
        "πολυμηχ",
        "στεφ",
        "ταβ",
        "τετ",
        "υπερηφ",
        "υποκοπ",
        "χαμηλοδαπ",
        "ψηλοταβ",
    ];
    let mut removed = false;
    if len > 8 && ends_with(s, len, "ιουντανε") {
        len -= 8;
        removed = true;
    } else if (len > 7 && ends_with(s, len, "ιοντανε"))
        || ends_with(s, len, "ουντανε")
        || ends_with(s, len, "ηθηκανε")
    {
        len -= 7;
        removed = true;
    } else if (len > 6 && ends_with(s, len, "ιοτανε"))
        || ends_with(s, len, "οντανε")
        || ends_with(s, len, "ουσανε")
    {
        len -= 6;
        removed = true;
    } else if (len > 5 && ends_with(s, len, "αγανε"))
        || ends_with(s, len, "ησανε")
        || ends_with(s, len, "οτανε")
        || ends_with(s, len, "ηκανε")
    {
        len -= 5;
        removed = true;
    }
    if removed && in_set(s, len, EXC8A) {
        len += 4;
        s[len - 4] = u('α');
        s[len - 3] = u('γ');
        s[len - 2] = u('α');
        s[len - 1] = u('ν');
    }
    if len > 3 && ends_with(s, len, "ανε") {
        len -= 3;
        if greek_ends_vowel_no_y(s, len) || in_set(s, len, EXC8B) {
            len += 2;
        }
    }
    len
}

fn greek_rule9(s: &[u16], mut len: usize) -> usize {
    const EXC9: &[&str] = &[
        "αβαρ",
        "βεν",
        "εναρ",
        "αβρ",
        "αδ",
        "αθ",
        "αν",
        "απλ",
        "βαρον",
        "ντρ",
        "σκ",
        "κοπ",
        "μπορ",
        "νιφ",
        "παγ",
        "παρακαλ",
        "σερπ",
        "σκελ",
        "συρφ",
        "τοκ",
        "υ",
        "δ",
        "εμ",
        "θαρρ",
        "θ",
    ];
    if len > 5 && ends_with(s, len, "ησετε") {
        len -= 5;
    }
    if len > 3 && ends_with(s, len, "ετε") {
        len -= 3;
        if in_set(s, len, EXC9)
            || greek_ends_vowel_no_y(s, len)
            || ends_with(s, len, "οδ")
            || ends_with(s, len, "αιρ")
            || ends_with(s, len, "φορ")
            || ends_with(s, len, "ταθ")
            || ends_with(s, len, "διαθ")
            || ends_with(s, len, "σχ")
            || ends_with(s, len, "ενδ")
            || ends_with(s, len, "ευρ")
            || ends_with(s, len, "τιθ")
            || ends_with(s, len, "υπερθ")
            || ends_with(s, len, "ραθ")
            || ends_with(s, len, "ενθ")
            || ends_with(s, len, "ροθ")
            || ends_with(s, len, "σθ")
            || ends_with(s, len, "πυρ")
            || ends_with(s, len, "αιν")
            || ends_with(s, len, "συνδ")
            || ends_with(s, len, "συν")
            || ends_with(s, len, "συνθ")
            || ends_with(s, len, "χωρ")
            || ends_with(s, len, "πον")
            || ends_with(s, len, "βρ")
            || ends_with(s, len, "καθ")
            || ends_with(s, len, "ευθ")
            || ends_with(s, len, "εκθ")
            || ends_with(s, len, "νετ")
            || ends_with(s, len, "ρον")
            || ends_with(s, len, "αρκ")
            || ends_with(s, len, "βαρ")
            || ends_with(s, len, "βολ")
            || ends_with(s, len, "ωφελ")
        {
            len += 2;
        }
    }
    len
}

fn greek_rule10(s: &mut [u16], mut len: usize) -> usize {
    if len > 5 && (ends_with(s, len, "οντασ") || ends_with(s, len, "ωντασ")) {
        len -= 5;
        if len == 3 && ends_with(s, len, "αρχ") {
            len += 3;
            s[len - 3] = u('ο');
        }
        if ends_with(s, len, "κρε") {
            len += 3;
            s[len - 3] = u('ω');
        }
    }
    len
}

fn greek_rule11(s: &mut [u16], mut len: usize) -> usize {
    if len > 6 && ends_with(s, len, "ομαστε") {
        len -= 6;
        if len == 2 && ends_with(s, len, "ον") {
            len += 5;
        }
    } else if len > 7 && ends_with(s, len, "ιομαστε") {
        len -= 7;
        if len == 2 && ends_with(s, len, "ον") {
            len += 5;
            s[len - 5] = u('ο');
            s[len - 4] = u('μ');
            s[len - 3] = u('α');
            s[len - 2] = u('σ');
            s[len - 1] = u('τ');
        }
    }
    len
}

fn greek_rule12(s: &[u16], mut len: usize) -> usize {
    const EXC12A: &[&str] = &["π", "απ", "συμπ", "ασυμπ", "ακαταπ", "αμεταμφ"];
    const EXC12B: &[&str] = &["αλ", "αρ", "εκτελ", "ζ", "μ", "ξ", "παρακαλ", "προ", "νισ"];
    if len > 5 && ends_with(s, len, "ιεστε") {
        len -= 5;
        if in_set(s, len, EXC12A) {
            len += 4;
        }
    }
    if len > 4 && ends_with(s, len, "εστε") {
        len -= 4;
        if in_set(s, len, EXC12B) {
            len += 3;
        }
    }
    len
}

fn greek_rule13(s: &[u16], mut len: usize) -> usize {
    const EXC13: &[&str] = &["διαθ", "θ", "παρακαταθ", "προσθ", "συνθ"];
    if len > 6 && ends_with(s, len, "ηθηκεσ") {
        len -= 6;
    } else if len > 5 && (ends_with(s, len, "ηθηκα") || ends_with(s, len, "ηθηκε")) {
        len -= 5;
    }
    let mut removed = false;
    if len > 4 && ends_with(s, len, "ηκεσ") {
        len -= 4;
        removed = true;
    } else if len > 3 && (ends_with(s, len, "ηκα") || ends_with(s, len, "ηκε")) {
        len -= 3;
        removed = true;
    }
    if removed
        && (in_set(s, len, EXC13)
            || ends_with(s, len, "σκωλ")
            || ends_with(s, len, "σκουλ")
            || ends_with(s, len, "ναρθ")
            || ends_with(s, len, "σφ")
            || ends_with(s, len, "οθ")
            || ends_with(s, len, "πιθ"))
    {
        len += 2;
    }
    len
}

fn greek_rule14(s: &[u16], mut len: usize) -> usize {
    const EXC14: &[&str] = &[
        "φαρμακ",
        "χαδ",
        "αγκ",
        "αναρρ",
        "βρομ",
        "εκλιπ",
        "λαμπιδ",
        "λεχ",
        "μ",
        "πατ",
        "ρ",
        "λ",
        "μεδ",
        "μεσαζ",
        "υποτειν",
        "αμ",
        "αιθ",
        "ανηκ",
        "δεσποζ",
        "ενδιαφερ",
        "δε",
        "δευτερευ",
        "καθαρευ",
        "πλε",
        "τσα",
    ];
    let mut removed = false;
    if len > 5 && ends_with(s, len, "ουσεσ") {
        len -= 5;
        removed = true;
    } else if len > 4 && (ends_with(s, len, "ουσα") || ends_with(s, len, "ουσε")) {
        len -= 4;
        removed = true;
    }
    if removed
        && (in_set(s, len, EXC14)
            || greek_ends_vowel(s, len)
            || ends_with(s, len, "ποδαρ")
            || ends_with(s, len, "βλεπ")
            || ends_with(s, len, "πανταχ")
            || ends_with(s, len, "φρυδ")
            || ends_with(s, len, "μαντιλ")
            || ends_with(s, len, "μαλλ")
            || ends_with(s, len, "κυματ")
            || ends_with(s, len, "λαχ")
            || ends_with(s, len, "ληγ")
            || ends_with(s, len, "φαγ")
            || ends_with(s, len, "ομ")
            || ends_with(s, len, "πρωτ"))
    {
        len += 3;
    }
    len
}

fn greek_rule15(s: &[u16], mut len: usize) -> usize {
    const EXC15A: &[&str] = &[
        "αβαστ",
        "πολυφ",
        "αδηφ",
        "παμφ",
        "ρ",
        "ασπ",
        "αφ",
        "αμαλ",
        "αμαλλι",
        "ανυστ",
        "απερ",
        "ασπαρ",
        "αχαρ",
        "δερβεν",
        "δροσοπ",
        "ξεφ",
        "νεοπ",
        "νομοτ",
        "ολοπ",
        "ομοτ",
        "προστ",
        "προσωποπ",
        "συμπ",
        "συντ",
        "τ",
        "υποτ",
        "χαρ",
        "αειπ",
        "αιμοστ",
        "ανυπ",
        "αποτ",
        "αρτιπ",
        "διατ",
        "εν",
        "επιτ",
        "κροκαλοπ",
        "σιδηροπ",
        "λ",
        "ναυ",
        "ουλαμ",
        "ουρ",
        "π",
        "τρ",
        "μ",
    ];
    const EXC15B: &[&str] = &["ψοφ", "ναυλοχ"];
    let mut removed = false;
    if len > 4 && ends_with(s, len, "αγεσ") {
        len -= 4;
        removed = true;
    } else if len > 3 && (ends_with(s, len, "αγα") || ends_with(s, len, "αγε")) {
        len -= 3;
        removed = true;
    }
    if removed {
        let cond1 = in_set(s, len, EXC15A)
            || ends_with(s, len, "οφ")
            || ends_with(s, len, "πελ")
            || ends_with(s, len, "χορτ")
            || ends_with(s, len, "λλ")
            || ends_with(s, len, "σφ")
            || ends_with(s, len, "ρπ")
            || ends_with(s, len, "φρ")
            || ends_with(s, len, "πρ")
            || ends_with(s, len, "λοχ")
            || ends_with(s, len, "σμην");
        let cond2 = in_set(s, len, EXC15B) || ends_with(s, len, "κολλ");
        if cond1 && !cond2 {
            len += 2;
        }
    }
    len
}

fn greek_rule16(s: &[u16], mut len: usize) -> usize {
    const EXC16: &[&str] = &["ν", "χερσον", "δωδεκαν", "ερημον", "μεγαλον", "επταν"];
    let mut removed = false;
    if len > 4 && ends_with(s, len, "ησου") {
        len -= 4;
        removed = true;
    } else if len > 3 && (ends_with(s, len, "ησε") || ends_with(s, len, "ησα")) {
        len -= 3;
        removed = true;
    }
    if removed && in_set(s, len, EXC16) {
        len += 2;
    }
    len
}

fn greek_rule17(s: &[u16], mut len: usize) -> usize {
    const EXC17: &[&str] = &[
        "ασβ",
        "σβ",
        "αχρ",
        "χρ",
        "απλ",
        "αειμν",
        "δυσχρ",
        "ευχρ",
        "κοινοχρ",
        "παλιμψ",
    ];
    if len > 4 && ends_with(s, len, "ηστε") {
        len -= 4;
        if in_set(s, len, EXC17) {
            len += 3;
        }
    }
    len
}

fn greek_rule18(s: &mut [u16], mut len: usize) -> usize {
    const EXC18: &[&str] = &["ν", "ρ", "σπι", "στραβομουτσ", "κακομουτσ", "εξων"];
    let mut removed = false;
    if len > 6 && (ends_with(s, len, "ησουνε") || ends_with(s, len, "ηθουνε")) {
        len -= 6;
        removed = true;
    } else if len > 4 && ends_with(s, len, "ουνε") {
        len -= 4;
        removed = true;
    }
    if removed && in_set(s, len, EXC18) {
        len += 3;
        s[len - 3] = u('ο');
        s[len - 2] = u('υ');
        s[len - 1] = u('ν');
    }
    len
}

fn greek_rule19(s: &mut [u16], mut len: usize) -> usize {
    const EXC19: &[&str] = &["παρασουσ", "φ", "χ", "ωριοπλ", "αζ", "αλλοσουσ", "ασουσ"];
    let mut removed = false;
    if len > 6 && (ends_with(s, len, "ησουμε") || ends_with(s, len, "ηθουμε")) {
        len -= 6;
        removed = true;
    } else if len > 4 && ends_with(s, len, "ουμε") {
        len -= 4;
        removed = true;
    }
    if removed && in_set(s, len, EXC19) {
        len += 3;
        s[len - 3] = u('ο');
        s[len - 2] = u('υ');
        s[len - 1] = u('μ');
    }
    len
}

fn greek_rule20(s: &[u16], mut len: usize) -> usize {
    if len > 5 && (ends_with(s, len, "ματων") || ends_with(s, len, "ματοσ")) {
        len -= 3;
    } else if len > 4 && ends_with(s, len, "ματα") {
        len -= 2;
    }
    len
}

fn greek_rule21(s: &[u16], len: usize) -> usize {
    if len > 9 && ends_with(s, len, "ιοντουσαν") {
        return len - 9;
    }
    if len > 8
        && (ends_with(s, len, "ιομασταν")
            || ends_with(s, len, "ιοσασταν")
            || ends_with(s, len, "ιουμαστε")
            || ends_with(s, len, "οντουσαν"))
    {
        return len - 8;
    }
    if len > 7
        && (ends_with(s, len, "ιεμαστε")
            || ends_with(s, len, "ιεσαστε")
            || ends_with(s, len, "ιομουνα")
            || ends_with(s, len, "ιοσαστε")
            || ends_with(s, len, "ιοσουνα")
            || ends_with(s, len, "ιουνται")
            || ends_with(s, len, "ιουνταν")
            || ends_with(s, len, "ηθηκατε")
            || ends_with(s, len, "ομασταν")
            || ends_with(s, len, "οσασταν")
            || ends_with(s, len, "ουμαστε"))
    {
        return len - 7;
    }
    if len > 6
        && (ends_with(s, len, "ιομουν")
            || ends_with(s, len, "ιονταν")
            || ends_with(s, len, "ιοσουν")
            || ends_with(s, len, "ηθειτε")
            || ends_with(s, len, "ηθηκαν")
            || ends_with(s, len, "ομουνα")
            || ends_with(s, len, "οσαστε")
            || ends_with(s, len, "οσουνα")
            || ends_with(s, len, "ουνται")
            || ends_with(s, len, "ουνταν")
            || ends_with(s, len, "ουσατε"))
    {
        return len - 6;
    }
    if len > 5
        && (ends_with(s, len, "αγατε")
            || ends_with(s, len, "ιεμαι")
            || ends_with(s, len, "ιεται")
            || ends_with(s, len, "ιεσαι")
            || ends_with(s, len, "ιοταν")
            || ends_with(s, len, "ιουμα")
            || ends_with(s, len, "ηθεισ")
            || ends_with(s, len, "ηθουν")
            || ends_with(s, len, "ηκατε")
            || ends_with(s, len, "ησατε")
            || ends_with(s, len, "ησουν")
            || ends_with(s, len, "ομουν")
            || ends_with(s, len, "ονται")
            || ends_with(s, len, "ονταν")
            || ends_with(s, len, "οσουν")
            || ends_with(s, len, "ουμαι")
            || ends_with(s, len, "ουσαν"))
    {
        return len - 5;
    }
    if len > 4
        && (ends_with(s, len, "αγαν")
            || ends_with(s, len, "αμαι")
            || ends_with(s, len, "ασαι")
            || ends_with(s, len, "αται")
            || ends_with(s, len, "ειτε")
            || ends_with(s, len, "εσαι")
            || ends_with(s, len, "εται")
            || ends_with(s, len, "ηδεσ")
            || ends_with(s, len, "ηδων")
            || ends_with(s, len, "ηθει")
            || ends_with(s, len, "ηκαν")
            || ends_with(s, len, "ησαν")
            || ends_with(s, len, "ησει")
            || ends_with(s, len, "ησεσ")
            || ends_with(s, len, "ομαι")
            || ends_with(s, len, "οταν"))
    {
        return len - 4;
    }
    if len > 3
        && (ends_with(s, len, "αει")
            || ends_with(s, len, "εισ")
            || ends_with(s, len, "ηθω")
            || ends_with(s, len, "ησω")
            || ends_with(s, len, "ουν")
            || ends_with(s, len, "ουσ"))
    {
        return len - 3;
    }
    if len > 2
        && (ends_with(s, len, "αν")
            || ends_with(s, len, "ασ")
            || ends_with(s, len, "αω")
            || ends_with(s, len, "ει")
            || ends_with(s, len, "εσ")
            || ends_with(s, len, "ησ")
            || ends_with(s, len, "οι")
            || ends_with(s, len, "οσ")
            || ends_with(s, len, "ου")
            || ends_with(s, len, "υσ")
            || ends_with(s, len, "ων"))
    {
        return len - 2;
    }
    if len > 1 && greek_ends_vowel(s, len) {
        return len - 1;
    }
    len
}

fn greek_rule22(s: &[u16], len: usize) -> usize {
    if ends_with(s, len, "εστερ") || ends_with(s, len, "εστατ") {
        return len - 5;
    }
    if ends_with(s, len, "οτερ")
        || ends_with(s, len, "οτατ")
        || ends_with(s, len, "υτερ")
        || ends_with(s, len, "υτατ")
        || ends_with(s, len, "ωτερ")
        || ends_with(s, len, "ωτατ")
    {
        return len - 4;
    }
    len
}

// ------------------------------------------------------------------ Indic & Hindi

const DEVANAGARI: u16 = 1;
const BENGALI: u16 = 2;
const GURMUKHI: u16 = 4;
const GUJARATI: u16 = 8;
const ORIYA: u16 = 16;
const TAMIL: u16 = 32;
const TELUGU: u16 = 64;
const KANNADA: u16 = 128;
const MALAYALAM: u16 = 256;

fn indic_script(c: char) -> Option<(u16, u32)> {
    let u = c as u32;
    match u {
        0x0900..=0x097F => Some((DEVANAGARI, 0x0900)),
        0x0980..=0x09FF => Some((BENGALI, 0x0980)),
        0x0A00..=0x0A7F => Some((GURMUKHI, 0x0A00)),
        0x0A80..=0x0AFF => Some((GUJARATI, 0x0A80)),
        0x0B00..=0x0B7F => Some((ORIYA, 0x0B00)),
        0x0B80..=0x0BFF => Some((TAMIL, 0x0B80)),
        0x0C00..=0x0C7F => Some((TELUGU, 0x0C00)),
        0x0C80..=0x0CFF => Some((KANNADA, 0x0C80)),
        0x0D00..=0x0D7F => Some((MALAYALAM, 0x0D00)),
        _ => None,
    }
}

/// `[ch0, ch1, ch2 (-1 for 2-char, 0xFF for ZWJ), result, script_flags]`
const INDIC_DECOMPOSITIONS: &[[i16; 5]] = &[
    [0x05, 0x3E, 0x45, 0x11, (DEVANAGARI | GUJARATI) as i16],
    [0x05, 0x3E, 0x46, 0x12, DEVANAGARI as i16],
    [0x05, 0x3E, 0x47, 0x13, (DEVANAGARI | GUJARATI) as i16],
    [0x05, 0x3E, 0x48, 0x14, (DEVANAGARI | GUJARATI) as i16],
    [
        0x05,
        0x3E,
        -1,
        0x06,
        (DEVANAGARI | BENGALI | GURMUKHI | GUJARATI | ORIYA) as i16,
    ],
    [0x05, 0x45, -1, 0x72, DEVANAGARI as i16],
    [0x05, 0x45, -1, 0x0D, GUJARATI as i16],
    [0x05, 0x46, -1, 0x04, DEVANAGARI as i16],
    [0x05, 0x47, -1, 0x0F, GUJARATI as i16],
    [0x05, 0x48, -1, 0x10, (GURMUKHI | GUJARATI) as i16],
    [0x05, 0x49, -1, 0x11, (DEVANAGARI | GUJARATI) as i16],
    [0x05, 0x4A, -1, 0x12, DEVANAGARI as i16],
    [0x05, 0x4B, -1, 0x13, (DEVANAGARI | GUJARATI) as i16],
    [
        0x05,
        0x4C,
        -1,
        0x14,
        (DEVANAGARI | GURMUKHI | GUJARATI) as i16,
    ],
    [0x06, 0x45, -1, 0x11, (DEVANAGARI | GUJARATI) as i16],
    [0x06, 0x46, -1, 0x12, DEVANAGARI as i16],
    [0x06, 0x47, -1, 0x13, (DEVANAGARI | GUJARATI) as i16],
    [0x06, 0x48, -1, 0x14, (DEVANAGARI | GUJARATI) as i16],
    [0x07, 0x57, -1, 0x08, MALAYALAM as i16],
    [0x09, 0x41, -1, 0x0A, DEVANAGARI as i16],
    [0x09, 0x57, -1, 0x0A, (TAMIL | MALAYALAM) as i16],
    [0x0E, 0x46, -1, 0x10, MALAYALAM as i16],
    [0x0F, 0x45, -1, 0x0D, DEVANAGARI as i16],
    [0x0F, 0x46, -1, 0x0E, DEVANAGARI as i16],
    [0x0F, 0x47, -1, 0x10, DEVANAGARI as i16],
    [0x0F, 0x57, -1, 0x10, ORIYA as i16],
    [0x12, 0x3E, -1, 0x13, MALAYALAM as i16],
    [0x12, 0x4C, -1, 0x14, (TELUGU | KANNADA) as i16],
    [0x12, 0x55, -1, 0x13, TELUGU as i16],
    [0x12, 0x57, -1, 0x14, (TAMIL | MALAYALAM) as i16],
    [0x13, 0x57, -1, 0x14, ORIYA as i16],
    [0x15, 0x3C, -1, 0x58, DEVANAGARI as i16],
    [0x16, 0x3C, -1, 0x59, (DEVANAGARI | GURMUKHI) as i16],
    [0x17, 0x3C, -1, 0x5A, (DEVANAGARI | GURMUKHI) as i16],
    [0x1C, 0x3C, -1, 0x5B, (DEVANAGARI | GURMUKHI) as i16],
    [0x21, 0x3C, -1, 0x5C, (DEVANAGARI | BENGALI | ORIYA) as i16],
    [0x22, 0x3C, -1, 0x5D, (DEVANAGARI | BENGALI | ORIYA) as i16],
    [0x23, 0x4D, 0xFF, 0x7A, MALAYALAM as i16],
    [0x24, 0x4D, 0xFF, 0x4E, BENGALI as i16],
    [0x28, 0x3C, -1, 0x29, DEVANAGARI as i16],
    [0x28, 0x4D, 0xFF, 0x7B, MALAYALAM as i16],
    [0x2B, 0x3C, -1, 0x5E, (DEVANAGARI | GURMUKHI) as i16],
    [0x2F, 0x3C, -1, 0x5F, (DEVANAGARI | BENGALI) as i16],
    [0x2C, 0x41, 0x41, 0x0B, TELUGU as i16],
    [0x30, 0x3C, -1, 0x31, DEVANAGARI as i16],
    [0x30, 0x4D, 0xFF, 0x7C, MALAYALAM as i16],
    [0x32, 0x4D, 0xFF, 0x7D, MALAYALAM as i16],
    [0x33, 0x3C, -1, 0x34, DEVANAGARI as i16],
    [0x33, 0x4D, 0xFF, 0x7E, MALAYALAM as i16],
    [0x35, 0x41, -1, 0x2E, TELUGU as i16],
    [0x3E, 0x45, -1, 0x49, (DEVANAGARI | GUJARATI) as i16],
    [0x3E, 0x46, -1, 0x4A, DEVANAGARI as i16],
    [0x3E, 0x47, -1, 0x4B, (DEVANAGARI | GUJARATI) as i16],
    [0x3E, 0x48, -1, 0x4C, (DEVANAGARI | GUJARATI) as i16],
    [0x3F, 0x55, -1, 0x40, KANNADA as i16],
    [0x41, 0x41, -1, 0x42, GURMUKHI as i16],
    [0x46, 0x3E, -1, 0x4A, (TAMIL | MALAYALAM) as i16],
    [0x46, 0x42, 0x55, 0x4B, KANNADA as i16],
    [0x46, 0x42, -1, 0x4A, KANNADA as i16],
    [0x46, 0x46, -1, 0x48, MALAYALAM as i16],
    [0x46, 0x55, -1, 0x47, (TELUGU | KANNADA) as i16],
    [0x46, 0x56, -1, 0x48, (TELUGU | KANNADA) as i16],
    [0x46, 0x57, -1, 0x4C, (TAMIL | MALAYALAM) as i16],
    [
        0x47,
        0x3E,
        -1,
        0x4B,
        (BENGALI | ORIYA | TAMIL | MALAYALAM) as i16,
    ],
    [0x47, 0x57, -1, 0x4C, (BENGALI | ORIYA) as i16],
    [0x4A, 0x55, -1, 0x4B, KANNADA as i16],
    [0x72, 0x3F, -1, 0x07, GURMUKHI as i16],
    [0x72, 0x40, -1, 0x08, GURMUKHI as i16],
    [0x72, 0x47, -1, 0x0F, GURMUKHI as i16],
    [0x73, 0x41, -1, 0x09, GURMUKHI as i16],
    [0x73, 0x42, -1, 0x0A, GURMUKHI as i16],
    [0x73, 0x4B, -1, 0x13, GURMUKHI as i16],
];

pub fn indic_normalize_str(word: &str) -> String {
    let mut s: Vec<char> = word.chars().collect();
    let mut i = 0;
    while i < s.len() {
        if let Some((flag, base)) = indic_script(s[i])
            && i + 1 < s.len()
            && indic_script(s[i + 1]).is_some_and(|(f1, _)| f1 == flag)
        {
            let ch0 = (s[i] as u32 - base) as i16;
            let ch1 = (s[i + 1] as u32 - base) as i16;
            let ch2 = if i + 2 < s.len() {
                if s[i + 2] == '\u{200D}' {
                    0xFF
                } else if indic_script(s[i + 2]).is_some_and(|(f2, _)| f2 == flag) {
                    (s[i + 2] as u32 - base) as i16
                } else {
                    -1
                }
            } else {
                -1
            };
            for row in INDIC_DECOMPOSITIONS {
                if row[0] == ch0
                    && ((row[4] as u16) & flag) != 0
                    && row[1] == ch1
                    && (row[2] < 0 || row[2] == ch2)
                {
                    s[i] = char::from_u32(base + row[3] as u32).unwrap();
                    s.remove(i + 1);
                    if row[2] >= 0 {
                        s.remove(i + 1);
                    }
                    break;
                }
            }
        }
        i += 1;
    }
    s.into_iter().collect()
}

pub fn hindi_normalize_str(word: &str) -> String {
    let mut s: Vec<char> = word.chars().collect();
    let mut i = 0;
    while i < s.len() {
        match s[i] {
            '\u{0928}' => {
                if i + 1 < s.len() && s[i + 1] == '\u{094D}' {
                    s[i] = '\u{0902}';
                    s.remove(i + 1);
                }
            }
            '\u{0901}' => s[i] = '\u{0902}',
            '\u{093C}' | '\u{200D}' | '\u{200C}' | '\u{094D}' => {
                s.remove(i);
                continue;
            }
            '\u{0929}' => s[i] = '\u{0928}',
            '\u{0931}' => s[i] = '\u{0930}',
            '\u{0934}' => s[i] = '\u{0933}',
            '\u{0958}' => s[i] = '\u{0915}',
            '\u{0959}' => s[i] = '\u{0916}',
            '\u{095A}' => s[i] = '\u{0917}',
            '\u{095B}' => s[i] = '\u{091C}',
            '\u{095C}' => s[i] = '\u{0921}',
            '\u{095D}' => s[i] = '\u{0922}',
            '\u{095E}' => s[i] = '\u{092B}',
            '\u{095F}' => s[i] = '\u{092F}',
            '\u{0945}' | '\u{0946}' | '\u{0948}' => s[i] = '\u{0947}',
            '\u{0949}' | '\u{094A}' | '\u{094C}' => s[i] = '\u{094B}',
            '\u{090D}' | '\u{090E}' | '\u{0910}' => s[i] = '\u{090F}',
            '\u{0911}' | '\u{0912}' | '\u{0914}' => s[i] = '\u{0913}',
            '\u{0972}' | '\u{0906}' => s[i] = '\u{0905}',
            '\u{0908}' => s[i] = '\u{0907}',
            '\u{090A}' => s[i] = '\u{0909}',
            '\u{0960}' => s[i] = '\u{090B}',
            '\u{0961}' => s[i] = '\u{090C}',
            '\u{0940}' => s[i] = '\u{093F}',
            '\u{0942}' => s[i] = '\u{0941}',
            '\u{0944}' => s[i] = '\u{0943}',
            '\u{0963}' => s[i] = '\u{0962}',
            _ => {}
        }
        i += 1;
    }
    s.into_iter().collect()
}

pub fn indic_hindi_normalize(word: &str) -> Option<String> {
    Some(hindi_normalize_str(&indic_normalize_str(word)))
}

pub fn hindi_stem(word: &str) -> Option<String> {
    let mut s: Vec<u16> = word.encode_utf16().collect();
    let len = s.len();
    let cut = if len > 6
        && (ends_with(&s, len, "ाएंगी")
            || ends_with(&s, len, "ाएंगे")
            || ends_with(&s, len, "ाऊंगी")
            || ends_with(&s, len, "ाऊंगा")
            || ends_with(&s, len, "ाइयाँ")
            || ends_with(&s, len, "ाइयों")
            || ends_with(&s, len, "ाइयां"))
    {
        len - 5
    } else if len > 5
        && (ends_with(&s, len, "ाएगी")
            || ends_with(&s, len, "ाएगा")
            || ends_with(&s, len, "ाओगी")
            || ends_with(&s, len, "ाओगे")
            || ends_with(&s, len, "एंगी")
            || ends_with(&s, len, "ेंगी")
            || ends_with(&s, len, "एंगे")
            || ends_with(&s, len, "ेंगे")
            || ends_with(&s, len, "ूंगी")
            || ends_with(&s, len, "ूंगा")
            || ends_with(&s, len, "ातीं")
            || ends_with(&s, len, "नाओं")
            || ends_with(&s, len, "नाएं")
            || ends_with(&s, len, "ताओं")
            || ends_with(&s, len, "ताएं")
            || ends_with(&s, len, "ियाँ")
            || ends_with(&s, len, "ियों")
            || ends_with(&s, len, "ियां"))
    {
        len - 4
    } else if len > 4
        && (ends_with(&s, len, "ाकर")
            || ends_with(&s, len, "ाइए")
            || ends_with(&s, len, "ाईं")
            || ends_with(&s, len, "ाया")
            || ends_with(&s, len, "ेगी")
            || ends_with(&s, len, "ेगा")
            || ends_with(&s, len, "ोगी")
            || ends_with(&s, len, "ोगे")
            || ends_with(&s, len, "ाने")
            || ends_with(&s, len, "ाना")
            || ends_with(&s, len, "ाते")
            || ends_with(&s, len, "ाती")
            || ends_with(&s, len, "ाता")
            || ends_with(&s, len, "तीं")
            || ends_with(&s, len, "ाओं")
            || ends_with(&s, len, "ाएं")
            || ends_with(&s, len, "ुओं")
            || ends_with(&s, len, "ुएं")
            || ends_with(&s, len, "ुआं"))
    {
        len - 3
    } else if len > 3
        && (ends_with(&s, len, "कर")
            || ends_with(&s, len, "ाओ")
            || ends_with(&s, len, "िए")
            || ends_with(&s, len, "ाई")
            || ends_with(&s, len, "ाए")
            || ends_with(&s, len, "ने")
            || ends_with(&s, len, "नी")
            || ends_with(&s, len, "ना")
            || ends_with(&s, len, "ते")
            || ends_with(&s, len, "ीं")
            || ends_with(&s, len, "ती")
            || ends_with(&s, len, "ता")
            || ends_with(&s, len, "ाँ")
            || ends_with(&s, len, "ां")
            || ends_with(&s, len, "ों")
            || ends_with(&s, len, "ें"))
    {
        len - 2
    } else if len > 2
        && (ends_with(&s, len, "ो")
            || ends_with(&s, len, "े")
            || ends_with(&s, len, "ू")
            || ends_with(&s, len, "ु")
            || ends_with(&s, len, "ी")
            || ends_with(&s, len, "ि")
            || ends_with(&s, len, "ा"))
    {
        len - 1
    } else {
        return None;
    };
    s.truncate(cut);
    Some(String::from_utf16_lossy(&s))
}

// ------------------------------------------------------------------ Bulgarian

pub fn bulgarian_stem(word: &str) -> Option<String> {
    let mut s: Vec<u16> = word.encode_utf16().collect();
    let mut len = s.len();
    if len < 4 {
        return None;
    }
    if len > 5 && ends_with(&s, len, "ища") {
        s.truncate(len - 3);
        return Some(String::from_utf16_lossy(&s));
    }
    // removeArticle
    if len > 6 && ends_with(&s, len, "ият") {
        len -= 3;
    } else if (len > 5
        && (ends_with(&s, len, "ът")
            || ends_with(&s, len, "то")
            || ends_with(&s, len, "те")
            || ends_with(&s, len, "та")
            || ends_with(&s, len, "ия")))
        || (len > 4 && ends_with(&s, len, "ят"))
    {
        len -= 2;
    }
    // removePlural
    if len > 6 && (ends_with(&s, len, "овци") || ends_with(&s, len, "ове")) {
        len -= 3;
    } else if len > 6 && ends_with(&s, len, "еве") {
        s[len - 3] = u('й');
        len -= 2;
    } else if len > 5 && ends_with(&s, len, "ища") {
        len -= 3;
    } else if len > 5 && ends_with(&s, len, "та") {
        len -= 2;
    } else if len > 5 && ends_with(&s, len, "ци") {
        s[len - 2] = u('к');
        len -= 1;
    } else if len > 5 && ends_with(&s, len, "зи") {
        s[len - 2] = u('г');
        len -= 1;
    } else if len > 5 && s[len - 3] == u('е') && s[len - 1] == u('и') {
        s[len - 3] = u('я');
        len -= 1;
    } else if len > 4 && ends_with(&s, len, "си") {
        s[len - 2] = u('х');
        len -= 1;
    } else if len > 4 && ends_with(&s, len, "и") {
        len -= 1;
    }

    if len > 3 {
        if ends_with(&s, len, "я") {
            len -= 1;
        }
        if ends_with(&s, len, "а") || ends_with(&s, len, "о") || ends_with(&s, len, "е") {
            len -= 1;
        }
    }
    if len > 4 && ends_with(&s, len, "ен") {
        s[len - 2] = u('н');
        len -= 1;
    }
    if len > 5 && s[len - 2] == u('ъ') {
        s[len - 2] = s[len - 1];
        len -= 1;
    }
    s.truncate(len);
    Some(String::from_utf16_lossy(&s))
}

// ------------------------------------------------------------------ Czech

pub fn czech_stem(word: &str) -> Option<String> {
    let mut s: Vec<u16> = word.encode_utf16().collect();
    let mut len = s.len();
    // removeCase
    if len > 7 && ends_with(&s, len, "atech") {
        len -= 5;
    } else if len > 6
        && (ends_with(&s, len, "ětem") || ends_with(&s, len, "etem") || ends_with(&s, len, "atům"))
    {
        len -= 4;
    } else if len > 5
        && (ends_with(&s, len, "ech")
            || ends_with(&s, len, "ich")
            || ends_with(&s, len, "ích")
            || ends_with(&s, len, "ého")
            || ends_with(&s, len, "ěmi")
            || ends_with(&s, len, "emi")
            || ends_with(&s, len, "ému")
            || ends_with(&s, len, "ěte")
            || ends_with(&s, len, "ete")
            || ends_with(&s, len, "ěti")
            || ends_with(&s, len, "eti")
            || ends_with(&s, len, "ího")
            || ends_with(&s, len, "iho")
            || ends_with(&s, len, "ími")
            || ends_with(&s, len, "ímu")
            || ends_with(&s, len, "imu")
            || ends_with(&s, len, "ách")
            || ends_with(&s, len, "ata")
            || ends_with(&s, len, "aty")
            || ends_with(&s, len, "ých")
            || ends_with(&s, len, "ama")
            || ends_with(&s, len, "ami")
            || ends_with(&s, len, "ové")
            || ends_with(&s, len, "ovi")
            || ends_with(&s, len, "ými"))
    {
        len -= 3;
    } else if len > 4
        && (ends_with(&s, len, "em")
            || ends_with(&s, len, "es")
            || ends_with(&s, len, "ém")
            || ends_with(&s, len, "ím")
            || ends_with(&s, len, "ům")
            || ends_with(&s, len, "at")
            || ends_with(&s, len, "ám")
            || ends_with(&s, len, "os")
            || ends_with(&s, len, "us")
            || ends_with(&s, len, "ým")
            || ends_with(&s, len, "mi")
            || ends_with(&s, len, "ou"))
    {
        len -= 2;
    } else if len > 3
        && matches!(
            s[len - 1],
            0x0061
                | 0x0065
                | 0x0069
                | 0x006F
                | 0x0075
                | 0x016F
                | 0x0079
                | 0x00E1
                | 0x00E9
                | 0x00ED
                | 0x00FD
                | 0x011B
        )
    {
        len -= 1;
    }
    // removePossessives
    if len > 5 && (ends_with(&s, len, "ov") || ends_with(&s, len, "in") || ends_with(&s, len, "ův"))
    {
        len -= 2;
    }
    // normalize
    if len > 0 {
        if ends_with(&s, len, "čt") {
            s[len - 2] = u('c');
            s[len - 1] = u('k');
        } else if ends_with(&s, len, "št") {
            s[len - 2] = u('s');
            s[len - 1] = u('k');
        } else if matches!(s[len - 1], 0x0063 | 0x010D) {
            s[len - 1] = u('k');
        } else if matches!(s[len - 1], 0x007A | 0x017E) {
            s[len - 1] = u('h');
        } else if len > 1 && s[len - 2] == u('e') {
            s[len - 2] = s[len - 1];
            len -= 1;
        } else if len > 2 && s[len - 2] == u('ů') {
            s[len - 2] = u('o');
        }
    }
    s.truncate(len);
    Some(String::from_utf16_lossy(&s))
}

// ------------------------------------------------------------------ Galician (RSLP)

fn rslp_apply(step: &RslpStep, s: &mut Vec<u16>) {
    let len = s.len();
    if len < step.min {
        return;
    }
    if !step.suffixes.is_empty() && !step.suffixes.iter().any(|&suf| ends_with(s, len, suf)) {
        return;
    }
    for rule in step.rules {
        let suf_len = rule.suffix.encode_utf16().count();
        if len >= suf_len + rule.min && ends_with(s, len, rule.suffix) {
            let blocked = if step.whole_word_exceptions {
                rule.exceptions.iter().any(|&ex| eq_chars(s, len, ex))
            } else {
                rule.exceptions.iter().any(|&ex| ends_with(s, len, ex))
            };
            if !blocked {
                s.truncate(len - suf_len);
                s.extend(rule.replacement.encode_utf16());
                return;
            }
        }
    }
}

pub fn galician_stem(word: &str) -> Option<String> {
    let mut s: Vec<u16> = word.encode_utf16().collect();
    rslp_apply(&galician_rslp::PLURAL, &mut s);
    rslp_apply(&galician_rslp::UNIFICATION, &mut s);
    rslp_apply(&galician_rslp::ADVERB, &mut s);
    loop {
        let old = s.len();
        rslp_apply(&galician_rslp::AUGMENTATIVE, &mut s);
        if s.len() == old {
            break;
        }
    }
    let old = s.len();
    rslp_apply(&galician_rslp::NOUN, &mut s);
    if s.len() == old {
        rslp_apply(&galician_rslp::VERB, &mut s);
    }
    rslp_apply(&galician_rslp::VOWEL, &mut s);
    for c in &mut s {
        *c = match *c {
            0x00E1 => 0x0061,
            0x00E9 | 0x00EA => 0x0065,
            0x00ED => 0x0069,
            0x00F3 => 0x006F,
            0x00FA => 0x0075,
            other => other,
        };
    }
    Some(String::from_utf16_lossy(&s))
}

// ------------------------------------------------------------------ Indonesian

pub fn indonesian_stem(word: &str) -> Option<String> {
    const REMOVED_KE: u32 = 1;
    const REMOVED_PENG: u32 = 2;
    const REMOVED_DI: u32 = 4;
    const REMOVED_MENG: u32 = 8;
    const REMOVED_TER: u32 = 16;
    const REMOVED_BER: u32 = 32;
    const REMOVED_PE: u32 = 64;

    fn is_vowel(c: u16) -> bool {
        matches!(c, 0x0061 | 0x0065 | 0x0069 | 0x006F | 0x0075)
    }
    fn starts_with(s: &[u16], pref: &str) -> bool {
        let n = pref.encode_utf16().count();
        s.len() >= n && s[..n].iter().copied().eq(pref.encode_utf16())
    }

    let mut s: Vec<u16> = word.encode_utf16().collect();
    let mut num_syl: usize = s.iter().filter(|&&c| is_vowel(c)).count();
    let mut flags: u32 = 0;

    // removeParticle
    if num_syl > 2 {
        let len = s.len();
        if ends_with(&s, len, "kah") || ends_with(&s, len, "lah") || ends_with(&s, len, "pun") {
            num_syl -= 1;
            s.truncate(len - 3);
        }
    }
    // removePossessivePronoun
    if num_syl > 2 {
        let len = s.len();
        if ends_with(&s, len, "ku") || ends_with(&s, len, "mu") {
            num_syl -= 1;
            s.truncate(len - 2);
        } else if ends_with(&s, len, "nya") {
            num_syl -= 1;
            s.truncate(len - 3);
        }
    }

    let remove_first_order = |s: &mut Vec<u16>, flags: &mut u32, num_syl: &mut usize| {
        if starts_with(s, "meng") {
            *flags |= REMOVED_MENG;
            *num_syl -= 1;
            s.drain(..4);
        } else if starts_with(s, "meny") && s.len() > 4 && is_vowel(s[4]) {
            *flags |= REMOVED_MENG;
            s[3] = u('s');
            *num_syl -= 1;
            s.drain(..3);
        } else if starts_with(s, "men") || starts_with(s, "mem") {
            *flags |= REMOVED_MENG;
            *num_syl -= 1;
            s.drain(..3);
        } else if starts_with(s, "me") {
            *flags |= REMOVED_MENG;
            *num_syl -= 1;
            s.drain(..2);
        } else if starts_with(s, "peng") {
            *flags |= REMOVED_PENG;
            *num_syl -= 1;
            s.drain(..4);
        } else if starts_with(s, "peny") && s.len() > 4 && is_vowel(s[4]) {
            *flags |= REMOVED_PENG;
            s[3] = u('s');
            *num_syl -= 1;
            s.drain(..3);
        } else if starts_with(s, "peny") {
            *flags |= REMOVED_PENG;
            *num_syl -= 1;
            s.drain(..4);
        } else if starts_with(s, "pen") && s.len() > 3 && is_vowel(s[3]) {
            *flags |= REMOVED_PENG;
            s[2] = u('t');
            *num_syl -= 1;
            s.drain(..2);
        } else if starts_with(s, "pen") || starts_with(s, "pem") {
            *flags |= REMOVED_PENG;
            *num_syl -= 1;
            s.drain(..3);
        } else if starts_with(s, "di") {
            *flags |= REMOVED_DI;
            *num_syl -= 1;
            s.drain(..2);
        } else if starts_with(s, "ter") {
            *flags |= REMOVED_TER;
            *num_syl -= 1;
            s.drain(..3);
        } else if starts_with(s, "ke") {
            *flags |= REMOVED_KE;
            *num_syl -= 1;
            s.drain(..2);
        }
    };

    let remove_second_order = |s: &mut Vec<u16>, flags: &mut u32, num_syl: &mut usize| {
        if starts_with(s, "ber") || (s.len() == 7 && starts_with(s, "belajar")) {
            *flags |= REMOVED_BER;
            *num_syl -= 1;
            s.drain(..3);
        } else if starts_with(s, "be")
            && s.len() > 4
            && !is_vowel(s[2])
            && s[3] == u('e')
            && s[4] == u('r')
        {
            *flags |= REMOVED_BER;
            *num_syl -= 1;
            s.drain(..2);
        } else if starts_with(s, "per") || (s.len() == 7 && starts_with(s, "pelajar")) {
            *num_syl -= 1;
            s.drain(..3);
        } else if starts_with(s, "pe") {
            *flags |= REMOVED_PE;
            *num_syl -= 1;
            s.drain(..2);
        }
    };

    let remove_suffix = |s: &mut Vec<u16>, flags: u32, num_syl: &mut usize| {
        let len = s.len();
        if ends_with(s, len, "kan") && (flags & (REMOVED_KE | REMOVED_PENG | REMOVED_PE)) == 0 {
            *num_syl -= 1;
            s.truncate(len - 3);
        } else if ends_with(s, len, "an")
            && (flags & (REMOVED_DI | REMOVED_MENG | REMOVED_TER)) == 0
        {
            *num_syl -= 1;
            s.truncate(len - 2);
        } else if ends_with(s, len, "i")
            && !ends_with(s, len, "si")
            && (flags & (REMOVED_BER | REMOVED_KE | REMOVED_PENG)) == 0
        {
            *num_syl -= 1;
            s.truncate(len - 1);
        }
    };

    // stemDerivational
    let old = s.len();
    if num_syl > 2 {
        remove_first_order(&mut s, &mut flags, &mut num_syl);
    }
    if s.len() != old {
        let old2 = s.len();
        if num_syl > 2 {
            remove_suffix(&mut s, flags, &mut num_syl);
        }
        if s.len() != old2 && num_syl > 2 {
            remove_second_order(&mut s, &mut flags, &mut num_syl);
        }
    } else {
        if num_syl > 2 {
            remove_second_order(&mut s, &mut flags, &mut num_syl);
        }
        if num_syl > 2 {
            remove_suffix(&mut s, flags, &mut num_syl);
        }
    }

    Some(String::from_utf16_lossy(&s))
}

// ------------------------------------------------------------------ Latvian

pub fn latvian_stem(word: &str) -> Option<String> {
    const AFFIXES: &[(&str, usize, bool)] = &[
        ("ajiem", 3, false),
        ("ajai", 3, false),
        ("ajam", 2, false),
        ("ajām", 2, false),
        ("ajos", 2, false),
        ("ajās", 2, false),
        ("iem", 2, true),
        ("ajā", 2, false),
        ("ais", 2, false),
        ("ai", 2, false),
        ("ei", 2, false),
        ("ām", 1, false),
        ("am", 1, false),
        ("ēm", 1, false),
        ("īm", 1, false),
        ("im", 1, false),
        ("um", 1, false),
        ("us", 1, true),
        ("as", 1, false),
        ("ās", 1, false),
        ("es", 1, false),
        ("os", 1, true),
        ("ij", 1, false),
        ("īs", 1, false),
        ("ēs", 1, false),
        ("is", 1, false),
        ("ie", 1, false),
        ("u", 1, true),
        ("a", 1, true),
        ("i", 1, true),
        ("e", 1, false),
        ("ā", 1, false),
        ("ē", 1, false),
        ("ī", 1, false),
        ("ū", 1, false),
        ("o", 1, false),
        ("s", 0, false),
        ("š", 0, false),
    ];

    let mut s: Vec<u16> = word.encode_utf16().collect();
    let num_vowels = s
        .iter()
        .filter(|&&c| {
            matches!(
                c,
                0x0061 | 0x0065 | 0x0069 | 0x006F | 0x0075 | 0x0101 | 0x012B | 0x0113 | 0x016B
            )
        })
        .count();
    let len = s.len();
    for &(affix, vc, palatalizes) in AFFIXES {
        let alen = affix.encode_utf16().count();
        if num_vowels > vc && len >= alen + 3 && ends_with(&s, len, affix) {
            let mut new_len = len - alen;
            if palatalizes {
                let removed_first = s[new_len];
                if removed_first == u('u') {
                    if ends_with(&s, new_len, "kš") {
                        new_len += 1;
                        s[new_len - 2] = u('s');
                        s[new_len - 1] = u('t');
                        s.truncate(new_len);
                        return Some(String::from_utf16_lossy(&s));
                    }
                    if ends_with(&s, new_len, "ņņ") {
                        s[new_len - 2] = u('n');
                        s[new_len - 1] = u('n');
                        s.truncate(new_len);
                        return Some(String::from_utf16_lossy(&s));
                    }
                }
                if ends_with(&s, new_len, "pj")
                    || ends_with(&s, new_len, "bj")
                    || ends_with(&s, new_len, "mj")
                    || ends_with(&s, new_len, "vj")
                {
                    new_len -= 1;
                } else if ends_with(&s, new_len, "šņ") {
                    s[new_len - 2] = u('s');
                    s[new_len - 1] = u('n');
                } else if ends_with(&s, new_len, "žņ") {
                    s[new_len - 2] = u('z');
                    s[new_len - 1] = u('n');
                } else if ends_with(&s, new_len, "šļ") {
                    s[new_len - 2] = u('s');
                    s[new_len - 1] = u('l');
                } else if ends_with(&s, new_len, "žļ") {
                    s[new_len - 2] = u('z');
                    s[new_len - 1] = u('l');
                } else if ends_with(&s, new_len, "ļņ") {
                    s[new_len - 2] = u('l');
                    s[new_len - 1] = u('n');
                } else if ends_with(&s, new_len, "ļļ") {
                    s[new_len - 2] = u('l');
                    s[new_len - 1] = u('l');
                } else if s[new_len - 1] == u('č') {
                    s[new_len - 1] = u('c');
                } else if s[new_len - 1] == u('ļ') {
                    s[new_len - 1] = u('l');
                } else if s[new_len - 1] == u('ņ') {
                    s[new_len - 1] = u('n');
                }
            }
            s.truncate(new_len);
            return Some(String::from_utf16_lossy(&s));
        }
    }
    None
}

// ------------------------------------------------------------------ Turkish, Irish, Catalan

/// Lucene's `ApostropheFilter` for Turkish: strips everything from the first `'` or `’`.
pub fn turkish_apostrophe(word: &str) -> Option<String> {
    let i = word.find(['\'', '\u{2019}'])?;
    Some(word[..i].to_string())
}

/// All 327 Unicode `Nonspacing_Mark` (`Mn`) ranges in Java 17.
const NON_SPACING_MARKS: [(u32, u32); 327] = [
    (0x0300, 0x036F),
    (0x0483, 0x0487),
    (0x0591, 0x05BD),
    (0x05BF, 0x05BF),
    (0x05C1, 0x05C2),
    (0x05C4, 0x05C5),
    (0x05C7, 0x05C7),
    (0x0610, 0x061A),
    (0x064B, 0x065F),
    (0x0670, 0x0670),
    (0x06D6, 0x06DC),
    (0x06DF, 0x06E4),
    (0x06E7, 0x06E8),
    (0x06EA, 0x06ED),
    (0x0711, 0x0711),
    (0x0730, 0x074A),
    (0x07A6, 0x07B0),
    (0x07EB, 0x07F3),
    (0x07FD, 0x07FD),
    (0x0816, 0x0819),
    (0x081B, 0x0823),
    (0x0825, 0x0827),
    (0x0829, 0x082D),
    (0x0859, 0x085B),
    (0x08D3, 0x08E1),
    (0x08E3, 0x0902),
    (0x093A, 0x093A),
    (0x093C, 0x093C),
    (0x0941, 0x0948),
    (0x094D, 0x094D),
    (0x0951, 0x0957),
    (0x0962, 0x0963),
    (0x0981, 0x0981),
    (0x09BC, 0x09BC),
    (0x09C1, 0x09C4),
    (0x09CD, 0x09CD),
    (0x09E2, 0x09E3),
    (0x09FE, 0x09FE),
    (0x0A01, 0x0A02),
    (0x0A3C, 0x0A3C),
    (0x0A41, 0x0A42),
    (0x0A47, 0x0A48),
    (0x0A4B, 0x0A4D),
    (0x0A51, 0x0A51),
    (0x0A70, 0x0A71),
    (0x0A75, 0x0A75),
    (0x0A81, 0x0A82),
    (0x0ABC, 0x0ABC),
    (0x0AC1, 0x0AC5),
    (0x0AC7, 0x0AC8),
    (0x0ACD, 0x0ACD),
    (0x0AE2, 0x0AE3),
    (0x0AFA, 0x0AFF),
    (0x0B01, 0x0B01),
    (0x0B3C, 0x0B3C),
    (0x0B3F, 0x0B3F),
    (0x0B41, 0x0B44),
    (0x0B4D, 0x0B4D),
    (0x0B55, 0x0B56),
    (0x0B62, 0x0B63),
    (0x0B82, 0x0B82),
    (0x0BC0, 0x0BC0),
    (0x0BCD, 0x0BCD),
    (0x0C00, 0x0C00),
    (0x0C04, 0x0C04),
    (0x0C3E, 0x0C40),
    (0x0C46, 0x0C48),
    (0x0C4A, 0x0C4D),
    (0x0C55, 0x0C56),
    (0x0C62, 0x0C63),
    (0x0C81, 0x0C81),
    (0x0CBC, 0x0CBC),
    (0x0CBF, 0x0CBF),
    (0x0CC6, 0x0CC6),
    (0x0CCC, 0x0CCD),
    (0x0CE2, 0x0CE3),
    (0x0D00, 0x0D01),
    (0x0D3B, 0x0D3C),
    (0x0D41, 0x0D44),
    (0x0D4D, 0x0D4D),
    (0x0D62, 0x0D63),
    (0x0D81, 0x0D81),
    (0x0DCA, 0x0DCA),
    (0x0DD2, 0x0DD4),
    (0x0DD6, 0x0DD6),
    (0x0E31, 0x0E31),
    (0x0E34, 0x0E3A),
    (0x0E47, 0x0E4E),
    (0x0EB1, 0x0EB1),
    (0x0EB4, 0x0EBC),
    (0x0EC8, 0x0ECD),
    (0x0F18, 0x0F19),
    (0x0F35, 0x0F35),
    (0x0F37, 0x0F37),
    (0x0F39, 0x0F39),
    (0x0F71, 0x0F7E),
    (0x0F80, 0x0F84),
    (0x0F86, 0x0F87),
    (0x0F8D, 0x0F97),
    (0x0F99, 0x0FBC),
    (0x0FC6, 0x0FC6),
    (0x102D, 0x1030),
    (0x1032, 0x1037),
    (0x1039, 0x103A),
    (0x103D, 0x103E),
    (0x1058, 0x1059),
    (0x105E, 0x1060),
    (0x1071, 0x1074),
    (0x1082, 0x1082),
    (0x1085, 0x1086),
    (0x108D, 0x108D),
    (0x109D, 0x109D),
    (0x135D, 0x135F),
    (0x1712, 0x1714),
    (0x1732, 0x1734),
    (0x1752, 0x1753),
    (0x1772, 0x1773),
    (0x17B4, 0x17B5),
    (0x17B7, 0x17BD),
    (0x17C6, 0x17C6),
    (0x17C9, 0x17D3),
    (0x17DD, 0x17DD),
    (0x180B, 0x180D),
    (0x1885, 0x1886),
    (0x18A9, 0x18A9),
    (0x1920, 0x1922),
    (0x1927, 0x1928),
    (0x1932, 0x1932),
    (0x1939, 0x193B),
    (0x1A17, 0x1A18),
    (0x1A1B, 0x1A1B),
    (0x1A56, 0x1A56),
    (0x1A58, 0x1A5E),
    (0x1A60, 0x1A60),
    (0x1A62, 0x1A62),
    (0x1A65, 0x1A6C),
    (0x1A73, 0x1A7C),
    (0x1A7F, 0x1A7F),
    (0x1AB0, 0x1ABD),
    (0x1ABF, 0x1AC0),
    (0x1B00, 0x1B03),
    (0x1B34, 0x1B34),
    (0x1B36, 0x1B3A),
    (0x1B3C, 0x1B3C),
    (0x1B42, 0x1B42),
    (0x1B6B, 0x1B73),
    (0x1B80, 0x1B81),
    (0x1BA2, 0x1BA5),
    (0x1BA8, 0x1BA9),
    (0x1BAB, 0x1BAD),
    (0x1BE6, 0x1BE6),
    (0x1BE8, 0x1BE9),
    (0x1BED, 0x1BED),
    (0x1BEF, 0x1BF1),
    (0x1C2C, 0x1C33),
    (0x1C36, 0x1C37),
    (0x1CD0, 0x1CD2),
    (0x1CD4, 0x1CE0),
    (0x1CE2, 0x1CE8),
    (0x1CED, 0x1CED),
    (0x1CF4, 0x1CF4),
    (0x1CF8, 0x1CF9),
    (0x1DC0, 0x1DF9),
    (0x1DFB, 0x1DFF),
    (0x20D0, 0x20DC),
    (0x20E1, 0x20E1),
    (0x20E5, 0x20F0),
    (0x2CEF, 0x2CF1),
    (0x2D7F, 0x2D7F),
    (0x2DE0, 0x2DFF),
    (0x302A, 0x302D),
    (0x3099, 0x309A),
    (0xA66F, 0xA66F),
    (0xA674, 0xA67D),
    (0xA69E, 0xA69F),
    (0xA6F0, 0xA6F1),
    (0xA802, 0xA802),
    (0xA806, 0xA806),
    (0xA80B, 0xA80B),
    (0xA825, 0xA826),
    (0xA82C, 0xA82C),
    (0xA8C4, 0xA8C5),
    (0xA8E0, 0xA8F1),
    (0xA8FF, 0xA8FF),
    (0xA926, 0xA92D),
    (0xA947, 0xA951),
    (0xA980, 0xA982),
    (0xA9B3, 0xA9B3),
    (0xA9B6, 0xA9B9),
    (0xA9BC, 0xA9BD),
    (0xA9E5, 0xA9E5),
    (0xAA29, 0xAA2E),
    (0xAA31, 0xAA32),
    (0xAA35, 0xAA36),
    (0xAA43, 0xAA43),
    (0xAA4C, 0xAA4C),
    (0xAA7C, 0xAA7C),
    (0xAAB0, 0xAAB0),
    (0xAAB2, 0xAAB4),
    (0xAAB7, 0xAAB8),
    (0xAABE, 0xAABF),
    (0xAAC1, 0xAAC1),
    (0xAAEC, 0xAAED),
    (0xAAF6, 0xAAF6),
    (0xABE5, 0xABE5),
    (0xABE8, 0xABE8),
    (0xABED, 0xABED),
    (0xFB1E, 0xFB1E),
    (0xFE00, 0xFE0F),
    (0xFE20, 0xFE2F),
    (0x101FD, 0x101FD),
    (0x102E0, 0x102E0),
    (0x10376, 0x1037A),
    (0x10A01, 0x10A03),
    (0x10A05, 0x10A06),
    (0x10A0C, 0x10A0F),
    (0x10A38, 0x10A3A),
    (0x10A3F, 0x10A3F),
    (0x10AE5, 0x10AE6),
    (0x10D24, 0x10D27),
    (0x10EAB, 0x10EAC),
    (0x10F46, 0x10F50),
    (0x11001, 0x11001),
    (0x11038, 0x11046),
    (0x1107F, 0x11081),
    (0x110B3, 0x110B6),
    (0x110B9, 0x110BA),
    (0x11100, 0x11102),
    (0x11127, 0x1112B),
    (0x1112D, 0x11134),
    (0x11173, 0x11173),
    (0x11180, 0x11181),
    (0x111B6, 0x111BE),
    (0x111C9, 0x111CC),
    (0x111CF, 0x111CF),
    (0x1122F, 0x11231),
    (0x11234, 0x11234),
    (0x11236, 0x11237),
    (0x1123E, 0x1123E),
    (0x112DF, 0x112DF),
    (0x112E3, 0x112EA),
    (0x11300, 0x11301),
    (0x1133B, 0x1133C),
    (0x11340, 0x11340),
    (0x11366, 0x1136C),
    (0x11370, 0x11374),
    (0x11438, 0x1143F),
    (0x11442, 0x11444),
    (0x11446, 0x11446),
    (0x1145E, 0x1145E),
    (0x114B3, 0x114B8),
    (0x114BA, 0x114BA),
    (0x114BF, 0x114C0),
    (0x114C2, 0x114C3),
    (0x115B2, 0x115B5),
    (0x115BC, 0x115BD),
    (0x115BF, 0x115C0),
    (0x115DC, 0x115DD),
    (0x11633, 0x1163A),
    (0x1163D, 0x1163D),
    (0x1163F, 0x11640),
    (0x116AB, 0x116AB),
    (0x116AD, 0x116AD),
    (0x116B0, 0x116B5),
    (0x116B7, 0x116B7),
    (0x1171D, 0x1171F),
    (0x11722, 0x11725),
    (0x11727, 0x1172B),
    (0x1182F, 0x11837),
    (0x11839, 0x1183A),
    (0x1193B, 0x1193C),
    (0x1193E, 0x1193E),
    (0x11943, 0x11943),
    (0x119D4, 0x119D7),
    (0x119DA, 0x119DB),
    (0x119E0, 0x119E0),
    (0x11A01, 0x11A0A),
    (0x11A33, 0x11A38),
    (0x11A3B, 0x11A3E),
    (0x11A47, 0x11A47),
    (0x11A51, 0x11A56),
    (0x11A59, 0x11A5B),
    (0x11A8A, 0x11A96),
    (0x11A98, 0x11A99),
    (0x11C30, 0x11C36),
    (0x11C38, 0x11C3D),
    (0x11C3F, 0x11C3F),
    (0x11C92, 0x11CA7),
    (0x11CAA, 0x11CB0),
    (0x11CB2, 0x11CB3),
    (0x11CB5, 0x11CB6),
    (0x11D31, 0x11D36),
    (0x11D3A, 0x11D3A),
    (0x11D3C, 0x11D3D),
    (0x11D3F, 0x11D45),
    (0x11D47, 0x11D47),
    (0x11D90, 0x11D91),
    (0x11D95, 0x11D95),
    (0x11D97, 0x11D97),
    (0x11EF3, 0x11EF4),
    (0x16AF0, 0x16AF4),
    (0x16B30, 0x16B36),
    (0x16F4F, 0x16F4F),
    (0x16F8F, 0x16F92),
    (0x16FE4, 0x16FE4),
    (0x1BC9D, 0x1BC9E),
    (0x1D167, 0x1D169),
    (0x1D17B, 0x1D182),
    (0x1D185, 0x1D18B),
    (0x1D1AA, 0x1D1AD),
    (0x1D242, 0x1D244),
    (0x1DA00, 0x1DA36),
    (0x1DA3B, 0x1DA6C),
    (0x1DA75, 0x1DA75),
    (0x1DA84, 0x1DA84),
    (0x1DA9B, 0x1DA9F),
    (0x1DAA1, 0x1DAAF),
    (0x1E000, 0x1E006),
    (0x1E008, 0x1E018),
    (0x1E01B, 0x1E021),
    (0x1E023, 0x1E024),
    (0x1E026, 0x1E02A),
    (0x1E130, 0x1E136),
    (0x1E2EC, 0x1E2EF),
    (0x1E8D0, 0x1E8D6),
    (0x1E944, 0x1E94A),
    (0xE0100, 0xE01EF),
];

fn is_non_spacing_mark(c: char) -> bool {
    let u = c as u32;
    let idx = NON_SPACING_MARKS.partition_point(|&(lo, _)| lo <= u);
    idx > 0 && u <= NON_SPACING_MARKS[idx - 1].1
}

/// Lucene's `TurkishLowerCaseFilter`: maps `I` followed by combining dot above (across
/// intervening non-spacing marks) to `i` and drops the combining dot; maps bare `I` to
/// dotless `ı` (`\u{0131}`); lowercases other characters character-by-character as Java does.
pub fn turkish_lowercase(word: &str) -> Option<String> {
    let chars: Vec<char> = word.chars().collect();
    let mut out = String::with_capacity(word.len());
    let mut i_or_after = false;
    for (idx, &c) in chars.iter().enumerate() {
        i_or_after = c == 'I' || (i_or_after && is_non_spacing_mark(c));
        if i_or_after {
            if c == '\u{0307}' {
                continue;
            }
            if c == 'I' {
                let mut before_dot = false;
                for &next in &chars[idx + 1..] {
                    if !is_non_spacing_mark(next) {
                        break;
                    }
                    if next == '\u{0307}' {
                        before_dot = true;
                        break;
                    }
                }
                if before_dot {
                    out.push('i');
                } else {
                    out.push('\u{0131}');
                    i_or_after = false;
                }
                continue;
            }
        }
        match c {
            '\u{0130}' => out.push('i'),
            _ => out.extend(c.to_lowercase()),
        }
    }
    Some(out)
}

/// Lucene's `IrishLowerCaseFilter`: inserts `-` after leading `n` or `t` before an
/// uppercase Irish vowel (`A E I O U Á É Í Ó Ú`), then lowercases character-by-character.
pub fn irish_lowercase(word: &str) -> Option<String> {
    let chars: Vec<char> = word.chars().collect();
    let mut out = String::with_capacity(word.len() + 1);
    let mut start = 0;
    if chars.len() > 1
        && matches!(chars[0], 'n' | 't')
        && matches!(
            chars[1],
            'A' | 'E'
                | 'I'
                | 'O'
                | 'U'
                | '\u{00C1}'
                | '\u{00C9}'
                | '\u{00CD}'
                | '\u{00D3}'
                | '\u{00DA}'
        )
    {
        out.push(chars[0]);
        out.push('-');
        start = 1;
    }
    for &c in &chars[start..] {
        if (c as u32) > 0xFFFF {
            out.push(c);
        } else {
            match c {
                '\u{0130}' => out.push('i'),
                _ => out.extend(c.to_lowercase()),
            }
        }
    }
    Some(out)
}

/// Catalan elided articles (`d'`, `l'`, `m'`, `n'`, `s'`, `t'`).
const CATALAN_ELISIONS: [&str; 6] = ["d", "l", "m", "n", "s", "t"];
/// Irish elided articles (`d'`, `m'`, `b'`).
const IRISH_ELISIONS: [&str; 3] = ["d", "m", "b"];
/// Irish hyphenations dropped before elision (`h`, `n`, `t`, case-insensitive).
pub const IRISH_HYPHENATIONS: [&str; 6] = ["h", "H", "n", "N", "t", "T"];

fn elide(word: &str, articles: &[&str]) -> Option<String> {
    let i = word.find(['\'', '\u{2019}'])?;
    let head = &word[..i];
    articles
        .iter()
        .any(|a| a.eq_ignore_ascii_case(head))
        .then(|| word[i + word[i..].chars().next().unwrap().len_utf8()..].to_string())
}

pub fn catalan_elision(word: &str) -> Option<String> {
    elide(word, &CATALAN_ELISIONS)
}

pub fn irish_elision(word: &str) -> Option<String> {
    elide(word, &IRISH_ELISIONS)
}

// ------------------------------------------------------------------ combined normalizers

pub fn arabic_pipeline_normalize(word: &str) -> Option<String> {
    let mut s = crate::filters::lowercase(word).unwrap_or_else(|| word.to_string());
    if let Some(d) = decimal_digits(&s) {
        s = d;
    }
    Some(arabic_normalize_str(&s))
}

pub fn persian_pipeline_normalize(word: &str) -> Option<String> {
    let mut s = crate::filters::lowercase(word).unwrap_or_else(|| word.to_string());
    if let Some(d) = decimal_digits(&s) {
        s = d;
    }
    s = arabic_normalize_str(&s);
    Some(persian_normalize_str(&s))
}

pub fn hindi_pipeline_normalize(word: &str) -> Option<String> {
    let mut s = crate::filters::lowercase(word).unwrap_or_else(|| word.to_string());
    if let Some(d) = decimal_digits(&s) {
        s = d;
    }
    Some(hindi_normalize_str(&indic_normalize_str(&s)))
}

pub fn catalan_pipeline_normalize(word: &str) -> Option<String> {
    let s = catalan_elision(word).unwrap_or_else(|| word.to_string());
    Some(crate::filters::lowercase(&s).unwrap_or(s))
}

pub fn irish_pipeline_normalize(word: &str) -> Option<String> {
    let s = irish_elision(word).unwrap_or_else(|| word.to_string());
    irish_lowercase(&s)
}

#[cfg(test)]
mod tests {
    use crate::{Analyzer, language_analyzer, normalizer};
    use tantivy::tokenizer::TokenStream;

    fn tokenize_with_pos(a: Analyzer, text: &str) -> String {
        let mut an = language_analyzer(a);
        let mut st = an.token_stream(text);
        let mut parts = Vec::new();
        while st.advance() {
            let t = st.token();
            parts.push(format!("{}@{}", t.text, t.position));
        }
        parts.join(" ")
    }

    fn normalize_str(a: Analyzer, text: &str) -> String {
        let mut an = normalizer(Some(a));
        let mut st = an.token_stream(text);
        let mut out = String::new();
        while st.advance() {
            out.push_str(&st.token().text);
        }
        out
    }

    #[test]
    fn all_nineteen_lucene_analyzers_match_lucene_9_11_1() {
        // Every expected value below was generated directly by Lucene 9.11.1.
        let cases: &[(&str, &str, &str)] = &[
            (
                "arabic-lucene",
                "الكبير في المكتبات والمدارس ١٢٣٤٥٦٧٨٩٠",
                "كبير@0 مكتب@2 مدارس@3 1234567890@4",
            ),
            (
                "arabic-lucene",
                "إبراهيم أحمد أمل آمنة مدرسةً مُحَمَّدٌ اللّٰه ـكتابـ",
                "ابراهيم@0 احمد@1 امل@2 امن@3 مدرس@4 محمد@5 لٰ@6 كتاب@7",
            ),
            (
                "armenian-lucene",
                "Երևանը Հայաստանի մայրաքաղաքն է և ամենամեծ քաղաքը",
                "երևանը@0 հայաստ@1 մայրաքաղ@2 ամենամեծ@5 քաղ@6",
            ),
            (
                "basque-lucene",
                "Euskara Euskal Herriko hizkuntza da eta munduko zaharrenetakoa",
                "eusk@0 euskal@1 herri@2 hiz@3 mun@6 zaharre@7",
            ),
            (
                "bulgarian-lucene",
                "България е държава в Югоизточна Европа и София е столицата",
                "българ@0 държав@2 югоизточн@4 европ@5 софи@7 столиц@9",
            ),
            (
                "catalan-lucene",
                "L'home i l'escola d'estiu m'agrada n'hi s'ha t'estimo",
                "hom@0 esc@2 est@3 agr@4 estim@7",
            ),
            (
                "czech-lucene",
                "městech městem městům kuřatech kuřetem kuřatům pánové pánovi",
                "měst@0 měst@1 měst@2 kuř@3 kuř@4 kuř@5 pán@6 pán@7",
            ),
            (
                "danish-lucene",
                "København er Danmarks hovedstad og største by i landet",
                "københavn@0 danmark@2 hovedstad@3 størst@5 by@6 land@8",
            ),
            (
                "finnish-lucene",
                "talossa talosta taloon taloissa taloista taloihin talojamme taloillanne",
                "talo@0 talo@1 talo@2 talo@3 talo@4 talo@5 talo@6 talo@7",
            ),
            (
                "galician-lucene",
                "irmáns irmás camións razóns animais papeis aneis flores luces",
                "irm@0 irmal@1 cam@2 raz@3 animal@4 papel@5 anel@6 fl@7 luz@8",
            ),
            (
                "greek-lucene",
                "Η Αθήνα είναι η πρωτεύουσα της Ελλάδας και η μεγαλύτερη πόλη",
                "αθην@1 πρωτευουσ@4 ελλαδ@6 μεγαλ@9 πολ@10",
            ),
            (
                "hindi-lucene",
                "भारत की राजधानी नई दिल्ली है और हिंदी प्रमुख भाषा है १२३४५६७८९०",
                "भारत@0 राजधान@2 नइ@3 दिलल@4 हिंद@7 परमुख@8 भाष@9 1234567890@11",
            ),
            (
                "hungarian-lucene",
                "házak házakban házakból házakhoz házainkban városok városokban",
                "ház@0 ház@1 ház@2 ház@3 ház@4 város@5 város@6",
            ),
            (
                "indonesian-lucene",
                "membaca dibaca terbaca pembaca bacaan membacakan dibacakan",
                "baca@0 baca@1 baca@2 baca@3 baca@4 baca@5 baca@6",
            ),
            (
                "irish-lucene",
                "nAthair tAthair tOileán nÉireann d'fhoghlaim m'athair b'fhéidir h-áit",
                "athair@0 athair@1 oileán@2 éireann@3 foghlaim@4 athair@5 féidir@6 áit@8",
            ),
            (
                "latvian-lucene",
                "pilsētas pilsētās pilsētām grāmatas grāmatām skolotāji skolotājiem",
                "pilsēt@0 pilsēt@1 pilsēt@2 grāmat@3 grāmat@4 skolotāj@5 skolotāj@6",
            ),
            (
                "norwegian-lucene",
                "Oslo er hovedstaden i Norge og landets største by",
                "oslo@0 hovedstad@2 norg@4 land@6 størst@7 by@8",
            ),
            (
                "persian-lucene",
                "تهران پایتخت ایران است و بزرگ‌ترین شهر این کشور می‌باشد ۱۲۳۴۵۶۷۸۹۰",
                "تهران@0 پايتخت@1 ايران@2 بزرگ@5 شهر@7 كشور@9 1234567890@12",
            ),
            (
                "romanian-lucene",
                "orașe orașele orașelor cărți cărțile cărților universități universitățile",
                "oraș@0 oraș@1 oraș@2 cărț@3 cărț@4 cărț@5 universităț@6 universităț@7",
            ),
            (
                "turkish-lucene",
                "İstanbul Türkiye'nin IŞIK I\u{0307}STANBUL I\u{093c}\u{0307}STANBUL evlerimizde",
                "istanbul@0 türki@1 ışık@2 istanbul@3 i\u{093c}stanbul@4 ev@5",
            ),
            // P2-9: supplementary-plane UTF-16 lengths, BMP Finnish ıııı, and BMP-only Irish casing.
            ("arabic-lucene", "\u{10400}ات", "\u{10428}@0"),
            ("czech-lucene", "a\u{10400}e", "a\u{10428}@0"),
            ("danish-lucene", "\u{10400}ene", "\u{10428}en@0"),
            ("finnish-lucene", "ıııı", "ıııı@0"),
            ("galician-lucene", "\u{10400}s", "\u{10428}@0"),
            ("greek-lucene", "\u{10400}ος", "\u{10428}@0"),
            ("irish-lucene", "\u{10400}", "\u{10400}@0"),
            ("latvian-lucene", "a\u{10400}s", "a\u{10428}@0"),
            ("norwegian-lucene", "\u{10400}ene", "\u{10428}en@0"),
            ("romanian-lucene", "\u{10400}ea", "\u{10428}e@0"),
            ("turkish-lucene", "a\u{10400}dan", "a\u{10428}@0"),
        ];
        for &(name, text, expected) in cases {
            let a = Analyzer::named(name).unwrap_or_else(|| panic!("unknown analyzer {name}"));
            assert_eq!(
                tokenize_with_pos(a, text),
                expected,
                "mismatch for {name} on {text:?}"
            );
        }
    }

    #[test]
    fn normalizers_and_tags_match_lucene_9_11_1() {
        let norms: &[(&str, &str, &str)] = &[
            (
                "arabic-lucene",
                "إِبْرَاهِيمُ ١٢٣ مدرسة ـكتابـ",
                "ابراهيم 123 مدرسه كتاب",
            ),
            ("armenian-lucene", "ԵՐԵՎԱՆ", "երեվան"),
            ("basque-lucene", "EUSKARA", "euskara"),
            ("bulgarian-lucene", "БЪЛГАРИЯ", "българия"),
            ("catalan-lucene", "L'HOME", "home"),
            ("catalan-lucene", "D’ESTIU", "estiu"),
            ("czech-lucene", "ČESKÝ", "český"),
            ("danish-lucene", "KØBENHAVN", "københavn"),
            ("finnish-lucene", "HELSINKI", "helsinki"),
            ("galician-lucene", "GALICIA", "galicia"),
            (
                "greek-lucene",
                "ΑΘΉΝΑ ΣΊΓΜΑ ς ΐ ΰ ΆΈΉΊΌΎΏ",
                "αθηνα σιγμα σ ι υ αεηιουω",
            ),
            ("hindi-lucene", "क़लम १२३४ लड़कियाँ ऑ ॐ", "कलम 1234 लडकियां ओ ॐ"),
            ("hungarian-lucene", "MAGYARORSZÁG", "magyarország"),
            ("indonesian-lucene", "INDONESIA", "indonesia"),
            ("irish-lucene", "nAthair", "n-athair"),
            ("irish-lucene", "tÉireann", "t-éireann"),
            ("irish-lucene", "d'fhoghlaim", "fhoghlaim"),
            ("irish-lucene", "\u{10400}", "\u{10400}"),
            ("latvian-lucene", "RĪGA", "rīga"),
            ("norwegian-lucene", "NORGE", "norge"),
            (
                "persian-lucene",
                "می‌روم كلاس يادگار ۱۲۳ هٔ",
                "مي‌روم كلاس يادگار 123 ه",
            ),
            ("romanian-lucene", "BUCUREȘTI", "bucurești"),
            ("turkish-lucene", "İSTANBUL", "istanbul"),
            ("turkish-lucene", "IŞIK", "ışık"),
            (
                "turkish-lucene",
                "I\u{093c}\u{0307}STANBUL",
                "i\u{093c}stanbul",
            ),
            ("turkish-lucene", "Türkiye'nin", "türkiye'nin"),
        ];
        for &(name, text, expected) in norms {
            let a = Analyzer::named(name).unwrap();
            assert_eq!(
                normalize_str(a, text),
                expected,
                "normalizer mismatch for {name} on {text:?}"
            );
        }

        // Verify Persian ZWNJ byte offsets slice back to exact original UTF-8 text.
        let sample = "کتاب\u{200C}خانه";
        let mut an = language_analyzer(Analyzer::PersianLucene);
        let mut st = an.token_stream(sample);
        let mut spans = Vec::new();
        while st.advance() {
            let t = st.token();
            spans.push((t.text.clone(), &sample[t.offset_from..t.offset_to]));
        }
        assert_eq!(
            spans,
            vec![("كتاب".into(), "کتاب"), ("خانه".into(), "خانه")]
        );

        // Verify language tag routing for all 19 new Lucene analyzers plus Norwegian subtags.
        for &(tag, expected) in &[
            ("ar", Analyzer::ArabicLucene),
            ("hy", Analyzer::ArmenianLucene),
            ("eu", Analyzer::BasqueLucene),
            ("bg", Analyzer::BulgarianLucene),
            ("ca", Analyzer::CatalanLucene),
            ("cs", Analyzer::CzechLucene),
            ("da", Analyzer::DanishLucene),
            ("fi", Analyzer::FinnishLucene),
            ("gl", Analyzer::GalicianLucene),
            ("el", Analyzer::GreekLucene),
            ("hi", Analyzer::HindiLucene),
            ("hu", Analyzer::HungarianLucene),
            ("id", Analyzer::IndonesianLucene),
            ("ga", Analyzer::IrishLucene),
            ("lv", Analyzer::LatvianLucene),
            ("no", Analyzer::NorwegianLucene),
            ("nb", Analyzer::NorwegianLucene),
            ("nn", Analyzer::NorwegianLucene),
            ("fa", Analyzer::PersianLucene),
            ("ro", Analyzer::RomanianLucene),
            ("tr", Analyzer::TurkishLucene),
        ] {
            assert_eq!(Analyzer::lucene_for_tag(tag), Some(expected));
            assert_eq!(Analyzer::named(expected.name()), Some(expected));
            assert!(!expected.needs_dictionary());
        }
        assert!(Analyzer::JaDictNormal.needs_dictionary());
        assert!(Analyzer::JaDictExtended.needs_dictionary());
        assert_eq!(
            Analyzer::named("ja-dict-normal"),
            Some(Analyzer::JaDictNormal)
        );
        assert_eq!(
            Analyzer::named("ja-dict-extended"),
            Some(Analyzer::JaDictExtended)
        );
    }

    #[test]
    #[ignore = "compares all 19 language analyzers against a Lucene 9.11.1 oracle TSV (ORACLE_FILE)"]
    fn oracle_agrees_with_lucene() {
        let path = std::env::var("ORACLE_FILE").expect("set ORACLE_FILE");
        let content = std::fs::read_to_string(&path).expect("read ORACLE_FILE");
        let mut checked = 0usize;
        let mut mismatches = Vec::new();
        for (idx, line) in content.lines().enumerate() {
            if line.is_empty() {
                continue;
            }
            let mut it = line.splitn(4, '\t');
            let mode = it.next().unwrap();
            let name = it.next().unwrap();
            let text = it.next().unwrap();
            let expected = it.next().unwrap();
            let a = Analyzer::named(name).unwrap_or_else(|| panic!("unknown analyzer {name}"));
            let got = match mode {
                "T" => tokenize_with_pos(a, text),
                "N" => normalize_str(a, text),
                _ => panic!("unknown mode {mode}"),
            };
            checked += 1;
            if got != expected {
                mismatches.push(format!(
                    "line {} ({mode} {name}) input={text:?}\n  expected: {expected:?}\n       got: {got:?}",
                    idx + 1
                ));
            }
        }
        assert!(
            mismatches.is_empty(),
            "{} / {checked} mismatches:\n{}",
            mismatches.len(),
            mismatches.join("\n")
        );
        assert!(checked > 0);
    }
}

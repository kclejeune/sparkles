//! The shared lossless lexer. Every byte of the input after a leading BOM belongs to
//! exactly one token, whitespace runs and `#` comments included, so the concatenated
//! token texts give back the input. Terminals match longest first (SPARQL 1.1 §19.8,
//! Turtle §6.5): `?x-1` is `?x` and `-1`, `ex:a.` is `ex:a` and `.`.
//!
//! The lexer never fails: a character no terminal starts with is an [`TokenKind::Unknown`]
//! token (the reference parser has rejected such input already). Keywords are plain
//! [`TokenKind::Word`]s; the parser re-kinds them to [`TokenKind::Kw`].

use crate::sparql::keywords::Kw;
pub use sparkles_shaclc::w3c_lex::{is_pn_chars, is_pn_chars_base, is_pn_chars_u, is_pn_prefix};
use sparkles_shaclc::w3c_lex::{scan_blank_node_label, scan_iriref, scan_pn_local, scan_pn_prefix};
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TokenKind {
    // trivia
    /// spaces, tabs, CR and LF
    Whitespace,
    /// `#` to the end of the line (without the line break)
    Comment,
    // terms
    IriRef,
    /// `ex:` (also the empty prefix `:`)
    PnameNs,
    /// `ex:local`
    PnameLn,
    BlankNodeLabel,
    /// `?x`
    Var1,
    /// `$x`
    Var2,
    /// `@en`, `@en-GB`, `@ar--rtl`
    LangDir,
    Integer,
    Decimal,
    Double,
    IntegerPositive,
    DecimalPositive,
    DoublePositive,
    IntegerNegative,
    DecimalNegative,
    DoubleNegative,
    /// `'…'`
    String1,
    /// `"…"`
    String2,
    /// `'''…'''`
    StringLong1,
    /// `"""…"""`
    StringLong2,
    /// `[` and `]` with only whitespace between (a comment between makes them two tokens)
    Anon,
    /// `(` and `)` with only whitespace between (a comment between makes them two tokens)
    Nil,
    /// a keyword, built-in name, `a`, `true` or `false` before the parser re-kinds it
    Word,
    /// a [`TokenKind::Word`] the parser recognized
    Kw(Kw),
    // punctuation
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Comma,
    Semicolon,
    Dot,
    /// `|`
    Pipe,
    OrOr,
    AndAnd,
    /// `!`
    Bang,
    NotEq,
    Eq,
    Lt,
    Le,
    Gt,
    Ge,
    Plus,
    Minus,
    Star,
    Slash,
    /// `^`
    Hat,
    /// `^^`
    HatHat,
    /// `?` (a path modifier)
    Question,
    Tilde,
    /// `<<`
    LtLt,
    /// `>>`
    GtGt,
    /// `<<(`
    LtLtParen,
    /// `)>>`
    ParenGtGt,
    /// `{|`
    LBracePipe,
    /// `|}`
    PipeRBrace,
    /// `:` between a JSON key and its value (JSON only)
    Colon,
    /// `@` before an IRI reference: a SHACLC shape reference (SHACLC only)
    At,
    /// `@ex:Shape`, a SHACLC shape reference (SHACLC only)
    AtPname,
    /// `..` in a SHACLC count (SHACLC only)
    DotDot,
    /// `->` in a SHACLC shape header (SHACLC only)
    Arrow,
    /// one character no terminal starts with
    Unknown,
    /// the end of the input (empty)
    Eof,
}

impl TokenKind {
    pub fn is_trivia(self) -> bool {
        matches!(self, TokenKind::Whitespace | TokenKind::Comment)
    }

    /// The numeric literal kinds, signed ones included.
    pub fn is_number(self) -> bool {
        use TokenKind::*;
        matches!(
            self,
            Integer
                | Decimal
                | Double
                | IntegerPositive
                | DecimalPositive
                | DoublePositive
                | IntegerNegative
                | DecimalNegative
                | DoubleNegative
        )
    }

    /// The four string kinds.
    pub fn is_string(self) -> bool {
        use TokenKind::*;
        matches!(self, String1 | String2 | StringLong1 | StringLong2)
    }
}

/// A token: a kind and a byte range of the source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub start: u32,
    pub len: u32,
}

impl Token {
    pub fn end(&self) -> usize {
        (self.start + self.len) as usize
    }

    pub fn range(&self) -> Range<usize> {
        self.start as usize..self.end()
    }

    pub fn text<'a>(&self, src: &'a str) -> &'a str {
        &src[self.range()]
    }
}

/// Which grammar's terminals to recognize.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LexMode {
    /// variables, operators, keywords
    Sparql,
    /// Turtle, TriG, N-Triples and N-Quads. Their terminals are a subset of SPARQL's, so
    /// the tokens are the same: `@prefix`, `@base` and `@version` match `LANG_DIR` and are
    /// [`TokenKind::LangDir`] tokens the Turtle parser takes for directives (Turtle §6.5
    /// leaves `"x"@prefix` undefined; oxttl rejects what is not RDF).
    Turtle,
    /// JSON ([`crate::jsonld::lex`])
    Json,
    /// SHACL Compact Syntax ([`crate::shaclc::lex`])
    Shaclc,
}

/// Tokenize `src` (at most `u32::MAX` bytes). A leading BOM belongs to no token; the
/// last token is an empty [`TokenKind::Eof`].
pub fn lex(src: &str, mode: LexMode) -> Vec<Token> {
    if mode == LexMode::Json {
        return crate::jsonld::lex::lex(src);
    }
    if mode == LexMode::Shaclc {
        return crate::shaclc::lex::lex(src);
    }
    let mut out = Vec::with_capacity(src.len() / 4 + 1);
    let mut pos = if src.starts_with('\u{feff}') { 3 } else { 0 };
    while pos < src.len() {
        let (kind, len) = next(&src[pos..]);
        debug_assert!(len > 0 && src.is_char_boundary(pos + len));
        out.push(Token {
            kind,
            start: pos as u32,
            len: len as u32,
        });
        pos += len;
    }
    out.push(Token {
        kind: TokenKind::Eof,
        start: src.len() as u32,
        len: 0,
    });
    out
}

/// The kind and byte length of the token at the start of `rest` (not empty).
fn next(rest: &str) -> (TokenKind, usize) {
    use TokenKind::*;
    let b = rest.as_bytes();
    let at = |i: usize| b.get(i).copied().unwrap_or(0);
    let starts = |p: &str| rest.starts_with(p);
    match b[0] {
        b' ' | b'\t' | b'\r' | b'\n' => (
            Whitespace,
            b.iter()
                .position(|c| !matches!(c, b' ' | b'\t' | b'\r' | b'\n'))
                .unwrap_or(b.len()),
        ),
        b'#' => (
            Comment,
            b.iter()
                .position(|&c| c == b'\n' || c == b'\r')
                .unwrap_or(b.len()),
        ),
        b'<' => {
            if starts("<<(") {
                (LtLtParen, 3)
            } else if starts("<<") {
                (LtLt, 2)
            } else if let Some(n) = scan_iriref(rest) {
                (IriRef, n)
            } else if starts("<=") {
                (Le, 2)
            } else {
                (Lt, 1)
            }
        }
        b'>' if starts(">>") => (GtGt, 2),
        b'>' if starts(">=") => (Ge, 2),
        b'>' => (Gt, 1),
        b'(' => match closed_by(b, b')') {
            Some(n) => (Nil, n),
            None => (LParen, 1),
        },
        b')' if starts(")>>") => (ParenGtGt, 3),
        b')' => (RParen, 1),
        b'[' => match closed_by(b, b']') {
            Some(n) => (Anon, n),
            None => (LBracket, 1),
        },
        b']' => (RBracket, 1),
        b'{' if starts("{|") => (LBracePipe, 2),
        b'{' => (LBrace, 1),
        b'}' => (RBrace, 1),
        b'|' if starts("||") => (OrOr, 2),
        b'|' if starts("|}") => (PipeRBrace, 2),
        b'|' => (Pipe, 1),
        b'&' if starts("&&") => (AndAnd, 2),
        b'!' if starts("!=") => (NotEq, 2),
        b'!' => (Bang, 1),
        b'=' => (Eq, 1),
        b',' => (Comma, 1),
        b';' => (Semicolon, 1),
        b'*' => (Star, 1),
        b'/' => (Slash, 1),
        b'~' => (Tilde, 1),
        b'^' if starts("^^") => (HatHat, 2),
        b'^' => (Hat, 1),
        b'0'..=b'9' => number(b).expect("a digit starts a number"),
        b'.' => number(b).unwrap_or((Dot, 1)),
        b'+' | b'-' => match number(&b[1..]) {
            Some((kind, n)) => (signed(kind, b[0] == b'-'), n + 1),
            None if b[0] == b'+' => (Plus, 1),
            None => (Minus, 1),
        },
        b'?' | b'$' => match varname(&rest[1..]) {
            0 if b[0] == b'?' => (Question, 1),
            0 => (Unknown, 1),
            n => (if b[0] == b'?' { Var1 } else { Var2 }, n + 1),
        },
        b'@' => match langdir(b) {
            0 => (Unknown, 1),
            n => (LangDir, n),
        },
        b'"' | b'\'' => string(rest).unwrap_or((Unknown, 1)),
        b'_' if at(1) == b':' => {
            if b.get(2)
                .is_some_and(|&c| c.is_ascii_alphanumeric() || c == b'_')
            {
                let mut i = 3;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'-')
                {
                    i += 1;
                }
                if b.get(i).is_none_or(|&c| c < 0x80 && c != b'.') {
                    return (BlankNodeLabel, i);
                }
            }
            match scan_blank_node_label(&rest[2..]) {
                0 => (Unknown, 1),
                n => (BlankNodeLabel, n + 2),
            }
        }
        b':' => pname_fast(rest, 0),
        b'A'..=b'Z' | b'a'..=b'z' => {
            let mut i = 1;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            match b.get(i) {
                Some(&b':') => pname_fast(rest, i),
                Some(&c) if c == b'-' || c == b'.' || c >= 0x80 => {
                    let prefix = scan_pn_prefix(rest);
                    if rest[prefix..].starts_with(':') {
                        pname_fast(rest, prefix)
                    } else {
                        let n = rest
                            .char_indices()
                            .find(|&(_, ch)| !(is_pn_chars_u(ch) || ch.is_ascii_digit()))
                            .map_or(rest.len(), |(idx, _)| idx);
                        (Word, n)
                    }
                }
                _ => (Word, i),
            }
        }
        _ => {
            let c = rest.chars().next().expect("not empty");
            if !is_pn_chars_base(c) {
                return (Unknown, c.len_utf8());
            }
            let prefix = scan_pn_prefix(rest);
            if rest[prefix..].starts_with(':') {
                return pname_fast(rest, prefix);
            }
            // a word: letters, digits and `_`
            let n = rest
                .char_indices()
                .find(|&(_, c)| !(is_pn_chars_u(c) || c.is_ascii_digit()))
                .map_or(rest.len(), |(i, _)| i);
            (Word, n)
        }
    }
}

/// `(` or `[` followed by whitespace only and the closing bracket.
fn closed_by(b: &[u8], close: u8) -> Option<usize> {
    let ws = b[1..]
        .iter()
        .position(|c| !matches!(c, b' ' | b'\t' | b'\r' | b'\n'))?;
    (b[1 + ws] == close).then_some(ws + 2)
}

/// `INTEGER`, `DECIMAL` or `DOUBLE` at the start of `b`, longest match.
fn number(b: &[u8]) -> Option<(TokenKind, usize)> {
    let digits = |from: usize| {
        b.get(from..)
            .map_or(0, |s| s.iter().take_while(|c| c.is_ascii_digit()).count())
    };
    let exponent = |from: usize| {
        if !matches!(b.get(from), Some(b'e' | b'E')) {
            return 0;
        }
        let sign = usize::from(matches!(b.get(from + 1), Some(b'+' | b'-')));
        match digits(from + 1 + sign) {
            0 => 0,
            n => 1 + sign + n,
        }
    };
    let int = digits(0);
    if b.get(int) == Some(&b'.') {
        let frac = digits(int + 1);
        let end = int + 1 + frac;
        if int + frac > 0 {
            let e = exponent(end);
            if e > 0 {
                return Some((TokenKind::Double, end + e));
            }
        }
        if frac > 0 {
            return Some((TokenKind::Decimal, end));
        }
    }
    if int == 0 {
        return None;
    }
    match exponent(int) {
        0 => Some((TokenKind::Integer, int)),
        e => Some((TokenKind::Double, int + e)),
    }
}

fn signed(kind: TokenKind, negative: bool) -> TokenKind {
    use TokenKind::*;
    match (kind, negative) {
        (Integer, false) => IntegerPositive,
        (Decimal, false) => DecimalPositive,
        (Double, false) => DoublePositive,
        (Integer, true) => IntegerNegative,
        (Decimal, true) => DecimalNegative,
        _ => DoubleNegative,
    }
}

/// `VARNAME` at the start of `rest`: its length (0: none).
fn varname(rest: &str) -> usize {
    let mut chars = rest.char_indices();
    match chars.next() {
        Some((_, c)) if is_pn_chars_u(c) || c.is_ascii_digit() => {}
        _ => return 0,
    }
    chars
        .find(|&(_, c)| !(c != '-' && is_pn_chars(c)))
        .map_or(rest.len(), |(i, _)| i)
}

/// `LANG_DIR`: `@` letters, `-` alphanumeric subtags, an optional `--` direction.
fn langdir(b: &[u8]) -> usize {
    let alpha = |from: usize| {
        b.get(from..).map_or(0, |s| {
            s.iter().take_while(|c| c.is_ascii_alphabetic()).count()
        })
    };
    let alnum = |from: usize| {
        b.get(from..).map_or(0, |s| {
            s.iter().take_while(|c| c.is_ascii_alphanumeric()).count()
        })
    };
    let mut i = 1 + alpha(1);
    if i == 1 {
        return 0;
    }
    while b.get(i) == Some(&b'-') && b.get(i + 1) != Some(&b'-') {
        match alnum(i + 1) {
            0 => break,
            n => i += 1 + n,
        }
    }
    if b.get(i) == Some(&b'-') && b.get(i + 1) == Some(&b'-') {
        let n = alpha(i + 2);
        if n > 0 {
            i += 2 + n;
        }
    }
    i
}

/// One of the four string forms, escapes skipped; `None` when unterminated.
fn string(rest: &str) -> Option<(TokenKind, usize)> {
    let b = rest.as_bytes();
    let q = b[0];
    let long = b.get(..3) == Some(&[q, q, q]);
    let kind = match (q, long) {
        (b'\'', false) => TokenKind::String1,
        (b'"', false) => TokenKind::String2,
        (b'\'', true) => TokenKind::StringLong1,
        _ => TokenKind::StringLong2,
    };
    let mut i = if long { 3 } else { 1 };
    while i < b.len() {
        let c = b[i];
        if c == b'\\' {
            // Skip the backslash and the full UTF-8 character that follows it.
            i += 1;
            if i < b.len() {
                let first = b[i];
                i += if first < 0x80 {
                    1
                } else {
                    rest[i..].chars().next().map_or(1, char::len_utf8)
                };
            }
            continue;
        }
        if !long && (c == b'\n' || c == b'\r') {
            return None;
        }
        if c == q {
            if !long {
                return Some((kind, i + 1));
            }
            if b.get(i..i + 3) == Some(&[q, q, q]) {
                return Some((kind, i + 3));
            }
        }
        i += 1;
    }
    // an unterminated `"""` is no long string: the longest match is the empty `""`
    long.then_some((
        match q {
            b'\'' => TokenKind::String1,
            _ => TokenKind::String2,
        },
        2,
    ))
}

/// Fast ASCII path for [`pname`], falling back to [`scan_pn_local`] on `.`, `%`, `\`, or non-ASCII.
#[inline]
fn pname_fast(rest: &str, colon: usize) -> (TokenKind, usize) {
    let b = rest.as_bytes();
    let start = colon + 1;
    let Some(&first) = b.get(start) else {
        return (TokenKind::PnameNs, start);
    };
    if first.is_ascii_alphanumeric() || first == b'_' || first == b':' {
        let mut i = start + 1;
        while i < b.len() && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'_' | b'-' | b':')) {
            i += 1;
        }
        if b.get(i)
            .is_none_or(|&c| c < 0x80 && !matches!(c, b'.' | b'%' | b'\\'))
        {
            return (TokenKind::PnameLn, i);
        }
        return pname(rest, colon);
    }
    if first < 0x80 && !matches!(first, b'%' | b'\\') {
        return (TokenKind::PnameNs, start);
    }
    pname(rest, colon)
}

/// A prefixed name whose `:` is at byte `colon`: `PNAME_NS`, or `PNAME_LN` when a
/// `PN_LOCAL` follows.
fn pname(rest: &str, colon: usize) -> (TokenKind, usize) {
    let local = scan_pn_local(&rest[colon + 1..]);
    if local == 0 {
        (TokenKind::PnameNs, colon + 1)
    } else {
        (TokenKind::PnameLn, colon + 1 + local)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use TokenKind::*;

    fn kinds(src: &str) -> Vec<(TokenKind, &str)> {
        let toks = lex(src, LexMode::Sparql);
        let joined: String = toks.iter().map(|t| t.text(src)).collect();
        assert_eq!(joined, src.trim_start_matches('\u{feff}'), "lossless");
        toks.iter()
            .filter(|t| !t.kind.is_trivia() && t.kind != Eof)
            .map(|t| (t.kind, t.text(src)))
            .collect()
    }

    #[test]
    fn longest_match() {
        assert_eq!(kinds("?x-1"), [(Var1, "?x"), (IntegerNegative, "-1")]);
        assert_eq!(kinds("ex:a."), [(PnameLn, "ex:a"), (Dot, ".")]);
        assert_eq!(kinds("ex:a.b."), [(PnameLn, "ex:a.b"), (Dot, ".")]);
        assert_eq!(kinds("?v+1"), [(Var1, "?v"), (IntegerPositive, "+1")]);
        assert_eq!(kinds("?v + 1"), [(Var1, "?v"), (Plus, "+"), (Integer, "1")]);
        assert_eq!(kinds("1."), [(Integer, "1"), (Dot, ".")]);
        assert_eq!(
            kinds("1.5 .5 1.e3 1e-3 .5E2"),
            [
                (Decimal, "1.5"),
                (Decimal, ".5"),
                (Double, "1.e3"),
                (Double, "1e-3"),
                (Double, ".5E2"),
            ]
        );
        assert_eq!(kinds("1e"), [(Integer, "1"), (Word, "e")]);
        assert_eq!(kinds("-.5"), [(DecimalNegative, "-.5")]);
    }

    #[test]
    fn angle_brackets() {
        assert_eq!(kinds("<http://a/b#c>"), [(IriRef, "<http://a/b#c>")]);
        assert_eq!(kinds("<\\u00e9>"), [(IriRef, "<\\u00e9>")]);
        assert_eq!(kinds("?x<?y"), [(Var1, "?x"), (Lt, "<"), (Var1, "?y")]);
        assert_eq!(
            kinds("?x<?a&&?b>?y"),
            [(Var1, "?x"), (IriRef, "<?a&&?b>"), (Var1, "?y")]
        );
        assert_eq!(kinds("?x <= 2"), [(Var1, "?x"), (Le, "<="), (Integer, "2")]);
        assert_eq!(
            kinds("<< <<( )>> >> >= >"),
            [
                (LtLt, "<<"),
                (LtLtParen, "<<("),
                (ParenGtGt, ")>>"),
                (GtGt, ">>"),
                (Ge, ">="),
                (Gt, ">")
            ]
        );
        assert_eq!(
            kinds("{| |} || | { }"),
            [
                (LBracePipe, "{|"),
                (PipeRBrace, "|}"),
                (OrOr, "||"),
                (Pipe, "|"),
                (LBrace, "{"),
                (RBrace, "}")
            ]
        );
    }

    #[test]
    fn terms() {
        assert_eq!(
            kinds(":a : ex: ex:b:c ex:%41\\.x"),
            [
                (PnameLn, ":a"),
                (PnameNs, ":"),
                (PnameNs, "ex:"),
                (PnameLn, "ex:b:c"),
                (PnameLn, "ex:%41\\.x")
            ]
        );
        assert_eq!(
            kinds("_:b1 _:a.b. $this ?é"),
            [
                (BlankNodeLabel, "_:b1"),
                (BlankNodeLabel, "_:a.b"),
                (Dot, "."),
                (Var2, "$this"),
                (Var1, "?é")
            ]
        );
        assert_eq!(
            kinds("\"x\"@en-GB \"y\"@ar--rtl"),
            [
                (String2, "\"x\""),
                (LangDir, "@en-GB"),
                (String2, "\"y\""),
                (LangDir, "@ar--rtl")
            ]
        );
        assert_eq!(
            kinds("'a\\'b' \"\" '''x''y''' \"\"\"a\n\"b\"\"\"\""),
            [
                (String1, "'a\\'b'"),
                (String2, "\"\""),
                (StringLong1, "'''x''y'''"),
                (StringLong2, "\"\"\"a\n\"b\"\"\""),
                (Unknown, "\""),
            ]
        );
        // an unterminated long quote is an empty string and what follows
        assert_eq!(
            kinds("\"\"\"a\"@en '''b'"),
            [
                (String2, "\"\""),
                (String2, "\"a\""),
                (LangDir, "@en"),
                (String1, "''"),
                (String1, "'b'"),
            ]
        );
        assert_eq!(
            kinds("( ) [\n] (# c\n) [] ()"),
            [
                (Nil, "( )"),
                (Anon, "[\n]"),
                (LParen, "("),
                (RParen, ")"),
                (Anon, "[]"),
                (Nil, "()")
            ]
        );
        assert_eq!(
            kinds("ex:p? ?"),
            [(PnameLn, "ex:p"), (Question, "?"), (Question, "?")]
        );
    }

    #[test]
    fn words_and_trivia() {
        let src = "\u{feff}SELECT * WHERE { ?s a ex:C } # done\r\n";
        assert_eq!(
            kinds(src),
            [
                (Word, "SELECT"),
                (Star, "*"),
                (Word, "WHERE"),
                (LBrace, "{"),
                (Var1, "?s"),
                (Word, "a"),
                (PnameLn, "ex:C"),
                (RBrace, "}")
            ]
        );
        let toks = lex(src, LexMode::Sparql);
        assert_eq!(toks[0].start, 3);
        let comment = toks.iter().find(|t| t.kind == Comment).unwrap();
        assert_eq!(comment.text(src), "# done");
        assert_eq!(toks.last().unwrap().kind, Eof);
        assert_eq!(
            kinds("GROUP_CONCAT isIRI"),
            [(Word, "GROUP_CONCAT"), (Word, "isIRI")]
        );
        assert_eq!(kinds("a-b"), [(Word, "a"), (Minus, "-"), (Word, "b")]);
        // never fails
        assert_eq!(
            kinds("§ & $ @ _"),
            [
                (Unknown, "§"),
                (Unknown, "&"),
                (Unknown, "$"),
                (Unknown, "@"),
                (Unknown, "_")
            ]
        );
        assert_eq!(
            kinds("'open\n'"),
            [(Unknown, "'"), (Word, "open"), (Unknown, "'")]
        );
    }

    #[test]
    fn prefix_labels() {
        for ok in ["a", "ex", "a.b", "a-1", "é", "foaf"] {
            assert!(is_pn_prefix(ok), "{ok}");
        }
        for bad in ["", "1a", "_a", "a.", ".a", "a:b", "a b", "-a"] {
            assert!(!is_pn_prefix(bad), "{bad}");
        }
    }
}

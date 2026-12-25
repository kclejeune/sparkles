//! The tokens of a query, with their positions.

use crate::error::{Pos, Result, syntax};
use crate::meter::Meter;

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    /// a keyword or a name without backticks
    Ident(String),
    Quoted(String),
    /// decimal digits
    Int(String),
    Float(f64),
    Str(String),
    Param(String),
    Punct(&'static str),
    End,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub pos: Pos,
    /// the byte range in the query text
    pub start: usize,
    pub end: usize,
}

static TWO: [&str; 9] = ["<=", ">=", "<>", "=~", "+=", "..", "::", "||", "!="];
static ONE: [&str; 21] = [
    "(", ")", "[", "]", "{", "}", ",", ".", ":", ";", "|", "=", "<", ">", "+", "-", "*", "/", "%",
    "^", "!",
];

/// A cursor over the characters of the text that counts lines and columns.
pub struct Chars<'a> {
    pub text: &'a str,
    pub at: usize,
    pub pos: Pos,
}

impl<'a> Chars<'a> {
    pub fn new(text: &'a str) -> Chars<'a> {
        Chars {
            text,
            at: 0,
            pos: Pos { line: 1, column: 1 },
        }
    }

    pub fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    pub fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    pub fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.at += c.len_utf8();
        if c == '\n' {
            self.pos.line += 1;
            self.pos.column = 1;
        } else {
            self.pos.column += 1;
        }
        Some(c)
    }

    fn skip(&mut self, n: usize) {
        for _ in 0..n {
            self.bump();
        }
    }

    /// Skip white space and comments.
    pub fn blank(&mut self) -> Result<()> {
        loop {
            let rest = self.rest();
            if rest.starts_with("//") {
                while self.peek().is_some_and(|c| c != '\n') {
                    self.bump();
                }
            } else if rest.starts_with("/*") {
                let pos = self.pos;
                self.skip(2);
                while !self.rest().starts_with("*/") {
                    if self.bump().is_none() {
                        return Err(syntax(pos, "UnexpectedSyntax", "the comment is not closed"));
                    }
                }
                self.skip(2);
            } else if self.peek().is_some_and(char::is_whitespace) {
                self.bump();
            } else {
                return Ok(());
            }
        }
    }

    pub fn word(&mut self) -> &'a str {
        let start = self.at;
        while self.peek().is_some_and(|c| c.is_alphanumeric() || c == '_') {
            self.bump();
        }
        &self.text[start..self.at]
    }
}

fn quoted(c: &mut Chars<'_>) -> Result<String> {
    let pos = c.pos;
    c.bump();
    let mut out = String::new();
    loop {
        match c.bump() {
            None => {
                return Err(syntax(
                    pos,
                    "UnexpectedSyntax",
                    "the backtick is not closed",
                ));
            }
            Some('`') if c.peek() == Some('`') => {
                c.bump();
                out.push('`');
            }
            Some('`') => return Ok(out),
            Some(x) => out.push(x),
        }
    }
}

fn string(c: &mut Chars<'_>) -> Result<String> {
    let start = c.pos;
    let quote = c.bump().unwrap_or('"');
    let mut out = String::new();
    loop {
        let pos = c.pos;
        match c.bump() {
            None => {
                return Err(syntax(
                    start,
                    "UnexpectedSyntax",
                    "the string is not closed",
                ));
            }
            Some(x) if x == quote => return Ok(out),
            Some('\\') => match c.bump() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('b') => out.push('\u{8}'),
                Some('f') => out.push('\u{c}'),
                Some(x @ ('\\' | '\'' | '"' | '`')) => out.push(x),
                Some(x @ ('u' | 'U')) => out.push(unicode(c, pos, if x == 'u' { 4 } else { 8 })?),
                _ => {
                    return Err(syntax(
                        pos,
                        "UnexpectedSyntax",
                        "the string has an unknown escape sequence",
                    ));
                }
            },
            Some(x) => out.push(x),
        }
    }
}

fn unicode(c: &mut Chars<'_>, pos: Pos, digits: usize) -> Result<char> {
    let bad = || {
        syntax(
            pos,
            "InvalidUnicodeLiteral",
            "the string has an invalid Unicode escape",
        )
    };
    let mut hex = |n: usize| -> Option<u32> {
        let text = c.rest().get(..n)?;
        let v = text
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
            .then(|| u32::from_str_radix(text, 16).ok())??;
        c.skip(n);
        Some(v)
    };
    let first = hex(digits).ok_or_else(bad)?;
    if (0xD800..0xDC00).contains(&first) {
        // a surrogate pair written as two `\u` escapes
        if !c.rest().starts_with("\\u") {
            return Err(bad());
        }
        c.skip(2);
        let mut hex = |n: usize| -> Option<u32> {
            let v = u32::from_str_radix(c.rest().get(..n)?, 16).ok()?;
            c.skip(n);
            Some(v)
        };
        let low = hex(4)
            .filter(|l| (0xDC00..0xE000).contains(l))
            .ok_or_else(bad)?;
        return char::from_u32(0x10000 + ((first - 0xD800) << 10) + (low - 0xDC00)).ok_or_else(bad);
    }
    char::from_u32(first).ok_or_else(bad)
}

fn number(c: &mut Chars<'_>) -> Result<Tok> {
    let pos = c.pos;
    let bad = || syntax(pos, "InvalidNumberLiteral", "the number is not valid");
    let start = c.at;
    let digits = |c: &mut Chars<'_>| {
        while c.peek().is_some_and(|x| x.is_ascii_digit()) {
            c.bump();
        }
    };
    let lower = c.rest().get(..2).map(str::to_ascii_lowercase);
    if let Some(radix) = match lower.as_deref() {
        Some("0x") => Some(16),
        Some("0o") => Some(8),
        _ => None,
    } {
        c.skip(2);
        let word = c.word();
        let n = u128::from_str_radix(word, radix).map_err(|_| bad())?;
        return Ok(Tok::Int(n.to_string()));
    }
    digits(c);
    let mut float = false;
    let rest = c.rest();
    if rest.starts_with('.') && rest[1..].starts_with(|x: char| x.is_ascii_digit()) {
        float = true;
        c.bump();
        digits(c);
    }
    let rest = c.rest();
    if rest.starts_with(['e', 'E']) {
        let after = rest[1..].strip_prefix(['+', '-']).unwrap_or(&rest[1..]);
        if after.starts_with(|x: char| x.is_ascii_digit()) {
            float = true;
            c.skip(rest.len() - after.len());
            digits(c);
        }
    }
    if c.peek().is_some_and(|x| x.is_alphanumeric() || x == '_') {
        return Err(bad());
    }
    let text = &c.text[start..c.at];
    if !float {
        let trimmed = text.trim_start_matches('0');
        return Ok(Tok::Int(
            if trimmed.is_empty() { "0" } else { trimmed }.to_string(),
        ));
    }
    let x: f64 = text.parse().map_err(|_| bad())?;
    if x.is_infinite() {
        return Err(syntax(
            pos,
            "FloatingPointOverflow",
            "the number is too large for a float",
        ));
    }
    Ok(Tok::Float(x))
}

/// The tokens after the prologue that `c` has read.
pub fn tokens(c: &mut Chars<'_>, meter: &mut Meter) -> Result<Vec<Token>> {
    let mut out = Vec::new();
    // the open brackets, true for a brace
    let mut open: Vec<bool> = Vec::new();
    meter.many(c.rest().len(), 1)?;
    loop {
        // the vector doubles when it is full
        meter.many(1, 2 * size_of::<Token>())?;
        c.blank()?;
        let (start, pos) = (c.at, c.pos);
        let tok = match c.peek() {
            None => Tok::End,
            Some('`') => Tok::Quoted(quoted(c)?),
            Some('"' | '\'') => Tok::Str(string(c)?),
            Some('$') => {
                c.bump();
                let name = if c.peek() == Some('`') {
                    quoted(c)?
                } else {
                    c.word().to_string()
                };
                if name.is_empty() {
                    return Err(syntax(
                        pos,
                        "UnexpectedSyntax",
                        "`$` needs a parameter name",
                    ));
                }
                Tok::Param(name)
            }
            Some(x) if x.is_ascii_digit() => {
                let key = open.last() == Some(&true)
                    && matches!(
                        out.last(),
                        Some(Token {
                            tok: Tok::Punct("{" | ","),
                            ..
                        })
                    );
                match number(c) {
                    // an entry of a map starts here, and its key has to be a name
                    Err(_) if key => {
                        return Err(syntax(
                            pos,
                            "UnexpectedSyntax",
                            "the key of a map cannot start with a digit",
                        ));
                    }
                    n => n?,
                }
            }
            Some('.') if c.rest()[1..].starts_with(|x: char| x.is_ascii_digit()) => number(c)?,
            Some(x) if x.is_alphabetic() || x == '_' => Tok::Ident(c.word().to_string()),
            Some(x) => {
                let rest = c.rest();
                let punct = TWO
                    .iter()
                    .chain(&ONE)
                    .copied()
                    .find(|p| rest.starts_with(p))
                    .ok_or_else(|| {
                        let detail = if x.is_ascii() {
                            "UnexpectedSyntax"
                        } else {
                            "InvalidUnicodeCharacter"
                        };
                        syntax(
                            pos,
                            detail,
                            format!("the character '{x}' is not part of Cypher"),
                        )
                    })?;
                c.skip(punct.len());
                match punct {
                    "(" | "[" | "{" => {
                        meter.many(1, 2)?;
                        open.push(punct == "{");
                    }
                    ")" | "]" | "}" => {
                        open.pop();
                    }
                    _ => {}
                }
                Tok::Punct(punct)
            }
        };
        let end = tok == Tok::End;
        out.push(Token {
            tok,
            pos,
            start,
            end: c.at,
        });
        if end {
            return Ok(out);
        }
    }
}

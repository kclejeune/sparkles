//! The tokens that the TCK's setup statements and results share.

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Name(String),
    Int(i128),
    Float(f64),
    Str(String),
    Punct(char),
}

pub fn lex(text: &str) -> Result<Vec<Tok>, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c == '/' && chars.get(i + 1) == Some(&'/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '\'' || c == '"' {
            let mut s = String::new();
            i += 1;
            loop {
                match chars.get(i) {
                    None => return Err(format!("an open string in {text}")),
                    Some(&x) if x == c => break,
                    Some('\\') => {
                        i += 1;
                        s.push(match chars.get(i) {
                            Some('n') => '\n',
                            Some('t') => '\t',
                            Some(&x) => x,
                            None => return Err(format!("an open escape in {text}")),
                        });
                    }
                    Some(&x) => s.push(x),
                }
                i += 1;
            }
            i += 1;
            out.push(Tok::Str(s));
        } else if c == '`' {
            let end = chars[i + 1..]
                .iter()
                .position(|x| *x == '`')
                .ok_or("an open name")?;
            out.push(Tok::Name(chars[i + 1..i + 1 + end].iter().collect()));
            i += end + 2;
        } else if c.is_ascii_digit() {
            let start = i;
            let mut float = false;
            while let Some(&x) = chars.get(i) {
                let digit = |at: usize| chars.get(at).is_some_and(char::is_ascii_digit);
                let exponent = matches!(x, 'e' | 'E')
                    && (digit(i + 1)
                        || (matches!(chars.get(i + 1), Some('-' | '+')) && digit(i + 2)));
                if x.is_ascii_digit() {
                    i += 1;
                } else if x == '.' && !float && digit(i + 1) {
                    float = true;
                    i += 1;
                } else if exponent {
                    float = true;
                    i += 2;
                } else {
                    break;
                }
            }
            let t: String = chars[start..i].iter().collect();
            out.push(if float {
                Tok::Float(t.parse().map_err(|e| format!("{t}: {e}"))?)
            } else {
                Tok::Int(t.parse().map_err(|e| format!("{t}: {e}"))?)
            });
        } else if c.is_alphabetic() || c == '_' {
            let start = i;
            while chars
                .get(i)
                .is_some_and(|x| x.is_alphanumeric() || *x == '_')
            {
                i += 1;
            }
            out.push(Tok::Name(chars[start..i].iter().collect()));
        } else {
            out.push(Tok::Punct(c));
            i += 1;
        }
    }
    Ok(out)
}

/// A position in a list of tokens.
pub struct Cursor {
    toks: Vec<Tok>,
    at: usize,
}

impl Cursor {
    pub fn new(text: &str) -> Result<Cursor, String> {
        Ok(Cursor {
            toks: lex(text)?,
            at: 0,
        })
    }

    pub fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.at)
    }

    pub fn take(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.at).cloned();
        self.at += 1;
        t
    }

    pub fn done(&self) -> bool {
        self.at >= self.toks.len()
    }

    pub fn at_punct(&self, c: char) -> bool {
        self.peek() == Some(&Tok::Punct(c))
    }

    /// Take `c` if it is next.
    pub fn punct(&mut self, c: char) -> bool {
        let found = self.at_punct(c);
        self.at += usize::from(found);
        found
    }

    pub fn need(&mut self, c: char) -> Result<(), String> {
        if self.punct(c) {
            Ok(())
        } else {
            Err(format!("'{c}' expected before {:?}", self.peek()))
        }
    }

    pub fn at_word(&self, word: &str) -> bool {
        matches!(self.peek(), Some(Tok::Name(n)) if n.eq_ignore_ascii_case(word))
    }

    pub fn word(&mut self, word: &str) -> bool {
        let found = self.at_word(word);
        self.at += usize::from(found);
        found
    }

    pub fn name(&mut self) -> Result<String, String> {
        match self.take() {
            Some(Tok::Name(n)) => Ok(n),
            t => Err(format!("a name expected, not {t:?}")),
        }
    }
}

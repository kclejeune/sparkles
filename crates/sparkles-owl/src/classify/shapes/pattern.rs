//! A string that an XML Schema regular expression matches, for the upper bound of a
//! data range with a `pattern` facet.
//!
//! The reader follows the grammar of XML Schema 1.1 Part 2 appendix G. It gives a
//! string only when the whole expression parses and the string is certainly in its
//! language, so a caller can replace the range by the one value. It gives nothing for
//! an expression it does not read in full: a category escape `\p{…}`, a class
//! subtraction, or an escape of a letter or digit that the grammar does not list. An
//! escaped punctuation character that the grammar does not list, such as `\~`, is read
//! as the character itself.

/// The most characters of a string the reader builds.
const MOST: usize = 1024;
/// The deepest nesting of groups the reader follows.
const DEPTH: usize = 64;

/// A character class escape of several characters.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Multi {
    /// `\s` and `\S`
    Space(bool),
    /// `\i` and `\I`
    Initial(bool),
    /// `\c` and `\C`
    Name(bool),
    /// `\d` and `\D`
    Digit(bool),
    /// `\w` and `\W`
    Word(bool),
}

impl Multi {
    fn of(c: char) -> Option<Multi> {
        Some(match c {
            's' => Multi::Space(true),
            'S' => Multi::Space(false),
            'i' => Multi::Initial(true),
            'I' => Multi::Initial(false),
            'c' => Multi::Name(true),
            'C' => Multi::Name(false),
            'd' => Multi::Digit(true),
            'D' => Multi::Digit(false),
            'w' => Multi::Word(true),
            'W' => Multi::Word(false),
            _ => return None,
        })
    }

    /// A character of the class. A lower case letter is a name character, a word
    /// character and no digit or space, `0` is a digit and no initial name character,
    /// and a space is no name character and no word character.
    fn member(self) -> char {
        match self {
            Multi::Space(true) | Multi::Name(false) | Multi::Word(false) => ' ',
            Multi::Digit(true) | Multi::Initial(false) => '0',
            Multi::Space(false)
            | Multi::Initial(true)
            | Multi::Name(true)
            | Multi::Digit(false)
            | Multi::Word(true) => 'a',
        }
    }

    /// Whether `c`, an ASCII letter, an ASCII digit or a space, is in the class.
    fn holds(self, c: char) -> bool {
        let (inside, positive) = match self {
            Multi::Space(p) => (c == ' ', p),
            Multi::Initial(p) => (c.is_ascii_alphabetic(), p),
            Multi::Name(p) | Multi::Word(p) => (c.is_ascii_alphanumeric(), p),
            Multi::Digit(p) => (c.is_ascii_digit(), p),
        };
        inside == positive
    }
}

/// A part of a character group.
enum Part {
    One(char),
    Range(char, char),
    Multi(Multi),
    /// a part the reader cannot test a character against
    Other,
}

/// A single character or an escape inside or outside a group.
enum Escape {
    One(char),
    Multi(Multi),
    Other,
}

struct Reader<'a> {
    rest: std::str::Chars<'a>,
}

/// The characters a negated group is tested against, each one unambiguous for the
/// classes of [`Multi::holds`].
const CANDIDATES: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 ";

/// Whether `c` is a character of XML 1.0, which the value space of `xsd:string` holds.
fn xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | ' '..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..)
}

impl Reader<'_> {
    fn peek(&self) -> Option<char> {
        self.rest.clone().next()
    }

    fn peek2(&self) -> Option<char> {
        self.rest.clone().nth(1)
    }

    /// An escape after its backslash. `None` for one the grammar and the reader's one
    /// lenient reading do not allow.
    fn escape(&mut self) -> Option<Escape> {
        let c = self.rest.next()?;
        Some(match c {
            'n' => Escape::One('\n'),
            'r' => Escape::One('\r'),
            't' => Escape::One('\t'),
            'p' | 'P' => {
                // a category or a block, which the reader does not test characters against
                if self.rest.next()? != '{' {
                    return None;
                }
                let mut any = false;
                loop {
                    match self.rest.next()? {
                        '}' => break,
                        c if c.is_ascii_alphanumeric() || c == '-' => any = true,
                        _ => return None,
                    }
                }
                if !any {
                    return None;
                }
                Escape::Other
            }
            c => match Multi::of(c) {
                Some(m) => Escape::Multi(m),
                None if c.is_ascii_punctuation() => Escape::One(c),
                None => return None,
            },
        })
    }

    /// A character group after its `[`, to its `]`: a character of it, or `None` inside
    /// when the reader finds none. The outer `None` is an expression it does not read.
    fn group(&mut self) -> Option<Option<char>> {
        let negated = self.peek() == Some('^');
        if negated {
            self.rest.next();
        }
        let mut parts: Vec<Part> = Vec::new();
        loop {
            let c = self.rest.next()?;
            let first = match c {
                ']' if !parts.is_empty() => break,
                '[' | ']' => return None,
                '\\' => self.escape()?,
                c => Escape::One(c),
            };
            let Escape::One(lo) = first else {
                parts.push(match first {
                    Escape::Multi(m) => Part::Multi(m),
                    _ => Part::Other,
                });
                // a class escape is no end of a range
                if self.peek() == Some('-') && self.peek2() != Some(']') {
                    return None;
                }
                continue;
            };
            if self.peek() != Some('-') {
                parts.push(Part::One(lo));
                continue;
            }
            match self.peek2()? {
                // a hyphen that ends the group is a character of it
                ']' => parts.push(Part::One(lo)),
                // a class subtraction
                '[' => return None,
                _ => {
                    self.rest.next();
                    let hi = match self.rest.next()? {
                        '\\' => match self.escape()? {
                            Escape::One(c) => c,
                            _ => return None,
                        },
                        '[' | ']' => return None,
                        c => c,
                    };
                    if lo > hi {
                        return None;
                    }
                    parts.push(Part::Range(lo, hi));
                }
            }
        }
        if !negated {
            return Some(parts.iter().find_map(|p| match *p {
                Part::One(c) | Part::Range(c, _) => Some(c),
                Part::Multi(m) => Some(m.member()),
                Part::Other => None,
            }));
        }
        if parts.iter().any(|p| matches!(p, Part::Other)) {
            return Some(None);
        }
        Some(CANDIDATES.chars().find(|&c| {
            parts.iter().all(|p| match *p {
                Part::One(x) => x != c,
                Part::Range(lo, hi) => c < lo || c > hi,
                Part::Multi(m) => !m.holds(c),
                Part::Other => false,
            })
        }))
    }

    /// The least number of repetitions of a quantifier, 1 without one.
    fn quantifier(&mut self) -> Option<usize> {
        Some(match self.peek() {
            Some('?' | '*') => {
                self.rest.next();
                0
            }
            Some('+') => {
                self.rest.next();
                1
            }
            Some('{') => {
                self.rest.next();
                let number = |r: &mut Self| -> Option<Option<usize>> {
                    let mut n: Option<usize> = None;
                    while let Some(d) = r.peek().and_then(|c| c.to_digit(10)) {
                        r.rest.next();
                        n = Some(n.unwrap_or(0).checked_mul(10)?.checked_add(d as usize)?);
                    }
                    Some(n)
                };
                let least = number(self)??;
                match self.rest.next()? {
                    '}' => {}
                    ',' => {
                        let most = number(self)?;
                        if most.is_some_and(|m| m < least) || self.rest.next()? != '}' {
                            return None;
                        }
                    }
                    _ => return None,
                }
                least
            }
            _ => 1,
        })
    }

    /// An expression to its end or to the `)` that closes its group, which stays
    /// unread: a string it matches, or `None` inside when the reader finds none.
    fn expression(&mut self, depth: usize) -> Option<Option<String>> {
        let mut found: Option<String> = None;
        loop {
            let branch = self.branch(depth)?;
            if found.is_none() {
                found = branch;
            }
            match self.peek() {
                Some('|') => {
                    self.rest.next();
                }
                _ => return Some(found),
            }
        }
    }

    fn branch(&mut self, depth: usize) -> Option<Option<String>> {
        let mut out = Some(String::new());
        loop {
            let atom: Option<String> = match self.peek() {
                None | Some('|' | ')') => return Some(out),
                Some('(') => {
                    if depth == DEPTH {
                        return None;
                    }
                    self.rest.next();
                    let inner = self.expression(depth + 1)?;
                    if self.rest.next()? != ')' {
                        return None;
                    }
                    inner
                }
                Some('[') => {
                    self.rest.next();
                    self.group()?.map(String::from)
                }
                Some('.') => {
                    self.rest.next();
                    Some("a".to_owned())
                }
                Some('\\') => {
                    self.rest.next();
                    match self.escape()? {
                        Escape::One(c) => Some(c.to_string()),
                        Escape::Multi(m) => Some(m.member().to_string()),
                        Escape::Other => None,
                    }
                }
                // a quantifier without an atom, or a bracket or brace out of place
                Some('?' | '*' | '+' | '{' | '}' | ']') => return None,
                Some(c) => {
                    self.rest.next();
                    Some(c.to_string())
                }
            };
            let least = self.quantifier()?;
            out = match (out, atom) {
                (Some(o), _) if least == 0 => Some(o),
                (Some(mut o), Some(a)) => {
                    if a.len().checked_mul(least)?.checked_add(o.len())? > MOST {
                        return None;
                    }
                    for _ in 0..least {
                        o.push_str(&a);
                    }
                    Some(o)
                }
                _ => None,
            };
        }
    }
}

/// A string of the value space of `xsd:string` that `pattern` matches, or `None` when
/// the reader finds none or does not read the expression in full.
pub(super) fn witness(pattern: &str) -> Option<String> {
    if pattern.len() > 4 * MOST {
        return None;
    }
    let mut r = Reader {
        rest: pattern.chars(),
    };
    let found = r.expression(0)?;
    // a `)` without its group
    if r.rest.next().is_some() {
        return None;
    }
    found.filter(|w| w.chars().all(xml_char))
}

#[cfg(test)]
mod tests {
    use super::witness;

    #[test]
    fn a_witness_is_a_string_of_the_language() {
        for (pattern, expected) in [
            ("[A-Z]", "A"),
            ("([ACGT]{3})+", "AAA"),
            ("([ACGT])+", "A"),
            (r"([ACGTUWSMKRYBDHVN\-]+|\~[0-9]*|\.|!|\^)", "A"),
            ("", ""),
            ("a*", ""),
            ("a?b", "b"),
            ("ab{2,3}c", "abbc"),
            ("x{0}y", "y"),
            (r"\d{3}-\d{2}", "000-00"),
            (r"\s\S\i\I\c\C\d\D\w\W", " aa0a 0aa "),
            ("[^a-c]", "d"),
            (r"[^\w]", " "),
            (r"[^\s\d]", "a"),
            ("[a-]", "a"),
            ("[-a]", "-"),
            (r"[\]]", "]"),
            ("a|b", "a"),
            ("(a|b)(c|d)", "ac"),
            ("^$", "^$"),
            (".", "a"),
            (r"\p{Lu}|z", "z"),
            (r"\p{Lu}*z", "z"),
            (r"[\p{L}x]", "x"),
        ] {
            assert_eq!(witness(pattern).as_deref(), Some(expected), "{pattern}");
        }
    }

    #[test]
    fn an_expression_the_reader_does_not_read_gives_nothing() {
        for pattern in [
            // no string found
            r"\p{Lu}",
            r"[^\p{L}]",
            r"[^\s\S]",
            r"a[^\s\S]",
            // not an expression of the grammar
            "(",
            ")",
            "a)",
            "(a",
            "[",
            "[]",
            "[a",
            "[z-a]",
            "*a",
            "a{2,1}",
            "a{",
            "a{x}",
            "a}",
            "a]",
            r"\b",
            r"\",
            r"\p{}",
            r"\p{L",
            // a class subtraction
            "[a-z-[aeiou]]",
            // a range from a class escape
            r"[\d-z]",
        ] {
            assert_eq!(witness(pattern), None, "{pattern}");
        }
        assert_eq!(witness(&"a".repeat(2000)), None);
        assert_eq!(witness("a{2000}"), None);
        assert_eq!(witness(&"(".repeat(100)), None);
    }
}

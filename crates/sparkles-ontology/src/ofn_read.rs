//! The functional-style syntax reader (structural specification §3–§10, with the
//! grammar of its Appendix 1).
//!
//! [`Reader`] reads an ontology document one axiom at a time: [`Reader::new`] reads the
//! prefix declarations and the ontology header, and the reader is then an iterator over
//! the axioms, so a caller that maps each axiom to triples holds one axiom at a time.
//! [`parse`] collects a whole [`Document`], and [`parse_parallel`] collects it on several
//! threads with the same answer. [`triples`] maps a document to RDF with the forward
//! mapping of [`crate::write`].
//!
//! The prefixes `owl:`, `rdf:`, `rdfs:` and `xsd:` are predefined, and a document may
//! declare them again. A literal typed `rdf:PlainLiteral` is read as the plain or
//! language-tagged literal it stands for (§5.7). Every axiom is checked with
//! [`crate::validate::axiom`], so that what the reader returns can be written to triples.
//! Errors name the line and column of the token they are about.

use crate::model::*;
use crate::vocab;
use std::collections::BTreeSet;
use std::fmt;

/// Maximum expression nesting depth accepted by the functional-style syntax reader.
/// Real-world ontologies (e.g., ORE 2015, up to ~208 levels) can nest expressions past
/// 128 levels, so the expression parsers run iteratively on an explicit heap stack up to
/// this stack-verified bound (covering parse, `Ord` comparison, and `Drop` on a 2 MiB
/// stack) and return a `ParseError` beyond it.
const MAX_OFN_NESTING: usize = 512;

/// A syntax error, with the 1-based line and column (in characters) where it was found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    pub line: usize,
    pub column: usize,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "line {}, column {}: {}",
            self.line, self.column, self.message
        )
    }
}

impl std::error::Error for ParseError {}

/// A whole ontology document.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Document {
    /// the prefix declarations, in document order (the predefined ones are not listed)
    pub prefixes: Vec<(String, String)>,
    pub header: Header,
    /// the axioms in document order; an axiom written twice is listed twice
    pub axioms: Vec<Axiom>,
    /// the SWRL rules (`DLSafeRule`) passed over when [`Options::skip_rules`] is set;
    /// otherwise `DLSafeRule` axioms are parsed into [`Document::axioms`]
    pub rules: usize,
}

/// What a read accepts beyond the default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// pass over SWRL rules and count them in [`Document::rules`] instead of parsing them
    /// into [`AxiomKind::DlSafeRule`] axioms
    pub skip_rules: bool,
}

/// Read a whole document.
pub fn parse(text: &str) -> Result<Document, ParseError> {
    parse_with(text, Options::default())
}

/// Read a whole document with `options`.
pub fn parse_with(text: &str, options: Options) -> Result<Document, ParseError> {
    let mut r = Reader::new(text)?.with(options);
    let mut axioms = Vec::new();
    for ax in r.by_ref() {
        axioms.push(ax?);
    }
    Ok(Document {
        prefixes: r.prefixes,
        header: r.header,
        axioms,
        rules: r.rules,
    })
}

/// The fewest bytes a document needs before [`parse_parallel`] cuts it, and the fewest
/// each chunk takes.
const PARALLEL_MIN_CHUNK: usize = if cfg!(test) { 64 } else { 256 * 1024 };

/// Read a whole document on up to `threads` threads, with the answer of [`parse`],
/// errors included. After the header the text is cut into chunks at lines that begin
/// with a letter, as an axiom's keyword does, and each chunk is read on a thread of its
/// own with the header's prefixes. A chunk must end right after an axiom, and the last
/// one after the ontology's closing `)`. The axioms of the chunks are joined in order.
///
/// A cut inside a string that spans lines leaves the chunk before it ending inside the
/// string, which is an error. Whenever a chunk fails, the document is read again by
/// [`parse`], whose answer or error is returned, so a cut never changes the answer.
pub fn parse_parallel(text: &str, threads: usize) -> Result<Document, ParseError> {
    parse_parallel_with(text, threads, Options::default())
}

/// [`parse_parallel`] with `options`.
pub fn parse_parallel_with(
    text: &str,
    threads: usize,
    options: Options,
) -> Result<Document, ParseError> {
    match chunked(text, threads, options) {
        Some(d) => Ok(d),
        None => parse_with(text, options),
    }
}

/// The document read in chunks on up to `threads` threads, or `None` when it has fewer
/// than two chunks or a chunk fails.
fn chunked(text: &str, threads: usize, options: Options) -> Option<Document> {
    let chunks = threads.min(text.len() / PARALLEL_MIN_CHUNK);
    if chunks <= 1 {
        return None;
    }
    let mut r = Reader::new(text).ok()?.with(options);
    // the start of the first axiom, which the preamble may have read ahead
    let body = match &r.peeked {
        Some((_, at)) => *at,
        None => r.pos,
    };
    let full = r.text;
    let mut bounds = vec![body];
    for k in 1..chunks {
        let target = (body + (full.len() - body) * k / chunks).max(*bounds.last().unwrap_or(&0));
        let Some(cut) = line_start(full, target) else {
            break;
        };
        if cut > *bounds.last().unwrap_or(&0) {
            bounds.push(cut);
        }
    }
    bounds.push(full.len());
    if bounds.len() <= 2 {
        return None;
    }
    let parts: Vec<Option<(Vec<Axiom>, usize)>> = std::thread::scope(|s| {
        let handles: Vec<_> = bounds
            .windows(2)
            .enumerate()
            .map(|(i, w)| {
                let (start, end, last) = (w[0], w[1], i + 2 == bounds.len());
                let r = &r;
                s.spawn(move || r.chunk(start, end, last))
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
            .collect()
    });
    let mut axioms = Vec::new();
    let mut rules = 0;
    for p in parts {
        let (a, n) = p?;
        axioms.extend(a);
        rules += n;
    }
    Some(Document {
        prefixes: std::mem::take(&mut r.prefixes),
        header: std::mem::take(&mut r.header),
        axioms,
        rules,
    })
}

/// The first position at or after `at` that starts a line beginning with an ASCII
/// letter.
fn line_start(text: &str, at: usize) -> Option<usize> {
    let b = text.as_bytes();
    let mut i = at;
    while let Some(n) = b
        .get(i..)
        .and_then(|rest| rest.iter().position(|&c| c == b'\n'))
    {
        let next = i + n + 1;
        if b.get(next).is_some_and(u8::is_ascii_alphabetic) {
            return Some(next);
        }
        i = next;
    }
    None
}

/// Error returned by [`parse_axiom_bounded`] when parsing fails or resolved term bytes
/// exceed the caller's budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoundedParseError {
    Parse { error: ParseError, used: usize },
    Budget { used: usize, attempted: usize },
}

/// Read one axiom, such as `SubClassOf(ex:A ex:B)`, with `prefixes` and the predefined
/// ones (a prefix of `prefixes` wins over a predefined one of the same name).
pub fn parse_axiom(text: &str, prefixes: &[(String, String)]) -> Result<Axiom, ParseError> {
    let mut r = Reader::one(text, prefixes);
    let ax = r.axiom()?;
    r.end("axiom")?;
    Ok(ax)
}

/// Read one axiom while charging every resolved IRI and prefixed-name expansion before
/// allocating its owned string, returning `(axiom, resolved_bytes)` on success.
pub fn parse_axiom_bounded(
    text: &str,
    prefixes: &[(String, String)],
    max_bytes: usize,
) -> Result<(Axiom, usize), BoundedParseError> {
    let mut r = Reader::one(text, prefixes);
    r.byte_budget = Some(max_bytes);
    match r.axiom().and_then(|ax| r.end("axiom").map(|()| ax)) {
        Ok(ax) => Ok((ax, r.bytes_used)),
        Err(error) => {
            if r.budget_exceeded {
                Err(BoundedParseError::Budget {
                    used: r.bytes_used,
                    attempted: r.bytes_attempted,
                })
            } else {
                Err(BoundedParseError::Parse {
                    error,
                    used: r.bytes_used,
                })
            }
        }
    }
}

/// Read one class expression, such as `ObjectSomeValuesFrom(ex:p ex:A)`, with
/// `prefixes` as [`parse_axiom`] reads them.
pub fn parse_class_expression(
    text: &str,
    prefixes: &[(String, String)],
) -> Result<ClassExpression, ParseError> {
    let mut r = Reader::one(text, prefixes);
    let c = r.class_expression()?;
    r.end("class expression")?;
    Ok(c)
}

impl<'a> Reader<'a> {
    /// A reader of one value of `text` with `prefixes` and the predefined ones, borrowing
    /// `prefixes` directly without cloning the map.
    fn one(text: &'a str, prefixes: &'a [(String, String)]) -> Reader<'a> {
        Reader {
            text,
            pos: 0,
            peeked: None,
            last: 0,
            borrowed_names: prefixes,
            names: Vec::new(),
            prefixes: Vec::new(),
            header: Header::default(),
            depth: 0,
            done: false,
            options: Options::default(),
            rules: 0,
            byte_budget: None,
            bytes_used: 0,
            bytes_attempted: 0,
            budget_exceeded: false,
        }
    }

    /// The end of the text, after one value.
    fn end(&mut self, what: &str) -> Result<(), ParseError> {
        match Reader::take(self)? {
            Tok::End => Ok(()),
            t => Err(self.error(format!(
                "expected the end of the {what}, found {}",
                t.describe()
            ))),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Tok<'a> {
    Open,
    Close,
    Equals,
    Carets,
    /// a full IRI, without its angle brackets
    Full(&'a str),
    /// a prefixed name or a keyword: a keyword has no colon
    Name(&'a str),
    /// a quoted string, unescaped
    Str(String),
    /// a language tag, without its `@`
    Lang(&'a str),
    /// a blank node label, without its `_:`
    Node(&'a str),
    Int(&'a str),
    End,
}

impl Tok<'_> {
    fn describe(&self) -> String {
        match self {
            Tok::Open => "'('".into(),
            Tok::Close => "')'".into(),
            Tok::Equals => "'='".into(),
            Tok::Carets => "'^^'".into(),
            Tok::Full(i) => format!("<{i}>"),
            Tok::Name(n) => format!("'{n}'"),
            Tok::Str(_) => "a quoted string".into(),
            Tok::Lang(l) => format!("'@{l}'"),
            Tok::Node(n) => format!("'_:{n}'"),
            Tok::Int(n) => format!("'{n}'"),
            Tok::End => "the end of the document".into(),
        }
    }
}

/// The characters that end a prefixed name, a keyword or a number.
fn ends_name(c: char) -> bool {
    c.is_whitespace() || "()=\"<>^#@".contains(c)
}

/// A reader of one ontology document.
pub struct Reader<'a> {
    text: &'a str,
    pos: usize,
    /// the token read ahead, and its start
    peeked: Option<(Tok<'a>, usize)>,
    /// the start of the last token taken
    last: usize,
    /// caller-supplied or parent-chunk prefixes borrowed without cloning
    borrowed_names: &'a [(String, String)],
    /// document-declared prefixes that take precedence over `borrowed_names` and standard ones
    names: Vec<(String, String)>,
    prefixes: Vec<(String, String)>,
    header: Header,
    depth: usize,
    done: bool,
    options: Options,
    /// the SWRL rules passed over
    rules: usize,
    /// optional cumulative byte budget for resolved IRIs during single-axiom parsing
    byte_budget: Option<usize>,
    bytes_used: usize,
    bytes_attempted: usize,
    budget_exceeded: bool,
}

impl<'a> Reader<'a> {
    /// Read the prefix declarations and the ontology header, up to the first axiom.
    pub fn new(text: &'a str) -> Result<Reader<'a>, ParseError> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut r = Reader {
            text,
            pos: 0,
            peeked: None,
            last: 0,
            borrowed_names: &[],
            names: Vec::new(),
            prefixes: Vec::new(),
            header: Header::default(),
            depth: 0,
            done: false,
            options: Options::default(),
            rules: 0,
            byte_budget: None,
            bytes_used: 0,
            bytes_attempted: 0,
            budget_exceeded: false,
        };
        r.preamble()?;
        Ok(r)
    }

    /// The reader with `options` for the axioms after the header.
    pub fn with(mut self, options: Options) -> Reader<'a> {
        self.options = options;
        self
    }

    /// The axioms of `text[start..end]`, read with this reader's prefixes, or `None` when
    /// the chunk does not end right after an axiom (after the ontology's end when `last`)
    /// or holds an error.
    fn chunk(&self, start: usize, end: usize, last: bool) -> Option<(Vec<Axiom>, usize)> {
        let mut c = Reader {
            text: &self.text[..end],
            pos: start,
            peeked: None,
            last: start,
            borrowed_names: &self.names,
            names: Vec::new(),
            prefixes: Vec::new(),
            header: Header::default(),
            depth: 0,
            done: false,
            options: self.options,
            rules: 0,
            byte_budget: None,
            bytes_used: 0,
            bytes_attempted: 0,
            budget_exceeded: false,
        };
        let mut out = Vec::new();
        if last {
            for ax in c.by_ref() {
                out.push(ax.ok()?);
            }
            return Some((out, c.rules));
        }
        loop {
            match c.peek().ok()? {
                Tok::End => return Some((out, c.rules)),
                Tok::Close => return None,
                _ => {}
            }
            c.depth = 0;
            if c.skip_rule().ok()? {
                continue;
            }
            out.push(c.axiom().ok()?);
        }
    }

    /// The SWRL rules passed over so far.
    pub fn rules(&self) -> usize {
        self.rules
    }

    /// Passes over a SWRL rule, `DLSafeRule(…)`, when one comes next and the options
    /// say so, with its parentheses balanced, and says whether it did.
    fn skip_rule(&mut self) -> Result<bool, ParseError> {
        if !self.options.skip_rules || !self.at_keyword("DLSafeRule")? {
            return Ok(false);
        }
        self.take()?;
        self.open()?;
        let mut depth = 1usize;
        while depth > 0 {
            match self.take()? {
                Tok::Open => depth += 1,
                Tok::Close => depth -= 1,
                Tok::End => return Err(self.error("a rule is not closed with ')'")),
                _ => {}
            }
        }
        self.rules += 1;
        Ok(true)
    }

    /// The prefix declarations, in document order.
    pub fn prefixes(&self) -> &[(String, String)] {
        &self.prefixes
    }

    /// The ontology header.
    pub fn header(&self) -> &Header {
        &self.header
    }

    // ---- errors and positions

    fn error_at(&self, at: usize, message: impl Into<String>) -> ParseError {
        let before = &self.text[..at.min(self.text.len())];
        let line = before.matches('\n').count() + 1;
        let column = before
            .rsplit_once('\n')
            .map_or(before, |(_, l)| l)
            .chars()
            .count()
            + 1;
        ParseError {
            line,
            column,
            message: message.into(),
        }
    }

    fn error(&self, message: impl Into<String>) -> ParseError {
        self.error_at(self.last, message)
    }

    // ---- the lexer

    fn skip_space(&mut self) {
        let b = self.text.as_bytes();
        while self.pos < b.len() {
            match b[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                b'#' => {
                    while self.pos < b.len() && b[self.pos] != b'\n' {
                        self.pos += 1;
                    }
                }
                _ => {
                    // other Unicode white space
                    let c = self.text[self.pos..].chars().next().unwrap_or('x');
                    if c.is_whitespace() {
                        self.pos += c.len_utf8();
                    } else {
                        break;
                    }
                }
            }
        }
    }

    fn lex(&mut self) -> Result<(Tok<'a>, usize), ParseError> {
        self.skip_space();
        let start = self.pos;
        let rest = &self.text[self.pos..];
        let Some(c) = rest.chars().next() else {
            return Ok((Tok::End, start));
        };
        let tok = match c {
            '(' => {
                self.pos += 1;
                Tok::Open
            }
            ')' => {
                self.pos += 1;
                Tok::Close
            }
            '=' => {
                self.pos += 1;
                Tok::Equals
            }
            '^' => {
                if !rest.starts_with("^^") {
                    return Err(self.error_at(start, "'^' is not followed by '^'"));
                }
                self.pos += 2;
                Tok::Carets
            }
            '<' => {
                let Some(end) = rest.find('>') else {
                    return Err(self.error_at(start, "an IRI is not closed with '>'"));
                };
                let iri = &rest[1..end];
                if let Some(bad) = iri.chars().find(|c| c.is_whitespace() || *c == '<') {
                    return Err(self.error_at(
                        start,
                        format!("an IRI holds the character {bad:?}, or is not closed with '>'"),
                    ));
                }
                self.pos += end + 1;
                Tok::Full(iri)
            }
            '"' => {
                let mut s = String::new();
                let mut chars = rest.char_indices().skip(1);
                loop {
                    match chars.next() {
                        None => return Err(self.error_at(start, "a string is not closed")),
                        Some((i, '"')) => {
                            self.pos += i + 1;
                            break;
                        }
                        Some((_, '\\')) => match chars.next() {
                            Some((_, c @ ('"' | '\\'))) => s.push(c),
                            Some((i, c)) => {
                                return Err(self.error_at(
                                    start + i,
                                    format!(
                                        "'\\{c}' is not an escape of the syntax, which escapes only '\"' and '\\'"
                                    ),
                                ));
                            }
                            None => return Err(self.error_at(start, "a string is not closed")),
                        },
                        Some((_, c)) => s.push(c),
                    }
                }
                Tok::Str(s)
            }
            '@' => {
                let end = rest[1..]
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
                    .map_or(rest.len(), |e| e + 1);
                if end == 1 {
                    return Err(self.error_at(start, "'@' is not followed by a language tag"));
                }
                self.pos += end;
                Tok::Lang(&rest[1..end])
            }
            _ if rest.starts_with("_:") => {
                let end = rest[2..].find(ends_name).map_or(rest.len(), |e| e + 2);
                if end == 2 {
                    return Err(self.error_at(start, "'_:' is not followed by a label"));
                }
                self.pos += end;
                Tok::Node(&rest[2..end])
            }
            _ => {
                let end = rest.find(ends_name).unwrap_or(rest.len());
                if end == 0 {
                    return Err(self.error_at(start, format!("unexpected character {c:?}")));
                }
                self.pos += end;
                let word = &rest[..end];
                if word.bytes().all(|b| b.is_ascii_digit()) {
                    Tok::Int(word)
                } else {
                    Tok::Name(word)
                }
            }
        };
        Ok((tok, start))
    }

    fn peek(&mut self) -> Result<&Tok<'a>, ParseError> {
        if self.peeked.is_none() {
            self.peeked = Some(self.lex()?);
        }
        Ok(&self.peeked.as_ref().expect("a token read ahead").0)
    }

    fn take(&mut self) -> Result<Tok<'a>, ParseError> {
        let (t, at) = match self.peeked.take() {
            Some(x) => x,
            None => self.lex()?,
        };
        self.last = at;
        Ok(t)
    }

    fn expect(&mut self, want: Tok<'static>) -> Result<(), ParseError> {
        let t = self.take()?;
        if t == want {
            Ok(())
        } else {
            Err(self.error(format!(
                "expected {}, found {}",
                want.describe(),
                t.describe()
            )))
        }
    }

    fn open(&mut self) -> Result<(), ParseError> {
        self.expect(Tok::Open)
    }

    fn close(&mut self) -> Result<(), ParseError> {
        self.expect(Tok::Close)
    }

    fn at_close(&mut self) -> Result<bool, ParseError> {
        Ok(matches!(self.peek()?, Tok::Close))
    }

    /// Whether the next token is the keyword `k`.
    fn at_keyword(&mut self, k: &str) -> Result<bool, ParseError> {
        Ok(matches!(self.peek()?, Tok::Name(n) if *n == k))
    }

    // ---- IRIs

    fn lookup_prefix(&self, prefix: &str) -> Option<&str> {
        if let Some((_, ns)) = self.names.iter().rev().find(|(p, _)| p == prefix) {
            return Some(ns.as_str());
        }
        if let Some((_, ns)) = self.borrowed_names.iter().rev().find(|(p, _)| p == prefix) {
            return Some(ns.as_str());
        }
        crate::STANDARD_PREFIXES
            .iter()
            .rev()
            .find(|(p, _)| *p == prefix)
            .map(|(_, ns)| *ns)
    }

    fn charge_bytes(&mut self, bytes: usize) -> Result<(), ParseError> {
        if let Some(limit) = self.byte_budget {
            let next = self.bytes_used.saturating_add(bytes);
            if next > limit {
                self.budget_exceeded = true;
                self.bytes_attempted = next;
                return Err(self.error(format!(
                    "resolved term bytes exceeded the {limit} byte budget"
                )));
            }
            self.bytes_used = next;
        }
        Ok(())
    }

    fn full_iri(&mut self, s: &str) -> Result<Iri, ParseError> {
        self.charge_bytes(s.len())?;
        parse_iri(s).map_err(|e| self.error(e.0))
    }

    /// The IRI of a prefixed name.
    fn expand(&mut self, name: &str) -> Result<Iri, ParseError> {
        let Some((prefix, local)) = name.split_once(':') else {
            return Err(self.error(format!("expected an IRI, found the keyword '{name}'")));
        };
        let Some(ns_len) = self.lookup_prefix(prefix).map(str::len) else {
            return Err(self.error(format!("the prefix '{prefix}:' is not declared")));
        };
        let est_len = ns_len.saturating_add(local.len());
        self.charge_bytes(est_len)?;
        let ns = self.lookup_prefix(prefix).expect("checked");
        let mut s = String::with_capacity(est_len);
        s.push_str(ns);
        // the escapes of a local name (PN_LOCAL_ESC) stand for the character
        let mut chars = local.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some(c) => s.push(c),
                    None => return Err(self.error("a local name ends with '\\'")),
                }
            } else {
                s.push(c);
            }
        }
        parse_iri(&s).map_err(|e| self.error(e.0))
    }

    fn iri(&mut self) -> Result<Iri, ParseError> {
        match self.take()? {
            Tok::Full(s) => self.full_iri(s),
            Tok::Name(n) => self.expand(n),
            t => Err(self.error(format!("expected an IRI, found {}", t.describe()))),
        }
    }

    /// Whether the next token is an IRI.
    fn at_iri(&mut self) -> Result<bool, ParseError> {
        Ok(match self.peek()? {
            Tok::Full(_) => true,
            Tok::Name(n) => n.contains(':'),
            _ => false,
        })
    }

    /// The keyword of a constructor, followed by its `(`.
    fn keyword(&mut self) -> Result<&'a str, ParseError> {
        match self.take()? {
            Tok::Name(n) if !n.contains(':') => {
                self.open()?;
                Ok(n)
            }
            t => Err(self.error(format!("expected a keyword, found {}", t.describe()))),
        }
    }

    fn check_depth(&self, depth: usize) -> Result<(), ParseError> {
        if depth > MAX_OFN_NESTING {
            return Err(self.error(format!(
                "expressions nest more than {MAX_OFN_NESTING} levels deep"
            )));
        }
        Ok(())
    }

    fn nesting(&mut self) -> Result<(), ParseError> {
        self.depth += 1;
        if self.depth > crate::MAX_NESTING {
            return Err(self.error(format!(
                "annotations nest more than {} levels deep",
                crate::MAX_NESTING
            )));
        }
        Ok(())
    }

    // ---- the preamble

    fn preamble(&mut self) -> Result<(), ParseError> {
        while self.at_keyword("Prefix")? {
            self.take()?;
            self.open()?;
            let name = match self.take()? {
                Tok::Name(n) if n.ends_with(':') && n.matches(':').count() == 1 => {
                    n.trim_end_matches(':').to_string()
                }
                t => {
                    return Err(self.error(format!(
                        "expected a prefix name such as 'ex:' or ':', found {}",
                        t.describe()
                    )));
                }
            };
            self.expect(Tok::Equals)?;
            let ns = match self.take()? {
                Tok::Full(s) => self.full_iri(s)?.into_string(),
                t => {
                    return Err(self.error(format!(
                        "expected the prefix's IRI in angle brackets, found {}",
                        t.describe()
                    )));
                }
            };
            self.close()?;
            self.prefixes.push((name.clone(), ns.clone()));
            self.names.push((name, ns));
        }
        match self.take()? {
            Tok::Name("Ontology") => self.open()?,
            t => {
                return Err(self.error(format!(
                    "expected 'Ontology(' after the prefix declarations, found {}",
                    t.describe()
                )));
            }
        }
        if self.at_iri()? {
            self.header.iri = Some(self.iri()?);
            if self.at_iri()? {
                self.header.version_iri = Some(self.iri()?);
            }
        }
        while self.at_keyword("Import")? {
            self.take()?;
            self.open()?;
            let i = self.iri()?;
            self.close()?;
            self.header.imports.insert(i);
        }
        while self.at_keyword("Annotation")? {
            let a = self.annotation()?;
            self.header.annotations.insert(a);
        }
        Ok(())
    }

    // ---- terms

    fn literal(&mut self) -> Result<Literal, ParseError> {
        let value = match self.take()? {
            Tok::Str(s) => s,
            t => {
                return Err(self.error(format!("expected a literal, found {}", t.describe())));
            }
        };
        match self.peek()? {
            Tok::Carets => {
                self.take()?;
                let dt = self.iri()?;
                if dt.as_str() == vocab::RDF_PLAIN_LITERAL {
                    // "text@lang"^^rdf:PlainLiteral is "text"@lang, and "text@" is "text"
                    let Some((text, lang)) = value.rsplit_once('@') else {
                        return Err(self.error(
                            "an rdf:PlainLiteral's lexical form ends with '@' and its language tag",
                        ));
                    };
                    return if lang.is_empty() {
                        Ok(Literal::simple(text))
                    } else {
                        Literal::lang(text, lang).map_err(|e| self.error(e.0))
                    };
                }
                Ok(Literal::typed(value, dt.as_str()))
            }
            Tok::Lang(_) => {
                let Tok::Lang(l) = self.take()? else {
                    unreachable!()
                };
                Literal::lang(value, l).map_err(|e| self.error(e.0))
            }
            _ => Ok(Literal::simple(value)),
        }
    }

    fn individual(&mut self) -> Result<Individual, ParseError> {
        if let Tok::Node(_) = self.peek()? {
            let Tok::Node(n) = self.take()? else {
                unreachable!()
            };
            return Ok(Individual::Anonymous(AnonymousIndividual::new(n)));
        }
        Ok(Individual::Named(NamedIndividual(self.iri()?)))
    }

    fn individuals(&mut self) -> Result<BTreeSet<Individual>, ParseError> {
        let mut out = BTreeSet::new();
        while !self.at_close()? {
            out.insert(self.individual()?);
        }
        Ok(out)
    }

    fn individual_multiset(&mut self) -> Result<Multiset<Individual>, ParseError> {
        let mut out = Vec::new();
        while !self.at_close()? {
            out.push(self.individual()?);
        }
        Ok(out.into())
    }

    fn ope(&mut self) -> Result<ObjectPropertyExpression, ParseError> {
        if self.at_keyword("ObjectInverseOf")? {
            self.take()?;
            self.open()?;
            let p = ObjectProperty(self.iri()?);
            self.close()?;
            return Ok(ObjectPropertyExpression::InverseOf(p));
        }
        Ok(ObjectPropertyExpression::Property(ObjectProperty(
            self.iri()?,
        )))
    }

    fn opes(&mut self) -> Result<BTreeSet<ObjectPropertyExpression>, ParseError> {
        let mut out = BTreeSet::new();
        while !self.at_close()? {
            out.insert(self.ope()?);
        }
        Ok(out)
    }

    fn ope_multiset(&mut self) -> Result<Multiset<ObjectPropertyExpression>, ParseError> {
        let mut out = Vec::new();
        while !self.at_close()? {
            out.push(self.ope()?);
        }
        Ok(out.into())
    }

    fn data_property(&mut self) -> Result<DataProperty, ParseError> {
        Ok(DataProperty(self.iri()?))
    }

    fn data_properties(&mut self) -> Result<BTreeSet<DataProperty>, ParseError> {
        let mut out = BTreeSet::new();
        while !self.at_close()? {
            out.insert(self.data_property()?);
        }
        Ok(out)
    }

    fn data_property_multiset(&mut self) -> Result<Multiset<DataProperty>, ParseError> {
        let mut out = Vec::new();
        while !self.at_close()? {
            out.push(self.data_property()?);
        }
        Ok(out.into())
    }

    fn annotation_property(&mut self) -> Result<AnnotationProperty, ParseError> {
        Ok(AnnotationProperty(self.iri()?))
    }

    fn cardinality(&mut self) -> Result<u32, ParseError> {
        match self.take()? {
            Tok::Int(n) => n
                .parse::<u32>()
                .map_err(|_| self.error(format!("the cardinality {n} is too large"))),
            t => Err(self.error(format!(
                "expected a non-negative integer, found {}",
                t.describe()
            ))),
        }
    }

    // ---- data ranges and class expressions

    fn data_range(&mut self) -> Result<DataRange, ParseError> {
        enum DrFrame {
            Intersection(BTreeSet<DataRange>),
            Union(BTreeSet<DataRange>),
            Complement,
        }

        let mut frames: Vec<DrFrame> = Vec::new();
        loop {
            let mut dr = if self.at_iri()? {
                DataRange::Datatype(Datatype(self.iri()?))
            } else {
                self.check_depth(self.depth + frames.len() + 1)?;
                let k = self.keyword()?;
                match k {
                    "DataIntersectionOf" | "DataUnionOf" => {
                        if self.at_close()? {
                            self.close()?;
                            if k == "DataIntersectionOf" {
                                DataRange::IntersectionOf(BTreeSet::new())
                            } else {
                                DataRange::UnionOf(BTreeSet::new())
                            }
                        } else {
                            frames.push(if k == "DataIntersectionOf" {
                                DrFrame::Intersection(BTreeSet::new())
                            } else {
                                DrFrame::Union(BTreeSet::new())
                            });
                            continue;
                        }
                    }
                    "DataComplementOf" => {
                        frames.push(DrFrame::Complement);
                        continue;
                    }
                    "DataOneOf" => {
                        let mut ls = BTreeSet::new();
                        while !self.at_close()? {
                            ls.insert(self.literal()?);
                        }
                        self.close()?;
                        DataRange::OneOf(ls)
                    }
                    "DatatypeRestriction" => {
                        let d = Datatype(self.iri()?);
                        let mut fs = BTreeSet::new();
                        while !self.at_close()? {
                            let facet = self.iri()?;
                            let value = self.literal()?;
                            fs.insert(FacetRestriction { facet, value });
                        }
                        self.close()?;
                        DataRange::DatatypeRestriction(d, fs)
                    }
                    k => return Err(self.error(format!("'{k}' is not a data range"))),
                }
            };

            loop {
                let Some(frame) = frames.pop() else {
                    return Ok(dr);
                };
                match frame {
                    DrFrame::Intersection(mut rs) => {
                        rs.insert(dr);
                        if !self.at_close()? {
                            frames.push(DrFrame::Intersection(rs));
                            break;
                        }
                        self.close()?;
                        dr = DataRange::IntersectionOf(rs);
                    }
                    DrFrame::Union(mut rs) => {
                        rs.insert(dr);
                        if !self.at_close()? {
                            frames.push(DrFrame::Union(rs));
                            break;
                        }
                        self.close()?;
                        dr = DataRange::UnionOf(rs);
                    }
                    DrFrame::Complement => {
                        self.close()?;
                        dr = DataRange::ComplementOf(Box::new(dr));
                    }
                }
            }
        }
    }

    fn class_expression(&mut self) -> Result<ClassExpression, ParseError> {
        use ClassExpression as C;

        enum CeFrame {
            Intersection {
                items: BTreeSet<ClassExpression>,
                operands: usize,
            },
            Union {
                items: BTreeSet<ClassExpression>,
                operands: usize,
            },
            Complement,
            SomeValuesFrom(ObjectPropertyExpression),
            AllValuesFrom(ObjectPropertyExpression),
            MinCardinality(u32, ObjectPropertyExpression),
            MaxCardinality(u32, ObjectPropertyExpression),
            ExactCardinality(u32, ObjectPropertyExpression),
        }

        let mut frames: Vec<CeFrame> = Vec::new();
        loop {
            let mut expr = if self.at_iri()? {
                C::Class(Class(self.iri()?))
            } else {
                self.check_depth(self.depth + frames.len() + 1)?;
                let k = self.keyword()?;
                match k {
                    "ObjectIntersectionOf" | "ObjectUnionOf" => {
                        if self.at_close()? {
                            return Err(self.error(format!("{k} needs at least 2 operands, not 0")));
                        }
                        frames.push(if k == "ObjectIntersectionOf" {
                            CeFrame::Intersection {
                                items: BTreeSet::new(),
                                operands: 0,
                            }
                        } else {
                            CeFrame::Union {
                                items: BTreeSet::new(),
                                operands: 0,
                            }
                        });
                        continue;
                    }
                    "ObjectComplementOf" => {
                        frames.push(CeFrame::Complement);
                        continue;
                    }
                    "ObjectOneOf" => {
                        let is = self.individuals()?;
                        self.close()?;
                        C::ObjectOneOf(is)
                    }
                    "ObjectSomeValuesFrom" => {
                        let p = self.ope()?;
                        frames.push(CeFrame::SomeValuesFrom(p));
                        continue;
                    }
                    "ObjectAllValuesFrom" => {
                        let p = self.ope()?;
                        frames.push(CeFrame::AllValuesFrom(p));
                        continue;
                    }
                    "ObjectHasValue" => {
                        let p = self.ope()?;
                        let i = self.individual()?;
                        self.close()?;
                        C::ObjectHasValue(p, i)
                    }
                    "ObjectHasSelf" => {
                        let p = self.ope()?;
                        self.close()?;
                        C::ObjectHasSelf(p)
                    }
                    "ObjectMinCardinality" | "ObjectMaxCardinality" | "ObjectExactCardinality" => {
                        let n = self.cardinality()?;
                        let p = self.ope()?;
                        if self.at_close()? {
                            self.close()?;
                            match k {
                                "ObjectMinCardinality" => C::ObjectMinCardinality(n, p, None),
                                "ObjectMaxCardinality" => C::ObjectMaxCardinality(n, p, None),
                                _ => C::ObjectExactCardinality(n, p, None),
                            }
                        } else {
                            frames.push(match k {
                                "ObjectMinCardinality" => CeFrame::MinCardinality(n, p),
                                "ObjectMaxCardinality" => CeFrame::MaxCardinality(n, p),
                                _ => CeFrame::ExactCardinality(n, p),
                            });
                            continue;
                        }
                    }
                    "DataSomeValuesFrom" | "DataAllValuesFrom" => {
                        // DataPropertyExpression { DataPropertyExpression } DataRange: every
                        // operand before the last is a data property
                        let saved_depth = self.depth;
                        self.depth = saved_depth + frames.len() + 1;
                        let mut ps = Vec::new();
                        let mut last = None;
                        while !self.at_close()? {
                            if let Some(prev) = last.take() {
                                match prev {
                                    DataRange::Datatype(d) => ps.push(DataProperty(d.0)),
                                    _ => {
                                        self.depth = saved_depth;
                                        return Err(self.error(format!(
                                            "{k} takes data properties before its data range"
                                        )));
                                    }
                                }
                            }
                            match self.data_range() {
                                Ok(r) => last = Some(r),
                                Err(e) => {
                                    self.depth = saved_depth;
                                    return Err(e);
                                }
                            }
                        }
                        self.depth = saved_depth;
                        let Some(r) = last.filter(|_| !ps.is_empty()) else {
                            return Err(
                                self.error(format!("{k} takes a data property and a data range"))
                            );
                        };
                        self.close()?;
                        if k == "DataSomeValuesFrom" {
                            C::DataSomeValuesFrom(ps, r)
                        } else {
                            C::DataAllValuesFrom(ps, r)
                        }
                    }
                    "DataHasValue" => {
                        let p = self.data_property()?;
                        let l = self.literal()?;
                        self.close()?;
                        C::DataHasValue(p, l)
                    }
                    "DataMinCardinality" | "DataMaxCardinality" | "DataExactCardinality" => {
                        let n = self.cardinality()?;
                        let p = self.data_property()?;
                        let r = if self.at_close()? {
                            None
                        } else {
                            let saved_depth = self.depth;
                            self.depth = saved_depth + frames.len() + 1;
                            let res = self.data_range();
                            self.depth = saved_depth;
                            Some(res?)
                        };
                        self.close()?;
                        match k {
                            "DataMinCardinality" => C::DataMinCardinality(n, p, r),
                            "DataMaxCardinality" => C::DataMaxCardinality(n, p, r),
                            _ => C::DataExactCardinality(n, p, r),
                        }
                    }
                    k => return Err(self.error(format!("'{k}' is not a class expression"))),
                }
            };

            loop {
                let Some(frame) = frames.pop() else {
                    return Ok(expr);
                };
                match frame {
                    CeFrame::Intersection {
                        mut items,
                        mut operands,
                    } => {
                        items.insert(expr);
                        operands += 1;
                        if !self.at_close()? {
                            frames.push(CeFrame::Intersection { items, operands });
                            break;
                        }
                        if operands < 2 {
                            return Err(self.error(format!(
                                "ObjectIntersectionOf needs at least 2 operands, not {operands}"
                            )));
                        }
                        self.close()?;
                        expr = if items.len() == 1 {
                            items.pop_first().expect("one distinct operand")
                        } else {
                            C::ObjectIntersectionOf(items)
                        };
                    }
                    CeFrame::Union {
                        mut items,
                        mut operands,
                    } => {
                        items.insert(expr);
                        operands += 1;
                        if !self.at_close()? {
                            frames.push(CeFrame::Union { items, operands });
                            break;
                        }
                        if operands < 2 {
                            return Err(self.error(format!(
                                "ObjectUnionOf needs at least 2 operands, not {operands}"
                            )));
                        }
                        self.close()?;
                        expr = if items.len() == 1 {
                            items.pop_first().expect("one distinct operand")
                        } else {
                            C::ObjectUnionOf(items)
                        };
                    }
                    CeFrame::Complement => {
                        self.close()?;
                        expr = C::ObjectComplementOf(Box::new(expr));
                    }
                    CeFrame::SomeValuesFrom(p) => {
                        self.close()?;
                        expr = C::ObjectSomeValuesFrom(p, Box::new(expr));
                    }
                    CeFrame::AllValuesFrom(p) => {
                        self.close()?;
                        expr = C::ObjectAllValuesFrom(p, Box::new(expr));
                    }
                    CeFrame::MinCardinality(n, p) => {
                        self.close()?;
                        expr = C::ObjectMinCardinality(n, p, Some(Box::new(expr)));
                    }
                    CeFrame::MaxCardinality(n, p) => {
                        self.close()?;
                        expr = C::ObjectMaxCardinality(n, p, Some(Box::new(expr)));
                    }
                    CeFrame::ExactCardinality(n, p) => {
                        self.close()?;
                        expr = C::ObjectExactCardinality(n, p, Some(Box::new(expr)));
                    }
                }
            }
        }
    }

    fn class_expressions(&mut self) -> Result<BTreeSet<ClassExpression>, ParseError> {
        let mut out = BTreeSet::new();
        while !self.at_close()? {
            out.insert(self.class_expression()?);
        }
        Ok(out)
    }

    fn class_expression_multiset(&mut self) -> Result<Multiset<ClassExpression>, ParseError> {
        let mut out = Vec::new();
        while !self.at_close()? {
            out.push(self.class_expression()?);
        }
        Ok(out.into())
    }

    // ---- annotations and axioms

    fn annotation(&mut self) -> Result<Annotation, ParseError> {
        self.nesting()?;
        self.take()?; // Annotation
        self.open()?;
        let annotations = self.annotations()?;
        let property = self.annotation_property()?;
        let value = self.annotation_value()?;
        self.close()?;
        self.depth -= 1;
        Ok(Annotation {
            property,
            value,
            annotations,
        })
    }

    fn annotations(&mut self) -> Result<BTreeSet<Annotation>, ParseError> {
        let mut out = BTreeSet::new();
        while self.at_keyword("Annotation")? {
            out.insert(self.annotation()?);
        }
        Ok(out)
    }

    fn annotation_value(&mut self) -> Result<AnnotationValue, ParseError> {
        Ok(match self.peek()? {
            Tok::Node(_) => {
                let Tok::Node(n) = self.take()? else {
                    unreachable!()
                };
                AnnotationValue::Anonymous(AnonymousIndividual::new(n))
            }
            Tok::Str(_) => AnnotationValue::Literal(self.literal()?),
            _ => AnnotationValue::Iri(self.iri()?),
        })
    }

    fn annotation_subject(&mut self) -> Result<AnnotationSubject, ParseError> {
        if let Tok::Node(_) = self.peek()? {
            let Tok::Node(n) = self.take()? else {
                unreachable!()
            };
            return Ok(AnnotationSubject::Anonymous(AnonymousIndividual::new(n)));
        }
        Ok(AnnotationSubject::Iri(self.iri()?))
    }

    fn axiom(&mut self) -> Result<Axiom, ParseError> {
        use AxiomKind as K;
        let start = match &self.peeked {
            Some((_, at)) => *at,
            None => self.pos,
        };
        let k = self.keyword()?;
        let annotations = self.annotations()?;
        let kind = match k {
            "Declaration" => {
                let kw = self.keyword()?;
                let Some(kind) = EntityKind::parse(kw) else {
                    return Err(self.error(format!("'{kw}' is not an entity kind")));
                };
                let e = Entity::of_kind(kind, self.iri()?);
                self.close()?;
                K::Declaration(e)
            }
            "SubClassOf" => {
                let a = self.class_expression()?;
                K::SubClassOf(a, self.class_expression()?)
            }
            "EquivalentClasses" => K::EquivalentClasses(self.class_expressions()?),
            "DisjointClasses" => K::DisjointClasses(self.class_expression_multiset()?),
            "DisjointUnion" => {
                let c = Class(self.iri()?);
                K::DisjointUnion(c, self.class_expression_multiset()?)
            }
            "SubObjectPropertyOf" => {
                let sub = if self.at_keyword("ObjectPropertyChain")? {
                    self.take()?;
                    self.open()?;
                    let mut ps = Vec::new();
                    while !self.at_close()? {
                        ps.push(self.ope()?);
                    }
                    self.close()?;
                    SubObjectPropertyExpression::Chain(ps)
                } else {
                    SubObjectPropertyExpression::Expression(self.ope()?)
                };
                K::SubObjectPropertyOf(sub, self.ope()?)
            }
            "EquivalentObjectProperties" => K::EquivalentObjectProperties(self.opes()?),
            "DisjointObjectProperties" => K::DisjointObjectProperties(self.ope_multiset()?),
            "InverseObjectProperties" => {
                let a = self.ope()?;
                K::InverseObjectProperties(a, self.ope()?)
            }
            "ObjectPropertyDomain" => {
                let p = self.ope()?;
                K::ObjectPropertyDomain(p, self.class_expression()?)
            }
            "ObjectPropertyRange" => {
                let p = self.ope()?;
                K::ObjectPropertyRange(p, self.class_expression()?)
            }
            "FunctionalObjectProperty" => K::FunctionalObjectProperty(self.ope()?),
            "InverseFunctionalObjectProperty" => K::InverseFunctionalObjectProperty(self.ope()?),
            "ReflexiveObjectProperty" => K::ReflexiveObjectProperty(self.ope()?),
            "IrreflexiveObjectProperty" => K::IrreflexiveObjectProperty(self.ope()?),
            "SymmetricObjectProperty" => K::SymmetricObjectProperty(self.ope()?),
            "AsymmetricObjectProperty" => K::AsymmetricObjectProperty(self.ope()?),
            "TransitiveObjectProperty" => K::TransitiveObjectProperty(self.ope()?),
            "SubDataPropertyOf" => {
                let a = self.data_property()?;
                K::SubDataPropertyOf(a, self.data_property()?)
            }
            "EquivalentDataProperties" => K::EquivalentDataProperties(self.data_properties()?),
            "DisjointDataProperties" => K::DisjointDataProperties(self.data_property_multiset()?),
            "DataPropertyDomain" => {
                let p = self.data_property()?;
                K::DataPropertyDomain(p, self.class_expression()?)
            }
            "DataPropertyRange" => {
                let p = self.data_property()?;
                K::DataPropertyRange(p, self.data_range()?)
            }
            "FunctionalDataProperty" => K::FunctionalDataProperty(self.data_property()?),
            "DatatypeDefinition" => {
                let d = Datatype(self.iri()?);
                K::DatatypeDefinition(d, self.data_range()?)
            }
            "HasKey" => {
                let c = self.class_expression()?;
                self.open()?;
                let ops = self.opes()?;
                self.close()?;
                self.open()?;
                let dps = self.data_properties()?;
                self.close()?;
                K::HasKey(c, ops, dps)
            }
            "SameIndividual" => K::SameIndividual(self.individuals()?),
            "DifferentIndividuals" => K::DifferentIndividuals(self.individual_multiset()?),
            "ClassAssertion" => {
                let c = self.class_expression()?;
                K::ClassAssertion(c, self.individual()?)
            }
            "ObjectPropertyAssertion" | "NegativeObjectPropertyAssertion" => {
                let p = self.ope()?;
                let a = self.individual()?;
                let b = self.individual()?;
                if k == "ObjectPropertyAssertion" {
                    K::ObjectPropertyAssertion(p, a, b)
                } else {
                    K::NegativeObjectPropertyAssertion(p, a, b)
                }
            }
            "DataPropertyAssertion" | "NegativeDataPropertyAssertion" => {
                let p = self.data_property()?;
                let a = self.individual()?;
                let l = self.literal()?;
                if k == "DataPropertyAssertion" {
                    K::DataPropertyAssertion(p, a, l)
                } else {
                    K::NegativeDataPropertyAssertion(p, a, l)
                }
            }
            "AnnotationAssertion" => {
                let p = self.annotation_property()?;
                let s = self.annotation_subject()?;
                K::AnnotationAssertion(p, s, self.annotation_value()?)
            }
            "SubAnnotationPropertyOf" => {
                let a = self.annotation_property()?;
                K::SubAnnotationPropertyOf(a, self.annotation_property()?)
            }
            "AnnotationPropertyDomain" => {
                let p = self.annotation_property()?;
                K::AnnotationPropertyDomain(p, self.iri()?)
            }
            "AnnotationPropertyRange" => {
                let p = self.annotation_property()?;
                K::AnnotationPropertyRange(p, self.iri()?)
            }
            "DLSafeRule" => {
                let bkw = self.keyword()?;
                if bkw != "Body" {
                    return Err(self.error(format!("expected 'Body', found '{bkw}'")));
                }
                let mut body = Vec::new();
                while !self.at_close()? {
                    body.push(self.swrl_atom()?);
                }
                self.close()?;
                let hkw = self.keyword()?;
                if hkw != "Head" {
                    return Err(self.error(format!("expected 'Head', found '{hkw}'")));
                }
                let mut head = Vec::new();
                while !self.at_close()? {
                    head.push(self.swrl_atom()?);
                }
                self.close()?;
                K::DlSafeRule(DlSafeRule { body, head })
            }
            k => return Err(self.error(format!("'{k}' is not an axiom"))),
        };
        self.close()?;
        let ax = Axiom { kind, annotations };
        crate::validate::axiom(&ax).map_err(|e| self.error_at(start, e.0))?;
        Ok(ax)
    }

    fn swrl_iarg(&mut self) -> Result<SwrlIArg, ParseError> {
        if self.at_keyword("Variable")? {
            self.take()?;
            self.open()?;
            let v = SwrlVariable(self.iri()?);
            self.close()?;
            Ok(SwrlIArg::Variable(v))
        } else {
            Ok(SwrlIArg::Individual(self.individual()?))
        }
    }

    fn swrl_darg(&mut self) -> Result<SwrlDArg, ParseError> {
        if self.at_keyword("Variable")? {
            self.take()?;
            self.open()?;
            let v = SwrlVariable(self.iri()?);
            self.close()?;
            Ok(SwrlDArg::Variable(v))
        } else {
            Ok(SwrlDArg::Literal(self.literal()?))
        }
    }

    fn swrl_atom(&mut self) -> Result<SwrlAtom, ParseError> {
        let k = self.keyword()?;
        let atom = match k {
            "ClassAtom" => {
                let c = self.class_expression()?;
                SwrlAtom::ClassAtom(c, self.swrl_iarg()?)
            }
            "DataRangeAtom" => {
                let r = self.data_range()?;
                SwrlAtom::DataRangeAtom(r, self.swrl_darg()?)
            }
            "ObjectPropertyAtom" => {
                let p = self.ope()?;
                let a = self.swrl_iarg()?;
                SwrlAtom::ObjectPropertyAtom(p, a, self.swrl_iarg()?)
            }
            "DataPropertyAtom" => {
                let p = self.data_property()?;
                let a = self.swrl_iarg()?;
                SwrlAtom::DataPropertyAtom(p, a, self.swrl_darg()?)
            }
            "BuiltInAtom" => {
                let bi = self.iri()?;
                let mut args = Vec::new();
                while !self.at_close()? {
                    args.push(self.swrl_darg()?);
                }
                SwrlAtom::BuiltInAtom(bi, args)
            }
            "SameIndividualAtom" => {
                let a = self.swrl_iarg()?;
                SwrlAtom::SameIndividualAtom(a, self.swrl_iarg()?)
            }
            "DifferentIndividualsAtom" => {
                let a = self.swrl_iarg()?;
                SwrlAtom::DifferentIndividualsAtom(a, self.swrl_iarg()?)
            }
            k => return Err(self.error(format!("'{k}' is not a SWRL atom"))),
        };
        self.close()?;
        Ok(atom)
    }

    /// The next axiom, or `None` at the ontology's closing parenthesis.
    fn next_axiom(&mut self) -> Result<Option<Axiom>, ParseError> {
        loop {
            self.depth = 0;
            if !self.skip_rule()? {
                break;
            }
        }
        if self.at_close()? {
            self.take()?;
            match self.take()? {
                Tok::End => return Ok(None),
                t => {
                    return Err(self.error(format!(
                        "expected the end of the document after the ontology, found {}",
                        t.describe()
                    )));
                }
            }
        }
        if let Tok::End = self.peek()? {
            self.take()?;
            return Err(self.error("the ontology is not closed with ')'"));
        }
        self.depth = 0;
        self.axiom().map(Some)
    }
}

impl Iterator for Reader<'_> {
    type Item = Result<Axiom, ParseError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        match self.next_axiom() {
            Ok(Some(ax)) => Some(Ok(ax)),
            Ok(None) => {
                self.done = true;
                None
            }
            Err(e) => {
                self.done = true;
                Some(Err(e))
            }
        }
    }
}

/// The RDF triples of a document, by the forward mapping, with fresh blank nodes from
/// `fresh`. An anonymous individual is the blank node its label names.
pub fn triples(doc: &Document, fresh: &mut dyn FnMut() -> oxrdf::BlankNode) -> Vec<oxrdf::Triple> {
    crate::write::ontology_triples(&doc.header, doc.axioms.iter(), fresh)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A document whose axioms include strings that span lines, lines inside strings
    /// that begin like axioms, comments, full IRIs with parentheses and anonymous
    /// individuals.
    fn document(n: usize) -> String {
        let mut d = String::from(
            "Prefix(:=<http://ex.org/>)\nPrefix(ex:=<http://ex.org/x#>)\nOntology(<http://ex.org/o>\nImport(<http://ex.org/i>)\nAnnotation(rdfs:label \"o\")\n",
        );
        for i in 0..n {
            match i % 6 {
                0 => d.push_str(&format!("Declaration(Class(:C{i}))\n")),
                1 => d.push_str(&format!(
                    "AnnotationAssertion(rdfs:comment :C{i} \"two lines\nSubClassOf(:X{i} :Y)\nand \\\"more\\\"\")\n"
                )),
                2 => d.push_str(&format!("# a comment\nSubClassOf(:C{i} <http://ex.org/(p){i}>)\n")),
                3 => d.push_str(&format!(
                    "SubClassOf(Annotation(rdfs:label \"a\") ex:D{i}\n  ObjectSomeValuesFrom(:r ObjectOneOf(_:a{i})))\n"
                )),
                4 => d.push_str(&format!("EquivalentClasses(:C{i} :E{i} :F{i})\n")),
                _ => d.push_str(&format!("ClassAssertion(:C{i} :i{i})\n")),
            }
        }
        d.push_str(")\n");
        d
    }

    #[test]
    fn a_parallel_read_gives_the_sequential_answer() {
        for n in [0, 1, 7, 60, 400] {
            let d = document(n);
            let want = parse(&d).unwrap();
            assert_eq!(want.axioms.len(), n);
            for threads in [1, 2, 3, 8, 32] {
                assert_eq!(parse_parallel(&d, threads).unwrap(), want, "{n} {threads}");
            }
        }
        // without strings that span lines every cut holds, so the chunks answer
        let d = document(600)
            .replace("two lines\n", "two lines ")
            .replace("\nand", " and");
        let want = parse(&d).unwrap();
        for threads in [2, 8] {
            assert_eq!(
                chunked(&d, threads, Options::default()),
                Some(want.clone()),
                "{threads}"
            );
        }
        // a cut inside such a string fails its chunk, and the sequential read answers
        let d = document(600);
        let want = parse(&d).unwrap();
        assert!((2..40).any(|threads| chunked(&d, threads, Options::default()).is_none()));
        assert_eq!(parse_parallel(&d, 8).unwrap(), want);
    }

    #[test]
    fn swrl_rules_are_parsed_or_passed_over_and_counted() {
        let rule = "DLSafeRule(Annotation(rdfs:comment \"a (rule)\") \
                    Body(ClassAtom(:A Variable(:x)) ObjectPropertyAtom(:r Variable(:x) Variable(:y))) \
                    Head(ClassAtom(:B Variable(:y))))";
        let d = format!(
            "Prefix(:=<http://ex.org/>)\nOntology(\n{rule}\nSubClassOf(:A :B)\n{rule}\n{rule}\nSubClassOf(:B :C)\n)"
        );
        // default reads parse DLSafeRule into typed axioms
        let parsed = parse(&d).unwrap();
        assert_eq!(parsed.axioms.len(), 5);
        assert_eq!(parsed.rules, 0);
        assert_eq!(
            parsed
                .axioms
                .iter()
                .filter(|a| a.axiom_type() == AxiomType::DlSafeRule)
                .count(),
            3
        );
        assert_eq!(parse_parallel(&d, 4).unwrap(), parsed);
        // Options { skip_rules: true } skips and counts them
        let skip = Options { skip_rules: true };
        let doc = parse_with(&d, skip).unwrap();
        assert_eq!(doc.axioms.len(), 2);
        assert_eq!(doc.rules, 3);
        // a rule that is not closed is an error
        let open = "Prefix(:=<http://ex.org/>)\nOntology(\nDLSafeRule(Body(\n";
        assert!(parse(open).is_err());
        assert!(parse_with(open, skip).is_err());
        // the chunks of a parallel read count the rules they pass over and parse them by default
        let big: String = (0..3000)
            .map(|i| format!("SubClassOf(:A{i} :B{i})\n{rule}\n"))
            .collect();
        let d = format!("Prefix(:=<http://ex.org/>)\nOntology(\n{big})\n");
        let want = parse_with(&d, skip).unwrap();
        assert_eq!(want.rules, 3000);
        let got = chunked(&d, 4, skip).expect("the chunks answer");
        assert_eq!(got, want);
        let want_parsed = parse(&d).unwrap();
        assert_eq!(want_parsed.axioms.len(), 6000);
        assert_eq!(want_parsed.rules, 0);
        let got_parsed = chunked(&d, 4, Options::default()).expect("the chunks parse rules");
        assert_eq!(got_parsed, want_parsed);
        // rules one after another are passed over in a loop, not a call for each
        let many: String = (0..50_000).map(|_| format!("{rule}\n")).collect();
        let d = format!("Prefix(:=<http://ex.org/>)\nOntology(\n{many}SubClassOf(:A :B)\n)\n");
        let doc = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || parse_with(&d, skip))
            .unwrap()
            .join()
            .unwrap()
            .unwrap();
        assert_eq!((doc.rules, doc.axioms.len()), (50_000, 1));
    }

    #[test]
    fn swrl_all_atom_kinds_round_trip_ofn_and_dl_safety() {
        let ofn = r#"Prefix(:=<http://ex.org/>)
Prefix(swrlb:=<http://www.w3.org/2003/11/swrlb#>)
Ontology(<http://ex.org/o>
DLSafeRule(Annotation(rdfs:label "r1") Body(ClassAtom(:A Variable(:x)) DataRangeAtom(xsd:integer Variable(:v)) ObjectPropertyAtom(ObjectInverseOf(:p) Variable(:x) :i1) DataPropertyAtom(:age Variable(:x) Variable(:v)) BuiltInAtom(swrlb:greaterThan Variable(:v) "18"^^xsd:integer) SameIndividualAtom(Variable(:x) Variable(:y)) DifferentIndividualsAtom(Variable(:y) :i2)) Head(ClassAtom(:Adult Variable(:x)) ObjectPropertyAtom(:knows Variable(:x) Variable(:y))))
)"#;
        let doc = parse(ofn).expect("parse SWRL OFN");
        assert_eq!(doc.axioms.len(), 1);
        let AxiomKind::DlSafeRule(ref rule) = doc.axioms[0].kind else {
            panic!("expected DlSafeRule");
        };
        assert_eq!(rule.body.len(), 7);
        assert_eq!(rule.head.len(), 2);
        assert!(rule.is_dl_safe());
        assert_eq!(doc.axioms[0].annotations.len(), 1);
        // SWRL variables must not appear as NamedIndividual in the signature.
        let sig = doc.axioms[0].signature();
        assert!(!sig.contains(&Entity::NamedIndividual(NamedIndividual::new(
            "http://ex.org/x"
        ))));
        assert!(!sig.contains(&Entity::NamedIndividual(NamedIndividual::new(
            "http://ex.org/y"
        ))));
        assert!(sig.contains(&Entity::NamedIndividual(NamedIndividual::new(
            "http://ex.org/i1"
        ))));
        assert!(sig.contains(&Entity::NamedIndividual(NamedIndividual::new(
            "http://ex.org/i2"
        ))));
        // Round-trip through OFN renderer
        let renderer = crate::ofn::Renderer::new(doc.prefixes.clone());
        let rendered = crate::ofn::document(&renderer, &doc.header, doc.axioms.iter());
        let doc2 = parse(&rendered).expect("re-parse rendered SWRL OFN");
        assert_eq!(doc2.axioms, doc.axioms);

        // Unsafe rules: unbound head variable, built-in in head, anonymous individual in rule
        let unsafe_head_var = DlSafeRule::new(
            vec![SwrlAtom::ClassAtom(
                Class::new("http://ex.org/A").into(),
                SwrlVariable::new("http://ex.org/x").into(),
            )],
            vec![SwrlAtom::ClassAtom(
                Class::new("http://ex.org/B").into(),
                SwrlVariable::new("http://ex.org/z").into(),
            )],
        );
        assert!(!unsafe_head_var.is_dl_safe());

        let unsafe_head_builtin = DlSafeRule::new(
            vec![SwrlAtom::ClassAtom(
                Class::new("http://ex.org/A").into(),
                SwrlVariable::new("http://ex.org/x").into(),
            )],
            vec![SwrlAtom::BuiltInAtom(
                iri("http://www.w3.org/2003/11/swrlb#equal"),
                vec![Literal::simple("a").into(), Literal::simple("a").into()],
            )],
        );
        assert!(!unsafe_head_builtin.is_dl_safe());

        // Built-in-only unbound variable must NOT count as bound.
        let unsafe_builtin_only_var = DlSafeRule::new(
            vec![
                SwrlAtom::ClassAtom(
                    Class::new("http://ex.org/A").into(),
                    SwrlVariable::new("http://ex.org/x").into(),
                ),
                SwrlAtom::BuiltInAtom(
                    iri("http://www.w3.org/2003/11/swrlb#greaterThan"),
                    vec![
                        SwrlVariable::new("http://ex.org/y").into(),
                        Literal::typed("1", crate::vocab::XSD_INTEGER).into(),
                    ],
                ),
            ],
            vec![SwrlAtom::ClassAtom(
                Class::new("http://ex.org/B").into(),
                SwrlVariable::new("http://ex.org/x").into(),
            )],
        );
        assert!(!unsafe_builtin_only_var.is_dl_safe());

        // Variable used as both individual variable and built-in data argument is NOT DL-safe.
        let unsafe_mixed_var = DlSafeRule::new(
            vec![
                SwrlAtom::ClassAtom(
                    Class::new("http://ex.org/A").into(),
                    SwrlVariable::new("http://ex.org/x").into(),
                ),
                SwrlAtom::BuiltInAtom(
                    iri("http://www.w3.org/2003/11/swrlb#greaterThan"),
                    vec![
                        SwrlVariable::new("http://ex.org/x").into(),
                        Literal::typed("1", crate::vocab::XSD_INTEGER).into(),
                    ],
                ),
            ],
            vec![SwrlAtom::ClassAtom(
                Class::new("http://ex.org/B").into(),
                SwrlVariable::new("http://ex.org/x").into(),
            )],
        );
        assert!(!unsafe_mixed_var.is_dl_safe());

        // Functional swrlb output variable computed from bound inputs IS DL-safe.
        let safe_functional_builtin_out = DlSafeRule::new(
            vec![
                SwrlAtom::ClassAtom(
                    Class::new("http://ex.org/A").into(),
                    SwrlVariable::new("http://ex.org/x").into(),
                ),
                SwrlAtom::BuiltInAtom(
                    iri("http://www.w3.org/2003/11/swrlb#add"),
                    vec![
                        SwrlVariable::new("http://ex.org/z").into(),
                        Literal::typed("0.1", crate::vocab::XSD_DECIMAL).into(),
                        Literal::typed("0.2", crate::vocab::XSD_DECIMAL).into(),
                    ],
                ),
            ],
            vec![SwrlAtom::DataPropertyAtom(
                DataProperty::new("http://ex.org/val"),
                SwrlVariable::new("http://ex.org/x").into(),
                SwrlVariable::new("http://ex.org/z").into(),
            )],
        );
        assert!(safe_functional_builtin_out.is_dl_safe());
    }

    #[test]
    fn a_parallel_read_gives_the_sequential_error() {
        let d = document(300);
        let lines: Vec<&str> = d.lines().collect();
        let broken = [
            // an axiom cut off, a stray closing parenthesis, an unknown prefix, an
            // unclosed string, text after the ontology and an ontology not closed
            d.replacen("SubClassOf(:C2 <http://ex.org/(p)2>)", "SubClassOf(:C2", 1),
            d.replacen("Declaration(Class(:C150))", "Declaration(Class(:C150)))", 1),
            d.replacen(":C206 <", "nope:C206 <", 1),
            d.replacen(
                "\"two lines\nSubClassOf(:X241",
                "\"two lines\nSubClassOf(:X241\"\"",
                1,
            ),
            format!("{d}Declaration(Class(:Late))\n"),
            lines[..lines.len() - 1].join("\n"),
        ];
        for b in &broken {
            assert_ne!(b, &d);
            let want = parse(b).unwrap_err();
            for threads in [2, 8] {
                assert_eq!(parse_parallel(b, threads).unwrap_err(), want, "{want}");
            }
        }
    }

    #[test]
    fn parses_deeply_nested_intersection_and_some_values_from_without_panicking() {
        // 256 alternating levels of ObjectIntersectionOf and ObjectSomeValuesFrom
        let mut expr = String::new();
        for i in 0..256 {
            if i % 2 == 0 {
                expr.push_str(&format!("ObjectIntersectionOf(:A{i} "));
            } else {
                expr.push_str(&format!("ObjectSomeValuesFrom(:p{i} "));
            }
        }
        expr.push_str(":Leaf");
        expr.push_str(&")".repeat(256));
        let doc_text = format!("Prefix(:=<http://ex.org/>)\nOntology(SubClassOf(:Root {expr}))\n");

        let doc = std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(move || parse(&doc_text))
            .unwrap()
            .join()
            .unwrap()
            .expect("256-level nested expression should parse without error");
        assert_eq!(doc.axioms.len(), 1);
        let AxiomKind::SubClassOf(_, ref rhs) = doc.axioms[0].kind else {
            panic!("expected SubClassOf");
        };
        // Walk the parsed AST to verify all 256 levels were constructed.
        let mut cur = rhs;
        for i in 0..256 {
            if i % 2 == 0 {
                let ClassExpression::ObjectIntersectionOf(items) = cur else {
                    panic!("expected ObjectIntersectionOf at level {i}");
                };
                assert_eq!(items.len(), 2);
                cur = items
                    .iter()
                    .find(|c| !matches!(c, ClassExpression::Class(_)))
                    .expect("nested operand");
            } else {
                let ClassExpression::ObjectSomeValuesFrom(_, filler) = cur else {
                    panic!("expected ObjectSomeValuesFrom at level {i}");
                };
                cur = filler;
            }
        }
        assert_eq!(
            cur,
            &ClassExpression::Class(Class::new("http://ex.org/Leaf"))
        );

        // Full-lifecycle check at MAX_OFN_NESTING on a 2 MiB stack: parse, Ord comparison
        // of two deep structurally-similar expressions, and Drop all inside the worker thread.
        let make_deep = |leaf: &str| {
            let mut s = String::from("Prefix(:=<http://ex.org/>)\nOntology(SubClassOf(:Root ");
            for i in 0..MAX_OFN_NESTING {
                if i % 2 == 0 {
                    s.push_str(&format!("ObjectIntersectionOf(:A{i} "));
                } else {
                    s.push_str(&format!("ObjectSomeValuesFrom(:p{i} "));
                }
            }
            s.push_str(leaf);
            s.push_str(&")".repeat(MAX_OFN_NESTING));
            s.push_str("))\n");
            s
        };
        let deep_a = make_deep(":LeafA");
        let deep_b = make_deep(":LeafB");
        std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(move || {
                let doc_a = parse(&deep_a).expect("MAX_OFN_NESTING expression A should parse");
                let doc_b = parse(&deep_b).expect("MAX_OFN_NESTING expression B should parse");
                assert_eq!(
                    doc_a.axioms[0].cmp(&doc_b.axioms[0]),
                    std::cmp::Ordering::Less
                );
                drop(doc_a);
                drop(doc_b);
            })
            .unwrap()
            .join()
            .unwrap();

        // Truly pathological depth still returns a clean ParseError instead of overflowing.
        let mut too_deep = String::from("Prefix(:=<http://ex.org/>)\nOntology(SubClassOf(:Root ");
        for _ in 0..(MAX_OFN_NESTING + 10) {
            too_deep.push_str("ObjectSomeValuesFrom(:p ");
        }
        too_deep.push_str(":Leaf");
        too_deep.push_str(&")".repeat(MAX_OFN_NESTING + 10));
        too_deep.push_str("))\n");
        let err = std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(move || parse(&too_deep).unwrap_err())
            .unwrap()
            .join()
            .unwrap();
        assert!(err.message.contains("nest"), "{err}");
    }

    #[test]
    fn rejects_annotations_nested_past_max_nesting() {
        let depth = crate::MAX_NESTING + 1;
        let mut s = String::from("Prefix(:=<http://ex.org/>)\nOntology(SubClassOf(");
        for _ in 0..depth {
            s.push_str("Annotation(");
        }
        s.push_str(":ap \"v\"");
        for _ in 1..depth {
            s.push_str(") :ap \"v\"");
        }
        s.push_str(") :A :B))\n");
        let err = parse(&s).unwrap_err();
        assert!(err.message.contains("nest"), "{err}");
    }
}

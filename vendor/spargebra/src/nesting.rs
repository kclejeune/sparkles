//! A bound on how deeply a query or update nests, checked on its text before it is parsed.
//!
//! The parser is recursive descent, so each bracket costs stack: a few hundred levels of
//! `FILTER NOT EXISTS {` overflow a thread's 2 MiB stack, and a stack overflow aborts the
//! whole process. Chains such as `?a || ?b || …`, `{ … } UNION { … } UNION …`, the
//! OPTIONALs of a group or the steps of a property path are parsed by loops, but each of
//! their operators wraps the ones before it in the algebra, and the code that walks or
//! drops the algebra recurses that deep: tens of thousands of them overflow the stack too.
//!
//! [`check`] scans the tokens once, without recursion, and refuses a text that nests
//! deeper than [`MAX_NESTING`] brackets or whose algebra could nest deeper than
//! [`MAX_DEPTH`] levels. The depth is an upper bound counted from the text, so a query
//! just under the limit may be refused although its algebra is shallower.

/// The deepest nesting of brackets (`(`, `[`, `{`, `<<`, `<<(`, `{|`, the parentheses of
/// function calls and property paths included) and unary `!` the parser accepts. A level
/// costs the parser up to 6 KiB of stack (a `FILTER NOT EXISTS {` group), so 256 levels
/// take about 1.5 MiB.
pub const MAX_NESTING: usize = 256;

/// The deepest algebra the parser builds: the nesting of brackets plus, at each level, one
/// level per operator of an expression chain (`||`, `&&`, `+`, `-`, `*`, `/`), per step or
/// operator of a property path, per step for each further object of a property path, and
/// per element of a group graph pattern (a nested group,
/// OPTIONAL, MINUS, UNION, FILTER, BIND, VALUES, a triple with a property path) and per
/// IRI after `DESCRIBE`.
pub const MAX_DEPTH: usize = 1024;

/// How deeply a text nests, as [`measure`] counts it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Nesting {
    /// the deepest nesting of brackets and `!`
    pub brackets: usize,
    /// the upper bound of the algebra's depth
    pub depth: usize,
}

/// What one scan of a text within the limits of [`check`] finds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Scan {
    pub nesting: Nesting,
    /// The tokens that the parser copies beyond those of the text. It repeats the subject
    /// and the whole predicate, which can be a long path, for each further object of a
    /// list, the subject for each further predicate, and the triple for each reifier.
    pub repeated: usize,
}

/// The most bytes that [`scan`] and [`check`] allocate for the levels they keep, with the
/// smaller buffer that is live while the larger one is filled.
pub const SCAN_BYTES: usize = 4 * MAX_NESTING * std::mem::size_of::<Level>();

/// Where and how a text nests too deeply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TooDeep {
    /// the byte offset of the token that went over a limit
    pub offset: usize,
    pub message: String,
}

/// Refuse a query or update that nests deeper than [`MAX_NESTING`] or [`MAX_DEPTH`].
pub fn check(text: &str) -> Result<(), TooDeep> {
    scan(text).map(|_| ())
}

/// Measure `text`, or refuse it as [`check`] does. The parser refuses the same texts before
/// it builds anything.
pub fn scan(text: &str) -> Result<Scan, TooDeep> {
    Scanner::new(text, MAX_NESTING, MAX_DEPTH).run()
}

/// How deeply `text` nests, with no limit on the memory that a deep text takes.
pub fn measure(text: &str) -> Nesting {
    Scanner::new(text, usize::MAX, usize::MAX)
        .run()
        .unwrap_or_default()
        .nesting
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// outside any bracket (once per update operation)
    Top,
    /// `{`: a group graph pattern, a template or a data block
    Brace,
    /// `(`: an expression, an argument list, a property path or a collection
    Paren,
    /// `[`, `{|`, `<<`, `<<(`: triples about a blank node, a reifier or a triple term
    Triples,
}

struct Level {
    kind: Kind,
    /// the unary `!`s written before the bracket (they nest around it)
    bangs: usize,
    /// the elements of the chains this level holds
    chain: usize,
    /// the depth of the deepest level closed inside this one
    inner: usize,
    /// inside a data block (`INSERT DATA`, `DELETE DATA`, `VALUES`): terms, no chains
    data: bool,
    /// the index of the group (`Top` or `Brace`) whose chain this level's triples join
    group: usize,
    /// where the scan is in the level's triples
    place: Place,
    /// parentheses in the predicate of a triple: a path and not an expression, a list of
    /// arguments or a collection
    in_path: bool,
    /// the predicate being read, or the part of it inside these parentheses
    predicate: Predicate,
    /// the lengths of the parts of the triple being read
    parts: Parts,
}

/// The tokens of the parts of a triple, which the parser copies for lists and reifiers.
#[derive(Clone, Copy, Default)]
struct Parts {
    /// the tokens of the text before the part that is being read
    start: usize,
    subject: usize,
    verb: usize,
    /// the tokens of the text before the object
    before_object: usize,
    /// the tokens of the object, once its first reifier ended it
    object: usize,
}

impl Parts {
    /// The predicate as read so far ends after `tokens` tokens of the text, where the first
    /// object starts unless the predicate goes on.
    fn verb_ends(&mut self, tokens: usize) {
        self.verb = tokens - self.start;
        self.object_starts(tokens);
    }

    fn object_starts(&mut self, tokens: usize) {
        self.before_object = tokens;
        self.object = 0;
    }
}

/// Where the scan is in the triples of a level. It tells the operators of a predicate from
/// those of an expression, and a path in parentheses from a collection.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    /// outside a triple: at the top, in an expression, or after a keyword up to the
    /// brackets that end its clause
    Other,
    Subject,
    /// before an element of a predicate
    Path,
    /// after an element of a predicate, which may go on
    Predicate,
    /// after the predicate, which a variable ends at once: a `+` here is a sign
    Object,
}

/// What a predicate has held so far.
#[derive(Clone, Copy, Default)]
struct Predicate {
    /// something that a triple pattern cannot express, so the parser makes path patterns
    path: bool,
    /// the `/` and `^` between its steps
    steps: usize,
}

struct Scanner<'a> {
    text: &'a str,
    b: &'a [u8],
    i: usize,
    max_nesting: usize,
    max_depth: usize,
    levels: Vec<Level>,
    /// the brackets and `!`s open now
    nesting: usize,
    /// the sum over the open levels of their brackets, `!`s and chains: the final depth
    /// is at least this, so the scan stops as soon as it is over the limit
    open_depth: usize,
    /// the `!`s before an operand not reached yet
    bangs: usize,
    /// the next `{` opens a data block (after `DATA`)
    data_next: bool,
    /// a `VALUES` at this level waits for its `{`
    values_at: Option<usize>,
    /// at the top level between `DESCRIBE` and its `WHERE`, `FROM` or `{`: each IRI is one
    /// more element of a chain, since the parser makes a join of one for each of them
    describe: bool,
    /// the tokens read, with the one at `i`
    tokens: usize,
    /// see [`Scan::repeated`]
    repeated: usize,
    found: Nesting,
}

impl<'a> Scanner<'a> {
    fn new(text: &'a str, max_nesting: usize, max_depth: usize) -> Self {
        Self {
            text,
            b: text.as_bytes(),
            i: 0,
            max_nesting,
            max_depth,
            levels: vec![Level {
                kind: Kind::Top,
                bangs: 0,
                chain: 0,
                inner: 0,
                data: false,
                group: 0,
                place: Place::Other,
                in_path: false,
                predicate: Predicate::default(),
                parts: Parts::default(),
            }],
            nesting: 0,
            open_depth: 0,
            bangs: 0,
            data_next: false,
            values_at: None,
            describe: false,
            tokens: 0,
            repeated: 0,
            found: Nesting::default(),
        }
    }

    fn run(mut self) -> Result<Scan, TooDeep> {
        while self.i < self.b.len() {
            self.token()?;
        }
        while self.levels.len() > 1 {
            self.close(0)?;
        }
        self.release_bangs();
        self.end_operation()?;
        Ok(Scan {
            nesting: self.found,
            repeated: self.repeated,
        })
    }

    fn at(&self, j: usize) -> u8 {
        self.b.get(j).copied().unwrap_or(0)
    }

    fn starts_with(&self, s: &[u8]) -> bool {
        self.b[self.i..].starts_with(s)
    }

    fn top(&self) -> &Level {
        self.levels.last().expect("the top level is never closed")
    }

    fn token(&mut self) -> Result<(), TooDeep> {
        let c = self.b[self.i];
        if !matches!(c, b' ' | b'\t' | b'\r' | b'\n' | b'#') {
            self.tokens += 1;
        }
        match c {
            b' ' | b'\t' | b'\r' | b'\n' => self.i += 1,
            b'#' => {
                while self.i < self.b.len() && !matches!(self.b[self.i], b'\n' | b'\r') {
                    self.i += 1;
                }
            }
            b'"' | b'\'' => {
                self.string(c);
                self.operand();
                self.term();
            }
            b'<' if self.starts_with(b"<<(") => self.open(Kind::Triples, 3)?,
            b'<' if self.starts_with(b"<<") => self.open(Kind::Triples, 2)?,
            b'<' => match self.iri_end() {
                Some(end) => {
                    self.i = end;
                    self.callee();
                    self.term();
                    self.describe_item()?;
                }
                None => {
                    // `<` or `<=`
                    self.i += if self.at(self.i + 1) == b'=' { 2 } else { 1 };
                    self.operand();
                }
            },
            b'>' if self.starts_with(b">>") => self.close(2)?,
            b'>' => {
                self.i += if self.at(self.i + 1) == b'=' { 2 } else { 1 };
                self.operand();
            }
            b'(' => self.open(Kind::Paren, 1)?,
            b')' if self.starts_with(b")>>") => self.close(3)?,
            b')' => self.close(1)?,
            b'[' => self.open(Kind::Triples, 1)?,
            b']' => self.close(1)?,
            b'{' if self.starts_with(b"{|") => {
                self.reifier();
                self.open(Kind::Triples, 2)?;
            }
            b'~' => {
                self.reifier();
                self.i += 1;
                self.operand();
            }
            b'{' => self.open(Kind::Brace, 1)?,
            b'}' => self.close(1)?,
            b'|' if self.starts_with(b"|}") => self.close(2)?,
            b'|' if self.starts_with(b"||") => self.operator(2, true, false)?,
            // an alternative in a property path
            b'|' => {
                self.path_operator(Place::Path);
                self.operator(1, true, true)?;
            }
            b'&' if self.starts_with(b"&&") => self.operator(2, true, false)?,
            b'!' if self.starts_with(b"!=") => {
                self.i += 2;
                self.operand();
            }
            b'!' if self.top().kind == Kind::Paren => {
                // `!e`: the parser recurses once per `!`, around the operand
                self.path_operator(Place::Path);
                self.i += 1;
                self.bangs += 1;
                self.check_nesting(self.nesting + self.bangs)?;
                self.check_depth(self.open_depth + self.bangs)?;
            }
            // a negated property set, in a path
            b'!' => {
                self.path_operator(Place::Path);
                self.operator(1, false, true)?;
            }
            b'^' if self.starts_with(b"^^") => {
                // the datatype that follows ends the term
                self.literal_goes_on();
                self.i += 2;
                self.operand();
            }
            // an inverse path, whose steps the parser nests inside parentheses too (a lone
            // `^` cannot be an operator of an expression)
            b'^' => self.step()?,
            // in an expression an operator (a sign too: `?a -1` is a subtraction); in a
            // triple a step or modifier of a property path
            b'/' => self.step()?,
            b'+' if self.triples().is_some_and(|top| top.place == Place::Object) => {
                // the sign of a number
                self.i += 1;
                self.operand();
            }
            b'+' | b'*' => {
                self.path_operator(Place::Predicate);
                self.operator(1, true, true)?;
            }
            b'-' => self.operator(1, true, false)?,
            b'?' | b'$' if self.is_name_char(self.at(self.i + 1)) => {
                self.i += 1;
                while self.is_name_char(self.at(self.i)) {
                    self.i += 1;
                }
                // a variable between VALUES and its `{`
                let values_at = self.values_at;
                self.operand();
                self.variable();
                self.values_at = values_at;
            }
            // the `?` modifier of a property path
            b'?' => {
                self.path_operator(Place::Predicate);
                self.operator(1, false, true)?;
            }
            b'@' => {
                self.i += 1;
                while self.at(self.i).is_ascii_alphanumeric() || self.at(self.i) == b'-' {
                    self.i += 1;
                }
                self.operand();
                self.literal_goes_on();
                self.term();
            }
            b'0'..=b'9' => {
                self.number();
                self.operand();
                self.term();
            }
            b'.' if self.at(self.i + 1).is_ascii_digit() => {
                self.number();
                self.operand();
                self.term();
            }
            b'_' if self.at(self.i + 1) == b':' => {
                self.i += 2;
                while self.is_name_char(self.at(self.i)) || matches!(self.at(self.i), b'-' | b'.')
                {
                    self.i += 1;
                }
                self.trailing_dots();
                self.operand();
                self.term();
            }
            b':' | b'_' => self.name()?,
            c if c.is_ascii_alphabetic() || c >= 0x80 => self.name()?,
            b';' if self.levels.len() == 1 => {
                // the end of an update operation
                self.i += 1;
                self.operand();
                self.end_operation()?;
            }
            b',' => {
                self.i += 1;
                self.operand();
                self.object()?;
            }
            b'.' => {
                self.i += 1;
                self.operand();
                self.go_to(Place::Subject);
            }
            b';' => {
                self.i += 1;
                self.operand();
                // the parser repeats the subject for the predicate that follows
                self.repeated += self.triples().map_or(0, |top| top.parts.subject);
                self.go_to(Place::Path);
            }
            _ => {
                // `=`, `$`, `\` and characters no token starts with
                self.i += 1;
                self.operand();
            }
        }
        Ok(())
    }

    fn is_name_char(&self, c: u8) -> bool {
        c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80
    }

    /// A keyword, a function name, `a`, `true`, or a prefixed name. `-` and `.` belong to
    /// a name only up to its `:` or after it: `true-1` is `true` and `-1`.
    fn name(&mut self) -> Result<(), TooDeep> {
        let start = self.i;
        let mut j = self.i;
        while self.is_name_char(self.at(j)) {
            j += 1;
        }
        let mut k = j;
        while self.is_name_char(self.at(k)) || matches!(self.at(k), b'-' | b'.') {
            k += 1;
        }
        if self.at(k) != b':' {
            self.i = j;
            self.callee();
            let text = self.text;
            let word = &text[start..j];
            self.word(word);
            if word.eq_ignore_ascii_case("DATA") {
                self.data_next = true;
            } else if word.eq_ignore_ascii_case("VALUES") {
                self.values_at = Some(self.levels.len());
            } else if word.eq_ignore_ascii_case("DESCRIBE") {
                self.describe = self.levels.len() == 1;
            } else if word.eq_ignore_ascii_case("WHERE") || word.eq_ignore_ascii_case("FROM") {
                self.describe = false;
            }
            return Ok(());
        }
        // a prefixed name; its local part may hold `:`, `%XX` and `\` escapes
        self.i = k + 1;
        loop {
            let c = self.at(self.i);
            if self.is_name_char(c) || matches!(c, b'-' | b'.' | b':' | b'%') {
                self.i += 1;
            } else if c == b'\\' && self.i + 1 < self.b.len() {
                self.i += 2;
            } else {
                break;
            }
        }
        self.trailing_dots();
        self.callee();
        self.term();
        self.describe_item()
    }

    /// The innermost level, if it holds triples or is a part of a predicate.
    fn triples(&mut self) -> Option<&mut Level> {
        let top = self.levels.last_mut().expect("the top level is never closed");
        let holds = match top.kind {
            Kind::Top => false,
            Kind::Brace | Kind::Triples => !top.data,
            Kind::Paren => top.in_path,
        };
        holds.then_some(top)
    }

    /// The start of a triple, of the next predicate of a subject or of a clause.
    fn go_to(&mut self, place: Place) {
        let tokens = self.tokens;
        if let Some(top) = self.triples() {
            top.place = place;
            top.predicate = Predicate::default();
            top.parts.start = tokens;
        }
    }

    /// A term, or brackets that are one: a subject, an element of a predicate or an object.
    fn term(&mut self) {
        let tokens = self.tokens;
        if let Some(top) = self.triples() {
            match top.place {
                Place::Subject => {
                    top.parts.subject = tokens - top.parts.start;
                    top.parts.start = tokens;
                }
                Place::Path => top.parts.verb_ends(tokens),
                _ => {}
            }
            top.place = match top.place {
                Place::Subject => Place::Path,
                Place::Path => Place::Predicate,
                Place::Predicate => Place::Object,
                place => place,
            };
        }
    }

    /// A `^^` or a language tag: the string before it did not end its term. That matters for
    /// a subject, after which the scan expects a predicate.
    fn literal_goes_on(&mut self) {
        let after_subject = |top: &&mut Level| top.place == Place::Path;
        if let Some(top) = self.triples().filter(after_subject) {
            top.place = Place::Subject;
            top.parts.start = top.parts.start.saturating_sub(top.parts.subject);
        }
    }

    /// A variable. As a predicate it is all of it, since a path has none.
    fn variable(&mut self) {
        let tokens = self.tokens;
        match self.triples() {
            Some(top) if top.place == Place::Path && !top.in_path => {
                top.parts.verb_ends(tokens);
                top.place = Place::Object;
            }
            _ => self.term(),
        }
    }

    /// A word that is not a prefixed name.
    fn word(&mut self, word: &str) {
        let is = |words: &[&str]| words.iter().any(|w| word.eq_ignore_ascii_case(w));
        if word == "a" || is(&["true", "false"]) {
            self.term();
        } else if is(&["DISTINCT", "MULTI", "SHORTEST"])
            && self.triples().is_some_and(|top| top.place == Place::Path)
        {
            // ARQ's `distinct(path)`, whose parentheses are the element
            self.path_operator(Place::Path);
        } else {
            self.go_to(Place::Other);
        }
    }

    /// An operator that makes a predicate a path, which goes on at `next`.
    fn path_operator(&mut self, next: Place) {
        let tokens = self.tokens;
        let in_predicate = |top: &&mut Level| matches!(top.place, Place::Path | Place::Predicate);
        if let Some(top) = self.triples().filter(in_predicate) {
            top.place = next;
            top.predicate.path = true;
            if next == Place::Predicate {
                top.parts.verb_ends(tokens);
            }
        }
    }

    /// `/` or `^`. Between two elements of a predicate it is a step, and each step is a
    /// pattern of its own, in parentheses too, so it joins the chain of the group.
    fn step(&mut self) -> Result<(), TooDeep> {
        let after_element = |top: &&mut Level| top.place == Place::Predicate;
        if let Some(top) = self.triples().filter(after_element) {
            top.place = Place::Path;
            top.predicate.steps += 1;
            if top.kind == Kind::Paren {
                let group = top.group;
                self.i += 1;
                self.operand();
                return self.lengthen(group, 1);
            }
        }
        self.operator(1, true, true)
    }

    /// A `,`: the parser repeats the predicate for the object that follows. A path makes up
    /// to one pattern per step, each an element of the group's chain, while the triples of
    /// a plain predicate stay in one basic graph pattern.
    fn object(&mut self) -> Result<(), TooDeep> {
        let tokens = self.tokens;
        if let Some(top) = self.triples().filter(|top| top.kind != Kind::Paren) {
            let copied = top.parts.subject + top.parts.verb;
            top.parts.object_starts(tokens);
            self.repeated += copied;
        }
        match self.triples() {
            Some(top) if top.kind != Kind::Paren && top.predicate.path => {
                let (group, patterns) = (top.group, 1 + top.predicate.steps);
                self.lengthen(group, patterns)
            }
            _ => Ok(()),
        }
    }

    /// A `~` or `{|` after an object: the parser copies the triple for the reifier.
    fn reifier(&mut self) {
        let before = self.tokens - 1;
        if let Some(top) = self.triples() {
            let parts = &mut top.parts;
            if parts.object == 0 {
                parts.object = before - parts.before_object.min(before);
            }
            let copied = parts.subject + parts.verb + parts.object;
            self.repeated += copied;
        }
    }

    /// Add `elements` to the chain of the level at `owner`.
    fn lengthen(&mut self, owner: usize, elements: usize) -> Result<(), TooDeep> {
        self.levels[owner].chain += elements;
        self.open_depth += elements;
        self.check_depth(self.open_depth)
    }

    /// An IRI after `DESCRIBE`: the parser joins one `Extend` per IRI, so each is an
    /// element of a chain like the steps of a path.
    fn describe_item(&mut self) -> Result<(), TooDeep> {
        if self.describe && self.levels.len() == 1 {
            self.levels[0].chain += 1;
            self.open_depth += 1;
            return self.check_depth(self.open_depth);
        }
        Ok(())
    }

    /// A name does not end with an unescaped `.`: `ex:a.` is `ex:a` and `.`.
    fn trailing_dots(&mut self) {
        while self.b[self.i - 1] == b'.' && self.b[self.i - 2] != b'\\' {
            self.i -= 1;
        }
    }

    fn number(&mut self) {
        while self.at(self.i).is_ascii_digit() {
            self.i += 1;
        }
        if self.at(self.i) == b'.' && self.at(self.i + 1).is_ascii_digit() {
            self.i += 1;
            while self.at(self.i).is_ascii_digit() {
                self.i += 1;
            }
        }
        if matches!(self.at(self.i), b'e' | b'E') {
            let mut j = self.i + 1;
            if matches!(self.at(j), b'+' | b'-') {
                j += 1;
            }
            if self.at(j).is_ascii_digit() {
                self.i = j;
                while self.at(self.i).is_ascii_digit() {
                    self.i += 1;
                }
            }
        }
    }

    /// Skip a string, or only its quote when no string token starts there. A long string
    /// that does not end is the empty string and what follows, as the longest match reads
    /// it.
    fn string(&mut self, q: u8) {
        if self.at(self.i + 1) == q && self.at(self.i + 2) == q {
            let mut j = self.i + 3;
            while j < self.b.len() {
                if self.b[j] == q && self.at(j + 1) == q && self.at(j + 2) == q {
                    self.i = j + 3;
                    return;
                }
                if self.b[j] == b'\\' {
                    match self.escape(j) {
                        Some(len) => j += len,
                        None => break,
                    }
                } else {
                    j += 1;
                }
            }
        }
        let mut j = self.i + 1;
        while j < self.b.len() {
            match self.b[j] {
                c if c == q => {
                    self.i = j + 1;
                    return;
                }
                b'\n' | b'\r' => break,
                b'\\' => match self.escape(j) {
                    Some(len) => j += len,
                    None => break,
                },
                _ => j += 1,
            }
        }
        self.i += 1;
    }

    /// The length of the escape sequence at `j` (`\n`, `\"`, `é`, …), if valid.
    fn escape(&self, j: usize) -> Option<usize> {
        match self.at(j + 1) {
            b't' | b'b' | b'n' | b'r' | b'f' | b'"' | b'\'' | b'\\' => Some(2),
            b'u' => self.hex(j + 2, 4).then_some(6),
            b'U' => self.hex(j + 2, 8).then_some(10),
            _ => None,
        }
    }

    fn hex(&self, from: usize, n: usize) -> bool {
        (from..from + n).all(|j| self.at(j).is_ascii_hexdigit())
    }

    /// The end of the IRI at `<`, by the grammar's `IRIREF` terminal (so in `?a < ?b` and
    /// `?a <?b` the `<` is an operator).
    fn iri_end(&self) -> Option<usize> {
        let mut j = self.i + 1;
        while j < self.b.len() {
            match self.b[j] {
                b'>' => return Some(j + 1),
                b'<' | b'"' | b'{' | b'}' | b'|' | b'^' | b'`' | 0..=b' ' => return None,
                b'\\' => match self.at(j + 1) {
                    b'u' if self.hex(j + 2, 4) => j += 6,
                    b'U' if self.hex(j + 2, 8) => j += 10,
                    _ => return None,
                },
                _ => j += 1,
            }
        }
        None
    }

    fn check_nesting(&self, nesting: usize) -> Result<(), TooDeep> {
        if nesting > self.max_nesting {
            return Err(TooDeep {
                offset: self.i,
                message: format!("nested deeper than {} levels", self.max_nesting),
            });
        }
        Ok(())
    }

    fn check_depth(&self, depth: usize) -> Result<(), TooDeep> {
        if depth > self.max_depth {
            return Err(TooDeep {
                offset: self.i,
                message: format!(
                    "nested deeper than {} levels, counting each operator of an expression, \
                     step or object of a property path, element of a group and IRI after DESCRIBE as a level",
                    self.max_depth
                ),
            });
        }
        Ok(())
    }

    /// The pending `!`s apply to the operand that ends here.
    fn release_bangs(&mut self) {
        if self.bangs > 0 {
            let bangs = std::mem::take(&mut self.bangs);
            self.found.brackets = self.found.brackets.max(self.nesting + bangs);
            let top = self.levels.last_mut().expect("the top level is never closed");
            top.inner = top.inner.max(bangs);
        }
    }

    /// A name or IRI: it may be a function, or `EXISTS`, so pending `!`s wait for a
    /// bracket that follows.
    fn callee(&mut self) {
        self.data_next = false;
        if self.values_at == Some(self.levels.len()) {
            self.values_at = None;
        }
    }

    /// A token that ends an operand.
    fn operand(&mut self) {
        self.release_bangs();
        self.callee();
    }

    /// An operator of `len` bytes: one more element of the chain of the expression
    /// (`expr`) or of the group whose triples hold the path (`path`) at this level.
    fn operator(&mut self, len: usize, expr: bool, path: bool) -> Result<(), TooDeep> {
        self.i += len;
        self.operand();
        let top = self.top();
        let owner = match top.kind {
            _ if top.data => return Ok(()),
            Kind::Paren if expr => self.levels.len() - 1,
            Kind::Paren => return Ok(()),
            _ if path => top.group,
            _ => return Ok(()),
        };
        self.lengthen(owner, 1)
    }

    fn open(&mut self, kind: Kind, len: usize) -> Result<(), TooDeep> {
        self.describe = false;
        let parent = self.top();
        // a nested group, FILTER or BIND, a collection or a parenthesized path in a group is
        // one more element of the group's chain
        let element = !parent.data
            && match parent.kind {
                Kind::Top | Kind::Brace => matches!(kind, Kind::Brace | Kind::Paren),
                Kind::Triples => kind == Kind::Paren,
                Kind::Paren => false,
            };
        let at = self.levels.len();
        let data = parent.data
            || (kind == Kind::Brace && (self.data_next || self.values_at == Some(at)));
        let group = if kind == Kind::Brace {
            at
        } else {
            parent.group
        };
        let in_path = kind == Kind::Paren && parent.place == Place::Path && !parent.data;
        let place = match kind {
            Kind::Top => Place::Other,
            Kind::Brace => Place::Subject,
            Kind::Paren if in_path => Place::Path,
            Kind::Paren => Place::Other,
            // `<<` and `<<(` start with a subject, `[` and `{|` with a predicate
            Kind::Triples if self.b[self.i] == b'<' => Place::Subject,
            Kind::Triples => Place::Path,
        };
        if element {
            let owner = parent.group;
            self.levels[owner].chain += 1;
            self.open_depth += 1;
        }
        if kind == Kind::Brace && self.values_at == Some(at) {
            self.values_at = None;
        }
        self.data_next = false;
        let bangs = std::mem::take(&mut self.bangs);
        self.nesting += 1 + bangs;
        self.open_depth += 1 + bangs;
        self.check_nesting(self.nesting)?;
        self.check_depth(self.open_depth)?;
        self.found.brackets = self.found.brackets.max(self.nesting);
        self.levels.push(Level {
            kind,
            bangs,
            chain: 0,
            inner: 0,
            data,
            group,
            place,
            in_path,
            predicate: Predicate::default(),
            parts: Parts {
                start: self.tokens,
                // the blank node or the reifier that `[` and `{|` stand for
                subject: usize::from(kind == Kind::Triples && place == Place::Path),
                ..Parts::default()
            },
        });
        self.i += len;
        Ok(())
    }

    fn close(&mut self, len: usize) -> Result<(), TooDeep> {
        self.release_bangs();
        self.data_next = false;
        self.i += len;
        if self.levels.len() == 1 {
            // a closer without an opener: the parser stops here
            return Ok(());
        }
        let level = self.levels.pop().expect("more than the top level");
        if self.values_at.is_some_and(|at| at > self.levels.len()) {
            self.values_at = None;
        }
        self.nesting -= 1 + level.bangs;
        let own = 1 + level.bangs + level.chain;
        self.open_depth -= own;
        let depth = own + level.inner;
        self.check_depth(self.open_depth + depth)?;
        let parent = self.levels.last_mut().expect("the top level is never closed");
        parent.inner = parent.inner.max(depth);
        if level.in_path {
            parent.predicate.path |= level.predicate.path;
            parent.predicate.steps += level.predicate.steps;
        }
        let place = parent.place;
        match (level.kind, place) {
            // the range of ARQ's `path{n,m}`
            (Kind::Brace, Place::Predicate) => self.path_operator(Place::Predicate),
            // a group, or the arguments of a FILTER, a BIND or another clause
            (Kind::Brace, _) | (Kind::Paren, Place::Other) => self.go_to(Place::Subject),
            _ => {
                self.term();
                // Only a triple term, which `)>>` ends, is repeated whole. The other
                // brackets stand for a blank node or a reifier.
                let node = place == Place::Subject && len != 3;
                if let Some(top) = self.triples().filter(|_| node) {
                    top.parts.subject = 1;
                }
            }
        }
        Ok(())
    }

    /// The end of an update operation: the next one starts its own chains.
    fn end_operation(&mut self) -> Result<(), TooDeep> {
        let top = &mut self.levels[0];
        let depth = top.chain + top.inner;
        self.open_depth -= top.chain;
        top.chain = 0;
        top.inner = 0;
        self.found.depth = self.found.depth.max(depth);
        self.check_depth(depth)
    }
}

//! Streaming Turtle and TriG: a document of any size formatted in one pass (two with
//! `prune-prefixes`) in bounded memory, printing what [`crate::format`] prints, byte for
//! byte. `sort` needs the whole document and does not stream ([`can_stream`]).
//!
//! **Splitting.** A scanner lexes the input a line at a time and finds where top-level
//! items end: a run of directives, a statement (its `.` outside any bracket), a TriG graph
//! block (its `}`); inside a graph block, each statement. Statements are formatted in
//! windows of about [`StreamConfig::window_bytes`] of input, each a document of its own:
//!
//! ```text
//! PREFIX … / BASE …          the prefixes and base in force (as written)
//! [] <#b> <#b> # b
//! .  GRAPH g {               a barrier statement; the graph block being resumed
//! ctx  new items …           the last item of the previous window again, then the new ones
//! }                          when the window ends inside a graph block
//! <#b> <#b> <#b> .           a trailer
//! ```
//!
//! What the printer makes of a statement depends on the statement, its comments, the
//! prefixes in force and the items next to it (blank lines, the comments between them);
//! the window gives it all of these. The previous window's last item comes again (`ctx`)
//! so that the separator and the comments between it and the first new item are the
//! printer's own; its output is cut right after that item's last printed token (where the
//! previous window stopped), and the window's output ends where its last item's does,
//! before the trailer. The prefixes in force are re-declared in their order of
//! declaration, each relative namespace under the base it was declared under, so that
//! IRI compaction, `a` and the numeric shorthands see the same scope. The barrier keeps a
//! context directive block from joining the synthetic prologue (only the document's
//! first directive block is sorted), and its trailing comment keeps a comment that starts
//! the context item's line from trailing the barrier. The document's file header and
//! leading directive block are in the first window, which is the document's own
//! beginning. A graph block that does not fit a window is resumed with a synthetic
//! `GRAPH g {` (unless an ignore pragma may keep it as written: then it is never split).
//!
//! `prune-prefixes` needs facts about the whole document: whether a declaration is used
//! anywhere in its scope (as printed: compacted IRIs count, `a` and dropped datatypes do
//! not), and which labels the declarations printed so far bind (an unused redefinition
//! stays when the binding it replaces was printed with another namespace). A first pass
//! over the same windows collects the uses ([`crate::normalize::prune`] on each window),
//! and the formatting pass hands both to the printer: a trailer that uses every prefix
//! whose declaration is used after the window, and a statement after the prologue that
//! uses every label the output has declared so far. The printer then keeps the
//! prologue's bindings of those labels and drops the others, as the output did. A window
//! never ends right after a directive block then, so a block that prints nothing always
//! has its neighbors in the same window.
//!
//! **Safety checks.** Each window goes through [`crate::check::run`] (comments,
//! idempotence), and its output slice through two checks over the whole document's
//! sequence of slices:
//! - *Graph.* The input slice (after the context item, up to the window's last item) and
//!   the output slice are parsed with oxttl after a prologue of the prefixes and base in
//!   force *in that text*: the input's for the input, the ones the output declared so
//!   far for the output. Their quads must be isomorphic with every labeled blank node
//!   fixed (labels are document-scoped and printed as written; only anonymous nodes may
//!   be renamed). The input slices partition the document's statements and the output
//!   slices the output's, a statement's quads depend only on the prefixes and base in
//!   force, and anonymous nodes of different slices are different nodes, so the union of
//!   the per-slice isomorphisms is an isomorphism of the whole input and output: the
//!   whole-document graph check holds. Directives make no quads; the output's directives
//!   are checked through the statements after them, parsed under the prefixes the output
//!   declared.
//! - *Comments.* The comment texts of all input slices and all output slices are counted
//!   as one multiset, which must be empty at the end: the whole-document comment check.
//!
//! The per-window idempotence check covers each statement in the same surroundings the
//! whole output gives it, which is what formatting the output again sees. A window's
//! output after the context item must start with what the previous window printed for
//! it (the same bytes after its last printed token); anything else refuses the output.

use super::print;
use crate::check::graph::{self, RDF_BASE};
use crate::check::{self, LangImpl};
use crate::doc::Printed;
use crate::lex::{self, LexMode, Token, TokenKind};
use crate::lines::assemble::io_error;
use crate::normalize::{PrefixScope, prune};
use crate::sparql::keywords::Kw;
use crate::syntax::NodeKind;
use crate::tree::{NodeId, TokenId, Tree};
use crate::trivia::{CommentRules, Comments};
use crate::{Check, FormatError, Language, LineStats, Options, OutputStyle, Warning};
use oxrdf::{BlankNode, GraphName, NamedNode, NamedOrBlankNode, Quad, Term, Triple};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, Write};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

/// What streaming needs beyond the [`Options`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamConfig {
    /// bytes of input formatted together (more when one statement is larger)
    pub window_bytes: usize,
    /// the largest statement, directive block or unsplittable graph block held in
    /// memory; beyond it the input is refused with [`FormatError::TooLarge`]
    pub max_statement_bytes: u64,
    /// bytes read from the input at a time
    pub read_bytes: usize,
}

impl Default for StreamConfig {
    fn default() -> StreamConfig {
        StreamConfig {
            window_bytes: 128 << 10,
            max_statement_bytes: 256 << 20,
            read_bytes: 128 << 10,
        }
    }
}

/// Extended options for streaming Turtle and TriG formatting beyond [`StreamConfig`]:
/// selects [`OutputStyle`] (`pretty` or `minified`) and parallel worker count without
/// changing the public fields of [`Options`] or [`StreamConfig`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct TurtleStreamOptions {
    pub config: StreamConfig,
    pub style: OutputStyle,
    /// threads formatting windows in parallel (0: one per core; 1: single-threaded)
    pub threads: usize,
}

impl Default for TurtleStreamOptions {
    fn default() -> TurtleStreamOptions {
        TurtleStreamOptions {
            config: StreamConfig::default(),
            style: OutputStyle::Pretty,
            threads: 0,
        }
    }
}

impl TurtleStreamOptions {
    pub fn new(config: StreamConfig) -> TurtleStreamOptions {
        TurtleStreamOptions {
            config,
            ..TurtleStreamOptions::default()
        }
    }

    pub fn with_style(mut self, style: OutputStyle) -> TurtleStreamOptions {
        self.style = style;
        self
    }

    pub fn with_threads(mut self, threads: usize) -> TurtleStreamOptions {
        self.threads = threads;
        self
    }
}

/// Thread pool for formatting streaming windows across cores.
struct Pool {
    #[cfg(feature = "parallel")]
    own: Option<rayon::ThreadPool>,
    threads: usize,
}

impl Pool {
    fn single() -> Pool {
        Pool {
            #[cfg(feature = "parallel")]
            own: None,
            threads: 1,
        }
    }

    #[cfg(feature = "parallel")]
    fn new(threads: usize) -> Pool {
        if threads == 1 {
            return Pool::single();
        }
        let current = rayon::current_num_threads();
        let own = (threads > 0 && threads != current)
            .then(|| {
                rayon::ThreadPoolBuilder::new()
                    .num_threads(threads)
                    .build()
                    .ok()
            })
            .flatten();
        Pool {
            threads: if own.is_some() { threads } else { current },
            own,
        }
    }

    #[cfg(not(feature = "parallel"))]
    fn new(_threads: usize) -> Pool {
        Pool::single()
    }

    fn batch_size(&self) -> usize {
        self.threads.max(1)
    }

    fn map<T: Send, U: Send>(&self, items: Vec<T>, f: impl Fn(T) -> U + Sync) -> Vec<U> {
        #[cfg(feature = "parallel")]
        if items.len() > 1 && self.threads > 1 {
            use rayon::prelude::*;
            let go = || items.into_par_iter().map(&f).collect();
            return match &self.own {
                Some(p) => p.install(go),
                None => go(),
            };
        }
        items.into_iter().map(f).collect()
    }
}

/// Whether `opts` let Turtle and TriG stream: everything but `sort`, which orders the
/// whole document.
pub fn can_stream(opts: &Options) -> bool {
    !(opts.sort && super::sort::IMPLEMENTED)
}

/// Whether streaming with `opts` reads the input twice (`prune-prefixes`).
pub fn reads_twice(opts: &Options) -> bool {
    opts.prune_prefixes && prune::IMPLEMENTED
}

/// Format Turtle or TriG from `open()` to `w` in bounded memory: the output is
/// [`crate::format`]'s. `open` is called once, or twice with `prune-prefixes`
/// ([`reads_twice`]). Output is written as each window passes its checks: after an
/// error, what was written is only the start of an output that does not exist, so the
/// CLI writes to a temporary file and keeps it only on success.
pub fn format_stream<R: BufRead>(
    open: impl FnMut() -> std::io::Result<R>,
    w: impl Write,
    lang: Language,
    opts: &Options,
    cfg: &StreamConfig,
) -> Result<LineStats, FormatError> {
    format_stream_with_options(open, w, lang, opts, &TurtleStreamOptions::new(cfg.clone()))
}

/// Like [`format_stream`], using [`TurtleStreamOptions`] to select [`OutputStyle`] and
/// parallel worker count.
pub fn format_stream_with_options<R: BufRead>(
    mut open: impl FnMut() -> std::io::Result<R>,
    w: impl Write,
    lang: Language,
    opts: &Options,
    stream_opts: &TurtleStreamOptions,
) -> Result<LineStats, FormatError> {
    let trig = match lang {
        Language::Turtle => false,
        Language::TriG => true,
        _ => return Err(FormatError::unsupported_language(lang)),
    };
    if !can_stream(opts) {
        return Err(FormatError::UnsupportedLanguage {
            language: lang.name().to_string(),
            message: format!(
                "sorted {} is formatted in memory: it cannot stream",
                lang.display_name()
            ),
        });
    }
    let mut opts = crate::clamped(opts);
    opts.cursor = None;
    let cfg = StreamConfig {
        window_bytes: stream_opts.config.window_bytes.max(1),
        read_bytes: stream_opts.config.read_bytes.max(1),
        ..stream_opts.config.clone()
    };
    // When a caller picks a very small window (<= 16 KiB) without explicitly setting
    // `threads`, stay single-threaded so tight heap budgets avoid thread-pool overhead.
    let pool = if stream_opts.threads == 0 && cfg.window_bytes <= 16 << 10 {
        Pool::single()
    } else {
        Pool::new(stream_opts.threads)
    };
    let batch_size = pool.batch_size();
    let mut facts = None;
    if reads_twice(&opts) {
        let mut a = Analysis {
            trig,
            opts: &opts,
            pool: &pool,
            batch_size,
            used: HashSet::new(),
        };
        let scanned = drive(open().map_err(io_error)?, trig, true, &cfg, &mut a)?;
        if scanned.any_statement {
            facts = Some(Facts { used: a.used });
        } else {
            // a document of directives alone is printed as written
            opts.prune_prefixes = false;
        }
    }
    let mut f = Formatter {
        trig,
        lang,
        style: stream_opts.style,
        opts: &opts,
        pool: &pool,
        batch_size,
        w,
        facts: facts.as_ref(),
        out_state: Prologue::default(),
        tail: String::new(),
        comments: HashMap::new(),
        changed: false,
        warnings: Vec::new(),
        seen: HashSet::new(),
    };
    let prune_mode = opts.prune_prefixes;
    let scanned = drive(open().map_err(io_error)?, trig, prune_mode, &cfg, &mut f)?;
    f.w.flush().map_err(io_error)?;
    if f.comments.values().any(|&n| n != 0) {
        return Err(FormatError::Unsafe {
            check: Check::Comments,
        });
    }
    Ok(LineStats {
        statements: scanned.statements,
        changed: f.changed && !scanned.verbatim,
        warnings: f.warnings,
    })
}

// ------------------------------------------------------------------ the input ------

/// The part of the input still needed: from the next window's start to what was read.
struct Buffer {
    bytes: Vec<u8>,
    /// the input offset of `bytes[0]`
    base: u64,
    eof: bool,
    /// line breaks before `base`, and characters between the last one and `base`
    line: u64,
    col: u64,
}

impl Buffer {
    fn end(&self) -> u64 {
        self.base + self.bytes.len() as u64
    }

    /// The end of the complete lines read (at the end of the input: the end).
    fn lines_end(&self) -> u64 {
        if self.eof {
            return self.end();
        }
        let n = self
            .bytes
            .iter()
            .rposition(|&b| b == b'\n' || b == b'\r')
            .map_or(0, |i| i + 1);
        self.base + n as u64
    }

    fn bytes(&self, r: Range<u64>) -> &[u8] {
        &self.bytes[(r.start - self.base) as usize..(r.end - self.base) as usize]
    }

    /// The text of a range the scanner has read (valid UTF-8, on character boundaries).
    fn text(&self, r: Range<u64>) -> &str {
        std::str::from_utf8(self.bytes(r)).expect("scanned text is UTF-8")
    }

    /// Forget everything before `to`.
    fn discard(&mut self, to: u64) {
        let n = (to.max(self.base) - self.base) as usize;
        if n == 0 {
            return;
        }
        let gone = &self.bytes[..n];
        let skip = match self.base {
            0 if gone.starts_with(b"\xEF\xBB\xBF") => 3,
            _ => 0,
        };
        match gone.iter().rposition(|&b| b == b'\n') {
            Some(i) => {
                self.line += gone.iter().filter(|&&b| b == b'\n').count() as u64;
                self.col = chars(&gone[i + 1..]);
            }
            None => self.col += chars(&gone[skip..]),
        }
        self.bytes.drain(..n);
        self.base = to;
    }

    /// The 1-based line and column (Unicode scalar values; a BOM is no column) of input
    /// offset `at`, which is still in the buffer.
    fn position(&self, at: u64) -> (u32, u32) {
        let at = at.clamp(self.base, self.end());
        let mut before = &self.bytes[..(at - self.base) as usize];
        if self.base == 0 && before.starts_with(b"\xEF\xBB\xBF") {
            before = &before[3..];
        }
        let (line, col) = match before.iter().rposition(|&b| b == b'\n') {
            Some(i) => (
                self.line + before.iter().filter(|&&b| b == b'\n').count() as u64,
                chars(&before[i + 1..]),
            ),
            None => (self.line, self.col + chars(before)),
        };
        let clamp = |n: u64| (n + 1).min(u64::from(u32::MAX)) as u32;
        (clamp(line), clamp(col))
    }
}

/// Characters in UTF-8 bytes (continuation bytes do not count).
fn chars(b: &[u8]) -> u64 {
    b.iter().filter(|&&c| (c & 0xC0) != 0x80).count() as u64
}

/// Read up to `n` more bytes.
fn fill(r: &mut impl BufRead, buf: &mut Buffer, n: usize) -> Result<(), FormatError> {
    loop {
        match r.fill_buf() {
            Ok([]) => {
                buf.eof = true;
                return Ok(());
            }
            Ok(b) => {
                let k = b.len().min(n);
                buf.bytes.extend_from_slice(&b[..k]);
                r.consume(k);
                return Ok(());
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(io_error(e)),
        }
    }
}

// ---------------------------------------------------------------- the prologue ------

/// The prefixes and base in force: what a window re-declares.
#[derive(Clone, Debug, Default)]
struct Prologue {
    /// in the order of their latest declaration
    prefixes: Vec<Prefix>,
    /// the base in force, resolved (`None`: the synthetic base of the reference parse)
    base: Option<Arc<str>>,
}

#[derive(Clone, Debug)]
struct Prefix {
    label: String,
    /// as written, `<` `>` included
    iri: String,
    /// the base it was declared under
    base: Option<Arc<str>>,
    /// the declaration's number in the document
    id: u64,
}

impl Prologue {
    fn declare(&mut self, label: &str, iri: &str, id: u64) {
        self.prefixes.retain(|p| p.label != label);
        self.prefixes.push(Prefix {
            label: label.to_string(),
            iri: iri.to_string(),
            base: self.base.clone(),
            id,
        });
    }

    fn rebase(&mut self, written: &str) {
        self.base = resolve(self.base.as_deref(), written);
    }

    /// Apply one directive's significant tokens (`PREFIX` / `@prefix`, `BASE` /
    /// `@base`; anything else, a `VERSION` or a malformed directive, changes nothing).
    /// Whether it declared a prefix.
    fn apply(&mut self, toks: &[(TokenKind, &str)], id: u64) -> bool {
        let Some(kw) = toks
            .first()
            .map(|t| t.1.trim_start_matches('@').to_ascii_lowercase())
        else {
            return false;
        };
        match (kw.as_str(), toks.get(1), toks.get(2)) {
            ("prefix", Some(&(TokenKind::PnameNs, label)), Some(&(TokenKind::IriRef, iri))) => {
                let label = label.strip_suffix(':').unwrap_or(label);
                self.declare(label, iri, id);
                true
            }
            ("base", Some(&(TokenKind::IriRef, iri)), _) => {
                self.rebase(iri);
                false
            }
            _ => false,
        }
    }

    /// Whether both declare the same prefixes (as written, under the same bases) and
    /// base.
    fn same(&self, other: &Prologue) -> bool {
        self.base == other.base
            && self.prefixes.len() == other.prefixes.len()
            && self.prefixes.iter().all(|p| {
                other
                    .prefixes
                    .iter()
                    .any(|q| q.label == p.label && q.iri == p.iri && q.base == p.base)
            })
    }

    /// The directives, one per line, a relative namespace after the base it was declared
    /// under.
    fn write(&self, out: &mut String) {
        let mut written: Option<Arc<str>> = None;
        let base = |out: &mut String, b: &Option<Arc<str>>| {
            out.push_str("BASE ");
            out.push_str(&iri_ref(b.as_deref().unwrap_or(RDF_BASE)));
            out.push('\n');
        };
        for p in &self.prefixes {
            if !absolute(&p.iri) && p.base != written {
                base(out, &p.base);
                written = p.base.clone();
            }
            out.push_str(&format!("PREFIX {}: {}\n", p.label, p.iri));
        }
        if self.base != written {
            base(out, &self.base);
        }
    }
}

/// An IRI written as `<…>` with an absolute scheme and no escapes: no base applies.
fn absolute(iri: &str) -> bool {
    let inner = iri.trim_start_matches('<');
    let Some(colon) = inner.find(':') else {
        return false;
    };
    let scheme = &inner[..colon];
    !inner.contains('\\')
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// `written` (`<…>`) resolved against `base` by the reference parser itself.
fn resolve(base: Option<&str>, written: &str) -> Option<Arc<str>> {
    let text = format!("<urn:s> <urn:p> {written} .");
    let t = oxttl::TurtleParser::new()
        .with_base_iri(base.unwrap_or(RDF_BASE))
        .ok()?
        .for_slice(&text)
        .next()?
        .ok()?;
    match t.object {
        Term::NamedNode(n) => Some(n.into_string().into()),
        _ => None,
    }
}

/// `<iri>` with what `IRIREF` does not allow escaped.
fn iri_ref(iri: &str) -> String {
    let mut s = String::with_capacity(iri.len() + 2);
    s.push('<');
    for c in iri.chars() {
        if c <= ' ' || "<>\"{}|^`\\".contains(c) {
            s.push_str(&format!("\\u{:04X}", c as u32));
        } else {
            s.push(c);
        }
    }
    s.push('>');
    s
}

// ----------------------------------------------------------------- the scanner ------

/// What an item is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// consecutive directives
    Directives,
    /// a statement outside graph blocks
    Statement,
    /// a TriG graph block
    Block,
    /// a statement in a graph block (ending with its `.`)
    Inner,
}

/// A graph block.
#[derive(Debug)]
struct Block {
    /// `GRAPH label {` (or `{`), to resume the block in a window of its own
    opener: String,
    /// a window ended inside it
    split: Cell<bool>,
    /// it may be under an ignore pragma (printed as written): never split
    atomic: bool,
}

/// The end of an item: where a window may end.
#[derive(Clone, Debug)]
struct Cut {
    kind: Kind,
    /// the item's first and last significant tokens
    start: u64,
    end: u64,
    /// the end of the item before it at its level (or the level's start)
    gap: u64,
    /// `gap` ends an item, which a comment on its line may trail
    after_item: bool,
    /// the block of an inner statement, or the block itself
    block: Option<Rc<Block>>,
    /// the document's first top-level item
    first: bool,
    /// the prologue before and after the item
    before: Arc<Prologue>,
    after: Arc<Prologue>,
    /// the prefix declarations of a directive block: where their IRI starts, their id
    decls: Vec<(u64, u64)>,
}

impl Cut {
    /// The graph block an inner statement is in.
    fn inner(&self) -> Option<&Block> {
        match self.kind {
            Kind::Inner => self.block.as_deref(),
            _ => None,
        }
    }

    /// Whether a window may end after this item.
    fn allowed(&self, prune: bool) -> bool {
        match self.kind {
            // the leading block is sorted as the document's first; with prune-prefixes
            // a block may print nothing, which needs its neighbors in the window
            Kind::Directives => !self.first && !prune,
            Kind::Statement => true,
            Kind::Block => !self.block.as_ref().is_some_and(|b| b.split.get()),
            Kind::Inner => !self.block.as_ref().is_some_and(|b| b.atomic),
        }
    }
}

/// Where the scanner is between significant tokens at the top level.
#[derive(Debug)]
enum Top {
    Idle,
    /// in a directive: whether it is an `@` form, its significant tokens
    Directive {
        at_form: bool,
        toks: Vec<(TokenKind, Range<u64>)>,
    },
    /// after a directive: the run goes on if another one follows
    Run,
    /// in a statement: bracket depth, significant tokens, the first two (inline, no alloc)
    Statement {
        depth: u32,
        sig: u32,
        first_len: u8,
        first: [(TokenKind, Range<u64>); 2],
    },
    /// after `GRAPH`: the label's tokens
    Head {
        label: Vec<Range<u64>>,
    },
}

/// A directive run being scanned.
#[derive(Debug)]
struct Run {
    start: u64,
    end: u64,
    gap: u64,
    after_item: bool,
    first: bool,
    before: Arc<Prologue>,
    decls: Vec<(u64, u64)>,
}

/// A graph block being scanned.
#[derive(Debug)]
struct Open {
    info: Rc<Block>,
    start: u64,
    gap: u64,
    after_item: bool,
    first: bool,
    /// the bracket depth in the current statement (`None` between statements)
    depth: Option<u32>,
    inner_start: u64,
    inner_gap: u64,
    inner_after: bool,
}

struct Scanner {
    trig: bool,
    /// what a window may end after
    prune: bool,
    /// where lexing resumes
    pos: u64,
    top: Top,
    item_start: u64,
    /// the current item's leading comments may end with an ignore pragma
    item_pragma: bool,
    gap: u64,
    after_item: bool,
    run: Option<Run>,
    block: Option<Open>,
    state: Arc<Prologue>,
    next_id: u64,
    /// the last comment between items is an ignore pragma
    pragma: bool,
    /// top-level items so far
    items: u64,
    statements: u64,
    any_statement: bool,
    /// a significant token was seen (the file header is over)
    started: bool,
    /// the file header holds `# sparkles-fmt: ignore-file`
    ignore_file: bool,
    cuts: VecDeque<Cut>,
    /// a token no Turtle or TriG document holds was seen (a malformed IRI lexes as
    /// `<` and words): where items end is unknown from there, so the rest is one item,
    /// and the reference parser reports the error
    poisoned: bool,
    /// a deferred UTF-8 error recorded after scanning any valid statements preceding it
    pending_error: Option<FormatError>,
}

/// What the scanner saw of the whole input.
struct Scanned {
    statements: u64,
    any_statement: bool,
    /// copied as written (`ignore-file`)
    verbatim: bool,
}

fn depth_delta(k: TokenKind) -> i32 {
    use TokenKind as T;
    match k {
        T::LBracket | T::LParen | T::LBrace | T::LtLt | T::LtLtParen | T::LBracePipe => 1,
        T::RBracket | T::RParen | T::RBrace | T::GtGt | T::ParenGtGt | T::PipeRBrace => -1,
        _ => 0,
    }
}

fn step(depth: u32, k: TokenKind) -> u32 {
    (depth as i32 + depth_delta(k)).max(0) as u32
}

/// Whether a significant token can be part of a Turtle or TriG document: SPARQL's
/// variables and operators, a lone `<` (a malformed IRI) and words other than the
/// keywords cannot.
fn turtle_token(k: TokenKind, text: &str) -> bool {
    use TokenKind as T;
    match k {
        T::Word => ["a", "true", "false", "prefix", "base", "version", "graph"]
            .iter()
            .any(|w| text.eq_ignore_ascii_case(w)),
        T::Var1
        | T::Var2
        | T::Pipe
        | T::OrOr
        | T::AndAnd
        | T::Bang
        | T::NotEq
        | T::Eq
        | T::Lt
        | T::Le
        | T::Gt
        | T::Ge
        | T::Plus
        | T::Minus
        | T::Star
        | T::Slash
        | T::Hat
        | T::Question
        | T::Colon
        | T::Unknown => false,
        _ => true,
    }
}

/// A graph label: an IRI or a blank node.
fn is_label(k: TokenKind) -> bool {
    use TokenKind as T;
    matches!(
        k,
        T::IriRef | T::PnameLn | T::PnameNs | T::BlankNodeLabel | T::Anon
    )
}

impl Scanner {
    fn new(trig: bool, prune: bool, bom: u64) -> Scanner {
        Scanner {
            trig,
            prune,
            pos: 0,
            top: Top::Idle,
            item_start: 0,
            item_pragma: false,
            gap: bom,
            after_item: false,
            run: None,
            block: None,
            state: Arc::new(Prologue::default()),
            next_id: 0,
            pragma: false,
            items: 0,
            statements: 0,
            any_statement: false,
            started: false,
            ignore_file: false,
            cuts: VecDeque::new(),
            poisoned: false,
            pending_error: None,
        }
    }

    fn push(&mut self, cut: Cut) {
        if !self.poisoned {
            self.cuts.push_back(cut);
        }
    }

    /// Lex complete lines read since the last call and push the items that end in them.
    /// Stops before a token more input may change. A genuine UTF-8 error is stored in
    /// `pending_error` after scanning any valid prefix before it, so earlier queued
    /// windows are always checked and reported first regardless of thread count.
    fn scan(&mut self, buf: &Buffer) -> Result<(), FormatError> {
        let end = buf.lines_end();
        if self.pos >= end {
            return Ok(());
        }
        self.scan_range(buf, end, false)
    }

    /// Scan unambiguous completed tokens in a trailing partial line (`self.pos..buf.end()`,
    /// with no line break yet) so short statements packed onto a long physical line can be
    /// emitted before `--max-bytes` rejects the buffer.
    fn scan_partial(&mut self, buf: &Buffer) -> Result<(), FormatError> {
        let end = buf.end();
        if buf.eof || self.pos >= end || self.pending_error.is_some() {
            return Ok(());
        }
        self.scan_range(buf, end, true)
    }

    fn scan_range(&mut self, buf: &Buffer, end: u64, partial: bool) -> Result<(), FormatError> {
        let from = self.pos;
        let bytes = buf.bytes(from..end);
        let (valid_len, deferred_err) = match std::str::from_utf8(bytes) {
            Ok(_) => (bytes.len(), None),
            Err(e) if partial && e.error_len().is_none() => {
                // incomplete trailing UTF-8 codepoint at the end of a partial line read
                (e.valid_up_to(), None)
            }
            Err(e) => {
                let at = from + e.valid_up_to() as u64;
                let (line, column) = buf.position(at);
                let err = FormatError::Syntax {
                    message: "the input is not valid UTF-8".into(),
                    line,
                    column,
                    offset: at as usize,
                };
                (e.valid_up_to(), Some(err))
            }
        };
        let scan_end = from + valid_len as u64;
        if valid_len > 0 {
            let text = std::str::from_utf8(&bytes[..valid_len]).expect("valid UTF-8 prefix");
            let tokens = lex::lex(text, LexMode::Turtle);
            let stop_on_partial = partial && deferred_err.is_none();
            // On a partial line (no trailing `\n` yet), never commit tokens that could
            // still merge with incoming bytes (e.g. `1.e+` + `2`, `_:a...` + `b`,
            // `ex:a...` + `b`). Only commit tokens strictly before the last unambiguous
            // token boundary (Whitespace or a closed IRI/string/closer before any
            // incomplete comment/unknown/non-Turtle/unsure token).
            let limit = if stop_on_partial {
                let mut hard_stop = tokens.len().saturating_sub(1);
                for (i, t) in tokens.iter().enumerate() {
                    if t.kind == TokenKind::Eof {
                        hard_stop = i;
                        break;
                    }
                    let incomplete = t.kind == TokenKind::Comment
                        || t.kind == TokenKind::Unknown
                        || (!t.kind.is_trivia() && !turtle_token(t.kind, t.text(text)))
                        || self.unsure(text, &tokens, i);
                    if incomplete {
                        hard_stop = i;
                        break;
                    }
                }
                let mut boundary = 0usize;
                for (i, t) in tokens[..hard_stop].iter().enumerate() {
                    if matches!(
                        t.kind,
                        TokenKind::Whitespace
                            | TokenKind::IriRef
                            | TokenKind::StringLong1
                            | TokenKind::StringLong2
                    ) {
                        boundary = i;
                    }
                }
                boundary
            } else {
                tokens.len()
            };
            for (i, t) in tokens.iter().enumerate() {
                if t.kind == TokenKind::Eof {
                    break;
                }
                let at = from + u64::from(t.start);
                if stop_on_partial && i >= limit {
                    self.pos = at;
                    return Ok(());
                }
                let r = at..at + u64::from(t.len);
                if !buf.eof && deferred_err.is_none() && self.unsure(text, &tokens, i) {
                    self.pos = at;
                    return Ok(());
                }
                match t.kind {
                    TokenKind::Whitespace => {}
                    TokenKind::Comment => self.comment(t.text(text)),
                    k => self.significant(buf, k, r)?,
                }
            }
        }
        self.pos = scan_end;
        if let Some(err) = deferred_err {
            self.pending_error = Some(err);
        }
        Ok(())
    }

    /// Whether token `i` may lex differently once more input is read.
    fn unsure(&self, text: &str, tokens: &[Token], i: usize) -> bool {
        let t = tokens[i];
        match t.kind {
            TokenKind::Unknown => t.text(text).starts_with(['"', '\'']),
            // a long string not closed yet lexes as an empty string and a lone quote
            TokenKind::String1 | TokenKind::String2 => {
                let s = t.text(text);
                s.len() == 2 && text[t.start as usize + 2..].starts_with(&s[..1])
            }
            TokenKind::LBracket | TokenKind::LParen => tokens[i + 1..]
                .iter()
                .all(|t| matches!(t.kind, TokenKind::Whitespace | TokenKind::Eof)),
            _ => false,
        }
    }

    fn comment(&mut self, text: &str) {
        if !self.started {
            self.ignore_file |= crate::pragma::is_ignore_file(text);
        }
        let between = match &self.block {
            Some(b) => b.depth.is_none(),
            None => matches!(self.top, Top::Idle | Top::Run),
        };
        if between {
            self.pragma = crate::pragma::is_ignore(text);
        }
    }

    fn significant(
        &mut self,
        buf: &Buffer,
        k: TokenKind,
        r: Range<u64>,
    ) -> Result<(), FormatError> {
        self.started = true;
        self.poisoned |= !turtle_token(k, buf.text(r.clone()));
        if self.block.is_some() {
            self.inner(k, r);
            return Ok(());
        }
        let text = |r: &Range<u64>| buf.text(r.clone());
        match &mut self.top {
            Top::Idle | Top::Run => {
                let directive = match k {
                    TokenKind::LangDir => {
                        matches!(text(&r), "@prefix" | "@base" | "@version").then_some(true)
                    }
                    TokenKind::Word => ["prefix", "base", "version"]
                        .iter()
                        .any(|w| text(&r).eq_ignore_ascii_case(w))
                        .then_some(false),
                    _ => None,
                };
                if let Some(at_form) = directive {
                    if self.run.is_none() {
                        self.run = Some(Run {
                            start: r.start,
                            end: r.end,
                            gap: self.gap,
                            after_item: self.after_item,
                            first: self.items == 0,
                            before: self.state.clone(),
                            decls: Vec::new(),
                        });
                    }
                    self.pragma = false;
                    self.top = Top::Directive {
                        at_form,
                        toks: vec![(k, r)],
                    };
                    return Ok(());
                }
                self.finish_run();
                self.item_start = r.start;
                self.item_pragma = std::mem::take(&mut self.pragma);
                let pragma = self.item_pragma;
                if self.trig && k == TokenKind::Word && text(&r).eq_ignore_ascii_case("graph") {
                    self.top = Top::Head { label: Vec::new() };
                } else if self.trig && k == TokenKind::LBrace {
                    self.open_block("{".to_string(), r.start, r.end, pragma);
                } else {
                    self.top = Top::Statement {
                        depth: step(0, k),
                        sig: 1,
                        first_len: 1,
                        first: [(k, r.clone()), (TokenKind::Eof, 0..0)],
                    };
                    if k == TokenKind::Dot {
                        self.finish_statement(r.end);
                    }
                }
            }
            Top::Directive { at_form, toks } => {
                toks.push((k, r.clone()));
                let n = toks.len();
                let kw = text(&toks[0].1)
                    .trim_start_matches('@')
                    .to_ascii_lowercase();
                let done = match *at_form {
                    true => k == TokenKind::Dot,
                    false => n == if kw == "prefix" { 3 } else { 2 },
                };
                if done {
                    let toks = std::mem::take(toks);
                    let words: Vec<(TokenKind, &str)> =
                        toks.iter().map(|(k, r)| (*k, text(r))).collect();
                    let id = self.next_id;
                    let state = Arc::make_mut(&mut self.state);
                    if state.apply(&words, id) {
                        self.next_id += 1;
                        let run = self.run.as_mut().expect("a directive run");
                        run.decls.push((toks[2].1.start, id));
                    }
                    self.run.as_mut().expect("a directive run").end = r.end;
                    self.top = Top::Run;
                }
            }
            Top::Statement {
                depth,
                sig,
                first_len,
                first,
            } => {
                let first_slice = &first[..*first_len as usize];
                let label_like = match first_slice {
                    [(k0, _)] => *sig == 1 && is_label(*k0),
                    [(TokenKind::LBracket, _), (TokenKind::RBracket, _)] => *sig == 2,
                    _ => false,
                };
                if self.trig && *depth == 0 && k == TokenKind::LBrace && label_like {
                    let label: String = first_slice.iter().map(|(_, r)| text(r)).collect();
                    let (start, pragma) = (self.item_start, self.item_pragma);
                    self.open_block(format!("GRAPH {label} {{"), start, r.end, pragma);
                    return Ok(());
                }
                *depth = step(*depth, k);
                *sig += 1;
                if (*first_len as usize) < 2 {
                    first[*first_len as usize] = (k, r.clone());
                    *first_len += 1;
                }
                if k == TokenKind::Dot && *depth == 0 {
                    self.finish_statement(r.end);
                }
            }
            Top::Head { label } => {
                if k == TokenKind::LBrace {
                    let label: String = label.iter().map(text).collect();
                    let (start, pragma) = (self.item_start, self.item_pragma);
                    self.open_block(format!("GRAPH {label} {{"), start, r.end, pragma);
                } else {
                    label.push(r);
                }
            }
        }
        Ok(())
    }

    fn open_block(&mut self, opener: String, start: u64, brace_end: u64, pragma: bool) {
        self.block = Some(Open {
            info: Rc::new(Block {
                opener,
                split: Cell::new(false),
                atomic: pragma,
            }),
            start,
            gap: self.gap,
            after_item: self.after_item,
            first: self.items == 0,
            depth: None,
            inner_start: 0,
            inner_gap: brace_end,
            inner_after: false,
        });
        self.top = Top::Idle;
        self.any_statement = true;
    }

    /// A significant token inside a graph block.
    fn inner(&mut self, k: TokenKind, r: Range<u64>) {
        let b = self.block.as_mut().expect("in a block");
        match b.depth {
            None if k == TokenKind::RBrace => self.close_block(r.end),
            None => {
                self.pragma = false;
                b.inner_start = r.start;
                b.depth = Some(step(0, k));
                if k == TokenKind::Dot {
                    self.finish_inner(r.end);
                }
            }
            Some(0) if k == TokenKind::RBrace => {
                // the last statement, without its `.`
                self.statements += 1;
                self.close_block(r.end);
            }
            Some(d) => {
                let d = step(d, k);
                b.depth = Some(d);
                if k == TokenKind::Dot && d == 0 {
                    self.finish_inner(r.end);
                }
            }
        }
    }

    fn finish_inner(&mut self, end: u64) {
        let b = self.block.as_mut().expect("in a block");
        let cut = Cut {
            kind: Kind::Inner,
            start: b.inner_start,
            end,
            gap: b.inner_gap,
            after_item: b.inner_after,
            block: Some(b.info.clone()),
            first: false,
            before: self.state.clone(),
            after: self.state.clone(),
            decls: Vec::new(),
        };
        b.depth = None;
        b.inner_gap = end;
        b.inner_after = true;
        self.statements += 1;
        self.push(cut);
    }

    fn close_block(&mut self, end: u64) {
        let b = self.block.take().expect("in a block");
        self.push(Cut {
            kind: Kind::Block,
            start: b.start,
            end,
            gap: b.gap,
            after_item: b.after_item,
            block: Some(b.info),
            first: b.first,
            before: self.state.clone(),
            after: self.state.clone(),
            decls: Vec::new(),
        });
        self.items += 1;
        self.gap = end;
        self.after_item = true;
        self.top = Top::Idle;
    }

    fn finish_statement(&mut self, end: u64) {
        self.statements += 1;
        self.any_statement = true;
        self.push(Cut {
            kind: Kind::Statement,
            start: self.item_start,
            end,
            gap: self.gap,
            after_item: self.after_item,
            block: None,
            first: self.items == 0,
            before: self.state.clone(),
            after: self.state.clone(),
            decls: Vec::new(),
        });
        self.items += 1;
        self.gap = end;
        self.after_item = true;
        self.top = Top::Idle;
    }

    /// End a directive run (the next item is no directive, or the input ended).
    fn finish_run(&mut self) {
        if !matches!(self.top, Top::Run) {
            return;
        }
        let run = self.run.take().expect("a directive run");
        self.push(Cut {
            kind: Kind::Directives,
            start: run.start,
            end: run.end,
            gap: run.gap,
            after_item: run.after_item,
            block: None,
            first: run.first,
            before: run.before,
            after: self.state.clone(),
            decls: run.decls,
        });
        self.items += 1;
        self.gap = run.end;
        self.after_item = true;
        self.top = Top::Idle;
    }

    /// The first cut a window may end at with at least `budget` bytes after `from`.
    fn pick(&self, from: u64, budget: usize) -> Option<usize> {
        self.cuts
            .iter()
            .position(|c| c.allowed(self.prune) && c.end - from >= budget as u64)
    }
}

// ------------------------------------------------------------------ the windows ------

/// One window queued for a pass: the previous window's last item, the new items, where
/// its text starts and ends, and its optional same-line trailing comment at `last.gap`.
struct OwnedWindow {
    ctx: Option<Cut>,
    new: Vec<Cut>,
    /// where the window's text starts in the input
    g: u64,
    /// where it ends (`None`: the end of the input)
    end: Option<u64>,
    c0: Option<Range<u64>>,
}

impl OwnedWindow {
    fn last(&self) -> Option<&Cut> {
        match self.end {
            Some(_) => self.new.last(),
            None => None,
        }
    }

    fn end(&self, buf: &Buffer) -> u64 {
        self.end.unwrap_or(buf.end())
    }

    /// Where the input slice of the window's own items starts: after the context item.
    fn from(&self) -> u64 {
        self.ctx.as_ref().map_or(0, |c| c.end)
    }
}

/// The same-line comment after the gap of `last`, which may trail the item before it.
fn window_c0(buf: &Buffer, last: Option<&Cut>) -> Option<Range<u64>> {
    let last = last?;
    if !last.after_item {
        return None;
    }
    let gap = buf.bytes(last.gap..last.start);
    let at = gap.iter().position(|&b| b != b' ' && b != b'\t')?;
    if gap[at] != b'#' {
        return None;
    }
    let len = gap[at..]
        .iter()
        .position(|&b| b == b'\n' || b == b'\r')
        .unwrap_or(gap.len() - at);
    let start = last.gap + at as u64;
    Some(start..start + len as u64)
}

/// Whether `cut`'s closing separator already sits on a line taken by an earlier trailing
/// comment (matching [`crate::trivia::Comments::line_taken`]): when true, a `# ...`
/// comment after `cut.end` on the same line does NOT trail `cut` and instead belongs to
/// whatever follows it.
fn cut_line_taken(buf: &Buffer, cut: &Cut) -> bool {
    let text = buf.text(cut.start..cut.end);
    let tokens = lex::lex(text, LexMode::Turtle);
    let is_sep =
        |k: TokenKind| matches!(k, TokenKind::Dot | TokenKind::Semicolon | TokenKind::Comma);
    let Some(mut idx) = tokens
        .iter()
        .rposition(|t| !t.kind.is_trivia() && t.kind != TokenKind::Eof)
    else {
        return false;
    };
    while is_sep(tokens[idx].kind) {
        let Some(prev) = tokens[..idx]
            .iter()
            .rposition(|t| !t.kind.is_trivia() && t.kind != TokenKind::Eof)
        else {
            return false;
        };
        // Check if the first comment between `prev` and `idx` sits on `prev`'s same line.
        for t in &tokens[prev + 1..idx] {
            match t.kind {
                TokenKind::Whitespace => {
                    if t.text(text).contains(['\n', '\r']) {
                        break;
                    }
                }
                TokenKind::Comment => return true,
                _ => break,
            }
        }
        idx = prev;
    }
    false
}

/// If `cut` is followed on the same line by horizontal whitespace and a `# ...` comment
/// that trails `cut`, return the byte offset right after that comment (before `\n`/`\r`,
/// or at EOF). If no trailing `#` follows on the same line (or `cut`'s trailing slot is
/// already taken), return `Some(cut.end)`. Returns `None` when more input must be read to
/// decide whether a same-line trailing comment follows or completes.
fn trailing_comment_end(buf: &Buffer, cut: &Cut) -> Option<u64> {
    let at = cut.end;
    let rest = buf.bytes(at..buf.end());
    let mut i = 0usize;
    while i < rest.len() && matches!(rest[i], b' ' | b'\t') {
        i += 1;
    }
    if i == rest.len() {
        return buf.eof.then_some(at);
    }
    if rest[i] != b'#' {
        return Some(at);
    }
    i += 1;
    while i < rest.len() && !matches!(rest[i], b'\n' | b'\r') {
        i += 1;
    }
    if i == rest.len() && !buf.eof {
        return None;
    }
    // If the trailing comment contains invalid UTF-8, leave it for the next window / scanner
    // to report as a syntax error instead of panicking in `buf.text(...)`.
    if std::str::from_utf8(&rest[..i]).is_err() {
        return Some(at);
    }
    if cut_line_taken(buf, cut) {
        return Some(at);
    }
    Some(at + i as u64)
}

/// The barrier between a window's prologue and its context item.
const BARRIER: &str = "[] <#b> <#b> # b\n. ";

/// What a pass does with each batch of windows.
trait Pass {
    /// Maximum windows accepted per batch (1 = sequential).
    fn batch_size(&self) -> usize {
        1
    }

    /// Whether the pass must flush right after a window that changes output directive state.
    fn flush_on_directives(&self) -> bool {
        false
    }

    /// Handle a non-empty batch of consecutive windows in document order; returns whether
    /// `c0` of the last window in the batch trails the item before it.
    fn windows(&mut self, buf: &Buffer, batch: &[OwnedWindow]) -> Result<bool, FormatError>;

    /// Copy input as it is (`ignore-file`); whether to go on.
    fn verbatim(&mut self, bytes: &[u8]) -> Result<bool, FormatError>;
}

/// The window texts of both passes.
struct Texts {
    /// what the printer formats
    window: String,
    /// where the input starts in `window`
    head: usize,
    /// where the input ends in `window`
    body_end: usize,
}

/// The text of window `w`: its prologue and barrier (the opener of a resumed graph
/// block), the input from `w.g`, then the closer of a graph block left open and the
/// trailer using the prefixes `uses`. A statement using the prefixes `kept` (each
/// `label:`) follows the prologue: with `prune-prefixes`, their declarations there stay.
fn window_text(buf: &Buffer, w: &OwnedWindow, kept: &[String], uses: &[String]) -> Texts {
    let end = w.end(buf);
    let mut text = String::with_capacity((end - w.g) as usize + 512);
    if let Some(ctx) = &w.ctx {
        ctx.before.write(&mut text);
        if !kept.is_empty() {
            text.push_str("<#b> <#b> ");
            text.push_str(&kept.join(", "));
            text.push_str(" .\n");
        }
        text.push_str(BARRIER);
        if let Some(b) = ctx.inner() {
            text.push_str(&b.opener);
            text.push(' ');
        }
    }
    let head = text.len();
    text.push_str(buf.text(w.g..end));
    let body_end = text.len();
    if let Some(last) = w.last() {
        if last.kind == Kind::Inner {
            text.push_str("\n}");
        }
        text.push_str("\n<#b> <#b> ");
        match uses.is_empty() {
            true => text.push_str("<#b>"),
            false => text.push_str(&uses.join(", ")),
        }
        text.push_str(" .\n");
    }
    Texts {
        window: text,
        head,
        body_end,
    }
}

/// Read, scan and hand batches of windows to `pass`.
fn drive(
    mut r: impl BufRead,
    trig: bool,
    prune: bool,
    cfg: &StreamConfig,
    pass: &mut dyn Pass,
) -> Result<Scanned, FormatError> {
    let mut buf = Buffer {
        bytes: Vec::new(),
        base: 0,
        eof: false,
        line: 0,
        col: 0,
    };
    // the BOM is no part of the text after it
    while buf.bytes.len() < 3 && !buf.eof {
        fill(&mut r, &mut buf, cfg.read_bytes)?;
    }
    let bom = match buf.bytes.starts_with(b"\xEF\xBB\xBF") {
        true => 3,
        false => 0,
    };
    let mut sc = Scanner::new(trig, prune, bom);
    let mut ctx: Option<Cut> = None;
    let mut g = 0u64;
    let mut batch: Vec<OwnedWindow> = Vec::new();
    let mut batch_start = 0u64;
    let batch_limit = pass.batch_size().max(1);
    let flush_directives = pass.flush_on_directives();
    let max_batch_bytes = (cfg.window_bytes as u64)
        .saturating_mul(batch_limit as u64)
        .saturating_mul(2)
        .max(128 << 10);
    loop {
        sc.scan(&buf)?;
        if sc.ignore_file && (sc.started || buf.eof) {
            // as written
            let mut go = pass.verbatim(&buf.bytes)?;
            while go && !buf.eof {
                buf.bytes.clear();
                fill(&mut r, &mut buf, cfg.read_bytes.max(64 << 10))?;
                go = pass.verbatim(&buf.bytes)?;
            }
            return Ok(Scanned {
                statements: 0,
                any_statement: true,
                verbatim: true,
            });
        }
        loop {
            let from = ctx.as_ref().map_or(0, |c| c.end);
            // past the statement limit or a deferred UTF-8 error, every completed item goes
            let budget =
                match buf.end() - from > cfg.max_statement_bytes || sc.pending_error.is_some() {
                    true => 0,
                    false => cfg.window_bytes,
                };
            let Some(mut k) = sc.pick(from, budget) else {
                break;
            };
            // when batching large windows, avoid splitting right after a trailing comment
            // when a nearby cut has none, so parallel batches stay full
            if batch_limit > 1
                && cfg.window_bytes >= 1024
                && window_c0(&buf, Some(&sc.cuts[k])).is_some()
            {
                let max_end = from.saturating_add((cfg.window_bytes as u64).saturating_mul(2));
                let look_end = (k + 9).min(sc.cuts.len());
                for j in k + 1..look_end {
                    let c = &sc.cuts[j];
                    if c.end > max_end || c.end - c.start > cfg.max_statement_bytes {
                        break;
                    }
                    if c.allowed(prune)
                        && window_c0(&buf, Some(c)).is_none()
                        && trailing_comment_end(&buf, c).is_some()
                    {
                        k = j;
                        break;
                    }
                }
            }
            // Advance the window boundary past any same-line trailing `# ...` comment so
            // the formatter always sees the complete trailing-comment context identically.
            let Some(win_end) = trailing_comment_end(&buf, &sc.cuts[k]) else {
                break;
            };
            let mut new: Vec<Cut> = sc.cuts.drain(..=k).collect();
            // a split graph block is held a part at a time
            let whole = |c: &&Cut| {
                c.kind != Kind::Block || !c.block.as_ref().is_some_and(|b| b.split.get())
            };
            if new
                .iter()
                .filter(whole)
                .any(|c| c.end - c.start > cfg.max_statement_bytes)
            {
                if !batch.is_empty() {
                    pass.windows(&buf, &batch)?;
                    batch.clear();
                }
                return Err(FormatError::TooLarge);
            }
            new.last_mut().expect("a cut").end = win_end;
            let last = new.last().expect("a cut").clone();
            if last.kind == Kind::Inner
                && let Some(b) = &last.block
            {
                b.split.set(true);
            }
            let c0 = window_c0(&buf, Some(&last));
            let has_directives = ctx.is_none() || new.iter().any(|c| c.kind == Kind::Directives);
            let must_flush = c0.is_some()
                || batch.len() + 1 >= batch_limit
                || (flush_directives && has_directives)
                || buf.end().saturating_sub(batch_start) >= max_batch_bytes;
            batch.push(OwnedWindow {
                ctx: ctx.take(),
                new,
                g,
                end: Some(win_end),
                c0: c0.clone(),
            });
            ctx = Some(last.clone());
            if must_flush {
                let trails = pass.windows(&buf, &batch)?;
                batch.clear();
                g = match (c0, trails) {
                    (Some(c), true) => c.end,
                    _ => last.gap,
                };
                batch_start = g;
                buf.discard(g);
            } else {
                // `c0` is `None`, so the next window always starts at `last.gap`
                g = last.gap;
            }
        }
        if let Some(err) = sc.pending_error.take() {
            if !batch.is_empty() {
                pass.windows(&buf, &batch)?;
                batch.clear();
                buf.discard(g);
            }
            return Err(err);
        }
        if buf.eof && sc.pos >= buf.end() {
            break;
        }
        let from = ctx.as_ref().map_or(0, |c| c.end);
        if buf.end() - from > cfg.max_statement_bytes {
            // Before rejecting as TooLarge, scan any unambiguous completed statements
            // inside a trailing partial line (after the last `\n`).
            let before_cuts = sc.cuts.len();
            sc.scan_partial(&buf)?;
            if sc.cuts.len() > before_cuts || sc.pending_error.is_some() {
                continue;
            }
            if !batch.is_empty() {
                pass.windows(&buf, &batch)?;
                batch.clear();
                buf.discard(g);
            }
            return Err(too_large(&buf, ctx.as_ref(), g, trig));
        }
        if let Err(err) = fill(&mut r, &mut buf, cfg.read_bytes) {
            if !batch.is_empty() {
                pass.windows(&buf, &batch)?;
                batch.clear();
                buf.discard(g);
            }
            return Err(err);
        }
    }
    sc.finish_run();
    let new: Vec<Cut> = sc.cuts.drain(..).collect();
    batch.push(OwnedWindow {
        ctx: ctx.take(),
        new,
        g,
        end: None,
        c0: None,
    });
    pass.windows(&buf, &batch)?;
    Ok(Scanned {
        statements: sc.statements,
        any_statement: sc.any_statement,
        verbatim: false,
    })
}

/// A statement over the size limit: the reference parser's error when it finds one
/// before the end of what was read, else [`FormatError::TooLarge`].
fn too_large(buf: &Buffer, ctx: Option<&Cut>, g: u64, trig: bool) -> FormatError {
    let from = ctx.map_or(g, |c| c.end);
    let mut text = String::new();
    if let Some(c) = ctx {
        c.after.write(&mut text);
        if let Some(b) = c.inner() {
            text.push_str(&b.opener);
            text.push(' ');
        }
    }
    let head = text.len();
    let end = if buf.lines_end() > from {
        buf.lines_end()
    } else {
        buf.end()
    };
    let raw = buf.bytes(from..end);
    let valid_len = match std::str::from_utf8(raw) {
        Ok(_) => raw.len(),
        Err(e) => e.valid_up_to(),
    };
    let Ok(rest) = std::str::from_utf8(&raw[..valid_len]) else {
        return FormatError::TooLarge;
    };
    text.push_str(rest);
    let tokens = lex::lex(&text, LexMode::Turtle);
    // Only check nesting on complete tokens before any unclosed string literal, IRI, or
    // trailing comment (a truncated `"""...` lexes as `""` + Unknown(`"`) and would
    // otherwise count brackets that live inside the string literal).
    let mut safe_toks = tokens.len();
    for (i, t) in tokens.iter().enumerate() {
        if t.kind == TokenKind::Eof {
            safe_toks = i;
            break;
        }
        let unclosed_long = matches!(t.kind, TokenKind::String1 | TokenKind::String2) && {
            let s = t.text(&text);
            s.len() == 2 && text[t.start as usize + 2..].starts_with(&s[..1])
        };
        let unclosed = matches!(t.kind, TokenKind::Unknown | TokenKind::Lt | TokenKind::Le)
            || unclosed_long
            || (t.kind == TokenKind::Comment && t.end() == text.len());
        if unclosed {
            safe_toks = i;
            break;
        }
    }
    let safe_end = tokens
        .get(safe_toks)
        .map_or(text.len(), |t| t.start as usize);
    if let Err(FormatError::Unsupported {
        message,
        line,
        column,
    }) = crate::sparql::nesting(&text, &tokens[..safe_toks])
    {
        let off = crate::offset_of(&text, line, column);
        let abs = from + off.saturating_sub(head) as u64;
        let (line, column) = buf.position(abs.min(end));
        return FormatError::Unsupported {
            message,
            line,
            column,
        };
    }
    let lang = match trig {
        true => Language::TriG,
        false => Language::Turtle,
    };
    match graph::parse(&text, lang) {
        Err(FormatError::Syntax {
            message, offset, ..
        }) if offset < safe_end && offset + 64 < text.len() => {
            let at = from + offset.saturating_sub(head) as u64;
            let (line, column) = buf.position(at);
            FormatError::Syntax {
                message,
                line,
                column,
                offset: at as usize,
            }
        }
        _ => FormatError::TooLarge,
    }
}

// ------------------------------------------------------------- the first pass ------

/// The global facts `prune-prefixes` needs.
struct Facts {
    /// the declarations used in their scope
    used: HashSet<u64>,
}

/// The first pass: which declarations the printed document uses.
struct Analysis<'a> {
    trig: bool,
    opts: &'a Options,
    pool: &'a Pool,
    batch_size: usize,
    used: HashSet<u64>,
}

struct AnalysisJob {
    texts: Texts,
    prologue: Option<Arc<Prologue>>,
    decls: HashMap<u64, u64>,
    g: u64,
    c0_at: Option<u64>,
}

struct AnalysisResult {
    used: Vec<u64>,
    trails: bool,
}

impl Pass for Analysis<'_> {
    fn batch_size(&self) -> usize {
        self.batch_size
    }

    fn windows(&mut self, buf: &Buffer, batch: &[OwnedWindow]) -> Result<bool, FormatError> {
        let jobs: Vec<AnalysisJob> = batch
            .iter()
            .map(|w| {
                let texts = window_text(buf, w, &[], &[]);
                let mut decls: HashMap<u64, u64> = HashMap::new();
                for c in w.ctx.iter().chain(&w.new) {
                    decls.extend(c.decls.iter().copied());
                }
                let c0_at = w.c0.as_ref().map(|c| texts.head as u64 + (c.start - w.g));
                AnalysisJob {
                    texts,
                    prologue: w.ctx.as_ref().map(|c| c.before.clone()),
                    decls,
                    g: w.g,
                    c0_at,
                }
            })
            .collect();
        let trig = self.trig;
        let opts = self.opts;
        let results = self.pool.map(jobs, |job| {
            let text = job.texts.window.as_str();
            let tokens = lex::lex(text, LexMode::Turtle);
            if crate::sparql::nesting(text, &tokens).is_err() {
                // the formatting pass reports the nesting error with exact coordinates
                return AnalysisResult {
                    used: Vec::new(),
                    trails: false,
                };
            }
            let tree = match super::parse::parse(text, tokens, trig) {
                Ok(tree) => tree,
                // the formatting pass reports it (as the reference parser's syntax error)
                Err(_) => {
                    return AnalysisResult {
                        used: Vec::new(),
                        trails: false,
                    };
                }
            };
            let comments = Comments::attach(&tree, &print::RULES);
            let scope = PrefixScope::from_tree(&tree);
            let unused =
                prune::unused_declarations_with(&tree, &scope, opts, |n| comments.ignored(n));
            let mut used = Vec::new();
            for d in tree.child_nodes(tree.root()) {
                if tree.kind(d) != NodeKind::PrefixDecl || unused.contains(&d) {
                    continue;
                }
                let (label, iri_at) = decl_parts(&tree, d);
                let id = match iri_at < job.texts.head {
                    true => job
                        .prologue
                        .as_ref()
                        .and_then(|p| p.prefixes.iter().find(|p| p.label == label))
                        .map(|p| p.id),
                    false => job
                        .decls
                        .get(&(job.g + (iri_at - job.texts.head) as u64))
                        .copied(),
                };
                if let Some(id) = id {
                    used.push(id);
                }
            }
            let trails = trails_at(&tree, &comments, job.c0_at);
            AnalysisResult { used, trails }
        });
        let mut last_trails = false;
        for r in results {
            self.used.extend(r.used);
            last_trails = r.trails;
        }
        Ok(last_trails)
    }

    fn verbatim(&mut self, _: &[u8]) -> Result<bool, FormatError> {
        Ok(false)
    }
}

/// A prefix declaration's label and the offset of its IRI token.
fn decl_parts(tree: &Tree<'_>, d: NodeId) -> (String, usize) {
    let (mut label, mut at) = (String::new(), 0);
    for e in tree.children(d) {
        if let crate::tree::Element::Token(t) = *e {
            match tree.token_kind(t) {
                TokenKind::PnameNs => {
                    let s = tree.token_text(t);
                    label = s.strip_suffix(':').unwrap_or(s).to_string();
                }
                TokenKind::IriRef => at = tree.token(t).start as usize,
                _ => {}
            }
        }
    }
    (label, at)
}

/// Whether the comment at `c0_at` trails a node of the window's tree.
fn trails_at(tree: &Tree<'_>, comments: &Comments, c0_at: Option<u64>) -> bool {
    let Some(at) = c0_at else {
        return false;
    };
    let Ok(i) = tree
        .tokens
        .binary_search_by_key(&at, |t| u64::from(t.start))
    else {
        return false;
    };
    let id = TokenId(i as u32);
    (0..tree.len()).any(|n| comments.trailing(NodeId(n as u32)).contains(&id))
}

// ---------------------------------------------------------- the formatting pass ------

/// The formatting pass.
struct Formatter<'a, W: Write> {
    trig: bool,
    lang: Language,
    style: OutputStyle,
    opts: &'a Options,
    pool: &'a Pool,
    batch_size: usize,
    w: W,
    facts: Option<&'a Facts>,
    /// the prefixes and base the output declared so far
    out_state: Prologue,
    /// what the previous window printed after its last item's last printed token
    tail: String,
    /// comment texts: input minus output
    comments: HashMap<String, i64>,
    changed: bool,
    warnings: Vec<Warning>,
    seen: HashSet<(&'static str, u32, u32, String)>,
}

/// What the printer hook records about a window.
#[derive(Default)]
struct Stash {
    /// the reference quads of the input slice
    quads: Option<Vec<Quad>>,
    /// output offsets: the context item's and the last item's last printed tokens, the
    /// trailer's first
    ctx_last: Option<usize>,
    last_last: Option<usize>,
    trailer: Option<usize>,
    c0_trails: bool,
    /// the labels written in the window
    labels: HashSet<String>,
    /// the comments of the input slice
    comments: Vec<String>,
    printed: bool,
}

/// A window in the pipeline: oxttl parses the input slice (with its prologue) for the
/// syntax errors and the graph check, and the printer records where the items are.
struct WindowLang<'a> {
    trig: bool,
    style: OutputStyle,
    /// the input slice after the prologue in force
    check: &'a str,
    /// byte offset in `check` where the window's input slice begins
    check_head: usize,
    /// byte offsets in `check` where each completed item in this window ends
    check_cut_ends: &'a [usize],
    /// whether `check` was opened with a resumed TriG graph block opener
    in_graph: bool,
    /// byte offset in `window` (`text`) where the input slice begins (`slice.start`)
    slice_head: usize,
    /// window offsets: the context item, the last item, the trailer, the input slice
    ctx: Option<Range<usize>>,
    last: Option<Range<usize>>,
    trailer: Option<usize>,
    slice: Range<usize>,
    c0: Option<usize>,
    stash: RefCell<Stash>,
}

impl LangImpl for WindowLang<'_> {
    type Reference = ();

    fn language(&self) -> Language {
        match self.trig {
            false => Language::Turtle,
            true => Language::TriG,
        }
    }

    fn lex_mode(&self) -> LexMode {
        LexMode::Turtle
    }

    fn reference(&self, text: &str, tokens: &[Token]) -> Result<(), FormatError> {
        if let Err(nest_err) = crate::sparql::nesting(text, tokens) {
            // Check whether any completed statement strictly before the overly nested
            // statement has an earlier syntax error, so error reporting is independent of
            // how many statements were grouped into this window (and thus of thread count).
            if let FormatError::Unsupported { line, column, .. } = &nest_err {
                let nest_off_window = crate::offset_of(text, *line, *column);
                let nest_off_check = self
                    .check_head
                    .saturating_add(nest_off_window.saturating_sub(self.slice_head));
                if let Some(&prefix_end) = self
                    .check_cut_ends
                    .iter()
                    .rev()
                    .find(|&&e| e < nest_off_check)
                    && prefix_end > self.check_head
                {
                    let mut prefix = self.check[..prefix_end].to_string();
                    if self.in_graph {
                        prefix.push_str("\n}");
                    }
                    graph::parse(&prefix, self.language())?;
                }
            }
            return Err(nest_err);
        }
        let quads = graph::parse(self.check, self.language())?;
        self.stash.borrow_mut().quads = Some(quads);
        Ok(())
    }

    fn warnings(&self, _r: &()) -> Vec<Warning> {
        Vec::new()
    }

    fn cst<'s>(&self, text: &'s str, tokens: Vec<Token>, _r: &()) -> Result<Tree<'s>, FormatError> {
        super::parse::parse(text, tokens, self.trig)
    }

    fn rules(&self) -> &dyn CommentRules {
        &print::RULES
    }

    fn print(
        &self,
        tree: &Tree<'_>,
        comments: &Comments,
        opts: &Options,
    ) -> Result<Printed, FormatError> {
        let printed = print::print_with_style(tree, comments, opts, self.trig, self.style)?;
        let mut s = self.stash.borrow_mut();
        if s.printed {
            return Ok(printed);
        }
        s.printed = true;
        let within =
            |r: &Option<Range<usize>>, at: usize| r.as_ref().is_some_and(|r| r.contains(&at));
        for &(id, out, _) in &printed.tok_out {
            let at = tree.tokens[id.0 as usize].start as usize;
            let out = out as usize;
            if within(&self.ctx, at) {
                s.ctx_last = s.ctx_last.max(Some(out));
            }
            if within(&self.last, at) {
                s.last_last = s.last_last.max(Some(out));
            }
            if self.trailer.is_some_and(|t| at >= t) {
                s.trailer = Some(s.trailer.map_or(out, |t| t.min(out)));
            }
        }
        if let Some(c) = self.c0
            && let Ok(i) = tree.tokens.binary_search_by_key(&(c as u32), |t| t.start)
        {
            let id = TokenId(i as u32);
            s.c0_trails =
                (0..tree.len()).any(|n| comments.trailing(NodeId(n as u32)).contains(&id));
        }
        for t in &tree.tokens {
            match t.kind {
                TokenKind::BlankNodeLabel => {
                    s.labels.insert(t.text(tree.src)[2..].to_string());
                }
                TokenKind::Comment if self.slice.contains(&(t.start as usize)) => {
                    s.comments.push(t.text(tree.src).trim_end().to_string());
                }
                _ => {}
            }
        }
        Ok(printed)
    }

    fn equivalent(&self, _r: &(), _output: &str) -> Result<(), FormatError> {
        // checked on the output slice, after the window ([`Formatter::check_graph`])
        Ok(())
    }
}

struct PreparedWindow {
    texts: Texts,
    check_in: String,
    check_head: usize,
    check_cut_ends: Vec<usize>,
    opener: Option<String>,
    closer: bool,
    ctx: Option<Range<usize>>,
    last: Option<Range<usize>>,
    trailer: Option<usize>,
    slice: Range<usize>,
    c0: Option<usize>,
    from: u64,
    end: u64,
    g: u64,
    has_ctx: bool,
    has_last: bool,
    in_state: Option<Arc<Prologue>>,
}

struct Stage1Done {
    formatted: crate::Formatted,
    tokens: Option<Vec<Token>>,
    stash: Stash,
}

struct GraphCheckJob<'a> {
    input: Vec<Quad>,
    in_labels: HashSet<String>,
    out_state: Prologue,
    out: &'a str,
    out_labels: HashSet<String>,
    opener: Option<&'a str>,
    closer: bool,
}

/// Reuse tokens already lexed for `full` on the subrange `cut..body_end` when no
/// non-whitespace token crosses either boundary; otherwise lex `out` directly.
fn slice_out_tokens<'a>(
    full: &str,
    full_tokens: Option<&'a [Token]>,
    cut: usize,
    body_end: usize,
) -> Cow<'a, [Token]> {
    let out = &full[cut..body_end];
    if let Some(toks) = full_tokens {
        let lo = toks.partition_point(|t| (t.start as usize) < cut);
        let prev_ok =
            lo == 0 || toks[lo - 1].end() <= cut || toks[lo - 1].kind == TokenKind::Whitespace;
        let hi = toks.partition_point(|t| (t.start as usize) < body_end);
        let end_ok =
            hi == 0 || toks[hi - 1].end() <= body_end || toks[hi - 1].kind == TokenKind::Whitespace;
        if prev_ok && end_ok {
            let clean_end = if hi > lo && toks[hi - 1].end() > body_end {
                hi - 1
            } else {
                hi
            };
            return Cow::Borrowed(&toks[lo..clean_end]);
        }
    }
    Cow::Owned(lex::lex(out, LexMode::Turtle))
}

impl<W: Write> Pass for Formatter<'_, W> {
    fn batch_size(&self) -> usize {
        self.batch_size
    }

    fn flush_on_directives(&self) -> bool {
        self.facts.is_some()
    }

    fn windows(&mut self, buf: &Buffer, batch: &[OwnedWindow]) -> Result<bool, FormatError> {
        check::deadline(self.opts.deadline)?;
        let prepared: Vec<PreparedWindow> = batch
            .iter()
            .map(|w| {
                let end = w.end(buf);
                let last = w.last();
                // the labels whose declarations the output printed (their bindings in the
                // prologue stay), and the prefixes used after the window
                let (kept, uses) = match self.facts {
                    None => (Vec::new(), Vec::new()),
                    Some(f) => {
                        let kept = w
                            .ctx
                            .as_ref()
                            .map(|c| {
                                c.before
                                    .prefixes
                                    .iter()
                                    .filter(|p| {
                                        self.out_state.prefixes.iter().any(|q| q.label == p.label)
                                    })
                                    .map(|p| format!("{}:", p.label))
                                    .collect()
                            })
                            .unwrap_or_default();
                        let uses = last
                            .map(|l| {
                                l.after
                                    .prefixes
                                    .iter()
                                    .filter(|p| f.used.contains(&p.id))
                                    .map(|p| format!("{}:", p.label))
                                    .collect()
                            })
                            .unwrap_or_default();
                        (kept, uses)
                    }
                };
                let texts = window_text(buf, w, &kept, &uses);
                let at = |abs: u64| texts.head + (abs - w.g) as usize;
                let from = w.from();
                let mut check_in = String::with_capacity((end - from) as usize + 256);
                let opener = w
                    .ctx
                    .as_ref()
                    .and_then(Cut::inner)
                    .map(|b| b.opener.clone());
                if let Some(ctx) = &w.ctx {
                    ctx.after.write(&mut check_in);
                }
                if let Some(o) = &opener {
                    check_in.push_str(o);
                    check_in.push(' ');
                }
                let check_head = check_in.len();
                check_in.push_str(buf.text(from..end));
                let closer = last.is_some_and(|l| l.kind == Kind::Inner);
                if closer {
                    check_in.push_str("\n}");
                }
                let check_cut_ends: Vec<usize> = w
                    .new
                    .iter()
                    .filter(|c| c.end >= from && c.end <= end)
                    .map(|c| check_head + (c.end - from) as usize)
                    .collect();
                let slice = match &w.ctx {
                    Some(c) => at(c.end)..texts.body_end,
                    None => 0..texts.body_end,
                };
                PreparedWindow {
                    ctx: w.ctx.as_ref().map(|c| at(c.start)..at(c.end)),
                    last: last.map(|c| at(c.start)..at(c.end)),
                    trailer: last.map(|_| texts.body_end),
                    slice,
                    c0: w.c0.as_ref().map(|c| at(c.start)),
                    texts,
                    check_in,
                    check_head,
                    check_cut_ends,
                    opener,
                    closer,
                    from,
                    end,
                    g: w.g,
                    has_ctx: w.ctx.is_some(),
                    has_last: last.is_some(),
                    in_state: w.ctx.as_ref().map(|c| c.after.clone()),
                }
            })
            .collect();

        // Stage 1: parse, print, comment-check and idempotence-check windows in parallel.
        let trig = self.trig;
        let style = self.style;
        let opts = self.opts;
        let stage1: Vec<Result<Stage1Done, FormatError>> =
            self.pool
                .map(prepared.iter().enumerate().map(|(i, _)| i).collect(), |i| {
                    let p = &prepared[i];
                    let lang = WindowLang {
                        trig,
                        style,
                        check: &p.check_in,
                        check_head: p.check_head,
                        check_cut_ends: &p.check_cut_ends,
                        in_graph: p.opener.is_some(),
                        slice_head: p.slice.start,
                        ctx: p.ctx.clone(),
                        last: p.last.clone(),
                        trailer: p.trailer,
                        slice: p.slice.clone(),
                        c0: p.c0,
                        stash: RefCell::new(Stash::default()),
                    };
                    let (formatted, tokens) = check::run_with_tokens(&lang, &p.texts.window, opts)?;
                    let stash = lang.stash.into_inner();
                    Ok(Stage1Done {
                        formatted,
                        tokens,
                        stash,
                    })
                });

        // Stage 2: sequentially verify tail continuity, update comments/out_state, and
        // collect slices that need the graph check.
        let unstable = FormatError::Unsafe {
            check: Check::Idempotence,
        };
        let mut done: Vec<Stage1Done> = Vec::with_capacity(stage1.len());
        for (p, res) in prepared.iter().zip(stage1) {
            let d = res.map_err(|e| match e {
                FormatError::Syntax {
                    message, offset, ..
                } => {
                    let abs = p.from + offset.saturating_sub(p.check_head) as u64;
                    syntax(buf, message, abs.min(p.end))
                }
                FormatError::Unsupported {
                    message,
                    line,
                    column,
                } => {
                    let off = crate::offset_of(&p.texts.window, line, column);
                    let abs = p.g + off.saturating_sub(p.texts.head) as u64;
                    let (line, column) = buf.position(abs.min(p.end));
                    FormatError::Unsupported {
                        message,
                        line,
                        column,
                    }
                }
                e => e,
            })?;
            done.push(d);
        }

        let mut slices: Vec<Range<usize>> = Vec::with_capacity(done.len());
        let mut graph_jobs: Vec<GraphCheckJob<'_>> = Vec::new();
        let mut last_trails = false;

        for (p, d) in prepared.iter().zip(&mut done) {
            let o = d.formatted.text.as_str();
            let s = &mut d.stash;
            let cut = match p.has_ctx {
                false => 0,
                true => {
                    let lt = s.ctx_last.ok_or(unstable.clone())?;
                    if o.get(lt..lt + self.tail.len()) != Some(self.tail.as_str()) {
                        return Err(unstable);
                    }
                    lt + self.tail.len()
                }
            };
            let body_end = match (p.has_last, s.trailer) {
                (false, _) => o.len(),
                (true, Some(t)) => o[..t].trim_end_matches(['\n', ' ']).len(),
                (true, None) => return Err(unstable),
            };
            if body_end < cut {
                return Err(unstable);
            }
            if p.has_last {
                let lt = s.last_last.ok_or(unstable.clone())?;
                if lt > body_end {
                    return Err(unstable);
                }
                self.tail = o[lt..body_end].to_string();
            }
            let out = &o[cut..body_end];
            let input = buf.text(p.from..p.end);
            let same_context = match &p.in_state {
                Some(st) => st.same(&self.out_state),
                None => self.out_state.prefixes.is_empty() && self.out_state.base.is_none(),
            };
            let out_tokens = slice_out_tokens(o, d.tokens.as_deref(), cut, body_end);
            // token offsets in `out_tokens` are into `o` when borrowed, or into `out` when owned
            let tok_src = match &out_tokens {
                Cow::Borrowed(_) => o,
                Cow::Owned(_) => out,
            };
            if !(same_context && out == input) {
                self.changed = true;
                let mut out_labels = HashSet::new();
                for t in out_tokens.iter() {
                    if t.kind == TokenKind::BlankNodeLabel {
                        out_labels.insert(t.text(tok_src)[2..].to_string());
                    }
                }
                graph_jobs.push(GraphCheckJob {
                    input: s.quads.take().unwrap_or_default(),
                    in_labels: std::mem::take(&mut s.labels),
                    out_state: self.out_state.clone(),
                    out,
                    out_labels,
                    opener: p.opener.as_deref(),
                    closer: p.closer,
                });
            }
            // the comments, as one multiset over the whole document: fast-path when this
            // window's input and output comments already match in order (no HashMap churn)
            let in_comments = std::mem::take(&mut s.comments);
            let out_comments: Vec<&str> = out_tokens
                .iter()
                .filter(|t| t.kind == TokenKind::Comment)
                .map(|t| t.text(tok_src).trim_end())
                .collect();
            let same_comments = in_comments.len() == out_comments.len()
                && in_comments
                    .iter()
                    .zip(&out_comments)
                    .all(|(a, b)| a.as_str() == *b);
            if !same_comments {
                for c in in_comments {
                    *self.comments.entry(c).or_default() += 1;
                }
                for c in out_comments {
                    match self.comments.get_mut(c) {
                        Some(n) => {
                            *n -= 1;
                            if *n == 0 {
                                self.comments.remove(c);
                            }
                        }
                        None => {
                            self.comments.insert(c.to_string(), -1);
                        }
                    }
                }
            }
            // the directives the output declared (zero-alloc scan over out_tokens)
            let mut idx = 0usize;
            while idx < out_tokens.len() {
                let t = out_tokens[idx];
                idx += 1;
                if t.kind.is_trivia() || t.kind == TokenKind::Eof {
                    continue;
                }
                let word = t.text(tok_src);
                let directive = match t.kind {
                    TokenKind::LangDir => matches!(word, "@prefix" | "@base"),
                    TokenKind::Word => {
                        word.eq_ignore_ascii_case("prefix") || word.eq_ignore_ascii_case("base")
                    }
                    TokenKind::Kw(Kw::Prefix | Kw::Base) => true,
                    _ => false,
                };
                if directive {
                    let mut group = [(t.kind, word); 3];
                    let mut n = 1usize;
                    let mut look = idx;
                    while n < 3 && look < out_tokens.len() {
                        let next = out_tokens[look];
                        look += 1;
                        if !next.kind.is_trivia() && next.kind != TokenKind::Eof {
                            group[n] = (next.kind, next.text(tok_src));
                            n += 1;
                        }
                    }
                    self.out_state.apply(&group[..n], 0);
                }
            }
            for warning in std::mem::take(&mut d.formatted.warnings) {
                self.warn(warning, &p.texts, p.g, buf, p.end);
            }
            slices.push(cut..body_end);
            last_trails = s.c0_trails;
        }

        // Stage 3: verify graph equivalence for changed slices in parallel.
        if !graph_jobs.is_empty() {
            let lang = self.lang;
            let checks = self.pool.map(graph_jobs, |job| check_graph_job(lang, job));
            for r in checks {
                r?;
            }
        }

        // Stage 4: emit verified slices in exact document order.
        for (d, r) in done.iter().zip(slices) {
            self.w
                .write_all(d.formatted.text[r].as_bytes())
                .map_err(io_error)?;
        }
        Ok(last_trails)
    }

    fn verbatim(&mut self, bytes: &[u8]) -> Result<bool, FormatError> {
        self.w.write_all(bytes).map_err(io_error)?;
        Ok(true)
    }
}

/// The graph check of an output slice: its quads, after the prologue the output declared,
/// isomorphic to the input slice's with every labeled blank node fixed.
fn check_graph_job(lang: Language, mut job: GraphCheckJob<'_>) -> Result<(), FormatError> {
    let differs = FormatError::Unsafe {
        check: Check::Graph,
    };
    let mut text = String::with_capacity(job.out.len() + 256);
    job.out_state.write(&mut text);
    if let Some(o) = job.opener {
        text.push_str(o);
        text.push(' ');
        job.out_labels.extend(
            lex::lex(o, LexMode::Turtle)
                .iter()
                .filter(|t| t.kind == TokenKind::BlankNodeLabel)
                .map(|t| t.text(o)[2..].to_string()),
        );
    }
    text.push_str(job.out);
    if job.closer {
        text.push_str("\n}");
    }
    let output = graph::parse(&text, lang).map_err(|_| differs.clone())?;
    if graph::same_order_isomorphic_fixed(
        &job.input,
        Some(&job.in_labels),
        &output,
        Some(&job.out_labels),
    ) {
        return Ok(());
    }
    if graph::isomorphic(
        &fixed(&job.input, &job.in_labels),
        &fixed(&output, &job.out_labels),
    ) {
        Ok(())
    } else {
        Err(differs)
    }
}

impl<W: Write> Formatter<'_, W> {
    /// Record a warning at its place in the input (once).
    fn warn(&mut self, mut warning: Warning, t: &Texts, g: u64, buf: &Buffer, end: u64) {
        if warning.line > 0 {
            let off = crate::offset_of(&t.window, warning.line, warning.column);
            if off < t.head {
                return;
            }
            let abs = (g + (off - t.head) as u64).min(end);
            let (line, column) = buf.position(abs);
            warning.message = warning.message.replacen(
                &format!("at {}:{} ", warning.line, warning.column),
                &format!("at {line}:{column} "),
                1,
            );
            warning.line = line;
            warning.column = column;
        }
        let key = (
            warning.code,
            warning.line,
            warning.column,
            warning.message.clone(),
        );
        if self.seen.insert(key) {
            self.warnings.push(warning);
        }
    }
}

/// A syntax error at input offset `at`.
fn syntax(buf: &Buffer, message: String, at: u64) -> FormatError {
    let (line, column) = buf.position(at);
    FormatError::Syntax {
        message,
        line,
        column,
        offset: at as usize,
    }
}

/// The namespace labeled blank nodes stand in for in the graph check.
const LABELED: &str = "http://sparkles-fmt.invalid/label/";

/// `quads` with the blank nodes labeled `labels` as fixed IRIs.
fn fixed<'a>(quads: &'a [Quad], labels: &HashSet<String>) -> Cow<'a, [Quad]> {
    if labels.is_empty() {
        return Cow::Borrowed(quads);
    }
    let blank = |b: &BlankNode| -> Option<NamedNode> {
        labels
            .contains(b.as_str())
            .then(|| NamedNode::new_unchecked(format!("{LABELED}{}", b.as_str())))
    };
    let subject = |s: &NamedOrBlankNode| match s {
        NamedOrBlankNode::BlankNode(b) => blank(b).map_or_else(|| s.clone(), Into::into),
        _ => s.clone(),
    };
    fn term(t: &Term, subject: &dyn Fn(&NamedOrBlankNode) -> NamedOrBlankNode) -> Term {
        match t {
            Term::BlankNode(b) => match subject(&NamedOrBlankNode::BlankNode(b.clone())) {
                NamedOrBlankNode::NamedNode(n) => n.into(),
                NamedOrBlankNode::BlankNode(b) => b.into(),
            },
            Term::Triple(tr) => Term::Triple(Box::new(Triple::new(
                subject(&tr.subject),
                tr.predicate.clone(),
                term(&tr.object, subject),
            ))),
            t => t.clone(),
        }
    }
    Cow::Owned(
        quads
            .iter()
            .map(|q| Quad {
                subject: subject(&q.subject),
                predicate: q.predicate.clone(),
                object: term(&q.object, &subject),
                graph_name: match &q.graph_name {
                    GraphName::BlankNode(b) => {
                        blank(b).map_or_else(|| q.graph_name.clone(), Into::into)
                    }
                    g => g.clone(),
                },
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(text: &str, trig: bool, opts: &Options, window: usize, read: usize) -> String {
        let cfg = StreamConfig {
            window_bytes: window,
            read_bytes: read,
            ..StreamConfig::default()
        };
        let lang = match trig {
            true => Language::TriG,
            false => Language::Turtle,
        };
        let mut out = Vec::new();
        format_stream(|| Ok(text.as_bytes()), &mut out, lang, opts, &cfg)
            .unwrap_or_else(|e| panic!("{text:?}: {e}"));
        String::from_utf8(out).unwrap()
    }

    fn same(text: &str, trig: bool, opts: &Options) {
        let lang = match trig {
            true => Language::TriG,
            false => Language::Turtle,
        };
        let expected = crate::format(text, lang, opts).unwrap().text;
        for (window, read) in [(1, 1), (1, 7), (40, 3), (1 << 20, 1 << 16)] {
            assert_eq!(
                stream(text, trig, opts, window, read),
                expected,
                "window {window}, read {read}: {text:?}"
            );
        }
    }

    #[test]
    fn statements_and_directives() {
        let o = Options::default();
        same("", false, &o);
        same("# only a comment\n", false, &o);
        same(
            "@prefix ex: <http://e/> .\nex:a ex:b ex:c .\nex:d ex:e 1, 2 .\n\n\nex:f ex:g ex:h . # t\n# end\n",
            false,
            &o,
        );
        same(
            "# header\n\n@prefix z: <http://z/> .\n@prefix a: <http://a/> .\nz:s a:p <http://z/o> .\nBASE <http://b/x/>\nPREFIX r: <r/>\n<s> r:p <http://b/x/r/o> .\nPREFIX a: <http://other/>\n<http://a/s> a:p <http://other/o> .",
            false,
            &o,
        );
        same(
            "PREFIX ex: <http://e/>\nex:s ex:p ex:o . # sparkles-fmt: ignore\nex:t   ex:p   ex:o .\n# sparkles-fmt: ignore\nex:u   ex:p   ex:o .\nex:v ex:p [ ex:q 1 ; ex:r ( 1 2 ) ] .\n",
            false,
            &o,
        );
    }

    #[test]
    fn graph_blocks() {
        let o = Options::default();
        same(
            "PREFIX ex: <http://e/>\nex:g { ex:a ex:b ex:c . ex:d ex:e ex:f . ex:h ex:i 1, 2 } # t\n{ ex:a ex:b ex:c }\nGRAPH _:g { ex:a ex:b ex:c .\n # c\n ex:d ex:e ex:f\n # d\n }\nex:x ex:y ex:z .\n[] { ex:a ex:b ex:c . ex:a ex:b ex:d }\n",
            true,
            &o,
        );
    }

    #[test]
    fn pruned_prefixes() {
        let o = Options {
            prune_prefixes: true,
            ..Options::default()
        };
        same(
            "# about\nPREFIX a: <http://e/a#>\nPREFIX b: <http://e/b#>\na:s a:p 1 .\nPREFIX c: <http://e/c#>\n<http://e/s> <http://e/p> 1 .\n<http://e/s> <http://e/p> 2 .\nPREFIX d: <http://e/d#>\n<http://e/s> <http://e/p> <http://e/b#o> .\nPREFIX a: <http://e/2#>\n<http://e/1#x> <http://e/p> 3 .\n",
            false,
            &o,
        );
        same(
            "PREFIX a: <http://e/a#>\n\n# one\n\nPREFIX b: <http://e/b#>\n",
            false,
            &o,
        );
        // redefinitions: an unused one stays only after a binding of its label printed
        // with another namespace
        same(
            "PREFIX ex: <http://example.org/>\n PREFIX o: <http://example.org/o/> ex:s ex:p _:x . ex:s ex:p '''two\nlines''', '''two\nlines''' . @prefix o: <http://other.org/> . ex:s ex:p '''two\nlines''' .\n",
            false,
            &o,
        );
        same(
            "PREFIX a: <http://e/1#>\na:s a:p 1 .\n<http://e/s> <http://e/p> 1 .\nPREFIX a: <http://e/1#>\n<http://e/s> <http://e/p> 2 .\nPREFIX a: <http://e/2#>\n<http://e/s> <http://e/p> <http://e/1#o> .\nPREFIX a: <http://e/3#>\n<http://e/s> <http://e/p> 3 .\n",
            false,
            &o,
        );
        same(
            "PREFIX a: <http://e/1#>\n<http://e/s> <http://e/p> 1 .\n<http://e/s> <http://e/p> 2 .\nPREFIX a: <http://e/2#>\n<http://e/s> <http://e/p> 3 .\nPREFIX a: <http://e/3#>\na:s a:p 4 .\n",
            false,
            &o,
        );
    }

    #[test]
    fn long_strings_wait_for_their_end() {
        // `'''` read without its end lexes as `''` and a lone quote: the scanner waits
        // for more lines, and every statement still ends an item
        struct Count(Vec<usize>);
        impl Pass for Count {
            fn windows(&mut self, _: &Buffer, batch: &[OwnedWindow]) -> Result<bool, FormatError> {
                for w in batch {
                    self.0.push(w.new.len());
                }
                Ok(false)
            }

            fn verbatim(&mut self, _: &[u8]) -> Result<bool, FormatError> {
                Ok(false)
            }
        }
        let text = "<a> <b> '''two\nlines''' . <a> <b> \"\"\"\nx\"\"\" .\n<a> <b> '''\n''' .\n";
        let cfg = StreamConfig {
            window_bytes: 1,
            read_bytes: 1,
            ..StreamConfig::default()
        };
        let mut count = Count(Vec::new());
        let scanned = drive(text.as_bytes(), false, false, &cfg, &mut count).unwrap();
        assert_eq!(scanned.statements, 3);
        assert_eq!(count.0, [1, 1, 1, 0]);
    }

    #[test]
    fn errors_are_placed_in_the_input() {
        let text = "PREFIX ex: <http://e/>\nex:a ex:b ex:c .\nex:a ex:b .\n";
        let cfg = StreamConfig {
            window_bytes: 1,
            ..StreamConfig::default()
        };
        let e = format_stream(
            || Ok(text.as_bytes()),
            std::io::sink(),
            Language::Turtle,
            &Options::default(),
            &cfg,
        )
        .unwrap_err();
        let expected = crate::format(text, Language::Turtle, &Options::default()).unwrap_err();
        assert_eq!(e, expected);
        let e = format_stream(
            || Ok(&b"<a> <b> \"\xff\" .\n"[..]),
            std::io::sink(),
            Language::Turtle,
            &Options::default(),
            &cfg,
        )
        .unwrap_err();
        assert!(
            matches!(
                e,
                FormatError::Syntax {
                    line: 1,
                    column: 10,
                    ..
                }
            ),
            "{e:?}"
        );
    }
}

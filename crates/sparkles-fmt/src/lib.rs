//! `sparkles-fmt`: an opinionated formatter for SPARQL 1.2 queries and updates, Turtle 1.2
//! and TriG 1.2, N-Triples 1.2 and N-Quads 1.2, JSON-LD 1.1 and the SHACL Compact Syntax.
//! Each language formats
//! once its module says so ([`Language::is_implemented`]); the others are refused with
//! [`FormatError::UnsupportedLanguage`].
//!
//! Output depends only on the syntax tree, the comments, the blank-line groups and the
//! [`Options`]. Formatting never loses a comment, and it refuses its own output unless the
//! output parses to the same algebra as the input, keeps every comment, and formats to
//! itself again ([`FormatError::Unsafe`]).
//!
//! ```
//! use sparkles_fmt::{Language, Options, format};
//!
//! let out = format("SELECT * WHERE { ?s ?p ?o }\n", Language::Sparql, &Options::default()).unwrap();
//! assert!(!out.text.is_empty());
//! ```
//!
//! The pipeline: a lossless lexer ([`lex`]) and concrete syntax tree ([`tree`]), a
//! reference parse (spargebra, oxttl, json-event-parser; [`check`]), the language's
//! printer building a document ([`doc`]) with comments attached ([`trivia`]), the printer,
//! then the safety checks. N-Triples and N-Quads skip the tree: they are formatted and
//! checked statement by statement ([`lines`]), and [`format_lines`] streams them.
//! Only [`format`], [`format_lines`], [`detect`], [`Options`] and the types around them
//! are the stable API; the other modules are public for the crate's own test suites.

use std::path::{Path, PathBuf};
use std::time::Instant;

#[doc(hidden)]
pub mod check;
#[doc(hidden)]
pub mod cursor;
#[doc(hidden)]
pub mod doc;
#[doc(hidden)]
pub mod jsonld;
#[doc(hidden)]
pub mod lex;
#[doc(hidden)]
pub mod lines;
pub mod lint;
#[doc(hidden)]
pub mod normalize;
pub mod options;
pub mod pattern;
#[doc(hidden)]
pub mod pragma;
#[cfg(feature = "json")]
#[doc(hidden)]
pub mod protocol;
#[doc(hidden)]
pub mod shaclc;
#[doc(hidden)]
pub mod sparql;
#[doc(hidden)]
pub mod syntax;
pub mod terminology;
#[doc(hidden)]
pub mod tree;
#[doc(hidden)]
pub mod trivia;
#[doc(hidden)]
pub mod turtle;

// ------------------------------------------------------------------ languages ------

/// A syntax the formatter knows about. Only [`Language::is_implemented`] ones format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Language {
    Sparql,
    Turtle,
    TriG,
    NTriples,
    NQuads,
    JsonLd,
    /// the SHACL Compact Syntax
    Shaclc,
}

impl Language {
    pub const ALL: [Language; 7] = [
        Language::Sparql,
        Language::Turtle,
        Language::TriG,
        Language::NTriples,
        Language::NQuads,
        Language::JsonLd,
        Language::Shaclc,
    ];

    /// `sparql`, `turtle`, `trig`, `ntriples`, `nquads`, `jsonld`, `shaclc`: the names of
    /// `--language` and of the HTTP `language` parameter.
    pub fn name(self) -> &'static str {
        match self {
            Language::Sparql => "sparql",
            Language::Turtle => "turtle",
            Language::TriG => "trig",
            Language::NTriples => "ntriples",
            Language::NQuads => "nquads",
            Language::JsonLd => "jsonld",
            Language::Shaclc => "shaclc",
        }
    }

    /// The name people know it by, for messages (`SPARQL syntax error: …`).
    pub fn display_name(self) -> &'static str {
        match self {
            Language::Sparql => "SPARQL",
            Language::Turtle => "Turtle",
            Language::TriG => "TriG",
            Language::NTriples => "N-Triples",
            Language::NQuads => "N-Quads",
            Language::JsonLd => "JSON-LD",
            Language::Shaclc => "SHACLC",
        }
    }

    /// The language of a [`Language::name`] (ASCII case-insensitive).
    pub fn from_name(name: &str) -> Option<Language> {
        let name = name.trim();
        Language::ALL
            .into_iter()
            .find(|l| l.name().eq_ignore_ascii_case(name))
    }

    /// The language of a raw HTTP body's media type (parameters ignored). `text/plain`
    /// and anything else give `None`.
    pub fn from_media_type(media_type: &str) -> Option<Language> {
        let mt = media_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        Some(match mt.as_str() {
            "application/sparql-query" | "application/sparql-update" => Language::Sparql,
            "text/turtle" => Language::Turtle,
            "application/trig" => Language::TriG,
            "application/n-triples" => Language::NTriples,
            "application/n-quads" => Language::NQuads,
            "application/ld+json" => Language::JsonLd,
            "text/shaclc" => Language::Shaclc,
            _ => return None,
        })
    }

    /// Whether this build formats the language. Each language's module says so, so a
    /// language turns on with the module that implements it.
    pub fn is_implemented(self) -> bool {
        match self {
            Language::Sparql => true,
            Language::Turtle | Language::TriG => turtle::IMPLEMENTED,
            Language::NTriples | Language::NQuads => lines::IMPLEMENTED,
            Language::JsonLd => jsonld::IMPLEMENTED,
            Language::Shaclc => shaclc::IMPLEMENTED,
        }
    }

    /// N-Triples or N-Quads: formatted statement by statement, and streamed by
    /// [`format_lines`].
    pub fn is_line_format(self) -> bool {
        matches!(self, Language::NTriples | Language::NQuads)
    }
}

/// What a path or a text is, for the CLI's walks and for formatting without a language.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Detection {
    Lang(Language),
    /// `.rdf`, `.owl`, `.xml`, or content starting `<?xml` / `<rdf:RDF`: never formatted
    RdfXml,
    /// `.gz`, `.zst`, `.br`, `.lz4`: decompress first
    Compressed,
    /// `.n3` and `.json`: skipped in directory walks; an explicit path needs a language
    SkipInWalk,
    /// nothing to go by (an empty or comment-only text without a known extension)
    Unknown,
}

/// The message for RDF/XML, which is never formatted.
pub const RDF_XML_MESSAGE: &str =
    "RDF/XML formatting is not supported; convert to Turtle to format";

/// The detection of a path by its extension alone (ASCII case-insensitive), `None` for an
/// unknown extension. Directory walks visit only paths this recognizes.
pub fn detect_path(path: &Path) -> Option<Detection> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "rq" | "ru" | "sparql" => Detection::Lang(Language::Sparql),
        "ttl" | "turtle" => Detection::Lang(Language::Turtle),
        "trig" => Detection::Lang(Language::TriG),
        "nt" => Detection::Lang(Language::NTriples),
        "nq" => Detection::Lang(Language::NQuads),
        "jsonld" => Detection::Lang(Language::JsonLd),
        "shaclc" | "shc" => Detection::Lang(Language::Shaclc),
        "rdf" | "owl" | "xml" => Detection::RdfXml,
        "n3" | "json" => Detection::SkipInWalk,
        "gz" | "zst" | "br" | "lz4" => Detection::Compressed,
        _ => return None,
    })
}

/// The language of a document: by the extension of `path` when it has a known one, else
/// by sniffing `text` (the first significant token after comments, whitespace and a
/// `PREFIX`/`BASE`/`VERSION` prologue). Sniffing never answers N-Triples, which is also
/// valid Turtle; it needs `.nt` or an explicit language.
pub fn detect(path: Option<&Path>, text: &str) -> Detection {
    if let Some(d) = path.and_then(detect_path) {
        return d;
    }
    sniff(text)
}

fn sniff(text: &str) -> Detection {
    use lex::TokenKind as T;
    let tokens = lex::lex(text, lex::LexMode::Sparql);
    let sig: Vec<lex::Token> = tokens.into_iter().filter(|t| !t.kind.is_trivia()).collect();
    let at = |i: usize| sig.get(i).map_or(T::Eof, |t| t.kind);
    let word = |i: usize| match sig.get(i) {
        Some(t) if matches!(t.kind, T::Word | T::LangDir) => {
            t.text(text).trim_start_matches('@').to_ascii_lowercase()
        }
        _ => String::new(),
    };
    let Some(first) = sig.first().filter(|t| t.kind != T::Eof) else {
        return Detection::Unknown;
    };
    let rest = &text[first.start as usize..];
    if rest.starts_with("<?xml") || rest.starts_with("<rdf:RDF") {
        return Detection::RdfXml;
    }
    if matches!(first.kind, T::LBrace | T::LBracket) {
        return Detection::Lang(Language::JsonLd);
    }
    // the prologue: SPARQL-style directives, and Turtle's `@prefix` family (lexed as
    // language tags here) with their final `.`
    let mut i = 0;
    let mut imports = false;
    loop {
        let turtle = at(i) == T::LangDir;
        let skip = match word(i).as_str() {
            "prefix" => 3,
            "base" | "version" => 2,
            // no other syntax has the directive
            "imports" => {
                imports = true;
                2
            }
            _ => break,
        };
        i += skip;
        if turtle && at(i) == T::Dot {
            i += 1;
        }
    }
    const SPARQL: [&str; 14] = [
        "select",
        "construct",
        "ask",
        "describe",
        "insert",
        "delete",
        "with",
        "load",
        "clear",
        "drop",
        "create",
        "add",
        "move",
        "copy",
    ];
    if at(i) == T::Word && SPARQL.contains(&word(i).as_str()) {
        return Detection::Lang(Language::Sparql);
    }
    // SHACLC: `shape` and `shapeClass` are bare words no other syntax starts with
    if at(i) == T::Word && matches!(word(i).as_str(), "shape" | "shapeclass") {
        return Detection::Lang(Language::Shaclc);
    }
    // a document of directives alone, with an `IMPORTS` among them
    if imports && at(i) == T::Eof {
        return Detection::Lang(Language::Shaclc);
    }
    if word(i) == "graph" || at(i) == T::LBrace || at(i + 1) == T::LBrace {
        return Detection::Lang(Language::TriG);
    }
    // N-Quads: four terms (IRIs, blank nodes, literals) before the `.`
    let mut terms = 0;
    let mut j = i;
    loop {
        match at(j) {
            T::IriRef | T::BlankNodeLabel => {}
            T::String1 | T::String2 | T::StringLong1 | T::StringLong2 => {
                if at(j + 1) == T::LangDir {
                    j += 1;
                } else if at(j + 1) == T::HatHat && at(j + 2) == T::IriRef {
                    j += 2;
                }
            }
            T::Dot if terms == 4 => return Detection::Lang(Language::NQuads),
            _ => break,
        }
        terms += 1;
        j += 1;
    }
    Detection::Lang(Language::Turtle)
}

// -------------------------------------------------------------------- options ------

/// How Turtle and TriG write directives and graph blocks (`directive-style`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DirectiveStyle {
    /// `PREFIX`/`BASE`/`VERSION` without a final `.`, and `GRAPH g {`
    #[default]
    Sparql,
    /// `@prefix`/`@base`/`@version` with the final ` .`, and `g {`
    Turtle,
}

/// String quotes (`quote-style`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum QuoteStyle {
    /// `'…'` becomes `"…"` when the content has no `"`
    #[default]
    Double,
    /// every string keeps its quotes and escapes
    Preserve,
}

/// Where a broken `&&`/`||` chain puts its operators (`operator-position`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum OperatorPosition {
    /// at the start of each continuation line
    #[default]
    Leading,
    /// at the end of the line before
    Trailing,
}

/// The layout of multi-line Turtle/TriG statements (`turtle-layout`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TurtleLayout {
    /// subject alone, a trailing `;` on every predicate line and a lone `.`
    #[default]
    Diff,
    /// the SPARQL compact form: `s p o ;`, further entries indented, ` .` after the last
    Conventional,
}

/// Output density for RDF formatting (`pretty` vs `minified`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum OutputStyle {
    /// Standard opinionated multi-line formatting (the default)
    #[default]
    Pretty,
    /// Compact single-line-per-statement output with no indentation or blank lines between
    /// statements, while keeping every comment, RDF equivalence and idempotence
    Minified,
}

impl OutputStyle {
    /// `pretty` or `minified`.
    pub fn name(self) -> &'static str {
        match self {
            OutputStyle::Pretty => "pretty",
            OutputStyle::Minified => "minified",
        }
    }

    /// Parse `pretty` or `minified` (ASCII case-insensitive).
    pub fn from_name(name: &str) -> Option<OutputStyle> {
        match name.trim().to_ascii_lowercase().as_str() {
            "pretty" => Some(OutputStyle::Pretty),
            "minified" => Some(OutputStyle::Minified),
            _ => None,
        }
    }
}

/// The style options (the twelve `.sparklesfmt.toml` keys, see [`options::KEYS`]) and the
/// per-call inputs (`canonicalize`, `cursor`, `deadline`). Set them through
/// [`options::set`], or check a built value with [`options::validate`]: [`format`] clamps
/// out-of-range widths rather than failing.
#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    /// 40..=400
    pub line_width: u16,
    /// 1..=8 spaces
    pub indent_width: u8,
    /// opt-in sorting (Turtle, TriG, JSON-LD terms, the line formats)
    pub sort: bool,
    /// drop prefix declarations nothing uses
    pub prune_prefixes: bool,
    /// N-Triples/N-Quads: canonical form (RDFC-1.0 labels, sorted, no comments)
    pub canonicalize: bool,
    pub directive_style: DirectiveStyle,
    /// groups of prefix labels (`""` is the empty label), in order
    pub prefix_groups: Vec<Vec<String>>,
    /// `rdf:type` → `a`, and `a` entries first
    pub type_shorthand: bool,
    /// full IRI → prefixed name
    pub compact_iris: bool,
    pub quote_style: QuoteStyle,
    pub operator_position: OperatorPosition,
    pub turtle_layout: TurtleLayout,
    /// align the cells of multi-variable `VALUES` rows
    pub align_values: bool,
    /// a cursor position in the input, in bytes, mapped to [`Formatted::cursor`]
    pub cursor: Option<usize>,
    /// give up with [`FormatError::Timeout`] after this instant
    pub deadline: Option<Instant>,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            line_width: 100,
            indent_width: 2,
            sort: false,
            prune_prefixes: false,
            canonicalize: false,
            directive_style: DirectiveStyle::Sparql,
            prefix_groups: Vec::new(),
            type_shorthand: true,
            compact_iris: true,
            quote_style: QuoteStyle::Double,
            operator_position: OperatorPosition::Leading,
            turtle_layout: TurtleLayout::Diff,
            align_values: false,
            cursor: None,
            deadline: None,
        }
    }
}

// --------------------------------------------------------------------- results ------

/// A formatted document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Formatted {
    pub text: String,
    /// whether `text` differs from the input
    pub changed: bool,
    /// [`Options::cursor`] mapped into `text` (bytes)
    pub cursor: Option<usize>,
    pub language: Language,
    pub warnings: Vec<Warning>,
}

/// Something the caller should know that did not stop formatting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Warning {
    /// `undeclared-prefix`, `comment-moved`, `option-not-implemented`,
    /// `comments-dropped` (`canonicalize` drops every comment; the message counts them)
    /// or `unstable-labels` (`canonicalize` labeled blank nodes inside triple terms, which
    /// RDFC-1.0 does not define)
    pub code: &'static str,
    pub message: String,
    /// 1-based line of the input; 0 when the warning has no position
    pub line: u32,
    /// 1-based column in Unicode scalar values; 0 when the warning has no position
    pub column: u32,
}

/// A safety check that refused the formatter's output.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Check {
    /// the output parses to a different SPARQL algebra (or does not parse)
    Algebra,
    /// the output parses to a different (non-isomorphic) graph or dataset
    Graph,
    /// a comment of the input is missing from the output
    Comments,
    /// formatting the output changes it again
    Idempotence,
}

impl Check {
    /// `algebra differs`, `graph differs`, `comment lost`, `not idempotent`
    pub fn message(self) -> &'static str {
        match self {
            Check::Algebra => "algebra differs",
            Check::Graph => "graph differs",
            Check::Comments => "comment lost",
            Check::Idempotence => "not idempotent",
        }
    }
}

impl std::fmt::Display for Check {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

/// Why a document was not formatted. Lines are 1-based; columns are 1-based and count
/// Unicode scalar values.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FormatError {
    /// the reference parser rejected the input (its message and position)
    #[error("syntax error at {line}:{column}: {message}")]
    Syntax {
        message: String,
        line: u32,
        column: u32,
        /// byte offset in the input
        offset: usize,
    },
    /// the reference parser accepted the input but the formatter's own parser cannot
    /// handle it: a formatter bug
    #[error("unsupported syntax at {line}:{column}: {message}")]
    Unsupported {
        message: String,
        line: u32,
        column: u32,
    },
    /// a safety check refused the output; the input must be left as it is
    #[error("formatter refused its own output ({check}); input left unchanged; please report")]
    Unsafe { check: Check },
    #[error("{message}")]
    UnsupportedLanguage { language: String, message: String },
    #[error("formatting did not finish before its deadline")]
    Timeout,
    #[error("the input is too large to format")]
    TooLarge,
}

impl FormatError {
    /// The machine-readable code (the HTTP error bodies' `code`): `syntax`,
    /// `unsupported-syntax`, `unsafe-format`, `unstable-format`, `unsupported-language`,
    /// `timeout` or `too-large`.
    pub fn code(&self) -> &'static str {
        match self {
            FormatError::Syntax { .. } => "syntax",
            FormatError::Unsupported { .. } => "unsupported-syntax",
            FormatError::Unsafe {
                check: Check::Idempotence,
            } => "unstable-format",
            FormatError::Unsafe { .. } => "unsafe-format",
            FormatError::UnsupportedLanguage { .. } => "unsupported-language",
            FormatError::Timeout => "timeout",
            FormatError::TooLarge => "too-large",
        }
    }

    /// A language this build does not format (RDF/XML gets its own message).
    pub fn unsupported_language(lang: Language) -> FormatError {
        FormatError::UnsupportedLanguage {
            language: lang.name().to_string(),
            message: format!(
                "{} formatting is not available yet",
                lang.name().to_ascii_lowercase()
            ),
        }
    }
}

/// Statistics of [`format_lines`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LineStats {
    /// statements read
    pub statements: u64,
    /// whether the output differs from the input
    pub changed: bool,
    pub warnings: Vec<Warning>,
}

/// What [`format_lines`] needs beyond the [`Options`]: where and how much to sort.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinesConfig {
    /// where sorted runs spill when the statements outgrow `sort_memory`
    pub spill_dir: PathBuf,
    /// bytes of statements sorted in memory before a run spills (`--sort-memory`)
    pub sort_memory: u64,
    /// the most quads `canonicalize` holds (`--max-canonicalize-quads`); beyond it the
    /// input is refused with [`FormatError::TooLarge`]
    pub max_canonicalize_quads: u64,
    /// threads formatting chunks of statements (0: one per core)
    pub threads: usize,
}

impl Default for LinesConfig {
    fn default() -> LinesConfig {
        LinesConfig {
            spill_dir: std::env::temp_dir(),
            sort_memory: 1 << 30,
            max_canonicalize_quads: 20_000_000,
            threads: 0,
        }
    }
}

// ------------------------------------------------------------------ formatting ------

/// Turtle and TriG inputs at or above this size transparently use the chunked parallel
/// streaming pipeline when streaming is supported and no cursor mapping is requested.
const TURTLE_STREAM_THRESHOLD: usize = 256 << 10;

/// Format `text` as `lang`, in memory, using [`OutputStyle::Pretty`]. A leading UTF-8
/// BOM is dropped; `# sparkles-fmt: ignore-file` in the file header returns the input
/// unchanged.
pub fn format(text: &str, lang: Language, opts: &Options) -> Result<Formatted, FormatError> {
    format_with_style(text, lang, opts, OutputStyle::Pretty)
}

/// Like [`format`], selecting [`OutputStyle::Pretty`] or [`OutputStyle::Minified`].
/// Large Turtle and TriG inputs transparently use the parallel chunked streaming
/// pipeline when streaming is supported and no cursor mapping is requested.
pub fn format_with_style(
    text: &str,
    lang: Language,
    opts: &Options,
    style: OutputStyle,
) -> Result<Formatted, FormatError> {
    if !lang.is_implemented() {
        return Err(FormatError::unsupported_language(lang));
    }
    // token offsets are u32
    if text.len() > u32::MAX as usize {
        return Err(FormatError::TooLarge);
    }
    let opts = clamped(opts);
    match lang {
        Language::Sparql => check::run(&sparql::Sparql, text, &opts),
        Language::Turtle | Language::TriG
            if text.len() >= TURTLE_STREAM_THRESHOLD
                && opts.cursor.is_none()
                && turtle::stream::can_stream(&opts) =>
        {
            format_turtle_chunked(text, lang, &opts, style)
        }
        Language::Turtle => check::run(&turtle::StyledTurtle::new(false, style), text, &opts),
        Language::TriG => check::run(&turtle::StyledTurtle::new(true, style), text, &opts),
        Language::NTriples | Language::NQuads => lines::format_str(text, lang, &opts),
        Language::JsonLd => check::run(&jsonld::JsonLd, text, &opts),
        Language::Shaclc => check::run(&shaclc::Shaclc, text, &opts),
    }
}

/// Format a large Turtle or TriG string through the parallel chunked streaming pipeline,
/// keeping peak memory bounded while matching whole-document formatting byte for byte.
fn format_turtle_chunked(
    text: &str,
    lang: Language,
    opts: &Options,
    style: OutputStyle,
) -> Result<Formatted, FormatError> {
    let mut out = Vec::with_capacity(text.len() + text.len() / 16 + 1);
    let stream_opts = turtle::stream::TurtleStreamOptions::new(turtle::stream::StreamConfig {
        max_statement_bytes: u64::MAX,
        ..turtle::stream::StreamConfig::default()
    })
    .with_style(style);
    let stats = turtle::stream::format_stream_with_options(
        || Ok(text.as_bytes()),
        &mut out,
        lang,
        opts,
        &stream_opts,
    )?;
    let out = String::from_utf8(out).expect("the output is built from UTF-8");
    let changed = out != text;
    Ok(Formatted {
        text: out,
        changed,
        cursor: None,
        language: lang,
        warnings: stats.warnings,
    })
}

/// Format Turtle or TriG from `open()` to `w` in bounded memory: the output is
/// [`format`]'s, byte for byte. `open` is called once, or twice with `prune-prefixes`.
/// Sorted Turtle/TriG (`Options::sort`) cannot stream and is refused.
pub fn format_turtle_stream<R: std::io::BufRead>(
    open: impl FnMut() -> std::io::Result<R>,
    w: impl std::io::Write,
    lang: Language,
    opts: &Options,
    cfg: &turtle::stream::StreamConfig,
) -> Result<LineStats, FormatError> {
    turtle::stream::format_stream(open, w, lang, opts, cfg)
}

/// Like [`format_turtle_stream`], accepting [`turtle::stream::TurtleStreamOptions`] to
/// configure [`OutputStyle`] and parallelism without modifying [`Options`] or
/// [`turtle::stream::StreamConfig`].
pub fn format_turtle_stream_with_options<R: std::io::BufRead>(
    open: impl FnMut() -> std::io::Result<R>,
    w: impl std::io::Write,
    lang: Language,
    opts: &Options,
    stream_opts: &turtle::stream::TurtleStreamOptions,
) -> Result<LineStats, FormatError> {
    turtle::stream::format_stream_with_options(open, w, lang, opts, stream_opts)
}

/// Format N-Triples or N-Quads from `r` to `w` in one streaming pass, in bounded memory:
/// the output is the same as [`format`]'s. Sorting (`sort`, `canonicalize`) spills
/// sorted runs under [`LinesConfig::spill_dir`] once they outgrow
/// [`LinesConfig::sort_memory`]. Any other language is refused.
pub fn format_lines(
    r: impl std::io::BufRead,
    w: impl std::io::Write,
    lang: Language,
    opts: &Options,
    cfg: &LinesConfig,
) -> Result<LineStats, FormatError> {
    if !lang.is_line_format() || !lang.is_implemented() {
        return Err(FormatError::unsupported_language(lang));
    }
    lines::format_stream(r, w, lang, &clamped(opts), cfg)
}

/// `opts` with the widths in range, for library callers that skipped validation.
fn clamped(opts: &Options) -> Options {
    let mut o = opts.clone();
    o.line_width = o.line_width.clamp(
        *options::LINE_WIDTH.start() as u16,
        *options::LINE_WIDTH.end() as u16,
    );
    o.indent_width = o.indent_width.clamp(
        *options::INDENT_WIDTH.start() as u8,
        *options::INDENT_WIDTH.end() as u8,
    );
    o
}

/// The `option-not-implemented` warnings of keys that are set, act on `lang`, and do
/// nothing yet. Keys that do not act on a language at all (`sort` for SPARQL) are inert
/// and say nothing.
pub(crate) fn option_warnings(opts: &Options, lang: Language) -> Vec<Warning> {
    use Language::*;
    let turtle = matches!(lang, Turtle | TriG);
    let mut w = Vec::new();
    for (on, key) in [
        (
            opts.prune_prefixes
                && matches!(lang, Sparql | Turtle | TriG)
                && !normalize::prune::IMPLEMENTED,
            "prune-prefixes",
        ),
        (
            opts.align_values && lang == Sparql && !sparql::print::values::ALIGN_IMPLEMENTED,
            "align-values",
        ),
        (
            opts.turtle_layout == TurtleLayout::Conventional
                && turtle
                && !turtle::print::CONVENTIONAL_IMPLEMENTED,
            "turtle-layout",
        ),
        (opts.sort && turtle && !turtle::sort::IMPLEMENTED, "sort"),
        (
            opts.sort && lang == JsonLd && !jsonld::SORT_IMPLEMENTED,
            "sort",
        ),
        (
            opts.sort && lang.is_line_format() && !lines::SORT_IMPLEMENTED,
            "sort",
        ),
        (
            opts.canonicalize && lang.is_line_format() && !lines::CANONICALIZE_IMPLEMENTED,
            "canonicalize",
        ),
    ] {
        if on {
            w.push(Warning {
                code: "option-not-implemented",
                message: format!("{key} is not implemented yet and has no effect"),
                line: 0,
                column: 0,
            });
        }
    }
    w
}

/// The 1-based line and column (in Unicode scalar values) of byte `offset` in `src`. A
/// leading BOM is not a column.
pub fn line_col(src: &str, offset: usize) -> (u32, u32) {
    let bom = bom_len(src);
    let src = &src[bom..];
    let mut offset = offset.saturating_sub(bom).min(src.len());
    while !src.is_char_boundary(offset) {
        offset -= 1;
    }
    let before = &src[..offset];
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    let line = before.bytes().filter(|&b| b == b'\n').count() + 1;
    let column = before[line_start..].chars().count() + 1;
    (line as u32, column as u32)
}

/// The byte offset of a 1-based line and column (Unicode scalar values, a leading BOM
/// not counted) in `src`, clamped to the end of the line and of the text.
pub fn offset_of(src: &str, line: u32, column: u32) -> usize {
    let bom = bom_len(src);
    let src = &src[bom..];
    let mut start = 0;
    for _ in 1..line.max(1) {
        match src[start..].find('\n') {
            Some(i) => start += i + 1,
            None => return bom + src.len(),
        }
    }
    let line_text = &src[start..];
    let line_end = line_text.find('\n').unwrap_or(line_text.len());
    let col = line_text[..line_end]
        .char_indices()
        .nth(column.max(1) as usize - 1)
        .map_or(line_end, |(i, _)| i);
    bom + start + col
}

fn bom_len(src: &str) -> usize {
    if src.starts_with('\u{feff}') { 3 } else { 0 }
}

/// The byte offset of a UTF-16 offset (an editor's cursor; inside a surrogate pair: the
/// next character); `None` past the end.
pub fn utf16_to_byte(text: &str, units: u64) -> Option<usize> {
    let mut at = 0u64;
    for (i, c) in text.char_indices() {
        if at >= units {
            return Some(i);
        }
        at += c.len_utf16() as u64;
    }
    (at >= units).then_some(text.len())
}

/// The UTF-16 offset of a byte offset (inside a character: its start).
pub fn byte_to_utf16(text: &str, byte: usize) -> usize {
    let mut b = byte.min(text.len());
    while !text.is_char_boundary(b) {
        b -= 1;
    }
    text[..b].encode_utf16().count()
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;

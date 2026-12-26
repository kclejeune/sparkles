//! CSV and TSV to RDF (spec C05): a default mapping, CSVW metadata mappings and
//! Tarql-style CONSTRUCT templates.
//!
//! [`convert`] reads a table as a stream and hands each triple to a sink. [`write`]
//! serializes the triples, and [`to_ntriples_file`] writes them into a temporary
//! N-Triples file that the loader reads as an ordinary [`Source`](sparkles_core::io::Source).

pub mod csvw;
pub mod datatype;
pub mod template;
#[cfg(test)]
mod tests;
pub mod uritemplate;

pub use csvw::Metadata;
pub use template::Template;

use csvw::{ColumnDesc, Props, TableDesc};
use datatype::Datatype;
use oxrdf::vocab::rdf;
use oxrdf::{BlankNode, Literal, NamedNode, NamedOrBlankNode, Term, Triple, Variable};
use oxrdfio::{RdfFormat, RdfSerializer};
use spargebra::term::GroundTerm;
use sparkles_core::error::{Error, Result};
use sparkles_core::sparql::QueryOptions;
use std::borrow::Cow;
use std::cell::Cell as StdCell;
use std::io::{Read, Write};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use uritemplate::{UriTemplate, Value};

/// How a table becomes triples.
#[derive(Clone)]
pub enum Mapping {
    /// One subject per row (from `key`, or the row's position), one predicate per
    /// column under the namespace [`Options::base`] (spec C05 §4).
    Default { key: Option<String> },
    /// A CSVW metadata document (§3).
    Csvw(Arc<Metadata>),
    /// A CONSTRUCT template (§5), with a metadata document for the dialect, names and
    /// datatypes of the columns.
    Template {
        template: Arc<Template>,
        metadata: Option<Arc<Metadata>>,
    },
}

/// Limits of one conversion (§2.3).
#[derive(Clone, Debug)]
pub struct Limits {
    /// Bytes in one record. A longer one (an unclosed quote, usually) fails.
    pub max_record_bytes: u64,
    pub max_columns: usize,
    /// Bytes written by [`write`] and [`to_ntriples_file`].
    pub max_output_bytes: Option<u64>,
    /// Rows per evaluation of a template.
    pub batch_rows: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            max_record_bytes: 16 << 20,
            max_columns: 4096,
            max_output_bytes: None,
            batch_rows: 10_000,
        }
    }
}

/// A timeout or cancellation check, called periodically across conversion, template
/// batches, and post-EOF key validation.
pub use crate::io::Check;

#[derive(Clone)]
pub struct Options {
    pub mapping: Mapping,
    /// The default mapping's namespace, and the table URL of a mapping whose table has
    /// no `url`.
    pub base: Option<String>,
    /// The `file:` URL of the input, the last fallback for both.
    pub file_url: Option<String>,
    /// The input's name in messages, and the file name a table group's tables are
    /// matched by.
    pub name: String,
    /// Tab-separated (tabs, no quoting) unless the dialect says otherwise.
    pub tsv: bool,
    /// The table of the mapping to use (otherwise matched by file name).
    pub table: Option<usize>,
    /// Tells apart the blank nodes of tables written into one document: they are
    /// labelled `t{part}…`.
    pub part: usize,
    pub limits: Limits,
    /// Budgets and timeout of template evaluation.
    pub query: QueryOptions,
    pub check: Option<Check>,
    /// Columns (by name or header) whose cell values are counted into
    /// [`Stats::tallies`], with at most [`TALLY_DISTINCT`] distinct values for each.
    pub tally: Vec<String>,
    /// CSVW's standard mode: the table group, table and row descriptions around the
    /// minimal-mode triples (spec F19 §6.1).
    pub standard: bool,
    /// Check primary and foreign keys (spec F19 §6.2, §6.3), with the values of
    /// referenced columns shared through this registry by the tables of one load.
    pub keys: Option<Arc<KeyRegistry>>,
    /// The target dataset a template reads (spec F19 §7.2).
    pub lookup: Option<template::Lookup>,
    /// CSVW's processing rules for a value that does not fit its column: a cell that
    /// fails its datatype, format or constraints is kept as a string with a warning, a
    /// required cell without a value is left out with a warning, and metadata with an
    /// invalid property is read with that property's default. Without it such a value
    /// or property fails the conversion, as spec C05 asks.
    pub lenient: bool,
}

/// The key sets of a load, by table and key columns.
type KeySets = std::collections::HashMap<(usize, Vec<String>), Arc<KeySet>>;

/// The values of the columns that foreign keys reference, collected while their tables
/// convert and read while the referencing tables convert. The tables of a group must
/// convert in the order of [`key_order`].
#[derive(Default)]
pub struct KeyRegistry {
    sets: parking_lot::Mutex<KeySets>,
    used: std::sync::atomic::AtomicU64,
    /// the bytes the key sets of a load may hold (`None`: unbounded, as on the command
    /// line)
    pub budget: Option<u64>,
}

// Every set has a fixed arity. Store single-column keys verbatim and
// length-prefix each component of a composite key, including empty cells.
// Keep the source row in the same table when a primary key is referenced.
type KeySet = std::collections::HashMap<Box<[u8]>, u64>;

fn packed_key(parts: &[&str]) -> Box<[u8]> {
    if let [only] = parts {
        return only.as_bytes().into();
    }
    let mut bytes = Vec::with_capacity(parts.iter().map(|s| 8 + s.len()).sum());
    for part in parts {
        bytes.extend_from_slice(&(part.len() as u64).to_le_bytes());
        bytes.extend_from_slice(part.as_bytes());
    }
    bytes.into_boxed_slice()
}

#[test]
fn packed_keys_preserve_component_boundaries() {
    assert_ne!(packed_key(&["a", "bc"]), packed_key(&["ab", "c"]));
    assert_eq!(&*packed_key(&["a"]), b"a");
    assert_eq!(display_key(&packed_key(&["", "é"]), 2), r#""", "é""#);
}

fn display_key(mut key: &[u8], arity: usize) -> String {
    let mut values = Vec::with_capacity(arity);
    for _ in 0..arity {
        let n = if arity == 1 {
            key.len()
        } else {
            let (len, rest) = key.split_at(8);
            key = rest;
            u64::from_le_bytes(len.try_into().unwrap()) as usize
        };
        let (part, rest) = key.split_at(n);
        values.push(format!(
            "{:?}",
            std::str::from_utf8(part).expect("packed cell")
        ));
        key = rest;
    }
    values.join(", ")
}

impl KeyRegistry {
    pub fn new(budget: Option<u64>) -> KeyRegistry {
        KeyRegistry {
            budget,
            ..Default::default()
        }
    }

    /// Charge `n` bytes of key values; fails past the budget.
    fn charge(&self, n: u64, what: &str) -> std::result::Result<(), String> {
        let used = self.used.fetch_add(n, std::sync::atomic::Ordering::Relaxed) + n;
        match self.budget {
            Some(b) if used > b => Err(format!(
                "{what} needs more than the memory budget of {} for the key values",
                sparkles_core::error::human_bytes(b)
            )),
            _ => Ok(()),
        }
    }
}

/// The table of `m` that a foreign key references: by its `resource` URL, or by the
/// `@id` of its schema.
fn referenced_table(m: &Metadata, fk: &csvw::ForeignKey) -> Option<usize> {
    let file = |s: &str| {
        let s = s.split(['?', '#']).next().unwrap_or(s);
        uritemplate::decode(s.rsplit('/').next().unwrap_or(s))
    };
    if let Some(r) = &fk.resource {
        return m.tables.iter().position(|t| {
            t.url_text.as_deref() == Some(r.as_str())
                || t.url.as_deref() == Some(r.as_str())
                || t.url_text.as_deref().is_some_and(|u| file(u) == file(r))
        });
    }
    let s = fk.schema_reference.as_deref()?;
    m.tables.iter().position(|t| {
        t.schema_id
            .as_deref()
            .is_some_and(|id| id == s || file(id) == file(s))
    })
}

/// The order in which the tables `tables` (indexes into the metadata's tables) convert
/// so that each referenced table comes before the tables whose foreign keys reference
/// it. A cycle fails, and so does a foreign key whose table is not among `tables`.
pub fn key_order(m: &Metadata, tables: &[usize]) -> Result<Vec<usize>> {
    let mut deps: Vec<(usize, Vec<usize>)> = Vec::new();
    for &t in tables {
        let desc = m
            .tables
            .get(t)
            .ok_or_else(|| Error::invalid(format!("the mapping has no table {}", t + 1)))?;
        let mut d = Vec::new();
        for fk in &desc.foreign_keys {
            let r = referenced_table(m, fk).ok_or_else(|| {
                Error::invalid(format!(
                    "table {}: a foreign key references {}, which is not a table of the group",
                    table_name(desc, t),
                    fk.resource
                        .as_deref()
                        .or(fk.schema_reference.as_deref())
                        .unwrap_or("?")
                ))
            })?;
            if !tables.contains(&r) {
                return Err(Error::invalid(format!(
                    "table {}: a foreign key references table {}, whose file is not part of this load",
                    table_name(desc, t),
                    table_name(&m.tables[r], r)
                )));
            }
            if r != t && !d.contains(&r) {
                d.push(r);
            }
        }
        deps.push((t, d));
    }
    let mut out = Vec::new();
    while out.len() < deps.len() {
        let next = deps
            .iter()
            .find(|(t, d)| !out.contains(t) && d.iter().all(|x| out.contains(x)))
            .map(|(t, _)| *t);
        match next {
            Some(t) => out.push(t),
            None => {
                let left: Vec<String> = deps
                    .iter()
                    .filter(|(t, _)| !out.contains(t))
                    .map(|(t, _)| table_name(&m.tables[*t], *t))
                    .collect();
                return Err(Error::invalid(format!(
                    "the foreign keys of tables {} form a cycle, so no table can be checked first",
                    left.join(", ")
                )));
            }
        }
    }
    Ok(out)
}

fn table_name(t: &TableDesc, i: usize) -> String {
    t.url_text.clone().unwrap_or_else(|| format!("{}", i + 1))
}

/// The index of the table of `m` that a conversion with `opts` reads.
pub fn table_index(m: &Metadata, opts: &Options) -> Result<usize> {
    pick_table(m, opts).map(|(i, _)| i)
}

/// The warnings one column keeps for values that failed its datatype in lenient mode.
const WARNINGS_PER_COLUMN: usize = 10;

/// The most distinct values a tallied column keeps.
pub const TALLY_DISTINCT: usize = 100_000;

impl Options {
    pub fn new(mapping: Mapping, name: impl Into<String>) -> Options {
        Options {
            mapping,
            base: None,
            file_url: None,
            name: name.into(),
            tsv: false,
            table: None,
            part: 0,
            limits: Limits::default(),
            query: QueryOptions::default(),
            check: None,
            tally: Vec::new(),
            standard: false,
            keys: None,
            lookup: None,
            lenient: false,
        }
    }

    /// Options for a file: its name, `file:` URL and whether it is TSV.
    pub fn for_file(mapping: Mapping, path: &Path) -> Options {
        let mut o = Options::new(mapping, path.display().to_string());
        o.file_url = Some(file_url(path));
        o.tsv = tabular_kind(path) == Some(TabularKind::Tsv);
        o
    }

    /// Attach request cancellation and an absolute deadline to both tabular reading/finishing
    /// and embedded SPARQL template queries, preserving `deadline` without setting a
    /// per-query relative `timeout`.
    pub fn with_controls(
        &mut self,
        cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
        cancellation: Option<sparkles_core::task::Cancellation>,
        deadline: Option<std::time::Instant>,
        check: impl Fn() -> Result<()> + Send + Sync + 'static,
    ) -> &mut Self {
        self.check = Some(Arc::new(check));
        self.query.cancel = cancel;
        self.query.cancellation = cancellation;
        self.query.deadline = deadline;
        self.query.timeout = None;
        self
    }
}

/// What a conversion did.
#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub rows: u64,
    pub triples: u64,
    pub warnings: Vec<String>,
    /// The values of the columns of [`Options::tally`], in that order: each as the
    /// converter sees it after the cell steps of C05 §3.3, with its count.
    pub tallies: Vec<Tally>,
    /// The commit a template with a lookup read.
    pub lookup_commit: Option<u64>,
}

/// The distinct cell values of one column.
#[derive(Clone, Debug, Default)]
pub struct Tally {
    pub column: String,
    pub values: std::collections::HashMap<String, u64>,
    /// values past the limit that were not kept
    pub dropped: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabularKind {
    Csv,
    Tsv,
}

/// Whether a file name names a table: `.csv`, `.tsv` or `.tab`, before any compression
/// extension.
pub fn tabular_kind(path: &Path) -> Option<TabularKind> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    let name = sparkles_core::codec::Codec::strip_extension(&name);
    if name.ends_with(".csv") {
        Some(TabularKind::Csv)
    } else if name.ends_with(".tsv") || name.ends_with(".tab") {
        Some(TabularKind::Tsv)
    } else {
        None
    }
}

/// Whether a media type is a table's: `text/csv` or `text/tab-separated-values`.
pub fn tabular_media_type(mt: &str) -> Option<TabularKind> {
    let base = mt.split(';').next()?.trim().to_ascii_lowercase();
    match base.as_str() {
        "text/csv" | "application/csv" => Some(TabularKind::Csv),
        "text/tab-separated-values" => Some(TabularKind::Tsv),
        _ => None,
    }
}

/// The `file:` URL of a path, made absolute, with the characters an IRI cannot hold
/// percent-encoded.
pub fn file_url(path: &Path) -> String {
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| {
        std::env::current_dir()
            .map(|d| d.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    });
    let mut s = String::from("file://");
    for c in abs.to_string_lossy().chars() {
        if c.is_control()
            || matches!(
                c,
                ' ' | '"' | '<' | '>' | '\\' | '^' | '`' | '{' | '|' | '}' | '#' | '?' | '%'
            )
        {
            let mut b = [0u8; 4];
            for x in c.encode_utf8(&mut b).bytes() {
                s.push_str(&format!("%{x:02X}"));
            }
        } else {
            s.push(c);
        }
    }
    s
}

/// Open a (possibly compressed) table file, decompressing past `max_decompressed`
/// bytes as an error.
pub fn open(path: &Path, max_decompressed: Option<u64>) -> Result<Box<dyn Read + Send>> {
    let mut f = std::fs::File::open(path).map_err(|e| {
        Error::Io(std::io::Error::new(
            e.kind(),
            format!("{}: {e}", path.display()),
        ))
    })?;
    let (codec, head) =
        sparkles_core::io::sniff_codec(&mut f, Some(path), &path.display().to_string())?;
    let r = std::io::Cursor::new(head).chain(f);
    // an uncompressed file is as large as it is: the limit is on decompression
    let limit = max_decompressed.filter(|_| codec != sparkles_core::codec::Codec::None);
    codec.reader_send(r, limit)
}

/// Read a mapping file: CSVW metadata located at `path`.
pub fn read_metadata(path: &Path) -> Result<Metadata> {
    let text = std::fs::read_to_string(path).map_err(|e| {
        Error::Io(std::io::Error::new(
            e.kind(),
            format!("{}: {e}", path.display()),
        ))
    })?;
    csvw::parse(&text, Some(&file_url(path)))
        .map_err(|e| Error::invalid(format!("{}: {e}", path.display())))
}

/// Read a template file.
pub fn read_template(path: &Path) -> Result<Template> {
    let text = std::fs::read_to_string(path).map_err(|e| {
        Error::Io(std::io::Error::new(
            e.kind(),
            format!("{}: {e}", path.display()),
        ))
    })?;
    Template::parse(&text, Some(&file_url(path))).map_err(|e| match e {
        Error::Invalid(m) => Error::invalid(format!("{}: {m}", path.display())),
        Error::SparqlSyntax(s) => Error::invalid(format!("{}: {s}", path.display())),
        e => e,
    })
}

// ----------------------------------------------------------------------- reading ----

/// The dialect in effect.
#[derive(Clone, Debug)]
struct Dialect {
    delimiter: u8,
    quote: Option<u8>,
    double_quote: bool,
    header_rows: usize,
    skip_rows: usize,
    skip_columns: usize,
    skip_blank_rows: bool,
    comment: Option<u8>,
    trim: (bool, bool),
}

impl Dialect {
    fn new(tsv: bool, d: &csvw::DialectDesc) -> Dialect {
        let header_rows = match (d.header, d.header_rows) {
            (Some(false), _) => 0,
            (_, Some(n)) => n,
            _ => 1,
        };
        let mut trim = d.trim.unwrap_or((true, true));
        if d.skip_initial_space == Some(true) {
            trim.0 = true;
        }
        Dialect {
            delimiter: d.delimiter.unwrap_or(if tsv { b'\t' } else { b',' }),
            quote: d.quote.unwrap_or(if tsv { None } else { Some(b'"') }),
            double_quote: d.double_quote.unwrap_or(true),
            header_rows,
            skip_rows: d.skip_rows.unwrap_or(0),
            skip_columns: d.skip_columns.unwrap_or(0),
            skip_blank_rows: d.skip_blank_rows.unwrap_or(false),
            comment: d.comment.unwrap_or(None),
            trim,
        }
    }

    fn trim<'a>(&self, s: &'a str) -> &'a str {
        let s = if self.trim.0 { s.trim_start() } else { s };
        if self.trim.1 { s.trim_end() } else { s }
    }
}

/// Counts the bytes the CSV reader takes, and fails a read once the current record has
/// grown past its limit, so that an unclosed quote cannot read a whole file into one
/// field.
struct Guard<R> {
    inner: R,
    read: Rc<StdCell<u64>>,
    stop_at: Rc<StdCell<u64>>,
    tripped: Rc<StdCell<bool>>,
}

impl<R: Read> Read for Guard<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.read.get() > self.stop_at.get() {
            self.tripped.set(true);
            return Err(std::io::Error::other("record too long"));
        }
        let n = self.inner.read(buf)?;
        self.read.set(self.read.get() + n as u64);
        Ok(n)
    }
}

/// Slack for the CSV reader's own buffer when checking a record's length.
const READ_SLACK: u64 = 256 << 10;

struct Records<R: Read> {
    rdr: csv::Reader<Guard<R>>,
    stop_at: Rc<StdCell<u64>>,
    tripped: Rc<StdCell<bool>>,
    max_record: u64,
    name: String,
    /// records read, including the header and skipped rows
    count: u64,
    first: bool,
}

impl<R: Read> Records<R> {
    fn new(input: R, d: &Dialect, opts: &Options) -> Records<R> {
        let read = Rc::new(StdCell::new(0));
        let stop_at = Rc::new(StdCell::new(opts.limits.max_record_bytes + READ_SLACK));
        let tripped = Rc::new(StdCell::new(false));
        let guard = Guard {
            inner: input,
            read,
            stop_at: stop_at.clone(),
            tripped: tripped.clone(),
        };
        let mut b = csv::ReaderBuilder::new();
        b.has_headers(false)
            .flexible(true)
            .delimiter(d.delimiter)
            .quoting(d.quote.is_some())
            .quote(d.quote.unwrap_or(b'"'))
            .double_quote(d.double_quote)
            .escape(if d.double_quote { None } else { Some(b'\\') })
            .comment(d.comment);
        Records {
            rdr: b.from_reader(guard),
            stop_at,
            tripped,
            max_record: opts.limits.max_record_bytes,
            name: opts.name.clone(),
            count: 0,
            first: true,
        }
    }

    /// The next record, or `None` at the end. Returns its source row and line.
    fn next(&mut self, rec: &mut csv::StringRecord) -> Result<Option<(u64, u64)>> {
        let start = self.rdr.position().byte();
        match self.rdr.read_record(rec) {
            Ok(false) => Ok(None),
            Ok(true) => {
                self.count += 1;
                let end = self.rdr.position().byte();
                if end - start > self.max_record {
                    return Err(self.too_long());
                }
                self.stop_at.set(end + self.max_record + READ_SLACK);
                if self.first {
                    self.first = false;
                    if rec.get(0).is_some_and(|f| f.starts_with('\u{feff}')) {
                        let fields: Vec<String> = rec
                            .iter()
                            .enumerate()
                            .map(|(i, f)| {
                                if i == 0 {
                                    f.trim_start_matches('\u{feff}').to_string()
                                } else {
                                    f.to_string()
                                }
                            })
                            .collect();
                        *rec = csv::StringRecord::from(fields);
                    }
                }
                let line = rec.position().map_or(self.count, |p| p.line());
                Ok(Some((self.count, line)))
            }
            Err(e) => {
                if self.tripped.get() {
                    return Err(self.too_long());
                }
                let row = self.count + 1;
                let msg = e.to_string();
                Err(match e.into_kind() {
                    csv::ErrorKind::Utf8 { pos, err } => Error::invalid(format!(
                        "{}: row {row}{}, field {}: the table is not UTF-8",
                        self.name,
                        line_note(row, pos.as_ref().map(|p| p.line())),
                        err.field() + 1
                    )),
                    // a budget of the decompressing reader stays a budget error
                    csv::ErrorKind::Io(io) => match sparkles_core::codec::io_error(io) {
                        Error::Io(io) => Error::invalid(format!(
                            "{}: row {row}: cannot read the table: {io}",
                            self.name
                        )),
                        e => e,
                    },
                    _ => Error::invalid(format!("{}: row {row}: {msg}", self.name)),
                })
            }
        }
    }

    fn too_long(&self) -> Error {
        Error::invalid(format!(
            "{}: row {}: a record is longer than {}; an unclosed quote is the usual cause",
            self.name,
            self.count + 1,
            sparkles_core::error::human_bytes(self.max_record)
        ))
    }
}

fn line_note(row: u64, line: Option<u64>) -> String {
    match line {
        Some(l) if l != row => format!(" (line {l})"),
        _ => String::new(),
    }
}

// ----------------------------------------------------------------------- columns ----

/// A variable of a URI template, resolved against the table.
#[derive(Clone, Copy, Debug)]
enum Slot {
    Col(usize),
    Row,
    SourceRow,
    Column,
    SourceColumn,
    Name,
    Undef,
}

#[derive(Clone, Debug)]
struct Tpl {
    t: UriTemplate,
    slots: Vec<Slot>,
}

/// A column with its properties resolved.
#[derive(Clone, Debug)]
struct Column {
    name: String,
    /// the name, percent-decoded (`_name`)
    decoded: String,
    var: String,
    is_virtual: bool,
    suppress: bool,
    about: Option<Tpl>,
    property: Option<Tpl>,
    value: Option<Tpl>,
    datatype: Datatype,
    default: String,
    lang: Option<String>,
    null: Vec<String>,
    ordered: bool,
    required: bool,
    separator: Option<String>,
    lookup: Option<std::collections::HashMap<String, NamedNode>>,
}

/// A parsed cell.
#[derive(Clone, Debug)]
enum Cell {
    Null,
    One(String),
    /// a value that failed its column's datatype, kept as a string (lenient mode)
    Bad(String),
    /// the items, the value before it was split, and the indexes of the items that
    /// failed the datatype and are kept as strings (lenient mode)
    List(Vec<String>, String, Vec<usize>),
}

/// A table ready to read rows: its columns and URL.
struct Table {
    lenient: bool,
    columns: Vec<Column>,
    url: Option<oxiri::Iri<String>>,
    index: usize,
    skip_columns: usize,
}

fn compile(t: &UriTemplate, columns: &[ColumnDesc2]) -> Tpl {
    let slots = t
        .vars()
        .iter()
        .map(|v| match v.as_str() {
            "_row" => Slot::Row,
            "_sourceRow" => Slot::SourceRow,
            "_column" => Slot::Column,
            "_sourceColumn" => Slot::SourceColumn,
            "_name" => Slot::Name,
            v => columns
                .iter()
                .position(|c| !c.is_virtual && c.name == v)
                .map_or(Slot::Undef, Slot::Col),
        })
        .collect();
    Tpl {
        t: t.clone(),
        slots,
    }
}

/// The name and kind of a column, before its templates are compiled.
struct ColumnDesc2 {
    name: String,
    is_virtual: bool,
}

/// Whether two language tags match: `und` matches any, and otherwise the subtags are
/// equal up to the length of the shorter tag.
fn languages_match(a: &str, b: &str) -> bool {
    if a.eq_ignore_ascii_case("und") || b.eq_ignore_ascii_case("und") {
        return true;
    }
    a.split('-')
        .zip(b.split('-'))
        .all(|(x, y)| x.eq_ignore_ascii_case(y))
}

/// Build the columns of `desc` for a table whose header gave `titles` (one list per
/// cell) and whose rows have `width` cells.
fn columns(
    desc: &TableDesc,
    titles: &[Vec<String>],
    width: usize,
    header: bool,
    template_vars: bool,
    lenient: bool,
    warnings: &mut Vec<String>,
) -> Result<Vec<Column>, String> {
    let from_header = desc.columns.is_empty();
    // CSVW's processing rules do not take titles from the header for a declared schema
    let titled = !(lenient && desc.schema_declared);
    let descs: Vec<ColumnDesc> = if from_header {
        (0..width)
            .map(|i| {
                let titles = titles
                    .get(i)
                    .filter(|_| titled)
                    .cloned()
                    .unwrap_or_default();
                ColumnDesc {
                    name: None,
                    und_titles: titles.clone(),
                    titles,
                    ..Default::default()
                }
            })
            .collect()
    } else {
        let real = desc.columns.iter().filter(|c| !c.is_virtual).count();
        if header && width != real && !(lenient && width > real) {
            return Err(format!(
                "the header has {width} columns and the metadata describes {real}"
            ));
        }
        for (i, c) in desc.columns.iter().filter(|c| !c.is_virtual).enumerate() {
            // the header's language is the column's, or the table's, or undetermined
            let header_lang = c
                .props
                .lang
                .clone()
                .or_else(|| desc.props.lang.clone())
                .flatten()
                .unwrap_or_else(|| "und".to_string());
            if let Some(h) = titles.get(i).and_then(|t| t.first())
                && !c.title_langs.is_empty()
                && !c
                    .title_langs
                    .iter()
                    .any(|(l, t)| t == h && languages_match(l, &header_lang))
            {
                warnings.push(format!(
                    "column {}: the header {h:?} matches none of the titles of column {:?}",
                    i + 1,
                    c.name.as_deref().unwrap_or(&c.titles[0])
                ));
            }
        }
        let mut descs = desc.columns.clone();
        if header && width > real {
            // CSVW describes the columns the metadata lacks by their position
            warnings.push(format!(
                "the header has {width} columns and the metadata describes {real}"
            ));
            let at = descs
                .iter()
                .position(|c| c.is_virtual)
                .unwrap_or(descs.len());
            descs.splice(at..at, (real..width).map(|_| ColumnDesc::default()));
        }
        descs
    };
    let mut names: Vec<ColumnDesc2> = Vec::new();
    for (i, c) in descs.iter().enumerate() {
        let named = if lenient { &c.und_titles } else { &c.titles };
        let mut name = match (&c.name, named.first()) {
            (Some(n), _) => n.clone(),
            (None, Some(t)) if !t.is_empty() && lenient => uritemplate::encode_variable_name(t),
            (None, Some(t)) if !t.is_empty() => uritemplate::encode_name(t),
            _ => format!("_col.{}", i + 1),
        };
        // two header cells with the same title
        if names.iter().any(|n| n.name == name) {
            let mut k = 2;
            while names.iter().any(|n| n.name == format!("{name}_{k}")) {
                k += 1;
            }
            name = format!("{name}_{k}");
        }
        names.push(ColumnDesc2 {
            name,
            is_virtual: c.is_virtual,
        });
    }
    let mut out = Vec::new();
    let mut vars: Vec<String> = Vec::new();
    for (i, (c, n)) in descs.iter().zip(&names).enumerate() {
        let p: Props = c.props.over(&desc.props);
        let decoded = uritemplate::decode(&n.name);
        let mut var = if template_vars && !header && c.name.is_none() {
            template::letter_name(i)
        } else {
            template::var_name(
                c.titles
                    .first()
                    .filter(|_| c.name.is_none())
                    .unwrap_or(&decoded),
            )
        };
        if vars.contains(&var) || var == "ROWNUM" {
            let mut k = 2;
            while vars.contains(&format!("{var}_{k}")) {
                k += 1;
            }
            var = format!("{var}_{k}");
        }
        vars.push(var.clone());
        out.push(Column {
            name: n.name.clone(),
            decoded,
            var,
            is_virtual: c.is_virtual,
            suppress: c.suppress,
            about: p.about_url.as_ref().map(|t| compile(t, &names)),
            property: p.property_url.as_ref().map(|t| compile(t, &names)),
            value: p.value_url.as_ref().map(|t| compile(t, &names)),
            datatype: p.datatype.clone().unwrap_or_default(),
            default: p.default.clone().unwrap_or_default(),
            lang: p.lang.clone().flatten(),
            null: p.null.clone().unwrap_or_else(|| vec![String::new()]),
            ordered: p.ordered.unwrap_or(false),
            required: p.required.unwrap_or(false),
            separator: p.separator.clone().flatten(),
            lookup: c.lookup.clone(),
        });
        if c.lookup.is_some() {
            let col = out.last().expect("pushed");
            if col.value.is_none() {
                return Err(format!(
                    "column {}: a lookup needs a valueUrl for the values it does not list",
                    col.decoded
                ));
            }
            if col.separator.is_some() {
                return Err(format!(
                    "column {}: a lookup cannot be combined with a separator",
                    col.decoded
                ));
            }
        }
    }
    Ok(out)
}

/// Collapse runs of whitespace into one space.
fn collapse(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        if c == ' ' {
            if !space {
                out.push(' ');
            }
            space = true;
        } else {
            out.push(c);
            space = false;
        }
    }
    out
}

impl Column {
    /// CSVW's cell parsing (§3.3). With `lenient`, a value that fails is kept as a
    /// string and its message is returned beside the cell.
    fn parse(&self, raw: &str, lenient: bool) -> Result<(Cell, Option<String>), String> {
        let dt = &self.datatype;
        let mut s: Cow<'_, str> = Cow::Borrowed(raw);
        if !dt.keeps_line_breaks() && s.contains(['\r', '\n', '\t']) {
            s = Cow::Owned(s.replace(['\r', '\n', '\t'], " "));
        }
        if !dt.keeps_spaces() {
            let t = s.trim_matches(' ');
            s = if t.contains("  ") {
                Cow::Owned(collapse(t))
            } else {
                Cow::Owned(t.to_string())
            };
        }
        if s.is_empty() {
            s = Cow::Owned(self.default.clone());
        }
        let missing = || -> Result<(Cell, Option<String>), String> {
            if lenient {
                Ok((Cell::Null, Some("the value is required".into())))
            } else {
                Err("the value is required".into())
            }
        };
        if let Some(sep) = &self.separator {
            if s.is_empty() || self.null.iter().any(|n| n == &*s) {
                if self.required {
                    return missing();
                }
                return Ok((
                    if s.is_empty() {
                        Cell::List(Vec::new(), String::new(), Vec::new())
                    } else {
                        Cell::Null
                    },
                    None,
                ));
            }
            let mut items = Vec::new();
            let mut bad = Vec::new();
            let mut problem = None;
            for item in s.split(sep.as_str()) {
                let item = if matches!(dt.kind, datatype::Kind::String | datatype::Kind::Any) {
                    item
                } else {
                    item.trim()
                };
                if self.null.iter().any(|n| n == item) {
                    continue;
                }
                match dt.parse(item) {
                    Ok(lex) => items.push(lex),
                    Err(m) if lenient => {
                        bad.push(items.len());
                        items.push(item.to_string());
                        problem.get_or_insert(m);
                    }
                    Err(m) => return Err(m),
                }
            }
            return Ok((Cell::List(items, s.into_owned(), bad), problem));
        }
        if self.null.iter().any(|n| n == &*s) {
            if self.required {
                return missing();
            }
            return Ok((Cell::Null, None));
        }
        match dt.parse(&s) {
            Ok(lex) => Ok((Cell::One(lex), None)),
            Err(m) if lenient => Ok((Cell::Bad(s.into_owned()), Some(m))),
            Err(m) => Err(m),
        }
    }

    /// The literal of a parsed value: typed when it parsed, and otherwise a string
    /// with the column's language.
    fn literal(&self, lex: String, bad: bool) -> Literal {
        if !bad {
            return self.datatype.literal(lex, self.lang.as_deref());
        }
        match &self.lang {
            Some(l) => Literal::new_language_tagged_literal_unchecked(lex, l.to_ascii_lowercase()),
            None => Literal::new_simple_literal(lex),
        }
    }
}

// ------------------------------------------------------------------- conversion ----

/// The row being converted, for template expansion and messages.
struct RowCtx<'a> {
    cells: &'a [Cell],
    row: u64,
    source_row: u64,
    line: u64,
}

impl Table {
    fn value<'a>(&'a self, slot: Slot, r: &'a RowCtx<'a>, col: usize) -> Value<'a> {
        match slot {
            Slot::Col(i) => match &r.cells[i] {
                Cell::Null => Value::Undef,
                Cell::One(s) | Cell::Bad(s) => Value::Str(Cow::Borrowed(s)),
                Cell::List(items, _, _) => Value::List(items),
            },
            Slot::Row => Value::Str(Cow::Owned(r.row.to_string())),
            Slot::SourceRow => Value::Str(Cow::Owned(r.source_row.to_string())),
            Slot::Column => Value::Str(Cow::Owned((col + 1).to_string())),
            Slot::SourceColumn => Value::Str(Cow::Owned((col + 1 + self.skip_columns).to_string())),
            Slot::Name => Value::Str(Cow::Borrowed(&self.columns[col].decoded)),
            Slot::Undef => Value::Undef,
        }
    }

    /// The IRI of a column's cell: the lookup's, or the `valueUrl` expanded.
    fn object(&self, c: &Column, t: &Tpl, r: &RowCtx<'_>, col: usize) -> Result<NamedNode, String> {
        if let Some(l) = &c.lookup
            && let Some(Cell::One(lex)) = r.cells.get(col)
            && let Some(iri) = l.get(lex)
        {
            return Ok(iri.clone());
        }
        self.iri(t, r, col)
    }

    /// Expand a template into an absolute IRI.
    fn iri(&self, t: &Tpl, r: &RowCtx<'_>, col: usize) -> Result<NamedNode, String> {
        let s = t.t.expand(&|i| self.value(t.slots[i], r, col));
        let s = csvw::expand_prefixed(&s).unwrap_or(s);
        let abs = match oxiri::Iri::parse(s.as_str()) {
            Ok(_) => s,
            Err(_) => match &self.url {
                Some(base) => base
                    .resolve(&s)
                    .map_err(|e| format!("{s:?} from {:?} is not a valid IRI: {e}", t.t.as_str()))?
                    .into_inner(),
                None => {
                    return Err(format!(
                        "{s:?} from {:?} is relative and the table has no URL: give the table a url, or a base",
                        t.t.as_str()
                    ));
                }
            },
        };
        NamedNode::new(abs).map_err(|e| format!("{:?} gives an invalid IRI: {e}", t.t.as_str()))
    }
}

/// Convert a table, lending each complete triple to `sink` for its callback.
/// The callback may read or serialize the borrow without detaching query storage;
/// an application that retains a triple makes its own explicit copy.
pub fn convert(
    input: impl Read,
    opts: &Options,
    sink: &mut dyn FnMut(&Triple) -> Result<()>,
) -> Result<Stats> {
    let mut stats = Stats::default();
    let name = opts.name.clone();
    let fail = |m: String| Error::invalid(format!("{name}: {m}"));
    let mut table_ix: Option<usize> = None;
    // the table's description
    let (desc, metadata, template, key) = match &opts.mapping {
        Mapping::Default { key } => {
            let ns = match (&opts.base, &opts.file_url) {
                (Some(b), _) => b.clone(),
                (None, Some(f)) => format!("{f}#"),
                (None, None) => {
                    return Err(fail(
                        "a table without a mapping needs a base IRI for its subjects and predicates".into(),
                    ));
                }
            };
            oxiri::Iri::parse(ns.as_str())
                .map_err(|e| fail(format!("the base {ns:?} is not an absolute IRI: {e}")))?;
            let props = Props {
                about_url: Some(
                    UriTemplate::parse(&format!("{ns}row={{_sourceRow}}")).map_err(fail)?,
                ),
                property_url: Some(UriTemplate::parse(&format!("{ns}{{_name}}")).map_err(fail)?),
                ..Default::default()
            };
            (
                TableDesc {
                    props,
                    ..Default::default()
                },
                None,
                None,
                key.clone().map(|k| (k, ns)),
            )
        }
        Mapping::Csvw(m) => {
            let (i, t) = pick_table(m, opts)?;
            table_ix = Some(i);
            (t.clone(), Some(m.clone()), None, None)
        }
        Mapping::Template { template, metadata } => (
            match metadata {
                Some(m) => pick_table(m, opts)?.1.clone(),
                None => TableDesc::default(),
            },
            metadata.clone(),
            Some(template.clone()),
            None,
        ),
    };
    if let Some(m) = &metadata {
        stats.warnings.extend(m.warnings.iter().cloned());
    }
    // a table whose output is suppressed still contributes the values that keys check
    let quiet = desc.suppress && template.is_none();
    if quiet && opts.keys.is_none() {
        return Ok(stats);
    }
    let mut discard = |_: &Triple| -> Result<()> { Ok(()) };
    let sink: &mut dyn FnMut(&Triple) -> Result<()> = if quiet { &mut discard } else { sink };
    let table_url = match desc
        .url
        .clone()
        .or_else(|| opts.base.clone())
        .or_else(|| opts.file_url.clone())
    {
        Some(u) => Some(
            oxiri::Iri::parse(u.clone())
                .map_err(|e| fail(format!("the table URL {u:?} is not an absolute IRI: {e}")))?,
        ),
        None => None,
    };
    let dialect = Dialect::new(opts.tsv, &desc.dialect);
    let mut recs = Records::new(input, &dialect, opts);
    let mut rec = csv::StringRecord::new();
    for _ in 0..dialect.skip_rows {
        if recs.next(&mut rec)?.is_none() {
            break;
        }
    }
    let mut titles: Vec<Vec<String>> = Vec::new();
    for _ in 0..dialect.header_rows {
        if recs.next(&mut rec)?.is_none() {
            break;
        }
        for (i, f) in rec.iter().skip(dialect.skip_columns).enumerate() {
            if titles.len() <= i {
                titles.push(Vec::new());
            }
            let t = dialect.trim(f);
            if !t.is_empty() {
                titles[i].push(t.to_string());
            }
        }
    }
    let header = dialect.header_rows > 0;
    // the first data row, to size a table without header or columns
    let mut pending = recs.next(&mut rec)?;
    let width = if header {
        titles.len()
    } else if !desc.columns.is_empty() {
        desc.columns.iter().filter(|c| !c.is_virtual).count()
    } else {
        pending.map_or(0, |_| rec.len().saturating_sub(dialect.skip_columns))
    };
    if width > opts.limits.max_columns {
        return Err(fail(format!(
            "the table has {width} columns, more than the limit of {}",
            opts.limits.max_columns
        )));
    }
    let mut cols = columns(
        &desc,
        &titles,
        width,
        header,
        template.is_some(),
        opts.lenient,
        &mut stats.warnings,
    )
    .map_err(fail)?;
    if let Some((key, ns)) = &key {
        let i = cols
            .iter()
            .position(|c| &c.decoded == key || &c.name == key)
            .ok_or_else(|| {
                fail(format!(
                    "there is no column {key:?}; the columns are {}",
                    cols.iter()
                        .map(|c| format!("{:?}", c.decoded))
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            })?;
        let names: Vec<ColumnDesc2> = cols
            .iter()
            .map(|c| ColumnDesc2 {
                name: c.name.clone(),
                is_virtual: c.is_virtual,
            })
            .collect();
        let about = compile(
            &UriTemplate::parse(&format!("{ns}{{{}}}", cols[i].name)).map_err(fail)?,
            &names,
        );
        for c in cols.iter_mut() {
            c.about = Some(about.clone());
        }
        cols[i].required = true;
    }
    let tally_at: Vec<Option<usize>> = opts
        .tally
        .iter()
        .map(|n| cols.iter().position(|c| &c.decoded == n || &c.name == n))
        .collect();
    stats.tallies = opts
        .tally
        .iter()
        .map(|n| Tally {
            column: n.clone(),
            ..Default::default()
        })
        .collect();
    let table = Table {
        lenient: opts.lenient,
        columns: cols,
        url: table_url,
        index: opts.part,
        skip_columns: dialect.skip_columns,
    };
    if opts.standard && template.is_some() {
        return Err(fail(
            "standard mode applies to CSVW metadata and the default mapping, not to a CONSTRUCT template".into(),
        ));
    }
    let mut keys = match (&opts.keys, &metadata, table_ix) {
        (Some(reg), Some(m), Some(ti)) => {
            Some(KeyCheck::new(reg.clone(), m, ti, &desc, &table.columns).map_err(fail)?)
        }
        _ => None,
    };
    let standard = if opts.standard {
        let s = Standard::new(metadata.as_deref(), &desc, &table, opts.part).map_err(fail)?;
        for t in s.head.clone() {
            stats.triples += u64::from(!quiet);
            sink(&t)?;
        }
        Some(s)
    } else {
        None
    };
    let mut runner = template
        .as_ref()
        .map(|t| template::Runner::new(t, &opts.query, opts.part, opts.lookup.as_ref()));
    let vars: Vec<Variable> = table
        .columns
        .iter()
        .filter(|c| !c.is_virtual)
        .map(|c| Variable::new_unchecked(c.var.clone()))
        .chain(std::iter::once(Variable::new_unchecked("ROWNUM")))
        .collect();
    if let Some(t) = &template {
        t.check_columns(&vars).map_err(|e| match e {
            Error::Invalid(m) => fail(m),
            e => e,
        })?;
    }
    let mut batch: Vec<Vec<Option<GroundTerm>>> = Vec::new();
    let mut batch_start = 1u64;
    let mut cells: Vec<Cell> = Vec::with_capacity(width);
    let mut warned = vec![0usize; width];
    let mut key_warned = 0usize;
    let mut row = 0u64;
    let mut emitted = 0u64;
    let check_ref = opts.check.as_deref();
    let mut emit = |t: &Triple, stats: &mut Stats| -> Result<()> {
        emitted += 1;
        if emitted.is_multiple_of(1_024)
            && let Some(c) = check_ref
        {
            c()?;
        }
        stats.triples += u64::from(!quiet);
        sink(t)
    };
    while let Some((source_row, line)) = pending {
        let fields = rec.iter().skip(dialect.skip_columns);
        if dialect.skip_blank_rows && rec.iter().all(|f| dialect.trim(f).is_empty()) {
            pending = recs.next(&mut rec)?;
            continue;
        }
        row += 1;
        if row.is_multiple_of(1_024)
            && let Some(c) = check_ref
        {
            c()?;
        }
        let n = rec.len().saturating_sub(dialect.skip_columns);
        if n != width {
            return Err(fail(format!(
                "row {source_row}{} has {n} cells and the table has {width} columns",
                line_note(source_row, Some(line))
            )));
        }
        cells.clear();
        for (i, f) in fields.enumerate() {
            let col = &table.columns[i];
            let (cell, problem) = col.parse(dialect.trim(f), opts.lenient).map_err(|m| {
                fail(format!(
                    "row {source_row}{}, column {} ({}): {m}",
                    line_note(source_row, Some(line)),
                    i + 1,
                    col.decoded
                ))
            })?;
            if let Some(m) = problem {
                // a bad column would flood the warnings: keep the first of each
                if warned[i] < WARNINGS_PER_COLUMN {
                    stats.warnings.push(format!(
                        "{name}: row {source_row}, column {} ({}): {m}",
                        i + 1,
                        col.decoded
                    ));
                } else if warned[i] == WARNINGS_PER_COLUMN {
                    stats.warnings.push(format!(
                        "{name}: column {} ({}): further problems of its values are not listed",
                        i + 1,
                        col.decoded
                    ));
                }
                warned[i] += 1;
            }
            cells.push(cell);
        }
        for (t, at) in stats.tallies.iter_mut().zip(&tally_at) {
            if let Some(Cell::One(v)) = at.and_then(|i| cells.get(i)) {
                if let Some(n) = t.values.get_mut(v) {
                    *n += 1;
                } else if t.values.len() < TALLY_DISTINCT {
                    t.values.insert(v.clone(), 1);
                } else {
                    t.dropped += 1;
                }
            }
        }
        let r = RowCtx {
            cells: &cells,
            row,
            source_row,
            line,
        };
        if let Some(k) = &mut keys {
            // a failure is the memory budget, which stops the load in either mode
            let mut violations = Vec::new();
            k.row(&table, &r, &mut violations).map_err(fail)?;
            for m in violations {
                if !opts.lenient {
                    return Err(fail(m));
                }
                note_key_violation(&mut stats.warnings, &name, &mut key_warned, m);
            }
        }
        match &mut runner {
            None if standard.is_some() => {
                let mut subjects = Vec::new();
                emit_row(&table, &r, &name, &mut |t| {
                    // the nodes of an ordered list are not what a row describes
                    let list =
                        t.predicate.as_ref() == rdf::FIRST || t.predicate.as_ref() == rdf::REST;
                    if !list && !subjects.contains(&t.subject) {
                        subjects.push(t.subject.clone());
                    }
                    emit(t, &mut stats)
                })?;
                if let Some(s) = &standard {
                    for t in s.row(&r, &subjects) {
                        emit(&t, &mut stats)?;
                    }
                }
            }
            None => emit_row(&table, &r, &name, &mut |t| emit(t, &mut stats))?,
            Some(run) => {
                let mut values = Vec::with_capacity(vars.len());
                for (i, c) in table
                    .columns
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| !c.is_virtual)
                {
                    values.push(bind(&table, c, i, &r).map_err(fail)?);
                }
                values.push(Some(GroundTerm::Literal(Literal::from(row as i64))));
                batch.push(values);
                if batch.len() >= opts.limits.batch_rows.max(1) {
                    if let Some(c) = check_ref {
                        c()?;
                    }
                    let rows = std::mem::take(&mut batch);
                    run_batch(run, &vars, rows, batch_start, row, &name, &mut |t| {
                        emit(t, &mut stats)
                    })?;
                    batch_start = row + 1;
                }
            }
        }
        pending = recs.next(&mut rec)?;
    }
    if let Some(c) = check_ref {
        c()?;
    }
    if let Some(run) = &mut runner
        && !batch.is_empty()
    {
        run_batch(run, &vars, batch, batch_start, row, &name, &mut |t| {
            emit(t, &mut stats)
        })?;
    }
    if let Some(k) = keys {
        // strict mode needs only the first violation, and CSVW's rules cap the listing
        let (violations, total) = k.finish(
            if opts.lenient { WARNINGS_PER_COLUMN } else { 1 },
            check_ref,
        )?;
        if let Some(m) = violations.first()
            && !opts.lenient
        {
            return Err(fail(m.clone()));
        }
        let listed = violations.len();
        for m in violations {
            note_key_violation(&mut stats.warnings, &name, &mut key_warned, m);
        }
        key_warned += total - listed;
        note_unlisted_key_violations(&mut stats.warnings, &name, key_warned);
    }
    if let Some(c) = check_ref {
        c()?;
    }
    stats.rows = row;
    if template.is_some() {
        stats.lookup_commit = opts.lookup.as_ref().map(|l| l.commit);
    }
    Ok(stats)
}

/// Report a key violation as a warning, up to the cap for a table.
fn note_key_violation(warnings: &mut Vec<String>, name: &str, count: &mut usize, m: String) {
    if *count < WARNINGS_PER_COLUMN {
        warnings.push(format!("{name}: {m}"));
    }
    *count += 1;
    note_unlisted_key_violations(warnings, name, *count);
}

/// Say once that violations beyond the cap are not listed.
fn note_unlisted_key_violations(warnings: &mut Vec<String>, name: &str, count: usize) {
    if count > WARNINGS_PER_COLUMN {
        let note = format!("{name}: further key violations are not listed");
        if !warnings.contains(&note) {
            warnings.push(note);
        }
    }
}

/// The key checks of one table (spec F19 §6.2, §6.3).
struct KeyCheck {
    reg: Arc<KeyRegistry>,
    name: String,
    pk: Option<(Vec<usize>, Vec<String>)>,
    seen: KeySet,
    /// the columns of each foreign key, the referenced values, and a description
    fks: Vec<(Vec<usize>, Arc<KeySet>, String)>,
    /// the columns of this table that other tables reference, with their values
    collect: Vec<(Vec<String>, Vec<usize>, KeySet)>,
    /// the foreign keys that reference this same table, which the end of the table
    /// checks
    own: Vec<OwnKey>,
    table: usize,
}

/// A foreign key of a table to its own columns.
struct OwnKey {
    cols: Vec<usize>,
    ref_columns: Vec<String>,
    desc: String,
    column: String,
    pending: Vec<(Box<[u8]>, u64)>,
}

fn key_columns(
    cols: &[Column],
    names: &[String],
    what: &str,
) -> std::result::Result<Vec<usize>, String> {
    names
        .iter()
        .map(|n| {
            cols.iter()
                .position(|c| !c.is_virtual && (&c.name == n || &c.decoded == n))
                .ok_or_else(|| {
                    format!("{what} names the column {n:?}, which the table does not have")
                })
        })
        .collect()
}

fn key_value(cell: &Cell) -> Option<&str> {
    match cell {
        Cell::Null => None,
        Cell::One(s) | Cell::Bad(s) => Some(s),
        Cell::List(_, raw, _) => Some(raw),
    }
}

impl KeyCheck {
    fn new(
        reg: Arc<KeyRegistry>,
        m: &Metadata,
        ti: usize,
        desc: &TableDesc,
        cols: &[Column],
    ) -> std::result::Result<KeyCheck, String> {
        let pk = if desc.primary_key.is_empty() {
            None
        } else {
            Some((
                key_columns(cols, &desc.primary_key, "the primary key")?,
                desc.primary_key.clone(),
            ))
        };
        let mut fks = Vec::new();
        let mut own = Vec::new();
        for fk in &desc.foreign_keys {
            let r = referenced_table(m, fk).ok_or_else(|| {
                "a foreign key references a table that is not in the group".to_string()
            })?;
            if r == ti {
                let indices = key_columns(cols, &fk.columns, "a foreign key")?;
                own.push(OwnKey {
                    column: cols[indices[0]].decoded.clone(),
                    cols: indices,
                    ref_columns: fk.ref_columns.clone(),
                    desc: format!(
                        "column{} {} of table {}",
                        if fk.ref_columns.len() > 1 { "s" } else { "" },
                        fk.ref_columns.join(", "),
                        table_name(&m.tables[r], r)
                    ),
                    pending: Vec::new(),
                });
                continue;
            }
            let set = reg
                .sets
                .lock()
                .get(&(r, fk.ref_columns.clone()))
                .cloned()
                .ok_or_else(|| {
                    format!(
                        "a foreign key references table {}, which must be converted first in the same load",
                        table_name(&m.tables[r], r)
                    )
                })?;
            fks.push((
                key_columns(cols, &fk.columns, "a foreign key")?,
                set,
                format!(
                    "column{} {} of table {}",
                    if fk.ref_columns.len() > 1 { "s" } else { "" },
                    fk.ref_columns.join(", "),
                    table_name(&m.tables[r], r)
                ),
            ));
        }
        let mut collect: Vec<(Vec<String>, Vec<usize>, KeySet)> = Vec::new();
        for t in &m.tables {
            for fk in &t.foreign_keys {
                if referenced_table(m, fk) == Some(ti)
                    && !collect.iter().any(|(c, _, _)| *c == fk.ref_columns)
                {
                    collect.push((
                        fk.ref_columns.clone(),
                        key_columns(cols, &fk.ref_columns, "a foreign key's reference")?,
                        KeySet::new(),
                    ));
                }
            }
        }
        Ok(KeyCheck {
            reg,
            name: table_name(desc, ti),
            pk,
            seen: Default::default(),
            fks,
            collect,
            own,
            table: ti,
        })
    }

    /// Check a row and collect its referenceable values. A violation of a key goes to
    /// `violations` and the row is still collected, so that a later row is not blamed for
    /// it. An error is a failure that no mode recovers from, the memory budget.
    fn row(
        &mut self,
        table: &Table,
        r: &RowCtx<'_>,
        violations: &mut Vec<String>,
    ) -> std::result::Result<(), String> {
        let at = |i: usize| {
            format!(
                "row {}{}",
                r.source_row,
                line_note(r.source_row, Some(r.line))
            ) + &format!(", column {} ({})", i + 1, table.columns[i].decoded)
        };
        if let Some((cols, names)) = &self.pk {
            let mut key = Vec::with_capacity(cols.len());
            let mut empty = None;
            for &i in cols {
                match key_value(&r.cells[i]) {
                    Some(v) => key.push(v),
                    None => {
                        empty = Some(i);
                        break;
                    }
                }
            }
            if let Some(i) = empty {
                violations.push(format!("{}: a primary key cell is empty", at(i)));
            } else {
                let bytes: usize = key.iter().map(|k| k.len() + 32).sum::<usize>() + 48;
                self.reg
                    .charge(bytes as u64, &format!("the primary key of {}", self.name))?;
                if let Some(first) = self.seen.insert(packed_key(&key), r.source_row) {
                    violations.push(format!(
                        "rows {first} and {} have the same primary key ({})",
                        r.source_row,
                        names
                            .iter()
                            .zip(&key)
                            .map(|(n, v)| format!("{n} = {v:?}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
            }
        }
        for (cols, set, desc) in &self.fks {
            let mut key = Vec::with_capacity(cols.len());
            for &i in cols {
                match key_value(&r.cells[i]) {
                    Some(v) => key.push(v),
                    // a null in the reference passes
                    None => break,
                }
            }
            if key.len() == cols.len() && !set.contains_key(&packed_key(&key)) {
                violations.push(format!(
                    "{}: the value {} is not among the values of {desc}",
                    at(cols[0]),
                    key.iter()
                        .map(|v| format!("{v:?}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        }
        for o in &mut self.own {
            let key: Option<Vec<&str>> = o.cols.iter().map(|&i| key_value(&r.cells[i])).collect();
            // a null in the reference passes
            if let Some(key) = key {
                let bytes: usize = key.iter().map(|k| k.len() + 32).sum::<usize>() + 64;
                self.reg.charge(
                    bytes as u64,
                    &format!("the foreign key values of {} to itself", self.name),
                )?;
                o.pending.push((packed_key(&key), r.source_row));
            }
        }
        for (names, cols, set) in &mut self.collect {
            if self.pk.as_ref().is_some_and(|(_, pk)| pk == names) {
                continue;
            }
            let key: Option<Vec<&str>> = cols.iter().map(|&i| key_value(&r.cells[i])).collect();
            // only a value the set does not hold yet is charged
            if let Some(key) = key {
                let packed = packed_key(&key);
                if set.contains_key(&packed) {
                    continue;
                }
                let bytes: usize = key.iter().map(|k| k.len() + 32).sum::<usize>() + 48;
                self.reg.charge(
                    bytes as u64,
                    &format!(
                        "the values of {} referenced by foreign keys",
                        names.join(", ")
                    ),
                )?;
                set.insert(packed, r.source_row);
            }
        }
        Ok(())
    }

    /// Check the foreign keys of the table to itself, and hand the collected values to
    /// the tables that reference them. Returns the first `limit` violations of the own
    /// keys, formatted, and how many there are, so that a large table does not format a
    /// message for each of its rows.
    fn finish(
        self,
        limit: usize,
        check: Option<&(dyn Fn() -> Result<()> + Send + Sync)>,
    ) -> Result<(Vec<String>, usize)> {
        if let Some(c) = check {
            c()?;
        }
        let mut listed = Vec::new();
        let mut total = 0;
        let mut checked = 0usize;
        let mut collect = self.collect;
        if let Some((_, pk)) = self.pk
            && let Some((_, _, set)) = collect.iter_mut().find(|(names, _, _)| *names == pk)
        {
            *set = self.seen;
        }
        for o in &self.own {
            let Some((_, _, set)) = collect.iter().find(|(n, _, _)| *n == o.ref_columns) else {
                continue;
            };
            let col = &o.column;
            for (key, row) in &o.pending {
                checked += 1;
                if checked.is_multiple_of(1_024)
                    && let Some(c) = check
                {
                    c()?;
                }
                if set.contains_key(key) {
                    continue;
                }
                total += 1;
                if listed.len() < limit {
                    listed.push(format!(
                        "row {row}, column {col}: the value {} is not among the values of {}",
                        display_key(key, o.cols.len()),
                        o.desc
                    ));
                }
            }
        }
        if let Some(c) = check {
            c()?;
        }
        let mut sets = self.reg.sets.lock();
        for (names, _, set) in collect {
            sets.insert((self.table, names), Arc::new(set));
        }
        Ok((listed, total))
    }
}

/// The triples of standard mode around a table's rows (spec F19 §6.1).
struct Standard {
    /// the table group's and the table's triples
    head: Vec<Triple>,
    table: NamedOrBlankNode,
    url: Option<String>,
    part: usize,
    /// the columns whose cells title the rows
    row_titles: Vec<(usize, Column)>,
}

const CSVW_NS: &str = "http://www.w3.org/ns/csvw#";

fn csvw_iri(local: &str) -> NamedNode {
    NamedNode::new_unchecked(format!("{CSVW_NS}{local}"))
}

/// Terms of the CSVW context that a `@type` may name.
const CSVW_TERMS: &[&str] = &[
    "Cell",
    "Column",
    "Datatype",
    "Dialect",
    "Direction",
    "NumericFormat",
    "Row",
    "Schema",
    "Table",
    "TableGroup",
    "Template",
    "Transformation",
];

/// The conversion of the JSON-LD values of notes and common properties to RDF (the
/// rules of "Generating RDF from Tabular Data on the Web", section 6): a string, a
/// number, a boolean, an object with `@id`, `@value`, `@language` or `@type`, a
/// language map, an array of these, or a node object whose other properties are
/// converted the same way. Lists, sets and contexts are not allowed in metadata.
struct JsonLd<'a> {
    base: Option<&'a oxiri::Iri<String>>,
    /// the `@language` of the metadata's context, for plain strings
    language: Option<&'a str>,
    /// the triples of the blank nodes that node objects make
    extra: Vec<Triple>,
    /// the label prefix of those blank nodes, and the number of the last one
    prefix: String,
    next: usize,
}

impl JsonLd<'_> {
    fn iri(&self, s: &str) -> std::result::Result<NamedNode, String> {
        if s.starts_with("_:") {
            return Err(format!("{s:?} is a blank node, which metadata cannot name"));
        }
        let s = csvw::expand_prefixed(s).unwrap_or_else(|| s.to_string());
        let abs = match (oxiri::Iri::parse(s.clone()), self.base) {
            (Ok(i), _) => i.into_inner(),
            (Err(_), Some(b)) => b
                .resolve(&s)
                .map_err(|e| format!("{s:?}: {e}"))?
                .into_inner(),
            (Err(e), None) => return Err(format!("{s:?}: {e}")),
        };
        NamedNode::new(abs).map_err(|e| e.to_string())
    }

    /// A `@type`: a term of the CSVW context, a prefixed name or an absolute IRI.
    fn type_iri(&self, v: &serde_json::Value) -> std::result::Result<NamedNode, String> {
        let t = v.as_str().ok_or("@type must be a string")?;
        if CSVW_TERMS.contains(&t) {
            return Ok(csvw_iri(t));
        }
        if t.starts_with("_:") {
            return Err(format!(
                "@type {t:?} is a blank node, which metadata cannot name"
            ));
        }
        let expanded = csvw::expand_prefixed(t).unwrap_or_else(|| t.to_string());
        oxiri::Iri::parse(expanded.clone()).map_err(|_| {
            format!("@type {t:?} is not a term, a prefixed name or an absolute IRI")
        })?;
        NamedNode::new(expanded).map_err(|e| e.to_string())
    }

    fn terms(
        &mut self,
        v: &serde_json::Value,
        out: &mut Vec<Term>,
    ) -> std::result::Result<(), String> {
        use serde_json::Value as J;
        match v {
            J::String(s) => out.push(
                match self.language {
                    Some(l) => Literal::new_language_tagged_literal(s.clone(), l)
                        .map_err(|e| format!("@language {l:?}: {e}"))?,
                    None => Literal::new_simple_literal(s.clone()),
                }
                .into(),
            ),
            J::Bool(b) => out.push(Literal::from(*b).into()),
            J::Number(n) => out.push(if n.is_i64() || n.is_u64() {
                Literal::new_typed_literal(n.to_string(), oxrdf::vocab::xsd::INTEGER).into()
            } else {
                Literal::new_typed_literal(n.to_string(), oxrdf::vocab::xsd::DOUBLE).into()
            }),
            J::Array(a) => {
                for x in a {
                    self.terms(x, out)?;
                }
            }
            J::Object(o) if o.contains_key("@value") => {
                let val = match &o["@value"] {
                    J::String(s) => s.clone(),
                    J::Number(n) => n.to_string(),
                    J::Bool(b) => b.to_string(),
                    _ => return Err("@value must be a string, a number or a boolean".into()),
                };
                if o.keys()
                    .any(|k| !matches!(k.as_str(), "@value" | "@language" | "@type"))
                {
                    return Err("a value object may hold only @value, @language and @type".into());
                }
                if o.contains_key("@language") && o.contains_key("@type") {
                    return Err("a value object has either @language or @type, not both".into());
                }
                if let Some(l) = o.get("@language") {
                    let l = l.as_str().ok_or("@language must be a string")?;
                    out.push(
                        Literal::new_language_tagged_literal(val, l)
                            .map_err(|e| format!("@language {l:?}: {e}"))?
                            .into(),
                    );
                } else if let Some(t) = o.get("@type") {
                    out.push(Literal::new_typed_literal(val, self.type_iri(t)?).into());
                } else {
                    out.push(Literal::new_simple_literal(val).into());
                }
            }
            J::Object(o)
                if !o.is_empty()
                    && o.iter().all(|(k, v)| {
                        !k.starts_with('@')
                            && v.is_string()
                            && oxrdf::Literal::new_language_tagged_literal("", k).is_ok()
                    }) =>
            {
                // a language map
                for (lang, s) in o {
                    let s = s.as_str().expect("checked above");
                    out.push(
                        Literal::new_language_tagged_literal_unchecked(
                            s,
                            lang.to_ascii_lowercase(),
                        )
                        .into(),
                    );
                }
            }
            J::Object(o) => {
                for k in ["@context", "@list", "@set"] {
                    if o.contains_key(k) {
                        return Err(format!("{k} is not allowed in a note or common property"));
                    }
                }
                if o.contains_key("@language") {
                    return Err("@language is allowed only with @value".into());
                }
                let node: NamedOrBlankNode = match o.get("@id") {
                    Some(id) => self.iri(id.as_str().ok_or("@id must be a string")?)?.into(),
                    None => {
                        self.next += 1;
                        BlankNode::new_unchecked(format!("{}{}", self.prefix, self.next)).into()
                    }
                };
                let mut triples = Vec::new();
                if let Some(t) = o.get("@type") {
                    let types: Vec<&J> = match t {
                        J::Array(a) => a.iter().collect(),
                        t => vec![t],
                    };
                    for t in types {
                        triples.push(Triple::new(node.clone(), rdf::TYPE, self.type_iri(t)?));
                    }
                }
                let mut values = Vec::new();
                for (k, v) in o {
                    if matches!(k.as_str(), "@id" | "@type") {
                        continue;
                    }
                    if k.starts_with('@') {
                        return Err(format!("{k} is not allowed in a note or common property"));
                    }
                    let p = csvw::expand_prefixed(k).unwrap_or_else(|| k.clone());
                    oxiri::Iri::parse(p.clone())
                        .map_err(|_| format!("{k:?} is not a prefixed name or an absolute IRI"))?;
                    let p = NamedNode::new(p).map_err(|e| e.to_string())?;
                    values.clear();
                    self.terms(v, &mut values)?;
                    for o in values.drain(..) {
                        triples.push(Triple::new(node.clone(), p.clone(), o));
                    }
                }
                self.extra.extend(triples);
                out.push(node.into());
            }
            J::Null => {}
        }
        Ok(())
    }
}

impl Standard {
    fn new(
        m: Option<&Metadata>,
        desc: &TableDesc,
        table: &Table,
        part: usize,
    ) -> std::result::Result<Standard, String> {
        let base = table.url.as_ref();
        let node =
            |id: &Option<String>, label: String| -> std::result::Result<NamedOrBlankNode, String> {
                match id {
                    Some(i) => Ok(NamedNode::new(i.clone())
                        .map_err(|e| format!("@id {i:?} is not an IRI: {e}"))?
                        .into()),
                    None => Ok(BlankNode::new_unchecked(label).into()),
                }
            };
        let group = m.map(|m| m.group.clone()).unwrap_or_default();
        let language = m.and_then(|m| m.language.as_deref());
        let g = node(&group.id, "tg".into())?;
        let t = node(&desc.described.id, format!("t{part}"))?;
        let mut head = vec![
            Triple::new(g.clone(), rdf::TYPE, csvw_iri("TableGroup")),
            Triple::new(g.clone(), csvw_iri("table"), t.clone()),
            Triple::new(t.clone(), rdf::TYPE, csvw_iri("Table")),
        ];
        if let Some(u) = &table.url {
            head.push(Triple::new(
                t.clone(),
                csvw_iri("url"),
                NamedNode::new_unchecked(u.as_str()),
            ));
        }
        // the blank nodes of the group's values are the same in every table of the group
        for (subject, d, prefix) in [
            (&g, &group, "tgv".to_string()),
            (&t, &desc.described, format!("t{part}v")),
        ] {
            let mut jld = JsonLd {
                base,
                language,
                extra: Vec::new(),
                prefix,
                next: 0,
            };
            let mut terms = Vec::new();
            for n in &d.notes {
                terms.clear();
                jld.terms(n, &mut terms)
                    .map_err(|e| format!("notes: {e}"))?;
                for o in terms.drain(..) {
                    head.push(Triple::new(subject.clone(), csvw_iri("note"), o));
                }
            }
            for (k, v) in &d.common {
                let p = csvw::expand_prefixed(k).unwrap_or_else(|| k.clone());
                let p = NamedNode::new(p).map_err(|e| format!("common property {k:?}: {e}"))?;
                terms.clear();
                jld.terms(v, &mut terms).map_err(|e| format!("{k}: {e}"))?;
                for o in terms.drain(..) {
                    head.push(Triple::new(subject.clone(), p.clone(), o));
                }
            }
            head.append(&mut jld.extra);
        }
        let mut row_titles = Vec::new();
        for n in &desc.row_titles {
            let i = table
                .columns
                .iter()
                .position(|c| !c.is_virtual && (&c.name == n || &c.decoded == n))
                .ok_or_else(|| {
                    format!("rowTitles names the column {n:?}, which the table does not have")
                })?;
            row_titles.push((i, table.columns[i].clone()));
        }
        Ok(Standard {
            head,
            row_titles,
            table: t,
            url: table
                .url
                .as_ref()
                .map(|u| u.as_str().split('#').next().unwrap_or("").to_string()),
            part,
        })
    }

    /// The row description: `csvw:Row`, its number, its URL and the subjects it
    /// describes.
    fn row(&self, r: &RowCtx<'_>, subjects: &[NamedOrBlankNode]) -> Vec<Triple> {
        let node = NamedOrBlankNode::from(BlankNode::new_unchecked(format!(
            "t{}row{}",
            self.part, r.source_row
        )));
        let mut out = vec![
            Triple::new(self.table.clone(), csvw_iri("row"), node.clone()),
            Triple::new(node.clone(), rdf::TYPE, csvw_iri("Row")),
            Triple::new(
                node.clone(),
                csvw_iri("rownum"),
                Literal::new_typed_literal(r.row.to_string(), oxrdf::vocab::xsd::INTEGER),
            ),
        ];
        if let Some(u) = &self.url {
            out.push(Triple::new(
                node.clone(),
                csvw_iri("url"),
                NamedNode::new_unchecked(format!("{u}#row={}", r.source_row)),
            ));
        }
        for s in subjects {
            out.push(Triple::new(node.clone(), csvw_iri("describes"), s.clone()));
        }
        for (i, c) in &self.row_titles {
            let literals: Vec<Literal> = match &r.cells[*i] {
                Cell::Null => Vec::new(),
                Cell::One(lex) => vec![c.literal(lex.clone(), false)],
                Cell::Bad(lex) => vec![c.literal(lex.clone(), true)],
                Cell::List(items, _, bad) => items
                    .iter()
                    .enumerate()
                    .map(|(k, x)| c.literal(x.clone(), bad.contains(&k)))
                    .collect(),
            };
            for l in literals {
                out.push(Triple::new(node.clone(), csvw_iri("title"), l));
            }
        }
        out
    }
}

fn run_batch(
    run: &mut template::Runner<'_>,
    vars: &[Variable],
    rows: Vec<Vec<Option<GroundTerm>>>,
    first: u64,
    last: u64,
    name: &str,
    sink: &mut dyn FnMut(&Triple) -> Result<()>,
) -> Result<()> {
    run.run(vars, rows, sink).map_err(|e| match e {
        Error::Invalid(m) => Error::invalid(format!("{name}: data rows {first} to {last}: {m}")),
        e => e,
    })?;
    Ok(())
}

/// The template binding of a cell.
fn bind(table: &Table, c: &Column, i: usize, r: &RowCtx<'_>) -> Result<Option<GroundTerm>, String> {
    Ok(match &r.cells[i] {
        Cell::Null => None,
        Cell::List(_, raw, _) => Some(GroundTerm::Literal(Literal::new_simple_literal(raw))),
        cell @ (Cell::One(lex) | Cell::Bad(lex)) => Some(match &c.value {
            Some(t) => GroundTerm::NamedNode(table.object(c, t, r, i).map_err(|m| at(r, i, c, m))?),
            None => GroundTerm::Literal(c.literal(lex.clone(), matches!(cell, Cell::Bad(_)))),
        }),
    })
}

fn at(r: &RowCtx<'_>, i: usize, c: &Column, m: String) -> String {
    format!(
        "row {}{}, column {} ({}): {m}",
        r.source_row,
        line_note(r.source_row, Some(r.line)),
        i + 1,
        c.decoded
    )
}

/// The triples of one row in CSVW's minimal mode (§3.5).
fn emit_row(
    table: &Table,
    r: &RowCtx<'_>,
    name: &str,
    sink: &mut dyn FnMut(&Triple) -> Result<()>,
) -> Result<()> {
    let row_node = || {
        NamedOrBlankNode::BlankNode(BlankNode::new_unchecked(format!(
            "t{}r{}",
            table.index, r.source_row
        )))
    };
    let out = |t: Triple, sink: &mut dyn FnMut(&Triple) -> Result<()>| sink(&t);
    for (i, c) in table.columns.iter().enumerate() {
        if c.suppress {
            continue;
        }
        let cell = if c.is_virtual {
            None
        } else {
            Some(&r.cells[i])
        };
        if matches!(cell, Some(Cell::Null))
            || matches!(cell, Some(Cell::List(l, _, _)) if l.is_empty())
        {
            continue;
        }
        let err = |m: String| Error::invalid(format!("{name}: {}", at(r, i, c, m)));
        let subject = match &c.about {
            Some(t) => NamedOrBlankNode::NamedNode(table.iri(t, r, i).map_err(err)?),
            None => row_node(),
        };
        let predicate = match &c.property {
            Some(t) => table.iri(t, r, i).map_err(err)?,
            None => {
                let Some(base) = &table.url else {
                    return Err(err(
                        "the column has no propertyUrl and the table has no URL to name its predicate".into(),
                    ));
                };
                let mut frag = String::new();
                // CSVW's rules encode every character a variable name cannot hold
                let safe = if table.lenient {
                    "._"
                } else {
                    "-._~!$&'()*+,;=:@/?"
                };
                for ch in c.decoded.chars() {
                    if ch.is_ascii_alphanumeric() || safe.contains(ch) {
                        frag.push(ch);
                    } else {
                        let mut b = [0u8; 4];
                        for x in ch.encode_utf8(&mut b).bytes() {
                            frag.push_str(&format!("%{x:02X}"));
                        }
                    }
                }
                let s = base.as_str();
                let s = s.split('#').next().unwrap_or(s);
                NamedNode::new(format!("{s}#{frag}")).map_err(|e| err(e.to_string()))?
            }
        };
        if let Some(t) = &c.value {
            let o = table.object(c, t, r, i).map_err(err)?;
            out(Triple::new(subject, predicate, o), sink)?;
            continue;
        }
        match cell {
            Some(cell @ (Cell::One(lex) | Cell::Bad(lex))) => {
                let o = c.literal(lex.clone(), matches!(cell, Cell::Bad(_)));
                out(Triple::new(subject, predicate, o), sink)?;
            }
            Some(Cell::List(items, _, bad)) if c.ordered => {
                let node = |k: usize| {
                    BlankNode::new_unchecked(format!(
                        "t{}r{}c{}l{k}",
                        table.index,
                        r.source_row,
                        i + 1
                    ))
                };
                out(Triple::new(subject, predicate, node(0)), sink)?;
                for (k, item) in items.iter().enumerate() {
                    let o = c.literal(item.clone(), bad.contains(&k));
                    out(Triple::new(node(k), rdf::FIRST, o), sink)?;
                    let rest: Term = if k + 1 == items.len() {
                        rdf::NIL.into_owned().into()
                    } else {
                        node(k + 1).into()
                    };
                    out(Triple::new(node(k), rdf::REST, rest), sink)?;
                }
            }
            Some(Cell::List(items, _, bad)) => {
                for (k, item) in items.iter().enumerate() {
                    let o = c.literal(item.clone(), bad.contains(&k));
                    out(Triple::new(subject.clone(), predicate.clone(), o), sink)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn pick_table<'a>(m: &'a Metadata, opts: &Options) -> Result<(usize, &'a TableDesc)> {
    if let Some(i) = opts.table {
        return m
            .tables
            .get(i)
            .map(|t| (i, t))
            .ok_or_else(|| Error::invalid(format!("the mapping has no table {}", i + 1)));
    }
    if m.tables.len() == 1 {
        return Ok((0, &m.tables[0]));
    }
    let file = |s: &str| {
        let s = s.split(['?', '#']).next().unwrap_or(s);
        uritemplate::decode(s.rsplit('/').next().unwrap_or(s))
    };
    let mine = file(&opts.name.replace('\\', "/"));
    let mine = sparkles_core::codec::Codec::strip_extension(&mine).to_string();
    m.tables
        .iter()
        .enumerate()
        .find(|(_, t)| t.url_text.as_deref().is_some_and(|u| file(u) == mine))
        .ok_or_else(|| {
            Error::invalid(format!(
                "{}: the mapping has {} tables and none has the url {mine:?}",
                opts.name,
                m.tables.len()
            ))
        })
}

// ----------------------------------------------------------------------- output ----

/// The prefixes worth declaring in Turtle output of `mapping`.
pub fn prefixes(mapping: &Mapping) -> Vec<(String, String)> {
    let mut out = vec![
        (
            "rdf".to_string(),
            rdf::NIL.as_str().trim_end_matches("nil").to_string(),
        ),
        (
            "xsd".to_string(),
            "http://www.w3.org/2001/XMLSchema#".to_string(),
        ),
    ];
    let extra = match mapping {
        Mapping::Default { .. } => Vec::new(),
        Mapping::Csvw(m) => csvw::used_prefixes(m),
        Mapping::Template { template, metadata } => {
            let mut v = template.prefixes().to_vec();
            if let Some(m) = metadata {
                v.extend(csvw::used_prefixes(m));
            }
            v
        }
    };
    for (p, ns) in extra {
        if !out.iter().any(|(q, _)| *q == p) {
            out.push((p, ns));
        }
    }
    out
}

/// Convert a table and serialize the triples in `format`, into `graph` for a quad
/// format. [`Limits::max_output_bytes`] bounds the bytes written.
pub fn write(
    input: impl Read,
    opts: &Options,
    out: impl Write,
    format: RdfFormat,
    graph: Option<&NamedNode>,
) -> Result<Stats> {
    let limit = opts.limits.max_output_bytes;
    let ser = sparkles_core::io::with_prefixes(
        RdfSerializer::from_format(format),
        prefixes(&opts.mapping),
    );
    let mut w = ser.for_writer(crate::io::Counting::new(out, limit));
    let map_io = |e: std::io::Error| crate::io::map_output_io_error(limit, e);
    let quads = format.supports_datasets();
    let stats = convert(input, opts, &mut |t: &Triple| {
        if quads && let Some(g) = graph {
            w.serialize_quad(t.as_ref().in_graph(g.as_ref()))
        } else {
            w.serialize_triple(t)
        }
        .map_err(map_io)
    })?;
    let mut inner = w.finish().map_err(map_io)?;
    inner.flush().map_err(map_io)?;
    Ok(stats)
}

/// Convert a table into a temporary N-Triples file in `dir` (the system's temporary
/// directory by default), for the loader. The file is removed when the path is
/// dropped.
pub fn to_ntriples_file(
    input: impl Read,
    opts: &Options,
    dir: Option<&Path>,
) -> Result<(tempfile::TempPath, Stats)> {
    let (writer, path) = crate::io::create_temp_file("sparkles-csv-", ".nt", dir)?;
    let stats = write(input, opts, writer, RdfFormat::NTriples, None)?;
    Ok((path, stats))
}

/// An N-Triples file written by [`to_ntriples_file`] as a loader source, named `name`
/// in messages and loaded into `graph`.
pub fn source(path: &Path, graph: Option<NamedNode>, name: &str) -> sparkles_core::io::Source {
    crate::io::rdf_source(path, RdfFormat::NTriples, graph, name)
}

/// The CSVW metadata of the default mapping for a table: its header, the namespace and
/// the key. A user starts a mapping file from it.
pub fn default_metadata(
    input: impl Read,
    opts: &Options,
    key: Option<&str>,
) -> Result<serde_json::Value> {
    let ns = match (&opts.base, &opts.file_url) {
        (Some(b), _) => b.clone(),
        (None, Some(f)) => format!("{f}#"),
        (None, None) => {
            return Err(Error::invalid(
                "a base IRI is needed for the default mapping",
            ));
        }
    };
    let dialect = Dialect::new(opts.tsv, &Default::default());
    let mut recs = Records::new(input, &dialect, opts);
    let mut rec = csv::StringRecord::new();
    if recs.next(&mut rec)?.is_none() {
        return Err(Error::invalid(format!("{}: the table is empty", opts.name)));
    }
    let mut names: Vec<String> = Vec::new();
    let mut cols = Vec::new();
    for (i, t) in rec.iter().enumerate() {
        let t = dialect.trim(t);
        let mut name = if t.is_empty() {
            format!("_col.{}", i + 1)
        } else {
            uritemplate::encode_name(t)
        };
        if names.contains(&name) {
            let mut k = 2;
            while names.contains(&format!("{name}_{k}")) {
                k += 1;
            }
            name = format!("{name}_{k}");
        }
        let mut c = serde_json::json!({
            "name": name,
            "titles": t,
            "datatype": "string",
            "propertyUrl": format!("{ns}{name}"),
        });
        if key.is_some_and(|k| k == t || k == name) {
            c["required"] = true.into();
        }
        names.push(name);
        cols.push(c);
    }
    let about = match key {
        Some(k) => {
            let name = names
                .iter()
                .zip(rec.iter())
                .find(|(n, t)| *n == k || dialect.trim(t) == k)
                .map(|(n, _)| n.clone())
                .ok_or_else(|| {
                    Error::invalid(format!("{}: there is no column {k:?}", opts.name))
                })?;
            format!("{ns}{{{name}}}")
        }
        None => format!("{ns}row={{_sourceRow}}"),
    };
    let mut m = serde_json::json!({
        "@context": csvw::CSVW_CONTEXT,
        "tableSchema": { "aboutUrl": about, "columns": cols },
    });
    if let Some(u) = &opts.file_url {
        m["url"] = u.clone().into();
    }
    if opts.tsv {
        m["dialect"] = serde_json::json!({ "delimiter": "\t", "quoteChar": null });
    }
    Ok(m)
}

// ------------------------------------------------------------ rows for mappings ----

/// The column titles of a table file, read with its dialect (for `sparkles map check`).
pub fn header(
    path: &Path,
    tsv: bool,
    dialect: &csvw::DialectDesc,
    name: &str,
) -> Result<Vec<String>> {
    let input = open(path, None)?;
    Ok(RowReader::new(input, tsv, dialect, name, &Limits::default())?.header)
}

/// The records of a table after its dialect's skipped rows, header and skipped columns,
/// for the CSV sources of RML mappings (spec F19 §4.1). It reads with the same reader,
/// dialects, record limit and BOM rule as [`convert`].
pub(crate) struct RowReader<R: Read> {
    recs: Records<R>,
    dialect: Dialect,
    rec: csv::StringRecord,
    /// the column titles, from the first header row
    pub header: Vec<String>,
    name: String,
}

impl<R: Read> RowReader<R> {
    /// Open a table: read its skipped rows and header.
    pub(crate) fn new(
        input: R,
        tsv: bool,
        dialect: &csvw::DialectDesc,
        name: &str,
        limits: &Limits,
    ) -> Result<RowReader<R>> {
        let d = Dialect::new(tsv, dialect);
        let mut o = Options::new(Mapping::Default { key: None }, name);
        o.limits = limits.clone();
        let mut recs = Records::new(input, &d, &o);
        let mut rec = csv::StringRecord::new();
        for _ in 0..d.skip_rows {
            if recs.next(&mut rec)?.is_none() {
                break;
            }
        }
        let mut header: Vec<String> = Vec::new();
        for h in 0..d.header_rows {
            if recs.next(&mut rec)?.is_none() {
                break;
            }
            if h == 0 {
                header = rec
                    .iter()
                    .skip(d.skip_columns)
                    .map(|f| d.trim(f).to_string())
                    .collect();
            }
        }
        if header.len() > limits.max_columns {
            return Err(Error::invalid(format!(
                "{name}: the table has {} columns, more than the limit of {}",
                header.len(),
                limits.max_columns
            )));
        }
        Ok(RowReader {
            recs,
            dialect: d,
            rec,
            header,
            name: name.to_string(),
        })
    }

    /// Move to the next data row and return its source row, or `None` at the end. A
    /// row whose width differs from the header's fails.
    pub(crate) fn next(&mut self) -> Result<Option<u64>> {
        loop {
            let Some((source_row, line)) = self.recs.next(&mut self.rec)? else {
                return Ok(None);
            };
            if self.dialect.skip_blank_rows
                && self.rec.iter().all(|f| self.dialect.trim(f).is_empty())
            {
                continue;
            }
            let n = self.rec.len().saturating_sub(self.dialect.skip_columns);
            if !self.header.is_empty() && n != self.header.len() {
                return Err(Error::invalid(format!(
                    "{}: row {source_row}{} has {n} cells and the table has {} columns",
                    self.name,
                    line_note(source_row, Some(line)),
                    self.header.len()
                )));
            }
            return Ok(Some(source_row));
        }
    }

    /// Cell `i` of the current row, trimmed by the dialect.
    pub(crate) fn field(&self, i: usize) -> Option<&str> {
        self.rec
            .get(i + self.dialect.skip_columns)
            .map(|f| self.dialect.trim(f))
    }
}

/// The columns of a CSVW table description, for parsing the cells of an RML CSV source
/// by their datatypes and null values (spec F19 §3.5).
pub(crate) struct TypedColumns {
    columns: Vec<Column>,
}

impl TypedColumns {
    /// The columns of `desc` for a table whose header is `header`.
    pub(crate) fn new(
        desc: &TableDesc,
        header: &[String],
    ) -> std::result::Result<TypedColumns, String> {
        let titles: Vec<Vec<String>> = header.iter().map(|h| vec![h.clone()]).collect();
        let mut warnings = Vec::new();
        let columns = columns(
            desc,
            &titles,
            header.len(),
            !header.is_empty(),
            false,
            false,
            &mut warnings,
        )?;
        Ok(TypedColumns {
            columns: columns.into_iter().filter(|c| !c.is_virtual).collect(),
        })
    }

    /// The literals of cell `i` with raw value `raw`: none for a null, several for a
    /// list.
    pub(crate) fn cell(&self, i: usize, raw: &str) -> std::result::Result<Vec<Literal>, String> {
        let Some(c) = self.columns.get(i) else {
            return Ok(if raw.is_empty() {
                Vec::new()
            } else {
                vec![Literal::new_simple_literal(raw)]
            });
        };
        Ok(match c.parse(raw, false)?.0 {
            Cell::Null => Vec::new(),
            Cell::One(lex) | Cell::Bad(lex) => vec![c.datatype.literal(lex, c.lang.as_deref())],
            Cell::List(items, _, _) => items
                .into_iter()
                .map(|lex| c.datatype.literal(lex, c.lang.as_deref()))
                .collect(),
        })
    }
}

#[cfg(test)]
mod post_eof_control_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct CancelAtEofReader {
        data: std::io::Cursor<Vec<u8>>,
        cancel: Arc<AtomicBool>,
    }

    impl Read for CancelAtEofReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.data.read(buf)?;
            if n == 0 {
                self.cancel.store(true, Ordering::SeqCst);
            }
            Ok(n)
        }
    }

    #[test]
    fn post_eof_template_batch_observes_check_cancellation() {
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let csv = b"id,name\n1,Alice\n2,Bob\n".to_vec();
        let reader = CancelAtEofReader {
            data: std::io::Cursor::new(csv),
            cancel,
        };
        let tmpl = Arc::new(
            Template::parse(
                "CONSTRUCT { ?s <http://ex.org/name> ?name } WHERE { BIND(IRI(CONCAT(\"http://ex.org/\", ?id)) AS ?s) }",
                None,
            )
            .unwrap(),
        );
        let mut opts = Options::new(
            Mapping::Template {
                template: tmpl,
                metadata: None,
            },
            "test.csv",
        );
        opts.check = Some(Arc::new(move || {
            if flag.load(Ordering::SeqCst) {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        }));
        let err = to_ntriples_file(reader, &opts, None).unwrap_err();
        assert!(
            matches!(err, Error::Cancelled),
            "expected Cancelled, got {err:?}"
        );
    }

    #[test]
    fn with_controls_preserves_absolute_deadline_without_relative_timeout() {
        let tmpl = Arc::new(
            Template::parse(
                "CONSTRUCT { ?s <http://ex.org/name> ?name } WHERE { BIND(IRI(CONCAT(\"http://ex.org/\", ?id)) AS ?s) }",
                None,
            )
            .unwrap(),
        );
        let mut opts = Options::new(
            Mapping::Template {
                template: tmpl,
                metadata: None,
            },
            "controls.csv",
        );
        // Pre-seed a stale relative timeout to prove with_controls clears it in favour of the
        // absolute deadline.
        opts.query.timeout = Some(std::time::Duration::from_secs(30));

        let cancel = Arc::new(AtomicBool::new(false));
        let extra_flag = Arc::new(AtomicBool::new(false));
        let token = sparkles_core::task::Cancellation::from_flags([extra_flag.clone()]);
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = calls.clone();

        opts.with_controls(
            Some(cancel.clone()),
            Some(token),
            Some(deadline),
            move || {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        );

        assert_eq!(opts.query.deadline, Some(deadline));
        assert!(opts.query.timeout.is_none());
        assert!(Arc::ptr_eq(opts.query.cancel.as_ref().unwrap(), &cancel));
        assert!(opts.query.cancellation.as_ref().unwrap().check().is_ok());
        extra_flag.store(true, Ordering::SeqCst);
        assert!(opts.query.cancellation.as_ref().unwrap().check().is_err());
        (opts.check.as_ref().unwrap())().unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn post_eof_template_query_honours_absolute_deadline() {
        // Expensive VALUES cross-join template so evaluation crosses the original
        // absolute deadline even after reading finishes and the pre-batch check passes.
        let mut csv = String::from("id,name\n");
        for i in 0..400 {
            csv.push_str(&format!("{i},row{i}\n"));
        }
        let tmpl = Arc::new(
            Template::parse(
                "CONSTRUCT { ?s <http://ex.org/v> ?out } WHERE {
                    VALUES ?a { 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 }
                    VALUES ?b { 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 }
                    VALUES ?c { 1 2 3 4 5 6 7 8 9 10 }
                    BIND(IRI(CONCAT(\"http://ex.org/\", ?id)) AS ?s)
                    BIND(CONCAT(?name, \"-\", STR(?a), \"-\", STR(?b), \"-\", STR(?c)) AS ?out)
                }",
                None,
            )
            .unwrap(),
        );
        let mut opts = Options::new(
            Mapping::Template {
                template: tmpl,
                metadata: None,
            },
            "slow.csv",
        );

        let eof_seen = Arc::new(AtomicBool::new(false));
        let reader = CancelAtEofReader {
            data: std::io::Cursor::new(csv.into_bytes()),
            cancel: eof_seen.clone(),
        };

        // Give reading + pre-batch check ample headroom (80ms) while keeping opts.check
        // infallible so the ONLY source of Error::Timeout is opts.query.deadline inside
        // template query evaluation itself.
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(80);
        let pre_batch_before_deadline = Arc::new(AtomicBool::new(false));
        let pre_batch_flag = pre_batch_before_deadline.clone();
        let eof_for_check = eof_seen.clone();
        opts.query.timeout = None;
        opts.query.deadline = Some(deadline);
        opts.check = Some(Arc::new(move || {
            if eof_for_check.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                pre_batch_flag.store(true, Ordering::SeqCst);
            }
            Ok(())
        }));

        let err = to_ntriples_file(reader, &opts, None).unwrap_err();
        assert!(
            matches!(err, Error::Timeout),
            "expected Timeout from absolute deadline during template evaluation, got {err:?}"
        );
        assert!(
            eof_seen.load(Ordering::SeqCst),
            "expected CSV input to be fully read before template evaluation"
        );
        assert!(
            pre_batch_before_deadline.load(Ordering::SeqCst),
            "expected pre-batch check to pass after EOF and before the deadline expired"
        );
    }

    #[test]
    fn post_eof_self_referencing_fk_finish_cancels_inside_pending_loop() {
        let meta_json = r#"{
            "@context": "http://www.w3.org/ns/csvw",
            "tables": [{
                "url": "nodes.csv",
                "tableSchema": {
                    "columns": [
                        {"name": "id", "datatype": "string"},
                        {"name": "parent", "datatype": "string"}
                    ],
                    "primaryKey": "id",
                    "foreignKeys": [{
                        "columnReference": "parent",
                        "reference": {"resource": "nodes.csv", "columnReference": "id"}
                    }]
                }
            }]
        }"#;
        let meta =
            Arc::new(csvw::parse(meta_json, Some("file:///nodes.csv-metadata.json")).unwrap());
        let reg = Arc::new(KeyRegistry::default());
        let desc = &meta.tables[0];
        let mut warnings = Vec::new();
        let cols = columns(
            desc,
            &[vec!["id".into()], vec!["parent".into()]],
            2,
            true,
            false,
            false,
            &mut warnings,
        )
        .unwrap();
        let table = Table {
            lenient: false,
            columns: cols,
            url: None,
            index: 0,
            skip_columns: 0,
        };
        let mut kc = KeyCheck::new(reg.clone(), &meta, 0, desc, &table.columns).unwrap();
        // Stage 2,500 self-referencing rows (pending entries: 2,500).
        // Inside KeyCheck::finish:
        //   call 0 = pre-loop check
        //   call 1 = pending entry 1,024
        //   call 2 = pending entry 2,048  <-- cancel here!
        //   call 3 = post-loop check
        // Without the pending-loop checkpoint, only 2 checks (pre-loop & post-loop) ever
        // run, so cancelling on call 2 would never trigger and finish would return Ok.
        for i in 0..2500u64 {
            let parent = if i == 0 { 0 } else { i - 1 };
            let cells = vec![Cell::One(format!("n{i}")), Cell::One(format!("n{parent}"))];
            let r = RowCtx {
                cells: &cells,
                row: i + 1,
                source_row: i + 1,
                line: i + 2,
            };
            let mut violations = Vec::new();
            kc.row(&table, &r, &mut violations).unwrap();
            assert!(violations.is_empty());
        }
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = calls.clone();
        let check = move || -> Result<()> {
            let n = calls_ref.fetch_add(1, Ordering::SeqCst);
            if n == 2 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        };
        let err = kc.finish(1, Some(&check)).unwrap_err();
        assert!(
            matches!(err, Error::Cancelled),
            "expected Cancelled inside pending FK loop, got {err:?}"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert!(
            reg.sets.lock().is_empty(),
            "cancelled KeyCheck::finish must not publish key sets to KeyRegistry"
        );
    }
}

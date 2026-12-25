//! Budgeted Arrow frames of SELECT results. Only the detached byte owners cross the C
//! stream boundary. They retain neither a query nor a read snapshot.
//!
//! An Arrow stream has one schema, which its reader asks for before the first batch, so
//! the typed encoding reads the remaining rows once to choose each column's type. The
//! result already holds every row as ids, and most cells are classified from the id
//! alone. Only literals that are not inline are decoded for it, a page at a time.
//!
//! A column gets a native type only when every bound cell has the same datatype and a
//! value that the type holds exactly. Every other column holds RDF terms in N-Triples
//! syntax, so no cell loses its kind, datatype or language tag without a trace.
use super::{BATCH, EngineResult, POLL_ROWS, PyQuerySolutions, SolRows, SolState};
use crate::errors::invalid;
use oxrdf::{Literal, Term};
use oxsdatatypes::{Date, DateTime, Decimal, Double, Float, TimezoneOffset};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use sparkles::id::{Id, Tag, unpack_date_time, unpack_decimal};
use sparkles::sparql::QueryResult;
use sparkles::sparql::ctx::TermKind;
use sparkles::sparql::depth::with_stack;
use sparkles::sparql::output::{DetachedReservation, OutputBudget, OutputReservation, term_depth};
use sparkles::{Error, Result};
use std::fmt::{self, Write};
use std::sync::Mutex;

const FRAME_BYTES: usize = 4 << 20;
const CHECK_INTERVAL: usize = 16 << 10;
/// The alignment that Arrow recommends for the start of every buffer.
const ALIGN: usize = 64;
/// The most buffers of a column: validity, indices, dictionary offsets and dictionary text.
const MAX_BUFFERS: usize = 4;
/// The bytes of a time zone such as `+02:00`.
const ZONE_BYTES: usize = 6;
/// The metadata entries of a field.
const MAX_METADATA: usize = 3;
/// The most bytes of a [`PyField`] and what it owns, apart from the column's name.
const METADATA_BYTES: usize =
    size_of::<PyField>() + MAX_METADATA * size_of::<(&str, &str)>() + ZONE_BYTES;

fn overflow() -> Error {
    Error::invalid("Arrow output size overflow")
}

fn add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b)
        .filter(|&n| n <= isize::MAX as usize)
        .ok_or_else(overflow)
}

fn mul(a: usize, b: usize) -> Result<usize> {
    a.checked_mul(b).ok_or_else(overflow)
}

// ----------------------------------------------------------------------- schema ----

/// How the values of a result become columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Encoding {
    /// Native columns where they are exact, and dictionaries of IRIs and terms.
    Typed,
    /// Every column as large strings in N-Triples syntax.
    NTriples,
}

/// The Arrow representation of a column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// No bound cell.
    Unbound,
    Bool,
    Int,
    Float,
    Double,
    Decimal,
    Date,
    /// Microseconds, with the UTC offset in minutes that every cell has.
    DateTime(Option<i16>),
    /// Lexical forms of `xsd:string`.
    String,
    /// Dictionary-encoded IRIs without angle brackets.
    Iri,
    /// Dictionary-encoded terms in N-Triples syntax.
    Term,
    /// Large strings in N-Triples syntax.
    Text,
}

/// The buffers that hold a column's cells after its validity bitmap.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Layout {
    Empty,
    Bits,
    Fixed(usize),
    Utf8,
    LargeUtf8,
    Dictionary,
}

impl Kind {
    fn layout(self) -> Layout {
        match self {
            Kind::Unbound => Layout::Empty,
            Kind::Bool => Layout::Bits,
            Kind::Float | Kind::Date => Layout::Fixed(4),
            Kind::Int | Kind::Double | Kind::DateTime(_) => Layout::Fixed(8),
            Kind::Decimal => Layout::Fixed(16),
            Kind::String => Layout::Utf8,
            Kind::Iri | Kind::Term => Layout::Dictionary,
            Kind::Text => Layout::LargeUtf8,
        }
    }

    /// Whether the cells are read from inline ids without decoding their terms.
    fn reads_inline(self) -> bool {
        matches!(
            self.layout(),
            Layout::Empty | Layout::Bits | Layout::Fixed(_)
        )
    }

    /// The type name that `sparkles._arrow` maps to a pyarrow type.
    fn name(self) -> &'static str {
        match self {
            Kind::Unbound => "null",
            Kind::Bool => "bool",
            Kind::Int => "int64",
            Kind::Float => "float32",
            Kind::Double => "float64",
            Kind::Decimal => "decimal",
            Kind::Date => "date32",
            Kind::DateTime(_) => "timestamp",
            Kind::String => "utf8",
            Kind::Iri | Kind::Term => "dictionary",
            Kind::Text => "large_utf8",
        }
    }

    /// The Arrow time zone of a timestamp column.
    fn zone(self) -> Option<String> {
        let Kind::DateTime(Some(offset)) = self else {
            return None;
        };
        if offset == 0 {
            return Some("UTC".into());
        }
        let sign = if offset < 0 { '-' } else { '+' };
        let minutes = offset.unsigned_abs();
        let mut zone = String::with_capacity(ZONE_BYTES);
        write!(zone, "{sign}{:02}:{:02}", minutes / 60, minutes % 60).ok()?;
        Some(zone)
    }
}

/// A column's representation, and what it leaves out of the terms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Field {
    kind: Kind,
    /// the datatype that every cell of a literal column has
    datatype: Option<&'static str>,
    /// whether every lexical form is the one its value is written in, so that the terms
    /// can be made again from the column
    canonical: bool,
}

impl Field {
    const UNBOUND: Field = Field::of(Kind::Unbound);
    const TERM: Field = Field::of(Kind::Term);

    const fn of(kind: Kind) -> Field {
        Field {
            kind,
            datatype: None,
            canonical: true,
        }
    }

    /// The representation that holds the cells of both.
    fn merge(self, other: Field) -> Field {
        if self.kind == Kind::Unbound {
            other
        } else if (self.kind, self.datatype) == (other.kind, other.datatype) {
            Field {
                canonical: self.canonical && other.canonical,
                ..self
            }
        } else {
            Field::TERM
        }
    }
}

// ----------------------------------------------------------------------- values ----

/// A native value. Text columns read their terms and have none.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Scalar {
    Text,
    Bool(bool),
    Int(i64),
    Float(f32),
    Double(f64),
    /// in units of 10^-18
    Decimal(i128),
    /// since 1970-01-01
    Days(i32),
    /// since 1970-01-01T00:00:00, in UTC when the column has an offset
    Micros(i64),
}

macro_rules! xsd {
    ($name:literal) => {
        concat!("http://www.w3.org/2001/XMLSchema#", $name)
    };
}

/// The datatypes that map to `Int64`. A value past its range keeps the column as terms.
const INTEGERS: [&str; 13] = [
    xsd!("integer"),
    xsd!("long"),
    xsd!("int"),
    xsd!("short"),
    xsd!("byte"),
    xsd!("nonNegativeInteger"),
    xsd!("positiveInteger"),
    xsd!("nonPositiveInteger"),
    xsd!("negativeInteger"),
    xsd!("unsignedLong"),
    xsd!("unsignedInt"),
    xsd!("unsignedShort"),
    xsd!("unsignedByte"),
];

/// Decimal128 holds 38 digits, one fewer than the widest engine decimal.
const DECIMAL_LIMIT: u128 = 10u128.pow(38);

fn decimal(value: Decimal) -> Option<Scalar> {
    let units = i128::from_be_bytes(value.to_be_bytes());
    (units.unsigned_abs() < DECIMAL_LIMIT).then_some(Scalar::Decimal(units))
}

/// Days from 1970-01-01 in the proleptic Gregorian calendar, whose years repeat every
/// 400 (146,097 days). Years start in March here, so that a leap day comes last.
fn days(year: i64, month: u8, day: u8) -> i64 {
    let (month, day) = (i64::from(month), i64::from(day));
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year.rem_euclid(400);
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468
}

fn minutes(offset: TimezoneOffset) -> i16 {
    i16::from_be_bytes(offset.to_be_bytes())
}

/// `None` for a fraction of a second finer than a microsecond, or a time past the range.
fn date_time(value: DateTime) -> Option<(Kind, Scalar)> {
    // decimals are in units of 10^-18
    const UNITS_PER_MICRO: i128 = 1_000_000_000_000;
    let seconds = i128::from_be_bytes(value.second().to_be_bytes());
    if seconds % UNITS_PER_MICRO != 0 {
        return None;
    }
    let offset = value.timezone_offset().map(minutes);
    let whole = i128::from(days(value.year(), value.month(), value.day())) * 1440
        + i128::from(value.hour()) * 60
        + i128::from(value.minute())
        - i128::from(offset.unwrap_or(0));
    let micros = whole * 60_000_000 + seconds / UNITS_PER_MICRO;
    Some((
        Kind::DateTime(offset),
        Scalar::Micros(i64::try_from(micros).ok()?),
    ))
}

/// Date32 has no time zone, so a date with one has no native value.
fn date(value: Date) -> Option<Scalar> {
    if value.timezone_offset().is_some() {
        return None;
    }
    let days = days(value.year(), value.month(), value.day());
    Some(Scalar::Days(i32::try_from(days).ok()?))
}

/// The native value of a literal and the column it fits, `None` when it stays a term: a
/// language tag, another datatype, or a value that is invalid or out of range.
fn literal(l: &Literal) -> Option<(Field, Scalar)> {
    if l.language().is_some() {
        return None;
    }
    let datatype = l.datatype().as_str();
    if datatype == xsd!("string") {
        let field = Field {
            datatype: Some(xsd!("string")),
            ..Field::of(Kind::String)
        };
        return Some((field, Scalar::Text));
    }
    let integer = INTEGERS.iter().find(|&&i| i == datatype).copied();
    let known = integer.or(match datatype {
        xsd!("boolean") => Some(xsd!("boolean")),
        xsd!("float") => Some(xsd!("float")),
        xsd!("double") => Some(xsd!("double")),
        xsd!("decimal") => Some(xsd!("decimal")),
        xsd!("date") => Some(xsd!("date")),
        xsd!("dateTime") => Some(xsd!("dateTime")),
        xsd!("dateTimeStamp") => Some(xsd!("dateTimeStamp")),
        _ => None,
    })?;
    // checks the lexical form and the range of the datatype
    if !sparkles::xsd::is_valid(l) {
        return None;
    }
    let lex = l.value().trim_matches([' ', '\t', '\n', '\r']);
    let is = |canonical: &dyn fmt::Display| canonical.to_string() == l.value();
    let (kind, scalar, canonical) = if integer.is_some() {
        let v: i64 = lex.parse().ok()?;
        (Kind::Int, Scalar::Int(v), is(&v))
    } else {
        match known {
            xsd!("boolean") => {
                let v = matches!(lex, "true" | "1");
                (Kind::Bool, Scalar::Bool(v), is(&v))
            }
            xsd!("float") => {
                let v: Float = lex.parse().ok()?;
                (Kind::Float, Scalar::Float(v.into()), is(&v))
            }
            xsd!("double") => {
                let v: Double = lex.parse().ok()?;
                (Kind::Double, Scalar::Double(v.into()), is(&v))
            }
            xsd!("decimal") => {
                let v: Decimal = lex.parse().ok()?;
                (Kind::Decimal, decimal(v)?, is(&v))
            }
            xsd!("date") => {
                let v: Date = lex.parse().ok()?;
                (Kind::Date, date(v)?, is(&v))
            }
            _ => {
                let v: DateTime = lex.parse().ok()?;
                let (kind, scalar) = date_time(v)?;
                (kind, scalar, is(&v))
            }
        }
    };
    let field = Field {
        kind,
        datatype: Some(known),
        canonical,
    };
    Some((field, scalar))
}

/// The native value of an inline id, read without making its term. Inline ids hold only
/// canonical lexical forms. `None` when the value stays a term.
fn inline(id: Id) -> Option<(Field, Scalar)> {
    let (kind, datatype, scalar) = match id.tag() {
        Tag::Bool => (Kind::Bool, xsd!("boolean"), Scalar::Bool(id.as_bool())),
        Tag::Int => (Kind::Int, xsd!("integer"), Scalar::Int(id.as_i64())),
        Tag::Double => (Kind::Double, xsd!("double"), Scalar::Double(id.as_f64())),
        Tag::Decimal => (
            Kind::Decimal,
            xsd!("decimal"),
            decimal(unpack_decimal(id.payload()))?,
        ),
        Tag::Date => {
            let v = unpack_date_time(id.payload(), true).parse().ok()?;
            (Kind::Date, xsd!("date"), date(v)?)
        }
        Tag::DateTime => {
            let v = unpack_date_time(id.payload(), false).parse().ok()?;
            let (kind, scalar) = date_time(v)?;
            (kind, xsd!("dateTime"), scalar)
        }
        _ => return None,
    };
    let field = Field {
        datatype: Some(datatype),
        ..Field::of(kind)
    };
    Some((field, scalar))
}

/// The representation of a column's cells. The page of ids is admitted by the caller.
fn classify(
    result: &QueryResult,
    column: &[Id],
    page: &mut Vec<Id>,
    budget: &OutputBudget,
) -> Result<Field> {
    let mut field = Field::UNBOUND;
    for ids in column.chunks(BATCH) {
        budget.check()?;
        page.clear();
        for &id in ids {
            let next = match result.term_kind(id) {
                TermKind::None => continue,
                TermKind::Iri => Field::of(Kind::Iri),
                TermKind::BNode | TermKind::Triple => Field::TERM,
                TermKind::Literal if id.is_inline() => inline(id).map_or(Field::TERM, |v| v.0),
                TermKind::Literal => {
                    page.push(id);
                    continue;
                }
            };
            field = field.merge(next);
            if field.kind == Kind::Term {
                return Ok(field);
            }
        }
        page.sort_unstable();
        page.dedup();
        if page.is_empty() {
            continue;
        }
        let decoded = result.decode_ids(page)?;
        for row in 0..decoded.len() {
            if row % POLL_ROWS == 0 {
                budget.check()?;
            }
            let Some(Term::Literal(l)) = &decoded.row(row)?.values()[0] else {
                continue;
            };
            field = field.merge(literal(l).map_or(Field::TERM, |v| v.0));
            if field.kind == Kind::Term {
                return Ok(field);
            }
        }
    }
    Ok(field)
}

/// The schema of an export. Its vectors grow with the projection even when the result has
/// no rows, so each is admitted before it is allocated and holds its credit until it is
/// freed.
struct Schema {
    fields: Vec<Field>,
    /// the columns whose inline ids are read without decoding them
    inline: Vec<bool>,
    /// the fields as `sparkles._arrow` takes them, freed once the schema is built there
    metadata: Vec<PyField>,
    metadata_credit: OutputReservation,
    /// the credit of `fields` and `inline`, which the stream keeps
    credit: OutputReservation,
}

/// The schema over the rows not yet handed out, `None` once they were consumed.
fn schema(st: &SolState, names: &[String], encoding: Encoding) -> Result<Option<Schema>> {
    let Some(result) = &st.result else {
        return Ok(None);
    };
    let budget = result.output_budget();
    let table = result.table();
    let width = table.width();
    let kept = mul(width, size_of::<Field>() + size_of::<bool>())?;
    let credit = budget.reserve(kept as u64)?;
    let mut fields = Vec::with_capacity(width);
    if encoding == Encoding::NTriples {
        fields.resize(width, Field::of(Kind::Text));
    } else {
        let bytes = mul(BATCH, size_of::<Id>())?;
        let _scratch = budget.reserve(bytes as u64)?;
        let mut page = Vec::with_capacity(BATCH);
        // the rows of a batch still being handed out come before `row`
        let pending = st.batch.as_ref().map_or(0, |b| b.rows - st.next);
        for (c, column) in table.columns().enumerate() {
            if c % 256 == 0 {
                budget.check()?;
            }
            let column = &column[st.row - pending..];
            fields.push(classify(result, column, &mut page, &budget)?);
        }
    }
    let mut inline = Vec::with_capacity(width);
    inline.extend(fields.iter().map(|f| f.kind.reads_inline()));

    let mut bytes = mul(width, METADATA_BYTES)?;
    for name in names {
        bytes = add(bytes, name.len())?;
    }
    let metadata_credit = budget.reserve(bytes as u64)?;
    let mut metadata = Vec::with_capacity(width);
    for (name, field) in names.iter().zip(&fields) {
        metadata.push(field_to_py(name, field));
    }
    Ok(Some(Schema {
        fields,
        inline,
        metadata,
        metadata_credit,
        credit,
    }))
}

// ------------------------------------------------------------------------- text ----

/// The counting pass never materializes a string. The second pass cannot
/// write beyond the exact length admitted for this column.
struct Text<'a> {
    budget: &'a OutputBudget,
    bytes: usize,
    output: Option<&'a mut [u8]>,
    failure: Option<Error>,
}

impl Text<'_> {
    fn append(&mut self, s: &str) -> Result<()> {
        for chunk in s.as_bytes().chunks(CHECK_INTERVAL) {
            let end = add(self.bytes, chunk.len())?;
            if self.bytes / CHECK_INTERVAL != end / CHECK_INTERVAL {
                self.budget.check()?;
            }
            if let Some(out) = &mut self.output {
                out.get_mut(self.bytes..end)
                    .ok_or_else(overflow)?
                    .copy_from_slice(chunk);
            }
            self.bytes = end;
        }
        Ok(())
    }

    /// The text of a cell: the IRI or the string itself for a column of one of them, and
    /// N-Triples syntax otherwise.
    fn cell(&mut self, kind: Kind, term: &Term) -> Result<()> {
        match (kind, term) {
            (Kind::Iri, Term::NamedNode(n)) => self.append(n.as_str()),
            (Kind::String, Term::Literal(l)) => self.append(l.value()),
            (Kind::Term | Kind::Text, _) => with_stack(term_depth(term), || write!(self, "{term}"))
                .map_err(|_| self.failure.take().unwrap_or_else(overflow)),
            _ => Err(mismatch()),
        }
    }
}

impl Write for Text<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.append(s).map_err(|e| {
            self.failure = Some(e);
            fmt::Error
        })
    }
}

/// The schema was chosen from the same immutable rows, so a cell always fits its column.
fn mismatch() -> Error {
    Error::invalid("an Arrow cell does not fit the type of its column")
}

// ---------------------------------------------------------------------- columns ----

/// Immutable after construction. Arrow slices share a single foreign buffer
/// whose Python base keeps this allocation and its lease alive together.
#[pyclass(frozen)]
struct Column {
    bytes: Vec<u8>,
    /// the first aligned byte
    base: usize,
    /// the offset from `base` and the length of each buffer
    ranges: [(usize, usize); MAX_BUFFERS],
    count: usize,
    /// the values of the dictionary, whose offsets and text are the last two buffers
    #[pyo3(get)]
    dictionary: usize,
    _credit: DetachedReservation,
}

#[pymethods]
impl Column {
    #[getter]
    fn address(&self) -> usize {
        self.bytes.as_ptr() as usize + self.base
    }

    #[getter]
    fn size(&self) -> usize {
        self.bytes.len() - self.base
    }

    #[getter]
    fn buffers(&self) -> Vec<(usize, usize)> {
        self.ranges[..self.count].to_vec()
    }
}

impl Column {
    /// The buffers to fill before the column is published, empty past its count.
    fn parts(&mut self) -> [&mut [u8]; MAX_BUFFERS] {
        let mut rest = &mut self.bytes[self.base..];
        let mut at = 0;
        self.ranges.map(|(start, len)| {
            // an unused range is (0, 0)
            let gap = start.saturating_sub(at);
            let (part, tail) = std::mem::take(&mut rest)
                .split_at_mut(gap)
                .1
                .split_at_mut(len);
            rest = tail;
            at += gap + len;
            part
        })
    }
}

/// The aligned positions of a column's buffers in one allocation.
#[derive(Default)]
struct Plan {
    ranges: [(usize, usize); MAX_BUFFERS],
    count: usize,
    size: usize,
}

impl Plan {
    fn push(&mut self, bytes: usize) -> Result<()> {
        self.ranges[self.count] = (self.size, bytes);
        self.count += 1;
        self.size = add(self.size, bytes)?
            .checked_next_multiple_of(ALIGN)
            .ok_or_else(overflow)?;
        Ok(())
    }
}

/// The distinct text of a page's terms, by their row in the decoded terms.
struct Scratch {
    /// the bytes of each term in N-Triples syntax and as a bare IRI or string
    lengths: Vec<[Option<usize>; 2]>,
    /// the last column that put each term in its dictionary, and the index it got
    codes: Vec<(usize, i32)>,
}

impl Scratch {
    fn length(&mut self, at: usize, kind: Kind, term: &Term, b: &OutputBudget) -> Result<usize> {
        let form = usize::from(matches!(kind, Kind::Iri | Kind::String));
        if let Some(bytes) = self.lengths[at][form] {
            return Ok(bytes);
        }
        let mut count = Text {
            budget: b,
            bytes: 0,
            output: None,
            failure: None,
        };
        count.cell(kind, term)?;
        self.lengths[at][form] = Some(count.bytes);
        Ok(count.bytes)
    }
}

fn cell_id(rows: &SolRows, r: usize, c: usize) -> Id {
    rows.batch.ids[(rows.start + r) * rows.width() + c]
}

/// The decoded term of a cell, with its row in the page's distinct terms.
fn cell_term(rows: &SolRows, r: usize, c: usize) -> Option<(usize, &Term)> {
    let at = *rows.batch.index.get(&cell_id(rows, r, c))?;
    Some((at, rows.term(r, c)?))
}

/// The bytes of a row's cell apart from its text, rounded up, with dictionary offsets.
fn fixed_bytes(kind: Kind) -> usize {
    1 + match kind.layout() {
        Layout::Empty | Layout::Bits => 1,
        Layout::Fixed(width) => width,
        Layout::Utf8 => 4,
        Layout::LargeUtf8 | Layout::Dictionary => 8,
    }
}

/// The rows of the next frame. Repeated text counts in full, which can only make a frame
/// with a dictionary smaller. A single oversized row is a frame of its own, and is
/// admitted only when it fits the query's remaining memory allowance.
fn frame_rows(
    rows: &SolRows,
    fields: &[Field],
    scratch: &mut Scratch,
    budget: &OutputBudget,
) -> Result<usize> {
    let cells: usize = fields.iter().map(|f| fixed_bytes(f.kind)).sum();
    let padding = mul(fields.len(), (MAX_BUFFERS + 1) * ALIGN)?;
    let mut text = 0;
    for r in 0..rows.len() {
        budget.check()?;
        for (c, field) in fields.iter().enumerate() {
            if c % 256 == 0 {
                budget.check()?;
            }
            if field.kind.reads_inline() {
                continue;
            }
            if let Some((at, term)) = cell_term(rows, r, c) {
                text = add(text, scratch.length(at, field.kind, term, budget)?)?;
            }
        }
        let total = add(add(text, mul(cells, r + 1)?)?, padding)?;
        if r != 0 && total > FRAME_BYTES {
            return Ok(r);
        }
        if total >= FRAME_BYTES {
            return Ok(r + 1);
        }
    }
    Ok(rows.len())
}

fn offset32(bytes: usize) -> Result<[u8; 4]> {
    i32::try_from(bytes).map(i32::to_ne_bytes).map_err(|_| {
        Error::invalid("an Arrow utf8 column cannot hold over 2 GiB; use arrow(\"ntriples\")")
    })
}

fn put(buffer: &mut [u8], row: usize, value: &[u8]) {
    buffer[row * value.len()..(row + 1) * value.len()].copy_from_slice(value);
}

/// An aligned, zeroed and admitted allocation for a column.
fn allocate(plan: Plan, dictionary: usize, budget: &OutputBudget) -> Result<Column> {
    // room to start at an aligned address
    let size = add(plan.size, ALIGN - 1)?;
    let credit = budget.reserve_detached(add(size, size_of::<Column>())? as u64)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(size)
        .map_err(|_| Error::invalid("Arrow allocation failed"))?;
    if bytes.capacity() != size {
        return Err(overflow());
    }
    // the buffer never moves, since it is never grown past its capacity
    let base = (bytes.as_ptr() as usize).wrapping_neg() % ALIGN;
    let end = base + plan.size;
    while bytes.len() < end {
        budget.check()?;
        bytes.resize(end.min(bytes.len().saturating_add(CHECK_INTERVAL)), 0);
    }
    Ok(Column {
        bytes,
        base,
        ranges: plan.ranges,
        count: plan.count,
        dictionary,
        _credit: credit,
    })
}

fn build(
    rows: &SolRows,
    len: usize,
    c: usize,
    kind: Kind,
    scratch: &mut Scratch,
    budget: &OutputBudget,
) -> Result<Column> {
    let layout = kind.layout();
    let mut text = 0;
    let mut distinct = 0;
    if !kind.reads_inline() {
        for r in 0..len {
            let Some((at, term)) = cell_term(rows, r, c) else {
                continue;
            };
            if layout == Layout::Dictionary {
                if scratch.codes[at].0 == c {
                    continue;
                }
                let code = i32::try_from(distinct).map_err(|_| overflow())?;
                scratch.codes[at] = (c, code);
                distinct += 1;
            }
            text = add(text, scratch.length(at, kind, term, budget)?)?;
        }
    }
    let mut plan = Plan::default();
    if layout != Layout::Empty {
        plan.push(len.div_ceil(8))?;
    }
    match layout {
        Layout::Empty => {}
        Layout::Bits => plan.push(len.div_ceil(8))?,
        Layout::Fixed(width) => plan.push(mul(len, width)?)?,
        Layout::Utf8 => {
            offset32(text)?;
            plan.push(mul(add(len, 1)?, 4)?)?;
            plan.push(text)?;
        }
        Layout::LargeUtf8 => {
            plan.push(mul(add(len, 1)?, 8)?)?;
            plan.push(text)?;
        }
        Layout::Dictionary => {
            offset32(text)?;
            plan.push(mul(len, 4)?)?;
            plan.push(mul(add(distinct, 1)?, 4)?)?;
            plan.push(text)?;
        }
    }
    let mut column = allocate(plan, distinct, budget)?;
    if layout == Layout::Empty {
        return Ok(column);
    }
    let [validity, values, third, fourth] = column.parts();
    let (offsets, data) = if layout == Layout::Dictionary {
        (third, fourth)
    } else {
        (fourth, third)
    };
    let mut writer = Text {
        budget,
        bytes: 0,
        output: Some(data),
        failure: None,
    };
    let mut written = 0;
    for r in 0..len {
        if r % 64 == 0 {
            budget.check()?;
        }
        let id = cell_id(rows, r, c);
        let term = cell_term(rows, r, c);
        if kind.reads_inline() {
            let value = if id.is_inline() {
                inline(id)
            } else {
                match term {
                    None => continue,
                    Some((_, Term::Literal(l))) => literal(l),
                    Some(_) => None,
                }
            };
            let (field, scalar) = value.ok_or_else(mismatch)?;
            if field.kind != kind {
                return Err(mismatch());
            }
            match scalar {
                Scalar::Text => return Err(mismatch()),
                Scalar::Bool(v) => values[r / 8] |= u8::from(v) << (r % 8),
                Scalar::Int(v) | Scalar::Micros(v) => put(values, r, &v.to_ne_bytes()),
                Scalar::Float(v) => put(values, r, &v.to_ne_bytes()),
                Scalar::Double(v) => put(values, r, &v.to_ne_bytes()),
                Scalar::Decimal(v) => put(values, r, &v.to_ne_bytes()),
                Scalar::Days(v) => put(values, r, &v.to_ne_bytes()),
            }
        } else if let Some((at, term)) = term {
            if layout == Layout::Dictionary {
                let code = scratch.codes[at].1;
                put(values, r, &code.to_ne_bytes());
                // codes were given in the order of first use
                if code as usize == written {
                    writer.cell(kind, term)?;
                    written += 1;
                    put(offsets, written, &offset32(writer.bytes)?);
                }
            } else {
                writer.cell(kind, term)?;
            }
        }
        if term.is_some() || (kind.reads_inline() && id.is_inline()) {
            validity[r / 8] |= 1 << (r % 8);
        }
        match layout {
            Layout::Utf8 => put(values, r + 1, &offset32(writer.bytes)?),
            Layout::LargeUtf8 => put(values, r + 1, &(writer.bytes as i64).to_ne_bytes()),
            _ => {}
        }
    }
    if !kind.reads_inline() && (writer.bytes != text || written != distinct) {
        return Err(overflow());
    }
    Ok(column)
}

fn frame(rows: &SolRows, fields: &[Field], budget: &OutputBudget) -> Result<(usize, Vec<Column>)> {
    let distinct = rows.batch.decoded.len();
    let workspace = add(
        mul(
            distinct,
            size_of::<[Option<usize>; 2]>() + size_of::<(usize, i32)>(),
        )?,
        mul(fields.len(), size_of::<Column>())?,
    )?;
    let _workspace = budget.reserve(workspace as u64)?;
    let mut scratch = Scratch {
        lengths: vec![[None; 2]; distinct],
        codes: vec![(usize::MAX, 0); distinct],
    };
    let len = frame_rows(rows, fields, &mut scratch, budget)?;
    let mut columns = Vec::with_capacity(fields.len());
    for (c, field) in fields.iter().enumerate() {
        budget.check()?;
        columns.push(build(rows, len, c, field.kind, &mut scratch, budget)?);
    }
    budget.check()?;
    Ok((len, columns))
}

// ----------------------------------------------------------------------- stream ----

#[pyclass]
struct ArrowSource {
    source: PyQuerySolutions,
    pending: Option<SolRows>,
    fields: Vec<Field>,
    budget: OutputBudget,
    /// the credit of `fields` and of the source's inline columns
    _schema: OutputReservation,
}

#[pymethods]
impl ArrowSource {
    fn pull(&mut self, py: Python<'_>) -> PyResult<Option<(usize, Vec<Column>)>> {
        if self.pending.is_none() {
            self.pending = self.source.take_batch(py)?;
        }
        let Some(rows) = self.pending.as_mut() else {
            return Ok(None);
        };
        let result = py
            .detach(|| frame(rows, &self.fields, &self.budget))
            .py(py)?;
        rows.start += result.0;
        if rows.len() == 0 {
            self.pending = None;
        }
        Ok(Some(result))
    }
}

/// A field for `sparkles._arrow`: name, type name, time zone and metadata.
type PyField = (
    String,
    &'static str,
    Option<String>,
    Vec<(&'static str, &'static str)>,
);

fn field_to_py(name: &str, field: &Field) -> PyField {
    let term = match field.kind {
        Kind::Unbound => Some("unbound"),
        Kind::Iri => Some("iri"),
        Kind::Term => Some("term"),
        // the N-Triples encoding has a plain schema
        Kind::Text => None,
        _ => Some("literal"),
    };
    let mut metadata = Vec::with_capacity(MAX_METADATA);
    metadata.extend(term.map(|t| ("sparkles.term", t)));
    if let Some(datatype) = field.datatype {
        metadata.push(("sparkles.datatype", datatype));
        let lexical = if field.canonical {
            "canonical"
        } else {
            "normalized"
        };
        metadata.push(("sparkles.lexical", lexical));
    }
    (
        name.to_owned(),
        field.kind.name(),
        field.kind.zone(),
        metadata,
    )
}

/// Move the remaining solutions into an Arrow C stream capsule. A refused or cancelled
/// schema pass leaves the solutions with their iterator.
pub(super) fn stream<'py>(
    solutions: &PyQuerySolutions,
    py: Python<'py>,
    encoding: Encoding,
    requested_schema: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    py.import("pyarrow")?; // Fail before transferring the source.
    let module = py.import("sparkles._arrow")?;
    // Only the stream's reader can advance the result after this.
    let taken = py
        .detach(|| {
            let mut st = solutions.state.lock().unwrap();
            let Some(schema) = schema(&st, solutions.vars.names(), encoding)? else {
                return Ok(None);
            };
            let budget = st.result.as_ref().unwrap().output_budget();
            // the last refusal that leaves the solutions with their iterator
            budget.check()?;
            let state = SolState {
                result: st.result.take(),
                row: st.row,
                batch: st.batch.take(),
                next: st.next,
                cache: st.cache.clone(),
                inline: schema.inline,
            };
            let source = ArrowSource {
                source: PyQuerySolutions {
                    vars: solutions.vars.clone(),
                    state: Mutex::new(state),
                },
                pending: None,
                fields: schema.fields,
                budget,
                _schema: schema.credit,
            };
            Ok(Some((source, schema.metadata, schema.metadata_credit)))
        })
        .py(py)?;
    let Some((source, fields, _credit)) = taken else {
        return Err(invalid(py, "the solutions were already consumed"));
    };
    module
        .getattr("stream")?
        .call1((source, fields, requested_schema))
}

/// The remaining solutions of a SELECT query as an Arrow stream producer in one encoding.
#[pyclass(module = "sparkles", frozen)]
pub(crate) struct ArrowSolutions {
    solutions: Py<PyQuerySolutions>,
    encoding: Encoding,
}

impl ArrowSolutions {
    pub(super) fn new(solutions: Py<PyQuerySolutions>, encoding: &str) -> PyResult<Self> {
        let encoding = match encoding {
            "typed" => Encoding::Typed,
            "ntriples" => Encoding::NTriples,
            _ => {
                return Err(PyValueError::new_err(format!(
                    "unknown Arrow encoding {encoding:?}: use typed or ntriples"
                )));
            }
        };
        Ok(ArrowSolutions {
            solutions,
            encoding,
        })
    }
}

#[pymethods]
impl ArrowSolutions {
    #[pyo3(signature = (requested_schema=None))]
    fn __arrow_c_stream__<'py>(
        &self,
        py: Python<'py>,
        requested_schema: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let solutions = self.solutions.bind(py).borrow();
        stream(&solutions, py, self.encoding, requested_schema)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxrdf::NamedNode;

    const XSD: &str = "http://www.w3.org/2001/XMLSchema#";

    fn typed(value: &str, datatype: &str) -> Literal {
        Literal::new_typed_literal(value, NamedNode::new_unchecked(format!("{XSD}{datatype}")))
    }

    fn scalar(value: &str, datatype: &str) -> Option<(Kind, Scalar, bool)> {
        literal(&typed(value, datatype)).map(|(f, s)| {
            assert_eq!(f.datatype, Some(format!("{XSD}{datatype}").as_str()));
            (f.kind, s, f.canonical)
        })
    }

    #[test]
    fn numbers_keep_their_value_and_report_their_lexical_form() {
        let int = |v, canonical| Some((Kind::Int, Scalar::Int(v), canonical));
        assert_eq!(scalar("42", "integer"), int(42, true));
        assert_eq!(scalar("+042", "integer"), int(42, false));
        assert_eq!(scalar(" 42\n", "integer"), int(42, false));
        assert_eq!(scalar(&i64::MIN.to_string(), "long"), int(i64::MIN, true));
        assert_eq!(scalar("9223372036854775808", "integer"), None);
        assert_eq!(scalar("9223372036854775808", "unsignedLong"), None);
        assert_eq!(scalar("255", "unsignedByte"), int(255, true));
        // ill-typed literals have no value
        assert_eq!(scalar("256", "unsignedByte"), None);
        assert_eq!(scalar("four", "integer"), None);
        assert_eq!(scalar("inf", "double"), None);
        assert_eq!(
            scalar("1.5e3", "double"),
            Some((Kind::Double, Scalar::Double(1500.0), false))
        );
        assert_eq!(
            scalar("-INF", "float"),
            Some((Kind::Float, Scalar::Float(f32::NEG_INFINITY), true))
        );
        let (_, zero, canonical) = scalar("-0", "double").unwrap();
        assert!(matches!(zero, Scalar::Double(v) if v == 0.0 && v.is_sign_negative()));
        assert!(canonical);
        assert_eq!(
            scalar("1.50", "decimal"),
            Some((Kind::Decimal, Scalar::Decimal(15 * 10i128.pow(17)), false))
        );
        // 19 fractional digits, and 39 digits in all
        assert_eq!(scalar("0.1234567890123456789", "decimal"), None);
        assert_eq!(scalar("100000000000000000000", "decimal"), None);
        assert_eq!(
            scalar("99999999999999999999", "decimal").unwrap().0,
            Kind::Decimal
        );
        assert_eq!(
            scalar("1", "boolean"),
            Some((Kind::Bool, Scalar::Bool(true), false))
        );
    }

    #[test]
    fn days_follow_the_proleptic_gregorian_calendar() {
        assert_eq!(days(1970, 1, 1), 0);
        assert_eq!(days(1969, 12, 31), -1);
        assert_eq!(days(2000, 2, 29), 11_016);
        assert_eq!(days(2000, 3, 1), 11_017);
        assert_eq!(days(1, 1, 1), -719_162);
        assert_eq!(days(0, 3, 1), -719_468);
        assert_eq!(days(-1, 12, 31), days(0, 1, 1) - 1);
        // every day follows the one before it across a whole era
        let mut next = days(1600, 1, 1);
        for year in 1600..2001 {
            let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
            let february = if leap { 29 } else { 28 };
            for (m, n) in [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
                .into_iter()
                .enumerate()
            {
                for day in 1..=n {
                    assert_eq!(days(year, m as u8 + 1, day), next);
                    next += 1;
                }
            }
        }
    }

    #[test]
    fn times_keep_their_offset_in_the_type() {
        let at = |offset, micros| Some((Kind::DateTime(offset), Scalar::Micros(micros), true));
        assert_eq!(
            scalar("1970-01-02T00:00:00.5", "dateTime"),
            at(None, 86_400_500_000)
        );
        assert_eq!(
            scalar("1969-12-31T23:59:59Z", "dateTime"),
            at(Some(0), -1_000_000)
        );
        assert_eq!(
            scalar("1970-01-01T02:00:00+02:00", "dateTime"),
            at(Some(120), 0)
        );
        assert_eq!(scalar("1970-01-01T00:00:00.0000001", "dateTime"), None);
        assert_eq!(scalar("1970-01-01T00:00:00", "dateTimeStamp"), None);
        assert_eq!(scalar("400000-01-01T00:00:00", "dateTime"), None);
        assert_eq!(
            scalar("1970-01-02", "date"),
            Some((Kind::Date, Scalar::Days(1), true))
        );
        assert_eq!(scalar("1970-01-02Z", "date"), None);
        assert_eq!(Kind::DateTime(Some(0)).zone().unwrap(), "UTC");
        assert_eq!(Kind::DateTime(Some(-210)).zone().unwrap(), "-03:30");
        assert_eq!(Kind::DateTime(None).zone(), None);
    }

    /// An inline id and its term must give the same cell, since one column can hold both
    /// forms of a datatype.
    #[test]
    fn inline_ids_and_their_terms_agree() {
        for (value, datatype) in [
            ("true", "boolean"),
            ("-7", "integer"),
            ("0.1", "double"),
            ("NaN", "double"),
            ("-12.345", "decimal"),
            ("2024-02-29", "date"),
            ("-0044-03-15", "date"),
            ("2024-02-29Z", "date"),
            ("2024-02-29T12:34:56.789", "dateTime"),
            ("2024-02-29T12:34:56-05:00", "dateTime"),
        ] {
            let l = typed(value, datatype);
            // the smallest double steps are not inline
            let Some(id) = sparkles::id::inline_id(&Term::Literal(l.clone())) else {
                assert_eq!(value, "0.1");
                continue;
            };
            assert_eq!(
                format!("{:?}", inline(id)),
                format!("{:?}", literal(&l)),
                "{value}"
            );
        }
    }

    #[test]
    fn a_column_is_native_only_when_every_cell_agrees() {
        let field = |v, dt| literal(&typed(v, dt)).unwrap().0;
        let integer = field("1", "integer");
        assert_eq!(Field::UNBOUND.merge(integer), integer);
        assert!(!integer.merge(field("01", "integer")).canonical);
        assert_eq!(integer.merge(field("1", "long")), Field::TERM);
        assert_eq!(integer.merge(field("1", "decimal")), Field::TERM);
        assert_eq!(integer.merge(Field::of(Kind::Iri)), Field::TERM);
        assert_eq!(Field::TERM.merge(Field::TERM), Field::TERM);
        assert_eq!(
            field("2024-01-01T00:00:00Z", "dateTime")
                .merge(field("2024-01-01T00:00:00+01:00", "dateTime")),
            Field::TERM
        );
        assert!(literal(&Literal::new_language_tagged_literal_unchecked("a", "en")).is_none());
        assert!(literal(&typed("2024", "gYear")).is_none());
    }

    /// The schema of a wide projection is charged although the result has no rows. A
    /// refusal of either of its parts leaves the solutions and returns what it charged.
    #[test]
    fn a_wide_schema_of_no_rows_is_charged() {
        const LIMIT: u64 = 64 << 20;
        const WIDTH: usize = 4000;
        let names: Vec<String> = (0..WIDTH).map(|i| format!("v{i}")).collect();
        let query = format!("SELECT ?{} {{ ?v0 <urn:none> ?v1 }}", names.join(" ?"));
        let store = sparkles::store::Store::in_memory(Default::default());
        let result = sparkles::sparql::query(
            store.snapshot(),
            &query,
            &sparkles::sparql::QueryOptions {
                max_memory_bytes: Some(LIMIT),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!((result.len(), result.table().width()), (0, WIDTH));
        let budget = result.output_budget();
        let mut st = super::super::tests::state(result);
        let live = |st: &SolState| st.result.as_ref().unwrap().live_memory_bytes();
        let before = live(&st);
        let kept = (WIDTH * (size_of::<Field>() + size_of::<bool>())) as u64;
        let page = (BATCH * size_of::<Id>()) as u64;
        for encoding in [Encoding::Typed, Encoding::NTriples] {
            // room for neither part, and for all but the metadata
            for room in [1024, kept + page + 1024] {
                let held = budget.reserve(LIMIT - before - room).unwrap();
                let refused = schema(&st, &names, encoding);
                assert!(matches!(refused, Err(Error::BudgetExceeded(b))
                        if b.kind == sparkles::BudgetKind::Memory));
                assert_eq!(live(&st), before + held.bytes());
            }
            assert_eq!(live(&st), before);

            let made = schema(&st, &names, encoding).unwrap().unwrap();
            assert_eq!(made.fields.len(), WIDTH);
            assert_eq!(made.metadata.len(), WIDTH);
            assert!(made.credit.bytes() >= kept);
            assert!(made.metadata_credit.bytes() >= (WIDTH * METADATA_BYTES) as u64);
            let charged = made.credit.bytes() + made.metadata_credit.bytes();
            assert_eq!(live(&st), before + charged);
            drop(made);
            assert_eq!(live(&st), before);
        }
        st.result = None;
        assert!(schema(&st, &names, Encoding::Typed).unwrap().is_none());
    }
}

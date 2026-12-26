//! The engine's own encoders of the SPARQL result formats. Each writes a row straight
//! into the output buffer through the explicit mode of [`RowOut`](super::RowOut), so a
//! row costs its bytes and one mark and no per-write check. Their bytes equal those of
//! sparesults, which stays the oracle of the tests.

use super::SolutionsFormat;
use super::cache::{FormatCache, TermFormatter};
use super::rowout::Explicit;
use super::source::{CellView, RowView};
use crate::id::{Id, Tag};
use crate::sparql::ctx::{Charge, Ctx, OwnedCharge};
use oxrdf::vocab::xsd;
use oxrdf::{BaseDirection, BlankNodeRef, LiteralRef, NamedNodeRef, TermRef};
use std::fmt::Write as _;
use std::io::{self, Result, Write};
use std::sync::Arc;

/// The four SPARQL result wire formats that support direct key-to-formatter encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::sparql) enum WireFormat {
    Tsv,
    Csv,
    Json,
    Xml,
}

impl WireFormat {
    #[inline]
    pub(super) fn from_solutions(fmt: SolutionsFormat) -> Option<Self> {
        Some(match fmt {
            SolutionsFormat::Tsv => Self::Tsv,
            SolutionsFormat::Csv => Self::Csv,
            SolutionsFormat::Json => Self::Json,
            SolutionsFormat::Xml => Self::Xml,
            SolutionsFormat::Sparkles => return None,
        })
    }

    #[inline]
    pub(in crate::sparql) fn write_term(
        self,
        out: &mut impl Write,
        term: TermRef<'_>,
    ) -> Result<()> {
        match self {
            Self::Tsv => tsv_term(out, term),
            Self::Csv => csv_term(out, term),
            Self::Json => json_term(out, term),
            Self::Xml => xml_term(out, term),
        }
    }
}

/// Convert a valid UTF-8, non-blank-node, non-triple vocabulary key directly into a
/// borrowed [`TermRef`] with zero heap allocations. Returns `None` for blank-node keys,
/// triple-term keys, or keys requiring lossy UTF-8 decoding (callers fall back to owned
/// `Term` decoding).
#[inline]
pub(in crate::sparql) fn text_key_as_term_ref(key: &[u8]) -> Option<TermRef<'_>> {
    Some(match crate::id::TextKey::parse(key)? {
        crate::id::TextKey::Iri(iri) => TermRef::NamedNode(NamedNodeRef::new_unchecked(iri)),
        crate::id::TextKey::Simple(lex) => TermRef::Literal(LiteralRef::new_simple_literal(lex)),
        crate::id::TextKey::Lang(lex, tag) => {
            let lit = match tag.rsplit_once("--") {
                Some((lang, "ltr")) => {
                    LiteralRef::new_directional_language_tagged_literal_unchecked(
                        lex,
                        lang,
                        BaseDirection::Ltr,
                    )
                }
                Some((lang, "rtl")) => {
                    LiteralRef::new_directional_language_tagged_literal_unchecked(
                        lex,
                        lang,
                        BaseDirection::Rtl,
                    )
                }
                _ => LiteralRef::new_language_tagged_literal_unchecked(lex, tag),
            };
            TermRef::Literal(lit)
        }
        crate::id::TextKey::Typed(lex, iri) => TermRef::Literal(LiteralRef::new_typed_literal(
            lex,
            NamedNodeRef::new_unchecked(iri),
        )),
    })
}

/// Whether `id` can be formatted directly from its inline payload into a stack buffer
/// without allocating an owned `Term`.
#[inline]
pub(in crate::sparql) fn is_inline_direct_id(id: Id) -> bool {
    matches!(
        id.tag(),
        Tag::Bool | Tag::Int | Tag::Double | Tag::Decimal | Tag::DateTime | Tag::Date | Tag::BNode
    )
}

/// Fixed-capacity stack buffer for formatting inline literals and blank node labels
/// without heap allocation.
struct StackBuf<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> StackBuf<N> {
    #[inline]
    fn new() -> Self {
        Self {
            buf: [0; N],
            len: 0,
        }
    }

    #[inline]
    fn as_str(&self) -> &str {
        // Only valid UTF-8 strings are written through `std::fmt::Write`.
        std::str::from_utf8(&self.buf[..self.len]).expect("stack buffer holds valid UTF-8")
    }
}

impl<const N: usize> std::fmt::Write for StackBuf<N> {
    #[inline]
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let bytes = s.as_bytes();
        let end = self.len.checked_add(bytes.len()).ok_or(std::fmt::Error)?;
        if end > N {
            return Err(std::fmt::Error);
        }
        self.buf[self.len..end].copy_from_slice(bytes);
        self.len = end;
        Ok(())
    }
}

#[inline]
fn fmt_packed_date_time<const N: usize>(
    buf: &mut StackBuf<N>,
    p: u64,
    date_only: bool,
) -> std::fmt::Result {
    let year = ((p >> 43) & 0x3FFF) as i64 - 8192;
    let month = (p >> 39) & 0xF;
    let day = (p >> 34) & 0x1F;
    let hour = (p >> 29) & 0x1F;
    let minute = (p >> 23) & 0x3F;
    let ms = (p >> 7) & 0xFFFF;
    let tz = (p & 0x7F) as i64;
    if year < 0 {
        write!(buf, "-{:04}", -year)?;
    } else {
        write!(buf, "{year:04}")?;
    }
    write!(buf, "-{month:02}-{day:02}")?;
    if !date_only {
        write!(buf, "T{hour:02}:{minute:02}:{:02}", ms / 1000)?;
        let frac = ms % 1000;
        if frac != 0 {
            let mut f = [b'0'; 3];
            f[0] = b'0' + (frac / 100) as u8;
            f[1] = b'0' + ((frac / 10) % 10) as u8;
            f[2] = b'0' + (frac % 10) as u8;
            let mut end = 3;
            while end > 0 && f[end - 1] == b'0' {
                end -= 1;
            }
            buf.write_str(".")?;
            buf.write_str(std::str::from_utf8(&f[..end]).expect("ASCII digits"))?;
        }
    }
    if tz != 0 {
        let off = (tz - 64) * 15;
        if off == 0 {
            buf.write_str("Z")?;
        } else {
            let a = off.abs();
            write!(
                buf,
                "{}{:02}:{:02}",
                if off < 0 { '-' } else { '+' },
                a / 60,
                a % 60
            )?;
        }
    }
    Ok(())
}

/// Invoke `f` with a stack-borrowed [`TermRef`] for an inline literal or blank-node [`Id`]
/// without heap allocation. Uses a 384-byte stack buffer (covering every finite `f64`
/// decimal spelling up to 326 bytes) and falls back defensively to a heap `String` if any
/// formatter ever overflows the stack buffer, so every inline ID always formats. Returns
/// `None` only for non-inline tags.
#[inline]
pub(in crate::sparql) fn with_inline_term_ref<R>(
    id: Id,
    f: impl FnOnce(TermRef<'_>) -> R,
) -> Option<R> {
    let mut buf = StackBuf::<384>::new();
    let owned: String;
    let term = match id.tag() {
        Tag::Bool => TermRef::Literal(LiteralRef::new_typed_literal(
            if id.as_bool() { "true" } else { "false" },
            xsd::BOOLEAN,
        )),
        Tag::Int => {
            let lex = if write!(buf, "{}", id.as_i64()).is_ok() {
                buf.as_str()
            } else {
                owned = id.as_i64().to_string();
                owned.as_str()
            };
            TermRef::Literal(LiteralRef::new_typed_literal(lex, xsd::INTEGER))
        }
        Tag::Double => {
            let d = oxsdatatypes::Double::from(id.as_f64());
            let lex = if write!(buf, "{d}").is_ok() {
                buf.as_str()
            } else {
                owned = d.to_string();
                owned.as_str()
            };
            TermRef::Literal(LiteralRef::new_typed_literal(lex, xsd::DOUBLE))
        }
        Tag::Decimal => {
            let d = crate::id::unpack_decimal(id.payload());
            let lex = if write!(buf, "{d}").is_ok() {
                buf.as_str()
            } else {
                owned = d.to_string();
                owned.as_str()
            };
            TermRef::Literal(LiteralRef::new_typed_literal(lex, xsd::DECIMAL))
        }
        Tag::DateTime => {
            let lex = if fmt_packed_date_time(&mut buf, id.payload(), false).is_ok() {
                buf.as_str()
            } else {
                owned = crate::id::unpack_date_time(id.payload(), false);
                owned.as_str()
            };
            TermRef::Literal(LiteralRef::new_typed_literal(lex, xsd::DATE_TIME))
        }
        Tag::Date => {
            let lex = if fmt_packed_date_time(&mut buf, id.payload(), true).is_ok() {
                buf.as_str()
            } else {
                owned = crate::id::unpack_date_time(id.payload(), true);
                owned.as_str()
            };
            TermRef::Literal(LiteralRef::new_typed_literal(lex, xsd::DATE))
        }
        Tag::BNode => {
            let p = id.payload();
            let ok = if p & Id::LOCAL_BNODE_BIT != 0 {
                write!(buf, "q{:x}", p & !Id::LOCAL_BNODE_BIT).is_ok()
            } else {
                write!(buf, "b{p:x}").is_ok()
            };
            let label = if ok {
                buf.as_str()
            } else {
                owned = crate::id::bnode_label(p);
                owned.as_str()
            };
            TermRef::BlankNode(BlankNodeRef::new_unchecked(label))
        }
        _ => return None,
    };
    Some(f(term))
}

#[inline]
fn write_cell<F: TermFormatter>(
    cache: &mut FormatCache<'_>,
    out: &mut impl Write,
    cell: &CellView<'_>,
) -> Result<()> {
    match cell {
        CellView::Cached(span) => out.write_all(cache.slice(*span)),
        CellView::Wire { id, bytes } => cache.write_preformatted(out, *id, bytes),
        CellView::WireDirect(bytes) => out.write_all(bytes),
        CellView::RawKey { id, key } => cache.write_raw_key::<F>(out, *id, key),
        CellView::Inline(id) => cache.write_inline::<F>(out, *id),
        CellView::Term { id, term } => cache.write_term::<F>(out, *id, term.as_ref().as_ref()),
    }
}

#[inline]
fn write_cell_readonly<F: TermFormatter>(
    cache: &FormatCache<'_>,
    out: &mut impl Write,
    cell: &CellView<'_>,
) -> Result<()> {
    match cell {
        CellView::Cached(span) => out.write_all(cache.slice(*span)),
        CellView::Wire { bytes, .. } | CellView::WireDirect(bytes) => out.write_all(bytes),
        CellView::RawKey { key, .. } => {
            if let Some(term) = text_key_as_term_ref(key) {
                F::write_term(out, term)
            } else {
                Ok(())
            }
        }
        CellView::Inline(id) => match with_inline_term_ref(*id, |term| F::write_term(out, term)) {
            Some(res) => res,
            None => Ok(()),
        },
        CellView::Term { term, .. } => F::write_term(out, term.as_ref().as_ref()),
    }
}

struct TsvFmt;
impl TermFormatter for TsvFmt {
    #[inline]
    fn write_term(out: &mut impl Write, term: TermRef<'_>) -> Result<()> {
        tsv_term(out, term)
    }
}

struct CsvFmt;
impl TermFormatter for CsvFmt {
    #[inline]
    fn write_term(out: &mut impl Write, term: TermRef<'_>) -> Result<()> {
        csv_term(out, term)
    }
}

struct JsonFmt;
impl TermFormatter for JsonFmt {
    #[inline]
    fn write_term(out: &mut impl Write, term: TermRef<'_>) -> Result<()> {
        json_term(out, term)
    }
}

struct XmlFmt;
impl TermFormatter for XmlFmt {
    #[inline]
    fn write_term(out: &mut impl Write, term: TermRef<'_>) -> Result<()> {
        xml_term(out, term)
    }
}

#[allow(dead_code)]
enum KeyCharge<'a> {
    Borrowed(Charge<'a>),
    Owned(OwnedCharge),
}

/// The tabs between the cells of a TSV row, written a slice at a time.
const TABS: &[u8; 32] = b"\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t";

/// The commas between the cells of a CSV row.
const COMMAS: &[u8; 32] = b",,,,,,,,,,,,,,,,,,,,,,,,,,,,,,,,";

/// SPARQL 1.1 Query Results TSV, as sparesults writes it with SPARQL 1.2 terms.
pub(super) struct Tsv<'a> {
    cache: FormatCache<'a>,
}

impl<'a> Tsv<'a> {
    #[cfg(test)]
    pub(super) fn new(ctx: Option<&'a Ctx>) -> Self {
        Self {
            cache: FormatCache::new_borrowed(ctx),
        }
    }

    pub(super) fn with_cache(cache: FormatCache<'a>) -> Self {
        Self { cache }
    }

    pub(super) fn new_owned(ctx: &Arc<Ctx>) -> Tsv<'static> {
        Tsv {
            cache: FormatCache::new_owned(ctx),
        }
    }

    #[inline]
    pub(super) fn cache(&self) -> &FormatCache<'a> {
        &self.cache
    }

    #[inline]
    pub(super) fn cache_mut(&mut self) -> &mut FormatCache<'a> {
        &mut self.cache
    }

    /// The header line, `?` and each name separated by tabs.
    pub(super) fn header(out: &mut Explicit<'_, '_>, variables: &[String]) -> Result<()> {
        out.begin_piece();
        for (i, v) in variables.iter().enumerate() {
            if i > 0 {
                out.put(b"\t")?;
            }
            out.put(b"?")?;
            out.put(v.as_bytes())?;
        }
        out.put(b"\n")?;
        out.end_piece()
    }

    /// One row of `width` cells, an unbound cell empty. The row's start and end are the
    /// caller's to mark.
    pub(super) fn row(
        &mut self,
        out: &mut Explicit<'_, '_>,
        row: RowView<'_>,
        width: usize,
    ) -> Result<()> {
        self.write_row(out, &row, width)
    }

    /// Check the exact row size without allocating or writing any of its output.
    pub(super) fn row_fits(&self, row: &RowView<'_>, width: usize, remaining: u64) -> bool {
        self.write_row_readonly(&mut SizeLimit::new(remaining), row, width)
            .is_ok()
    }

    fn write_row(&mut self, out: &mut impl Write, row: &RowView<'_>, width: usize) -> Result<()> {
        match row {
            RowView::Dense(terms) => {
                for (c, term) in terms.iter().enumerate() {
                    if c > 0 {
                        out.write_all(b"\t")?;
                    }
                    if let Some(term) = term {
                        tsv_term(out, term.as_ref())?;
                    }
                }
            }
            #[cfg(test)]
            RowView::Sparse(terms) => {
                // the entries ascend by column, so the tabs before a cell are its column
                // less the tabs already written
                let mut tabs = 0;
                for (c, term) in *terms {
                    separators_to(out, TABS, &mut tabs, *c)?;
                    tsv_term(out, term.as_ref().as_ref())?;
                }
                separators_to(out, TABS, &mut tabs, width.saturating_sub(1))?;
            }
            RowView::Cells(cells) => {
                let mut tabs = 0;
                for (c, cell) in *cells {
                    separators_to(out, TABS, &mut tabs, *c)?;
                    write_cell::<TsvFmt>(&mut self.cache, out, cell)?;
                }
                separators_to(out, TABS, &mut tabs, width.saturating_sub(1))?;
            }
            RowView::ScratchCells { cells, raw_keys } => {
                let mut tabs = 0;
                for (c, cell) in *cells {
                    separators_to(out, TABS, &mut tabs, *c)?;
                    let view = cell.as_cell_view(raw_keys);
                    write_cell::<TsvFmt>(&mut self.cache, out, &view)?;
                }
                separators_to(out, TABS, &mut tabs, width.saturating_sub(1))?;
            }
        }
        out.write_all(b"\n")
    }

    fn write_row_readonly(
        &self,
        out: &mut impl Write,
        row: &RowView<'_>,
        width: usize,
    ) -> Result<()> {
        match row {
            RowView::Dense(terms) => {
                for (c, term) in terms.iter().enumerate() {
                    if c > 0 {
                        out.write_all(b"\t")?;
                    }
                    if let Some(term) = term {
                        tsv_term(out, term.as_ref())?;
                    }
                }
            }
            #[cfg(test)]
            RowView::Sparse(terms) => {
                let mut tabs = 0;
                for (c, term) in *terms {
                    separators_to(out, TABS, &mut tabs, *c)?;
                    tsv_term(out, term.as_ref().as_ref())?;
                }
                separators_to(out, TABS, &mut tabs, width.saturating_sub(1))?;
            }
            RowView::Cells(cells) => {
                let mut tabs = 0;
                for (c, cell) in *cells {
                    separators_to(out, TABS, &mut tabs, *c)?;
                    write_cell_readonly::<TsvFmt>(&self.cache, out, cell)?;
                }
                separators_to(out, TABS, &mut tabs, width.saturating_sub(1))?;
            }
            RowView::ScratchCells { cells, raw_keys } => {
                let mut tabs = 0;
                for (c, cell) in *cells {
                    separators_to(out, TABS, &mut tabs, *c)?;
                    let view = cell.as_cell_view(raw_keys);
                    write_cell_readonly::<TsvFmt>(&self.cache, out, &view)?;
                }
                separators_to(out, TABS, &mut tabs, width.saturating_sub(1))?;
            }
        }
        out.write_all(b"\n")
    }
}

/// SPARQL 1.1 Query Results CSV, as sparesults writes it with SPARQL 1.2 terms: IRIs and
/// lexical forms without their datatypes or languages, a lexical form quoted when it holds
/// a quote, comma, line feed or carriage return, and lines ended by CRLF.
pub(super) struct Csv<'a> {
    cache: FormatCache<'a>,
}

impl<'a> Csv<'a> {
    #[cfg(test)]
    pub(super) fn new(ctx: Option<&'a Ctx>) -> Self {
        Self {
            cache: FormatCache::new_borrowed(ctx),
        }
    }

    pub(super) fn with_cache(cache: FormatCache<'a>) -> Self {
        Self { cache }
    }

    pub(super) fn new_owned(ctx: &Arc<Ctx>) -> Csv<'static> {
        Csv {
            cache: FormatCache::new_owned(ctx),
        }
    }

    #[inline]
    pub(super) fn cache(&self) -> &FormatCache<'a> {
        &self.cache
    }

    #[inline]
    pub(super) fn cache_mut(&mut self) -> &mut FormatCache<'a> {
        &mut self.cache
    }

    /// The header line, the names separated by commas.
    pub(super) fn header(out: &mut Explicit<'_, '_>, variables: &[String]) -> Result<()> {
        out.begin_piece();
        for (i, v) in variables.iter().enumerate() {
            if i > 0 {
                out.put(b",")?;
            }
            out.put(v.as_bytes())?;
        }
        out.put(b"\r\n")?;
        out.end_piece()
    }

    /// One row of `width` cells, an unbound cell empty.
    pub(super) fn row(
        &mut self,
        out: &mut Explicit<'_, '_>,
        row: RowView<'_>,
        width: usize,
    ) -> Result<()> {
        self.write_row(out, &row, width)
    }

    /// Check the exact row size without allocating or writing any of its output.
    pub(super) fn row_fits(&self, row: &RowView<'_>, width: usize, remaining: u64) -> bool {
        self.write_row_readonly(&mut SizeLimit::new(remaining), row, width)
            .is_ok()
    }

    fn write_row(&mut self, out: &mut impl Write, row: &RowView<'_>, width: usize) -> Result<()> {
        match row {
            RowView::Dense(terms) => {
                for (c, term) in terms.iter().enumerate() {
                    if c > 0 {
                        out.write_all(b",")?;
                    }
                    if let Some(term) = term {
                        csv_term(out, term.as_ref())?;
                    }
                }
            }
            #[cfg(test)]
            RowView::Sparse(terms) => {
                let mut commas = 0;
                for (c, term) in *terms {
                    separators_to(out, COMMAS, &mut commas, *c)?;
                    csv_term(out, term.as_ref().as_ref())?;
                }
                separators_to(out, COMMAS, &mut commas, width.saturating_sub(1))?;
            }
            RowView::Cells(cells) => {
                let mut commas = 0;
                for (c, cell) in *cells {
                    separators_to(out, COMMAS, &mut commas, *c)?;
                    write_cell::<CsvFmt>(&mut self.cache, out, cell)?;
                }
                separators_to(out, COMMAS, &mut commas, width.saturating_sub(1))?;
            }
            RowView::ScratchCells { cells, raw_keys } => {
                let mut commas = 0;
                for (c, cell) in *cells {
                    separators_to(out, COMMAS, &mut commas, *c)?;
                    let view = cell.as_cell_view(raw_keys);
                    write_cell::<CsvFmt>(&mut self.cache, out, &view)?;
                }
                separators_to(out, COMMAS, &mut commas, width.saturating_sub(1))?;
            }
        }
        out.write_all(b"\r\n")
    }

    fn write_row_readonly(
        &self,
        out: &mut impl Write,
        row: &RowView<'_>,
        width: usize,
    ) -> Result<()> {
        match row {
            RowView::Dense(terms) => {
                for (c, term) in terms.iter().enumerate() {
                    if c > 0 {
                        out.write_all(b",")?;
                    }
                    if let Some(term) = term {
                        csv_term(out, term.as_ref())?;
                    }
                }
            }
            #[cfg(test)]
            RowView::Sparse(terms) => {
                let mut commas = 0;
                for (c, term) in *terms {
                    separators_to(out, COMMAS, &mut commas, *c)?;
                    csv_term(out, term.as_ref().as_ref())?;
                }
                separators_to(out, COMMAS, &mut commas, width.saturating_sub(1))?;
            }
            RowView::Cells(cells) => {
                let mut commas = 0;
                for (c, cell) in *cells {
                    separators_to(out, COMMAS, &mut commas, *c)?;
                    write_cell_readonly::<CsvFmt>(&self.cache, out, cell)?;
                }
                separators_to(out, COMMAS, &mut commas, width.saturating_sub(1))?;
            }
            RowView::ScratchCells { cells, raw_keys } => {
                let mut commas = 0;
                for (c, cell) in *cells {
                    separators_to(out, COMMAS, &mut commas, *c)?;
                    let view = cell.as_cell_view(raw_keys);
                    write_cell_readonly::<CsvFmt>(&self.cache, out, &view)?;
                }
                separators_to(out, COMMAS, &mut commas, width.saturating_sub(1))?;
            }
        }
        out.write_all(b"\r\n")
    }
}

/// SPARQL 1.1 Query Results JSON, as sparesults writes it with SPARQL 1.2 terms through
/// json-event-parser: no whitespace, each bound cell an object of `type` and `value` with
/// `xml:lang` and `its:dir` or a `datatype` other than xsd:string, a triple term as an
/// object of its three parts, and strings escaped as json-event-parser escapes them.
pub(super) struct Json<'a> {
    /// each variable's key, `"name":`, escaped once, so that a cell copies its key with
    /// one lookup
    keys: Box<[Box<[u8]>]>,
    /// no row has been written, so the next one starts without a comma
    first: bool,
    /// bounded per-format escaped representation cache keyed by internal Id
    cache: FormatCache<'a>,
    /// the reservation for `keys`, declared after them so that they drop first
    _charge: Option<KeyCharge<'a>>,
}

impl<'a> Json<'a> {
    /// The keys of `variables`, charged to `ctx` before they are allocated. Each key and
    /// the table of keys are allocated once at their exact size and never grow.
    #[cfg(test)]
    pub(super) fn new(ctx: Option<&'a Ctx>, variables: &[String]) -> crate::error::Result<Self> {
        Self::new_with_cache(ctx, variables, FormatCache::new_borrowed(ctx))
    }

    pub(super) fn new_with_cache(
        ctx: Option<&'a Ctx>,
        variables: &[String],
        cache: FormatCache<'a>,
    ) -> crate::error::Result<Self> {
        let charge = ctx
            .map(|ctx| {
                ctx.charge(Self::charged(variables))
                    .map(KeyCharge::Borrowed)
            })
            .transpose()?;
        Ok(Self::from_charge(charge, variables, cache))
    }

    /// An owned encoder whose reservation is charged to `ctx`, so it can move across
    /// threads between batches.
    pub(super) fn new_owned(
        ctx: &Arc<Ctx>,
        variables: &[String],
    ) -> crate::error::Result<Json<'static>> {
        let charge = OwnedCharge::new(ctx, Self::charged(variables))?;
        Ok(Json::from_charge(
            Some(KeyCharge::Owned(charge)),
            variables,
            FormatCache::new_owned(ctx),
        ))
    }

    fn from_charge(
        charge: Option<KeyCharge<'a>>,
        variables: &[String],
        cache: FormatCache<'a>,
    ) -> Self {
        let keys = variables
            .iter()
            .map(|v| {
                let key = json_key(v);
                debug_assert_eq!(key.len(), key.capacity());
                key.into_boxed_slice()
            })
            .collect();
        Json {
            keys,
            first: true,
            cache,
            _charge: charge,
        }
    }

    #[inline]
    pub(super) fn cache(&self) -> &FormatCache<'a> {
        &self.cache
    }

    #[inline]
    pub(super) fn cache_mut(&mut self) -> &mut FormatCache<'a> {
        &mut self.cache
    }

    /// The bytes [`Json::new`] charges for the keys of `variables`: each key's bytes and
    /// the table of their pointers.
    pub(super) fn charged(variables: &[String]) -> u64 {
        let bytes: usize = variables.iter().map(|v| json_escaped_len(v) + 1).sum();
        (bytes + variables.len() * std::mem::size_of::<Box<[u8]>>()) as u64
    }

    /// The document up to the opening of the bindings array, as one piece.
    pub(super) fn header(out: &mut Explicit<'_, '_>, variables: &[String]) -> Result<()> {
        out.begin_piece();
        out.put(b"{\"head\":{\"vars\":[")?;
        for (i, v) in variables.iter().enumerate() {
            if i > 0 {
                out.put(b",")?;
            }
            json_string(out, v)?;
        }
        out.put(b"]},\"results\":{\"bindings\":[")?;
        out.end_piece()
    }

    /// One solution, the bound cells in column order, with the comma before it when it is
    /// not the first, as json-event-parser writes the comma with the value it precedes.
    pub(super) fn row(
        &mut self,
        out: &mut Explicit<'_, '_>,
        row: RowView<'_>,
        _width: usize,
    ) -> Result<()> {
        let first = self.first;
        self.write_row(out, &row, first)?;
        self.first = false;
        Ok(())
    }

    /// Check the exact row size without allocating or writing any of its output.
    pub(super) fn row_fits(&self, row: &RowView<'_>, remaining: u64) -> bool {
        self.write_row_readonly(&mut SizeLimit::new(remaining), row, self.first)
            .is_ok()
    }

    /// The bytes that the next row leaves out of a row rendered ahead of the writer (see
    /// [`super::rendered`]): the comma that a rendered row starts with, before the first.
    #[inline]
    pub(super) fn rendered_skip(&self) -> usize {
        usize::from(self.first)
    }

    /// A rendered row was written.
    #[inline]
    pub(super) fn rendered_written(&mut self) {
        self.first = false;
    }

    /// The pre-escaped key bytes (`"name":`) for `column`.
    #[inline]
    pub(super) fn key_len(&self, column: usize) -> usize {
        self.keys[column].len()
    }

    fn write_row(&mut self, out: &mut impl Write, row: &RowView<'_>, first: bool) -> Result<()> {
        out.write_all(if first { b"{" } else { b",{" })?;
        let mut comma = false;
        match row {
            RowView::Dense(terms) => {
                for (c, term) in terms.iter().enumerate() {
                    if let Some(term) = term {
                        self.cell(out, &mut comma, c, term.as_ref())?;
                    }
                }
            }
            #[cfg(test)]
            RowView::Sparse(terms) => {
                for (c, term) in *terms {
                    self.cell(out, &mut comma, *c, term.as_ref().as_ref())?;
                }
            }
            RowView::Cells(cells) => {
                for (c, cell) in *cells {
                    if std::mem::replace(&mut comma, true) {
                        out.write_all(b",")?;
                    }
                    out.write_all(&self.keys[*c])?;
                    write_cell::<JsonFmt>(&mut self.cache, out, cell)?;
                }
            }
            RowView::ScratchCells { cells, raw_keys } => {
                for (c, cell) in *cells {
                    if std::mem::replace(&mut comma, true) {
                        out.write_all(b",")?;
                    }
                    out.write_all(&self.keys[*c])?;
                    let view = cell.as_cell_view(raw_keys);
                    write_cell::<JsonFmt>(&mut self.cache, out, &view)?;
                }
            }
        }
        out.write_all(b"}")
    }

    fn write_row_readonly(
        &self,
        out: &mut impl Write,
        row: &RowView<'_>,
        first: bool,
    ) -> Result<()> {
        out.write_all(if first { b"{" } else { b",{" })?;
        let mut comma = false;
        match row {
            RowView::Dense(terms) => {
                for (c, term) in terms.iter().enumerate() {
                    if let Some(term) = term {
                        self.cell(out, &mut comma, c, term.as_ref())?;
                    }
                }
            }
            #[cfg(test)]
            RowView::Sparse(terms) => {
                for (c, term) in *terms {
                    self.cell(out, &mut comma, *c, term.as_ref().as_ref())?;
                }
            }
            RowView::Cells(cells) => {
                for (c, cell) in *cells {
                    if std::mem::replace(&mut comma, true) {
                        out.write_all(b",")?;
                    }
                    out.write_all(&self.keys[*c])?;
                    write_cell_readonly::<JsonFmt>(&self.cache, out, cell)?;
                }
            }
            RowView::ScratchCells { cells, raw_keys } => {
                for (c, cell) in *cells {
                    if std::mem::replace(&mut comma, true) {
                        out.write_all(b",")?;
                    }
                    out.write_all(&self.keys[*c])?;
                    let view = cell.as_cell_view(raw_keys);
                    write_cell_readonly::<JsonFmt>(&self.cache, out, &view)?;
                }
            }
        }
        out.write_all(b"}")
    }

    #[inline]
    fn cell(
        &self,
        out: &mut impl Write,
        comma: &mut bool,
        column: usize,
        term: TermRef<'_>,
    ) -> Result<()> {
        if std::mem::replace(comma, true) {
            out.write_all(b",")?;
        }
        out.write_all(&self.keys[column])?;
        json_term(out, term)
    }

    /// The end of the bindings array and of the document.
    pub(super) fn footer(out: &mut Explicit<'_, '_>) -> Result<()> {
        out.put(b"]}}")
    }
}

fn json_term(out: &mut impl Write, term: TermRef<'_>) -> Result<()> {
    match term {
        TermRef::NamedNode(node) => {
            out.write_all(b"{\"type\":\"uri\",\"value\":")?;
            json_string(out, node.as_str())?;
            out.write_all(b"}")
        }
        TermRef::BlankNode(node) => {
            out.write_all(b"{\"type\":\"bnode\",\"value\":")?;
            json_string(out, node.as_str())?;
            out.write_all(b"}")
        }
        TermRef::Literal(literal) => {
            out.write_all(b"{\"type\":\"literal\",\"value\":")?;
            json_string(out, literal.value())?;
            if let Some(language) = literal.language() {
                out.write_all(b",\"xml:lang\":")?;
                json_string(out, language)?;
                match literal.direction() {
                    Some(BaseDirection::Ltr) => out.write_all(b",\"its:dir\":\"ltr\"")?,
                    Some(BaseDirection::Rtl) => out.write_all(b",\"its:dir\":\"rtl\"")?,
                    None => {}
                }
            } else if literal.datatype() != xsd::STRING {
                out.write_all(b",\"datatype\":")?;
                json_string(out, literal.datatype().as_str())?;
            }
            out.write_all(b"}")
        }
        TermRef::Triple(triple) => {
            out.write_all(b"{\"type\":\"triple\",\"value\":{\"subject\":")?;
            json_term(out, triple.subject.as_ref().into())?;
            out.write_all(b",\"predicate\":")?;
            json_term(out, triple.predicate.as_ref().into())?;
            out.write_all(b",\"object\":")?;
            json_term(out, triple.object.as_ref())?;
            out.write_all(b"}}")
        }
    }
}

/// The escape json-event-parser writes for `b`, a byte below 0x20, a quote or a
/// backslash, with the bytes of `\u00XX` in lowercase hex for a control byte that has no
/// short form.
#[inline]
fn json_escape(b: u8, long: &mut [u8; 6]) -> Option<&[u8]> {
    Some(match b {
        b'\\' => b"\\\\",
        b'"' => b"\\\"",
        0x08 => b"\\b",
        0x0c => b"\\f",
        b'\n' => b"\\n",
        b'\r' => b"\\r",
        b'\t' => b"\\t",
        0..0x20 => {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            long[4] = HEX[usize::from(b >> 4)];
            long[5] = HEX[usize::from(b & 15)];
            &long[..]
        }
        _ => return None,
    })
}

/// Encoded byte length of a single byte inside a JSON string.
#[inline]
pub(super) fn json_escape_len(b: u8) -> usize {
    match b {
        b'\\' | b'"' | 0x08 | 0x0c | b'\n' | b'\r' | b'\t' => 2,
        0..0x20 => 6,
        _ => 1,
    }
}

/// A string between double quotes, escaped, the runs between escapes copied whole. Only
/// ASCII bytes are escaped, so a run never splits a character.
fn json_string(out: &mut impl Write, s: &str) -> Result<()> {
    out.write_all(b"\"")?;
    let bytes = s.as_bytes();
    let mut long = *b"\\u0000";
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        if let Some(escaped) = json_escape(b, &mut long) {
            out.write_all(&bytes[start..i])?;
            out.write_all(escaped)?;
            start = i + 1;
        }
    }
    out.write_all(&bytes[start..])?;
    out.write_all(b"\"")
}

/// The key of a JSON binding, the escaped and quoted name and a colon, at its exact size.
pub(in crate::sparql) fn json_key(name: &str) -> Vec<u8> {
    let mut key = Vec::with_capacity(json_escaped_len(name) + 1);
    json_escaped(&mut key, name);
    key.push(b':');
    key
}

/// The length of [`json_key`] of `name`, without building it.
pub(in crate::sparql) fn json_key_len(name: &str) -> usize {
    json_escaped_len(name) + 1
}

/// The length of [`xml_binding_tag`] of `name`, without building it.
pub(in crate::sparql) fn xml_binding_tag_len(name: &str) -> usize {
    BINDING_OPEN.len() + xml_escaped_len(name) + BINDING_CLOSE.len()
}

/// The opening tag of an XML binding of `name`, at its exact size.
pub(in crate::sparql) fn xml_binding_tag(name: &str) -> Vec<u8> {
    let mut tag =
        Vec::with_capacity(BINDING_OPEN.len() + xml_escaped_len(name) + BINDING_CLOSE.len());
    tag.extend_from_slice(BINDING_OPEN);
    xml_escaped(&mut tag, name);
    tag.extend_from_slice(BINDING_CLOSE);
    tag
}

/// The length of `s` escaped and quoted by [`json_escaped`].
fn json_escaped_len(s: &str) -> usize {
    2 + s.bytes().map(json_escape_len).sum::<usize>()
}

/// [`json_string`] into a vector, for the keys escaped once per answer.
fn json_escaped(to: &mut Vec<u8>, s: &str) {
    to.push(b'"');
    let mut long = *b"\\u0000";
    for &b in s.as_bytes() {
        match json_escape(b, &mut long) {
            Some(escaped) => to.extend_from_slice(escaped),
            None => to.push(b),
        }
    }
    to.push(b'"');
}

/// Write separators until `written` reaches `to`, which the entries of a sparse row give
/// as the column of the next cell.
#[inline]
fn separators_to(
    out: &mut impl Write,
    run: &[u8; 32],
    written: &mut usize,
    to: usize,
) -> Result<()> {
    while *written < to {
        let n = (to - *written).min(run.len());
        out.write_all(&run[..n])?;
        *written += n;
    }
    Ok(())
}

fn csv_term(out: &mut impl Write, term: TermRef<'_>) -> Result<()> {
    match term {
        TermRef::NamedNode(node) => out.write_all(node.as_str().as_bytes()),
        TermRef::BlankNode(node) => {
            out.write_all(b"_:")?;
            out.write_all(node.as_str().as_bytes())
        }
        TermRef::Literal(literal) => csv_string(out, literal.value()),
        TermRef::Triple(triple) => {
            csv_term(out, triple.subject.as_ref().into())?;
            out.write_all(b" ")?;
            csv_term(out, triple.predicate.as_ref().into())?;
            out.write_all(b" ")?;
            csv_term(out, triple.object.as_ref())
        }
    }
}

/// A lexical form, between double quotes with each quote doubled when it holds a quote,
/// comma, line feed or carriage return.
fn csv_string(out: &mut impl Write, s: &str) -> Result<()> {
    let bytes = s.as_bytes();
    if !bytes
        .iter()
        .any(|&b| matches!(b, b'"' | b',' | b'\n' | b'\r'))
    {
        return out.write_all(bytes);
    }
    out.write_all(b"\"")?;
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'"' {
            // the quote ends this run, and the next run starts with it again
            out.write_all(&bytes[start..=i])?;
            start = i;
        }
    }
    out.write_all(&bytes[start..])?;
    out.write_all(b"\"")
}

fn tsv_term(out: &mut impl Write, term: TermRef<'_>) -> Result<()> {
    match term {
        TermRef::NamedNode(node) => {
            out.write_all(b"<")?;
            out.write_all(node.as_str().as_bytes())?;
            out.write_all(b">")
        }
        TermRef::BlankNode(node) => {
            out.write_all(b"_:")?;
            out.write_all(node.as_str().as_bytes())
        }
        TermRef::Literal(literal) => {
            let value = literal.value();
            if let Some(language) = literal.language() {
                tsv_quoted(out, value)?;
                out.write_all(b"@")?;
                out.write_all(language.as_bytes())?;
                match literal.direction() {
                    Some(BaseDirection::Ltr) => out.write_all(b"--ltr"),
                    Some(BaseDirection::Rtl) => out.write_all(b"--rtl"),
                    None => Ok(()),
                }
            } else {
                match literal.datatype() {
                    xsd::BOOLEAN if matches!(value, "true" | "false") => {
                        out.write_all(value.as_bytes())
                    }
                    xsd::INTEGER if is_turtle_integer(value) => out.write_all(value.as_bytes()),
                    xsd::DECIMAL if is_turtle_decimal(value) => out.write_all(value.as_bytes()),
                    xsd::DOUBLE if is_turtle_double(value) => out.write_all(value.as_bytes()),
                    xsd::STRING => tsv_quoted(out, value),
                    datatype => {
                        tsv_quoted(out, value)?;
                        out.write_all(b"^^<")?;
                        out.write_all(datatype.as_str().as_bytes())?;
                        out.write_all(b">")
                    }
                }
            }
        }
        TermRef::Triple(triple) => {
            out.write_all(b"<<( ")?;
            tsv_term(out, triple.subject.as_ref().into())?;
            out.write_all(b" ")?;
            tsv_term(out, triple.predicate.as_ref().into())?;
            out.write_all(b" ")?;
            tsv_term(out, triple.object.as_ref())?;
            out.write_all(b" )>>")
        }
    }
}

/// A string between double quotes with tab, line feed, carriage return, quote and
/// backslash escaped, the runs between them copied whole.
fn tsv_quoted(out: &mut impl Write, s: &str) -> Result<()> {
    out.write_all(b"\"")?;
    let bytes = s.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let escaped: &[u8] = match b {
            b'\t' => b"\\t",
            b'\n' => b"\\n",
            b'\r' => b"\\r",
            b'"' => b"\\\"",
            b'\\' => b"\\\\",
            _ => continue,
        };
        out.write_all(&bytes[start..i])?;
        out.write_all(escaped)?;
        start = i + 1;
    }
    out.write_all(&bytes[start..])?;
    out.write_all(b"\"")
}

fn strip_sign(value: &[u8]) -> &[u8] {
    match value {
        [b'+' | b'-', rest @ ..] => rest,
        _ => value,
    }
}

/// `[+-]? [0-9]+`
fn is_turtle_integer(value: &str) -> bool {
    let value = strip_sign(value.as_bytes());
    !value.is_empty() && value.iter().all(u8::is_ascii_digit)
}

/// `[+-]? [0-9]* '.' [0-9]+`
fn is_turtle_decimal(value: &str) -> bool {
    let value = strip_sign(value.as_bytes());
    let digits = value.iter().take_while(|b| b.is_ascii_digit()).count();
    let Some(after) = value[digits..].strip_prefix(b".") else {
        return false;
    };
    !after.is_empty() && after.iter().all(u8::is_ascii_digit)
}

/// `[+-]? ([0-9]+ '.' [0-9]* EXPONENT | '.' [0-9]+ EXPONENT | [0-9]+ EXPONENT)` with
/// `EXPONENT ::= [eE] [+-]? [0-9]+`
fn is_turtle_double(value: &str) -> bool {
    let mut value = strip_sign(value.as_bytes());
    let before = value.iter().take_while(|b| b.is_ascii_digit()).count();
    value = &value[before..];
    let mut after = 0;
    if let Some(v) = value.strip_prefix(b".") {
        after = v.iter().take_while(|b| b.is_ascii_digit()).count();
        value = &v[after..];
    }
    let Some(exponent) = value
        .strip_prefix(b"e")
        .or_else(|| value.strip_prefix(b"E"))
    else {
        return false;
    };
    let exponent = strip_sign(exponent);
    (before > 0 || after > 0) && !exponent.is_empty() && exponent.iter().all(u8::is_ascii_digit)
}

/// SPARQL Query Results XML, as sparesults writes it with SPARQL 1.2 terms through
/// quick-xml: no whitespace between elements, attributes in double quotes, text and
/// attribute values with `<`, `>`, `&`, `'` and `"` escaped, carriage returns and an
/// attribute's tabs and line feeds as character references, a literal's leading and
/// trailing tabs, line feeds and spaces as character references too, and the ITS namespace and version on each literal with a direction.
pub(super) struct Xml<'a> {
    /// each variable's opening binding tag, `<binding name="name">`, escaped once, so that
    /// a cell copies its tag with one lookup
    tags: Box<[Box<[u8]>]>,
    /// bounded per-format escaped representation cache keyed by internal Id
    cache: FormatCache<'a>,
    /// the reservation for `tags`, declared after them so that they drop first
    _charge: Option<KeyCharge<'a>>,
}

const BINDING_OPEN: &[u8] = b"<binding name=\"";
const BINDING_CLOSE: &[u8] = b"\">";

impl<'a> Xml<'a> {
    /// The binding tags of `variables`, charged to `ctx` before they are allocated. Each
    /// tag and the table of tags are allocated once at their exact size and never grow.
    #[cfg(test)]
    pub(super) fn new(ctx: Option<&'a Ctx>, variables: &[String]) -> crate::error::Result<Self> {
        Self::new_with_cache(ctx, variables, FormatCache::new_borrowed(ctx))
    }

    pub(super) fn new_with_cache(
        ctx: Option<&'a Ctx>,
        variables: &[String],
        cache: FormatCache<'a>,
    ) -> crate::error::Result<Self> {
        let charge = ctx
            .map(|ctx| {
                ctx.charge(Self::charged(variables))
                    .map(KeyCharge::Borrowed)
            })
            .transpose()?;
        Ok(Self::from_charge(charge, variables, cache))
    }

    /// An owned encoder whose reservation is charged to `ctx`, so it can move across
    /// threads between batches.
    pub(super) fn new_owned(
        ctx: &Arc<Ctx>,
        variables: &[String],
    ) -> crate::error::Result<Xml<'static>> {
        let charge = OwnedCharge::new(ctx, Self::charged(variables))?;
        Ok(Xml::from_charge(
            Some(KeyCharge::Owned(charge)),
            variables,
            FormatCache::new_owned(ctx),
        ))
    }

    fn from_charge(
        charge: Option<KeyCharge<'a>>,
        variables: &[String],
        cache: FormatCache<'a>,
    ) -> Self {
        let tags = variables
            .iter()
            .map(|v| {
                let tag = xml_binding_tag(v);
                debug_assert_eq!(tag.len(), tag.capacity());
                tag.into_boxed_slice()
            })
            .collect();
        Xml {
            tags,
            cache,
            _charge: charge,
        }
    }

    #[inline]
    pub(super) fn cache(&self) -> &FormatCache<'a> {
        &self.cache
    }

    #[inline]
    pub(super) fn cache_mut(&mut self) -> &mut FormatCache<'a> {
        &mut self.cache
    }

    fn tag_len(name: &str) -> usize {
        BINDING_OPEN.len() + xml_escaped_len(name) + BINDING_CLOSE.len()
    }

    /// The bytes [`Xml::new`] charges for the tags of `variables`: each tag's bytes and
    /// the table of their pointers.
    pub(super) fn charged(variables: &[String]) -> u64 {
        let bytes: usize = variables.iter().map(|v| Self::tag_len(v)).sum();
        (bytes + variables.len() * std::mem::size_of::<Box<[u8]>>()) as u64
    }

    /// The document up to the opening of the results element, as one piece.
    pub(super) fn header(out: &mut Explicit<'_, '_>, variables: &[String]) -> Result<()> {
        out.begin_piece();
        out.put(b"<?xml version=\"1.0\"?><sparql xmlns=\"http://www.w3.org/2005/sparql-results#\"><head>")?;
        for v in variables {
            out.put(b"<variable name=\"")?;
            xml_attribute(out, v)?;
            out.put(b"\"/>")?;
        }
        out.put(b"</head><results>")?;
        out.end_piece()
    }

    /// One solution, the bound cells in column order.
    pub(super) fn row(
        &mut self,
        out: &mut Explicit<'_, '_>,
        row: RowView<'_>,
        _width: usize,
    ) -> Result<()> {
        self.write_row(out, &row)
    }

    /// Check the exact row size without allocating or writing any of its output.
    pub(super) fn row_fits(&self, row: &RowView<'_>, remaining: u64) -> bool {
        self.write_row_readonly(&mut SizeLimit::new(remaining), row)
            .is_ok()
    }

    /// The pre-escaped opening tag bytes (`<binding name="name">`) for `column`.
    #[inline]
    pub(super) fn tag_len_at(&self, column: usize) -> usize {
        self.tags[column].len()
    }

    fn write_row(&mut self, out: &mut impl Write, row: &RowView<'_>) -> Result<()> {
        out.write_all(b"<result>")?;
        match row {
            RowView::Dense(terms) => {
                for (c, term) in terms.iter().enumerate() {
                    if let Some(term) = term {
                        self.cell(out, c, term.as_ref())?;
                    }
                }
            }
            #[cfg(test)]
            RowView::Sparse(terms) => {
                for (c, term) in *terms {
                    self.cell(out, *c, term.as_ref().as_ref())?;
                }
            }
            RowView::Cells(cells) => {
                for (c, cell) in *cells {
                    out.write_all(&self.tags[*c])?;
                    write_cell::<XmlFmt>(&mut self.cache, out, cell)?;
                    out.write_all(b"</binding>")?;
                }
            }
            RowView::ScratchCells { cells, raw_keys } => {
                for (c, cell) in *cells {
                    out.write_all(&self.tags[*c])?;
                    let view = cell.as_cell_view(raw_keys);
                    write_cell::<XmlFmt>(&mut self.cache, out, &view)?;
                    out.write_all(b"</binding>")?;
                }
            }
        }
        out.write_all(b"</result>")
    }

    fn write_row_readonly(&self, out: &mut impl Write, row: &RowView<'_>) -> Result<()> {
        out.write_all(b"<result>")?;
        match row {
            RowView::Dense(terms) => {
                for (c, term) in terms.iter().enumerate() {
                    if let Some(term) = term {
                        self.cell(out, c, term.as_ref())?;
                    }
                }
            }
            #[cfg(test)]
            RowView::Sparse(terms) => {
                for (c, term) in *terms {
                    self.cell(out, *c, term.as_ref().as_ref())?;
                }
            }
            RowView::Cells(cells) => {
                for (c, cell) in *cells {
                    out.write_all(&self.tags[*c])?;
                    write_cell_readonly::<XmlFmt>(&self.cache, out, cell)?;
                    out.write_all(b"</binding>")?;
                }
            }
            RowView::ScratchCells { cells, raw_keys } => {
                for (c, cell) in *cells {
                    out.write_all(&self.tags[*c])?;
                    let view = cell.as_cell_view(raw_keys);
                    write_cell_readonly::<XmlFmt>(&self.cache, out, &view)?;
                    out.write_all(b"</binding>")?;
                }
            }
        }
        out.write_all(b"</result>")
    }

    #[inline]
    fn cell(&self, out: &mut impl Write, column: usize, term: TermRef<'_>) -> Result<()> {
        out.write_all(&self.tags[column])?;
        xml_term(out, term)?;
        out.write_all(b"</binding>")
    }

    /// The end of the results element and of the document.
    pub(super) fn footer(out: &mut Explicit<'_, '_>) -> Result<()> {
        out.put(b"</results></sparql>")
    }
}

fn xml_term(out: &mut impl Write, term: TermRef<'_>) -> Result<()> {
    match term {
        TermRef::NamedNode(node) => {
            out.write_all(b"<uri>")?;
            xml_text(out, node.as_str())?;
            out.write_all(b"</uri>")
        }
        TermRef::BlankNode(node) => {
            out.write_all(b"<bnode>")?;
            xml_text(out, node.as_str())?;
            out.write_all(b"</bnode>")
        }
        TermRef::Literal(literal) => {
            out.write_all(b"<literal")?;
            if let Some(language) = literal.language() {
                out.write_all(b" xml:lang=\"")?;
                xml_attribute(out, language)?;
                out.write_all(b"\"")?;
                if let Some(direction) = literal.direction() {
                    out.write_all(match direction {
                        BaseDirection::Ltr => b" its:dir=\"ltr\"",
                        BaseDirection::Rtl => b" its:dir=\"rtl\"",
                    })?;
                    out.write_all(
                        b" xmlns:its=\"http://www.w3.org/2005/11/its\" its:version=\"2.0\"",
                    )?;
                }
            } else if literal.datatype() != xsd::STRING {
                out.write_all(b" datatype=\"")?;
                xml_attribute(out, literal.datatype().as_str())?;
                out.write_all(b"\"")?;
            }
            out.write_all(b">")?;
            xml_literal_value(out, literal.value())?;
            out.write_all(b"</literal>")
        }
        TermRef::Triple(triple) => {
            out.write_all(b"<triple><subject>")?;
            xml_term(out, triple.subject.as_ref().into())?;
            out.write_all(b"</subject><predicate>")?;
            xml_term(out, triple.predicate.as_ref().into())?;
            out.write_all(b"</predicate><object>")?;
            xml_term(out, triple.object.as_ref())?;
            out.write_all(b"</object></triple>")
        }
    }
}

/// Bounded counting `Write` sink used by exact pre-encode size probes.
pub(super) struct SizeLimit {
    remaining: u64,
}

impl SizeLimit {
    #[inline]
    pub(super) fn new(remaining: u64) -> Self {
        Self { remaining }
    }
}

impl Write for SizeLimit {
    #[inline]
    fn write(&mut self, bytes: &[u8]) -> Result<usize> {
        self.write_all(bytes)?;
        Ok(bytes.len())
    }

    #[inline]
    fn write_all(&mut self, bytes: &[u8]) -> Result<()> {
        self.remaining = self
            .remaining
            .checked_sub(bytes.len() as u64)
            .ok_or(io::ErrorKind::WriteZero)?;
        Ok(())
    }

    #[inline]
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

/// The escape quick-xml writes for `b` in text. A reader takes a carriage return as it
/// stands for a line feed, so it is a character reference.
#[inline]
fn xml_escape(b: u8) -> Option<&'static [u8]> {
    Some(match b {
        b'<' => b"&lt;",
        b'>' => b"&gt;",
        b'&' => b"&amp;",
        b'\'' => b"&apos;",
        b'"' => b"&quot;",
        b'\r' => b"&#13;",
        _ => return None,
    })
}

/// The escape quick-xml writes for `b` in an attribute value, where a reader takes a tab
/// or a line feed as it stands for a space.
#[inline]
fn xml_attribute_escape(b: u8) -> Option<&'static [u8]> {
    match b {
        b'\t' => Some(b"&#9;"),
        b'\n' => Some(b"&#10;"),
        _ => xml_escape(b),
    }
}

/// Text, escaped.
fn xml_text(out: &mut impl Write, s: &str) -> Result<()> {
    xml_runs(out, s, xml_escape)
}

/// An attribute value, escaped.
fn xml_attribute(out: &mut impl Write, s: &str) -> Result<()> {
    xml_runs(out, s, xml_attribute_escape)
}

/// `s` with the escapes of `escape`, the runs between them copied whole. Only ASCII bytes
/// are escaped, so a run never splits a character.
#[inline]
fn xml_runs(
    out: &mut impl Write,
    s: &str,
    escape: impl Fn(u8) -> Option<&'static [u8]>,
) -> Result<()> {
    let bytes = s.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        if let Some(escaped) = escape(b) {
            out.write_all(&bytes[start..i])?;
            out.write_all(escaped)?;
            start = i + 1;
        }
    }
    out.write_all(&bytes[start..])
}

/// The character reference sparesults writes for a tab, line feed, carriage return or
/// space at either end of a literal's value.
#[inline]
fn xml_bound_space(b: u8) -> Option<&'static [u8]> {
    Some(match b {
        b'\t' => b"&#9;",
        b'\n' => b"&#10;",
        b'\r' => b"&#13;",
        b' ' => b"&#32;",
        _ => return None,
    })
}

/// A literal's value, its leading and trailing whitespace as character references so that
/// a reader keeps it, and the rest escaped as text. A value of only whitespace is all
/// references.
fn xml_literal_value(out: &mut impl Write, s: &str) -> Result<()> {
    let bytes = s.as_bytes();
    let start = bytes
        .iter()
        .position(|&b| xml_bound_space(b).is_none())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|&b| xml_bound_space(b).is_none())
        .map_or(start, |i| i + 1);
    for &b in &bytes[..start] {
        out.write_all(xml_bound_space(b).unwrap_or_default())?;
    }
    // both ends are ASCII bytes or the ends of the value, so the middle is a whole str
    xml_text(out, &s[start..end])?;
    for &b in &bytes[end..] {
        out.write_all(xml_bound_space(b).unwrap_or_default())?;
    }
    Ok(())
}

/// The length of `s` escaped by [`xml_escaped`].
fn xml_escaped_len(s: &str) -> usize {
    s.bytes()
        .map(|b| xml_attribute_escape(b).map_or(1, <[u8]>::len))
        .sum()
}

/// [`xml_attribute`] into a vector, for the binding tags escaped once per answer.
fn xml_escaped(to: &mut Vec<u8>, s: &str) {
    for &b in s.as_bytes() {
        match xml_attribute_escape(b) {
            Some(escaped) => to.extend_from_slice(escaped),
            None => to.push(b),
        }
    }
}

#[cfg(test)]
mod tests;

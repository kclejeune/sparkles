//! Rows of a TSV, CSV, JSON or XML answer rendered whole ahead of the writer.
//!
//! The decoding of a cursor batch or an eager chunk already formats each distinct term of
//! the base vocabulary once into wire bytes. Rendering goes on to lay out every row, the
//! cells' wire bytes with their separators and the line end, on the Rayon pool, a part of
//! [`TASK_ROWS`] rows per task. The writer then copies each row in one piece instead of
//! looking up and writing each cell, which made it the serial bottleneck of a large
//! answer. The bytes are those the row's encoder writes, except that a JSON row starts
//! with the comma that separates it from the row before, which the first row leaves out.
//!
//! A row with a cell that has no wire bytes, such as a blank node, a triple term or a term
//! of the delta or the query's own vocabulary, is left empty, and the writer writes it from
//! its cells as before. A rendered row is never empty, since it ends with its line end or
//! its closing bracket or tag.
//!
//! Rendering holds a batch's or chunk's output bytes once more. They are an optional
//! reservation, and when the budget declines them the writer keeps the per-cell path.

use super::encode::{
    WireFormat, is_inline_direct_id, json_key, json_key_len, with_inline_term_ref, xml_binding_tag,
    xml_binding_tag_len,
};
use crate::error::Result;
use crate::id::Id;
use crate::sparql::Ctx;
use crate::sparql::ctx::OwnedCharge;
use std::io::Write;
use std::sync::Arc;

/// Rows that one task renders.
pub(in crate::sparql) const TASK_ROWS: usize = 1024;

/// Parts below which the rendering runs on the calling thread.
const PARALLEL_PARTS: usize = 2;

/// The smallest step in which a part reserves memory for its bytes.
const RESERVE_STEP: u64 = 64 << 10;

/// One cell of a row to render.
pub(in crate::sparql) enum Cell<'a> {
    /// unbound: no bytes
    Unbound,
    /// the cell's term in the wire format already
    Wire(&'a [u8]),
    /// an inline literal or blank node, formatted here
    Inline(Id),
    /// a cell without wire bytes, which leaves its row to the writer
    Other,
}

/// The rendered rows of a batch or chunk.
pub(in crate::sparql) struct RenderedRows {
    parts: Vec<Part>,
}

struct Part {
    // Drop the payload before releasing the part's charge.
    bytes: Vec<u8>,
    /// the end of each row's bytes, a row of none left to the writer
    ends: Vec<u32>,
    _charge: OwnedCharge,
}

/// How a row of a format is laid out around its cells' wire bytes.
enum Layout {
    /// TSV and CSV: every cell, bound or not, after a separator but the first, and the
    /// line end
    Separated {
        sep: &'static [u8],
        end: &'static [u8],
    },
    /// JSON: `,{`, the bound cells after their keys and separated by commas, and `}`
    Json { keys: Vec<Vec<u8>> },
    /// XML: `<result>`, the bound cells in their binding elements, and `</result>`
    Xml { tags: Vec<Vec<u8>> },
}

impl Layout {
    fn new(fmt: WireFormat, variables: &[String]) -> Self {
        match fmt {
            WireFormat::Tsv => Layout::Separated {
                sep: b"\t",
                end: b"\n",
            },
            WireFormat::Csv => Layout::Separated {
                sep: b",",
                end: b"\r\n",
            },
            WireFormat::Json => Layout::Json {
                keys: variables.iter().map(|v| json_key(v)).collect(),
            },
            WireFormat::Xml => Layout::Xml {
                tags: variables.iter().map(|v| xml_binding_tag(v)).collect(),
            },
        }
    }

    /// The bytes the layout of `fmt` for `variables` keeps beside the rendered rows,
    /// computed from the names so that they are reserved before the layout is built.
    fn bytes(fmt: WireFormat, variables: &[String]) -> u64 {
        let names = |len: fn(&str) -> usize| {
            variables
                .iter()
                .map(|v| (len(v) + std::mem::size_of::<Vec<u8>>()) as u64)
                .sum::<u64>()
        };
        match fmt {
            WireFormat::Tsv | WireFormat::Csv => 0,
            WireFormat::Json => names(json_key_len),
            WireFormat::Xml => names(xml_binding_tag_len),
        }
    }

    /// What [`Layout::bytes`] reserved for this layout, from the keys or tags built.
    #[cfg(debug_assertions)]
    fn held(&self) -> u64 {
        let names = |v: &[Vec<u8>]| {
            v.iter()
                .map(|k| (k.capacity() + std::mem::size_of::<Vec<u8>>()) as u64)
                .sum::<u64>()
        };
        match self {
            Layout::Separated { .. } => 0,
            Layout::Json { keys } => names(keys),
            Layout::Xml { tags } => names(tags),
        }
    }
}

impl RenderedRows {
    /// Render `rows` rows of a cell per variable of `variables`, `cell(row, column)` giving
    /// each cell, in parts on the pool. `None` when the budget declines the bytes.
    /// `bytes_per_row` is the expected size of a row, from a batch before, and sizes each
    /// part's first reservation.
    pub(in crate::sparql) fn try_new<'c>(
        ctx: &Arc<Ctx>,
        fmt: WireFormat,
        variables: &[String],
        rows: usize,
        bytes_per_row: usize,
        cell: impl Fn(usize, usize) -> Cell<'c> + Sync,
    ) -> Result<Option<Self>> {
        use rayon::prelude::*;
        // the keys or tags, reserved before they are built and while the rows are rendered
        let Some(_layout) = ctx.try_charge_optional(Layout::bytes(fmt, variables)) else {
            return Ok(None);
        };
        let layout = Layout::new(fmt, variables);
        #[cfg(debug_assertions)]
        debug_assert_eq!(layout.held(), Layout::bytes(fmt, variables));
        let width = variables.len();
        let tasks = rows.div_ceil(TASK_ROWS);
        let render = |task: usize| {
            let start = task * TASK_ROWS;
            let range = start..rows.min(start + TASK_ROWS);
            render_part(ctx, fmt, &layout, width, bytes_per_row, range, &cell)
        };
        let built: Vec<Result<Option<Part>>> =
            if tasks >= PARALLEL_PARTS && rayon::current_num_threads() > 1 {
                (0..tasks).into_par_iter().map(render).collect()
            } else {
                (0..tasks).map(render).collect()
            };
        let mut parts = Vec::with_capacity(tasks);
        for part in built {
            match part? {
                Some(part) => parts.push(part),
                None => return Ok(None),
            }
        }
        Ok(Some(Self { parts }))
    }

    /// Row `row` rendered whole, when it was.
    #[inline]
    pub(in crate::sparql) fn row(&self, row: usize) -> Option<&[u8]> {
        let part = self.parts.get(row / TASK_ROWS)?;
        let i = row % TASK_ROWS;
        let start = if i == 0 { 0 } else { part.ends[i - 1] as usize };
        let end = *part.ends.get(i)? as usize;
        (end > start).then(|| &part.bytes[start..end])
    }

    /// The bytes of the rendered rows.
    pub(in crate::sparql) fn bytes(&self) -> usize {
        self.parts.iter().map(|p| p.bytes.len()).sum()
    }
}

fn render_part<'c>(
    ctx: &Arc<Ctx>,
    fmt: WireFormat,
    layout: &Layout,
    width: usize,
    bytes_per_row: usize,
    rows: std::ops::Range<usize>,
    cell: &(impl Fn(usize, usize) -> Cell<'c> + Sync),
) -> Result<Option<Part>> {
    ctx.check()?;
    let ends_bytes = (rows.len() as u64)
        .saturating_mul(std::mem::size_of::<u32>() as u64)
        .saturating_add(256);
    let Some(charge) = OwnedCharge::try_new_optional(ctx, ends_bytes) else {
        return Ok(None);
    };
    let mut out = Arena {
        bytes: Vec::new(),
        charge,
        held: ends_bytes,
        refused: false,
    };
    let expected = bytes_per_row.saturating_mul(rows.len());
    if expected > 0 && out.reserve(expected).is_err() {
        return Ok(None);
    }
    let mut ends = Vec::with_capacity(rows.len());
    for row in rows {
        let start = out.bytes.len();
        match render_row(&mut out, fmt, layout, width, row, cell) {
            Ok(true) => {}
            Ok(false) => out.bytes.truncate(start),
            // a refused or failed rendering leaves the rows to the per-cell path
            Err(_) => return Ok(None),
        }
        let Ok(at) = u32::try_from(out.bytes.len()) else {
            return Ok(None);
        };
        ends.push(at);
    }
    Ok(Some(Part {
        bytes: out.bytes,
        ends,
        _charge: out.charge,
    }))
}

#[inline]
fn render_row<'c>(
    out: &mut Arena,
    fmt: WireFormat,
    layout: &Layout,
    width: usize,
    row: usize,
    cell: &impl Fn(usize, usize) -> Cell<'c>,
) -> std::io::Result<bool> {
    let term = |out: &mut Arena, cell: Cell<'_>| -> std::io::Result<()> {
        match cell {
            Cell::Wire(bytes) => out.write_all(bytes),
            Cell::Inline(id) => {
                debug_assert!(is_inline_direct_id(id));
                match with_inline_term_ref(id, |term| fmt.write_term(out, term)) {
                    Some(written) => written,
                    None => Ok(()),
                }
            }
            Cell::Unbound | Cell::Other => Ok(()),
        }
    };
    match layout {
        Layout::Separated { sep, end } => {
            for column in 0..width {
                if column > 0 {
                    out.write_all(sep)?;
                }
                match cell(row, column) {
                    Cell::Other => return Ok(false),
                    c => term(out, c)?,
                }
            }
            out.write_all(end)?;
        }
        Layout::Json { keys } => {
            out.write_all(b",{")?;
            let mut comma = false;
            for (column, key) in keys.iter().enumerate() {
                match cell(row, column) {
                    Cell::Unbound => continue,
                    Cell::Other => return Ok(false),
                    c => {
                        if std::mem::replace(&mut comma, true) {
                            out.write_all(b",")?;
                        }
                        out.write_all(key)?;
                        term(out, c)?;
                    }
                }
            }
            out.write_all(b"}")?;
        }
        Layout::Xml { tags } => {
            out.write_all(b"<result>")?;
            for (column, tag) in tags.iter().enumerate() {
                match cell(row, column) {
                    Cell::Unbound => continue,
                    Cell::Other => return Ok(false),
                    c => {
                        out.write_all(tag)?;
                        term(out, c)?;
                        out.write_all(b"</binding>")?;
                    }
                }
            }
            out.write_all(b"</result>")?;
        }
    }
    Ok(true)
}

/// The bytes of a part, grown under its charge before they are allocated.
struct Arena {
    bytes: Vec<u8>,
    charge: OwnedCharge,
    /// what the charge holds
    held: u64,
    refused: bool,
}

impl Arena {
    /// Make room for `add` more bytes: the charge covers the new capacity and the old one
    /// while the bytes move, and then the new capacity alone.
    fn reserve(&mut self, add: usize) -> std::io::Result<()> {
        let Some(needed) = self.bytes.len().checked_add(add) else {
            return Err(self.refuse());
        };
        let old = self.bytes.capacity();
        let new = needed.max(old.saturating_mul(2)).max(4096);
        let base = self.held - old as u64;
        let during = base
            .saturating_add(old as u64)
            .saturating_add(new as u64)
            .next_multiple_of(RESERVE_STEP);
        if during > self.held {
            if !self.charge.try_resize_optional(during) {
                return Err(self.refuse());
            }
            self.held = during;
        }
        if self
            .bytes
            .try_reserve_exact(new - self.bytes.len())
            .is_err()
        {
            return Err(self.refuse());
        }
        let after = base.saturating_add(self.bytes.capacity() as u64);
        if self.charge.try_resize_optional(after) {
            self.held = after;
        }
        Ok(())
    }

    fn refuse(&mut self) -> std::io::Error {
        self.refused = true;
        std::io::Error::other("rendered rows declined")
    }
}

impl Write for Arena {
    #[inline]
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.write_all(buf)?;
        Ok(buf.len())
    }

    #[inline]
    fn write_all(&mut self, buf: &[u8]) -> std::io::Result<()> {
        if self.bytes.capacity() - self.bytes.len() < buf.len() {
            self.reserve(buf.len())?;
        }
        self.bytes.extend_from_slice(buf);
        Ok(())
    }

    #[inline]
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

//! Budgeted Arrow large-string frames. Only the detached byte owners cross
//! the C stream boundary. They retain neither a query nor a read snapshot.
use super::{EngineResult, PyQuerySolutions, SolRows};
use oxrdf::Term;
use pyo3::prelude::*;
use sparkles::sparql::depth::with_stack;
use sparkles::sparql::output::{DetachedReservation, OutputBudget, term_depth};
use sparkles::{Error, Result};
use std::fmt::{self, Write};

const FRAME_BYTES: usize = 4 << 20;
const CHECK_INTERVAL: usize = 16 << 10;

fn overflow() -> Error {
    Error::invalid("Arrow output size overflow")
}

fn add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b)
        .filter(|&n| n <= isize::MAX as usize)
        .ok_or_else(overflow)
}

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

    fn term(&mut self, term: &Term) -> Result<()> {
        with_stack(term_depth(term), || write!(self, "{term}"))
            .map_err(|_| self.failure.take().unwrap_or_else(overflow))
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

/// Immutable after construction. Arrow slices share a single foreign buffer
/// whose Python base keeps this allocation and its lease alive together.
#[pyclass(frozen)]
struct Column {
    bytes: Vec<u8>,
    #[pyo3(get)]
    offsets: usize,
    #[pyo3(get)]
    data: usize,
    _credit: DetachedReservation,
}

#[pymethods]
impl Column {
    #[getter]
    fn address(&self) -> usize {
        self.bytes.as_ptr() as usize
    }

    #[getter]
    fn size(&self) -> usize {
        self.bytes.len()
    }
}

fn header(len: usize) -> Result<usize> {
    // Pad the validity bitmap before the i64 offsets.
    add(len.div_ceil(64), add(len, 1)?)?
        .checked_mul(8)
        .ok_or_else(overflow)
}

fn frame(rows: &SolRows, budget: &OutputBudget) -> Result<(usize, Vec<Column>)> {
    let width = rows.width();
    let distinct = rows.batch.decoded.len();
    let workspace = add(
        distinct
            .checked_mul(size_of::<Option<usize>>())
            .ok_or_else(overflow)?,
        width
            .checked_mul(size_of::<Column>())
            .ok_or_else(overflow)?,
    )?;
    let _scratch = budget.reserve(workspace as u64)?;
    let mut lengths = vec![None; distinct];
    let mut payload = 0;
    let mut len = 0;
    let at = |r: usize, c: usize| {
        let id = rows.batch.ids[(rows.start + r) * width + c];
        rows.batch.index.get(&id).copied()
    };
    // Count each distinct value once. Admit a single oversized row only
    // when the complete row fits the query's remaining memory allowance.
    for r in 0..rows.len() {
        budget.check()?;
        let mut next = payload;
        for c in 0..width {
            if c % 256 == 0 {
                budget.check()?;
            }
            let Some(i) = at(r, c) else { continue };
            if lengths[i].is_none() {
                let mut count = Text {
                    budget,
                    bytes: 0,
                    output: None,
                    failure: None,
                };
                if let Some(term) = rows.term(r, c) {
                    count.term(term)?;
                }
                lengths[i] = Some(count.bytes);
            }
            next = add(next, lengths[i].unwrap())?;
        }
        let total = add(
            next,
            header(r + 1)?.checked_mul(width).ok_or_else(overflow)?,
        )?;
        if r != 0 && total > FRAME_BYTES {
            break;
        }
        len += 1;
        payload = next;
        if total >= FRAME_BYTES {
            break;
        }
    }
    let mut columns = Vec::with_capacity(width);
    for c in 0..width {
        budget.check()?;
        let mut size = header(len)?;
        for r in 0..len {
            if let Some(i) = at(r, c) {
                size = add(size, lengths[i].unwrap())?;
            }
        }
        let credit = budget.reserve_detached(add(size, size_of::<Column>())? as u64)?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(size)
            .map_err(|_| Error::invalid("Arrow allocation failed"))?;
        if bytes.capacity() != size {
            return Err(overflow());
        }
        while bytes.len() < size {
            budget.check()?;
            bytes.resize(size.min(bytes.len().saturating_add(CHECK_INTERVAL)), 0);
        }
        let data_start = header(len)?;
        let offsets_start = len.div_ceil(64) * 8;
        let (meta, data) = bytes.split_at_mut(data_start);
        let (validity, offsets) = meta.split_at_mut(offsets_start);
        let mut writer = Text {
            budget,
            bytes: 0,
            output: Some(data),
            failure: None,
        };
        for r in 0..len {
            if r % 64 == 0 {
                budget.check()?;
            }
            if let Some(term) = rows.term(r, c) {
                validity[r / 8] |= 1 << (r % 8);
                writer.term(term)?;
            }
            offsets[(r + 1) * 8..(r + 2) * 8].copy_from_slice(&(writer.bytes as i64).to_ne_bytes());
        }
        if writer.bytes != size - data_start {
            return Err(overflow());
        }
        columns.push(Column {
            bytes,
            offsets: offsets_start,
            data: data_start,
            _credit: credit,
        });
    }
    budget.check()?;
    Ok((len, columns))
}

#[pyclass]
pub(super) struct ArrowSource {
    source: PyQuerySolutions,
    pending: Option<SolRows>,
    budget: OutputBudget,
}

impl ArrowSource {
    pub(super) fn new(source: PyQuerySolutions, budget: OutputBudget) -> Self {
        Self {
            source,
            pending: None,
            budget,
        }
    }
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
        let result = py.detach(|| frame(rows, &self.budget)).py(py)?;
        rows.start += result.0;
        if rows.len() == 0 {
            self.pending = None;
        }
        Ok(Some(result))
    }
}

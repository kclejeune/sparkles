//! A scan or a sequence of membership tests over one captured snapshot.
use crate::errors::{EngineResult, invalid};
use crate::interrupt::{PyCancelToken, parse_deadline};
use crate::query_cursor::quad_bytes;
use crate::terms::{quad_from_py, quad_to_py};
use oxrdf::Quad;
use pyo3::prelude::*;
use pyo3::types::{PyIterator, PyList};
use sparkles::store::Snapshot;
use std::sync::Arc;
use std::time::Instant;

fn scan_batch(
    scan: &mut sparkles::QuadIter,
    mut check: impl FnMut() -> sparkles::Result<()>,
    mut append: impl FnMut(Quad) -> bool,
) -> sparkles::Result<()> {
    // A scan can cross many deleted or filtered keys before yielding an ID.
    // Also check between matches served from an already decoded index block.
    while let Some(ids) = scan.next_ids_checked(&mut check) {
        let ids = ids?;
        check()?;
        if let Some(quad) = scan.snapshot().quad_to_terms(&ids)
            && !append(quad)
        {
            break;
        }
    }
    Ok(())
}

enum Source {
    Scan(Box<sparkles::QuadIter>),
    Probes(Arc<Snapshot>, Py<PyIterator>),
}

#[pyclass(module = "sparkles._sparkles", name = "_QuadBatches")]
pub(crate) struct Batches {
    source: Option<Source>,
    pending: Option<Quad>,
    error: Option<PyErr>,
}

impl Batches {
    fn new(source: Source) -> Self {
        Self {
            source: Some(source),
            pending: None,
            error: None,
        }
    }

    pub(crate) fn scan(scan: sparkles::QuadIter) -> Self {
        Self::new(Source::Scan(Box::new(scan)))
    }

    pub(crate) fn probes(snapshot: Arc<Snapshot>, items: Py<PyIterator>) -> Self {
        Self::new(Source::Probes(snapshot, items))
    }
}

#[pymethods]
impl Batches {
    fn close(&mut self, py: Python<'_>) {
        self.pending = None;
        self.error = None;
        if let Some(source) = self.source.take() {
            // Release the generator on its owning Python worker.
            match source {
                Source::Scan(scan) => py.detach(|| drop(scan)),
                Source::Probes(snapshot, items) => {
                    drop(items);
                    py.detach(|| drop(snapshot));
                }
            }
        }
    }

    fn _next_batch<'py>(
        &mut self,
        py: Python<'py>,
        rows: usize,
        bytes: usize,
        cancel: &PyCancelToken,
        timeout: Option<f64>,
    ) -> PyResult<Option<Bound<'py, PyList>>> {
        if rows == 0 || bytes == 0 {
            return Err(invalid(py, "batch limits must be positive"));
        }
        if let Some(error) = self.error.take() {
            return Err(error);
        }
        let Some(source) = &mut self.source else {
            return Ok(None);
        };
        let deadline = parse_deadline(timeout)?;
        let check = || {
            if cancel.cancelled() {
                Err(sparkles::Error::Cancelled)
            } else if deadline.is_some_and(|d| Instant::now() >= d) {
                Err(sparkles::Error::Timeout)
            } else {
                Ok(())
            }
        };
        let mut batch = Vec::new();
        let mut used: usize = 0;
        // Limit each GIL acquisition even for callers requesting a very large batch.
        let limit = rows.min(1024);
        let pending = self.pending.take();
        let mut append = |q: Quad| {
            let next = used.saturating_add(quad_bytes(&q));
            if !batch.is_empty() && next > bytes {
                self.pending = Some(q);
                return false;
            }
            // A single over-budget quad still makes progress.
            batch.push(q);
            used = next;
            used < bytes && batch.len() < limit
        };
        let more = pending.is_none_or(&mut append);
        match source {
            Source::Scan(scan) => {
                if more {
                    self.error = py
                        .detach(|| scan_batch(scan, check, append))
                        .err()
                        .map(|e| crate::errors::engine(py, e));
                }
                if batch.is_empty() {
                    return self.error.take().map_or(Ok(None), Err);
                }
                let result = PyList::empty(py);
                for q in batch {
                    result.append(quad_to_py(py, q)?)?;
                }
                Ok(Some(result))
            }
            Source::Probes(snapshot, items) => {
                if more {
                    for item in items.bind(py).clone() {
                        check().py(py)?;
                        match item.and_then(|item| quad_from_py(&item)) {
                            Ok(q) => {
                                if !append(q) {
                                    break;
                                }
                            }
                            Err(e) => {
                                self.error = Some(e);
                                break;
                            }
                        }
                    }
                }
                if batch.is_empty() {
                    return self.error.take().map_or(Ok(None), Err);
                }
                let answers = py
                    .detach(|| {
                        batch
                            .into_iter()
                            .map(|q| {
                                check()?;
                                sparkles::embed::contains_quad_in(snapshot, q.as_ref())
                            })
                            .collect::<sparkles::Result<Vec<_>>>()
                    })
                    .py(py)?;
                PyList::new(py, answers).map(Some)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparkles::embed::{GraphMatch, QuadPattern, quads_in};

    #[test]
    fn cancellation_interrupts_a_scan_without_matches() {
        let ds = sparkles::Dataset::memory();
        let data: String = (0..10_000)
            .map(|i| format!("<urn:s{i}> <urn:p> <urn:o> .\n"))
            .collect();
        ds.load_str(&data, oxrdfio::RdfFormat::NTriples).unwrap();
        // The union only includes named graphs. Every stored key is skipped.
        let pattern = QuadPattern {
            graph: GraphMatch::Union,
            ..QuadPattern::any()
        };
        let mut scan = quads_in(ds.snapshot(), &pattern);
        let mut checks = 0;
        let result = scan_batch(
            &mut scan,
            || {
                checks += 1;
                if checks == 3 {
                    Err(sparkles::Error::Cancelled)
                } else {
                    Ok(())
                }
            },
            |_| panic!("unexpected union match"),
        );
        assert!(matches!(result, Err(sparkles::Error::Cancelled)));
        assert_eq!(checks, 3);
        assert!(scan.next_ids().is_none());
    }
}

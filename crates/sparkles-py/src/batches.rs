//! A scan or a sequence of membership tests over one captured snapshot.
use crate::errors::{EngineResult, invalid};
use crate::interrupt::PyCancelToken;
use crate::query_cursor::quad_bytes;
use crate::terms::{quad_from_py, quad_to_py};
use oxrdf::Quad;
use pyo3::prelude::*;
use pyo3::types::{PyIterator, PyList};
use sparkles::store::Snapshot;
use std::sync::Arc;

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
                let error = py.detach(|| {
                    if more {
                        for item in scan.by_ref() {
                            if cancel.cancelled() {
                                return Some(sparkles::Error::Cancelled);
                            }
                            match item {
                                Ok(q) => {
                                    if !append(q) {
                                        break;
                                    }
                                }
                                Err(e) => return Some(e),
                            }
                        }
                    }
                    None
                });
                self.error = error.map(|e| crate::errors::engine(py, e));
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
                        if cancel.cancelled() {
                            return Err(sparkles::Error::Cancelled).py(py);
                        }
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
                                if cancel.cancelled() {
                                    return Err(sparkles::Error::Cancelled);
                                }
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

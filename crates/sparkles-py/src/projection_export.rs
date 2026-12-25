//! `Dataset.algorithms.export_projection`: the nodes and the edges of a graph projection
//! as Arrow streams. The engine writes Arrow IPC messages, and `sparkles._arrow` has
//! pyarrow read them in place.
use crate::errors::{EngineResult, invalid};
use pyo3::prelude::*;
use sparkles::sparql::algoexport::{BatchCursor, ExportTable, IpcMessage, ProjectionExport};
use sparkles::{Error, Result};
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::Instant;

struct Open {
    export: ProjectionExport,
    /// when the last read ended, because the timeout leaves out the time between reads
    idle_since: Instant,
}

/// One projection at one commit. It holds the projection's memory until it is closed.
#[pyclass(module = "sparkles", name = "ProjectionExport", frozen)]
pub struct PyProjectionExport {
    info: serde_json::Value,
    // Taken only while Python is detached, so a reader that waits holds no lock of
    // Python's.
    open: Mutex<Option<Open>>,
}

impl PyProjectionExport {
    pub(crate) fn new(export: ProjectionExport) -> Result<PyProjectionExport> {
        let info = serde_json::to_value(export.info())
            .map_err(|e| Error::invalid(format!("the export cannot be described: {e}")))?;
        Ok(PyProjectionExport {
            info,
            open: Mutex::new(Some(Open {
                export,
                idle_since: Instant::now(),
            })),
        })
    }

    /// Run `f` on the open export.
    fn read<T: Send>(
        &self,
        py: Python<'_>,
        f: impl FnOnce(&ProjectionExport) -> Result<T> + Send,
    ) -> PyResult<T> {
        let read = py
            .detach(|| {
                let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
                let Some(open) = open.as_mut() else {
                    return Ok(None);
                };
                let idle = open.idle_since.elapsed().as_nanos();
                open.export
                    .deadline_pause()
                    .fetch_add(u64::try_from(idle).unwrap_or(u64::MAX), Ordering::Relaxed);
                let out = f(&open.export);
                open.idle_since = Instant::now();
                out.map(Some)
            })
            .py(py)?;
        read.ok_or_else(|| invalid(py, "the projection export is closed"))
    }
}

fn table(export: &Bound<'_, PyProjectionExport>, table: ExportTable) -> PyProjectionTable {
    PyProjectionTable {
        export: export.clone().unbind(),
        table,
    }
}

#[pymethods]
impl PyProjectionExport {
    /// The commit, the numbers of nodes and edges, the direction and the definition.
    #[getter]
    fn info<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        crate::admin::to_py(py, &self.info)
    }

    /// The columns `index` and `node`.
    #[getter]
    fn nodes(slf: &Bound<'_, Self>) -> PyProjectionTable {
        table(slf, ExportTable::Nodes)
    }

    /// The columns `src`, `dst` and, for a projection with weights, `weight`.
    #[getter]
    fn edges(slf: &Bound<'_, Self>) -> PyProjectionTable {
        table(slf, ExportTable::Edges)
    }

    /// Free the projection. Batches that were read stay valid.
    fn close(&self, py: Python<'_>) {
        py.detach(|| {
            let open = self.open.lock().unwrap_or_else(|e| e.into_inner()).take();
            drop(open);
        });
    }

    fn __enter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __exit__(
        &self,
        py: Python<'_>,
        _t: &Bound<'_, PyAny>,
        _v: &Bound<'_, PyAny>,
        _tb: &Bound<'_, PyAny>,
    ) {
        self.close(py);
    }
}

/// One table of an export, which every reader reads from its start.
#[pyclass(module = "sparkles", name = "ProjectionTable", frozen)]
pub struct PyProjectionTable {
    export: Py<PyProjectionExport>,
    table: ExportTable,
}

#[pymethods]
impl PyProjectionTable {
    #[pyo3(signature = (requested_schema=None))]
    fn __arrow_c_stream__<'py>(
        &self,
        py: Python<'py>,
        requested_schema: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let table = self.table;
        let cursor = self.export.get().read(py, move |e| Ok(e.cursor(table)))?;
        let source = ProjectionSource {
            export: self.export.clone_ref(py),
            table,
            cursor,
        };
        py.import("sparkles._arrow")?
            .getattr("projection_stream")?
            .call1((source, requested_schema))
    }
}

/// The messages of one table for `sparkles._arrow`.
#[pyclass]
struct ProjectionSource {
    export: Py<PyProjectionExport>,
    table: ExportTable,
    cursor: BatchCursor,
}

#[pymethods]
impl ProjectionSource {
    fn schema(&self, py: Python<'_>) -> PyResult<Message> {
        let table = self.table;
        let schema = self.export.get().read(py, move |e| e.schema(table))?;
        Ok(Message(schema))
    }

    fn pull(&mut self, py: Python<'_>) -> PyResult<Option<Message>> {
        let cursor = &mut self.cursor;
        let batch = self.export.get().read(py, |e| e.next_batch(cursor))?;
        Ok(batch.map(Message))
    }
}

/// The bytes of one IPC message. The Arrow buffers that point into them keep it alive.
#[pyclass(frozen)]
struct Message(IpcMessage);

#[pymethods]
impl Message {
    #[getter]
    fn address(&self) -> usize {
        self.0.as_ref().as_ptr() as usize
    }

    #[getter]
    fn size(&self) -> usize {
        self.0.as_ref().len()
    }
}

pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyProjectionExport>()?;
    m.add_class::<PyProjectionTable>()?;
    Ok(())
}

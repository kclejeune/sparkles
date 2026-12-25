//! C17 and C33 operations on the dataset that owns this handle.
use crate::{admin, handles::handle, interrupt};
use pyo3::prelude::*;
use sparkles::agent_memory::Operation;

handle!(PyAgentMemory, "AgentMemory");

impl PyAgentMemory {
    fn run<'py>(
        &self,
        py: Python<'py>,
        op: Operation,
        request: &Bound<'py, PyAny>,
        cancel: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let input = admin::dumps_py(request)?;
        let value = if matches!(op, Operation::Assert) {
            let ds = self.write(py)?;
            crate::dataset::check_family_transactions(py, &ds)?;
            interrupt::controlled_write(py, cancel, None, timeout, move |ctl| {
                op.run(&ds, &input, &ctl)
            })?
        } else {
            let ds = self.ds(py)?;
            if op
                .needs_writer_check(&input)
                .map_err(|e| crate::errors::engine(py, e))?
            {
                crate::dataset::check_family_transactions(py, &ds)?;
            }
            interrupt::controlled(py, cancel, None, timeout, move |ctl| {
                op.run(&ds, &input, &ctl)
            })?
        };
        admin::to_py(py, &value)
    }
}

#[pymethods]
impl PyAgentMemory {
    #[pyo3(signature=(request, *, cancel=None, timeout=None))]
    fn recall<'py>(
        &self,
        py: Python<'py>,
        request: &Bound<'py, PyAny>,
        cancel: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, Operation::Recall, request, cancel, timeout)
    }
    #[pyo3(signature=(request, *, cancel=None, timeout=None))]
    fn link_entities<'py>(
        &self,
        py: Python<'py>,
        request: &Bound<'py, PyAny>,
        cancel: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, Operation::Link, request, cancel, timeout)
    }
    #[pyo3(signature=(request, *, cancel=None, timeout=None))]
    fn entity_timeline<'py>(
        &self,
        py: Python<'py>,
        request: &Bound<'py, PyAny>,
        cancel: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, Operation::Timeline, request, cancel, timeout)
    }
    #[pyo3(signature=(request, *, cancel=None, timeout=None))]
    fn assert_facts<'py>(
        &self,
        py: Python<'py>,
        request: &Bound<'py, PyAny>,
        cancel: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, Operation::Assert, request, cancel, timeout)
    }
    #[pyo3(signature=(request, *, cancel=None, timeout=None))]
    fn shape_template<'py>(
        &self,
        py: Python<'py>,
        request: &Bound<'py, PyAny>,
        cancel: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, Operation::Template, request, cancel, timeout)
    }
}

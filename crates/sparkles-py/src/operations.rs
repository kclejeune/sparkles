//! Durable job and protected merge handles for trusted local datasets.
use crate::{admin, errors::EngineResult, handles::handle};
use pyo3::prelude::*;
use serde_json::{Value, json};

handle!(PyJobs, "Jobs");
impl PyJobs {
    fn call<'py>(&self, py: Python<'py>, op: &str, args: Value) -> PyResult<Bound<'py, PyAny>> {
        let ds = if crate::services::writes(op) {
            self.write(py)?
        } else {
            self.ds(py)?
        };
        crate::dataset::check_family_transactions(py, &ds)?;
        let result = py
            .detach(|| crate::services::run(&ds, op, &args, &Default::default()))
            .py(py)?;
        admin::to_py(py, &result)
    }

    /// [`call`](Self::call) of a write under the caller's token and timeout. A write that
    /// committed returns its result even if it is cancelled afterwards.
    fn call_controlled<'py>(
        &self,
        py: Python<'py>,
        op: &'static str,
        args: Value,
        cancel: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.write(py)?;
        crate::dataset::check_family_transactions(py, &ds)?;
        let extra = crate::interrupt::additional(cancel)?;
        let result = crate::interrupt::controlled_write(py, cancel, None, timeout, move |ctl| {
            crate::services::run_with_cancellation(&ds, op, &args, &ctl, extra)
        })?;
        admin::to_py(py, &result)
    }
}
#[pymethods]
impl PyJobs {
    fn settings<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.call(py, "jobs.settings", json!({}))
    }
    #[pyo3(signature=(settings))]
    fn configure<'py>(
        &self,
        py: Python<'py>,
        settings: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.call(
            py,
            "jobs.configure",
            json!({"settings":admin::from_py::<Value>(settings,"settings")?}),
        )
    }
    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature=(definition,payload,idempotency_key,*,checkpoint=None,inputs=None,message=None))]
    fn submit<'py>(
        &self,
        py: Python<'py>,
        definition: &str,
        payload: &Bound<'py, PyAny>,
        idempotency_key: &str,
        checkpoint: Option<&str>,
        inputs: Option<&Bound<'py, PyAny>>,
        message: Option<&str>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let payload = admin::from_py::<Value>(payload, "payload")?;
        let inputs = inputs
            .map(|v| admin::from_py::<Value>(v, "inputs"))
            .transpose()?;
        self.call(
            py,
            "jobs.submit",
            json!({
                "definition": definition, "payload": payload, "idempotencyKey": idempotency_key,
                "checkpoint":checkpoint, "inputs":inputs, "message":message
            }),
        )
    }
    #[pyo3(signature=(state=None,definition=None,limit=None,cursor=None))]
    fn list<'py>(
        &self,
        py: Python<'py>,
        state: Option<&str>,
        definition: Option<&str>,
        limit: Option<u64>,
        cursor: Option<u64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.call(
            py,
            "jobs.list",
            json!({"state":state,"definition":definition,"limit":limit,"cursor":cursor}),
        )
    }
    #[pyo3(signature=(run))]
    fn get<'py>(&self, py: Python<'py>, run: &str) -> PyResult<Bound<'py, PyAny>> {
        self.call(py, "jobs.get", json!({"run":run}))
    }
    #[pyo3(signature=(run))]
    fn cancel<'py>(&self, py: Python<'py>, run: &str) -> PyResult<Bound<'py, PyAny>> {
        self.call(py, "jobs.cancel", json!({"run":run}))
    }
    #[pyo3(signature=(run,idempotency_key))]
    fn retry<'py>(
        &self,
        py: Python<'py>,
        run: &str,
        idempotency_key: &str,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.call(
            py,
            "jobs.retry",
            json!({"run":run,"idempotencyKey":idempotency_key}),
        )
    }
    /// Lease one eligible run of a `quads` definition, or return `None`.
    #[pyo3(signature=(definitions=None))]
    fn claim<'py>(
        &self,
        py: Python<'py>,
        definitions: Option<Vec<String>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.call(py, "jobs.claim", json!({"definitions":definitions}))
    }
    #[pyo3(signature=(run,token,*,extend_ms=None,expected_version=None))]
    fn renew<'py>(
        &self,
        py: Python<'py>,
        run: &str,
        token: &str,
        extend_ms: Option<u64>,
        expected_version: Option<u64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.call(
            py,
            "jobs.renew",
            json!({"run":run,"token":token,"extendMs":extend_ms,"expectedVersion":expected_version}),
        )
    }
    /// Commit a run's result with its checkpoint and outbox deliveries.
    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature=(run,token,operation,*,insert=None,delete=None,checkpoint=None,message=None,deliveries=None,expected_version=None,cancel=None,timeout=None))]
    fn publish<'py>(
        &self,
        py: Python<'py>,
        run: &str,
        token: &str,
        operation: &str,
        insert: Option<Vec<String>>,
        delete: Option<Vec<String>>,
        checkpoint: Option<&str>,
        message: Option<&str>,
        deliveries: Option<&Bound<'py, PyAny>>,
        expected_version: Option<u64>,
        cancel: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let deliveries = deliveries
            .map(|v| admin::from_py::<Value>(v, "deliveries"))
            .transpose()?;
        self.call_controlled(
            py,
            "jobs.publish",
            json!({
                "run":run, "token":token, "operation":operation, "insert":insert, "delete":delete,
                "checkpoint":checkpoint, "message":message, "deliveries":deliveries,
                "expectedVersion":expected_version
            }),
            cancel,
            timeout,
        )
    }
    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature=(run,token,reason,*,transient=false,retry_after_ms=None,expected_version=None))]
    fn fail<'py>(
        &self,
        py: Python<'py>,
        run: &str,
        token: &str,
        reason: &str,
        transient: bool,
        retry_after_ms: Option<u64>,
        expected_version: Option<u64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.call(
            py,
            "jobs.fail",
            json!({
                "run":run, "token":token, "reason":reason, "transient":transient,
                "retryAfterMs":retry_after_ms, "expectedVersion":expected_version
            }),
        )
    }
    /// Resume selected runs that a restore paused, or report the recovery.
    #[pyo3(signature=(runs=None))]
    fn resume<'py>(
        &self,
        py: Python<'py>,
        runs: Option<Vec<String>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.call(py, "jobs.resume", json!({"runs":runs}))
    }
    #[pyo3(signature=(id,*,discard))]
    fn resolve_delivery<'py>(
        &self,
        py: Python<'py>,
        id: &str,
        discard: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.call(
            py,
            "jobs.resolveDelivery",
            json!({"id":id,"discard":discard}),
        )
    }
    #[pyo3(signature=(after=None,limit=None))]
    fn deliveries<'py>(
        &self,
        py: Python<'py>,
        after: Option<&str>,
        limit: Option<u64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.call(py, "jobs.deliveries", json!({"after":after,"limit":limit}))
    }
    fn recurring<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.call(py, "jobs.recurring", json!({}))
    }
    #[pyo3(signature=(name,definition))]
    fn put_recurring<'py>(
        &self,
        py: Python<'py>,
        name: &str,
        definition: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.call(
            py,
            "jobs.putRecurring",
            json!({"name":name,"definition":admin::from_py::<Value>(definition,"definition")?}),
        )
    }
    #[pyo3(signature=(name,paused))]
    fn pause_recurring<'py>(
        &self,
        py: Python<'py>,
        name: &str,
        paused: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.call(
            py,
            "jobs.pauseRecurring",
            json!({"name":name,"paused":paused}),
        )
    }
    #[pyo3(signature=(name))]
    fn delete_recurring<'py>(&self, py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyAny>> {
        self.call(py, "jobs.deleteRecurring", json!({"name":name}))
    }
}
handle!(PyGate, "Gate");
impl PyGate {
    fn call<'py>(
        &self,
        py: Python<'py>,
        op: &'static str,
        args: Value,
        cancel: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let writes = crate::services::writes(op);
        let ds = if writes {
            self.write(py)?
        } else {
            self.ds(py)?
        };
        crate::dataset::check_family_transactions(py, &ds)?;
        let extra = crate::interrupt::additional(cancel)?;
        let run = move |ctl: sparkles::task::Control| {
            crate::services::run_with_cancellation(&ds, op, &args, &ctl, extra)
        };
        let result = if writes {
            crate::interrupt::controlled_write(py, cancel, None, timeout, run)?
        } else {
            crate::interrupt::controlled(py, cancel, None, timeout, run)?
        };
        admin::to_py(py, &result)
    }
}
#[pymethods]
impl PyGate {
    #[pyo3(signature=(branch, *, cancel=None, timeout=None))]
    fn get<'py>(
        &self,
        py: Python<'py>,
        branch: &str,
        cancel: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.call(py, "gate.get", json!({"branch":branch}), cancel, timeout)
    }
    #[pyo3(signature=(branch, suites, *, cancel=None, timeout=None))]
    fn set<'py>(
        &self,
        py: Python<'py>,
        branch: &str,
        suites: Vec<String>,
        cancel: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.call(
            py,
            "gate.set",
            json!({"branch":branch,"suites":suites}),
            cancel,
            timeout,
        )
    }
    #[pyo3(signature=(branch, after=None, limit=None, *, cancel=None, timeout=None))]
    fn runs<'py>(
        &self,
        py: Python<'py>,
        branch: &str,
        after: Option<u64>,
        limit: Option<u64>,
        cancel: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.call(
            py,
            "gate.runs",
            json!({"branch":branch,"after":after,"limit":limit}),
            cancel,
            timeout,
        )
    }
    #[pyo3(signature=(request, *, cancel=None, timeout=None))]
    fn merge<'py>(
        &self,
        py: Python<'py>,
        request: &Bound<'py, PyAny>,
        cancel: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.call(
            py,
            "gate.merge",
            admin::from_py::<Value>(request, "request")?,
            cancel,
            timeout,
        )
    }
}
pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyJobs>()?;
    m.add_class::<PyGate>()
}

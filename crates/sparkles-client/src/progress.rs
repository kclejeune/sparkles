//! Observe an index or background task under one absolute deadline. The wait
//! controls cover requests, retries and intervals. They never cancel the job.
use crate::{CancellationToken, Client, Dataset, Error, Result, Task, client::read_typed, routes};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct WaitOptions {
    pub interval: Duration,
    pub deadline: Instant,
    pub cancel: CancellationToken,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitState {
    Ready,
    Missing,
    Failed,
    Cancelled,
    TimedOut,
}

#[derive(Clone, Debug)]
pub struct Observation<T> {
    pub state: WaitState,
    pub last: Option<T>,
}

#[derive(Clone, Debug)]
pub enum Index {
    Vector(String),
    Text,
    Geo,
}

#[derive(Clone, Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexStatus {
    pub state: Option<String>,
    pub enabled: Option<bool>,
    pub name: Option<String>,
    pub progress: Option<f64>,
    pub message: Option<String>,
    pub generation: Option<String>,
    pub pending_config: Option<serde_json::Value>,
    /// Additional fields specific to the kind of index, such as its build counters.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

async fn observe<T, F: Future<Output = Result<T>>>(
    opts: &WaitOptions,
    mut request: impl FnMut() -> F,
    mut progress: impl FnMut(&T),
    inspect: impl Fn(&T) -> Option<WaitState>,
) -> Result<Observation<T>> {
    let mut last = None;
    let deadline = tokio::time::Instant::from_std(opts.deadline);
    let state = loop {
        let sample = async {
            if last.is_some() {
                tokio::time::sleep(opts.interval).await;
            }
            request().await
        };
        let value = tokio::select! {
            biased;
            _ = opts.cancel.cancelled() => break WaitState::Cancelled,
            _ = tokio::time::sleep_until(deadline) => break WaitState::TimedOut,
            result = sample => match result {
                Ok(v) => v,
                Err(e) if e.status() == Some(404) => break WaitState::Missing,
                Err(Error::Deadline(_) | Error::TransferIdle(_)) => break WaitState::TimedOut,
                Err(Error::Cancelled) => break WaitState::Cancelled,
                Err(e) => return Err(e),
            }
        };
        let state = inspect(&value);
        progress(&value);
        if state == Some(WaitState::Missing) {
            break WaitState::Missing;
        }
        last = Some(value);
        if let Some(state) = state {
            break state;
        }
    };
    Ok(Observation { state, last })
}

impl Client {
    /// Poll a task such as a manual compaction, reporting each successful read.
    pub async fn wait_for_task_with(
        &self,
        id: &str,
        opts: &WaitOptions,
        progress: impl FnMut(&Task),
    ) -> Result<Observation<Task>> {
        observe(
            opts,
            || self.task(id),
            progress,
            |t| match t.state.as_str() {
                "queued" | "running" => None,
                "done" if t.success != Some(false) => Some(WaitState::Ready),
                "cancelled" => Some(WaitState::Cancelled),
                _ => Some(WaitState::Failed),
            },
        )
        .await
    }
}

impl Dataset {
    /// Start a compaction and return its task immediately.
    pub async fn compact(&self) -> Result<Task> {
        let req = self
            .client
            .op_req(&routes::COMPACT, &[("ds", self.name())])?;
        read_typed(self.client.send(req).await?).await
    }

    pub async fn index_status(&self, index: &Index) -> Result<IndexStatus> {
        let ds = ("ds", self.name());
        let req = match index {
            Index::Vector(name) => self
                .client
                .op_req(&routes::VECTOR_STATUS, &[ds, ("name", name)])?,
            Index::Text => self.client.op_req(&routes::TEXT_STATUS, &[ds])?,
            Index::Geo => self.client.op_req(&routes::GEO_STATUS, &[ds])?,
        };
        read_typed(self.client.send(req).await?).await
    }

    /// Follow builds and recovery retries until ready. A stale text index
    /// reports `WaitState::Failed` with its last diagnostic.
    pub async fn wait_for_index(
        &self,
        index: &Index,
        opts: &WaitOptions,
        progress: impl FnMut(&IndexStatus),
    ) -> Result<Observation<IndexStatus>> {
        observe(
            opts,
            || self.index_status(index),
            progress,
            |s| {
                if s.enabled == Some(false) {
                    return Some(WaitState::Missing);
                }
                match s.state.as_deref() {
                    Some("building" | "rebuilding") => None,
                    Some("ready") if s.pending_config.is_some() => None,
                    Some("ready") => Some(WaitState::Ready),
                    _ => Some(WaitState::Failed),
                }
            },
        )
        .await
    }
}

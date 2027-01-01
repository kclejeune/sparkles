//! Bounded Tier-1 OTLP collector. A single writer owns each collector's commit order.
mod mapping;
pub mod ontology;
mod sampler;
mod wire;

pub use opentelemetry_proto::tonic as proto;
use parking_lot::Mutex;
pub use prost::Message;
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{Notify, oneshot},
    task::JoinHandle,
    time::{Instant, MissedTickBehavior},
};
pub use tonic;
pub use wire::Signal;

#[derive(Clone, Debug)]
pub struct Config {
    pub tail: Duration,
    pub interval: Duration,
    pub normal_percent: u8,
    pub outlier: Duration,
    pub max_quads: usize,
    /// Includes pending traces, topology and the batch awaiting the writer.
    pub capacity: usize,
    pub priority_reserve: usize,
    /// Maximum size of a single encoded export.
    pub payload: usize,
    pub partial: bool,
    pub redact: Vec<regex::Regex>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            tail: Duration::from_secs(15),
            interval: Duration::from_secs(2),
            normal_percent: 3,
            outlier: Duration::from_secs(5),
            max_quads: 25_000,
            capacity: 128 << 20,
            priority_reserve: 16 << 20,
            payload: 1 << 20,
            partial: true,
            redact: vec![],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Busy,
    Commit,
}

#[derive(Clone)]
pub struct Collector(Arc<Inner>);
struct Inner {
    config: Config,
    state: Mutex<sampler::State>,
    flush: Notify,
}

/// Dropping this guard requests a drain. Await shutdown to observe the final commit.
#[must_use]
pub struct Worker {
    collector: Collector,
    stop: oneshot::Sender<()>,
    task: JoinHandle<Result<(), Error>>,
}
impl Worker {
    /// The collector that this worker drains, for metric registration.
    pub fn collector(&self) -> &Collector {
        &self.collector
    }
    pub async fn shutdown(self) -> Result<(), Error> {
        let _ = self.stop.send(());
        self.task.await.map_err(|_| Error::Commit)?
    }
}

/// Closes admission however the worker ends, including a panic or an aborted task.
struct Exit {
    inner: Arc<Inner>,
    failed: bool,
}
impl Drop for Exit {
    fn drop(&mut self) {
        self.inner.state.lock().exited(self.failed)
    }
}

impl Collector {
    /// The callback receives one complete INSERT DATA update per durability fence.
    /// It must return success only after publication. Failed writes retry in order.
    pub fn start<F, Fut>(config: Config, write: F) -> Result<(Self, Worker), Error>
    where
        F: FnMut(String) -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), Error>> + Send + 'static,
    {
        if !(Duration::from_secs(10)..=Duration::from_secs(30)).contains(&config.tail)
            || !(Duration::from_secs(1)..=Duration::from_secs(5)).contains(&config.interval)
            || !(1..=5).contains(&config.normal_percent)
            || config.max_quads == 0
            || config.priority_reserve == 0
            || config.priority_reserve >= config.capacity
            || config.payload == 0
            || config.payload > u32::MAX as usize
        {
            return Err(Error::Invalid);
        }
        let (stop, mut stopped) = oneshot::channel();
        let this = Self(Arc::new(Inner {
            config,
            state: Mutex::default(),
            flush: Notify::new(),
        }));
        let inner = this.0.clone();
        let exit = Exit {
            inner: inner.clone(),
            failed: true,
        };
        let task = tokio::spawn(async move {
            // Locals drop in reverse order, so the guard releases staged records
            // before the callback releases any memory reservation it holds.
            let mut write = write;
            let mut exit = exit;
            let interval = inner.config.interval;
            let mut timer = tokio::time::interval_at(Instant::now() + interval, interval);
            timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
            let mut closing = false;
            loop {
                if !closing {
                    tokio::select! {
                        _ = &mut stopped => closing=true,
                        _ = timer.tick() => (),
                        _ = inner.flush.notified() => (),
                    }
                }
                let batch = inner
                    .state
                    .lock()
                    .take(&inner.config, Instant::now(), closing);
                let Some((update, charge)) = batch else {
                    if closing {
                        exit.failed = false;
                        return Ok(());
                    }
                    continue;
                };
                loop {
                    if write(update.clone()).await.is_ok() {
                        inner.state.lock().committed(charge);
                        break;
                    }
                    inner.state.lock().blocked = true;
                    if closing {
                        return Err(Error::Commit);
                    }
                    tokio::select! {
                        _ = &mut stopped => closing=true,
                        _ = tokio::time::sleep(interval) => (),
                    }
                }
                if inner.state.lock().full(&inner.config) {
                    inner.flush.notify_one()
                }
            }
        });
        let collector = this.clone();
        Ok((
            this,
            Worker {
                collector,
                stop,
                task,
            },
        ))
    }

    fn admit(&self, batch: mapping::Batch, signal: Signal) -> Result<i64, Error> {
        let mut state = self.0.state.lock();
        let n = state.accept(&self.0.config, batch, signal, Instant::now())?;
        if state.full(&self.0.config) {
            self.0.flush.notify_one()
        }
        Ok(n)
    }

    /// Whether a writer remains to commit new exports. Receivers check this before
    /// they read or decode a payload.
    pub fn is_available(&self) -> bool {
        !self.0.state.lock().closed()
    }

    pub fn prometheus(&self) -> String {
        self.0.state.lock().metrics()
    }
}

#[cfg(test)]
mod tests;

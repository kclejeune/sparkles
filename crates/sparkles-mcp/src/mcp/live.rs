//! A session owns the subscriptions it creates. Notification polls peek at the
//! next event even when earlier ones are still awaiting delivery.
use super::{McpServer, Outcome, errors::ToolError, tools::Tools};
use crate::{
    auth::{Endpoint, Principal},
    state::Dataset,
};
use futures_util::FutureExt;
use parking_lot::Mutex;
use serde::{Serialize, Serializer, ser::SerializeMap};
use serde_json::json;
use sparkles::incr::live::QueuedEvent;
use sparkles::incr::{LiveEvent, LiveOptions, LiveQuery, LiveRow};
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use uuid::Uuid;

pub(super) type Watches = Arc<Mutex<HashMap<String, Arc<Mutex<Watch>>>>>;
pub(super) struct Watch {
    owner: Principal,
    dataset: std::sync::Weak<Dataset>,
    identity: (String, u64),
    stamp: Option<(u64, Option<String>)>,
    _permit: sparkles_runtime::server_memory::transfer::Subscriber,
    live: LiveQuery,
    pending: VecDeque<QueuedEvent>,
    // Allocate a channel only if another stdio read arrives before settlement.
    // Dropping the sender wakes every reader waiting for this page.
    reading: Option<std::cell::OnceCell<tokio::sync::watch::Sender<()>>>,
    generation: u64,
}

// Encoding alone does not commit delivery. The stdio writer or the shared
// SSE frame hook holds a reference until handoff or cancellation. Dropping
// an undelivered response preserves the page or retires the unseen watch.
pub(super) struct Delivery {
    watches: Watches,
    action: Mutex<Option<Action>>,
    encoded: AtomicBool,
    cancelled: Arc<AtomicBool>,
}

enum Action {
    Created(String),
    Read(String, usize),
}

impl Delivery {
    pub(super) fn encoded(&self) {
        self.encoded.store(true, Ordering::Release);
    }

    pub(super) fn arm(self: &Arc<Self>, slot: &super::retained::ResponseSlot) {
        let delivery = self.clone();
        slot.arm_cancel_hook(move || delivery.cancelled.store(true, Ordering::Release));
    }

    // A transport may retain its hook for the fallback frame. Release the
    // undeliverable watch or page before the client sees the encoding error.
    pub(super) fn refused(&self) {
        self.finish(false);
    }

    fn finish(&self, success: bool) {
        let action = self.action.lock().take();
        match action {
            Some(Action::Created(uri)) if !success => {
                self.watches.lock().remove(&uri);
            }
            Some(Action::Read(uri, count)) => {
                let entry = self.watches.lock().get(&uri).cloned();
                if let Some(entry) = entry {
                    let mut watch = entry.lock();
                    let reading = watch.reading.take();
                    if success {
                        watch.pending.drain(..count);
                        if watch.pending.is_empty() && watch.live.is_closed() {
                            self.watches.lock().remove(&uri);
                        }
                    } else {
                        // Another notification lets the client retry this page.
                        watch.generation += 1;
                    }
                    drop(watch);
                    drop(reading);
                }
            }
            _ => {}
        }
    }
}

impl Drop for Delivery {
    fn drop(&mut self) {
        self.finish(
            self.encoded.load(Ordering::Acquire) && !self.cancelled.load(Ordering::Acquire),
        );
    }
}

impl McpServer {
    pub(super) fn track_delivery(&mut self, cancel: Arc<AtomicBool>) -> Arc<Delivery> {
        let delivery = Arc::new(Delivery {
            watches: self.live.clone(),
            action: Mutex::default(),
            encoded: AtomicBool::new(false),
            cancelled: cancel,
        });
        self.delivery = Some(delivery.clone());
        delivery
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.live.close();
    }
}

impl Tools<'_> {
    pub(super) fn watch(
        &self,
        ds: &Arc<Dataset>,
        query: String,
        after: Option<u64>,
    ) -> Result<Outcome, ToolError> {
        let p = &self.call.principal;
        if self.cfg().http
            && !self
                .call
                .headers
                .as_ref()
                .is_some_and(|h| h.contains_key("mcp-session-id"))
        {
            return Err(ToolError::bad_argument(
                "watch_query needs a stateful session",
            ));
        }
        if query.len() > 65536 {
            return Err(ToolError::bad_argument("live query exceeds 65536 bytes"));
        }
        let st = &self.server.state;
        let identity = ds
            .store
            .branch_identity()
            .ok_or_else(|| ToolError::bad_argument("branch unavailable"))?;
        let access = p.view(&ds.name, Endpoint::Query);
        let stamp = access
            .as_ref()
            .filter(|a| !a.reads_everything())
            .map(|_| ds.store.snapshot().evidence_visibility_stamp());
        let permit = st
            .admission
            .subscribe(
                p.rate_key(),
                if p.is_local() {
                    st.views_options.max_live
                } else {
                    st.views_options.max_live_per_principal
                },
            )
            .map_err(super::errors::from_api)?;
        let opts = LiveOptions {
            after,
            max_memory_bytes: self.cfg().query_memory_bytes,
            principal: (!p.is_local()).then(|| p.rate_key()),
            ..Default::default()
        };
        let live = ds
            .dataset
            .live_as(&query, access, &opts)
            .map_err(|e| self.server.call_error(self.call, e))?;
        let uri = format!("sparkles://{}/live/{}", ds.name, Uuid::new_v4());
        let watch = Watch {
            owner: p.clone(),
            dataset: Arc::downgrade(ds),
            identity,
            stamp,
            _permit: permit,
            live,
            pending: VecDeque::new(),
            reading: None,
            generation: 0,
        };
        self.server
            .live
            .lock()
            .insert(uri.clone(), Arc::new(Mutex::new(watch)));
        if let Some(delivery) = &self.server.delivery {
            *delivery.action.lock() = Some(Action::Created(uri.clone()));
        }
        Ok(Outcome::Structured(json!({"dataset":ds.name,"uri":uri})))
    }
}

// Borrow the queued rows until the last byte has been written. In particular, a
// large literal must not allocate an unbounded intermediate JSON document.
struct Term<'a>(&'a oxrdf::Term);
impl Serialize for Term<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self.0)
    }
}
struct Terms<'a>(&'a LiveRow);
impl Serialize for Terms<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.0.terms.iter().map(|t| t.as_ref().map(Term)))
    }
}
struct Rows<'a>(&'a [LiveRow]);
impl Serialize for Rows<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.0.iter().map(|r| (Terms(r), r.count, r.position)))
    }
}

struct Event<'a>(&'a LiveEvent);
impl Serialize for Event<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(None)?;
        if let Some(commit) = self.0.commit() {
            m.serialize_entry("commit", &commit)?;
        }
        match self.0 {
            LiveEvent::Snapshot {
                vars,
                rows,
                value,
                reset,
                ..
            } => {
                m.serialize_entry("event", if *reset { "reset" } else { "snapshot" })?;
                m.serialize_entry("columns", &**vars)?;
                m.serialize_entry("rows", &Rows(rows))?;
                m.serialize_entry("value", value)?;
            }
            LiveEvent::Diff {
                from,
                added,
                removed,
                ..
            } => {
                m.serialize_entry("event", "diff")?;
                m.serialize_entry("from", from)?;
                m.serialize_entry("added", &Rows(added))?;
                m.serialize_entry("removed", &Rows(removed))?;
            }
            LiveEvent::Value { from, value, .. } => {
                m.serialize_entry("event", "diff")?;
                m.serialize_entry("from", from)?;
                m.serialize_entry("value", value)?;
            }
            LiveEvent::Error { code, message } => {
                m.serialize_entry("event", "error")?;
                m.serialize_entry("code", code)?;
                m.serialize_entry("message", message)?;
            }
        }
        m.end()
    }
}

struct Limited<'a> {
    out: &'a mut Vec<u8>,
    limit: usize,
}
impl std::io::Write for Limited<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.out.len()) {
            return Err(std::io::Error::other("live event exceeds resource budget"));
        }
        self.out.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl McpServer {
    /// Subscribe under the watch lock on a blocking thread. Only the receiver
    /// crosses back to the runtime while the previous page settles.
    pub(super) async fn wait_for_live_read(&self, uri: &str) -> Result<(), tokio::task::JoinError> {
        let server = self.clone();
        let uri = uri.to_owned();
        let pending = tokio::task::spawn_blocking(move || server.pending_live_read(&uri)).await?;
        if let Some(mut pending) = pending {
            // Settlement drops the sender without publishing a value.
            let _ = pending.changed().await;
        }
        Ok(())
    }

    pub(super) fn pending_live_read(&self, uri: &str) -> Option<tokio::sync::watch::Receiver<()>> {
        let entry = self.live.lock().get(uri)?.clone();
        let watch = entry.lock();
        let reading = watch.reading.as_ref()?;
        Some(
            reading
                .get_or_init(|| tokio::sync::watch::Sender::new(()))
                .subscribe(),
        )
    }

    pub(super) fn live_resource(
        &self,
        uri: &str,
        p: &Principal,
        ds: &Arc<Dataset>,
        read: bool,
    ) -> Option<(u64, String)> {
        let entry = self.live.lock().get(uri)?.clone();
        let mut w = entry.lock();
        if w.owner.access_id() != p.access_id()
            || !p.can_at(&ds.name, Endpoint::Query, crate::auth::Level::Read)
        {
            return None;
        }
        let current = |w: &Watch| {
            w.dataset.ptr_eq(&Arc::downgrade(ds))
                && ds.store.branch_identity().as_ref() == Some(&w.identity)
                && self.state.opening_current(ds)
                && self.state.access_current(&w.owner)
                && self.state.access_current(p)
                && w.stamp.as_ref().is_none_or(|stamp| {
                    stamp.1.as_deref() != Some("unavailable")
                        && *stamp == ds.store.snapshot().evidence_visibility_stamp()
                })
        };
        if !current(&w) {
            self.live.lock().remove(uri);
            return None;
        }
        if w.reading.is_some() {
            // Do not let a concurrent reader advance past an uncommitted page.
            return (!read).then(|| (w.generation, String::new()));
        }
        const PAGE: usize = 128;
        let mut out = br#"{"events":["#.to_vec();
        let start = out.len();
        let mut remaining = self.cfg().max_rows;
        let mut consumed = 0;
        for _ in 0..PAGE {
            if (!read || consumed == w.pending.len())
                && let Some(next) = w.live.recv_leased().now_or_never().flatten()
            {
                // A notification-only client must not grow an unlimited second
                // queue. Resynchronize on overflow just like the engine queue.
                if w.pending.len() >= PAGE && !matches!(next.event, LiveEvent::Error { .. }) {
                    w.pending.clear();
                    drop(next);
                    w.live.request_reset();
                } else {
                    w.pending.push_back(next);
                }
                w.generation += 1;
            }
            if !read {
                break;
            }
            let Some(next) = w.pending.get(consumed) else {
                break;
            };
            let count = match &next.event {
                LiveEvent::Snapshot { rows, .. } => rows.len(),
                LiveEvent::Diff { added, removed, .. } => added.len().saturating_add(removed.len()),
                _ => 1,
            };
            let before = out.len();
            if before > start {
                out.push(b',');
            }
            let writer = Limited {
                out: &mut out,
                limit: self.cfg().max_bytes.saturating_sub(2),
            };
            if count > remaining || serde_json::to_writer(writer, &Event(&next.event)).is_err() {
                out.truncate(before);
                if before > start {
                    break;
                }
                self.live.lock().remove(uri);
                return None;
            }
            remaining -= count;
            consumed += 1;
        }
        out.extend_from_slice(b"]}");
        if !current(&w) {
            self.live.lock().remove(uri);
            return None;
        }
        if read {
            if let Some(delivery) = &self.delivery {
                w.reading = Some(Default::default());
                *delivery.action.lock() = Some(Action::Read(uri.to_owned(), consumed));
            } else {
                w.pending.drain(..consumed);
                if w.pending.is_empty() && w.live.is_closed() {
                    self.live.lock().remove(uri);
                }
            }
        }
        Some((w.generation, String::from_utf8(out).ok()?))
    }
}

//! A session owns the subscriptions it creates. Notification polls peek at the
//! first unread event, leaving it for resources/read.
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
use std::{collections::HashMap, sync::Arc};
use uuid::Uuid;

pub(super) type Watches = Arc<Mutex<HashMap<String, Arc<Mutex<Watch>>>>>;
pub(super) struct Watch {
    owner: Principal,
    dataset: std::sync::Weak<Dataset>,
    identity: (String, u64),
    stamp: Option<(u64, Option<String>)>,
    _permit: sparkles_runtime::server_memory::transfer::Subscriber,
    live: LiveQuery,
    pending: Option<QueuedEvent>,
    generation: u64,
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
            .map_err(ToolError::from_api)?;
        let opts = LiveOptions {
            after,
            max_memory_bytes: self.cfg().query_memory_bytes,
            principal: (!p.is_local()).then(|| p.rate_key()),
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
            pending: None,
            generation: 0,
        };
        self.server
            .live
            .lock()
            .insert(uri.clone(), Arc::new(Mutex::new(watch)));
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
        let mut out = br#"{"events":["#.to_vec();
        let start = out.len();
        let mut remaining = self.cfg().max_rows;
        for _ in 0..128 {
            if w.pending.is_none() {
                w.pending = w.live.recv_leased().now_or_never().flatten();
                if w.pending.is_some() {
                    w.generation += 1;
                }
            }
            if !read {
                break;
            }
            let Some(next) = w.pending.as_ref() else {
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
            w.pending = None;
        }
        out.extend_from_slice(b"]}");
        if !current(&w) {
            self.live.lock().remove(uri);
            return None;
        }
        if read && w.pending.is_none() && w.live.is_closed() {
            self.live.lock().remove(uri);
        }
        Some((w.generation, String::from_utf8(out).ok()?))
    }
}

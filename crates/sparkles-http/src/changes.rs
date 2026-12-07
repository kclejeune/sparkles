//! `GET /{ds}/changes`: a change feed, the commits after a given one with their net
//! changes.
//!
//! `after` takes the selectors of `at` and defaults to the head. A page lists at most
//! `limit` commits (default 100, at most 1,000), oldest first, and
//! `Sparkles-Changes-Next` names the commit to ask after next. With `wait=N` (at most 60
//! seconds) a request that finds no new commit waits for one (long polling). The body
//! is JSON, or the commits' RDF Patches one after another (`application/rdf-patch`, or
//! `application/rdf-patch+thrift`).
//!
//! `Accept: text/event-stream` streams the commits as server-sent events instead, one
//! `commit` event per commit with the commit's number as its id, so a client that
//! reconnects with `Last-Event-ID` resumes where it stopped. A stream ends after five
//! minutes, and when the server shuts down.
//!
//! Subscribers that ask for the same page share it. A page is read and rendered into
//! its events once for every stream on the same dataset, head, cursor, page size,
//! format and graph view, and each of them sends the same bytes. The pages shared are
//! bounded in number and bytes, and a page is kept after its read for a second at most
//! and only while the head has not moved.

use super::diff::{DiffFormat, selector};
use super::*;
use sparkles::history::At;
use sparkles::store::{ChangePage, ChangesOptions, CommitChanges, DiffOp};
use std::io::Write;
use std::time::Instant;

/// The longest a request waits for a commit.
const MAX_WAIT: Duration = Duration::from_secs(60);
/// The longest an event stream stays open.
const MAX_STREAM: Duration = Duration::from_secs(300);
/// The most commits a page lists.
const MAX_LIMIT: usize = 1_000;

fn bad(msg: impl Into<String>) -> ApiError {
    err(StatusCode::BAD_REQUEST, msg)
}

/// The JSON of one commit of a page. For a caller whose grants cover only some graphs
/// the commit has no quad counts, and a commit too large to list has no change counts,
/// since both would count every graph.
fn commit_json(ds: &Dataset, c: &CommitChanges, restricted: bool) -> J {
    let note = ds.dataset.history().annotation(c.commit.seq);
    let commit = sparkles::commit::AnnotatedCommit {
        commit: &c.commit,
        annotation: note.as_ref(),
    };
    let mut commit = json!(commit);
    if restricted {
        super::redact_commit_json(&mut commit);
    }
    let mut j = json!({
        "commit": commit,
        "added": c.added,
        "removed": c.removed,
        "complete": c.complete(),
    });
    if restricted
        && !c.complete()
        && let Some(m) = j.as_object_mut()
    {
        m.remove("added");
        m.remove("removed");
    }
    if c.complete() {
        j["changes"] = J::Array(
            c.iter()
                .map(|(op, q)| super::diff::quad_json(op, &q))
                .collect(),
        );
    }
    j
}

/// Write one commit as an RDF Patch: it leads from the parent's state to the commit's.
fn write_patch<W: Write>(
    w: &mut sparkles::patch::PatchWriter<W>,
    ds: &Dataset,
    c: &CommitChanges,
) -> std::io::Result<()> {
    use sparkles::patch::commit_iri;
    let id = ds.store.dataset_id();
    let changes: Vec<(DiffOp, oxrdf::Quad)> = c.iter().collect();
    sparkles::patch::write_patch(
        w,
        &commit_iri(id, c.commit.seq),
        Some(&commit_iri(id, c.commit.seq.saturating_sub(1))),
        changes.iter().map(|(op, q)| (*op, q)),
    )
}

/// What a request asks of the feed.
#[derive(Clone)]
struct Ask {
    after: u64,
    limit: usize,
    max_quads: u64,
    /// the caller's graph view, when it does not cover every graph
    graphs: Option<Arc<sparkles::access::GraphAccess>>,
}

/// Read a page off the request's thread.
async fn page(ds: &Arc<Dataset>, ask: &Ask) -> ApiResult<ChangePage> {
    let ds = ds.clone();
    let o = ChangesOptions {
        max_commits: ask.limit,
        max_quads: ask.max_quads,
        cancel: None,
        deadline: None,
        graphs: ask.graphs.clone(),
    };
    let after = ask.after;
    match tokio::task::spawn_blocking(move || ds.dataset.history().changes(after, &o)).await {
        Ok(r) => r.map_err(ApiError::from),
        Err(e) => Err(err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
    }
}

/// Wait until the published state passes `after`, `until` passes or the server begins
/// to drain. The live snapshot is read without a lock, so a long write holding the
/// writer lock never blocks the runtime here.
async fn wait_for_commit(
    st: &AppState,
    ds: &Dataset,
    rx: &mut tokio::sync::watch::Receiver<u64>,
    after: u64,
    until: Instant,
    principal: &Principal,
) {
    #[cfg(all(test, feature = "auth"))]
    if let Some(a) = &st.auth {
        a.run_hook(|h| &mut h.waiting);
    }
    loop {
        // The caller's access is checked on every tick against the auth clock, so a
        // credential that expires or is revoked during a quiet wait ends it within a
        // second, also when the clock moves forward in the meantime.
        if ds.store.snapshot().commit > after
            || Instant::now() >= until
            || st.phase() == sparkles_runtime::obs::Phase::Draining
            || !st.access_current(principal)
        {
            return;
        }
        let tick = (until - Instant::now()).min(Duration::from_secs(1));
        tokio::select! {
            r = rx.changed() => {
                if r.is_err() {
                    return;
                }
            }
            _ = tokio::time::sleep(tick) => {}
        }
    }
}

pub(super) async fn changes(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    // the changes of the graphs the caller may read
    let graphs = p.view(&ds.name, sparkles_runtime::auth::Endpoint::Diff);
    let params = Params::from_query(&uri);
    let sse = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|a| a.contains("text/event-stream"));
    // the body format, or each event's data: JSON or a text patch
    let fmt = match (sse, params.get("format")) {
        (true, None | Some("json")) => DiffFormat::Json,
        (true, Some("patch")) => DiffFormat::Patch(sparkles::patch::MEDIA_TYPE),
        (true, Some(_)) => return Err(bad("the events of a change feed carry json or patch")),
        (false, _) => DiffFormat::of(&params, &headers)?,
    };
    if fmt == DiffFormat::Lines {
        return Err(bad(
            "the change feed is json, patch or patch-binary, not diff lines",
        ));
    }
    let limit = match params.get("limit") {
        None => 100,
        Some(v) => match v.parse::<usize>() {
            Ok(n) if (1..=MAX_LIMIT).contains(&n) => n,
            _ => return Err(bad(format!("limit must be from 1 to {MAX_LIMIT}"))),
        },
    };
    let wait = match params.get("wait") {
        None => Duration::ZERO,
        Some(v) => match v.parse::<f64>() {
            Ok(s) if s >= 0.0 && s.is_finite() => Duration::from_secs_f64(s).min(MAX_WAIT),
            _ => return Err(bad("wait must be a number of seconds")),
        },
    };
    // where to start: `Last-Event-ID` (a reconnecting event stream), `after`, the head
    let last_event = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    let at = selector(&params, "after")?.unwrap_or(At::Head);
    let after = match (last_event, &at) {
        (Some(n), _) => n,
        // a commit number needs no catalog record: the change log may hold the commit
        (None, At::Commit(n)) => *n,
        (None, _) => {
            let ds = ds.clone();
            blocking(move || Ok(ds.store.resolve(&at)?.commit.seq)).await?
        }
    };
    let ask = Ask {
        after,
        limit,
        max_quads: st.limits.max_rows as u64,
        graphs,
    };
    let restricted = ask.graphs.is_some();
    if sse {
        return Ok(event_stream(st, ds, ask, fmt, p).into_response());
    }
    let caller = p;
    // subscribe before reading, so a commit made in between wakes the wait
    let mut rx = ds.store.subscribe_commits();
    let mut p = page(&ds, &ask).await?;
    if p.commits.is_empty() && !wait.is_zero() {
        // a wait ends when the caller's access does, which answers `access-changed`
        // below
        let until = Instant::now() + wait;
        wait_for_commit(&st, &ds, &mut rx, after, until, &caller).await;
        p = page(&ds, &ask).await?;
    }
    // the view was decided when the caller was authenticated: a page read after the
    // policy or a disclosure registry changed is not answered (spec C22 §6.3)
    if !st.access_current(&caller) {
        return Err(ApiError(
            StatusCode::CONFLICT,
            json!({
                "error": "the access policy, a disclosure registry or the caller's credential changed or expired; ask again to read under the new rules",
                "code": "access-changed",
            }),
        ));
    }
    let id = ds.store.dataset_id();
    if fmt != DiffFormat::Json {
        // a patch lists every change: the page ends before a commit that lists none
        if let Some(i) = p.commits.iter().position(|c| !c.complete()) {
            if i == 0 {
                let c = &p.commits[0];
                let n = if restricted {
                    "more".to_string()
                } else {
                    (c.added + c.removed).to_string()
                };
                return Err(ApiError(
                    StatusCode::INSUFFICIENT_STORAGE,
                    json!({
                        "error": format!(
                            "commit {} changes {n} quads, more than a page may list ({}); read the state at commit:{} instead",
                            c.commit.seq,
                            ask.max_quads,
                            c.commit.seq
                        ),
                        "code": "changes-too-large",
                        "commit": c.commit.seq,
                    }),
                ));
            }
            p.commits.truncate(i);
        }
    }
    let next = p.next();
    let head = p.head.seq;
    let p = Arc::new(p);
    let body_ds = ds.clone();
    let write = move |w: &mut LimitedWriter<stream::SwitchWriter>| -> sparkles::Result<()> {
        if fmt != DiffFormat::Json {
            let mut pw = sparkles::patch::PatchWriter::new(w, fmt == DiffFormat::PatchBinary);
            for c in &p.commits {
                write_patch(&mut pw, &body_ds, c)?;
            }
            return Ok(());
        }
        let head = json!({
            "dataset": body_ds.name,
            "datasetId": id,
            "after": p.after,
            "next": p.next(),
            "head": p.head,
        });
        let mut b = serde_json::to_vec(&head).map_err(std::io::Error::other)?;
        b.pop();
        w.write_all(&b)?;
        w.write_all(b",\"commits\":[")?;
        for (i, c) in p.commits.iter().enumerate() {
            if i > 0 {
                w.write_all(b",")?;
            }
            serde_json::to_writer(&mut *w, &commit_json(&body_ds, c, restricted))
                .map_err(std::io::Error::other)?;
        }
        w.write_all(b"]}")?;
        Ok(())
    };
    let ds_name = ds.name.clone();
    let st_weak = Arc::downgrade(&st);
    let body = stream::serialize_timed(
        st.limits.max_export_bytes,
        stream_timeouts(&st),
        write,
        move |end| {
            if let Some(st) = st_weak.upgrade() {
                st.metrics
                    .add_response_bytes(Some(&ds_name), Op::Other, end.bytes);
            }
            stream_end_log("changes", &end);
        },
    )
    .await?;
    let abort = body.abort_handle();
    let body = match body {
        stream::Serialized::Whole { body, .. } => axum::body::Body::from(body),
        stream::Serialized::Streamed(b) | stream::Serialized::Timed { body: b, .. } => b,
    };
    let mut resp = ([(header::CONTENT_TYPE, fmt.content_type())], body).into_response();
    if let Some(abort) = abort {
        resp.extensions_mut().insert(abort);
    }
    let h = resp.headers_mut();
    h.insert(SPARKLES_CHANGES_NEXT, next.into());
    h.insert(history::SPARKLES_HEAD, head.into());
    if let Ok(v) = header::HeaderValue::from_str(&id.to_string()) {
        h.insert(SPARKLES_DATASET_ID, v);
    }
    h.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    if params.get("format").is_none() {
        h.append(header::VARY, header::HeaderValue::from_static("accept"));
    }
    Ok(resp)
}

/// The header that names the commit to ask after next.
pub(super) const SPARKLES_CHANGES_NEXT: &str = "sparkles-changes-next";

/// The longest an event stream stays quiet before it sends a keep-alive comment.
const KEEP_ALIVE_EVERY: Duration = Duration::from_secs(15);
/// The keep-alive comment, an empty one as `axum`'s default sends.
const KEEP_ALIVE: &[u8] = b":\n\n";

/// One server-sent event as it goes on the wire, the bytes `axum`'s `Event` writes for
/// `Event::default().event(event).id(id).data(data)`: each line of `data`, split at a
/// line feed or a carriage return that stays with the line, is a `data:` field.
fn sse_frame(event: &str, id: Option<u64>, data: &str) -> Bytes {
    let mut b = Vec::with_capacity(data.len() + event.len() + 40);
    b.extend_from_slice(b"event: ");
    b.extend_from_slice(event.as_bytes());
    b.push(b'\n');
    if let Some(id) = id {
        b.extend_from_slice(b"id: ");
        b.extend_from_slice(id.to_string().as_bytes());
        b.push(b'\n');
    }
    if !data.is_empty() {
        let data = data.as_bytes();
        b.extend_from_slice(b"data: ");
        let mut last = 0;
        for (i, c) in data.iter().enumerate() {
            if *c == b'\n' || *c == b'\r' {
                b.extend_from_slice(&data[last..=i]);
                b.extend_from_slice(b"data: ");
                last = i + 1;
            }
        }
        b.extend_from_slice(&data[last..]);
        b.push(b'\n');
    }
    b.push(b'\n');
    Bytes::from(b)
}

/// The `error` event that ends a stream whose caller's access changed.
fn access_changed_frame() -> Bytes {
    sse_frame(
        "error",
        None,
        &json!({
            "error": "the access policy, a disclosure registry or the caller's credential changed or expired; reconnect to read under the new rules",
            "code": "access-changed",
        })
        .to_string(),
    )
}

/// One event of a prepared page.
struct Frame {
    /// the commit the event lists
    seq: u64,
    bytes: Bytes,
    /// the stream ends after this event, an `error` event for a commit that a text
    /// patch cannot list
    last: bool,
}

/// A page of the feed read and rendered once. Every subscriber whose [`Key`] matches
/// sends these frames, so equivalent subscribers share the store read, the rendering
/// and the bytes on the wire.
pub(super) struct Prepared {
    frames: Vec<Frame>,
    /// the bytes the frames hold, which count against [`SHARE_BYTES`] while the page is
    /// kept
    bytes: usize,
}

impl Prepared {
    #[cfg(test)]
    pub(super) fn frames(&self) -> impl Iterator<Item = (u64, &Bytes)> {
        self.frames.iter().map(|f| (f.seq, &f.bytes))
    }
}

/// A page, or the `error` event that ends the stream.
pub(super) type Outcome = Result<Arc<Prepared>, Bytes>;

/// Read and render the page `ask` names, on a blocking thread.
fn prepare(ds: &Dataset, ask: &Ask, fmt: DiffFormat) -> ApiResult<Prepared> {
    let o = ChangesOptions {
        max_commits: ask.limit,
        max_quads: ask.max_quads,
        cancel: None,
        deadline: None,
        graphs: ask.graphs.clone(),
    };
    let p = ds.dataset.history().changes(ask.after, &o)?;
    let restricted = ask.graphs.is_some();
    let mut frames = Vec::with_capacity(p.commits.len());
    for c in &p.commits {
        let seq = c.commit.seq;
        if !c.complete() && fmt != DiffFormat::Json {
            // a text patch cannot leave changes out
            let data = json!({
                "error": format!("commit {seq} changes more quads than a page may list; read the state at commit:{seq} instead"),
                "code": "changes-too-large",
                "commit": seq,
            });
            frames.push(Frame {
                seq,
                bytes: sse_frame("error", None, &data.to_string()),
                last: true,
            });
            break;
        }
        let data = if fmt == DiffFormat::Json {
            commit_json(ds, c, restricted).to_string()
        } else {
            let mut w = sparkles::patch::PatchWriter::new(Vec::new(), false);
            let mut text = match write_patch(&mut w, ds, c) {
                Ok(()) => String::from_utf8(w.into_inner()).unwrap_or_default(),
                Err(e) => e.to_string(),
            };
            text.truncate(text.trim_end().len());
            text
        };
        frames.push(Frame {
            seq,
            bytes: sse_frame("commit", Some(seq), &data),
            last: false,
        });
    }
    let bytes = frames.iter().map(|f| f.bytes.len()).sum::<usize>()
        + frames.len() * std::mem::size_of::<Frame>();
    Ok(Prepared { frames, bytes })
}

/// Read and render a page off the runtime's threads.
async fn read_page(ds: Arc<Dataset>, ask: Ask, fmt: DiffFormat) -> Outcome {
    #[cfg(test)]
    let (id, after) = (Arc::as_ptr(&ds) as usize, ask.after);
    let r = match tokio::task::spawn_blocking(move || prepare(&ds, &ask, fmt)).await {
        Ok(Ok(p)) => Ok(Arc::new(p)),
        Ok(Err(ApiError(_, body))) => Err(sse_frame("error", None, &body.to_string())),
        Err(e) => {
            let ApiError(_, body) = err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
            Err(sse_frame("error", None, &body.to_string()))
        }
    };
    #[cfg(test)]
    if r.as_ref().is_ok_and(|p| !p.frames.is_empty()) {
        *share_tests::READS.lock().entry((id, after)).or_default() += 1;
    }
    r
}

/// How long a page that was read stays shared with subscribers that ask for it later,
/// while the dataset's head has not moved. Subscribers that a commit wakes together ask
/// within this time. A commit annotated or a change-log setting changed in the meantime,
/// which moves no head, reaches them as late as an ordinary read that raced it would.
const SHARE_TTL: Duration = Duration::from_secs(1);
/// The most pages read or kept at once: a page asked when every slot is taken is read
/// for its subscriber alone.
const SHARE_SLOTS: usize = 256;
/// The most bytes of kept pages, across every dataset of the process. Pages still being
/// sent are held by their subscribers, as each subscriber's own page was before.
const SHARE_BYTES: usize = 16 << 20;
/// The largest page kept after it is read. A larger one is shared only with the
/// subscribers that ask while it is read.
const SHARE_PAGE_BYTES: usize = 4 << 20;

/// What makes two subscribers' pages the same: the dataset, its published head when the
/// page is asked, the page and its format, and the caller's whole graph view. Views are
/// compared by value, graph rules, triple protections and named view grants with their
/// audit identity included, so callers share a page only when their views are equal. A
/// guard decider is equal only to itself, so restricted views that the disclosure guard
/// decides are shared within one request's view and not across requests, while callers
/// that read every graph share across requests.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    /// the dataset's address, which its [`Slot`] keeps from being reused
    ds: usize,
    head: u64,
    after: u64,
    limit: usize,
    max_quads: u64,
    patch: bool,
    graphs: Option<Arc<sparkles::access::GraphAccess>>,
}

impl Key {
    fn new(ds: &Arc<Dataset>, ask: &Ask, fmt: DiffFormat) -> Key {
        Key {
            ds: Arc::as_ptr(ds) as usize,
            head: ds.store.snapshot().commit,
            after: ask.after,
            limit: ask.limit,
            max_quads: ask.max_quads,
            patch: fmt != DiffFormat::Json,
            graphs: ask.graphs.clone(),
        }
    }
}

/// A page being read, or read and kept.
struct Slot {
    /// keeps the dataset's allocation, and so the address in the [`Key`], from reuse
    ds: std::sync::Weak<Dataset>,
    cell: Arc<tokio::sync::OnceCell<Outcome>>,
    /// when the page was asked, then when it was kept
    since: Instant,
    /// the bytes counted for a kept page (`None` while it is read)
    kept: Option<usize>,
}

/// The pages shared between subscribers, bounded in slots and bytes.
pub(super) struct Shared {
    slots: std::collections::HashMap<Key, Slot>,
    /// the bytes of the kept pages
    bytes: usize,
    max_slots: usize,
    max_bytes: usize,
    max_page: usize,
    ttl: Duration,
}

/// The shared pages of the process. Keys name their dataset, so states and datasets
/// never share a page, and a dataset's slots go when it is dropped.
static SHARED: std::sync::LazyLock<parking_lot::Mutex<Shared>> = std::sync::LazyLock::new(|| {
    parking_lot::Mutex::new(Shared::new(
        SHARE_SLOTS,
        SHARE_BYTES,
        SHARE_PAGE_BYTES,
        SHARE_TTL,
    ))
});

impl Shared {
    pub(super) fn new(
        max_slots: usize,
        max_bytes: usize,
        max_page: usize,
        ttl: Duration,
    ) -> Shared {
        Shared {
            slots: Default::default(),
            bytes: 0,
            max_slots,
            max_bytes,
            max_page,
            ttl,
        }
    }

    /// Drop the slots that no one may use again: kept pages past their time, reads that
    /// every subscriber abandoned, and the slots of dropped datasets.
    fn purge(&mut self, now: Instant) {
        let (bytes, ttl) = (&mut self.bytes, self.ttl);
        self.slots.retain(|_, s| {
            let keep = s.ds.strong_count() > 0
                && match s.kept {
                    Some(_) => now.duration_since(s.since) < ttl,
                    // a read some subscriber still waits on (or is about to settle)
                    None => Arc::strong_count(&s.cell) > 1,
                };
            if !keep && let Some(n) = s.kept {
                *bytes -= n;
            }
            keep
        });
    }

    /// The cell that holds the page of `key`, and whether it is shared: the read in
    /// flight or the kept page when there is one, else a new read, shared unless every
    /// slot is taken.
    fn join(
        &mut self,
        ds: &Arc<Dataset>,
        key: &Key,
    ) -> (Arc<tokio::sync::OnceCell<Outcome>>, bool) {
        self.purge(Instant::now());
        if let Some(s) = self.slots.get(key) {
            return (s.cell.clone(), true);
        }
        let cell = Arc::new(tokio::sync::OnceCell::new());
        if self.slots.len() >= self.max_slots {
            return (cell, false);
        }
        self.slots.insert(
            key.clone(),
            Slot {
                ds: Arc::downgrade(ds),
                cell: cell.clone(),
                since: Instant::now(),
                kept: None,
            },
        );
        (cell, true)
    }

    /// After a read: keep its page for later subscribers, or drop the slot when the page
    /// is empty (a subscriber that finds none waits for a commit and asks again), an
    /// error, or too large. Kept pages are evicted oldest first to stay within the byte
    /// bound.
    fn settle(&mut self, key: &Key, cell: &Arc<tokio::sync::OnceCell<Outcome>>) {
        let Some(s) = self.slots.get_mut(key) else {
            return;
        };
        if !Arc::ptr_eq(&s.cell, cell) || s.kept.is_some() {
            return;
        }
        let keep = match cell.get() {
            Some(Ok(p)) if !p.frames.is_empty() && p.bytes <= self.max_page => p.bytes,
            Some(_) => {
                self.slots.remove(key);
                return;
            }
            None => return,
        };
        s.kept = Some(keep);
        s.since = Instant::now();
        self.bytes += keep;
        while self.bytes > self.max_bytes {
            let Some(oldest) = self
                .slots
                .iter()
                .filter(|(_, s)| s.kept.is_some())
                .min_by_key(|(_, s)| s.since)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(s) = self.slots.remove(&oldest) {
                self.bytes -= s.kept.unwrap_or(0);
            }
        }
    }

    /// The page of `ask`, read once for every subscriber that asks for the same [`Key`]
    /// while it is read or kept. A subscriber dropped while it reads leaves the read to
    /// the next one waiting.
    async fn page(
        this: &parking_lot::Mutex<Shared>,
        ds: &Arc<Dataset>,
        ask: &Ask,
        fmt: DiffFormat,
    ) -> Outcome {
        let key = Key::new(ds, ask, fmt);
        let (cell, shared) = this.lock().join(ds, &key);
        let out = cell
            .get_or_init(|| read_page(ds.clone(), ask.clone(), fmt))
            .await
            .clone();
        if shared {
            this.lock().settle(&key, &cell);
        }
        out
    }

    #[cfg(test)]
    pub(super) fn slots(&mut self, ds: &Arc<Dataset>) -> (usize, usize) {
        self.purge(Instant::now());
        let id = Arc::as_ptr(ds) as usize;
        let mine = self.slots.iter().filter(|(k, _)| k.ds == id);
        mine.fold((0, 0), |(reading, kept), (_, s)| match s.kept {
            None => (reading + 1, kept),
            Some(_) => (reading, kept + 1),
        })
    }

    #[cfg(test)]
    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }
}

/// The page of `ask` from the process's shared pages.
async fn shared_page(ds: &Arc<Dataset>, ask: &Ask, fmt: DiffFormat) -> Outcome {
    Shared::page(&SHARED, ds, ask, fmt).await
}

/// What an event stream is doing between events.
struct Feed {
    st: Arc<AppState>,
    ds: Arc<Dataset>,
    ask: Ask,
    rx: tokio::sync::watch::Receiver<u64>,
    fmt: DiffFormat,
    /// the page being sent, shared with equivalent subscribers, and its next frame
    page: Option<(Arc<Prepared>, usize)>,
    /// the `error` event that ends the stream
    error: Option<Bytes>,
    until: Instant,
    done: bool,
    /// the caller, whose view was decided under its authority: a new policy or
    /// disclosure registry, or the revocation of the caller's own credential, ends
    /// the stream before it sends another event (spec C22 §6.3)
    principal: Principal,
    /// the stream ended because access changed
    revoked: bool,
}

impl Feed {
    /// The next event, waiting for commits; `None` when the stream ends.
    async fn next(mut self) -> Option<(Bytes, Feed)> {
        loop {
            // checked before every event, so events read under the old view are dropped
            // also while a terminal page drains
            if !self.revoked && !self.st.access_current(&self.principal) {
                self.revoked = true;
                self.done = true;
                self.page = None;
                self.error = None;
                return Some((access_changed_frame(), self));
            }
            if let Some((p, i)) = &mut self.page {
                if let Some(f) = p.frames.get(*i) {
                    *i += 1;
                    let b = f.bytes.clone();
                    if f.last {
                        self.done = true;
                        self.page = None;
                    } else {
                        self.ask.after = f.seq;
                    }
                    return Some((b, self));
                }
                self.page = None;
            }
            if let Some(e) = self.error.take() {
                return Some((e, self));
            }
            if self.done
                || Instant::now() >= self.until
                || self.st.phase() == sparkles_runtime::obs::Phase::Draining
            {
                return None;
            }
            match shared_page(&self.ds, &self.ask, self.fmt).await {
                Ok(p) if p.frames.is_empty() => {
                    let (after, until) = (self.ask.after, self.until);
                    wait_for_commit(
                        &self.st,
                        &self.ds,
                        &mut self.rx,
                        after,
                        until,
                        &self.principal,
                    )
                    .await;
                }
                Ok(p) => self.page = Some((p, 0)),
                Err(e) => {
                    self.done = true;
                    self.error = Some(e);
                }
            }
        }
    }
}

/// An event stream with a keep-alive comment after every quiet [`KEEP_ALIVE_EVERY`],
/// as `axum`'s `KeepAliveStream` sends.
struct KeepAlive<S> {
    inner: std::pin::Pin<Box<S>>,
    timer: std::pin::Pin<Box<tokio::time::Sleep>>,
}

impl<S> KeepAlive<S> {
    fn new(inner: S) -> KeepAlive<S> {
        KeepAlive {
            inner: Box::pin(inner),
            timer: Box::pin(tokio::time::sleep(KEEP_ALIVE_EVERY)),
        }
    }

    fn reset(&mut self) {
        self.timer
            .as_mut()
            .reset(tokio::time::Instant::now() + KEEP_ALIVE_EVERY);
    }
}

impl<S: futures_util::Stream<Item = Bytes>> futures_util::Stream for KeepAlive<S> {
    type Item = Result<Bytes, std::convert::Infallible>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        use std::future::Future;
        use std::task::Poll;
        let this = &mut *self;
        match this.inner.as_mut().poll_next(cx) {
            Poll::Ready(Some(b)) => {
                this.reset();
                Poll::Ready(Some(Ok(b)))
            }
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => {
                std::task::ready!(this.timer.as_mut().poll(cx));
                this.reset();
                Poll::Ready(Some(Ok(Bytes::from_static(KEEP_ALIVE))))
            }
        }
    }
}

fn event_stream(
    st: Arc<AppState>,
    ds: Arc<Dataset>,
    ask: Ask,
    fmt: DiffFormat,
    principal: Principal,
) -> Response {
    let feed = Feed {
        rx: ds.store.subscribe_commits(),
        st,
        ds,
        ask,
        fmt,
        page: None,
        error: None,
        until: Instant::now() + MAX_STREAM,
        done: false,
        principal,
        revoked: false,
    };
    let events = futures_util::stream::unfold(feed, Feed::next);
    (
        [
            (header::CONTENT_TYPE, "text/event-stream"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        axum::body::Body::from_stream(KeepAlive::new(events)),
    )
        .into_response()
}

#[cfg(test)]
pub(super) mod share_tests {
    //! Test hooks of the shared pages: a count of the pages read, by dataset and the
    //! commit they start after, and the feed's internals.
    use super::*;

    /// Pages with at least one commit read, by dataset address and `after`.
    pub(crate) static READS: std::sync::LazyLock<
        parking_lot::Mutex<std::collections::HashMap<(usize, u64), usize>>,
    > = std::sync::LazyLock::new(Default::default);

    /// The pages with commits read so far for `ds` after `after`.
    pub(crate) fn reads(ds: &Arc<Dataset>, after: u64) -> usize {
        READS
            .lock()
            .get(&(Arc::as_ptr(ds) as usize, after))
            .copied()
            .unwrap_or(0)
    }

    /// The page of `ds` after `after` that a subscriber with `graphs` reads, from
    /// `shared`.
    pub(crate) async fn page(
        shared: &parking_lot::Mutex<Shared>,
        ds: &Arc<Dataset>,
        after: u64,
        limit: usize,
        patch: bool,
        graphs: Option<Arc<sparkles::access::GraphAccess>>,
    ) -> Outcome {
        let ask = Ask {
            after,
            limit,
            max_quads: 0,
            graphs,
        };
        let fmt = if patch {
            DiffFormat::Patch(sparkles::patch::MEDIA_TYPE)
        } else {
            DiffFormat::Json
        };
        Shared::page(shared, ds, &ask, fmt).await
    }

    /// A kept page of `bytes` bytes for `key`, as a read would settle it.
    pub(crate) fn keep(shared: &mut Shared, ds: &Arc<Dataset>, after: u64, bytes: usize) {
        let key = Key {
            ds: Arc::as_ptr(ds) as usize,
            head: 0,
            after,
            limit: 1,
            max_quads: 0,
            patch: false,
            graphs: None,
        };
        let (cell, shared_slot) = shared.join(ds, &key);
        let frame = Frame {
            seq: after + 1,
            bytes: Bytes::from(vec![b'x'; bytes]),
            last: false,
        };
        let _ = cell.set(Ok(Arc::new(Prepared {
            frames: vec![frame],
            bytes,
        })));
        if shared_slot {
            shared.settle(&key, &cell);
        }
    }

    #[test]
    fn frames_match_the_events_of_axum() {
        use axum::response::sse::{Event, Sse};
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let cases: [(&str, Option<u64>, &str); 6] = [
            ("commit", Some(7), r#"{"a":1}"#),
            ("commit", Some(0), "H id <x> .\nA <s> <p> <o> .\nTC ."),
            ("commit", Some(u64::MAX), "a\r\nb\rc\n"),
            ("error", None, r#"{"error":"x","code":"y"}"#),
            ("error", None, ""),
            ("commit", Some(3), "\n"),
        ];
        for (event, id, data) in cases {
            let mut e = Event::default().event(event);
            if let Some(id) = id {
                e = e.id(id.to_string());
            }
            let e = e.data(data);
            let body = Sse::new(futures_util::stream::iter([Ok::<
                _,
                std::convert::Infallible,
            >(e)]))
            .into_response()
            .into_body();
            let axum = rt.block_on(axum::body::to_bytes(body, usize::MAX)).unwrap();
            assert_eq!(sse_frame(event, id, data), axum, "{event} {id:?} {data:?}");
        }
        let body = Sse::new(futures_util::stream::iter([Ok::<
            _,
            std::convert::Infallible,
        >(
            axum::response::sse::Event::DEFAULT_KEEP_ALIVE,
        )]))
        .into_response()
        .into_body();
        let axum = rt.block_on(axum::body::to_bytes(body, usize::MAX)).unwrap();
        assert_eq!(&axum[..], KEEP_ALIVE);
    }
}

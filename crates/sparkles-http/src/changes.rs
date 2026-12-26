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
//! `graph=IRI` or `default` limits the feed to one graph. It lists the commits that
//! touch the graph, each with its changes there, and `Sparkles-Changes-Next` still
//! counts every commit of the dataset. An event stream sends that number as an event
//! with an id and no data when it has passed commits that it did not list.
//!
//! Subscribers that ask for the same page share it. A page is read and rendered into
//! its events once for every stream on the same dataset, head, readable history,
//! cursor, page size, format and graph view, and each of them sends the same bytes.
//! The read belongs to the page's slot, so a subscriber that disconnects leaves it to
//! the others. The pages shared are bounded in number and bytes, and a page is kept
//! after its read for a second at most, only while the head and readable history have
//! not changed, and never when it ends the stream with an error. A view that the
//! disclosure guard decides for one request is not shared.

use super::diff::{DiffFormat, graph_param, selector};
use super::*;
use sparkles::history::At;
use sparkles::store::{ChangePage, ChangesOptions, CommitChanges};
use sparkles_runtime::server_memory::transfer::{Credit, Meter};
use std::io::{self, Write};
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
/// the commit has no quad counts, since they count every graph. A commit listed without
/// its changes has no change counts when they would count graphs that `scope` leaves out.
fn commit_header(ds: &Dataset, c: &CommitChanges, scope: Scope) -> J {
    let note = ds.dataset.history().annotation(c.commit.seq);
    let commit = sparkles::commit::AnnotatedCommit {
        commit: &c.commit,
        annotation: note.as_ref(),
    };
    let mut commit = json!(commit);
    if scope.restricted {
        super::redact_commit_json(&mut commit);
    }
    let mut j = json!({
        "commit": commit,
        "added": c.added,
        "removed": c.removed,
        "complete": c.complete(),
    });
    if scope.partial()
        && !c.complete()
        && c.counts_whole_commit()
        && let Some(m) = j.as_object_mut()
    {
        m.remove("added");
        m.remove("removed");
    }
    j
}

fn commit_json(ds: &Dataset, c: &CommitChanges, scope: Scope) -> J {
    let mut j = commit_header(ds, c, scope);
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
    w.header("id", &commit_iri(id, c.commit.seq))?;
    w.header("prev", &commit_iri(id, c.commit.seq.saturating_sub(1)))?;
    w.begin()?;
    for (op, quad) in c.iter() {
        w.change(op, &quad)?;
    }
    w.commit()
}

/// What a page leaves out of its commits.
#[derive(Clone, Copy)]
struct Scope {
    /// the graphs that the caller may not read
    restricted: bool,
    /// every graph but one
    one_graph: bool,
}

impl Scope {
    /// Whether a commit's own quad counts cover more than the page may show.
    fn partial(self) -> bool {
        self.restricted || self.one_graph
    }
}

/// What a request asks of the feed.
#[derive(Clone)]
struct Ask {
    meter: Meter,
    idle: Duration,
    after: u64,
    limit: usize,
    max_quads: u64,
    /// the caller's graph view, when it does not cover every graph
    graphs: Option<Arc<sparkles::access::GraphAccess>>,
    /// the one graph whose changes are listed
    graph: Option<oxrdf::GraphName>,
    /// Stops the read of a request whose client has gone. A page that several streams
    /// share has none, since another of them may still want it.
    cancel: Option<Arc<AtomicBool>>,
    /// the longest one read of a page may take
    timeout: Duration,
}

impl Ask {
    fn scope(&self) -> Scope {
        Scope {
            restricted: self.graphs.is_some(),
            one_graph: self.graph.is_some(),
        }
    }

    /// Read the page from the store.
    fn read(&self, ds: &Dataset) -> sparkles::Result<ChangePage> {
        let o = ChangesOptions {
            max_commits: self.limit,
            max_quads: self.max_quads,
            cancel: self.cancel.clone(),
            cancellation: None,
            // each page of a waiting request starts its own
            deadline: Instant::now().checked_add(self.timeout),
            graphs: self.graphs.clone(),
        };
        let history = ds.dataset.history();
        match &self.graph {
            None => history.changes(self.after, &o),
            Some(g) => history.graph_changes(self.after, g, &o),
        }
    }
}

/// Read a page off the request's thread.
async fn page(ds: &Arc<Dataset>, ask: &Ask) -> ApiResult<ChangePage> {
    let (ds, ask) = (ds.clone(), ask.clone());
    match tokio::task::spawn_blocking(move || ask.read(&ds)).await {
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
    let graph = graph_param(&params)?;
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
    // a page that streams share is read under the server's limit, not one stream's
    let timeout = if sse {
        st.default_timeout
    } else {
        timeout_param(&st, &params)
    };
    // The controls come before the first wait: a selector other than a commit number asks
    // for the head, which waits for a writer. A client that goes away stops the reads.
    let started = Instant::now();
    let (cancel, _cancel_on_drop) = cancel_on_drop();
    let after = match (last_event, &at) {
        (Some(n), _) => n,
        // a commit number needs no catalog record: the change log may hold the commit
        (None, At::Commit(n)) => *n,
        (None, _) => {
            let ds = ds.clone();
            let o = sparkles::guard::WriteOptions {
                cancel: Some(cancel.clone()),
                deadline: started.checked_add(timeout),
                ..Default::default()
            };
            blocking(move || Ok(ds.store.resolve_until(&at, &o)?.commit.seq)).await?
        }
    };
    let mut ask = Ask {
        meter: st.admission.response_meter(),
        idle: st.stream_idle_timeout,
        after,
        limit,
        max_quads: st.limits.max_rows as u64,
        graphs,
        graph,
        cancel: None,
        timeout,
    };
    let scope = ask.scope();
    if sse {
        return Ok(event_stream(st, ds, ask, fmt, p).into_response());
    }
    ask.cancel = Some(cancel);
    let caller = p;
    // subscribe before reading, so a commit made in between wakes the wait
    let mut rx = ds.store.subscribe_commits();
    // the selector and the first page share one timeout
    let first = Ask {
        timeout: timeout.saturating_sub(started.elapsed()),
        ..ask.clone()
    };
    let mut p = page(&ds, &first).await?;
    // a wait ends when the caller's access does, which answers `access-changed` below
    let until = Instant::now() + wait;
    while p.commits.is_empty()
        && Instant::now() < until
        && st.phase() != sparkles_runtime::obs::Phase::Draining
        && st.access_current(&caller)
    {
        // the feed of one graph goes on from the commits that did not touch it
        if p.next() == ask.after {
            wait_for_commit(&st, &ds, &mut rx, ask.after, until, &caller).await;
        }
        ask.after = p.next();
        p = page(&ds, &ask).await?;
    }
    p.after = after;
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
                let n = if scope.partial() && c.counts_whole_commit() {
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
            p.truncate(i);
        }
    }
    let next = p.next();
    let head = p.head.seq;
    let p = Arc::new(p);
    let body_ds = ds.clone();
    let graph_name = ask.graph.clone();
    let write = move |w: &mut LimitedWriter<stream::SwitchWriter>| -> sparkles::Result<()> {
        if fmt != DiffFormat::Json {
            let mut pw = sparkles::patch::PatchWriter::new(w, fmt == DiffFormat::PatchBinary);
            for c in &p.commits {
                write_patch(&mut pw, &body_ds, c)?;
            }
            return Ok(());
        }
        let mut head = json!({
            "dataset": body_ds.name,
            "datasetId": id,
            "after": p.after,
            "next": p.next(),
            "head": p.head,
        });
        if scope.restricted {
            // the head's counts cover the graphs that the caller may not read
            super::redact_commit_json(&mut head["head"]);
        }
        if let Some(g) = &graph_name {
            head["graph"] = super::diff::graph_json(g);
        }
        let mut b = serde_json::to_vec(&head).map_err(std::io::Error::other)?;
        b.pop();
        w.write_all(&b)?;
        w.write_all(b",\"commits\":[")?;
        for (i, c) in p.commits.iter().enumerate() {
            if i > 0 {
                w.write_all(b",")?;
            }
            serde_json::to_writer(&mut *w, &commit_json(&body_ds, c, scope))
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
/// line feed or a carriage return that stays with the line, is a `data:` field. The
/// buffer is allocated at the event's exact length, so the bytes it holds are the
/// bytes it costs.
fn sse_frame(event: &str, id: Option<u64>, data: &str) -> Bytes {
    Bytes::from(sse_frame_vec(event, id, data))
}

fn sse_frame_vec(event: &str, id: Option<u64>, data: &str) -> Vec<u8> {
    const DATA: &[u8] = b"data: ";
    let data = data.as_bytes();
    let id = id.map(|id| id.to_string());
    let breaks = data.iter().filter(|c| **c == b'\n' || **c == b'\r').count();
    let len = b"event: ".len()
        + event.len()
        + 1
        + id.as_ref().map_or(0, |id| b"id: ".len() + id.len() + 1)
        + if data.is_empty() {
            0
        } else {
            (breaks + 1) * DATA.len() + data.len() + 1
        }
        + 1;
    let mut b = Vec::with_capacity(len);
    b.extend_from_slice(b"event: ");
    b.extend_from_slice(event.as_bytes());
    b.push(b'\n');
    if let Some(id) = id {
        b.extend_from_slice(b"id: ");
        b.extend_from_slice(id.as_bytes());
        b.push(b'\n');
    }
    if !data.is_empty() {
        b.extend_from_slice(DATA);
        let mut last = 0;
        for (i, c) in data.iter().enumerate() {
            if *c == b'\n' || *c == b'\r' {
                b.extend_from_slice(&data[last..=i]);
                b.extend_from_slice(DATA);
                last = i + 1;
            }
        }
        b.extend_from_slice(&data[last..]);
        b.push(b'\n');
    }
    b.push(b'\n');
    debug_assert_eq!(b.len(), len);
    b
}

/// An event with an id and no data. A client takes the id as its `Last-Event-ID` and
/// dispatches nothing, so it resumes after commits that the stream did not list.
fn sse_cursor(id: u64) -> Bytes {
    Bytes::from(format!("id: {id}\n\n"))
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

/// What a frame costs beside its bytes: the frame itself, and the header that its
/// `Bytes` allocates once it is shared.
const FRAME_OVERHEAD: usize = std::mem::size_of::<Frame>() + 4 * std::mem::size_of::<usize>();

/// A page of the feed read and rendered once. Every subscriber whose [`Key`] matches
/// sends these frames, so equivalent subscribers share the store read, the rendering
/// and the bytes on the wire.
pub(super) struct Prepared {
    frames: Vec<Frame>,
    /// the commit the page starts after
    after: u64,
    /// The commit to ask after next once every frame is sent. It passes the last frame's
    /// in the feed of one graph, over commits that do not touch the graph.
    next: u64,
    // The frame table belongs to the page. Each payload has a separate
    // reservation that also follows Bytes clones beyond the page lifetime.
    _table: Credit,
    /// the bytes the page holds, which count against [`SHARE_BYTES`] while it is kept
    bytes: usize,
}

impl Prepared {
    fn new(frames: Vec<Frame>, after: u64, next: u64, table: Credit) -> Prepared {
        let bytes = table.bytes() + frames.iter().map(|f| f.bytes.len()).sum::<usize>();
        Prepared {
            frames,
            after,
            next,
            _table: table,
            bytes,
        }
    }

    /// Whether a later subscriber may be sent the page: it lists or passes commits, and
    /// does not end the stream with an `error` event.
    fn reusable(&self) -> bool {
        self.frames
            .last()
            .map_or(self.next > self.after, |f| !f.last)
    }

    #[cfg(test)]
    pub(super) fn frames(&self) -> impl Iterator<Item = (u64, &Bytes)> {
        self.frames.iter().map(|f| (f.seq, &f.bytes))
    }

    #[cfg(test)]
    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }
}

/// A page, or the `error` event that ends the stream.
pub(super) type Outcome = Result<Arc<Prepared>, Bytes>;

/// Encode one event directly into its charged allocation. Only one quad's
/// formatting scratch is needed at a time. A refused growth leaves the current
/// commit unsent, so a retry starts at exactly the same commit.
struct EventWriter<'a> {
    credit: &'a mut Credit,
    scratch: usize,
    needed: usize,
    buf: Vec<u8>,
}

impl EventWriter<'_> {
    fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        let len = self.buf.len().saturating_add(bytes.len());
        let required = self.scratch.saturating_add(len);
        let held = self.credit.bytes();
        if required > held {
            let target = self
                .scratch
                .saturating_add(len.checked_next_power_of_two().unwrap_or(len));
            if self.credit.grow(target - held).is_err() {
                self.credit
                    .grow(required - held)
                    .inspect_err(|_| self.needed = required)?;
            }
        }
        if len > self.buf.capacity() {
            self.buf
                .reserve_exact(self.credit.bytes() - self.scratch - self.buf.len());
        }
        self.buf.extend_from_slice(bytes);
        Ok(())
    }

    fn render(
        &mut self,
        ds: &Dataset,
        c: &CommitChanges,
        scope: Scope,
        fmt: DiffFormat,
    ) -> io::Result<()> {
        self.append(format!("event: commit\nid: {}\ndata: ", c.commit.seq).as_bytes())?;
        if fmt == DiffFormat::Json {
            let mut header = serde_json::to_vec(&commit_header(ds, c, scope))?;
            if c.complete() {
                header.pop();
                self.append(&header)?;
                self.append(b",\"changes\":[")?;
                for (i, (op, quad)) in c.iter().enumerate() {
                    if i > 0 {
                        self.append(b",")?;
                    }
                    serde_json::to_writer(&mut *self, &super::diff::quad_json(op, &quad))?;
                }
                self.append(b"]}")?;
            } else {
                self.append(&header)?;
            }
        } else {
            let mut w = sparkles::patch::PatchWriter::new(&mut *self, false);
            write_patch(&mut w, ds, c)?;
            // PatchWriter ends its final row with a newline.
            self.buf.truncate(self.buf.len() - b"\ndata: ".len());
        }
        self.append(b"\n\n")
    }
}

impl Write for EventWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        for part in bytes.split_inclusive(|b| matches!(b, b'\r' | b'\n')) {
            self.append(part)?;
            if matches!(part.last(), Some(b'\r' | b'\n')) {
                self.append(b"data: ")?;
            }
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

const EVENT_SCRATCH: usize = 16 << 10;

fn prepare(
    ds: &Dataset,
    p: &ChangePage,
    scope: Scope,
    fmt: DiffFormat,
    mut credit: Credit,
) -> Result<Prepared, usize> {
    let overhead = std::mem::size_of::<Prepared>() + p.commits.len() * FRAME_OVERHEAD;
    if overhead > credit.bytes() {
        credit
            .grow(overhead - credit.bytes())
            .map_err(|_| overhead)?;
    }
    let table = credit.split(overhead);
    let mut frames = Vec::with_capacity(p.commits.len());
    let mut total = 0usize;
    for c in &p.commits {
        let seq = c.commit.seq;
        let last = !c.complete() && fmt != DiffFormat::Json;
        // Include the current decoded quad, escaped term strings and the
        // JSON or text patch row alongside the bounded commit metadata.
        let scratch = EVENT_SCRATCH.saturating_add(
            usize::try_from(c.largest_change_bytes())
                .unwrap_or(usize::MAX)
                .saturating_mul(12),
        );
        let mut out = EventWriter {
            credit: &mut credit,
            scratch,
            needed: 0,
            buf: Vec::new(),
        };
        let result = if last {
            let data = json!({
                "error": format!("commit {seq} changes more quads than a page may list; read the state at commit:{seq} instead"),
                "code": "changes-too-large",
                "commit": seq,
            });
            out.append(&sse_frame("error", None, &data.to_string()))
        } else {
            out.render(ds, c, scope, fmt)
        };
        if result.is_err() {
            if !frames.is_empty() {
                break;
            }
            return Err(overhead.saturating_add(out.needed));
        }
        let bytes = Bytes::from(out.buf.into_boxed_slice());
        total += bytes.len();
        let bytes = credit.split(bytes.len()).attach(bytes);
        frames.push(Frame { seq, bytes, last });
        if last || total >= SHARE_PAGE_BYTES {
            break;
        }
    }
    let next = match frames.last() {
        Some(f) if frames.len() < p.commits.len() => f.seq,
        _ => p.next(),
    };
    Ok(Prepared::new(frames, p.after, next, table))
}

fn expired() -> Bytes {
    Bytes::from_static(b"event: error\ndata: {\"code\":\"over-budget\",\"error\":\"change page expired; resume from the last complete commit\"}\n\n")
}

/// The `error` event of a failed read.
fn internal_error_frame(msg: String) -> Bytes {
    let ApiError(_, body) = err(StatusCode::INTERNAL_SERVER_ERROR, msg);
    sse_frame("error", None, &body.to_string())
}

/// Wait without keeping partial reservations or occupying a blocking worker.
async fn read_page(ds: Arc<Dataset>, ask: Ask, fmt: DiffFormat) -> Outcome {
    let mut needed = EVENT_SCRATCH;
    let mut remaining = ask.idle;
    let mut page = None;
    loop {
        let mut credit = ask.meter.reserve(0).expect("empty reservation");
        let began = Instant::now();
        if !matches!(
            tokio::time::timeout(remaining, credit.grow_wait(needed)).await,
            Ok(Ok(()))
        ) {
            return Err(expired());
        }
        remaining = remaining.saturating_sub(began.elapsed());
        let read_ds = ds.clone();
        let request = ask.clone();
        let result = tokio::task::spawn_blocking(move || {
            let page = match page {
                Some(page) => page,
                None => {
                    #[cfg(test)]
                    share_tests::started(&read_ds, request.after);
                    match request.read(&read_ds) {
                        Ok(page) => page,
                        Err(e) => {
                            let ApiError(_, body) = ApiError::from(e);
                            let frame = sse_frame("error", None, &body.to_string());
                            return Err(if frame.len() <= credit.bytes() {
                                credit.attach(frame)
                            } else {
                                expired()
                            });
                        }
                    }
                }
            };
            Ok(
                match prepare(&read_ds, &page, request.scope(), fmt, credit) {
                    Ok(prepared) => Ok(Arc::new(prepared)),
                    Err(bytes) => Err((bytes, page)),
                },
            )
        })
        .await
        .map_err(|e| internal_error_frame(e.to_string()))??;
        match result {
            Ok(prepared) => {
                #[cfg(test)]
                if !prepared.frames.is_empty() {
                    let id = Arc::as_ptr(&ds) as usize;
                    *share_tests::READS
                        .lock()
                        .entry((id, ask.after))
                        .or_default() += 1;
                }
                return Ok(prepared);
            }
            Err((bytes, p)) if bytes > needed && !remaining.is_zero() => {
                needed = bytes;
                page = Some(p);
            }
            Err(_) => return Err(expired()),
        }
    }
}

/// How long a page that was read stays shared with subscribers that ask for it later,
/// while the dataset's head and readable history have not changed. Subscribers that a
/// commit wakes together ask within this time. A commit annotated in the meantime, which
/// changes neither, reaches them as late as an ordinary read that raced it would.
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

/// What makes two subscribers' pages the same: the dataset, its published head and
/// readable history when the page is asked, the page and its format, and the caller's
/// whole graph view. Views are compared by value, graph rules, triple protections and
/// named view grants with their audit identity included, so callers share a page only
/// when their views are equal.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    /// the dataset's address, which its [`Slot`] keeps from being reused
    ds: usize,
    head: u64,
    /// the commits the dataset can list, so a page is not sent once a compaction, a
    /// trim or a change-log setting has made its commits unreadable
    readable: sparkles::store::ChangesReadable,
    after: u64,
    limit: usize,
    max_quads: u64,
    patch: bool,
    graphs: Option<Arc<sparkles::access::GraphAccess>>,
    graph: Option<oxrdf::GraphName>,
}

impl Key {
    /// The key of the page `ask` names, `None` when the page is read for its subscriber
    /// alone: the caller's view is private to its request, or the dataset's readable
    /// history cannot be read without waiting.
    fn new(ds: &Arc<Dataset>, ask: &Ask, fmt: DiffFormat) -> Option<Key> {
        if ask.graphs.as_deref().is_some_and(request_private) {
            return None;
        }
        let head = ds.store.snapshot().commit;
        Some(Key {
            ds: Arc::as_ptr(ds) as usize,
            head,
            readable: ds.store.changes_readable()?,
            after: ask.after,
            limit: ask.limit,
            max_quads: ask.max_quads,
            patch: fmt != DiffFormat::Json,
            graphs: ask.graphs.clone(),
            graph: ask.graph.clone(),
        })
    }
}

/// Whether a view is equal only to itself: a guard that the disclosure guard decides
/// for one request, whose decider is compared by identity. No other request asks for its
/// pages, so they are not shared, and take no slot from views that do share.
fn request_private(g: &sparkles::access::GraphAccess) -> bool {
    g.read.undecided()
        || g.write.undecided()
        || g.triples.as_ref().is_some_and(|t| {
            t.rules
                .iter()
                .any(|r| r.read.undecided() || r.write.undecided())
        })
}

/// Where a shared page stands.
enum State {
    /// read by the job `id`, which owns the read whether or not its subscribers stay,
    /// and settles the slot when the read ends
    Reading {
        id: u64,
        job: tokio::task::AbortHandle,
    },
    /// read and kept since `since`, counting `bytes` against the bound
    Kept { since: Instant, bytes: usize },
}

/// A page being read, or read and kept.
struct Slot {
    /// keeps the dataset's allocation, and so the address in the [`Key`], from reuse
    ds: std::sync::Weak<Dataset>,
    /// the page once its read ends, which every subscriber of the slot waits for
    page: tokio::sync::watch::Receiver<Option<Outcome>>,
    state: State,
}

/// The pages shared between subscribers, bounded in slots and bytes.
pub(super) struct Shared {
    slots: std::collections::HashMap<Key, Slot>,
    /// the bytes of the kept pages
    bytes: usize,
    /// the id of the next read
    next: u64,
    /// the task that drops kept pages as their time runs out, while there are any
    sweeper: Option<tokio::task::AbortHandle>,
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
            next: 0,
            sweeper: None,
            max_slots,
            max_bytes,
            max_page,
            ttl,
        }
    }

    /// Drop the slots that no one may use again: kept pages past their time, the slots
    /// of dropped datasets, and reads whose job ended without settling them, as when its
    /// runtime stopped.
    fn purge(&mut self, now: Instant) {
        let (bytes, ttl) = (&mut self.bytes, self.ttl);
        self.slots.retain(|_, s| {
            let keep = s.ds.strong_count() > 0
                && match &s.state {
                    State::Kept { since, .. } => now.duration_since(*since) < ttl,
                    State::Reading { job, .. } => !job.is_finished(),
                };
            if !keep && let State::Kept { bytes: n, .. } = s.state {
                *bytes -= n;
            }
            keep
        });
    }

    /// When the next kept page's time runs out.
    fn next_expiry(&self) -> Option<Instant> {
        self.slots
            .values()
            .filter_map(|s| match s.state {
                State::Kept { since, .. } => Some(since + self.ttl),
                State::Reading { .. } => None,
            })
            .min()
    }

    /// The page of `key`, which subscribers wait for: the read in flight or the kept
    /// page when there is one, else a new read that a job of its own runs. `None` when
    /// every slot is taken, and the subscriber reads the page alone.
    fn join(
        this: &'static parking_lot::Mutex<Shared>,
        ds: &Arc<Dataset>,
        key: Key,
        ask: &Ask,
        fmt: DiffFormat,
    ) -> Option<tokio::sync::watch::Receiver<Option<Outcome>>> {
        let mut s = this.lock();
        s.purge(Instant::now());
        if let Some(slot) = s.slots.get(&key) {
            return Some(slot.page.clone());
        }
        if s.slots.len() >= s.max_slots {
            return None;
        }
        let (tx, page) = tokio::sync::watch::channel(None);
        let id = s.next;
        s.next += 1;
        let (read_ds, read_ask, read_key) = (ds.clone(), ask.clone(), key.clone());
        // The job settles its slot under the lock held here, so it finds the slot
        // inserted below.
        let job = tokio::spawn(async move {
            let out = read_page(read_ds, read_ask, fmt).await;
            let start_sweeper = this.lock().settle(&read_key, id, &out);
            tx.send_replace(Some(out));
            if start_sweeper {
                Shared::sweep(this);
            }
        });
        s.slots.insert(
            key,
            Slot {
                ds: Arc::downgrade(ds),
                page: page.clone(),
                state: State::Reading {
                    id,
                    job: job.abort_handle(),
                },
            },
        );
        Some(page)
    }

    /// After read `id`: keep its page for later subscribers, or drop the slot when the
    /// page is empty (a subscriber that finds none waits for a commit and asks again),
    /// ends the stream with an `error` event, is an error, or is too large. Kept pages
    /// are evicted oldest first to stay within the byte bound. `true` when the page is
    /// kept.
    fn settle(&mut self, key: &Key, id: u64, out: &Outcome) -> bool {
        let Some(s) = self.slots.get_mut(key) else {
            return false;
        };
        if !matches!(s.state, State::Reading { id: i, .. } if i == id) {
            return false;
        }
        let keep = match out {
            Ok(p) if p.reusable() && p.bytes <= self.max_page => p.bytes,
            _ => {
                self.slots.remove(key);
                return false;
            }
        };
        s.state = State::Kept {
            since: Instant::now(),
            bytes: keep,
        };
        self.bytes += keep;
        while self.bytes > self.max_bytes {
            let Some(oldest) = self
                .slots
                .iter()
                .filter_map(|(k, s)| match s.state {
                    State::Kept { since, .. } => Some((k, since)),
                    State::Reading { .. } => None,
                })
                .min_by_key(|(_, since)| *since)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(Slot {
                state: State::Kept { bytes, .. },
                ..
            }) = self.slots.remove(&oldest)
            {
                self.bytes -= bytes;
            }
        }
        self.slots.contains_key(key)
    }

    /// Make sure a task drops the kept pages as their time runs out, so pages and the
    /// views in their keys go also when no subscriber asks again. The task sleeps until
    /// the next page's time is up and ends once no page is kept.
    fn sweep(this: &'static parking_lot::Mutex<Shared>) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let mut s = this.lock();
        if s.sweeper.as_ref().is_some_and(|h| !h.is_finished()) {
            return;
        }
        // The task's first look waits for the lock held here, so the handle is set
        // before the task can clear it.
        let task = rt.spawn(async move {
            loop {
                let next = {
                    let mut s = this.lock();
                    s.purge(Instant::now());
                    let next = s.next_expiry();
                    if next.is_none() {
                        s.sweeper = None;
                    }
                    next
                };
                let Some(at) = next else {
                    return;
                };
                tokio::time::sleep_until(tokio::time::Instant::from_std(at)).await;
            }
        });
        s.sweeper = Some(task.abort_handle());
    }

    /// The page of `ask`, read once for every subscriber that asks for the same [`Key`]
    /// while it is read or kept. The read belongs to its slot, so a subscriber dropped
    /// while it waits leaves the read running for the others, and no second read starts.
    async fn page(
        this: &'static parking_lot::Mutex<Shared>,
        ds: &Arc<Dataset>,
        ask: &Ask,
        fmt: DiffFormat,
    ) -> Outcome {
        let joined = Key::new(ds, ask, fmt).and_then(|key| Shared::join(this, ds, key, ask, fmt));
        let Some(mut page) = joined else {
            return read_page(ds.clone(), ask.clone(), fmt).await;
        };
        let out = match page.wait_for(Option::is_some).await {
            Ok(out) => out.clone(),
            Err(_) => None,
        };
        out.unwrap_or_else(|| Err(internal_error_frame("the read of the page stopped".into())))
    }

    #[cfg(test)]
    pub(super) fn slots(&self, ds: &Arc<Dataset>) -> (usize, usize) {
        let id = Arc::as_ptr(ds) as usize;
        let mine = self.slots.iter().filter(|(k, _)| k.ds == id);
        mine.fold((0, 0), |(reading, kept), (_, s)| match s.state {
            State::Reading { .. } => (reading + 1, kept),
            State::Kept { .. } => (reading, kept + 1),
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
                let next = p.next;
                self.page = None;
                if next > self.ask.after {
                    self.ask.after = next;
                    return Some((sse_cursor(next), self));
                }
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
                Ok(p) if p.frames.is_empty() && p.next <= self.ask.after => {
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
    //! Test hooks of the shared pages: counts of the pages read, by dataset and the
    //! commit they start after, a gate that holds a dataset's reads, and the feed's
    //! internals.
    use super::*;

    type Counts =
        std::sync::LazyLock<parking_lot::Mutex<std::collections::HashMap<(usize, u64), usize>>>;

    /// Pages with at least one commit read, by dataset address and `after`.
    pub(crate) static READS: Counts = std::sync::LazyLock::new(Default::default);
    /// Reads started on a blocking thread, by dataset address and `after`.
    static STARTED: Counts = std::sync::LazyLock::new(Default::default);
    /// The gates that hold the reads of a dataset, by its address.
    static GATES: std::sync::LazyLock<
        parking_lot::Mutex<std::collections::HashMap<usize, Arc<Gate>>>,
    > = std::sync::LazyLock::new(Default::default);

    /// Holds the reads of one dataset until it is released.
    pub(crate) struct Gate {
        id: usize,
        open: parking_lot::Mutex<bool>,
        cv: parking_lot::Condvar,
    }

    impl Gate {
        /// Let the held reads and every later one run.
        pub(crate) fn release(&self) {
            GATES.lock().remove(&self.id);
            *self.open.lock() = true;
            self.cv.notify_all();
        }
    }

    /// Hold the reads of `ds` until the gate is released.
    pub(crate) fn hold(ds: &Arc<Dataset>) -> Arc<Gate> {
        let id = Arc::as_ptr(ds) as usize;
        let g = Arc::new(Gate {
            id,
            open: parking_lot::Mutex::new(false),
            cv: parking_lot::Condvar::new(),
        });
        GATES.lock().insert(id, g.clone());
        g
    }

    /// Count a read of `ds` started, and wait while a gate holds the dataset's reads.
    pub(super) fn started(ds: &Dataset, after: u64) {
        let id = ds as *const Dataset as usize;
        *STARTED.lock().entry((id, after)).or_default() += 1;
        let gate = GATES.lock().get(&id).cloned();
        if let Some(g) = gate {
            let mut open = g.open.lock();
            while !*open {
                g.cv.wait(&mut open);
            }
        }
    }

    pub(crate) fn retained(ds: &Arc<Dataset>) -> bool {
        let mut shared = SHARED.lock();
        shared.purge(Instant::now());
        shared.slots(ds) != (0, 0)
    }

    /// The pages with commits read so far for `ds` after `after`.
    pub(crate) fn reads(ds: &Arc<Dataset>, after: u64) -> usize {
        READS
            .lock()
            .get(&(Arc::as_ptr(ds) as usize, after))
            .copied()
            .unwrap_or(0)
    }

    /// The reads started so far for `ds` after `after`, whatever they found.
    pub(crate) fn starts(ds: &Arc<Dataset>, after: u64) -> usize {
        STARTED
            .lock()
            .get(&(Arc::as_ptr(ds) as usize, after))
            .copied()
            .unwrap_or(0)
    }

    /// Shared pages of a test's own, which live as long as the process as the
    /// process's own do.
    pub(crate) fn shared(
        max_slots: usize,
        max_bytes: usize,
        max_page: usize,
        ttl: Duration,
    ) -> &'static parking_lot::Mutex<Shared> {
        Box::leak(Box::new(parking_lot::Mutex::new(Shared::new(
            max_slots, max_bytes, max_page, ttl,
        ))))
    }

    /// The page of `ds` after `after` that a subscriber with `graphs` reads, from
    /// `shared`.
    pub(crate) async fn page(
        shared: &'static parking_lot::Mutex<Shared>,
        ds: &Arc<Dataset>,
        after: u64,
        limit: usize,
        patch: bool,
        graphs: Option<Arc<sparkles::access::GraphAccess>>,
    ) -> Outcome {
        page_within(shared, ds, after, limit, patch, graphs, 0).await
    }

    /// [`page`] with at most `max_quads` changes listed (0: no limit).
    pub(crate) async fn page_within(
        shared: &'static parking_lot::Mutex<Shared>,
        ds: &Arc<Dataset>,
        after: u64,
        limit: usize,
        patch: bool,
        graphs: Option<Arc<sparkles::access::GraphAccess>>,
        max_quads: u64,
    ) -> Outcome {
        let ask = Ask {
            meter: sparkles_runtime::server_memory::Admission::default().response_meter(),
            idle: Duration::from_secs(30),
            after,
            limit,
            max_quads,
            graphs,
            graph: None,
            cancel: None,
            timeout: Duration::from_secs(60),
        };
        let fmt = if patch {
            DiffFormat::Patch(sparkles::patch::MEDIA_TYPE)
        } else {
            DiffFormat::Json
        };
        Shared::page(shared, ds, &ask, fmt).await
    }

    /// A kept page of `bytes` bytes for `ds` after `after`, as a read would settle it.
    pub(crate) fn keep(
        shared: &'static parking_lot::Mutex<Shared>,
        ds: &Arc<Dataset>,
        after: u64,
        bytes: usize,
    ) {
        let key = Key {
            ds: Arc::as_ptr(ds) as usize,
            head: 0,
            readable: ds.store.changes_readable().unwrap(),
            after,
            limit: 1,
            max_quads: 0,
            patch: false,
            graphs: None,
            graph: None,
        };
        let frame = Frame {
            seq: after + 1,
            bytes: Bytes::from(vec![b'x'; bytes]),
            last: false,
        };
        let out: Outcome = Ok(Arc::new(Prepared {
            frames: vec![frame],
            after,
            next: after + 1,
            _table: sparkles_runtime::server_memory::Admission::default()
                .response_meter()
                .reserve(0)
                .unwrap(),
            bytes,
        }));
        // a job that never ends, whose read the page stands for
        let job = tokio::spawn(std::future::pending::<()>()).abort_handle();
        let kept = {
            let mut s = shared.lock();
            s.purge(Instant::now());
            if s.slots.len() >= s.max_slots || s.slots.contains_key(&key) {
                job.abort();
                return;
            }
            let id = s.next;
            s.next += 1;
            let (_, page) = tokio::sync::watch::channel(Some(out.clone()));
            let state = State::Reading {
                id,
                job: job.clone(),
            };
            s.slots.insert(
                key.clone(),
                Slot {
                    ds: Arc::downgrade(ds),
                    page,
                    state,
                },
            );
            s.settle(&key, id, &out)
        };
        job.abort();
        if kept {
            Shared::sweep(shared);
        }
    }

    /// The bytes a frame of an event holds: the buffer it is written into, allocated
    /// at the event's length.
    pub(crate) fn frame_capacity(event: &str, id: Option<u64>, data: &str) -> (usize, usize) {
        let v = sse_frame_vec(event, id, data);
        (v.len(), v.capacity())
    }

    /// What a page of `frames` frames of `bytes` bytes in all is charged.
    pub(crate) fn charge(frames: usize, bytes: usize) -> usize {
        std::mem::size_of::<Prepared>() + frames * FRAME_OVERHEAD + bytes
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

    #[test]
    fn frames_hold_no_spare_capacity() {
        let many = "A <urn:s> <urn:p> <urn:o> .\n".repeat(20_000);
        let mixed = "a\r\nb\rc\n\n\nd".repeat(5_000);
        let cases: [(&str, Option<u64>, &str); 6] = [
            ("commit", Some(7), many.as_str()),
            ("commit", Some(u64::MAX), mixed.as_str()),
            ("commit", Some(0), "\n"),
            ("error", None, ""),
            ("error", None, r#"{"error":"x"}"#),
            ("commit", Some(12), "no line breaks at all"),
        ];
        for (event, id, data) in cases {
            let (len, cap) = frame_capacity(event, id, data);
            assert_eq!(len, cap, "{event} {id:?}");
            assert_eq!(sse_frame(event, id, data).len(), len);
        }
    }
}

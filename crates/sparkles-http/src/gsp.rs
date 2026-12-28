//! Graph Store Protocol (GSP) and multipart/raw upload handlers.

use super::*;
use sparkles::task::display_name;

/// Report of a write: its operation and the quads it changed.
pub(super) fn write_report(op: Op, quads: u64) -> RequestReport {
    RequestReport {
        operation: Some(op),
        rows: Some(quads),
        ..Default::default()
    }
}

pub(super) use sparkles_runtime::http::conditional::Target;

/// List a write that loads RDF as a `load` task while it runs, unless it is a dry run.
fn load_task(
    st: &Arc<AppState>,
    ds: &Dataset,
    headers: &HeaderMap,
    opts: &mut sparkles::guard::WriteOptions,
) -> Option<LoadTask> {
    if opts.dry_run.is_some() {
        return None;
    }
    let id = headers
        .get(&sparkles_runtime::obs::X_REQUEST_ID)
        .and_then(|v| v.to_str().ok());
    let task = LoadTask::new(st, ds, id);
    opts.load_progress = Some(task.observer());
    Some(task)
}

/// End the task of a load with the load's `result`.
fn end_load<R>(task: Option<LoadTask>, result: &sparkles::Result<(u64, R)>) {
    if let Some(task) = task {
        task.finish(result.as_ref().map(|(n, _)| *n));
    }
}

/// Whether the target is a guarded graph, which a view decides only against a snapshot.
fn target_is_guarded(t: &Target) -> bool {
    matches!(t, Target::Named(iri) if sparkles_runtime::graphrag::settings::is_guarded(iri))
}

fn gsp_target(params: &Params) -> Target {
    if params.has("default") {
        Target::Default
    } else if let Some(g) = params.get("graph") {
        if g == "default" || g == sparkles::sparql::ctx::DEFAULT_GRAPH_IRI {
            Target::Default
        } else if g == "union" || g == sparkles::sparql::ctx::UNION_GRAPH_IRI {
            Target::Union
        } else {
            Target::Named(g.to_string())
        }
    } else {
        Target::Dataset
    }
}

/// A serializer of a Graph Store GET body: oxrdfio's, or one of Jena's syntaxes.
enum GraphOut<'a, W: std::io::Write> {
    Direct(&'a mut dyn FnMut(&oxrdf::Quad) -> sparkles::Result<()>),
    Rdf(Box<oxrdfio::WriterQuadSerializer<W>>),
    Jena(jena_formats::RdfWriter<W>),
    /// a writer that has finished
    Done,
}

impl<W: std::io::Write> GraphOut<'_, W> {
    fn new(fmt: OutFormat, prefixes: std::collections::BTreeMap<String, String>, w: W) -> Self {
        match fmt {
            OutFormat::Rdf(f) => GraphOut::Rdf(Box::new(
                sparkles::io::with_prefixes(RdfSerializer::from_format(f), prefixes).for_writer(w),
            )),
            OutFormat::Jena(j) => GraphOut::Jena(jena_formats::RdfWriter::new(j, w)),
        }
    }

    fn triple(&mut self, t: oxrdf::Triple) -> sparkles::Result<()> {
        match self {
            GraphOut::Direct(push) => push(&t.in_graph(oxrdf::GraphName::DefaultGraph))?,
            GraphOut::Rdf(s) => s.serialize_triple(&t)?,
            GraphOut::Jena(s) => s.triple(&t)?,
            GraphOut::Done => {}
        }
        Ok(())
    }

    fn quad(&mut self, q: &oxrdf::Quad) -> sparkles::Result<()> {
        match self {
            GraphOut::Direct(push) => push(q)?,
            GraphOut::Rdf(s) => s.serialize_quad(q)?,
            GraphOut::Jena(s) => s.quad(q)?,
            GraphOut::Done => {}
        }
        Ok(())
    }

    fn finish(&mut self) -> sparkles::Result<()> {
        match std::mem::replace(self, GraphOut::Done) {
            GraphOut::Direct(_) => {}
            GraphOut::Rdf(s) => {
                s.finish()?;
            }
            GraphOut::Jena(s) => {
                s.finish()?;
            }
            GraphOut::Done => {}
        }
        Ok(())
    }
}

/// What a Graph Store GET exports.
#[derive(Clone, Copy)]
enum Export {
    /// one graph's triples
    Graph(Id),
    /// the triples of every named graph, each once (Fuseki's `?graph=union`)
    Union,
    /// every quad
    Dataset,
}

/// Keeps the handler's cancellation guard alive for the duration of a streamed GSP body
/// so returning the response does not cancel the cursor, while a client disconnect does.
struct GuardedBody {
    inner: axum::body::BodyDataStream,
    _guard: sparkles_runtime::obs::CancelOnDrop,
}

impl futures_util::Stream for GuardedBody {
    type Item = Result<axum::body::Bytes, axum::Error>;
    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        std::pin::Pin::new(&mut self.inner).poll_next(cx)
    }
}

/// Include queueing and preparation in the export timeout. Keep the original
/// duration for the read receipt until serialization starts.
fn anchor_deadline(
    opts: &mut sparkles::sparql::QueryOptions,
    started: std::time::Instant,
) -> sparkles::Result<()> {
    if let Some(timeout) = opts.timeout {
        let relative = started
            .checked_add(timeout)
            .ok_or_else(|| sparkles::Error::invalid("query timeout is too large"))?;
        opts.deadline = Some(opts.deadline.map_or(relative, |d| d.min(relative)));
    }
    Ok(())
}

/// Graph Store GET body: the triples or quads `what` names, of one snapshot,
/// serialized while scanning (see [`stream`]) under the result-size budget. Returns the
/// body and, for a body returned whole, its bytes and quads.
#[allow(clippy::too_many_arguments)]
async fn graph_body(
    st: Arc<AppState>,
    ds: Arc<Dataset>,
    snap: Arc<sparkles::store::Snapshot>,
    what: Export,
    fmt: OutFormat,
    view: Option<Arc<sparkles::access::GraphAccess>>,
    prepared: Option<sparkles::access::PreparedView>,
    mut opts: sparkles::sparql::QueryOptions,
    cancel_guard: sparkles_runtime::obs::CancelOnDrop,
) -> ApiResult<(axum::body::Body, Option<(u64, u64)>, Option<StreamAbort>)> {
    anchor_deadline(&mut opts, std::time::Instant::now())?;
    opts.timeout = None;
    let mut cancel = opts
        .cancel
        .as_ref()
        .map(|f| sparkles::task::Cancel::from_flag(f.clone()))
        .unwrap_or_default();
    if let Some(sources) = &opts.cancellation {
        cancel = cancel.with_sources(sources.clone());
    }
    let control = stream::StreamControl::for_export(cancel.flag(), opts.deadline);
    let ctl = sparkles::task::Control {
        cancel,
        deadline: opts.deadline,
        ..sparkles::task::Control::none()
    };
    let quads = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let counted = quads.clone();
    // an export reads every block once: keep the blocks queries use cached
    let snap = Arc::new(snap.without_cache_fill());
    let prefixes = sparkles_runtime::settings::prefixes::bound(&st, &ds);
    let limit = st.limits.max_export_bytes;
    let direct = matches!(fmt, OutFormat::Rdf(RdfFormat::JsonLd { .. }))
        .then(|| jsonld::Direct::current(None))
        .flatten();
    let cancel = cancel_guard.0.clone();
    let write = move |w: &mut LimitedWriter<stream::SwitchWriter>| -> sparkles::Result<()> {
        let _prepared = prepared;
        ctl.check()?;
        // Fast direct-from-Format-6 streaming path for unrestricted dataset / single-graph
        // exports without RDFS materialization.
        let unrestricted = view.as_ref().is_none_or(|v| v.reads_all());
        if opts.rdfs.is_none() && unrestricted && matches!(what, Export::Dataset | Export::Graph(_))
        {
            let prefix_list: Vec<(String, String)>;
            let fast_fmt = match (what, fmt) {
                (Export::Dataset, OutFormat::Rdf(RdfFormat::NQuads)) => {
                    Some(sparkles::dump::DumpFormat::NQuads)
                }
                (Export::Graph(_), OutFormat::Rdf(RdfFormat::NTriples)) => {
                    Some(sparkles::dump::DumpFormat::NTriples)
                }
                (Export::Graph(_), OutFormat::Rdf(RdfFormat::Turtle)) => {
                    prefix_list = prefixes
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    Some(sparkles::dump::DumpFormat::Turtle {
                        prefixes: &prefix_list,
                    })
                }
                (Export::Dataset, OutFormat::Rdf(RdfFormat::TriG)) => {
                    prefix_list = prefixes
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    Some(sparkles::dump::DumpFormat::TriG {
                        prefixes: &prefix_list,
                    })
                }
                (Export::Dataset, OutFormat::Jena(jena_formats::JenaFormat::Thrift)) => {
                    Some(sparkles::dump::DumpFormat::Thrift { quads: true })
                }
                (Export::Graph(_), OutFormat::Jena(jena_formats::JenaFormat::Thrift)) => {
                    Some(sparkles::dump::DumpFormat::Thrift { quads: false })
                }
                (Export::Dataset, OutFormat::Jena(jena_formats::JenaFormat::Protobuf)) => {
                    Some(sparkles::dump::DumpFormat::Protobuf { quads: true })
                }
                (Export::Graph(_), OutFormat::Jena(jena_formats::JenaFormat::Protobuf)) => {
                    Some(sparkles::dump::DumpFormat::Protobuf { quads: false })
                }
                _ => None,
            };
            if let Some(dfmt) = fast_fmt {
                let graph = match what {
                    Export::Graph(g) => Some(g),
                    Export::Dataset | Export::Union => None,
                };
                let n = sparkles::dump::dump_snapshot_format(
                    &snap,
                    w,
                    sparkles::dump::DumpOptions {
                        format: dfmt,
                        graph,
                        // Streaming HTTP responses stay single-threaded so each chunk
                        // honors SwitchWriter backpressure, deadlines, and byte budgets.
                        parallel: false,
                    },
                    &ctl,
                )?;
                counted.store(n, std::sync::atomic::Ordering::Relaxed);
                return Ok(());
            }
        }
        let deadline = opts.deadline;
        let cursor = if opts.rdfs.is_some() {
            // The graph cursor runs the same per-graph rewrite as a SPARQL
            // CONSTRUCT. Keep named and default bindings disjoint in a quad export.
            let query = match what {
                Export::Dataset => {
                    "CONSTRUCT { ?s ?p ?o . GRAPH ?g { ?x ?y ?z } } WHERE {
                    { ?s ?p ?o } UNION { GRAPH ?g { ?x ?y ?z } }
                }"
                }
                _ => "CONSTRUCT { ?s ?p ?o } WHERE { ?s ?p ?o }",
            };
            Some(sparkles::sparql::graph_cursor(
                snap.clone(),
                query,
                &opts,
                &Default::default(),
            )?)
        } else {
            None
        };
        let export = move |mut s: GraphOut<'_, &mut LimitedWriter<stream::SwitchWriter>>,
                           cursor: Option<sparkles::sparql::GraphCursor>|
              -> sparkles::Result<()> {
            if let Some(mut cursor) = cursor {
                while let Some(batch) = cursor.next_batch()? {
                    ctl.check()?;
                    for q in batch.quads() {
                        if matches!(what, Export::Dataset) {
                            s.quad(q)?;
                        } else {
                            s.triple(q.clone().into())?;
                        }
                    }
                    counted.fetch_add(batch.len() as u64, std::sync::atomic::Ordering::Relaxed);
                }
                s.finish()?;
                return ctl.check();
            }
            let (perm, prefix) = match what {
                Export::Graph(g) => (Perm::Gspo, vec![g.0]),
                Export::Dataset => (Perm::Gspo, Vec::new()),
                // SPOG order: the copies of a triple in several graphs are adjacent
                Export::Union => (Perm::Spo, Vec::new()),
            };
            let mut n = 0u64;
            let mut last: Option<[u64; 3]> = None;
            // the whole dataset through a graph view: the quads of the graphs it reads
            let mut readable: std::collections::HashMap<u64, bool> = Default::default();
            let view = view.filter(|v| !v.reads_all());
            let mut write = |k: &[u64; 4]| -> sparkles::Result<()> {
                let quad = perm.to_quad(k);
                if let Some(v) = &view
                    && !*readable
                        .entry(quad[3].0)
                        .or_insert_with(|| v.readable_id(&snap, quad[3]))
                {
                    return Ok(());
                }
                if let Export::Union = what {
                    let spo = [quad[0].0, quad[1].0, quad[2].0];
                    if quad[3] == Id::DEFAULT_GRAPH || last == Some(spo) {
                        return Ok(());
                    }
                    last = Some(spo);
                }
                if let Some(q) = snap.quad_to_terms(&quad) {
                    if let Export::Dataset = what {
                        s.quad(&q)?;
                    } else {
                        s.triple(q.into())?;
                    }
                    n += 1;
                }
                Ok(())
            };
            // serialize while scanning: nothing but the current block is held
            snap.scan_checked(
                perm,
                &prefix,
                || ctl.check(),
                |c| {
                    match c {
                        Chunk::Block(b, start, end) => {
                            for i in start..end {
                                if (i - start).is_multiple_of(1024) {
                                    ctl.check()?;
                                }
                                write(&b.key(i))?;
                            }
                        }
                        Chunk::Row(k) => write(&k)?,
                    }
                    Ok(true)
                },
            )?;
            ctl.check()?;
            counted.store(n, std::sync::atomic::Ordering::Relaxed);
            s.finish()?;
            ctl.check()
        };
        match direct {
            Some(direct) => {
                let budget = cursor.as_ref().map(|c| c.output_budget());
                direct.run(cancel, deadline, limit, budget, |push| {
                    export(GraphOut::Direct(push), cursor)
                })
            }
            None => export(GraphOut::new(fmt, prefixes, w), cursor),
        }
    };
    let timeouts = stream_timeouts(&st);
    let (name, st) = (ds.name.clone(), Arc::downgrade(&st));
    drop(ds);
    let body = stream::serialize_controlled(limit, control, false, timeouts, write, move |end| {
        if let Some(st) = st.upgrade() {
            st.metrics
                .add_response_bytes(Some(&name), Op::Gsp, end.bytes);
        }
        stream_end_log("graph store", &end);
    })
    .await?;
    let abort = body.abort_handle();
    Ok(match body {
        stream::Serialized::Whole { body, .. } => {
            drop(cancel_guard);
            let whole = (
                body.len() as u64,
                quads.load(std::sync::atomic::Ordering::Relaxed),
            );
            (axum::body::Body::from(body), Some(whole), abort)
        }
        stream::Serialized::Streamed(body) | stream::Serialized::Timed { body, .. } => (
            axum::body::Body::from_stream(GuardedBody {
                inner: body.into_data_stream(),
                _guard: cancel_guard,
            }),
            None,
            abort,
        ),
    })
}

pub(super) async fn gsp(
    st: St,
    name: Path<String>,
    p: Extension<Principal>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: axum::body::Body,
) -> ApiResult {
    gsp_on(st, name, p, method, uri, headers, body, None).await
}

/// A Graph Store request on the graph `direct` names (direct naming), else on the
/// target its parameters name.
#[allow(clippy::too_many_arguments)]
pub(super) async fn gsp_on(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: axum::body::Body,
    direct: Option<String>,
) -> ApiResult {
    // every write needs write access, whichever route (or fallthrough) led here
    if !matches!(method, Method::GET | Method::HEAD)
        && let Some(denied) = sparkles_runtime::auth::dataset_denial(
            &st,
            &p,
            &headers,
            &name,
            Level::Write,
            sparkles_runtime::auth::Endpoint::GspRw,
        )
    {
        return Ok(denied);
    }
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    if params.all("graph").len() + params.all("default").len() + usize::from(direct.is_some()) > 1 {
        return Err(err(StatusCode::BAD_REQUEST, "choose one graph target"));
    }
    let target = match direct {
        Some(iri) => Target::Named(iri),
        None => gsp_target(&params),
    };
    if matches!(target, Target::Union) && !matches!(method, Method::GET | Method::HEAD) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "the union graph is read-only: name a graph, or the default graph",
        ));
    }
    let reads = matches!(method, Method::GET | Method::HEAD);
    let view = p.view(
        &name,
        if reads {
            sparkles_runtime::auth::Endpoint::GspR
        } else {
            sparkles_runtime::auth::Endpoint::GspRw
        },
    );
    let restricted = view.is_some();
    // a write to a graph outside the caller's write graphs is refused before the body is
    // read or the graph looked up
    if !reads && let Some(v) = &view {
        let ok = match &target {
            Target::Default => v.writable(None),
            Target::Named(iri) => v.writable_iri(iri),
            // replacing or clearing everything needs every graph; a POST of quads is
            // checked quad by quad
            Target::Dataset => method == Method::POST,
            Target::Union => false,
        };
        if !ok {
            let msg = match &target {
                Target::Default => format!("write access to the default graph of /{name} required"),
                Target::Named(iri) => format!("write access to graph <{iri}> of /{name} required"),
                Target::Dataset | Target::Union => {
                    format!("write access to every graph of /{name} required")
                }
            };
            return Ok(sparkles_runtime::auth::forbidden(&p, &msg));
        }
    }
    match method {
        Method::GET | Method::HEAD => {
            use sparkles_runtime::resources::export::{self, DatasetCut, Versions};
            let quads = matches!(target, Target::Dataset);
            let fmt = negotiation::export(&params, &headers, quads)?;
            let head = method == Method::HEAD;
            // resolve the graph (or 404) before the response starts
            let at = history::at_param(&params)?;
            // without `at`, the resource is its own Memento TimeGate (RFC 7089)
            let datetime = match at {
                None => history::accept_datetime(&headers)?,
                Some(_) => None,
            };
            let mut opts = query_options(&st, &ds, &params);
            anchor_deadline(&mut opts, std::time::Instant::now())?;
            // The GSP target alone selects the graph. Never inherit a merged
            // default, inferred overlay or SPARQL protocol dataset parameters.
            opts.default_graph_extra.clear();
            opts.named_graph_uris.clear();
            opts.default_graph_uris = match &target {
                Target::Named(iri) => vec![iri.clone()],
                Target::Union => vec![sparkles::sparql::ctx::UNION_GRAPH_IRI.to_owned()],
                _ => Vec::new(),
            };
            opts.union_default_graph = Some(false);
            opts.graphs = view.clone();
            let wants_receipt = read_receipt::wanted(&params);
            let hidden = |v: &Option<Arc<sparkles::access::GraphAccess>>, t: &Target| match (v, t) {
                (Some(v), Target::Default) => !v.read.default_graph(),
                (Some(v), Target::Named(iri)) => !v.read.allows_iri(iri),
                _ => false,
            };
            // a graph the caller cannot read answers like a missing one
            let missing = |t: &Target| match t {
                Target::Named(iri) => err(StatusCode::NOT_FOUND, format!("no such graph: <{iri}>")),
                _ => err(
                    StatusCode::NOT_FOUND,
                    format!(
                        "no such graph: <{}>",
                        sparkles::sparql::ctx::DEFAULT_GRAPH_IRI
                    ),
                ),
            };
            if hidden(&view, &target) && !target_is_guarded(&target) {
                return Err(missing(&target));
            }
            let policy = export::requested_policy(st.license_policy, &headers);
            let (cancel, cancel_guard) = cancel_on_drop();
            let (snap, what, resolved, view, prepared, warning, opts, receipt) = blocking({
                let st = st.clone();
                let ds = ds.clone();
                let read_view = view.clone();
                let mut opts = opts;
                opts.cancel = Some(cancel.clone());
                move || {
                    let at = match datetime {
                        Some(ms) => Some(history::negotiate_datetime(&ds, ms)?),
                        None => at,
                    };
                    let (snap, resolved) = history::snapshot_for(&ds, at.as_ref(), &opts)?;
                    // guarded graphs and triple protections are prepared under request controls (D3-409)
                    let prep = sparkles::access::Preparation::for_request(&opts)?;
                    let prepared = read_view
                        .as_ref()
                        .map(|v| v.masked_controlled_read_only(&snap, &prep))
                        .transpose()?;
                    let view = prepared.as_ref().map(|p| p.access_arc());
                    if hidden(&view, &target) {
                        return Err(missing(&target));
                    }
                    // protections of triples: the graph as the caller sees it, and a
                    // graph whose every quad is hidden answers like a missing one
                    let original = snap.clone();
                    let snap = match &prepared {
                        Some(p) => p.snapshot_arc(),
                        None => snap,
                    };
                    let what = match &target {
                        Target::Default => Export::Graph(Id::DEFAULT_GRAPH),
                        Target::Named(iri) => {
                            let graph = snap.lookup_iri(iri).ok_or_else(|| missing(&target))?;
                            if snap.count_checked(Perm::Gspo, &[graph.0], &|| prep.check())? == 0 {
                                return Err(missing(&target));
                            }
                            Export::Graph(graph)
                        }
                        Target::Union => Export::Union,
                        Target::Dataset => Export::Dataset,
                    };
                    let main = ds.main();
                    let cut = DatasetCut {
                        name: &ds.name,
                        main: &main.as_deref().unwrap_or(&ds).store,
                        selected: &ds.store,
                        commit: snap.commit,
                        versions: if resolved.as_ref().is_some_and(|r| r.historical) {
                            Versions::Historical
                        } else {
                            Versions::Current
                        },
                    };
                    // A graph-backed schema is an export input. Use it only when
                    // it belongs to the caller's view and include it in coverage.
                    let mut schema_graph = None;
                    if let Some(sparkles::sparql::rdfs::SchemaSource::Graph(name)) =
                        opts.rdfs.as_deref().map(|r| &r.source)
                    {
                        schema_graph = name
                            .as_deref()
                            .map_or(Some(Id::DEFAULT_GRAPH), |iri| snap.lookup_iri(iri))
                            .filter(|&g| view.as_ref().is_none_or(|v| v.readable_id(&snap, g)));
                        if schema_graph.is_none() {
                            opts.rdfs = None;
                        }
                    }
                    let mut graphs = Vec::new();
                    let selected = match what {
                        Export::Graph(target) => {
                            graphs.push(target);
                            graphs.extend(schema_graph);
                            export::GraphSelection::Only(&graphs)
                        }
                        Export::Union if schema_graph != Some(Id::DEFAULT_GRAPH) => {
                            export::GraphSelection::Named
                        }
                        _ => export::GraphSelection::All,
                    };
                    let target_graphs =
                        export::selection_graph_count(&snap, view.as_deref(), selected)?;
                    let control = export::CheckControl {
                        cancel: Some(&cancel),
                        deadline: opts.deadline,
                    };
                    let mut includes = export::snapshot_coverage(&snap, view.as_deref(), selected);
                    let catalog = export::read(&st.resources);
                    let blocked = cut.blocked_with(
                        &st.resources,
                        catalog.as_deref(),
                        &mut includes,
                        target_graphs,
                        control,
                    )?;
                    let warning = export::http(policy, blocked, "graph-store")?;
                    drop(includes);
                    let receipt = wants_receipt.then(|| {
                        let inferred = match &target {
                            Target::Default => false,
                            Target::Named(iri) => iri == sparkles::store::INFERRED_GRAPH,
                            Target::Union | Target::Dataset => true,
                        };
                        read_receipt::of_export(
                            &ds,
                            &snap,
                            resolved.as_ref(),
                            inferred,
                            &opts,
                            view.as_deref(),
                            st.limits.max_export_bytes,
                        )
                    });
                    prep.check()?;
                    // The cursor binds and masks the same original snapshot.
                    let (snap, prepared) = if opts.rdfs.is_some() {
                        (original, None)
                    } else {
                        (snap, prepared)
                    };
                    Ok((snap, what, resolved, view, prepared, warning, opts, receipt))
                }
            })
            .await?;
            let seq = snap.commit;
            let ct = [(header::CONTENT_TYPE, fmt.media_type())];
            let mut report = RequestReport {
                operation: Some(Op::Gsp),
                ..Default::default()
            };
            let id = ds.store.dataset_id();
            let tag = if opts.rdfs.is_some() {
                use std::hash::{Hash, Hasher};
                let mut hash = std::collections::hash_map::DefaultHasher::new();
                super::graph::rdfs_key(opts.rdfs.as_deref()).hash(&mut hash);
                conditional::etag(
                    id,
                    seq,
                    &format!("{}.rdfs-{:016x}", fmt.file_extension(), hash.finish()),
                )
            } else {
                conditional::etag(id, seq, fmt.file_extension())
            };
            let negotiated = format_param(&params).is_none();
            let receipt = receipt.as_ref().and_then(read_receipt::header_value);
            let mut resp = match conditional::check_read(&headers, id, seq, &tag)? {
                conditional::ReadOutcome::NotModified => conditional::not_modified(&tag),
                conditional::ReadOutcome::Send if head => ct.into_response(),
                conditional::ReadOutcome::Send => {
                    let (body, whole, abort) = graph_body(
                        st.clone(),
                        ds.clone(),
                        snap,
                        what,
                        fmt,
                        view.clone(),
                        prepared,
                        opts,
                        cancel_guard,
                    )
                    .await?;
                    if let Some((bytes, quads)) = whole {
                        report.response_bytes = Some(bytes);
                        report.rows = Some(quads);
                    }
                    let mut response = (ct, body).into_response();
                    if let Some(abort) = abort {
                        response.extensions_mut().insert(abort);
                    }
                    response
                }
            };
            if let Some(receipt) = receipt.filter(|_| resp.status() == StatusCode::OK) {
                resp.headers_mut()
                    .insert(read_receipt::SPARKLES_READ_RECEIPT, receipt);
            }
            let mut resp = with_commit(conditional::with_etag(resp, &tag, negotiated), &ds, seq);
            resp.headers_mut().append(
                header::VARY,
                header::HeaderValue::from_static(export::POLICY_HEADER),
            );
            let resp = match (&resolved, datetime) {
                (Some(r), Some(_)) => history::memento_headers(resp, r, &uri),
                (None, _) => {
                    let mut resp = resp;
                    resp.headers_mut().append(
                        header::VARY,
                        header::HeaderValue::from_static("accept-datetime"),
                    );
                    resp
                }
                (Some(_), None) => history::history_headers(resp, resolved.as_ref(), &uri),
            };
            Ok(report.attach(warning.response(resp)))
        }
        // a CSV or TSV table, mapped into the graph (F19 §2.3)
        Method::PUT | Method::POST | Method::DELETE
            if gsp_csv::is_table(&content_type(&headers)).is_some() =>
        {
            let kind = gsp_csv::is_table(&content_type(&headers)).expect("checked");
            gsp_csv::write(
                st.clone(),
                ds,
                &p,
                method,
                params,
                headers,
                body,
                target,
                view,
                kind,
            )
            .await
        }
        Method::PUT | Method::POST => {
            if st.read_only && !st.allow_dry_runs {
                return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
            }
            history::reject_at(&params)?;
            let ct = content_type(&headers);
            // Jena's RDF Thrift, RDF Protobuf, RDF/JSON and TriX are read from the body
            // as the W3C syntaxes are
            let format: sparkles::io::RdfSyntax =
                match jena_formats::JenaFormat::from_media_type(&ct) {
                    Some(j) => j.into(),
                    // an OWL 2 functional-style document is read as the triples its
                    // axioms map to
                    None if ct == sparkles::io::OFN_MEDIA_TYPE => {
                        sparkles::io::RdfSyntax::OwlFunctional
                    }
                    None => sparkles::io::format_for_media_type(
                        headers
                            .get(header::CONTENT_TYPE)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or(&ct),
                    )
                    .or_else(|| params.get("format").and_then(results::rdf_format_from_name))
                    .ok_or_else(|| {
                        err(
                            StatusCode::UNSUPPORTED_MEDIA_TYPE,
                            format!("unsupported content type '{ct}'"),
                        )
                    })?
                    .into(),
                };
            let replace = method == Method::PUT;
            if let Some(response) = estimate(
                &params,
                &headers,
                &body,
                restricted,
                &ds.store,
                replace,
                replace && matches!(target, Target::Dataset),
            )? {
                return Ok(response);
            }
            let wanted = receipt_wanted(&params, &headers);
            let (mut wopts, _cancel_on_drop) =
                body_write_options(&st, &params, &headers, Some(&p))?;
            wopts.opts.precondition =
                conditional::write_precondition(&headers, ds.store.dataset_id(), &target);
            wopts.opts.graphs = view.clone();
            let reviewed_source = branches::conditional_write(&ds, &mut wopts.opts);
            let dry = wopts
                .opts
                .dry_run
                .as_ref()
                .map(|d| {
                    dry_run::Request::for_write(
                        &st,
                        &headers,
                        &params,
                        d,
                        restricted,
                        Some(&p),
                        &ds,
                        &wopts.opts,
                    )
                })
                .transpose()?;
            let body = spool(body, &mut BodyBudget::new(&st.limits)).await?;
            let listed = load_task(&st, &ds, &headers, &mut wopts.opts);
            let (wopts, timeout) = wopts.start();
            let dry = dry.map(|request| request.started(&wopts));
            let executor = st.write_executor(&ds, &wopts);
            let work = move || {
                let graph = match &target {
                    Target::Named(iri) => Some(
                        oxrdf::NamedNode::new(iri.clone())
                            .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?,
                    ),
                    _ => None,
                };
                let (mut src, _spooled) =
                    body.into_source(format, graph.clone(), st.limits.max_decompressed_bytes);
                // a body for one graph, which Jena's syntaxes refuse to find graphs in
                src.triples_only = !matches!(target, Target::Dataset);
                use sparkles::commit::CommitKind;
                let (input, receipt) = if replace {
                    // parse first, then clear and insert atomically
                    let t = match graph {
                        Some(g) => ReplaceTarget::Named(g),
                        None if matches!(target, Target::Dataset) => ReplaceTarget::All,
                        None => ReplaceTarget::Default,
                    };
                    let result = ds.store.replace_with(t, &[src], CommitKind::GspPut, &wopts);
                    end_load(listed, &result);
                    match (result, dry) {
                        (Err(Error::DryRun(p)), Some(d)) => return Ok(d.respond(&ds, &p)),
                        (r, _) => r.map_err(|e| write_error(e, restricted))?,
                    }
                } else {
                    let result = ds
                        .store
                        .load_counted_with(&[src], CommitKind::GspPost, &wopts);
                    end_load(listed, &result);
                    match (result, dry) {
                        (Err(Error::DryRun(p)), Some(d)) => return Ok(d.respond(&ds, &p)),
                        (r, _) => r.map_err(|e| write_error(e, restricted))?,
                    }
                };
                let count = if replace {
                    input
                } else if receipt.committed {
                    receipt.commit.inserted
                } else {
                    0
                };
                let status = if replace {
                    StatusCode::OK
                } else {
                    StatusCode::CREATED
                };
                let mut body = json!({ "count": count, "tripleCount": count, "quadCount": count });
                if !replace {
                    body["inputCount"] = input.into();
                }
                Ok(
                    write_report(Op::Gsp, count).attach(conditional_write_response(
                        &ds,
                        reviewed_source,
                        status,
                        Some(body),
                        &receipt,
                        wanted,
                        restricted,
                    )),
                )
            };
            executor
                .run(work)
                .await
                .map_err(|e| with_timeout(e, timeout))
        }
        Method::DELETE => {
            if st.read_only && !st.allow_dry_runs {
                return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
            }
            history::reject_at(&params)?;
            let wanted = receipt_wanted(&params, &headers);
            let (mut wopts, _cancel_on_drop) =
                body_write_options(&st, &params, &headers, Some(&p))?;
            wopts.opts.precondition =
                conditional::write_precondition(&headers, ds.store.dataset_id(), &target);
            wopts.opts.graphs = view.clone();
            let reviewed_source = branches::conditional_write(&ds, &mut wopts.opts);
            let dry = wopts
                .opts
                .dry_run
                .as_ref()
                .map(|d| {
                    dry_run::Request::for_write(
                        &st,
                        &headers,
                        &params,
                        d,
                        restricted,
                        Some(&p),
                        &ds,
                        &wopts.opts,
                    )
                })
                .transpose()?;
            let (wopts, timeout) = wopts.start();
            let dry = dry.map(|request| request.started(&wopts));
            // the admitted grant, read on the request's task before the blocking thread
            let grant = sparkles_runtime::server_memory::current_grant();
            let executor = st.write_executor(&ds, &wopts);
            let work = move || {
                let snap = ds.store.snapshot();
                let clear = match &target {
                    Target::Default => "CLEAR DEFAULT".to_string(),
                    Target::Named(iri) => {
                        let exists = snap
                            .lookup_iri(iri)
                            .is_some_and(|g| snap.count(Perm::Gspo, &[g.0]).unwrap_or(0) > 0);
                        if !exists {
                            return Err(err(
                                StatusCode::NOT_FOUND,
                                format!("no such graph: <{iri}>"),
                            ));
                        }
                        format!("CLEAR GRAPH <{iri}>")
                    }
                    Target::Dataset => "CLEAR ALL".to_string(),
                    Target::Union => unreachable!("refused above"),
                };
                let stats = match (
                    sparkles::sparql::update::update_as(
                        &ds.store,
                        &clear,
                        &QueryOptions {
                            timeout,
                            cancel: wopts.cancel.clone(),
                            graphs: wopts.graphs.clone(),
                            write: wopts,
                            grant,
                            ..Default::default()
                        },
                        sparkles::commit::CommitKind::GspDelete,
                    ),
                    dry,
                ) {
                    (Err(Error::DryRun(p)), Some(d)) => return Ok(d.respond(&ds, &p)),
                    (r, _) => r.map_err(|e| write_error(e, restricted))?,
                };
                let receipt = stats.commit.clone().expect("update receipts");
                Ok(
                    write_report(Op::Gsp, stats.deleted).attach(conditional_write_response(
                        &ds,
                        reviewed_source,
                        StatusCode::NO_CONTENT,
                        None,
                        &receipt,
                        wanted,
                        restricted,
                    )),
                )
            };
            executor
                .run(work)
                .await
                .map_err(|e| with_timeout(e, timeout))
        }
        _ => Err(err(StatusCode::METHOD_NOT_ALLOWED, "unsupported method")),
    }
}

/// A sizing request never opens a transaction or reads RDF. Never use its
/// untrusted size as the admission decision for an actual preview.
fn estimate(
    params: &Params,
    headers: &HeaderMap,
    body: &axum::body::Body,
    restricted: bool,
    store: &sparkles::store::Store,
    replace: bool,
    drop_all: bool,
) -> ApiResult<Option<Response>> {
    use axum::body::HttpBody;
    let flags = params.all("dryRun");
    if !flags.iter().any(|f| f == "estimate") {
        return Ok(None);
    }
    if flags.len() != 1 || headers.contains_key(dry_run::SPARKLES_DRY_RUN) {
        return Err(err(StatusCode::BAD_REQUEST, "send dryRun=estimate alone"));
    }
    if restricted {
        return Err(err(
            StatusCode::FORBIDDEN,
            "estimating a rebuild requires access to the whole dataset",
        ));
    }
    let bytes = body
        .size_hint()
        .exact()
        .or_else(|| {
            headers
                .get(header::CONTENT_LENGTH)?
                .to_str()
                .ok()?
                .parse()
                .ok()
        })
        .ok_or_else(|| {
            err(
                StatusCode::LENGTH_REQUIRED,
                "dryRun=estimate requires Content-Length",
            )
        })?;
    let current = store.snapshot().len();
    let incoming = bytes.div_ceil(80);
    let threshold = store.options().bulk_threshold;
    let bulk = incoming
        > if !replace && current == 0 {
            threshold.min(8192)
        } else {
            threshold
        };
    let rows = if bulk && !drop_all {
        current.saturating_add(incoming)
    } else {
        incoming
    };
    let disk = rows.saturating_mul(112);
    // Model one pass at a nominal 100 MiB/s. This is a sizing hint only.
    let millis = disk.saturating_mul(1000).div_ceil(100 << 20);
    Ok(Some(
        (
            [(dry_run::SPARKLES_DRY_RUN, "true")],
            Json(json!({
                "dryRun": "estimate", "estimatedQuads": incoming, "bulk": bulk,
                "estimatedBuildQuads": rows, "estimatedDiskBytes": disk, "estimatedMillis": millis,
            })),
        )
            .into_response(),
    ))
}

pub(super) async fn upload(
    State(st): St,
    Path(name): Path<String>,
    headers: HeaderMap,
    uri: Uri,
    request: axum::extract::Request,
) -> ApiResult {
    if st.read_only && !st.allow_dry_runs {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    history::reject_at(&params)?;
    let wanted = receipt_wanted(&params, &headers);
    let grants = request
        .extensions()
        .get::<Principal>()
        .and_then(|p| p.view(&name, sparkles_runtime::auth::Endpoint::Upload));
    if let Some(response) = estimate(
        &params,
        &headers,
        request.body(),
        grants.is_some(),
        &ds.store,
        false,
        false,
    )? {
        return Ok(response);
    }
    let (mut wopts, _cancel_on_drop) = body_write_options(
        &st,
        &params,
        &headers,
        request.extensions().get::<Principal>(),
    )?;
    // each quad must land in a graph the caller may write
    wopts.opts.graphs = grants;
    let restricted = wopts.opts.graphs.is_some();
    // `If-Match` names the head the upload expects, as on a Graph Store write: a
    // template that read the dataset (`lookup=true`) then commits only on that state
    wopts.opts.precondition =
        conditional::write_precondition(&headers, ds.store.dataset_id(), &Target::Dataset);
    let reviewed_source = branches::conditional_write(&ds, &mut wopts.opts);
    // a template's lookups read what the caller may read
    let lookup_grants = wopts.opts.graphs.clone();
    let dry = wopts
        .opts
        .dry_run
        .as_ref()
        .map(|d| {
            dry_run::Request::for_write(
                &st,
                &headers,
                &params,
                d,
                restricted,
                request.extensions().get::<Principal>(),
                &ds,
                &wopts.opts,
            )
        })
        .transpose()?;
    let ct = content_type(&headers);
    let tmp = tempfile::Builder::new()
        .prefix("sparkles-upload-")
        .tempdir()
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut files: Vec<std::path::PathBuf> = Vec::new();
    // A multipart document has a stable base independent of the temporary
    // spool. Keep it with its path even when table conversion changes files.
    let mut bases = std::collections::HashMap::new();
    let mut plain_format = None;
    let mut graph: Option<String> = params.get("graph").map(str::to_string);
    let mut budget = BodyBudget::new(&st.limits);
    // a CSVW mapping or CONSTRUCT template for the upload's CSV and TSV files
    let mut mappings = tabular::Mappings::default();
    if ct == "multipart/form-data" {
        use axum::extract::FromRequest;
        // the route's body limit (`--max-upload-mb`) applies to the whole stream too
        let mp_err = |e: axum::extract::multipart::MultipartError| err(e.status(), e.body_text());
        let mut mp = Multipart::from_request(request, &())
            .await
            .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
        let mut documents = std::collections::HashSet::new();
        while let Some(mut field) = mp.next_field().await.map_err(mp_err)? {
            match field.name() {
                Some("graph") => {
                    let mut g = Vec::new();
                    while let Some(chunk) = field.chunk().await.map_err(mp_err)? {
                        budget.read(chunk.len())?;
                        g.extend_from_slice(&chunk);
                        if g.len() > 64 << 10 {
                            return Err(err(StatusCode::BAD_REQUEST, "graph field too long"));
                        }
                    }
                    let g = String::from_utf8(g)
                        .map_err(|_| err(StatusCode::BAD_REQUEST, "graph field is not UTF-8"))?;
                    if !g.trim().is_empty() {
                        if graph.as_deref().is_some_and(|target| target != g.trim()) {
                            return Err(err(StatusCode::BAD_REQUEST, "conflicting upload graphs"));
                        }
                        graph = Some(g.trim().to_string());
                    }
                }
                Some("mapping") => {
                    mappings.mapping =
                        Some(tabular::read_part(&mut field, &mut budget, "mapping").await?);
                }
                Some("template") => {
                    mappings.template =
                        Some(tabular::read_part(&mut field, &mut budget, "template").await?);
                }
                _ => {
                    let fname = field.file_name().unwrap_or("upload.ttl").to_string();
                    let fname = std::path::Path::new(&fname)
                        .file_name()
                        .map(|f| f.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "upload.ttl".into());
                    // copied chunk by chunk: an upload is never held in memory whole
                    let path = tmp.path().join(format!("{}-{fname}", files.len()));
                    let base = match field.headers().get(header::CONTENT_LOCATION) {
                        Some(v) => v
                            .to_str()
                            .ok()
                            .and_then(|s| url::Url::parse(s).ok())
                            .ok_or_else(|| {
                                err(StatusCode::BAD_REQUEST, "invalid document Content-Location")
                            })?,
                        None => {
                            let mut base = url::Url::parse("file:///").expect("file URL");
                            base.path_segments_mut().expect("file URL").push(&fname);
                            base
                        }
                    };
                    // Resolving <> or <#name> discards the base fragment but keeps its query.
                    let document = &base[..url::Position::AfterQuery];
                    if !documents.insert(document.to_owned()) {
                        return Err(err(
                            StatusCode::BAD_REQUEST,
                            "duplicate multipart document base",
                        ));
                    }
                    bases.insert(path.clone(), (fname, base.to_string()));
                    let io =
                        |e: std::io::Error| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
                    let mut out =
                        std::io::BufWriter::new(std::fs::File::create(&path).map_err(io)?);
                    while let Some(chunk) = field.chunk().await.map_err(mp_err)? {
                        budget.read(chunk.len())?;
                        budget.disk_buffered(tmp.path(), chunk.len(), &mut out)?;
                        std::io::Write::write_all(&mut out, &chunk).map_err(io)?;
                    }
                    std::io::Write::flush(&mut out).map_err(io)?;
                    files.push(path);
                }
            }
        }
    } else {
        // plain body: format from content type
        let jena = jena_formats::JenaFormat::from_media_type(&ct);
        let table = sparkles::tabular::tabular_media_type(&ct);
        let ofn = ct == sparkles::io::OFN_MEDIA_TYPE;
        let format = match (jena, table) {
            (Some(_), _) | (_, Some(_)) => None,
            _ if ofn => None,
            (None, None) => Some(
                sparkles::io::format_for_media_type(
                    headers
                        .get(header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or(&ct),
                )
                .ok_or_else(|| {
                    err(
                        StatusCode::UNSUPPORTED_MEDIA_TYPE,
                        format!("unsupported content type '{ct}'"),
                    )
                })?,
            ),
        };
        plain_format = format;
        let body = spool_after(request.into_body(), 0, &mut budget).await?;
        let ext = match (jena, format) {
            _ if table == Some(sparkles::tabular::TabularKind::Csv) => "csv",
            _ if table == Some(sparkles::tabular::TabularKind::Tsv) => "tsv",
            _ if ofn => "ofn",
            (Some(j), _) => j.file_extension(),
            (None, Some(RdfFormat::NTriples)) => "nt",
            (None, Some(RdfFormat::NQuads)) => "nq",
            (None, Some(RdfFormat::TriG)) => "trig",
            (None, Some(RdfFormat::RdfXml)) => "rdf",
            (None, Some(RdfFormat::JsonLd { .. })) => "jsonld",
            _ => "ttl",
        };
        let path = tmp.path().join(format!("body.{ext}"));
        let io = |e: std::io::Error| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        match body {
            Spooled::File(f) => {
                f.persist(&path).map_err(|e| io(e.error))?;
            }
            Spooled::Memory(b, _credit) => std::fs::write(&path, b).map_err(io)?,
        }
        files.push(path);
    }
    if files.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "no files in upload"));
    }
    mappings.resolve(&params, &ds)?;
    let lookup_view = lookup_param(&params)?.then_some(lookup_grants.clone());
    let listed = load_task(&st, &ds, &headers, &mut wopts.opts);
    let (wopts, timeout) = wopts.start();
    let dry = dry.map(|request| request.started(&wopts));
    // the admitted grant, read on the request's task before the blocking thread
    let grant = sparkles_runtime::server_memory::current_grant();
    let executor = st.write_executor(&ds, &wopts);
    let work = move || {
        let g = match graph {
            Some(g) => Some(
                oxrdf::NamedNode::new(g)
                    .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?,
            ),
            None => None,
        };
        // files in Jena's RDF Thrift, RDF Protobuf, RDF/JSON or TriX are read by their
        // extension, as the W3C syntaxes are
        // CSV and TSV files, and the files a mapping reads, are converted
        let lookup = match lookup_view {
            Some(view) => Some(tabular_lookup(&st, &ds, view, &wopts, grant.as_ref())?),
            None => None,
        };
        let cx = tabular::Ctx {
            st: &st,
            wopts: &wopts,
            grant: grant.as_ref(),
            lookup,
            only_graph: g.clone(),
            dir: tmp.path(),
        };
        // Only the files a template wrote after a lookup may name stored blank nodes.
        // The labels of a file from the client stay scoped to that file.
        let given = cx.lookup.is_some().then(|| files.clone());
        let tables = tabular::convert(&mut files, &mappings, &params, &cx)?;
        let sources = files
            .iter()
            .map(|p| -> sparkles::Result<Source> {
                let (name, base) = match bases.remove(p) {
                    Some((name, base)) => (name, Some(base)),
                    // a table that was converted, or a plain body
                    None => (tabular::client_name(p), None),
                };
                let name = display_name(&name);
                // The only failure is an unknown format, whose error names the spooled path.
                let mut s = Source::from_path(p, g.clone()).map_err(|_| {
                    Error::invalid(format!("cannot determine RDF format of {name}"))
                })?;
                if given.as_ref().is_some_and(|given| !given.contains(p)) {
                    s.stored_nodes = Some(sparkles::tabular::template::lookup_id);
                }
                s.name = name;
                if base.is_some() {
                    s.base = base;
                }
                if let Some(format) = plain_format {
                    s.format = format.into();
                }
                // an upload aimed at one graph is a graph, as a Graph Store write is
                s.triples_only = g.is_some();
                s.max_decompressed = st.limits.max_decompressed_bytes;
                Ok(s)
            })
            .collect::<sparkles::Result<Vec<_>>>()?;
        let result =
            ds.store
                .load_counted_with(&sources, sparkles::commit::CommitKind::Upload, &wopts);
        end_load(listed, &result);
        let (input, receipt) = match (result, dry) {
            (Err(Error::DryRun(p)), Some(d)) => return Ok(d.respond(&ds, &p)),
            (r, _) => r.map_err(|e| write_error(e, restricted))?,
        };
        let count = if receipt.committed {
            receipt.commit.inserted
        } else {
            0
        };
        drop(tmp);
        let mut body = json!({ "inputCount": input, "count": count, "tripleCount": count, "quadCount": count });
        if !tables.is_empty() {
            body["tables"] = tables.into();
        }
        Ok(
            write_report(Op::Upload, count).attach(conditional_write_response(
                &ds,
                reviewed_source,
                StatusCode::OK,
                Some(body),
                &receipt,
                wanted,
                restricted,
            )),
        )
    };
    executor
        .run(work)
        .await
        .map_err(|e| with_timeout(e, timeout))
}

/// `lookup=true`: a template reads the dataset (spec F19 §7.2).
pub(crate) fn lookup_param(params: &Params) -> ApiResult<bool> {
    match params.get("lookup") {
        None | Some("false") => Ok(false),
        Some("true") => Ok(true),
        Some(v) => Err(err(
            StatusCode::BAD_REQUEST,
            format!("lookup {v:?}: use true or false"),
        )),
    }
}

/// A template lookup paired with the controlled [`sparkles::access::PreparedView`]
/// owner that retains any charged triple-mask memory reservation across conversion batches.
pub(crate) struct PreparedLookup {
    pub lookup: sparkles::tabular::template::Lookup,
    _prepared: Option<sparkles::access::PreparedView>,
}

/// The snapshot a template's lookups read: the head when the conversion starts, under
/// the caller's view when its grants cover some graphs only.
pub(crate) fn tabular_lookup(
    st: &AppState,
    ds: &Dataset,
    view: Option<Arc<sparkles::access::GraphAccess>>,
    wopts: &sparkles::guard::WriteOptions,
    grant: Option<&Arc<sparkles::sparql::pool::PoolGrant>>,
) -> ApiResult<PreparedLookup> {
    let snap = ds.store.snapshot();
    let commit = snap.commit;
    let (snapshot, graphs, prepared) = match view {
        Some(v) => {
            let mut control = match &wopts.cancel {
                Some(flag) => sparkles::task::Control::with_cancel(flag.clone()),
                None => sparkles::task::Control::none(),
            };
            control.deadline = wopts.deadline;
            let limit = st.limits.query_memory_bytes.unwrap_or(u64::MAX);
            let prep = match grant {
                Some(g) => sparkles::access::Preparation::with_grant(control, limit, g.clone())?,
                None => sparkles::access::Preparation::new(control, limit)?,
            };
            let prepared = v.masked_controlled_read_only(&snap, &prep)?;
            // When reads cover every graph, the masked snapshot alone enforces triple
            // protections. When both triple masks and graph grants apply, keep the
            // unmasked snapshot alongside the bound access so per-batch query execution
            // validates the binding against the same base and masks under its controls.
            if prepared.reads_all() {
                (prepared.snapshot_arc(), None, Some(prepared))
            } else if prepared.has_mask() {
                (snap, Some(prepared.access_arc()), Some(prepared))
            } else {
                (
                    prepared.snapshot_arc(),
                    Some(prepared.access_arc()),
                    Some(prepared),
                )
            }
        }
        None => (snap, None, None),
    };
    Ok(PreparedLookup {
        lookup: sparkles::tabular::template::Lookup {
            snapshot,
            prefixes: ds.store.prefixes().into_iter().collect(),
            commit,
            graphs,
        },
        _prepared: prepared,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparkles::access::{Caller, GraphAccess, Graphs, Limits, Protection, Rule, TripleRules};
    use sparkles::sparql::pool::QueryPool;
    use sparkles::store::StoreOptions;

    #[test]
    fn tabular_lookup_retains_mask_memory_reservation_until_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let st = AppState::new(
            dir.path(),
            StoreOptions::default(),
            std::time::Duration::from_secs(30),
        )
        .unwrap();
        let ds = st
            .attach("ds", sparkles_runtime::state::DbType::Mem, None)
            .unwrap();
        let mut nt = String::new();
        for i in 0..256 {
            nt.push_str(&format!("<urn:s:{i}> <urn:secret> \"v{i}\" .\n"));
        }
        ds.store
            .load(&[sparkles::io::Source::from_bytes(
                nt.into_bytes(),
                sparkles::io::RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let triple_rules = TripleRules {
            rules: vec![Rule {
                protection: Arc::new(Protection {
                    name: "secret".into(),
                    predicates: Some(vec!["urn:secret".into()]),
                    classes: None,
                    subclasses: false,
                    graphs: None,
                    pattern: None,
                    prefixes: Default::default(),
                    hide_inferences: false,
                }),
                read: Graphs::none(),
                write: Graphs::none(),
            }],
            caller: Caller::default(),
            limits: Limits::default(),
        };
        let access = GraphAccess::with_triples(Graphs::All, Graphs::All, triple_rules);
        let pool = QueryPool::new(16 << 20);
        let grant = Arc::new(pool.empty_grant());
        assert_eq!(grant.used(), 0);
        let prepared = match tabular_lookup(
            &st,
            &ds,
            Some(Arc::new(access)),
            &sparkles::guard::WriteOptions::default(),
            Some(&grant),
        ) {
            Ok(p) => p,
            Err(_) => panic!("tabular_lookup should succeed"),
        };
        assert!(
            prepared._prepared.as_ref().is_some_and(|p| p.has_mask()),
            "expected masked prepared view"
        );
        assert!(
            grant.used() > 0,
            "mask reservation must remain charged while PreparedLookup is alive"
        );
        drop(prepared);
        assert_eq!(
            grant.used(),
            0,
            "mask reservation must release when PreparedLookup drops"
        );
        drop(grant);
        assert_eq!(pool.granted(), 0);
    }

    #[test]
    fn gsp_intersects_deadlines_and_rejects_overflow() {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let first = start + Duration::from_secs(1);
        let mut opts = sparkles::sparql::QueryOptions {
            timeout: Some(Duration::from_secs(1)),
            deadline: Some(start + Duration::from_secs(30)),
            ..Default::default()
        };
        anchor_deadline(&mut opts, start).unwrap();
        assert_eq!(opts.deadline, Some(first));
        anchor_deadline(&mut opts, first).unwrap();
        assert_eq!(opts.deadline, Some(first));
        opts.timeout = Some(Duration::MAX);
        assert!(anchor_deadline(&mut opts, start).is_err());
    }

    fn gsp_fixture() -> (tempfile::TempDir, Arc<AppState>, Arc<Dataset>) {
        let dir = tempfile::tempdir().unwrap();
        let st = Arc::new(
            AppState::new(
                dir.path(),
                StoreOptions::default(),
                std::time::Duration::from_secs(30),
            )
            .unwrap(),
        );
        let ds = st
            .attach("ds", sparkles_runtime::state::DbType::Mem, None)
            .unwrap();
        (dir, st, ds)
    }

    #[tokio::test]
    async fn gsp_preparation_consumes_the_serialization_timeout() {
        use std::time::{Duration, Instant};
        let (_dir, st, ds) = gsp_fixture();
        let snap = ds.store.snapshot();
        let mut opts = sparkles::sparql::QueryOptions {
            timeout: Some(Duration::from_millis(40)),
            deadline: Some(Instant::now() + Duration::from_secs(30)),
            ..Default::default()
        };
        // Model a second spent preparing the snapshot without depending on a timer.
        anchor_deadline(&mut opts, Instant::now() - Duration::from_secs(1)).unwrap();
        let receipt = read_receipt::of_export(&ds, &snap, None, false, &opts, None, None);
        assert_eq!(receipt.caps.time_ms, Some(40));
        for fmt in [RdfFormat::NQuads, RdfFormat::RdfXml] {
            let (cancel, guard) = cancel_on_drop();
            opts.cancel = Some(cancel);
            let result = graph_body(
                st.clone(),
                ds.clone(),
                snap.clone(),
                Export::Dataset,
                OutFormat::Rdf(fmt),
                None,
                None,
                opts.clone(),
                guard,
            )
            .await;
            let Err(err) = result else {
                panic!("expected timeout for {fmt:?}")
            };
            assert_eq!(err.into_response().status(), StatusCode::REQUEST_TIMEOUT);
        }
    }

    fn load_stream_fixture(ds: &Dataset) {
        let value = "x".repeat(4096);
        let nt: String = (0..1024)
            .map(|i| format!("<urn:s{i}> <urn:p> \"{value}\" .\n"))
            .collect();
        ds.store
            .load(&[sparkles::io::Source::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
    }

    #[tokio::test]
    async fn gsp_unread_stream_obeys_request_deadline_and_cancellation() {
        use sparkles::sparql::progress::Outcome;
        use std::sync::atomic::Ordering;
        use std::time::Duration;
        let (_dir, st, ds) = gsp_fixture();
        load_stream_fixture(&ds);
        // Four MiB cannot fit in the initial buffer and the bounded channel.
        let bound = Duration::from_secs(3);
        assert!(stream_timeouts(&st).idle > bound);
        for cancel_early in [false, true] {
            let (cancel, guard) = cancel_on_drop();
            let opts = sparkles::sparql::QueryOptions {
                cancel: Some(cancel.clone()),
                timeout: Some(if cancel_early {
                    Duration::from_secs(30)
                } else {
                    Duration::from_millis(500)
                }),
                ..Default::default()
            };
            let (body, whole, abort) = graph_body(
                st.clone(),
                ds.clone(),
                ds.store.snapshot(),
                Export::Dataset,
                OutFormat::Rdf(RdfFormat::NQuads),
                None,
                None,
                opts,
                guard,
            )
            .await
            .unwrap_or_else(|e| panic!("GSP failed with {}", e.0));
            assert!(whole.is_none());
            let (send, recv) = tokio::sync::oneshot::channel();
            abort.unwrap().bind_registration(move |cause| {
                let _ = send.send(cause);
            });
            if cancel_early {
                cancel.store(true, Ordering::Release);
            }
            let outcome = tokio::time::timeout(bound, recv)
                .await
                .expect("unread GSP response stalled")
                .unwrap();
            assert_eq!(
                outcome,
                if cancel_early {
                    Outcome::Cancelled
                } else {
                    Outcome::Timeout
                }
            );
            assert!(cancel.load(Ordering::Acquire));
            drop(body);
        }
    }

    #[tokio::test]
    async fn gsp_stream_holds_cancellation_until_the_reader_disconnects() {
        use std::sync::atomic::Ordering;
        let (_dir, st, ds) = gsp_fixture();
        load_stream_fixture(&ds);
        let (cancel, guard) = cancel_on_drop();
        let opts = sparkles::sparql::QueryOptions {
            cancel: Some(cancel.clone()),
            ..Default::default()
        };
        let (body, whole, _) = graph_body(
            st,
            ds.clone(),
            ds.store.snapshot(),
            Export::Dataset,
            OutFormat::Rdf(RdfFormat::NQuads),
            None,
            None,
            opts,
            guard,
        )
        .await
        .unwrap_or_else(|e| panic!("GSP failed with {}", e.0));
        assert!(whole.is_none());
        assert!(!cancel.load(Ordering::Acquire));
        drop(body);
        assert!(cancel.load(Ordering::Acquire));
    }
}

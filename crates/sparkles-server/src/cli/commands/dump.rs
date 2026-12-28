//! `sparkles dump`: write a database, or a dataset on a server, in any RDF syntax that
//! Sparkles writes, streaming from one snapshot.
//!
//! N-Quads of the whole dataset take the store's own dump path. Every other output goes
//! through the serializer of `sparkles convert` ([`Output`]), which declares the
//! dataset's prefixes in Turtle, TriG and RDF/XML, and writes named graphs into the
//! default graph with `--merge`.

use super::backup::CompressArgs;
use crate::cli::progress::{Bar, QuietArg};
use crate::resources::export::{self, DatasetCut, LocalArgs, Versions};
use crate::tools::convert::{Output, Syntax, jsonld_syntax};
use crate::tools::jsonld::{JsonLd, JsonLdArgs};
use anyhow::{Context, Result, bail};
use oxrdfio::RdfFormat;
use sparkles::codec::{Codec, FinishWrite};
use sparkles::id::Id;
use sparkles::store::StoreOptions;
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(clap::Args)]
pub struct DumpArgs {
    /// Database directory
    #[arg(long, required_unless_present = "server")]
    loc: Option<PathBuf>,
    /// A past state: N, commit:N, time:<RFC 3339>, snapshot:NAME
    #[arg(long)]
    at: Option<String>,
    /// Write to this file instead of stdout (its extension picks the syntax and the
    /// compression), through a temporary file that replaces it when the dump completes
    #[arg(long)]
    out: Option<PathBuf>,
    /// Output syntax: nq, trig, nt, ttl, jsonld, rdfxml, trix, rt (RDF Thrift), rpb (RDF
    /// Protobuf), rj (RDF/JSON), or a media type (default: from --out's extension, else
    /// N-Quads). A triple syntax requires --graph or --merge.
    #[arg(long, value_name = "LANG")]
    format: Option<String>,
    /// Write only this graph (repeatable): an IRI, or `default` for the default graph
    #[arg(long, value_name = "IRI")]
    graph: Vec<String>,
    /// Maximum output bytes after compression. Exceeding this aborts publication.
    #[arg(long)]
    max_bytes: Option<u64>,
    /// Write the quads of named graphs into the default graph
    #[arg(long)]
    merge: bool,
    #[command(flatten)]
    jsonld: JsonLdArgs,
    #[command(flatten)]
    compress: CompressArgs,
    /// A server to export from instead of a local database (with --dataset)
    #[arg(long, env = "SPARKLES_SERVER")]
    server: Option<String>,
    /// The dataset on --server
    #[arg(long, requires = "server")]
    dataset: Option<String>,
    /// Allow plain http to a --server other than localhost
    #[arg(long)]
    insecure_http: bool,
    #[command(flatten)]
    license: LocalArgs,
    #[command(flatten)]
    quiet: QuietArg,
}

/// A graph that `--graph` names.
#[derive(Clone, Debug, PartialEq)]
enum GraphSel {
    Default,
    Named(String),
}

fn graph_sel(s: &str) -> Result<GraphSel> {
    Ok(match s {
        "default" | sparkles::sparql::ctx::DEFAULT_GRAPH_IRI => GraphSel::Default,
        iri => {
            oxiri::Iri::parse(iri).map_err(|e| anyhow::anyhow!("--graph {iri}: {e}"))?;
            GraphSel::Named(iri.to_string())
        }
    })
}

/// What a dump writes.
struct Plan {
    wake: Arc<tokio::sync::Notify>,
    syntax: Syntax,
    /// The JSON-LD form of the output.
    jsonld: Option<JsonLd>,
    graphs: Vec<GraphSel>,
    merge: bool,
    cancelled: Arc<AtomicBool>,
    bar: Bar,
}

impl Plan {
    fn new(a: &DumpArgs) -> Result<Plan> {
        let cancelled: Arc<AtomicBool> = Arc::default();
        let jsonld = a.jsonld.plan()?.map(|mut plan| {
            plan.options = plan.options.with_cancel_flag(cancelled.clone());
            plan
        });
        let syntax = match (&a.format, &a.out) {
            (f, p) if jsonld.is_some() => jsonld_syntax(f.as_deref(), p.as_deref())?,
            (Some(f), _) => {
                Syntax::named(f).with_context(|| format!("unknown output syntax '{f}'"))?
            }
            (None, Some(p)) => Syntax::of_path(p).unwrap_or(Syntax::Rdf(RdfFormat::NQuads)),
            (None, None) => Syntax::Rdf(RdfFormat::NQuads),
        };
        let mut graphs: Vec<GraphSel> = Vec::new();
        for g in &a.graph {
            let g = graph_sel(g)?;
            if !graphs.contains(&g) {
                graphs.push(g);
            }
        }
        if !syntax.quads() && !a.merge && graphs.len() != 1 {
            bail!("a triple syntax requires --graph default, one --graph IRI, or --merge");
        }
        // the graphs named for a triple syntax are written as one graph
        let merge = a.merge || (!syntax.quads() && !graphs.is_empty());
        Ok(Plan {
            wake: Arc::default(),
            syntax,
            jsonld,
            graphs,
            merge,
            cancelled,
            // A dump to the terminal shows its own progress, and Ctrl-C has a handler here.
            bar: Bar::beside_handler(
                a.quiet.quiet || (a.out.is_none() && std::io::stdout().is_terminal()),
            ),
        })
    }

    /// The whole dataset as N-Quads, which the store writes itself.
    fn plain_nquads(&self) -> bool {
        self.syntax == Syntax::Rdf(RdfFormat::NQuads) && self.graphs.is_empty() && !self.merge
    }

    /// Progress and Ctrl-C cancellation control for local dump operations.
    fn control(&self) -> sparkles::task::Control {
        let mut ctl = self.bar.control();
        ctl.cancel = sparkles::task::Cancel::from_flag(self.cancelled.clone());
        ctl
    }
}

pub fn run(mut a: DumpArgs, opts: StoreOptions) -> Result<()> {
    a.out = a.out.filter(|p| p.as_os_str() != "-");
    if a.loc.is_none() {
        a.dataset = Some(crate::cli::common::remote_dataset(
            "dump",
            a.server.as_deref(),
            a.dataset.as_deref(),
        )?);
    }
    let plan = Plan::new(&a)?;
    let codec = a.compress.codec(
        a.out
            .as_deref()
            .and_then(Codec::from_extension)
            .unwrap_or_default(),
    )?;
    if a.out.is_none()
        && std::io::stdout().is_terminal()
        && (codec != Codec::None
            || matches!(
                plan.syntax,
                Syntax::Jena(
                    sparkles::jena_formats::JenaFormat::Thrift
                        | sparkles::jena_formats::JenaFormat::Protobuf
                )
            ))
    {
        bail!("binary output requires --out or redirected stdout");
    }
    if let Some(path) = &a.out
        && let Ok(metadata) = path.metadata()
        && !metadata.is_file()
    {
        bail!("{} is not a regular output file", path.display());
    }
    let signals = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let cancelled = plan.cancelled.clone();
    let wake = plan.wake.clone();
    signals.spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            cancelled.store(true, Ordering::Relaxed);
            wake.notify_one();
        }
    });
    let local = a
        .loc
        .as_deref()
        .map(|loc| open_local(loc, &a, &plan, opts))
        .transpose()?;
    // written through a temporary file that replaces the output when the dump is done
    let staged = match &a.out {
        Some(p) => Some(crate::tools::out_file::OutFile::create(
            p,
            a.loc.as_deref().into_iter().chain(a.jsonld.files()),
        )?),
        None => None,
    };
    // Borrow the stage's only handle so commit can check the actual writer's close.
    let sink: Box<dyn std::io::Write + '_> = match &staged {
        Some(o) => Box::new(o.writer()),
        None => Box::new(std::io::stdout().lock()),
    };
    let bytes = std::rc::Rc::new(std::cell::Cell::new(0));
    let failed = std::rc::Rc::new(std::cell::Cell::new(false));
    let attempted = std::rc::Rc::new(std::cell::Cell::new(false));
    let closed = std::rc::Rc::new(std::cell::Cell::new(false));
    let sink = Destination {
        closed: closed.clone(),
        attempted: attempted.clone(),
        failed: failed.clone(),
        inner: sink,
        bytes: bytes.clone(),
        limit: a.max_bytes,
        cancelled: plan.cancelled.clone(),
    };
    let w = codec.writer(
        std::io::BufWriter::with_capacity(1 << 20, sink),
        a.compress.level(),
        a.compress.threads(),
    )?;
    let result = match local {
        Some((store, snap)) => write_local(&store, &snap, &plan, w),
        None => remote(&a, &plan, w, &signals),
    }
    .and_then(|()| {
        check_cancelled(&plan.cancelled)?;
        // Some encoders can only report errors while finishing through
        // their underlying writer. Never publish after such an error.
        if failed.get() {
            bail!("failed to finish export");
        }
        Ok(())
    });
    // A downstream reader may stop early. Network and file errors still fail.
    if staged.is_none() && closed.get() {
        return Ok(());
    }
    if staged.is_none() && attempted.get() {
        result.with_context(|| {
            format!(
                "possible partial output on stdout ({} bytes confirmed)",
                bytes.get()
            )
        })?;
    } else {
        result?;
    }
    if let Some(o) = staged {
        o.commit_checked(|| check_cancelled(&plan.cancelled))?;
    }
    plan.bar.finish();
    Ok(())
}

fn check_cancelled(cancelled: &AtomicBool) -> std::io::Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        // Interrupted is retryable by write_all.
        return Err(std::io::Error::other("export cancelled"));
    }
    Ok(())
}

struct Destination<W> {
    inner: W,
    attempted: std::rc::Rc<std::cell::Cell<bool>>,
    failed: std::rc::Rc<std::cell::Cell<bool>>,
    closed: std::rc::Rc<std::cell::Cell<bool>>,
    bytes: std::rc::Rc<std::cell::Cell<u64>>,
    limit: Option<u64>,
    cancelled: Arc<AtomicBool>,
}

impl<W: Write> Write for Destination<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        check_cancelled(&self.cancelled)?;
        if self
            .limit
            .is_some_and(|limit| self.bytes.get().saturating_add(buf.len() as u64) > limit)
        {
            self.failed.set(true);
            return Err(std::io::Error::other("export exceeds --max-bytes"));
        }
        // A stream may have emitted bytes even if its first call fails.
        if !buf.is_empty() {
            self.attempted.set(true);
        }
        let n = self.inner.write(buf).inspect_err(|e| {
            self.failed.set(true);
            if e.kind() == std::io::ErrorKind::BrokenPipe {
                self.closed.set(true);
            }
        })?;
        if n == 0 && !buf.is_empty() {
            self.failed.set(true);
        }
        self.bytes.set(self.bytes.get() + n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        check_cancelled(&self.cancelled)?;
        self.inner.flush().inspect_err(|e| {
            self.failed.set(true);
            if e.kind() == std::io::ErrorKind::BrokenPipe {
                self.closed.set(true);
            }
        })
    }
}

// RDF/JSON groups triples by subject and predicate before it writes.
// Bound the input retained by that writer independently of compression.
struct GraphWriter<'a> {
    plan: &'a Plan,
    inner: Output<'a>,
    remaining: u64,
}

impl<'a> GraphWriter<'a> {
    fn new(plan: &'a Plan, w: Box<dyn FinishWrite + 'a>) -> Self {
        Self {
            plan,
            inner: Output::new(plan.syntax, w, plan.merge, plan.jsonld.as_ref()),
            remaining: 64 << 20,
        }
    }

    fn write(&mut self, quad: oxrdf::Quad) -> Result<()> {
        check_cancelled(&self.plan.cancelled)?;
        if self.plan.syntax == Syntax::Jena(sparkles::jena_formats::JenaFormat::RdfJson) {
            self.remaining = self
                .remaining
                .checked_sub(sparkles::jena_formats::nquads_len(&quad))
                .context("RDF/JSON input exceeds 64 MiB, use a streaming syntax")?;
        }
        self.inner.write(quad)
    }
}

fn open_local(
    loc: &std::path::Path,
    a: &DumpArgs,
    plan: &Plan,
    opts: StoreOptions,
) -> Result<(super::branch::Db, std::sync::Arc<sparkles::store::Snapshot>)> {
    let store = super::branch::open_db(loc, opts)?;
    let at =
        a.at.as_deref()
            .map(str::parse::<sparkles::history::At>)
            .transpose()?;
    let snap = match &at {
        Some(at) => {
            let (snap, r) = store.snapshot_at(at, &Default::default())?;
            eprintln!("at commit {} ({})", r.commit.seq, r.commit.timestamp());
            snap
        }
        None => store.snapshot(),
    };
    let (resources, name) = a.license.catalog(loc)?;
    let catalog = export::read(&resources);
    let cut = DatasetCut {
        name: &name,
        main: store.main_store(),
        selected: &store,
        commit: snap.commit,
        versions: if at.is_some() {
            Versions::Historical
        } else {
            Versions::Current
        },
    };
    let selected_ids: Vec<Id> = plan
        .graphs
        .iter()
        .filter_map(|graph| match graph {
            GraphSel::Default => Some(Id::DEFAULT_GRAPH),
            GraphSel::Named(iri) => snap.lookup_iri(iri),
        })
        .collect();
    let selected = if !plan.graphs.is_empty() {
        export::GraphSelection::Only(&selected_ids)
    } else if plan.syntax.quads() || plan.merge {
        export::GraphSelection::All
    } else {
        export::GraphSelection::Only(&[Id::DEFAULT_GRAPH])
    };
    let target_graphs = export::selection_graph_count(&snap, None, selected)?;
    let mut includes = export::snapshot_coverage(&snap, None, selected);
    a.license.check(cut.blocked_with(
        &resources,
        catalog.as_deref(),
        &mut includes,
        target_graphs,
        export::CheckControl::default(),
    )?)?;
    drop(includes);
    Ok((store, snap))
}

/// Counts the quads that a dump through a serializer has read.
struct QuadMeter<'a> {
    bar: &'a Bar,
    done: u64,
    total: u64,
}

impl<'a> QuadMeter<'a> {
    /// The quads between two reports.
    const EVERY: u64 = 1 << 14;

    /// The meter of the quads of `graphs`, or of every graph when there are none.
    fn new(bar: &'a Bar, snap: &sparkles::store::Snapshot, graphs: &[GraphSel]) -> Result<Self> {
        let mut total = 0;
        if bar.draws() {
            if graphs.is_empty() {
                total = snap.len();
            }
            for graph in graphs {
                let id = match graph {
                    GraphSel::Default => Some(Id::DEFAULT_GRAPH),
                    GraphSel::Named(iri) => snap.lookup_iri(iri),
                };
                if let Some(id) = id {
                    total += snap.count(sparkles::index::Perm::Gspo, &[id.0])?;
                }
            }
        }
        let meter = QuadMeter {
            bar,
            done: 0,
            total,
        };
        meter.report();
        Ok(meter)
    }

    fn count(&mut self) {
        self.done += 1;
        if self.done.is_multiple_of(Self::EVERY) {
            self.report();
        }
    }

    fn report(&self) {
        if self.bar.draws() {
            self.bar.report(
                self.done as f32 / self.total.max(1) as f32,
                &sparkles::task::counted("writing quads", self.done, self.total, "quads"),
            );
        }
    }
}

fn write_local(
    store: &sparkles::store::Store,
    snap: &sparkles::store::Snapshot,
    plan: &Plan,
    mut w: Box<dyn FinishWrite + '_>,
) -> Result<()> {
    // a dump reads every block once: keep the blocks queries use cached
    let snap = snap.without_cache_fill();
    let ctl = plan.control();
    if plan.plain_nquads() {
        sparkles::store::dump_snapshot_with(&snap, &mut w, &ctl)?;
        w.finish()?;
        return Ok(());
    }
    // Direct-from-Format-6 fast path for N-Quads, N-Triples, Turtle, TriG, RDF-Thrift,
    // and RDF-Protobuf (when no JSON-LD framing/compaction plan is active).
    if plan.jsonld.is_none() {
        let prefixes: Vec<(String, String)>;
        let fast_fmt = match plan.syntax {
            Syntax::Rdf(RdfFormat::NQuads) => Some(if plan.merge {
                sparkles::dump::DumpFormat::NTriples
            } else {
                sparkles::dump::DumpFormat::NQuads
            }),
            Syntax::Rdf(RdfFormat::NTriples) => Some(sparkles::dump::DumpFormat::NTriples),
            Syntax::Rdf(RdfFormat::Turtle) => {
                prefixes = store.prefixes().into_iter().collect();
                Some(sparkles::dump::DumpFormat::Turtle {
                    prefixes: &prefixes,
                })
            }
            Syntax::Rdf(RdfFormat::TriG) => {
                prefixes = store.prefixes().into_iter().collect();
                Some(if plan.merge {
                    sparkles::dump::DumpFormat::Turtle {
                        prefixes: &prefixes,
                    }
                } else {
                    sparkles::dump::DumpFormat::TriG {
                        prefixes: &prefixes,
                    }
                })
            }
            Syntax::Jena(sparkles::jena_formats::JenaFormat::Thrift) => {
                Some(sparkles::dump::DumpFormat::Thrift { quads: !plan.merge })
            }
            Syntax::Jena(sparkles::jena_formats::JenaFormat::Protobuf) => {
                Some(sparkles::dump::DumpFormat::Protobuf { quads: !plan.merge })
            }
            _ => None,
        };
        if let Some(dfmt) = fast_fmt {
            if plan.graphs.is_empty() {
                sparkles::dump::dump_snapshot_format(
                    &snap,
                    &mut w,
                    sparkles::dump::DumpOptions::new(dfmt),
                    &ctl,
                )?;
            } else {
                let mut gids = Vec::with_capacity(plan.graphs.len());
                for g in &plan.graphs {
                    let id = match g {
                        GraphSel::Default => Some(Id::DEFAULT_GRAPH),
                        GraphSel::Named(iri) => snap.lookup_iri(iri),
                    };
                    match id {
                        Some(id) => gids.push(id),
                        None => {
                            if let GraphSel::Named(iri) = g {
                                eprintln!("warning: no graph <{iri}>");
                            }
                        }
                    }
                }
                sparkles::dump::dump_snapshot_graphs(&snap, &gids, &mut w, dfmt, true, &ctl)?;
            }
            w.finish()?;
            return Ok(());
        }
    }
    let mut out = GraphWriter::new(plan, w);
    out.inner.start(store.prefixes());
    let mut failed: Option<anyhow::Error> = None;
    let mut meter = QuadMeter::new(&plan.bar, &snap, &plan.graphs)?;
    let mut write = |k: &[Id; 4]| -> sparkles::Result<()> {
        meter.count();
        if let Some(q) = snap.quad_to_terms(k)
            && let Err(e) = out.write(q)
        {
            failed = Some(e);
            return Err(sparkles::Error::invalid("the output failed"));
        }
        Ok(())
    };
    let r = if plan.graphs.is_empty() {
        snap.for_each_quad(&mut write)
    } else {
        let mut r = Ok(());
        for g in &plan.graphs {
            let id = match g {
                GraphSel::Default => Some(Id::DEFAULT_GRAPH),
                GraphSel::Named(iri) => snap.lookup_iri(iri),
            };
            let Some(id) = id else {
                if let GraphSel::Named(iri) = g {
                    eprintln!("warning: no graph <{iri}>");
                }
                continue;
            };
            r = snap.for_each_quad_in(&[id.0], &mut write);
            if r.is_err() {
                break;
            }
        }
        r
    };
    if let Some(e) = failed {
        return Err(e);
    }
    r?;
    out.inner.finish()
}

#[cfg(feature = "auth")]
mod download;

#[cfg(feature = "auth")]
fn remote(
    a: &DumpArgs,
    plan: &Plan,
    mut w: Box<dyn FinishWrite + '_>,
    rt: &tokio::runtime::Runtime,
) -> Result<()> {
    use crate::remote::Remote;
    let Some(ds) = a.dataset.as_deref() else {
        bail!("--dataset NAME is required with --server");
    };
    if a.license.local_only() {
        bail!("--license-catalog and --license-dataset require --loc");
    }
    let r = Remote::open(a.server.as_deref(), a.insecure_http)?;
    let transfer = download::Transfer::new(rt, plan, &r)?;
    let encoded = crate::cli::common::percent_encode(ds);
    let path = format!("/api/v1/datasets/{encoded}/data");
    let request = |method, query: &[(&str, String)], media: &str| {
        let mut request = transfer
            .request(method, &with_query(&path, query))
            .header("accept", media);
        if a.license.license_policy == crate::resources::license::Policy::Enforce {
            request = request.header(export::POLICY_HEADER, "enforce");
        }
        transfer.send(request)
    };
    let get = |query: &[(&str, String)], media: &str| {
        request(reqwest::Method::GET, query, media)?.checked()
    };
    let warned = |response: &download::Download<'_>| {
        response
            .headers()
            .get(export::WARNING_HEADER)
            .is_some_and(|v| v == export::WARNING_CODE)
    };
    let mut query: Vec<(&str, String)> = Vec::new();
    if let Some(at) = &a.at {
        query.push(("at", at.clone()));
    }
    // The export endpoint writes the whole dataset in a quad syntax, and one graph (the
    // default graph without --graph) in a triple syntax. Other combinations need
    // local conversion.
    let direct = if plan.jsonld.is_some() {
        false
    } else if plan.syntax.quads() {
        plan.graphs.is_empty() && !plan.merge
    } else {
        match plan.graphs.as_slice() {
            [] if !plan.merge => {
                query.push(("default", String::new()));
                true
            }
            [GraphSel::Default] => {
                query.push(("default", String::new()));
                true
            }
            [GraphSel::Named(iri)] => {
                query.push(("graph", iri.clone()));
                true
            }
            _ => false,
        }
    };
    let media = plan.syntax.media_type();
    // N3 has no media type the server offers
    let media = media.split(';').next().unwrap_or(media).trim();
    if direct && media != "text/plain" {
        let mut resp = get(&query, media)?.part(0, 1);
        a.license.check(warned(&resp))?;
        let got = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if got != media.to_ascii_lowercase() {
            bail!("the server answered {got} instead of {media}");
        }
        std::io::copy(&mut resp, &mut w).context("writing the output")?;
        w.finish()?;
        return Ok(());
    }
    let prefixes = transfer
        .send(transfer.request(
            reqwest::Method::GET,
            &format!("/api/v1/datasets/{encoded}/prefixes"),
        ))?
        .checked()?
        .json()?;
    let prefixes: Vec<(String, String)> = prefixes["prefixes"]
        .as_object()
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default();
    let mut out = GraphWriter::new(plan, w);
    let selected = if plan.graphs.is_empty() && !plan.syntax.quads() && !plan.merge {
        &[GraphSel::Default][..]
    } else {
        &plan.graphs
    };
    if !selected.is_empty() {
        // Request each selected graph from the same commit. Preflight every graph
        // before writing anything, including when stdout is the destination.
        let mut graphs = Vec::new();
        let mut blocked = false;
        let mut pinned = None;
        for graph in selected {
            let mut target = query.clone();
            target.retain(|(key, _)| !matches!(*key, "default" | "graph"));
            let name = match graph {
                GraphSel::Default => {
                    target.push(("default", String::new()));
                    oxrdf::GraphName::DefaultGraph
                }
                GraphSel::Named(iri) => {
                    target.push(("graph", iri.clone()));
                    oxrdf::GraphName::NamedNode(oxrdf::NamedNode::new(iri)?)
                }
            };
            let response = request(reqwest::Method::HEAD, &target, "application/n-triples")?;
            // A missing revision also returns 404. Never publish an empty
            // selection if the requested or pinned revision could not be read.
            if response.status() == reqwest::StatusCode::NOT_FOUND
                && !target.iter().any(|(key, _)| *key == "at")
            {
                continue;
            }
            if response.status() == reqwest::StatusCode::FORBIDDEN {
                // HEAD carries no error body. Obtain the server's refusal without
                // copying any RDF to the destination.
                get(&target, "application/n-triples")?;
                bail!("the server refused to read the selected graph");
            }
            let response = response.checked()?;
            blocked |= warned(&response);
            let commit = response
                .headers()
                .get("sparkles-commit")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok())
                .context("the server did not name the graph's commit")?;
            if let Some(pinned) = pinned {
                anyhow::ensure!(commit == pinned, "the server changed the graph's commit");
            } else {
                pinned = Some(commit);
                query.retain(|(key, _)| *key != "at");
                query.push(("at", format!("commit:{commit}")));
            }
            target.retain(|(key, _)| *key != "at");
            target.push(("at", format!("commit:{commit}")));
            graphs.push((target, name));
        }
        a.license.check(blocked)?;
        out.inner.start(prefixes);
        let mut logged = blocked;
        let total = graphs.len();
        for (i, (target, graph)) in graphs.into_iter().enumerate() {
            let response = get(&target, "application/n-triples")?.part(i, total);
            if warned(&response) && !logged {
                a.license.check(true)?;
                logged = true;
            }
            let reader = std::io::BufReader::with_capacity(1 << 16, response);
            for quad in oxrdfio::RdfParser::from_format(RdfFormat::NTriples).for_reader(reader) {
                let mut quad = quad.context("reading the server's N-Triples")?;
                quad.graph_name = graph.clone();
                out.write(quad)?;
            }
        }
        return out.inner.finish();
    }
    let resp = get(&query, "application/n-quads")?.part(0, 1);
    a.license.check(warned(&resp))?;
    out.inner.start(prefixes);
    let reader = std::io::BufReader::with_capacity(1 << 16, resp);
    for q in oxrdfio::RdfParser::from_format(RdfFormat::NQuads).for_reader(reader) {
        out.write(q.context("reading the server's N-Quads")?)?;
    }
    out.inner.finish()
}

/// `path?k=v&…`, the values percent-encoded (an empty value: the key alone).
#[cfg(feature = "auth")]
fn with_query(path: &str, query: &[(&str, String)]) -> String {
    let mut out = path.to_string();
    for (i, (k, v)) in query.iter().enumerate() {
        out.push(if i == 0 { '?' } else { '&' });
        out.push_str(k);
        if !v.is_empty() {
            out.push('=');
            out.extend(percent_encoding::utf8_percent_encode(
                v,
                percent_encoding::NON_ALPHANUMERIC,
            ));
        }
    }
    out
}

#[cfg(not(feature = "auth"))]
fn remote(
    _: &DumpArgs,
    _: &Plan,
    _: Box<dyn FinishWrite + '_>,
    _: &tokio::runtime::Runtime,
) -> Result<()> {
    crate::cli::common::remote_unavailable()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::jena_formats::JenaFormat;
    use clap::Parser;

    #[derive(clap::Parser)]
    struct Cli {
        #[command(flatten)]
        dump: DumpArgs,
    }

    fn args(a: &[&str]) -> DumpArgs {
        Cli::try_parse_from(std::iter::once("dump").chain(a.iter().copied()))
            .unwrap()
            .dump
    }

    fn db() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let loc = dir.path().join("db");
        let store = sparkles::store::Store::open(&loc, StoreOptions::default()).unwrap();
        store.set_prefix("ex", "http://e/").unwrap();
        sparkles::sparql::update::update(
            &store,
            "INSERT DATA { <http://e/a> <http://e/p> 1 . \
             GRAPH <http://e/g> { <http://e/b> <http://e/p> 2 } \
             GRAPH <http://e/h> { <http://e/c> <http://e/p> 3 } }",
            &Default::default(),
        )
        .unwrap();
        drop(store);
        (dir, loc)
    }

    fn dump(loc: &std::path::Path, extra: &[&str], out: &str) -> String {
        let dir = loc.parent().unwrap();
        let file = dir.join(out);
        let mut a = vec![
            "--loc",
            loc.to_str().unwrap(),
            "--out",
            file.to_str().unwrap(),
        ];
        a.extend_from_slice(extra);
        run(args(&a), StoreOptions::default()).unwrap();
        let bytes = std::fs::read(&file).unwrap();
        let mut r = Codec::from_extension(&file)
            .unwrap_or_default()
            .reader(std::io::Cursor::new(bytes), None)
            .unwrap();
        let mut s = Vec::new();
        std::io::Read::read_to_end(&mut r, &mut s).unwrap();
        String::from_utf8_lossy(&s).into_owned()
    }

    /// The response's own length shrinks with every chunk, so the first one is kept.
    #[cfg(feature = "auth")]
    #[test]
    fn a_download_keeps_the_length_of_its_body() {
        use std::io::{BufRead, Read};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let remote = crate::remote::Remote::open_base(base).unwrap();
        let plan = Plan::new(&args(&["--loc", "db"])).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let transfer = download::Transfer::new(&runtime, &plan, &remote).unwrap();
        let (resume, wait) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut reader = std::io::BufReader::new(conn.try_clone().unwrap());
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
                line.clear();
            }
            conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n")
                .unwrap();
            conn.write_all(&[b'x'; 50]).unwrap();
            wait.recv().unwrap();
            conn.write_all(&[b'x'; 50]).unwrap();
        });
        let mut body = transfer
            .send(transfer.request(reqwest::Method::GET, "/ds/data"))
            .unwrap()
            .part(0, 1);
        body.read_exact(&mut [0; 50]).unwrap();
        assert_eq!(body.progress(), Some((50, Some(100))));
        resume.send(()).unwrap();
        body.read_exact(&mut [0; 50]).unwrap();
        assert_eq!(body.read(&mut [0]).unwrap(), 0);
        assert_eq!(body.progress(), Some((100, Some(100))));
        server.join().unwrap();
    }

    #[cfg(feature = "auth")]
    #[test]
    fn cancellation_interrupts_a_stalled_body() {
        use std::io::{BufRead, Read};
        use std::time::Duration;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let remote = crate::remote::Remote::open_base(base).unwrap();
        let plan = Plan::new(&args(&["--loc", "db"])).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let transfer = download::Transfer::new(&runtime, &plan, &remote).unwrap();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader = std::io::BufReader::new(&conn);
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
                line.clear();
            }
            conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nx")
                .unwrap();
            let _ = conn.read(&mut [0]);
        });
        let mut body = transfer
            .send(transfer.request(reqwest::Method::GET, "/ds/data"))
            .unwrap();
        body.read_exact(&mut [0]).unwrap();
        let wake = plan.wake.clone();
        let cancelled = plan.cancelled.clone();
        runtime.spawn(async move {
            tokio::task::yield_now().await;
            cancelled.store(true, Ordering::Relaxed);
            wake.notify_one();
        });
        assert!(
            body.read_exact(&mut [0])
                .unwrap_err()
                .to_string()
                .contains("cancelled")
        );
        drop(body);
        drop(runtime);
        server.join().unwrap();
    }

    #[test]
    fn cancelled_and_failed_writes_cannot_publish() {
        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::StorageFull.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Err(std::io::ErrorKind::StorageFull.into())
            }
        }
        let mut output = Destination {
            inner: Full,
            closed: Default::default(),
            attempted: Default::default(),
            failed: Default::default(),
            bytes: Default::default(),
            limit: None,
            cancelled: Arc::default(),
        };
        output.cancelled.store(true, Ordering::Relaxed);
        assert!(
            output
                .write_all(b"data")
                .unwrap_err()
                .to_string()
                .contains("cancelled")
        );
        assert!(!output.attempted.get());
        output.cancelled.store(false, Ordering::Relaxed);
        assert_eq!(
            output.write_all(b"data").unwrap_err().kind(),
            std::io::ErrorKind::StorageFull
        );
        assert!(output.attempted.get());
        assert!(output.failed.replace(false));
        assert!(output.flush().is_err());
        assert!(output.failed.get());
        assert_eq!(output.bytes.get(), 0);
    }

    #[test]
    fn compressed_dump_limit_includes_the_footer_and_preserves_old_output() {
        let (dir, loc) = db();
        let file = dir.path().join("out.nq.gz");
        dump(&loc, &[], "out.nq.gz");
        let encoded = std::fs::read(&file).unwrap();
        std::fs::write(&file, b"old").unwrap();
        let write = |limit: usize| {
            run(
                args(&[
                    "--loc",
                    loc.to_str().unwrap(),
                    "--out",
                    file.to_str().unwrap(),
                    "--max-bytes",
                    &limit.to_string(),
                ]),
                StoreOptions::default(),
            )
        };
        assert!(write(encoded.len() - 1).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"old");
        assert!(
            !std::fs::read_dir(dir.path())
                .unwrap()
                .flatten()
                .any(|entry| entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".sparkles-out-"))
        );
        write(encoded.len()).unwrap();
        assert_eq!(std::fs::read(file).unwrap(), encoded);
    }

    #[test]
    fn formats_from_the_flag_and_the_extension() {
        let a = args(&["--loc", "x", "--graph", "default", "--out", "d.ttl.gz"]);
        assert_eq!(
            Plan::new(&a).unwrap().syntax,
            Syntax::Rdf(RdfFormat::Turtle)
        );
        let a = args(&["--loc", "x", "--out", "d.trix", "--format", "rt"]);
        assert_eq!(
            Plan::new(&a).unwrap().syntax,
            Syntax::Jena(JenaFormat::Thrift)
        );
        let a = args(&["--loc", "x", "--out", "d.backup"]);
        assert!(Plan::new(&a).unwrap().plain_nquads());
        let a = args(&["--loc", "x", "--format", "nt", "--graph", "http://e/g"]);
        assert!(
            Plan::new(&a).unwrap().merge,
            "a named graph in a triple syntax"
        );
        assert!(Plan::new(&args(&["--loc", "x", "--format", "nope"])).is_err());
    }

    #[test]
    fn dumps_in_each_syntax() {
        let (_dir, loc) = db();
        let nq = dump(&loc, &[], "all.nq.zst");
        assert_eq!(nq.lines().count(), 3, "{nq}");
        let ttl = dump(&loc, &["--graph", "default"], "d.ttl");
        assert!(ttl.contains("@prefix ex: <http://e/>"), "{ttl}");
        assert!(ttl.contains("ex:a ex:p 1"), "{ttl}");
        assert!(!ttl.contains("ex:b"), "named graphs are left out: {ttl}");
        let merged = dump(&loc, &["--merge"], "m.nt.gz");
        assert_eq!(merged.lines().count(), 3, "{merged}");
        let g = dump(&loc, &["--graph", "http://e/g"], "g.nt");
        assert_eq!(
            g.trim(),
            "<http://e/b> <http://e/p> \"2\"^^<http://www.w3.org/2001/XMLSchema#integer> ."
        );
        let two = dump(
            &loc,
            &["--graph", "http://e/h", "--graph", "default"],
            "two.nq",
        );
        assert_eq!(two.lines().count(), 2, "{two}");
        assert!(two.contains("<http://e/h>"), "{two}");
        let trig = dump(&loc, &[], "d.trig");
        assert!(trig.contains("ex:g {"), "{trig}");
        let xml = dump(&loc, &["--graph", "default"], "d.rdf");
        assert!(xml.contains("xmlns:ex=\"http://e/\""), "{xml}");
        let trix = dump(&loc, &[], "d.trix");
        assert_eq!(trix.matches("<graph>").count(), 3, "{trix}");
        let rj = dump(&loc, &["--graph", "default"], "d.rj");
        assert!(rj.contains("\"http://e/a\""), "{rj}");
        let jsonld = dump(&loc, &[], "d.jsonld");
        assert!(jsonld.contains("http://e/g"), "{jsonld}");
        // the binary syntaxes read back to the same quads
        for ext in ["rt", "rpb"] {
            let file = loc.parent().unwrap().join(format!("d.{ext}"));
            dump(&loc, &[], &format!("d.{ext}"));
            let j = JenaFormat::from_path(&file).unwrap();
            let mut nq = Vec::new();
            crate::http::jena_formats::transcode_with_base(
                j,
                std::fs::File::open(&file).unwrap(),
                true,
                &mut nq,
                None,
            )
            .unwrap();
            assert_eq!(String::from_utf8(nq).unwrap().lines().count(), 3, "{ext}");
        }
    }
}

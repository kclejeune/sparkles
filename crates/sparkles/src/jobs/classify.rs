//! The built-in `classify` kind (spec F24, roadmap item 589): a durable classification of
//! the dataset's OWL ontology, for ontologies whose classification takes longer than one
//! request's deadline.
//!
//! A run's payload names the ontology read and the classifier's options:
//!
//! ```json
//! {"graph": ["urn:snomed"], "imports": true, "mode": "lenient", "elOnly": true,
//!  "expansion": "cautious", "threads": 0}
//! ```
//!
//! Every member is optional, and the defaults are those of `POST /$/ontology/{ds}/classify`.
//! Only the server's own worker ([`BUILTIN_WORKER`](sparkles_core::jobs::BUILTIN_WORKER))
//! claims a run, through [`Jobs::claim_builtin`], and [`Jobs::run_classify`] runs it. The
//! run classifies the head it reads when it starts, with no request deadline, and renews
//! its lease while the classifier works. A cancellation of the run, or a lease that
//! another claim took, stops the classifier at its next check. A classification of the
//! whole dataset by a caller who reads every graph becomes the dataset's kept
//! classification of that commit, as an interactive one does, when it fits the kept
//! classification's bound.
//!
//! The publication replaces the content of the definition's graph, when it names one,
//! with the taxonomy and its PROV-O provenance, in the commit that completes the run. Its
//! checkpoint ([`Checkpoint`]) records the commit that was classified and the answer's
//! counts, so the run's record says what was classified even when the kept
//! classification is not retained.

use super::{Caller, Claimed, Failure, Jobs, Publication, Published, State};
use crate::access::{Preparation, Reservation};
use crate::error::{Error, Result};
use crate::handles::ontology::classify::ClassifyRequest;
use crate::handles::ontology::{INFERRED_GRAPH, OntologyRequest, wire};
use crate::sparql::QueryOptions;
use oxrdf::{Literal, NamedNode, Quad, Term};
use serde_json::Value as J;
use sparkles_core::jobs::Definition;
use sparkles_owl::classify::{Consistency, Expansion};
use sparkles_reasoner::inputs::GraphRef;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const PROV: &str = "http://www.w3.org/ns/prov#";

/// The payload members a `classify` run takes.
const MEMBERS: [&str; 7] = [
    "graph",
    "imports",
    "mode",
    "assertions",
    "elOnly",
    "expansion",
    "threads",
];

/// The ontology a `classify` run reads and the classifier's options.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassifyPayload {
    pub request: OntologyRequest,
    pub assertions: bool,
    pub el_only: bool,
    pub expansion: Expansion,
    pub threads: usize,
}

impl ClassifyPayload {
    /// The payload of `v`, a JSON object with the members of [`MEMBERS`] or `null`.
    /// Unknown members, `at` and `inferences` are refused: a run reads the asserted
    /// axioms at the head.
    pub fn parse(v: &J) -> Result<ClassifyPayload> {
        let empty = serde_json::Map::new();
        let o = match v {
            J::Null => &empty,
            J::Object(o) => o,
            _ => return Err(Error::invalid("a classify payload is a JSON object")),
        };
        if let Some(k) = o.keys().find(|k| !MEMBERS.contains(&k.as_str())) {
            return Err(Error::invalid(format!(
                "a classify payload has no member '{k}'; it takes {}",
                MEMBERS.join(", ")
            )));
        }
        let request = wire::request_of(o)?;
        let flag = |k: &str, default: bool| match o.get(k) {
            None | Some(J::Null) => Ok(default),
            Some(J::Bool(b)) => Ok(*b),
            Some(_) => Err(Error::invalid(format!("{k}: true or false"))),
        };
        let expansion = match o.get("expansion") {
            None | Some(J::Null) => None,
            Some(J::String(s)) => Some(s.as_str()),
            Some(_) => return Err(Error::invalid("expansion: a string")),
        };
        let threads = match o.get("threads") {
            None | Some(J::Null) => 0,
            Some(v) => v
                .as_u64()
                .filter(|n| *n <= 1024)
                .ok_or_else(|| Error::invalid("threads: an integer from 0 to 1024"))?
                as usize,
        };
        Ok(ClassifyPayload {
            request,
            assertions: flag("assertions", true)?,
            el_only: flag("elOnly", false)?,
            expansion: wire::expansion_of(expansion)?,
            threads,
        })
    }

    /// Refuse a definition graph that the run would read, since its publication replaces
    /// that graph's content.
    pub fn check_graphs(&self, def: &Definition) -> Result<()> {
        for g in &def.graphs {
            if g == INFERRED_GRAPH || self.request.graphs.contains(&GraphRef::Named(g.clone())) {
                return Err(Error::invalid(format!(
                    "the definition's graph <{g}> is a graph the classification reads; name another graph"
                )));
            }
        }
        Ok(())
    }

    /// The classifier's request: a complete answer, kept as the dataset's kept
    /// classification when the run reads the whole dataset.
    pub fn classify_request(&self) -> ClassifyRequest {
        ClassifyRequest {
            assertions: self.assertions,
            el_only: self.el_only,
            expansion: self.expansion,
            threads: self.threads,
            ..ClassifyRequest::default()
        }
    }
}

/// What a `classify` run's checkpoint records, as JSON text.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Checkpoint {
    /// The commit that was classified.
    pub commit: u64,
    /// Whether the run classified assertions, when recorded by the worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assertions: Option<bool>,
    pub el_only: bool,
    /// Whether no axiom was left out or used only in part.
    pub complete: bool,
    /// `consistent`, `inconsistent` or `unknown`.
    pub consistency: String,
    pub classes: usize,
    pub unsatisfiable: usize,
    /// Whether the dataset kept the classification as its kept classification.
    pub retained: bool,
    /// Whether the dataset's kept classification of the same state answered.
    pub reused: bool,
    /// The graph that holds the taxonomy, when the definition names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph: Option<String>,
}

/// How a run of [`Jobs::run_classify`] ended.
#[derive(Debug)]
pub enum ClassifyRun {
    /// The taxonomy was published and the run succeeded.
    Published {
        receipt: Published,
        checkpoint: Checkpoint,
    },
    /// The run recorded a failure: transient, it waits for another attempt.
    Failed { transient: bool, reason: String },
    /// The worker was asked to stop, as at a shutdown, and recorded a transient failure,
    /// so another attempt takes the run up after the retry policy's backoff.
    Stopped,
    /// The run was cancelled, or its lease expired or was taken, so the worker recorded
    /// nothing.
    LeaseLost,
}

/// The stops a running classification watches: the worker's own, set at a shutdown,
/// and the lease's, set when the run is no longer this attempt's.
struct Watch<'a> {
    stop: &'a AtomicBool,
    cancel: Arc<AtomicBool>,
    lost: AtomicBool,
    done: parking_lot::Mutex<bool>,
    wake: parking_lot::Condvar,
}

/// How a run's work under the lease watcher ended.
enum Outcome {
    /// The classification or its preparation failed, or a stop ended it.
    Failed(Error),
    /// The run fails for good without a publication.
    Refused(String),
    /// The publication was attempted, with the checkpoint it carried.
    Published(Checkpoint, Result<Published>),
}

/// How often the lease watcher reads the run's state, so a cancellation stops the
/// classifier within about this long.
const POLL: Duration = Duration::from_millis(200);

impl Jobs {
    /// Run the claimed `classify` run `claimed` as the server's worker `caller`: classify
    /// the ontology its payload names at the head with `opts`, whose deadline is ignored,
    /// renewing the lease meanwhile, and publish the taxonomy. `stop` asks the run to end
    /// early, as at a shutdown, and the run then records a transient failure, so another
    /// attempt takes it up after the retry policy's backoff.
    pub fn run_classify(
        &self,
        claimed: &Claimed,
        caller: &Caller,
        opts: QueryOptions,
        stop: &Arc<AtomicBool>,
    ) -> Result<ClassifyRun> {
        self.run_classify_with_fence(claimed, caller, opts, stop, |_, _| Ok(()))
    }

    /// As `run_classify`, rechecking the submitter under the publication writer.
    pub fn run_classify_with_fence<G>(
        &self,
        claimed: &Claimed,
        caller: &Caller,
        mut opts: QueryOptions,
        stop: &Arc<AtomicBool>,
        authorize: impl Fn(&NamedNode, &[String]) -> Result<G>,
    ) -> Result<ClassifyRun> {
        let settings = self.settings()?.settings;
        let Some(def) = settings.definitions.get(&claimed.definition) else {
            return Ok(ClassifyRun::LeaseLost);
        };
        let payload = match ClassifyPayload::parse(&claimed.payload)
            .and_then(|p| p.check_graphs(def).map(|()| p))
        {
            Ok(p) => p,
            Err(e) => return self.end(claimed, caller, false, e.public_message()),
        };
        let renew_every = Duration::from_millis((def.lease_ms / 3).max(1));
        let watch = Watch {
            stop: stop.as_ref(),
            cancel: Arc::new(AtomicBool::new(false)),
            lost: AtomicBool::new(false),
            done: parking_lot::Mutex::new(false),
            wake: parking_lot::Condvar::new(),
        };
        opts.timeout = None;
        opts.deadline = None;
        opts.graphs = None;
        if opts.pool.is_none() && opts.grant.is_none() {
            opts.pool = self.ds.pool().cloned();
        }
        // a worker that is already stopping does not start the classifier
        watch
            .cancel
            .store(stop.load(Ordering::Acquire), Ordering::Release);
        opts.cancel = Some(watch.cancel.clone());
        let c = payload.classify_request();
        // The watcher renews the lease and watches the stops through the preparation and
        // the publication, since turning a large taxonomy into quads, digesting it and
        // waiting for the writer take a while too. The publication reads the worker's
        // own stop, not the watcher's copy of it, since the watcher may wait for the
        // writer that the publication holds: the wait for the writer, the staging of the
        // replacement, the validation and the commit's last check before it publishes
        // all end the publication once the stop is set.
        let outcome = std::thread::scope(|scope| {
            scope.spawn(|| self.watch_lease(claimed, caller, &watch, renew_every));
            let stopped = || watch.cancel.load(Ordering::Acquire) || stop.load(Ordering::Acquire);
            let r = self
                .ds
                .ontology()
                .classify(&payload.request, &c, &opts)
                .and_then(|classified| prepare(def, &payload, claimed, classified, &opts));
            // a stop during the test's pause stops the run as it would stop the classifier
            #[cfg(any(test, feature = "failpoints"))]
            let r = if self.test_pause(&watch) {
                Err(Error::Cancelled)
            } else {
                r
            };
            let outcome = match r {
                Err(e) => Outcome::Failed(e),
                Ok(Err(refused)) => Outcome::Refused(refused),
                // a stop or a lost lease while the publication was prepared ends the run
                // before it publishes
                Ok(Ok(_)) if stopped() => Outcome::Failed(Error::Cancelled),
                Ok(Ok(mut prepared)) => {
                    prepared.publication.stop = Some(stop.clone());
                    let fence = |scope: Option<(&NamedNode, &[String])>| {
                        if stopped() {
                            Err(Error::Cancelled)
                        } else {
                            scope.map(|(id, graphs)| authorize(id, graphs)).transpose()
                        }
                    };
                    let published = self.publish_inner(
                        claimed.run,
                        &claimed.token,
                        &prepared.publication,
                        caller,
                        &super::DeliveryReadAccess::All,
                        fence,
                        Some(&prepared.prep),
                    );
                    Outcome::Published(prepared.checkpoint, published)
                }
            };
            *watch.done.lock() = true;
            watch.wake.notify_all();
            outcome
        });
        let lost = watch.lost.load(Ordering::Acquire);
        let (e, publishing) = match outcome {
            // the watcher may see the run end after the publication committed
            Outcome::Published(checkpoint, Ok(receipt)) => {
                return Ok(ClassifyRun::Published {
                    receipt,
                    checkpoint,
                });
            }
            _ if lost => return Ok(ClassifyRun::LeaseLost),
            Outcome::Refused(refused) => return self.end(claimed, caller, false, refused),
            Outcome::Published(_, Err(e)) => (e, true),
            Outcome::Failed(e) => (e, false),
        };
        if lease_lost(&e) {
            return Ok(ClassifyRun::LeaseLost);
        }
        // a stop ends the run with a transient failure, whichever step it reached
        if stop.load(Ordering::Acquire) {
            let f = Failure {
                transient: true,
                reason: "the server stopped the classification".into(),
                retry_after_ms: Some(0),
            };
            return match self.fail(claimed.run, &claimed.token, &f, None, caller) {
                Ok(_) => Ok(ClassifyRun::Stopped),
                Err(e) if lease_lost(&e) => Ok(ClassifyRun::LeaseLost),
                Err(e) => Err(e),
            };
        }
        if publishing {
            // a refused publication fails for good, and another error leaves the attempt to
            // its lease
            return match e {
                Error::Conflict(_) | Error::WriterBusy => {
                    self.end(claimed, caller, true, e.to_string())
                }
                Error::Invalid(_) | Error::NotPermitted(_) | Error::BudgetExceeded(_) => {
                    self.end(claimed, caller, false, e.to_string())
                }
                e => Err(e),
            };
        }
        let transient = matches!(
            e,
            Error::Cancelled | Error::Conflict(_) | Error::Io(_) | Error::WriterBusy
        );
        self.end(claimed, caller, transient, e.public_message())
    }

    /// Wait for the test's pause, or until the run's stop is set.
    #[cfg(any(test, feature = "failpoints"))]
    fn test_pause(&self, w: &Watch<'_>) -> bool {
        let Some(pause) = *self.runtime().classify_pause.lock() else {
            return false;
        };
        let until = Instant::now() + pause;
        while Instant::now() < until {
            if w.cancel.load(Ordering::Acquire) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// Record the failure of `claimed`, unless its lease is no longer this attempt's.
    fn end(
        &self,
        claimed: &Claimed,
        caller: &Caller,
        transient: bool,
        reason: String,
    ) -> Result<ClassifyRun> {
        let f = Failure {
            transient,
            reason: reason.clone(),
            retry_after_ms: None,
        };
        match self.fail(claimed.run, &claimed.token, &f, None, caller) {
            Ok(_) => Ok(ClassifyRun::Failed { transient, reason }),
            Err(e) if lease_lost(&e) => Ok(ClassifyRun::LeaseLost),
            Err(e) => Err(e),
        }
    }

    /// Renew the lease every `every` until the classification ends, and stop it when the
    /// worker stops, the run is no longer this attempt's, or a renewal is refused.
    fn watch_lease(&self, claimed: &Claimed, caller: &Caller, w: &Watch<'_>, every: Duration) {
        let mut renewed = Instant::now();
        let lose = || {
            w.lost.store(true, Ordering::Release);
            w.cancel.store(true, Ordering::Release);
        };
        loop {
            {
                let mut done = w.done.lock();
                if *done {
                    return;
                }
                let wait = every.min(POLL);
                w.wake.wait_for(&mut done, wait);
                if *done {
                    return;
                }
            }
            if w.stop.load(Ordering::Acquire) {
                w.cancel.store(true, Ordering::Release);
            }
            match self.get(claimed.run, caller) {
                Ok(Some(run))
                    if run.state == State::Leased
                        && run
                            .attempt
                            .as_ref()
                            .is_some_and(|a| a.id == claimed.attempt) => {}
                Ok(_) => return lose(),
                // a read that fails is tried again at the next poll
                Err(_) => {}
            }
            if renewed.elapsed() >= every {
                match self.renew(claimed.run, &claimed.token, None, None, caller) {
                    Ok(_) => renewed = Instant::now(),
                    Err(e) if lease_lost(&e) => return lose(),
                    Err(_) => {}
                }
            }
        }
    }
}

// Keep the output's reservation until the worker has applied the change
// or abandoned publication. Digest and difference scratch use the same root.
struct Prepared {
    checkpoint: Checkpoint,
    publication: Publication,
    prep: Preparation,
    _held: Reservation,
}

/// The classifier already holds pool credit for its result. Include that
/// overlap in the local check only until the worker drops the result.
fn check_projection(prep: &Preparation, overlap: u64, bytes: usize) -> Result<()> {
    if prep
        .used()
        .saturating_add(overlap)
        .saturating_add(bytes as u64)
        > prep.limit()
    {
        return Err(prep.exhausted());
    }
    Ok(())
}

/// The checkpoint and the publication of the classification `classified` of a run of
/// `def`, or the reason the run fails for good.
fn prepare(
    def: &Definition,
    payload: &ClassifyPayload,
    claimed: &Claimed,
    classified: crate::handles::ontology::classify::Classified,
    opts: &QueryOptions,
) -> Result<std::result::Result<Prepared, String>> {
    let prep = Preparation::for_request(opts)?;
    // Checkpoint JSON, message, digest, metadata and fixed provenance terms,
    // including copies of the output IRI and its JSON escaping.
    let metadata = 4096 + def.graphs.first().map_or(0, String::len) * 16;
    check_projection(&prep, classified.request_bytes(), metadata)?;
    let mut held = prep.reserve(metadata as u64)?;
    // An import can resolve to the definition's graph, which the publication replaces.
    if let Some(g) = def.graphs.first()
        && classified
            .opened
            .graphs
            .contains(&GraphRef::Named(g.clone()))
    {
        return Ok(Err(format!(
            "the classification read the definition's graph <{g}>, which its publication would replace; name another graph"
        )));
    }
    let t = &classified.classification.taxonomy;
    let commit = classified.opened.snapshot.commit;
    let checkpoint = Checkpoint {
        commit,
        assertions: Some(payload.assertions),
        el_only: payload.el_only,
        complete: classified.complete(),
        consistency: match classified.classification.consistency {
            Consistency::Consistent => "consistent",
            Consistency::Inconsistent => "inconsistent",
            Consistency::Unknown => "unknown",
        }
        .into(),
        classes: t.classes().count(),
        unsatisfiable: t.unsatisfiable().count(),
        retained: classified.retained(),
        reused: classified.reused,
        graph: def.graphs.first().cloned(),
    };
    let mut p = Publication::new(uuid::Uuid::new_v4());
    p.checkpoint = Some(serde_json::to_string(&checkpoint).expect("a checkpoint serializes"));
    p.message = Some(format!("jobs: classification of commit {commit}"));
    // Publication computes a snapshot difference and verifies it under the
    // writer, including any late writes and stored blank nodes.
    if let Some(g) = def.graphs.first() {
        let graph =
            NamedNode::new(g.as_str()).map_err(|e| Error::invalid(format!("graph <{g}>: {e}")))?;
        p.insert = taxonomy_quads(&classified, &graph, claimed.run, commit, &prep, &mut held)?;
        p.replace = vec![g.clone()];
    }
    Ok(Ok(Prepared {
        checkpoint,
        publication: p,
        prep,
        _held: held,
    }))
}

/// Whether `e` says the lease is no longer the caller's: lost, expired, fenced or
/// cancelled.
fn lease_lost(e: &Error) -> bool {
    e.code() == "lease-lost" || matches!(e, Error::NotFound(_))
}

/// The taxonomy of `c` as quads of `graph`, with the PROV-O provenance of the run on the
/// graph's header: the activity `urn:uuid:{run}`, the time, the graphs read and the
/// commit classified.
fn taxonomy_quads(
    c: &crate::handles::ontology::classify::Classified,
    graph: &NamedNode,
    run: uuid::Uuid,
    commit: u64,
    prep: &Preparation,
    held: &mut Reservation,
) -> Result<Vec<Quad>> {
    use sparkles_owl::classify::BOTTOM_NODE;
    use sparkles_owl::vocab;

    // Taxonomy::axioms emits one chain per equivalence group and one
    // representative edge per parent. These edges are already unique, as
    // are the resolved input graphs. Avoid owning an axiom list or a second
    // copy of every quad in a deduplication table.
    let t = &c.classification.taxonomy;
    let mut count = 4usize;
    let mut width = 0;
    for (i, n) in t.nodes().iter().enumerate() {
        prep.check()?;
        count = count.saturating_add(n.classes.len().saturating_sub(1));
        if i != BOTTOM_NODE {
            count = count.saturating_add(n.parents.len());
        }
        width = width.max(n.classes.len());
    }
    for r in &c.opened.graphs {
        prep.check()?;
        count = count.saturating_add(usize::from(matches!(r, GraphRef::Named(_))));
    }
    let overlap = c.request_bytes();
    let headers = count.saturating_mul(size_of::<Quad>());
    let scratch = width.saturating_mul(size_of::<&str>());
    check_projection(prep, overlap, headers.saturating_add(scratch))?;
    held.grow_by(headers as u64)?;
    let _scratch = prep.reserve(scratch as u64)?;
    let mut members = Vec::with_capacity(width);
    let mut out = Vec::with_capacity(count);
    let name = graph.as_str();
    let mut edge = |s: &str, p: &str, o: &str| -> Result<()> {
        let bytes = s.len() + p.len() + o.len() + name.len();
        check_projection(prep, overlap, bytes)?;
        held.grow_by(bytes as u64)?;
        out.push(Quad::new(
            NamedNode::new_unchecked(s),
            NamedNode::new_unchecked(p),
            NamedNode::new_unchecked(o),
            graph.clone(),
        ));
        Ok(())
    };
    for (i, n) in t.nodes().iter().enumerate() {
        prep.check()?;
        if n.classes.len() > 1 {
            // The OWL writer walks the ordered operand set. Top and bottom
            // store their built-in representative first, even out of order.
            members.clear();
            for class in &n.classes {
                prep.check()?;
                members.push(class.as_str());
            }
            members.sort_unstable();
            for pair in members.windows(2) {
                edge(pair[0], vocab::OWL_EQUIVALENT_CLASS, pair[1])?;
            }
        }
        if i != BOTTOM_NODE
            && let Some(rep) = n.classes.first()
        {
            for &parent in &n.parents {
                if let Some(sup) = t.node(parent).classes.first() {
                    edge(rep.as_str(), vocab::RDFS_SUB_CLASS_OF, sup.as_str())?;
                }
            }
        }
    }
    let derived = format!("{PROV}wasDerivedFrom");
    for r in &c.opened.graphs {
        if let GraphRef::Named(n) = r {
            edge(name, &derived, n)?;
        }
    }
    // Fixed header terms were admitted with the checkpoint.
    let node = |s: &str| Term::NamedNode(NamedNode::new_unchecked(s));
    for (p, o) in [
        (vocab::RDF_TYPE.to_owned(), node(vocab::OWL_ONTOLOGY)),
        (
            format!("{PROV}wasGeneratedBy"),
            node(&format!("urn:uuid:{run}")),
        ),
        (
            format!("{PROV}generatedAtTime"),
            Term::Literal(Literal::new_typed_literal(
                sparkles_core::builder::now_rfc3339(),
                NamedNode::new_unchecked("http://www.w3.org/2001/XMLSchema#dateTime"),
            )),
        ),
        (
            vocab::RDFS_COMMENT.to_owned(),
            Term::Literal(Literal::new_simple_literal(format!(
                "{}{commit}",
                crate::handles::ontology::classify::COMMENT
            ))),
        ),
    ] {
        out.push(Quad::new(
            graph.clone(),
            NamedNode::new_unchecked(p),
            o,
            graph.clone(),
        ));
    }
    Ok(out)
}

#[test]
fn publication_edges_match_the_owl_writer_including_builtin_representatives() {
    let ds = crate::Dataset::memory();
    ds.update(
        "PREFIX owl: <http://www.w3.org/2002/07/owl#>
         PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
         INSERT DATA {
           <aaa:top> owl:equivalentClass owl:Thing .
           <aaa:bottom> owl:equivalentClass owl:Nothing .
           <urn:A> owl:equivalentClass <urn:B>, <urn:C> .
           <urn:C> rdfs:subClassOf <urn:D> .
         }",
    )
    .unwrap();
    let opts = QueryOptions::default();
    let c = ds
        .ontology()
        .classify(
            &OntologyRequest::default(),
            &ClassifyRequest::default(),
            &opts,
        )
        .unwrap();
    let graph = NamedNode::new_unchecked("urn:taxonomy");
    let prep = Preparation::for_request(&opts).unwrap();
    let mut held = prep.reserve(4096).unwrap();
    let quads = taxonomy_quads(&c, &graph, uuid::Uuid::nil(), 0, &prep, &mut held).unwrap();
    let mut fresh = sparkles_owl::write::counter("t");
    let expected: Vec<_> = c
        .classification
        .taxonomy
        .axioms()
        .iter()
        .flat_map(|ax| sparkles_owl::write::axiom_triples(ax, &mut fresh))
        .map(|triple| triple.in_graph(graph.clone()))
        .collect();
    assert!(expected.len() >= 5);
    assert_eq!(quads.len(), expected.len() + 4);
    assert_eq!(quads[..expected.len()], expected);
}

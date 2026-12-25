//! `entity_timeline`: what was recorded about an entity, when it was recorded, and when
//! the record says it held (specs C25 and C27).
//!
//! Two times stay apart. Recorded time is when a fact or a claim entered the dataset, and
//! `at` or `atCommit` selects the recorded state the whole call reads. Valid time is when
//! a claim's own C27 validity record says its proposition held, and `validAt` or
//! `validBetween` compares it with an instant or an interval. Neither is ever derived
//! from the other: a memory fact, or a claim without a readable validity record, has an
//! unknown valid time.
//!
//! The entries are the reified facts of agent memory, live and replaced, and the claim
//! occurrences of the protected proposal graphs. Both come from the caller's view of one
//! state, and the evidence settings and protection nonces are those recorded for that
//! state, not the current ones. A claim's source, author, publication time and validity
//! show only when the source revision it derives from authenticates in the caller's view.
//!
//! The newest entries are kept. The facts are ranked by one grouped query that reads every
//! matching record, and the claims pass one at a time through a buffer of the newest ones,
//! so that no bound applies before the order does.

use super::error::{ErrorContext, ToolError};
use super::host::{MemoryHost, Outcome};
use super::reader::{
    DEFAULT_GRAPH, PROV, RDF_REIFIES, Reader, bounded, dataset_prefixes, evidence_bytes,
    graphs_arg, iri, iri_arg, is_vector, parse, selector, values_iris,
};
use super::recall::{Fact, STATUS_TRIPLES, fact_statuses, mark_proposed, plain, time_char};
use super::render::{Prefixes, Terms};
use crate::access::contract::{TemporalVerdict, ValidTimeSelection, evaluate_validity};
use crate::error::{Budget, BudgetKind, Error};
use crate::evidence::review::history::{RecordedClaim, RecordedClaims};
use crate::sparql::value::Value as Sparql;
use crate::task::Control;
use oxrdf::{Literal, NamedNode, NamedOrBlankNode, Term, Triple};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sparkles_core::evidence::{
    BoundaryInput, ClaimKind, NormalizationInput, Polarity, ValidityInput,
};
use std::cmp::Ordering;
use std::collections::HashMap;

/// Rows that one lookup of the reifiers revising the listed facts reads at most. A lookup
/// that fills it marks the timeline truncated.
const ROWS: usize = 5000;
/// Terms in one `VALUES` block.
const CHUNK: usize = 200;
/// Bytes that the claims kept so far may hold.
const KEPT_BYTES: usize = 64 << 20;
const XSD_DATE_TIME: &str = "http://www.w3.org/2001/XMLSchema#dateTime";
/// Literals are cut to this many characters.
const LITERAL_CHARS: usize = 300;

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Order {
    Recorded,
    Valid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct TimelineArgs {
    dataset: Option<String>,
    entity: String,
    predicates: Option<Vec<String>>,
    graphs: Option<Vec<String>>,
    at_commit: Option<u64>,
    at: Option<Value>,
    valid_at: Option<String>,
    valid_between: Option<[String; 2]>,
    verdicts: Option<Vec<TemporalVerdict>>,
    /// false leaves replaced, retracted and withdrawn records out
    include_superseded: Option<bool>,
    order: Option<Order>,
    limit: Option<u64>,
    timeout_seconds: Option<f64>,
}

/// One record of the timeline.
struct Entry {
    claim: bool,
    record: Term,
    s: Term,
    p: NamedNode,
    o: Term,
    graph: NamedNode,
    recorded: Option<Term>,
    /// when the record was replaced, retracted or withdrawn
    ended: Option<Term>,
    state: &'static str,
    review: Option<&'static str>,
    replaced_by: Vec<Term>,
    source: Option<Term>,
    by: Option<Term>,
    published: Option<Term>,
    kind: Option<&'static str>,
    polarity: Option<&'static str>,
    validity: Option<ValidityInput>,
    verdict: Option<TemporalVerdict>,
}

/// A place on the timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Time {
    /// no time, or one that names no instant
    Unknown,
    /// before every instant
    Open,
    /// The instant of an `xsd:dateTime` with a timezone, at the engine's full precision.
    /// The query of [`facts`] ranks by the same value.
    At(i128),
}

impl Time {
    fn of(l: &Literal) -> Self {
        if l.datatype().as_str() != XSD_DATE_TIME {
            return Self::Unknown;
        }
        match Sparql::from_literal(l) {
            Sparql::DateTime(d) if d.timezone_offset().is_some() => {
                // the first 16 bytes are the instant, in units of 10⁻¹⁸ seconds
                let bytes = d.to_be_bytes();
                Self::At(i128::from_be_bytes(std::array::from_fn(|i| bytes[i])))
            }
            _ => Self::Unknown,
        }
    }
}

impl Entry {
    /// The entry's place in `order`.
    fn time(&self, order: Order) -> Time {
        match order {
            Order::Recorded => match &self.recorded {
                Some(Term::Literal(l)) => Time::of(l),
                _ => Time::Unknown,
            },
            Order::Valid => match self.validity.as_ref().map(|v| &v.start) {
                Some(BoundaryInput::Known { earliest, .. }) => Time::of(earliest),
                Some(BoundaryInput::Unbounded { .. }) => Time::Open,
                Some(BoundaryInput::Unknown { .. }) | None => Time::Unknown,
            },
        }
    }

    fn json(&self, terms: &mut Terms) -> Value {
        let mut j = json!({
            "kind": if self.claim { "claim" } else { "fact" },
            "s": terms.term(&self.s),
            "p": terms.iri(self.p.as_str()),
            "o": terms.term(&self.o),
            "graph": if self.graph.as_str() == DEFAULT_GRAPH {
                "default".to_string()
            } else {
                terms.iri(self.graph.as_str())
            },
            "record": terms.term(&self.record),
            "state": self.state,
        });
        for (name, value) in [
            ("recordedAt", &self.recorded),
            ("endedAt", &self.ended),
            ("publishedAt", &self.published),
        ] {
            if let Some(t) = value {
                j[name] = plain(t, terms, time_char).into();
            }
        }
        for (name, value) in [("source", &self.source), ("by", &self.by)] {
            if let Some(t) = value {
                j[name] = terms.term(t).into();
            }
        }
        for (name, value) in [("claimKind", &self.kind), ("polarity", &self.polarity)] {
            if let Some(v) = value {
                j[name] = (*v).into();
            }
        }
        if let Some(r) = self.review {
            j["review"] = r.into();
        }
        if !self.replaced_by.is_empty() {
            j["replacedBy"] = self
                .replaced_by
                .iter()
                .map(|t| Value::from(terms.term(t)))
                .collect::<Vec<_>>()
                .into();
        }
        if let Some(v) = &self.validity {
            j["valid"] = json!({
                "from": boundary_json(&v.start, terms),
                "until": boundary_json(&v.end, terms),
                "status": v.normalization.status.local(),
            });
        }
        if let Some(v) = self.verdict {
            j["verdict"] = v.as_str().into();
        }
        j
    }
}

fn boundary_json(b: &BoundaryInput, terms: &mut Terms) -> Value {
    // a source value is text of the source, so it is shown as an escaped literal
    let mut text = |s: &str| terms.term(&Literal::new_simple_literal(s).into());
    match b {
        BoundaryInput::Known {
            earliest,
            latest,
            source_value,
            ..
        } => json!({
            "kind": "known",
            "earliest": earliest.value(),
            "latest": latest.value(),
            "sourceValue": text(source_value),
        }),
        BoundaryInput::Unknown { source_value } => match source_value {
            Some(v) => json!({ "kind": "unknown", "sourceValue": text(v) }),
            None => json!({ "kind": "unknown" }),
        },
        BoundaryInput::Unbounded { .. } => json!({ "kind": "unbounded" }),
    }
}

/// The order of two entries of one time: facts before claims, and claims by their names.
/// Facts compare equal, since they keep the order that their query ranked them in.
fn tie(a: &Entry, b: &Entry) -> Ordering {
    a.claim.cmp(&b.claim).then_with(|| {
        if !a.claim {
            return Ordering::Equal;
        }
        a.record
            .to_string()
            .cmp(&b.record.to_string())
            .then_with(|| a.graph.cmp(&b.graph))
    })
}

/// Sort the entries as they are listed and cut, the oldest first. Entries without a time
/// in `order` come first, so that a cut keeps the newest ones. The sort is stable.
fn sort(entries: &mut Vec<Entry>, order: Order) {
    let mut timed: Vec<((Time, Time), Entry)> = std::mem::take(entries)
        .into_iter()
        .map(|e| ((e.time(order), e.time(Order::Recorded)), e))
        .collect();
    timed.sort_by(|(s, a), (t, b)| s.cmp(t).then_with(|| tie(a, b)));
    entries.extend(timed.into_iter().map(|(_, e)| e));
}

/// The newest `limit` of the entries given to it, holding twice as many at most.
struct Newest {
    limit: usize,
    order: Order,
    kept: Vec<Entry>,
    bytes: usize,
    /// whether an entry was left out
    cut: bool,
}

fn literal_bytes(l: &Literal) -> usize {
    l.value().len()
        + l.language()
            .map_or_else(|| l.datatype().as_str().len(), str::len)
}

fn term_bytes(t: &Term) -> usize {
    match t {
        Term::NamedNode(n) => n.as_str().len(),
        Term::BlankNode(b) => b.as_str().len(),
        Term::Literal(l) => literal_bytes(l),
        Term::Triple(t) => {
            let subject = match &t.subject {
                NamedOrBlankNode::NamedNode(n) => n.as_str().len(),
                NamedOrBlankNode::BlankNode(b) => b.as_str().len(),
            };
            size_of::<Triple>() + subject + t.predicate.as_str().len() + term_bytes(&t.object)
        }
    }
}

fn boundary_bytes(b: &BoundaryInput) -> usize {
    match b {
        BoundaryInput::Known {
            earliest,
            latest,
            precision,
            source_value,
        } => {
            literal_bytes(earliest)
                + literal_bytes(latest)
                + precision.as_str().len()
                + source_value.len()
        }
        BoundaryInput::Unknown { source_value } | BoundaryInput::Unbounded { source_value } => {
            source_value.as_ref().map_or(0, String::len)
        }
    }
}

fn validity_bytes(v: &ValidityInput) -> usize {
    let ValidityInput {
        start,
        end,
        normalization:
            NormalizationInput {
                status: _,
                method,
                method_version,
                calendar,
                timezone_policy,
                tzdb_version,
                fold_choice: _,
            },
    } = v;
    boundary_bytes(start)
        + boundary_bytes(end)
        + method.as_str().len()
        + method_version.len()
        + calendar.as_str().len()
        + timezone_policy.as_ref().map_or(0, String::len)
        + tzdb_version.as_ref().map_or(0, String::len)
}

/// The bytes that an entry holds. Every field is named, so that a new one is counted too.
fn weight(e: &Entry) -> usize {
    let Entry {
        claim: _,
        record,
        s,
        p,
        o,
        graph,
        recorded,
        ended,
        state: _,
        review: _,
        replaced_by,
        source,
        by,
        published,
        kind: _,
        polarity: _,
        validity,
        verdict: _,
    } = e;
    size_of::<Entry>()
        + p.as_str().len()
        + graph.as_str().len()
        + [record, s, o].into_iter().map(term_bytes).sum::<usize>()
        + [recorded, ended, source, by, published]
            .into_iter()
            .flatten()
            .map(term_bytes)
            .sum::<usize>()
        + replaced_by
            .iter()
            .map(|t| size_of::<Term>() + term_bytes(t))
            .sum::<usize>()
        + validity.as_ref().map_or(0, validity_bytes)
}

impl Newest {
    fn new(limit: usize, order: Order) -> Self {
        Self {
            limit,
            order,
            kept: Vec::new(),
            bytes: 0,
            cut: false,
        }
    }

    fn push(&mut self, e: Entry) -> Result<(), Error> {
        self.bytes += weight(&e);
        self.kept.push(e);
        if self.kept.len() >= 2 * self.limit || self.bytes > KEPT_BYTES {
            self.shrink();
        }
        if self.bytes > KEPT_BYTES {
            return Err(Error::BudgetExceeded(Budget {
                kind: BudgetKind::Memory,
                limit: KEPT_BYTES as u64,
                requested: self.bytes as u64,
            }));
        }
        Ok(())
    }

    fn shrink(&mut self) {
        sort(&mut self.kept, self.order);
        let over = self.kept.len().saturating_sub(self.limit);
        self.cut |= over > 0;
        self.kept.drain(..over);
        self.bytes = self.kept.iter().map(weight).sum();
    }

    /// The entries kept, oldest first, and whether any was left out.
    fn finish(mut self) -> (Vec<Entry>, bool) {
        self.shrink();
        (self.kept, self.cut)
    }
}

/// The triple terms with `e` as their subject or object, reified by `?r`.
fn about(e: &NamedNode, predicates: &[NamedNode]) -> String {
    let only = if predicates.is_empty() {
        String::new()
    } else {
        format!("{} ", values_iris("p", predicates))
    };
    format!(
        "{{ {only}?r <{RDF_REIFIES}> <<( {e} ?p ?o )>> . BIND({e} AS ?s) }} UNION \
         {{ {only}?r <{RDF_REIFIES}> <<( ?s ?p {e} )>> . BIND({e} AS ?o) }}"
    )
}

/// Execute `entity_timeline` against any [`MemoryHost`].
pub fn entity_timeline<H: MemoryHost + ?Sized>(
    host: &H,
    args: Map<String, Value>,
) -> Result<Outcome, ToolError> {
    let a: TimelineArgs = parse(args)?;
    let limit = bounded("limit", a.limit, 100, 1, 500)? as usize;
    let selection = match (&a.valid_at, &a.valid_between) {
        (None, None) => ValidTimeSelection::Any,
        (instant, interval) => {
            crate::valid_time::selection(instant.as_deref(), interval.as_ref(), u64::MAX).map_err(
                |_| {
                    ToolError::bad_argument(
                        "give validAt or validBetween, as RFC 3339 instants with an offset such as 2026-05-01T00:00:00Z, with the start of validBetween before its end",
                    )
                },
            )?
        }
    };
    if a.verdicts.is_some() && selection == ValidTimeSelection::Any {
        return Err(ToolError::bad_argument(
            "verdicts needs validAt or validBetween",
        ));
    }
    let verdicts = a.verdicts.unwrap_or_else(|| {
        vec![
            TemporalVerdict::Definite,
            TemporalVerdict::Possible,
            TemporalVerdict::Unknown,
        ]
    });
    if verdicts.is_empty() {
        return Err(ToolError::bad_argument(
            "verdicts must name definite, possible, unknown or outside",
        ));
    }
    let predicate_args = a.predicates.unwrap_or_default();
    if predicate_args.len() > 20 {
        return Err(ToolError::bad_argument("at most 20 predicates"));
    }
    let timeout = host.timeout(a.timeout_seconds)?;
    let ds = host.dataset(a.dataset.as_deref())?;
    let mds = host.memory_dataset(&ds);
    let prefix_map = dataset_prefixes(&mds.dataset);
    let entity = iri_arg(&a.entity, &prefix_map, "entity")?;
    let predicates: Vec<NamedNode> = predicate_args
        .iter()
        .map(|p| iri_arg(p, &prefix_map, "predicates"))
        .collect::<Result<_, _>>()?;
    let graphs = graphs_arg(a.graphs.as_deref(), &prefix_map)?;
    let prefixes = Prefixes::new(&prefix_map);
    let names = prefixes.names();
    let ctx = host.ctx(&names, timeout.as_secs_f64());
    let deadline = host.deadline(timeout);
    let eng = |e| ctx.engine(e);
    let head = matches!(
        selector(a.at_commit, a.at.as_ref())?,
        None | Some(crate::history::At::Head)
    );
    // The state and the evidence configuration that is bound to it come together. A store
    // that keeps no configuration history, and a state from before evidence was
    // configured, have none to bind.
    let view = match host.evidence_view(&ds, a.at_commit, a.at.as_ref(), deadline, &ctx) {
        Ok(v) => Some(v),
        Err(e) if unbound(&e) => None,
        Err(e) => return Err(e),
    };
    let r = match &view {
        Some(v) => host.reader_on_evidence(&ds, v.clone(), Some(false), deadline, &ctx)?,
        None => host.reader(&ds, a.at_commit, a.at.as_ref(), Some(false), deadline, &ctx)?,
    };
    let control = Control {
        deadline: Some(deadline),
        ..Control::with_cancel(host.cancel())
    };
    let access = r.opts.graphs.clone();
    let recorded = match &view {
        Some(v) => Some(RecordedClaims::at_view(v, access, &control).map_err(eng)?),
        // the current settings describe the current state and no other
        None if head => Some(
            RecordedClaims::at_head(mds.main_dataset(), r.snap(), access, &control).map_err(eng)?,
        ),
        None => None,
    };
    let proposals = recorded
        .as_ref()
        .map(|c| c.readable_proposals(&graphs))
        .unwrap_or_default();

    let order = a.order.unwrap_or(Order::Recorded);
    let live_only = a.include_superseded == Some(false);
    let timed = selection != ValidTimeSelection::Any;
    let mut truncated = false;
    // a fact has no validity record, so a selection finds its valid time unknown
    let mut entries = if timed && !verdicts.contains(&TemporalVerdict::Unknown) {
        Vec::new()
    } else {
        facts(
            &r,
            &Facts {
                entity: &entity,
                predicates: &predicates,
                graphs: &graphs,
                proposals: recorded.as_ref().map_or(&[], |c| c.proposals()),
                live_only,
                limit,
            },
            &mut truncated,
        )
        .map_err(eng)?
    };
    review(host, &ds, &r, &mut entries, &ctx)?;
    if timed {
        for e in &mut entries {
            e.verdict = Some(TemporalVerdict::Unknown);
        }
    }
    if let Some(c) = &recorded {
        let mut newest = Newest::new(limit, order);
        c.about(&entity, &predicates, &proposals, |c| {
            let Some(mut e) = claim_entry(c) else {
                return Ok(());
            };
            if live_only && e.state != "claimed" {
                return Ok(());
            }
            if timed {
                e.verdict = evaluate_validity(e.validity.as_ref(), &selection)?;
                if !e.verdict.is_some_and(|v| verdicts.contains(&v)) {
                    return Ok(());
                }
            }
            newest.push(e)
        })
        .map_err(eng)?;
        let (claims, cut) = newest.finish();
        truncated |= cut;
        entries.extend(claims);
    }
    sort(&mut entries, order);
    if entries.len() > limit {
        entries.drain(..entries.len() - limit);
        truncated = true;
    }
    let mut terms = Terms::new(&prefixes, LITERAL_CHARS);
    let mut value = json!({
        "dataset": mds.name,
        "commit": r.commit(),
        "entity": terms.iri(entity.as_str()),
        "claims": !proposals.is_empty(),
        "truncated": truncated,
    });
    value["entries"] = entries.iter().map(|e| e.json(&mut terms)).collect();
    value["prefixes"] = json!(terms.used());
    evidence_bytes(&value, host.max_bytes(), &ctx)?;
    Ok(Outcome::Structured(value))
}

/// Whether the state read has no evidence configuration bound to it, as opposed to one
/// that cannot be read.
fn unbound(e: &ToolError) -> bool {
    let code: &str = &e.code;
    code == "configuration-history-inactive"
        || (code == "evidence-unavailable" && e.message.contains("explicitly unbound"))
}

/// The facts a timeline asks for.
struct Facts<'a> {
    entity: &'a NamedNode,
    predicates: &'a [NamedNode],
    graphs: &'a [NamedNode],
    /// the proposal graphs, whose reifiers are claims and not memory facts
    proposals: &'a [String],
    live_only: bool,
    limit: usize,
}

/// The newest recorded facts of agent memory, oldest first: the reifiers with a recorded
/// time.
///
/// One query groups the records and ranks them, so its bound applies to the ranked
/// records. A time without a timezone names no instant and ranks as no time.
fn facts(r: &Reader, f: &Facts, truncated: &mut bool) -> Result<Vec<Entry>, Error> {
    let not_claims = if f.proposals.is_empty() {
        String::new()
    } else {
        let g: Vec<String> = f.proposals.iter().map(|g| iri(g).to_string()).collect();
        format!(" FILTER(?g NOT IN ({}))", g.join(", "))
    };
    let live_only = if f.live_only {
        format!(
            " FILTER EXISTS {{ ?s ?p ?o }} \
             FILTER NOT EXISTS {{ ?r <{PROV}wasInvalidatedBy> ?x }} \
             FILTER NOT EXISTS {{ ?r <{PROV}invalidatedAtTime> ?x }}"
        )
    } else {
        String::new()
    };
    let q = format!(
        "SELECT ?r ?s ?p ?o ?g ?live ?ended (MAX(?instant) AS ?newest) (MAX(?at) AS ?recorded) \
         (MAX(?inv) AS ?gone) (MIN(?src) AS ?source) (MIN(?agent) AS ?by) \
         WHERE {{ {}{not_claims} }} GROUP BY ?r ?s ?p ?o ?g ?live ?ended \
         ORDER BY DESC(?newest) DESC(?r) DESC(?g) DESC(?s) DESC(?p) DESC(?o) LIMIT {}",
        r.quads(
            &format!(
                "{} \
                 OPTIONAL {{ ?r <{PROV}generatedAtTime> ?at }} \
                 OPTIONAL {{ ?r <{PROV}invalidatedAtTime> ?inv }} \
                 OPTIONAL {{ ?r <{PROV}wasDerivedFrom> ?src }} \
                 OPTIONAL {{ ?r <{PROV}wasGeneratedBy>/<{PROV}wasAssociatedWith> ?agent }} \
                 FILTER(BOUND(?at) || BOUND(?inv)) \
                 FILTER(!ISLITERAL(?o) || DATATYPE(?o) NOT IN (<{}>, <{}>)){live_only} \
                 BIND(IF(DATATYPE(?at) = <{XSD_DATE_TIME}> && TZ(?at) != \"\", ?at, ?none) AS ?instant) \
                 BIND(EXISTS {{ ?s ?p ?o }} AS ?live) \
                 BIND(EXISTS {{ ?r <{PROV}wasInvalidatedBy> ?x }} AS ?ended)",
                about(f.entity, f.predicates),
                crate::vector::DATATYPE,
                crate::vector::DATATYPE_B64,
            ),
            f.graphs
        ),
        f.limit + 1,
    );
    let mut rows = r.rows(&q, Vec::new())?;
    if rows.len() > f.limit {
        rows.truncate(f.limit);
        *truncated = true;
    }
    rows.reverse();
    let yes = |t: &Option<Term>| matches!(t, Some(Term::Literal(l)) if l.value() == "true");
    let mut out: Vec<Entry> = Vec::with_capacity(rows.len());
    for row in rows {
        let [
            Some(record),
            Some(s),
            Some(Term::NamedNode(p)),
            Some(o),
            Some(Term::NamedNode(g)),
            live,
            ended,
            newest,
            recorded,
            gone,
            source,
            by,
        ] = row.as_slice()
        else {
            continue;
        };
        out.push(Entry {
            claim: false,
            record: record.clone(),
            s: s.clone(),
            p: p.clone(),
            o: o.clone(),
            graph: g.clone(),
            recorded: newest.clone().or_else(|| recorded.clone()),
            ended: gone.clone(),
            state: match (yes(ended) || gone.is_some(), yes(live)) {
                (true, _) => "retracted",
                (false, true) => "asserted",
                (false, false) => "unasserted",
            },
            review: None,
            replaced_by: Vec::new(),
            source: source.clone(),
            by: by.clone(),
            published: None,
            kind: None,
            polarity: None,
            validity: None,
            verdict: None,
        });
    }
    // a retracted fact that a newer one revises is superseded
    let ended: Vec<NamedNode> = out
        .iter()
        .filter(|e| e.state == "retracted")
        .filter_map(|e| match &e.record {
            Term::NamedNode(n) => Some(n.clone()),
            _ => None,
        })
        .collect();
    let mut revised: HashMap<String, Vec<Term>> = HashMap::new();
    for chunk in ended.chunks(CHUNK) {
        let q = format!(
            "SELECT DISTINCT ?r ?new WHERE {{ {} {} }} ORDER BY ?r ?new LIMIT {ROWS}",
            values_iris("r", chunk),
            r.quads(&format!("?new <{PROV}wasRevisionOf> ?r"), &[]),
        );
        let rows = r.rows(&q, Vec::new())?;
        *truncated |= rows.len() >= ROWS;
        for row in rows {
            if let [Some(old), Some(new)] = row.as_slice() {
                let news = revised.entry(old.to_string()).or_default();
                if news.len() < 10 && !news.contains(new) {
                    news.push(new.clone());
                }
            }
        }
    }
    for e in out.iter_mut().filter(|e| e.state == "retracted") {
        if let Some(mut news) = revised.get(&e.record.to_string()).cloned() {
            news.sort_by_cached_key(ToString::to_string);
            e.state = "superseded";
            e.replaced_by = news;
        }
    }
    Ok(out)
}

/// The review status of the facts still asserted, when the dataset names agent memory
/// graphs (C18 §8.8).
fn review<H: MemoryHost + ?Sized>(
    host: &H,
    ds: &H::Dataset,
    r: &Reader,
    entries: &mut [Entry],
    ctx: &ErrorContext,
) -> Result<(), ToolError> {
    if !host.has_agent_graphs(ds) {
        return Ok(());
    }
    let live: Vec<usize> = (0..entries.len())
        .filter(|&i| entries[i].state == "asserted")
        .collect();
    let agent = |g: &NamedNode| host.is_agent_graph(ds, g.as_str());
    for chunk in live.chunks(STATUS_TRIPLES) {
        let facts: Vec<Fact> = chunk
            .iter()
            .map(|&i| Fact {
                s: entries[i].s.clone(),
                p: entries[i].p.clone(),
                o: entries[i].o.clone(),
                g: entries[i].graph.clone(),
            })
            .collect();
        let mut status = fact_statuses(r, &facts, &agent).map_err(|e| ctx.engine(e))?;
        mark_proposed(host, ds, &facts, &mut status, r.deadline, ctx)?;
        for (&i, s) in chunk.iter().zip(status) {
            entries[i].review = Some(s.as_str());
        }
    }
    Ok(())
}

/// The entry of a claim occurrence, `None` for one that states a vector.
fn claim_entry(c: RecordedClaim) -> Option<Entry> {
    let Triple {
        subject,
        predicate,
        object,
    } = c.proposition;
    if is_vector(&object) {
        return None;
    }
    let (source, published, by, validity) = match c.source {
        Some(s) => (s.source, s.published, s.by, s.validity),
        None => (None, None, None, None),
    };
    Some(Entry {
        claim: true,
        record: c.claim.into(),
        s: subject.into(),
        p: predicate,
        o: object,
        graph: c.graph,
        recorded: c.recorded.map(Term::Literal),
        state: if c.withdrawn.is_some() {
            "withdrawn"
        } else {
            "claimed"
        },
        ended: c.withdrawn.flatten().map(Term::Literal),
        review: None,
        replaced_by: Vec::new(),
        source: source.map(Term::NamedNode),
        by: by.map(Term::NamedNode),
        published: published.map(Term::Literal),
        // as the proposal writes them
        kind: Some(match c.kind {
            ClaimKind::Reported => "reported",
            ClaimKind::Observation => "observation",
            ClaimKind::Hypothesis => "hypothesis",
            ClaimKind::Preference => "preference",
        }),
        polarity: Some(match c.polarity {
            Polarity::Positive => "positive",
            Polarity::Negative => "negative",
            Polarity::Uncertain => "uncertain",
        }),
        validity,
        verdict: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Dataset;
    use crate::agent_memory::Operation;

    const SEED: &str = r#"
        PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
        PREFIX prov: <http://www.w3.org/ns/prov#>
        PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
        INSERT DATA {
            GRAPH <urn:s1> {
                <urn:r1> rdf:reifies <<( <urn:ana> <urn:team> <urn:search> )>> ;
                    prov:generatedAtTime "2026-01-01T00:00:00Z"^^xsd:dateTime ;
                    prov:invalidatedAtTime "2026-03-01T00:00:00Z"^^xsd:dateTime ;
                    prov:wasInvalidatedBy <urn:a2> ;
                    prov:wasDerivedFrom <urn:doc:1> .
                <urn:r3> rdf:reifies <<( <urn:ana> <urn:title> "Lead" )>> ;
                    prov:generatedAtTime "2026-02-01T00:00:00Z"^^xsd:dateTime ;
                    prov:invalidatedAtTime "2026-02-02T00:00:00Z"^^xsd:dateTime ;
                    prov:wasInvalidatedBy <urn:a3> .
            }
            GRAPH <urn:s2> {
                <urn:ana> <urn:team> <urn:pay> .
                <urn:pay> <urn:lead> <urn:ana> .
                <urn:r2> rdf:reifies <<( <urn:ana> <urn:team> <urn:pay> )>> ;
                    prov:generatedAtTime "2026-03-01T00:00:00Z"^^xsd:dateTime ;
                    prov:wasRevisionOf <urn:r1> ;
                    prov:wasGeneratedBy <urn:a2> .
                <urn:a2> prov:wasAssociatedWith <urn:agent> .
                <urn:r4> rdf:reifies <<( <urn:pay> <urn:lead> <urn:ana> )>> ;
                    prov:generatedAtTime "2026-04-01T00:00:00Z"^^xsd:dateTime .
                <urn:ana> <urn:plain> "no reifier" .
            }
        }"#;

    fn run(ds: &Dataset, args: Value) -> Result<Value, Error> {
        Operation::Timeline.run_value(ds, &args, &Control::none())
    }

    fn records(out: &Value) -> Vec<(&str, &str)> {
        out["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| (e["record"].as_str().unwrap(), e["state"].as_str().unwrap()))
            .collect()
    }

    fn seeded() -> Dataset {
        let ds = Dataset::memory();
        ds.update(SEED).unwrap();
        ds
    }

    #[test]
    fn lists_live_replaced_and_retracted_facts_in_recorded_order() {
        let ds = seeded();
        let out = run(&ds, json!({"entity": "urn:ana"})).unwrap();
        assert_eq!(
            records(&out),
            [
                ("<urn:r1>", "superseded"),
                ("<urn:r3>", "retracted"),
                ("<urn:r2>", "asserted"),
                ("<urn:r4>", "asserted"),
            ],
            "{out:#}"
        );
        assert_eq!(out["claims"], false);
        assert_eq!(out["truncated"], false);
        let first = &out["entries"][0];
        assert_eq!(first["recordedAt"], "2026-01-01T00:00:00Z");
        assert_eq!(first["endedAt"], "2026-03-01T00:00:00Z");
        assert_eq!(first["replacedBy"], json!(["<urn:r2>"]));
        assert_eq!(first["source"], "<urn:doc:1>");
        assert_eq!(out["entries"][2]["by"], "<urn:agent>");
        // a fact states no valid time, and recorded time never stands in for it
        assert!(first.get("valid").is_none());
        assert!(first.get("verdict").is_none());
    }

    #[test]
    fn filters_and_bounds_keep_the_newest() {
        let ds = seeded();
        let live = run(
            &ds,
            json!({"entity": "<urn:ana>", "includeSuperseded": false}),
        )
        .unwrap();
        assert_eq!(
            records(&live),
            [("<urn:r2>", "asserted"), ("<urn:r4>", "asserted")]
        );
        let team = run(
            &ds,
            json!({"entity": "urn:ana", "predicates": ["urn:team"], "graphs": ["urn:s1"]}),
        )
        .unwrap();
        assert_eq!(records(&team), [("<urn:r1>", "superseded")]);
        let last = run(&ds, json!({"entity": "urn:ana", "limit": 1})).unwrap();
        assert_eq!(records(&last), [("<urn:r4>", "asserted")]);
        assert_eq!(last["truncated"], true);
        let none = run(&ds, json!({"entity": "urn:nobody"})).unwrap();
        assert_eq!(none["entries"], json!([]));
    }

    #[test]
    fn a_fact_without_a_validity_record_is_unknown_and_never_outside() {
        let ds = seeded();
        // years before anything was recorded
        let out = run(
            &ds,
            json!({"entity": "urn:ana", "validAt": "1990-01-01T00:00:00Z"}),
        )
        .unwrap();
        assert_eq!(out["entries"].as_array().unwrap().len(), 4);
        assert!(
            out["entries"]
                .as_array()
                .unwrap()
                .iter()
                .all(|e| e["verdict"] == "unknown")
        );
        let sure = run(
            &ds,
            json!({"entity": "urn:ana", "validAt": "2026-03-05T00:00:00Z", "verdicts": ["definite"]}),
        )
        .unwrap();
        assert_eq!(sure["entries"], json!([]));
    }

    #[test]
    fn reads_the_recorded_state_and_the_branch_named() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(SEED).unwrap();
        let then = ds.store().head_commit().seq;
        ds.create_branch("scratch", &Default::default()).unwrap();
        ds.branch("scratch")
            .unwrap()
            .update("DELETE WHERE { GRAPH <urn:s2> { <urn:r4> ?p ?o } }")
            .unwrap();
        ds.update("DELETE WHERE { GRAPH <urn:s2> { <urn:r2> ?p ?o } }")
            .unwrap();
        let ids = |args: Value| -> Vec<String> {
            records(&run(&ds, args).unwrap())
                .iter()
                .map(|r| r.0.to_string())
                .collect()
        };
        assert_eq!(
            ids(json!({"entity": "urn:ana"})),
            ["<urn:r1>", "<urn:r3>", "<urn:r4>"]
        );
        assert_eq!(ids(json!({"entity": "urn:ana", "atCommit": then})).len(), 4);
        assert_eq!(
            ids(json!({"entity": "urn:ana", "branch": "scratch"})),
            ["<urn:r1>", "<urn:r3>", "<urn:r2>"]
        );
    }

    /// Every matching record is ranked, so the newest one is kept however many older ones
    /// the store reads before it.
    #[test]
    fn the_newest_facts_are_kept_whatever_the_number_of_records() {
        let ds = seeded();
        let mut data = String::new();
        for i in 0..6000 {
            // the record read first and the one read last are both newer than the rest
            let year = if i == 0 || i == 5999 { 2040 } else { 2030 };
            data.push_str(&format!(
                "<urn:many:{i:04}> <{RDF_REIFIES}> <<( <urn:ana> <urn:n> {i} )>> ; \
                 <{PROV}generatedAtTime> \"{year}-01-01T00:{:02}:{:02}Z\"^^<{XSD_DATE_TIME}> .\n",
                i / 60 % 60,
                i % 60,
            ));
        }
        ds.update(&format!("INSERT DATA {{ GRAPH <urn:s3> {{ {data} }} }}"))
            .unwrap();
        for order in ["recorded", "valid"] {
            let out = run(
                &ds,
                json!({"entity": "urn:ana", "limit": 3, "order": order}),
            )
            .unwrap();
            assert_eq!(
                records(&out),
                [
                    ("<urn:many:3599>", "unasserted"),
                    ("<urn:many:0000>", "unasserted"),
                    ("<urn:many:5999>", "unasserted"),
                ],
                "{out:#}"
            );
            assert_eq!(out["truncated"], true);
        }
        let live = run(
            &ds,
            json!({"entity": "urn:ana", "limit": 3, "includeSuperseded": false}),
        )
        .unwrap();
        assert_eq!(
            records(&live),
            [("<urn:r2>", "asserted"), ("<urn:r4>", "asserted")]
        );
        assert_eq!(live["truncated"], false);
    }

    #[test]
    fn repeated_and_unusable_values_of_a_record_make_one_entry() {
        let ds = Dataset::memory();
        ds.update(&format!(
            "INSERT DATA {{ GRAPH <urn:s> {{ \
             <urn:r1> <{RDF_REIFIES}> <<( <urn:ana> <urn:p> <urn:ana> )>> ; \
                <{PROV}generatedAtTime> \"2026-01-01T00:00:00Z\"^^<{XSD_DATE_TIME}>, \
                    \"2026-02-01T00:00:00Z\"^^<{XSD_DATE_TIME}> ; \
                <{PROV}wasDerivedFrom> <urn:doc:2>, <urn:doc:1> . \
             <urn:r2> <{RDF_REIFIES}> <<( <urn:ana> <urn:p> 1 )>> ; \
                <{PROV}generatedAtTime> \"2030-01-01T00:00:00\"^^<{XSD_DATE_TIME}> . \
             <urn:r3> <{RDF_REIFIES}> <<( <urn:ana> <urn:p> 2 )>> . \
             <urn:r4> <{RDF_REIFIES}> <<( <urn:ana> <urn:p> \"[1]\"^^<{}> )>> ; \
                <{PROV}generatedAtTime> \"2030-01-01T00:00:00Z\"^^<{XSD_DATE_TIME}> }} }}",
            crate::vector::DATATYPE,
        ))
        .unwrap();
        let out = run(&ds, json!({"entity": "urn:ana"})).unwrap();
        // a time without a timezone is shown, and it ranks as no time
        assert_eq!(
            records(&out),
            [("<urn:r2>", "unasserted"), ("<urn:r1>", "unasserted")],
            "{out:#}"
        );
        let entries = out["entries"].as_array().unwrap();
        assert!(entries[0]["recordedAt"].is_string(), "{out:#}");
        assert_eq!(entries[1]["recordedAt"], "2026-02-01T00:00:00Z");
        assert_eq!(entries[1]["source"], "<urn:doc:1>");
    }

    /// A limit keeps the last entries of the whole timeline, for times closer together than
    /// a millisecond and for equal times too.
    #[test]
    fn a_limit_keeps_the_end_of_the_whole_timeline() {
        let ds = Dataset::memory();
        let mut data = String::new();
        for (record, time, o) in [
            ("urn:r:9", "2026-01-01T00:00:00Z", "1"),
            ("urn:r:5", "2026-01-01T00:00:00.0009Z", "1"),
            ("urn:r:8", "2026-01-01T00:00:00.0001Z", "1"),
            (
                "urn:r:1",
                "2026-01-01T02:00:00.000900000000000001+02:00",
                "1",
            ),
            ("urn:r:7", "2026-01-01T00:00:00.001Z", "1"),
            ("urn:r:6", "2025-12-31T23:59:59.9999Z", "1"),
            // equal instants, spelled in two ways, and names that extend each other
            ("urn:r", "2026-02-01T00:00:00Z", "1"),
            ("urn:r/x", "2026-02-01T00:00:00Z", "1"),
            ("urn:r!x", "2026-02-01T01:00:00+01:00", "1"),
            // one record of two facts, whose objects order by value and by text apart
            ("urn:two", "2026-03-01T00:00:00Z", "10"),
            ("urn:two", "2026-03-01T00:00:00Z", "9"),
            ("urn:two", "2026-03-01T00:00:00Z", "09"),
            // no instants
            ("urn:none", "2027-01-01T00:00:00", "1"),
            ("urn:none/x", "2027-01-01T00:00:00", "1"),
        ] {
            data.push_str(&format!(
                "<{record}> <{RDF_REIFIES}> <<( <urn:ana> <urn:p> \"{o}\"^^<http://www.w3.org/2001/XMLSchema#integer> )>> ; \
                 <{PROV}generatedAtTime> \"{time}\"^^<{XSD_DATE_TIME}> .\n"
            ));
        }
        ds.update(&format!("INSERT DATA {{ GRAPH <urn:s> {{ {data} }} }}"))
            .unwrap();
        for order in ["recorded", "valid"] {
            let all = run(&ds, json!({"entity": "urn:ana", "order": order})).unwrap();
            let all = all["entries"].as_array().unwrap();
            assert_eq!(all.len(), 14);
            let at = |r: &str| all.iter().position(|e| e["record"] == r).unwrap();
            let expected = [
                "<urn:r:6>",
                "<urn:r:9>",
                "<urn:r:8>",
                "<urn:r:5>",
                "<urn:r:1>",
            ];
            assert!(expected.windows(2).all(|w| at(w[0]) < at(w[1])), "{all:#?}");
            assert!(at("<urn:r:1>") < at("<urn:r:7>"), "{all:#?}");
            for limit in 1..=all.len() {
                let cut = run(
                    &ds,
                    json!({"entity": "urn:ana", "limit": limit, "order": order}),
                )
                .unwrap();
                assert_eq!(
                    cut["entries"].as_array().unwrap(),
                    &all[all.len() - limit..],
                    "{order} {limit}"
                );
                assert_eq!(cut["truncated"], limit < all.len());
            }
        }
    }

    fn claim(i: i64) -> Entry {
        Entry {
            claim: true,
            record: iri(&format!("urn:c:{i}")).into(),
            s: iri("urn:s").into(),
            p: iri("urn:p"),
            o: iri("urn:o").into(),
            graph: iri("urn:g"),
            recorded: Some(
                Literal::new_typed_literal(
                    format!("2026-01-01T00:00:{:02}Z", i % 60),
                    iri(XSD_DATE_TIME),
                )
                .into(),
            ),
            ended: None,
            state: "claimed",
            review: None,
            replaced_by: Vec::new(),
            source: None,
            by: None,
            published: None,
            kind: None,
            polarity: None,
            validity: None,
            verdict: None,
        }
    }

    /// Every part of a claim that a writer can make long counts toward the buffer.
    #[test]
    fn a_buffer_counts_every_long_part_of_a_claim() {
        use sparkles_core::evidence::NormalizationStatus;
        // many claims, none of them large alone, that share a long predicate
        let long = iri(&format!("urn:{}", "p".repeat(256 << 10)));
        let mut newest = Newest::new(500, Order::Recorded);
        let refused = (0..300).find_map(|i| {
            let mut e = claim(i);
            e.p = long.clone();
            newest.push(e).err()
        });
        assert!(
            matches!(
                refused,
                Some(Error::BudgetExceeded(Budget {
                    kind: BudgetKind::Memory,
                    ..
                }))
            ),
            "{refused:?}"
        );

        const LONG: usize = 1 << 20;
        let text = || "a".repeat(LONG);
        let name = || iri(&format!("urn:{}", "a".repeat(LONG)));
        let typed = || Literal::new_typed_literal("x", name());
        let instant = || Literal::new_typed_literal("2026-01-01T00:00:00Z", iri(XSD_DATE_TIME));
        let valid = |change: &dyn Fn(&mut ValidityInput)| {
            let mut v = ValidityInput {
                start: BoundaryInput::Unknown { source_value: None },
                end: BoundaryInput::Unbounded { source_value: None },
                normalization: NormalizationInput {
                    status: NormalizationStatus::Normalized,
                    method: iri("urn:m"),
                    method_version: "1".into(),
                    calendar: iri("urn:c"),
                    timezone_policy: None,
                    tzdb_version: None,
                    fold_choice: None,
                },
            };
            change(&mut v);
            Some(v)
        };
        let known = |earliest, latest, precision, source_value| BoundaryInput::Known {
            earliest,
            latest,
            precision,
            source_value,
        };
        type Change<'a> = (&'a str, &'a dyn Fn(&mut Entry));
        let changes: [Change<'_>; 24] = [
            ("record", &|e| e.record = name().into()),
            ("s", &|e| e.s = name().into()),
            ("p", &|e| e.p = name()),
            ("o", &|e| e.o = name().into()),
            ("graph", &|e| e.graph = name()),
            ("value", &|e| {
                e.o = Literal::new_simple_literal(text()).into()
            }),
            ("datatype", &|e| e.o = typed().into()),
            ("language", &|e| {
                e.o = Literal::new_language_tagged_literal_unchecked("x", text()).into()
            }),
            ("triple", &|e| {
                e.o = Triple::new(iri("urn:s"), iri("urn:p"), typed()).into()
            }),
            ("recorded", &|e| e.recorded = Some(typed().into())),
            ("ended", &|e| e.ended = Some(typed().into())),
            ("published", &|e| e.published = Some(typed().into())),
            ("source", &|e| e.source = Some(name().into())),
            ("by", &|e| e.by = Some(name().into())),
            ("replaced by", &|e| e.replaced_by = vec![name().into()]),
            ("earliest", &|e| {
                e.validity =
                    valid(&|v| v.start = known(typed(), instant(), iri("urn:i"), String::new()))
            }),
            ("latest", &|e| {
                e.validity =
                    valid(&|v| v.start = known(instant(), typed(), iri("urn:i"), String::new()))
            }),
            ("precision", &|e| {
                e.validity = valid(&|v| v.end = known(instant(), instant(), name(), String::new()))
            }),
            ("source value", &|e| {
                e.validity = valid(&|v| {
                    v.end = BoundaryInput::Unknown {
                        source_value: Some(text()),
                    }
                })
            }),
            ("method", &|e| {
                e.validity = valid(&|v| v.normalization.method = name())
            }),
            ("method version", &|e| {
                e.validity = valid(&|v| v.normalization.method_version = text())
            }),
            ("calendar", &|e| {
                e.validity = valid(&|v| v.normalization.calendar = name())
            }),
            ("timezone policy", &|e| {
                e.validity = valid(&|v| v.normalization.timezone_policy = Some(text()))
            }),
            ("tzdb version", &|e| {
                e.validity = valid(&|v| v.normalization.tzdb_version = Some(text()))
            }),
        ];
        for (part, change) in changes {
            let mut e = claim(1);
            change(&mut e);
            assert!(weight(&e) >= LONG, "{part}");
        }
    }

    #[test]
    fn a_buffer_keeps_the_newest_whatever_order_they_come_in() {
        for step in [1, 7, 59] {
            let mut newest = Newest::new(2, Order::Recorded);
            for i in 0..60 {
                newest.push(claim(i * step % 60)).unwrap();
                assert!(newest.kept.len() < 4);
            }
            let (kept, cut) = newest.finish();
            let kept: Vec<String> = kept.iter().map(|e| e.record.to_string()).collect();
            assert_eq!(kept, ["<urn:c:58>", "<urn:c:59>"], "{step}");
            assert!(cut);
        }
        let mut large = Newest::new(2, Order::Recorded);
        let mut e = claim(1);
        e.o = Literal::new_simple_literal("a".repeat(KEPT_BYTES + 1)).into();
        assert!(matches!(large.push(e), Err(Error::BudgetExceeded(_))));
    }

    #[test]
    fn refuses_arguments_that_say_nothing() {
        let ds = seeded();
        for bad in [
            json!({}),
            json!({"entity": "not an iri"}),
            json!({"entity": "urn:ana", "validAt": "2026-05-01"}),
            json!({"entity": "urn:ana", "verdicts": ["definite"]}),
            json!({"entity": "urn:ana", "validAt": "2026-05-01T00:00:00Z", "verdicts": []}),
            json!({"entity": "urn:ana", "validAt": "2026-05-01T00:00:00Z",
                "validBetween": ["2026-05-01T00:00:00Z", "2026-06-01T00:00:00Z"]}),
            json!({"entity": "urn:ana", "validBetween": ["2026-06-01T00:00:00Z", "2026-05-01T00:00:00Z"]}),
            json!({"entity": "urn:ana", "limit": 0}),
            json!({"entity": "urn:ana", "limit": 501}),
            json!({"entity": "urn:ana", "order": "newest"}),
            json!({"entity": "urn:ana", "surprise": true}),
        ] {
            assert!(run(&ds, bad.clone()).is_err(), "{bad}");
        }
    }
}

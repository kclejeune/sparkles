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
//! occurrences of the protected proposal graphs of the dataset's evidence settings. Every
//! query runs over the caller's view. A claim's source, its publication time and its
//! validity show only when the caller also reads the source revision it derives from.

use super::error::{ErrorContext, ToolError};
use super::host::{MemoryHost, Outcome};
use super::reader::{
    DEFAULT_GRAPH, PROV, RDF_REIFIES, RDF_TYPE, Reader, bounded, dataset_prefixes, evidence_bytes,
    graphs_arg, iri, iri_arg, is_vector, parse, values_iris,
};
use super::recall::{Fact, STATUS_TRIPLES, fact_statuses, mark_proposed, plain, time_char};
use super::render::{Prefixes, Terms};
use crate::Dataset;
use crate::access::contract::{
    TemporalVerdict, ValidTimeSelection, evaluate_validity, parse_rfc3339_ms,
};
use crate::error::Error;
use crate::managed::OwnerKind;
use oxrdf::{Literal, NamedNode, Term};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sparkles_core::evidence::{
    BoundaryInput, NormalizationInput, NormalizationStatus, ValidityInput,
};
use std::collections::{HashMap, HashSet};

const EV: &str = "urn:x-sparkles:evidence:";
const VT: &str = "urn:x-sparkles:valid-time:";
/// Rows one query of the call reads at most. A query that fills it marks the timeline
/// truncated.
const ROWS: usize = 5000;
/// Terms in one `VALUES` block.
const CHUNK: usize = 200;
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
    kind: Option<String>,
    polarity: Option<String>,
    validity: Option<ValidityInput>,
    verdict: Option<TemporalVerdict>,
}

/// The time of an `xsd:dateTime` term, in Unix milliseconds.
fn millis(t: Option<&Term>) -> Option<i64> {
    match t {
        Some(Term::Literal(l)) => parse_rfc3339_ms(l.value()),
        _ => None,
    }
}

impl Entry {
    /// The entry's place in `order`, `None` when that time is not known.
    fn key(&self, order: Order) -> Option<i64> {
        match order {
            Order::Recorded => millis(self.recorded.as_ref()),
            Order::Valid => match &self.validity.as_ref()?.start {
                BoundaryInput::Known { earliest, .. } => parse_rfc3339_ms(earliest.value()),
                BoundaryInput::Unbounded { .. } => Some(i64::MIN),
                BoundaryInput::Unknown { .. } => None,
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
                j[name] = v.clone().into();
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

/// The graphs of one evidence role that the caller reads, each with the nonce that
/// protects it. A record belongs to the profile only when it carries the nonce of its
/// graph, so a triple written while a graph was unprotected is never read as a claim.
#[derive(Default)]
struct Roles {
    sources: Vec<(String, String)>,
    proposals: Vec<(String, String)>,
    /// every configured proposal graph, whose reifiers are claims and not memory facts
    all_proposals: Vec<String>,
}

impl Roles {
    fn read(main: &Dataset, r: &Reader) -> Result<Roles, Error> {
        let settings = crate::evidence::settings(main)?.settings;
        if !settings.enabled {
            return Ok(Roles::default());
        }
        let owner = main
            .store()
            .managed_snapshot()?
            .and_then(|mut s| s.graphs.owners.remove(&OwnerKind::Evidence));
        let role = |graphs: &[String]| -> Vec<(String, String)> {
            graphs
                .iter()
                .filter(|g| {
                    r.opts
                        .graphs
                        .as_ref()
                        .is_none_or(|a| a.readable(Some(&Term::NamedNode(iri(g)))))
                })
                .filter_map(|g| {
                    let nonce = owner.as_ref()?.protections.get(g)?;
                    Some((g.clone(), nonce.to_string()))
                })
                .collect()
        };
        Ok(Roles {
            sources: role(&settings.source_records),
            proposals: role(&settings.proposals),
            all_proposals: settings.proposals.clone(),
        })
    }
}

/// `VALUES (?g ?nonce) { … }` of protected graphs.
fn protected(graphs: &[(String, String)]) -> String {
    let rows: Vec<String> = graphs
        .iter()
        .map(|(g, n)| format!("({} {})", iri(g), Literal::new_simple_literal(n)))
        .collect();
    format!("VALUES (?g ?nonce) {{ {} }}", rows.join(" "))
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
    let r = host.reader(&ds, a.at_commit, a.at.as_ref(), Some(false), deadline, &ctx)?;
    let eng = |e| ctx.engine(e);
    let mut roles = Roles::read(mds.main_dataset(), &r).map_err(eng)?;
    if !graphs.is_empty() {
        roles
            .proposals
            .retain(|(g, _)| graphs.iter().any(|x| x.as_str() == g));
    }

    let mut truncated = false;
    let mut entries =
        facts(&r, &entity, &predicates, &graphs, &roles, &mut truncated).map_err(eng)?;
    review(host, &ds, &r, &mut entries, &ctx)?;
    if !roles.proposals.is_empty() {
        entries.extend(claims(&r, &entity, &predicates, &roles, &mut truncated).map_err(eng)?);
    }
    if a.include_superseded == Some(false) {
        entries.retain(|e| matches!(e.state, "asserted" | "claimed"));
    }
    if selection != ValidTimeSelection::Any {
        for e in &mut entries {
            e.verdict = evaluate_validity(e.validity.as_ref(), &selection).map_err(eng)?;
        }
        entries.retain(|e| e.verdict.is_some_and(|v| verdicts.contains(&v)));
    }
    // Entries without a time in the chosen order come first, so that the bound keeps
    // the newest ones.
    let order = a.order.unwrap_or(Order::Recorded);
    entries.sort_by_cached_key(|e| {
        (
            e.key(order),
            e.key(Order::Recorded),
            e.claim,
            e.record.to_string(),
            e.graph.as_str().to_string(),
        )
    });
    let total = entries.len();
    if total > limit {
        entries.drain(..total - limit);
        truncated = true;
    }
    let mut terms = Terms::new(&prefixes, LITERAL_CHARS);
    let mut value = json!({
        "dataset": mds.name,
        "commit": r.commit(),
        "entity": terms.iri(entity.as_str()),
        "claims": !roles.proposals.is_empty(),
        "truncated": truncated,
    });
    value["entries"] = entries.iter().map(|e| e.json(&mut terms)).collect();
    value["prefixes"] = json!(terms.used());
    evidence_bytes(&value, host.max_bytes(), &ctx)?;
    Ok(Outcome::Structured(value))
}

/// The recorded facts of agent memory about `e`: the reifiers with a recorded time.
fn facts(
    r: &Reader,
    e: &NamedNode,
    predicates: &[NamedNode],
    graphs: &[NamedNode],
    roles: &Roles,
    truncated: &mut bool,
) -> Result<Vec<Entry>, Error> {
    let not_claims = if roles.all_proposals.is_empty() {
        String::new()
    } else {
        let g: Vec<String> = roles
            .all_proposals
            .iter()
            .map(|g| iri(g).to_string())
            .collect();
        format!(" FILTER(?g NOT IN ({}))", g.join(", "))
    };
    let q = format!(
        "SELECT ?r ?s ?p ?o ?g ?at ?inv ?x ?src ?by ?live WHERE {{ {}{not_claims} }} LIMIT {ROWS}",
        r.quads(
            &format!(
                "{} \
                 OPTIONAL {{ ?r <{PROV}generatedAtTime> ?at }} \
                 OPTIONAL {{ ?r <{PROV}invalidatedAtTime> ?inv }} \
                 OPTIONAL {{ ?r <{PROV}wasInvalidatedBy> ?x }} \
                 OPTIONAL {{ ?r <{PROV}wasDerivedFrom> ?src }} \
                 OPTIONAL {{ ?r <{PROV}wasGeneratedBy>/<{PROV}wasAssociatedWith> ?by }} \
                 BIND(EXISTS {{ ?s ?p ?o }} AS ?live)",
                about(e, predicates)
            ),
            graphs
        )
    );
    let rows = read(r, &q, truncated)?;
    let mut out: Vec<Entry> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for row in rows {
        let [
            Some(record),
            Some(s),
            Some(Term::NamedNode(p)),
            Some(o),
            Some(Term::NamedNode(g)),
            at,
            inv,
            x,
            src,
            by,
            live,
        ] = row.as_slice()
        else {
            continue;
        };
        if is_vector(o) || (at.is_none() && inv.is_none()) {
            continue;
        }
        let key = format!("{record} {g} {s} {p} {o}");
        if let Some(&i) = index.get(&key) {
            // A fact may have several sources. The least one stands for them, so the
            // answer does not depend on the row order.
            if let Some(src) = src
                && out[i]
                    .source
                    .as_ref()
                    .is_none_or(|old| src.to_string() < old.to_string())
            {
                out[i].source = Some(src.clone());
            }
            continue;
        }
        let live = matches!(live, Some(Term::Literal(l)) if l.value() == "true");
        index.insert(key, out.len());
        out.push(Entry {
            claim: false,
            record: record.clone(),
            s: s.clone(),
            p: p.clone(),
            o: o.clone(),
            graph: g.clone(),
            recorded: at.clone(),
            ended: inv.clone(),
            state: match (x.is_some() || inv.is_some(), live) {
                (true, _) => "retracted",
                (false, true) => "asserted",
                (false, false) => "unasserted",
            },
            review: None,
            replaced_by: Vec::new(),
            source: src.clone(),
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
            "SELECT DISTINCT ?r ?new WHERE {{ {} {} }} LIMIT {ROWS}",
            values_iris("r", chunk),
            r.quads(&format!("?new <{PROV}wasRevisionOf> ?r"), &[]),
        );
        for row in read(r, &q, truncated)? {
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

/// A source revision the caller reads.
#[derive(Default, Clone)]
struct Revision {
    source: Option<Term>,
    published: Option<Term>,
}

/// The claim occurrences about `e` in the protected proposal graphs.
fn claims(
    r: &Reader,
    e: &NamedNode,
    predicates: &[NamedNode],
    roles: &Roles,
    truncated: &mut bool,
) -> Result<Vec<Entry>, Error> {
    let q = format!(
        "SELECT ?r ?s ?p ?o ?g ?kind ?polarity ?by ?rev ?interval ?at WHERE {{ {} GRAPH ?g {{ {} \
         ?r <{RDF_TYPE}> <{EV}Claim> ; <{EV}graphProtection> ?nonce . \
         OPTIONAL {{ ?r <{EV}claimKind> ?kind }} \
         OPTIONAL {{ ?r <{EV}polarity> ?polarity }} \
         OPTIONAL {{ ?r <{PROV}wasAttributedTo> ?by }} \
         OPTIONAL {{ ?r <{PROV}wasDerivedFrom> ?rev }} \
         OPTIONAL {{ ?r <{VT}validDuring> ?interval }} \
         OPTIONAL {{ ?r <{PROV}wasGeneratedBy>/<{PROV}endedAtTime> ?at }} \
         }} }} LIMIT {ROWS}",
        protected(&roles.proposals),
        about(e, predicates),
    );
    let rows = read(r, &q, truncated)?;
    let mut out: Vec<Entry> = Vec::new();
    let mut revision_of: Vec<Option<NamedNode>> = Vec::new();
    let mut interval_of: Vec<Option<NamedNode>> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let named = |t: &Option<Term>| match t {
        Some(Term::NamedNode(n)) => Some(n.clone()),
        _ => None,
    };
    // `Reported` is shown as `reported`, as the proposal writes it
    let local = |t: &Option<Term>| {
        named(t).and_then(|n| n.as_str().strip_prefix(EV).map(str::to_lowercase))
    };
    for row in rows {
        let [
            Some(record @ Term::NamedNode(_)),
            Some(s),
            Some(Term::NamedNode(p)),
            Some(o),
            Some(Term::NamedNode(g)),
            kind,
            polarity,
            by,
            revision,
            interval,
            at,
        ] = row.as_slice()
        else {
            continue;
        };
        if is_vector(o) || !seen.insert(format!("{record} {g}")) {
            continue;
        }
        revision_of.push(named(revision));
        interval_of.push(named(interval));
        out.push(Entry {
            claim: true,
            record: record.clone(),
            s: s.clone(),
            p: p.clone(),
            o: o.clone(),
            graph: g.clone(),
            recorded: at.clone(),
            ended: None,
            state: "claimed",
            review: None,
            replaced_by: Vec::new(),
            source: None,
            by: by.clone(),
            published: None,
            kind: local(kind),
            polarity: local(polarity),
            validity: None,
            verdict: None,
        });
    }
    let distinct = |of: &[Option<NamedNode>]| -> Vec<NamedNode> {
        let mut seen = HashSet::new();
        of.iter()
            .flatten()
            .filter(|n| seen.insert(n.as_str().to_string()))
            .cloned()
            .collect()
    };
    let revisions = revisions(r, &distinct(&revision_of), roles, truncated)?;
    let intervals = validity(r, &distinct(&interval_of), roles, truncated)?;
    let withdrawn = withdrawals(r, &out, roles, truncated)?;
    for (i, e) in out.iter_mut().enumerate() {
        if let Some(t) = withdrawn.get(&e.record.to_string()) {
            e.state = "withdrawn";
            e.ended = t.clone();
        }
        // Without its source revision a claim keeps its proposition and nothing that
        // the hidden source says about it.
        let Some(revision) = revision_of[i]
            .as_ref()
            .and_then(|n| revisions.get(n.as_str()))
        else {
            // the author is often the source itself
            e.by = None;
            continue;
        };
        e.source = revision.source.clone();
        e.published = revision.published.clone();
        e.validity = interval_of[i]
            .as_ref()
            .and_then(|n| intervals.get(&(n.as_str().to_string(), e.graph.as_str().to_string())))
            .cloned();
    }
    Ok(out)
}

/// The rows of one bounded query, noting whether it was cut.
fn read(r: &Reader, q: &str, truncated: &mut bool) -> Result<Vec<Vec<Option<Term>>>, Error> {
    let rows = r.rows(q, Vec::new())?;
    *truncated |= rows.len() >= ROWS;
    Ok(rows)
}

/// The revisions among `named` that the caller reads with their availability receipt.
fn revisions(
    r: &Reader,
    named: &[NamedNode],
    roles: &Roles,
    truncated: &mut bool,
) -> Result<HashMap<String, Revision>, Error> {
    let mut out = HashMap::new();
    if roles.sources.is_empty() {
        return Ok(out);
    }
    for chunk in named.chunks(CHUNK) {
        let q = format!(
            "SELECT ?r ?source ?published WHERE {{ {} {} GRAPH ?g {{ \
             ?r <{RDF_TYPE}> <{EV}SourceRevision> ; <{EV}graphProtection> ?nonce ; \
             <{EV}availabilityReceipt> ?op ; <{EV}firstAvailableAt> ?at . ?op <{PROV}endedAtTime> ?at . \
             OPTIONAL {{ ?r <{PROV}specializationOf> ?source }} \
             OPTIONAL {{ ?r <{EV}publishedAt> ?published }} }} }} LIMIT {ROWS}",
            values_iris("r", chunk),
            protected(&roles.sources),
        );
        for row in read(r, &q, truncated)? {
            if let [Some(Term::NamedNode(n)), source, published] = row.as_slice() {
                out.entry(n.as_str().to_string()).or_insert(Revision {
                    source: source.clone(),
                    published: published.clone(),
                });
            }
        }
    }
    Ok(out)
}

/// The withdrawn claims of `entries` with the time of their withdrawal.
fn withdrawals(
    r: &Reader,
    entries: &[Entry],
    roles: &Roles,
    truncated: &mut bool,
) -> Result<HashMap<String, Option<Term>>, Error> {
    let mut out: HashMap<String, Option<Term>> = HashMap::new();
    // a withdrawal is recorded in the graph of its claim
    let named: Vec<NamedNode> = entries
        .iter()
        .filter_map(|e| match &e.record {
            Term::NamedNode(n) => Some(n.clone()),
            _ => None,
        })
        .collect();
    for chunk in named.chunks(CHUNK) {
        let q = format!(
            "SELECT ?r ?at WHERE {{ {} {} GRAPH ?g {{ \
             ?w <{EV}withdraws> ?r ; <{RDF_TYPE}> <{EV}Withdrawal> ; <{EV}graphProtection> ?nonce . \
             OPTIONAL {{ ?w <{PROV}invalidatedAtTime> ?at }} }} }} LIMIT {ROWS}",
            values_iris("r", chunk),
            protected(&roles.proposals),
        );
        for row in read(r, &q, truncated)? {
            if let [Some(claim), at] = row.as_slice() {
                let e = out.entry(claim.to_string()).or_insert_with(|| at.clone());
                // the first withdrawal ends the claim
                if let (Some(new), old) = (millis(at.as_ref()), millis(e.as_ref()))
                    && old.is_none_or(|old| new < old)
                {
                    *e = at.clone();
                }
            }
        }
    }
    Ok(out)
}

/// The C27 validity records named `named`, by interval and graph. An interval whose
/// visible records are incomplete or conflict is left out, which reads as unknown.
fn validity(
    r: &Reader,
    named: &[NamedNode],
    roles: &Roles,
    truncated: &mut bool,
) -> Result<HashMap<(String, String), ValidityInput>, Error> {
    let mut out: HashMap<(String, String), Option<ValidityInput>> = HashMap::new();
    let boundary = |v: &str| {
        format!(
            "?{v} <{VT}kind> ?{v}k . OPTIONAL {{ ?{v} <{VT}earliest> ?{v}e }} \
             OPTIONAL {{ ?{v} <{VT}latest> ?{v}l }} OPTIONAL {{ ?{v} <{VT}precision> ?{v}p }} \
             OPTIONAL {{ ?{v} <{VT}sourceValue> ?{v}s }}"
        )
    };
    for chunk in named.chunks(CHUNK) {
        let q = format!(
            "SELECT ?i ?g ?status ?method ?version ?calendar ?ak ?ae ?al ?ap ?as ?bk ?be ?bl ?bp ?bs WHERE {{ \
             {} {} GRAPH ?g {{ ?i <{VT}start> ?a ; <{VT}end> ?b ; <{VT}normalization> ?n . \
             ?n <{VT}status> ?status ; <{VT}method> ?method ; <{VT}methodVersion> ?version ; <{VT}calendar> ?calendar . \
             {} {} }} }} LIMIT {ROWS}",
            values_iris("i", chunk),
            values_iris(
                "g",
                &roles
                    .proposals
                    .iter()
                    .map(|(g, _)| iri(g))
                    .collect::<Vec<_>>()
            ),
            boundary("a"),
            boundary("b"),
        );
        for row in read(r, &q, truncated)? {
            let [
                Some(Term::NamedNode(i)),
                Some(Term::NamedNode(g)),
                Some(Term::NamedNode(status)),
                Some(Term::NamedNode(method)),
                Some(Term::Literal(version)),
                Some(Term::NamedNode(calendar)),
                bounds @ ..,
            ] = row.as_slice()
            else {
                continue;
            };
            let read = || -> Option<ValidityInput> {
                Some(ValidityInput {
                    start: boundary_of(bounds.get(..5)?)?,
                    end: boundary_of(bounds.get(5..10)?)?,
                    normalization: NormalizationInput {
                        status: status_of(status.as_str())?,
                        method: method.clone(),
                        method_version: version.value().to_string(),
                        calendar: calendar.clone(),
                        timezone_policy: None,
                        tzdb_version: None,
                        fold_choice: None,
                    },
                })
            };
            let key = (i.as_str().to_string(), g.as_str().to_string());
            let new = read();
            match out.get_mut(&key) {
                None => {
                    out.insert(key, new);
                }
                Some(old) if *old != new => *old = None,
                Some(_) => {}
            }
        }
    }
    Ok(out
        .into_iter()
        .filter_map(|(k, v)| v.map(|v| (k, v)))
        .collect())
}

/// A boundary of the columns kind, earliest, latest, precision and source value.
fn boundary_of(c: &[Option<Term>]) -> Option<BoundaryInput> {
    let [
        Some(Term::NamedNode(kind)),
        earliest,
        latest,
        precision,
        value,
    ] = c
    else {
        return None;
    };
    let value = match value {
        Some(Term::Literal(l)) => Some(l.value().to_string()),
        _ => None,
    };
    match kind.as_str().strip_prefix(VT)? {
        "Known" => match (earliest, latest, precision, value) {
            (
                Some(Term::Literal(earliest)),
                Some(Term::Literal(latest)),
                Some(Term::NamedNode(precision)),
                Some(source_value),
            ) => Some(BoundaryInput::Known {
                earliest: earliest.clone(),
                latest: latest.clone(),
                precision: precision.clone(),
                source_value,
            }),
            _ => None,
        },
        "Unknown" => Some(BoundaryInput::Unknown {
            source_value: value,
        }),
        "Unbounded" => Some(BoundaryInput::Unbounded {
            source_value: value,
        }),
        _ => None,
    }
}

fn status_of(iri: &str) -> Option<NormalizationStatus> {
    use NormalizationStatus::*;
    let local = iri.strip_prefix(VT)?;
    [
        Normalized,
        Unresolved,
        UnsupportedCalendar,
        UnsupportedPrecision,
        IndeterminateOrder,
        NonexistentLocalTime,
    ]
    .into_iter()
    .find(|s| s.local() == local)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_memory::Operation;
    use crate::task::Control;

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
